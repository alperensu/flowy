//! İlk kurulum. Kaldığı yer, müzik eklenmiş olsa bile ilk açılış denetiminden önce okunur.
use crate::pages::home::{GENRES, SeedArtist};
use crate::{
    AppWindow, HomeState, Settings, SettingsState, SetupState, StoreJob, Theme, i18n, keys,
};
use crossbeam_channel::Sender;
use flowy_store::Store;
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model};
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) const KEY: &str = "ui.setup.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Step {
    Language = 1,
    Appearance,
    Music,
    Taste,
    Pairing,
    Performance,
    Summary,
}

impl Step {
    const ALL: [Self; 7] = [
        Self::Language,
        Self::Appearance,
        Self::Music,
        Self::Taste,
        Self::Pairing,
        Self::Performance,
        Self::Summary,
    ];
    fn at(index: i32) -> Option<Self> {
        Self::ALL
            .get(usize::try_from(index.checked_sub(1)?).ok()?)
            .copied()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Choices {
    language: i32,
    theme: i32,
    mode: i32,
    accent: i32,
    preset: i32,
    startup: bool,
    consent: Option<bool>,
    genres: Vec<String>,
    artists: Vec<SeedArtist>,
    empty: bool,
    from_library: bool,
}

impl Choices {
    fn defaults(preset: i32) -> Self {
        Self {
            language: 0,
            theme: 1,
            mode: 0,
            accent: 0,
            preset,
            startup: false,
            consent: None,
            genres: vec![],
            artists: vec![],
            empty: false,
            from_library: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Session {
    step: Step,
    fresh: bool,
    editing: bool,
    saved: Choices,
    draft: Choices,
    imported: bool,
    taste_loaded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Progress {
    Waiting,
    Active(Box<Session>),
    Done,
}

#[derive(Clone, Copy)]
enum Action {
    Advance { skip: bool },
    Back,
    Empty,
    Edit(Step),
}

impl Session {
    fn new(saved: Choices, fresh: bool) -> Self {
        Self {
            step: Step::Language,
            fresh,
            editing: false,
            draft: saved.clone(),
            saved,
            imported: false,
            taste_loaded: false,
        }
    }

    fn reset_step(&mut self) {
        let (draft, saved) = (&mut self.draft, &self.saved);
        match self.step {
            Step::Language => draft.language = saved.language,
            Step::Appearance => {
                draft.theme = saved.theme;
                draft.mode = saved.mode;
                draft.accent = saved.accent;
            }
            Step::Music => draft.empty = saved.empty,
            Step::Taste => {
                draft.artists.clone_from(&saved.artists);
                draft.genres.clone_from(&saved.genres);
                draft.from_library = saved.from_library;
            }
            Step::Performance => {
                draft.consent = saved.consent;
                draft.preset = saved.preset;
                draft.startup = saved.startup;
            }
            Step::Pairing | Step::Summary => {}
        }
    }

    // Düzenleme özetten açılmışsa tek sorudan sonra yine özete dönülür.
    fn transition(&mut self, action: Action) -> bool {
        match action {
            Action::Empty => {
                if self.step == Step::Music {
                    self.draft.empty = true;
                    return self.transition(Action::Advance { skip: false });
                }
            }
            Action::Back => {
                if self.editing {
                    self.reset_step();
                    self.editing = false;
                    self.step = Step::Summary;
                } else if let Some(prev) = Step::at(self.step as i32 - 1) {
                    self.step = prev;
                }
            }
            Action::Edit(target) => {
                if self.step == Step::Summary && target != Step::Summary {
                    self.editing = true;
                    self.step = target;
                }
            }
            Action::Advance { skip } => {
                if self.step == Step::Summary {
                    return true;
                }
                if skip {
                    self.reset_step();
                }
                self.saved.clone_from(&self.draft);
                self.step = if self.editing {
                    Step::Summary
                } else {
                    Step::ALL[self.step as usize]
                };
                self.editing = false;
            }
        }
        false
    }
}

// Yalnız kayıtlı bir oturum, daha sonra eklenen kitaplığın önüne geçer.
fn initial(progress: Option<Progress>, existing: bool, preset: i32) -> Progress {
    progress.unwrap_or_else(|| {
        if existing {
            Progress::Done
        } else {
            Progress::Active(Box::new(Session::new(Choices::defaults(preset), true)))
        }
    })
}

fn existing(store: &Store) -> anyhow::Result<bool> {
    Ok(store.was_initialized()
        || store.setting_len(keys::LANGUAGE).is_some()
        || store.setting_len(keys::TEXT_SCALE).is_some()
        || store.setting_len(crate::display_prefs::KEY).is_some()
        || store.setting_len(keys::HOME_SEED_ARTISTS).is_some()
        || store.setting_len(keys::HOME_SEED_GENRES).is_some()
        || store
            .get::<bool>(keys::HOME_ONBOARDING_DONE)
            .unwrap_or(false)
        || store.counter_asked()
        || store.counter_enabled()
        || store.liked_count()? > 0
        || !store.playlists()?.is_empty()
        || !store.folders()?.is_empty()
        || !store.download_collections()?.is_empty()
        || !store.local_roots()?.is_empty()
        || store.local_available_count()? > 0
        || !store.play_history(None, 1)?.is_empty()
        || store.listen_event_count()? > 0
        || !store.lan_devices()?.is_empty()
        || store.lan_account_home()?.is_some())
}

fn recommended() -> i32 {
    let cores = std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get);
    if cores <= 2 {
        0
    } else if cores >= 8 && !cfg!(target_os = "android") {
        2
    } else {
        1
    }
}

fn language(index: i32) -> &'static str {
    i18n::option(index).unwrap_or("auto")
}

fn select_language(ui: &AppWindow, index: i32) {
    let tag = i18n::resolve(language(index));
    if i18n::select(tag).is_ok() {
        ui.global::<Settings>().set_japanese_font(tag == "ja");
        let s = ui.global::<SettingsState>();
        s.set_language(index);
        s.set_language_restart(false);
        ui.global::<SetupState>()
            .set_language(i18n::option_index(tag) - 1);
    }
}

fn restore(ui: &AppWindow, choices: &Choices) {
    let s = ui.global::<SettingsState>();
    let state = ui.global::<SetupState>();
    select_language(ui, choices.language);
    if ui.global::<Theme>().get_chosen() != choices.theme {
        s.invoke_select_theme(choices.theme);
    }
    if s.get_theme_mode() != choices.mode {
        s.set_theme_mode(choices.mode);
        s.invoke_display_changed();
    }
    if s.get_accent() != choices.accent {
        s.invoke_set_accent(choices.accent);
    }
    state.set_preset(choices.preset);
    state.set_startup(choices.startup);
    state.set_consent(choices.consent.map_or(-1, i32::from));
    state.set_from_library(choices.from_library);
    crate::pages::controller::with_pages(|p| p.setup_taste(&choices.genres, &choices.artists));
}

fn read_taste(ui: &AppWindow, choices: &mut Choices) {
    let h = ui.global::<HomeState>();
    let genres = h.get_genre_on();
    choices.genres = GENRES
        .iter()
        .enumerate()
        .filter(|(i, _)| genres.row_data(*i) == Some(true))
        .map(|(_, name)| name.to_string())
        .collect();
    choices.artists = h
        .get_seed_picked()
        .iter()
        .map(|a| SeedArtist {
            id: a.id.to_string(),
            name: a.name.to_string(),
        })
        .collect();
}

fn from_settings(ui: &AppWindow, store: &Store) -> Choices {
    let s = ui.global::<SettingsState>();
    Choices {
        language: s.get_language(),
        theme: ui.global::<Theme>().get_chosen(),
        mode: s.get_theme_mode(),
        accent: s.get_accent(),
        preset: s.get_preset(),
        startup: s.get_startup(),
        consent: store.counter_asked().then(|| s.get_counter()),
        genres: store.get(keys::HOME_SEED_GENRES).unwrap_or_default(),
        artists: store.get(keys::HOME_SEED_ARTISTS).unwrap_or_default(),
        empty: false,
        from_library: false,
    }
}

fn save(tx: &Sender<StoreJob>, session: &Session) {
    let progress = Progress::Active(Box::new(session.clone()));
    let _ = tx.send(Box::new(move |store| {
        if let Err(e) = store.set(KEY, &progress) {
            crate::warn(format!("kurulum adımı kaydedilemedi: {e:#}"));
        }
    }));
}

fn publish(ui: &AppWindow, session: &Session) {
    let state = ui.global::<SetupState>();
    state.set_step(session.step as i32);
    state.set_fresh(session.fresh);
    state.set_imported(session.imported);
    state.set_active(true);
    state.set_focus_tick(state.get_focus_tick() + 1);
}

fn complete(store: &Store, session: &Session) -> anyhow::Result<()> {
    let choices = &session.saved;
    let mut settings = vec![
        (KEY, serde_json::to_value(Progress::Done)?),
        (
            keys::LANGUAGE,
            serde_json::to_value(language(choices.language))?,
        ),
        (
            flowy_store::COUNTER_ENABLED_KEY,
            serde_json::json!(choices.consent == Some(true)),
        ),
        (flowy_store::COUNTER_ASKED_KEY, serde_json::json!(true)),
        (keys::HOME_ONBOARDING_DONE, serde_json::json!(true)),
    ];
    if !choices.genres.is_empty()
        || !choices.artists.is_empty()
        || choices.empty
        || session.saved.from_library
        || !session.fresh
    {
        settings.extend([
            (
                keys::HOME_SEED_GENRES,
                serde_json::to_value(&choices.genres)?,
            ),
            (
                keys::HOME_SEED_ARTISTS,
                serde_json::to_value(&choices.artists)?,
            ),
        ]);
    }
    store.set_settings(&settings)
}

fn finish(ui: &AppWindow, tx: &Sender<StoreJob>, session: &Session) {
    let state = ui.global::<SetupState>();
    state.set_saving(true);
    let weak = ui.as_weak();
    let session = session.clone();
    if tx
        .send(Box::new(move |store| {
            let result = complete(store, &session);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let state = ui.global::<SetupState>();
                state.set_saving(false);
                state.set_failed(result.is_err());
                if result.is_err() {
                    return;
                }
                let settings = ui.global::<SettingsState>();
                let choices = session.saved;
                if settings.get_startup_supported() && settings.get_startup() != choices.startup {
                    settings.invoke_set_startup(choices.startup);
                }
                if settings.get_preset() != choices.preset && choices.preset < 3 {
                    settings.invoke_set_preset(choices.preset);
                }
                state.set_active(false);
                if session.fresh {
                    crate::update::setup_finished();
                }
                crate::pages::controller::with_pages(|p| {
                    p.setup_finished(choices.consent == Some(true))
                });
            });
        }))
        .is_err()
    {
        state.set_saving(false);
        state.set_failed(true);
    }
}

fn move_to(ui: &AppWindow, tx: &Sender<StoreJob>, session: &mut Session, action: Action) {
    let old = session.step;
    if session.transition(action) {
        finish(ui, tx, session);
        return;
    }
    if old == Step::Pairing && session.step != old {
        crate::pages::devices::leave_setup_pairing();
    }
    if old == Step::Taste && session.step != old {
        ui.global::<HomeState>().invoke_seed_search("".into());
    }
    if matches!(action, Action::Advance { skip: true } | Action::Back) {
        restore(ui, &session.draft);
    }
    save(tx, session);
    publish(ui, session);
    if session.step == Step::Taste && !session.taste_loaded {
        load_taste(ui, tx);
    }
}

// Yerel dosya etiketlerinde tür ya da sağlayıcı kimliği yok. Adı koru,
// ana sayfa yalnız birebir eşleşen bir sanatçıya bağlasın.
fn library_artists(store: &Store) -> Vec<SeedArtist> {
    let mut artists = store
        .home_library_artists(10)
        .unwrap_or_default()
        .into_iter()
        .map(|a| SeedArtist {
            id: a.id.unwrap_or_else(|| format!("local:{}", a.name)),
            name: a.name,
        })
        .collect::<Vec<_>>();
    let mut names = std::collections::HashSet::new();
    for artist in &artists {
        names.insert(flowy_store::normalize_name(&artist.name));
    }
    let local = store.local_tracks_page(None, 0, 256).unwrap_or_default();
    for name in local.into_iter().flat_map(|track| track.artists) {
        if artists.len() >= 10 {
            break;
        }
        if !name.trim().is_empty() && names.insert(flowy_store::normalize_name(&name)) {
            artists.push(SeedArtist {
                id: format!("local:{name}"),
                name,
            });
        }
    }
    artists
}

fn load_taste(ui: &AppWindow, tx: &Sender<StoreJob>) {
    let weak = ui.as_weak();
    let _ = tx.send(Box::new(move |store| {
        let artists = library_artists(store);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let state = ui.global::<SetupState>();
            if state.get_active()
                && state.get_step() == Step::Taste as i32
                && !state.get_taste_edited()
                && ui.global::<HomeState>().get_seed_picked().row_count() == 0
                && !artists.is_empty()
            {
                crate::pages::controller::with_pages(|p| p.setup_taste(&[], &artists));
                state.set_from_library(true);
                state.invoke_changed_taste();
            }
        });
    }));
}

fn start(ui: &AppWindow, tx: &Sender<StoreJob>, session: &Session) {
    restore(ui, &session.draft);
    publish(ui, session);
    save(tx, session);
    if session.step == Step::Taste && !session.taste_loaded {
        load_taste(ui, tx);
    }
}

fn offer_themes(ui: &AppWindow, tx: &Sender<StoreJob>) {
    let weak = ui.as_weak();
    let _ = tx.send(Box::new(move |store| {
        if store.set(KEY, &Progress::Done).is_ok() {
            let _ = weak.upgrade_in_event_loop(|ui| {
                if !ui.global::<SetupState>().get_active() {
                    crate::bridge::with_shell(|sh| {
                        sh.show_toast(i18n::t("Yeni temalara Ayarlar’dan göz atabilirsin."))
                    });
                }
            });
        }
    }));
}

// İlk açılışı, çizici geri dönüşü veya diğer başlangıç yazıları öncesinde işaretle.
// Sağlayıcı hazır olmadan kapanırsa sonraki açılış aynı denetimi sürdürür.
pub fn prepare(store: &Store) -> anyhow::Result<()> {
    if store.setting_len(KEY).is_none() && !existing(store)? {
        store.set(KEY, &Progress::Waiting)?;
    }
    Ok(())
}

pub fn install(ui: &AppWindow, store: &Store, tx: &Sender<StoreJob>) {
    let state = ui.global::<SetupState>();
    let preset = recommended();
    state.set_recommended(preset);
    let progress = store.get::<Progress>(KEY);
    let has_data = progress.is_none() && store.setting_len(KEY).is_none();
    let session = Rc::new(RefCell::new(None::<Session>));
    let weak = ui.as_weak();

    // Hesap durumu, sağlayıcı hazır olduğunda kesinleşir. Bu sırada bağlantı
    // eklemiş bir kullanıcı, kayıtlı adımından devam eder.
    state.set_waiting(progress == Some(Progress::Waiting));
    if let Some(Progress::Active(saved)) = progress {
        start(ui, tx, &saved);
        *session.borrow_mut() = Some(*saved);
    } else if has_data {
        offer_themes(ui, tx);
    }

    let ready_session = session.clone();
    let ready_tx = tx.clone();
    let ready_ui = weak.clone();
    state.on_ready(move || {
        let Some(ui) = ready_ui.upgrade() else { return };
        let state = ui.global::<SetupState>();
        if !state.get_waiting() {
            return;
        }
        state.set_waiting(false);
        let account = ui.global::<crate::AccountState>();
        if account.get_signed_in() || account.get_sign_out_pending() {
            crate::update::setup_finished();
            offer_themes(&ui, &ready_tx);
            crate::pages::controller::with_pages(|p| p.route_changed());
        } else if let Progress::Active(new) = initial(None, false, preset) {
            start(&ui, &ready_tx, &new);
            *ready_session.borrow_mut() = Some(*new);
        }
    });

    let reopen_session = session.clone();
    let reopen_tx = tx.clone();
    let reopen_ui = weak.clone();
    let store = store.clone();
    state.on_reopen(move || {
        let Some(ui) = reopen_ui.upgrade() else {
            return;
        };
        let state = ui.global::<SetupState>();
        if state.get_active() || state.get_waiting() {
            return;
        }
        let mut new = Session::new(from_settings(&ui, &store), false);
        new.imported = store.playlists().is_ok_and(|v| !v.is_empty());
        new.taste_loaded = !new.saved.artists.is_empty() || !new.saved.genres.is_empty();
        start(&ui, &reopen_tx, &new);
        *reopen_session.borrow_mut() = Some(new);
    });

    // Geri çağırmalar pencereyi canlı tutmaz. Kayıtlar aynı depo kuyruğunda sıralanır.
    macro_rules! bind {
        ($name:ident, |$ui:ident, $session:ident $(, $arg:ident)*| $code:block) => {{
            let weak = weak.clone();
            let session = session.clone();
            let tx = tx.clone();
            state.$name(move |$($arg),*| {
                let Some($ui) = weak.upgrade() else { return };
                let state = $ui.global::<SetupState>();
                if !state.get_active() || state.get_saving() { return; }
                let mut current = session.borrow_mut();
                let Some($session) = current.as_mut() else { return };
                $code
                save(&tx, $session);
            });
        }};
    }
    bind!(on_choose_language, |ui, session, index| {
        if !(0..8).contains(&index) {
            return;
        }
        session.draft.language = index + 1;
        select_language(&ui, session.draft.language);
    });
    bind!(on_choose_theme, |ui, session, kind| {
        if !ui
            .global::<SetupState>()
            .get_themes()
            .iter()
            .any(|t| t.kind == kind)
        {
            return;
        }
        let s = ui.global::<SettingsState>();
        s.invoke_select_theme(kind);
        session.draft.theme = kind;
        session.draft.mode = s.get_theme_mode();
    });
    bind!(on_choose_mode, |ui, session, mode| {
        if !(0..=1).contains(&mode) {
            return;
        }
        let s = ui.global::<SettingsState>();
        s.set_theme_mode(mode);
        s.invoke_display_changed();
        session.draft.mode = mode;
    });
    bind!(on_choose_accent, |ui, session, index| {
        if !(0..=crate::prefs::ACCENT_PALETTE.len() as i32).contains(&index) {
            return;
        }
        ui.global::<SettingsState>().invoke_set_accent(index);
        session.draft.accent = index;
    });
    bind!(on_choose_preset, |ui, session, index| {
        if !(0..=2).contains(&index) {
            return;
        }
        session.draft.preset = index;
        ui.global::<SetupState>().set_preset(index);
    });
    bind!(on_choose_startup, |ui, session| {
        if !ui.global::<SettingsState>().get_startup_supported() {
            return;
        }
        session.draft.startup = !session.draft.startup;
        ui.global::<SetupState>().set_startup(session.draft.startup);
    });
    bind!(on_answer, |ui, session, answer| {
        if session.step != Step::Performance || !(0..=1).contains(&answer) {
            return;
        }
        session.draft.consent = Some(answer == 1);
        ui.global::<SetupState>().set_consent(answer);
    });

    bind!(on_changed_taste, |ui, session| {
        ui.global::<SetupState>().set_taste_edited(true);
        read_taste(&ui, &mut session.draft);
        session.draft.from_library = ui.global::<SetupState>().get_from_library();
        session.taste_loaded = true;
    });
    let pair_ui = weak.clone();
    state.on_pair(move || {
        if let Some(ui) = pair_ui.upgrade() {
            crate::pages::devices::setup_pairing(&ui);
        }
    });

    let move_step = Rc::new({
        let weak = weak.clone();
        let tx = tx.clone();
        move |action| {
            let Some(ui) = weak.upgrade() else { return };
            let state = ui.global::<SetupState>();
            if !state.get_active() || state.get_saving() {
                return;
            }
            let mut current = session.borrow_mut();
            let Some(session) = current.as_mut() else {
                return;
            };
            session.imported = state.get_imported();
            move_to(&ui, &tx, session, action);
        }
    });
    let empty = move_step.clone();
    state.on_start_empty(move || empty(Action::Empty));
    let advance = move_step.clone();
    state.on_advance(move |skip| advance(Action::Advance { skip }));
    let back = move_step.clone();
    state.on_back(move || back(Action::Back));
    state.on_edit(move |index| {
        if let Some(step) = Step::at(index) {
            move_step(Action::Edit(step));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    const NEXT: Action = Action::Advance { skip: false };
    const SKIP: Action = Action::Advance { skip: true };

    fn session() -> Session {
        Session::new(Choices::defaults(0), true)
    }

    #[test]
    fn all_paths_resume_even_after_adding_music() {
        for mask in 0..64 {
            let mut s = session();
            for step in Step::ALL {
                assert_eq!(s.step, step);
                let data = serde_json::to_string(&Progress::Active(Box::new(s.clone()))).unwrap();
                let saved = serde_json::from_str(&data).unwrap();
                let Progress::Active(restored) = initial(Some(saved), true, 1) else {
                    panic!()
                };
                assert_eq!(*restored, s);
                if step != Step::Language {
                    let mut back = s.clone();
                    assert!(!back.transition(Action::Back));
                    assert_eq!(back.step as i32, step as i32 - 1);
                    assert!(!back.transition(NEXT));
                    assert_eq!(back, s);
                }
                let action = if mask & (1 << (step as u32 - 1)) == 0 {
                    NEXT
                } else {
                    SKIP
                };
                assert_eq!(s.transition(action), step == Step::Summary);
            }
            assert_eq!(s.saved, Choices::defaults(0));
            for target in &Step::ALL[..6] {
                let mut edit = s.clone();
                assert!(!edit.transition(Action::Edit(*target)));
                assert_eq!(edit.step, *target);
                let mut cancelled = edit.clone();
                cancelled.transition(Action::Back);
                assert_eq!(cancelled, s);
                edit.transition(NEXT);
                assert_eq!(edit, s);
            }
        }
    }

    #[test]
    fn existing_users_and_finished_sessions_do_not_start() {
        assert_eq!(initial(None, true, 0), Progress::Done);
        assert_eq!(initial(Some(Progress::Done), false, 1), Progress::Done);
        let store = Store::open_in_memory().unwrap();
        assert!(!existing(&store).unwrap());
        store
            .set(
                crate::display_prefs::KEY,
                &serde_json::json!({"theme":"dark"}),
            )
            .unwrap();
        assert!(existing(&store).unwrap());
        let store = Store::open_in_memory().unwrap();
        store.create_playlist("Örnek", None).unwrap();
        assert!(existing(&store).unwrap());
    }

    #[test]
    fn old_databases_and_lone_preferences_skip_setup_but_new_sessions_resume() {
        for key in [keys::LANGUAGE, keys::TEXT_SCALE] {
            let store = Store::open_in_memory().unwrap();
            store.set(key, &"saved").unwrap();
            prepare(&store).unwrap();
            assert!(store.setting_len(KEY).is_none());
        }
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.db");
        drop(Store::open(&old).unwrap());
        let store = Store::open(&old).unwrap();
        prepare(&store).unwrap();
        assert!(store.setting_len(KEY).is_none());

        let path = dir.path().join("new.db");
        let store = Store::open(&path).unwrap();
        prepare(&store).unwrap();
        store.set(keys::GL_FAILED, &true).unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        prepare(&store).unwrap();
        assert_eq!(store.get::<Progress>(KEY), Some(Progress::Waiting));
        let mut s = session();
        s.transition(NEXT);
        save_snapshot(&store, &s);
        drop(store);
        let store = Store::open(&path).unwrap();
        prepare(&store).unwrap();
        assert_eq!(
            store.get::<Progress>(KEY),
            Some(Progress::Active(Box::new(s)))
        );
    }

    #[test]
    fn skipping_setup_disables_the_old_home_picker() {
        let store = Store::open_in_memory().unwrap();
        let mut s = session();
        for _ in Step::ALL {
            s.transition(SKIP);
        }
        complete(&store, &s).unwrap();
        assert_eq!(store.get::<bool>(keys::HOME_ONBOARDING_DONE), Some(true));
        assert!(store.setting_len(keys::HOME_SEED_ARTISTS).is_none());
        assert!(store.setting_len(keys::HOME_SEED_GENRES).is_none());
    }

    #[test]
    fn consent_requires_a_committed_yes() {
        for answer in [None, Some(false), Some(true)] {
            for skip in [false, true] {
                let store = Store::open_in_memory().unwrap();
                let mut s = session();
                s.step = Step::Performance;
                s.draft.consent = answer;
                s.draft.startup = true;
                save_snapshot(&store, &s);
                assert!(!store.counter_enabled());
                s.transition(Action::Advance { skip });
                assert!(!store.counter_enabled());
                complete(&store, &s).unwrap();
                assert!(store.counter_asked());
                assert_eq!(store.counter_enabled(), !skip && answer == Some(true));
                assert_eq!(s.saved.startup, !skip);
                assert_eq!(store.get::<Progress>(KEY), Some(Progress::Done));
            }
        }
    }

    fn save_snapshot(store: &Store, s: &Session) {
        store
            .set(KEY, &Progress::Active(Box::new(s.clone())))
            .unwrap();
    }
}
