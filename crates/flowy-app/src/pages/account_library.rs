//! Ayarlardaki YouTube oturumu ve hesaptan yerel listeye aktarma.

use crate::i18n::{mark, t, tf, tn};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::Sender;
use flowy_plugin_api::{ErrorKind, PlaylistSummary, ProviderError};
use flowy_ytmusic::auth::{CommitGate, DeviceCode, validate_verification_url};
use flowy_ytmusic::{AccountCaps, TvLibraryState, YtMusic};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use tokio::sync::oneshot;

use crate::bridge::with_shell;
use crate::meta::Meta;
use crate::web_login::{self, Failure, Outcome};
use crate::{
    AccountLibraryPhase, AccountLibraryRow, AccountLibraryState, AccountState, AppWindow,
    ModalState, StoreJob, keys, warn,
};

use super::controller::with_pages;
use super::profile_sync::{self, Fetched, Summary};
use super::{DISPLAY_MAX_CHARS, safe_text};

/// The library dialog opens only for a signed-in user, once, and never on top of another modal.
fn may_open_library(signed_in: bool, already_open: bool, other_modal: bool) -> bool {
    signed_in && !already_open && !other_modal
}

const READY_ERROR: &str = "YouTube Music henüz hazır değil. Biraz sonra tekrar dene.";
const LIBRARY_REQUIRED: &str = "Listelerini görmek için YouTube hesabına giriş yap.";
const LIBRARY_SESSION_ERROR: &str =
    mark("YouTube oturumu doğrulanamadı. Yeniden giriş yapıp tekrar dene.");
const WEB_WINDOW_ERROR: &str =
    mark("Giriş penceresi açılamadı. Tekrar dene ya da kodla giriş yap.");
const NO_WEB_LISTS: &str = mark("Hesabında çalma listesi bulunamadı.");
const NO_TV_LISTS: &str = mark("YouTube TV kitaplığında aktarılabilecek çalma listesi bulunamadı.");
const UNREAD_LISTS: &str = mark(
    "YouTube yanıt verdi ama çalma listeleri okunamadı; bu, hesabında liste olmadığı anlamına gelmez.",
);
const UNREAD_LISTS_WEB: &str = mark(
    "YouTube yanıt verdi ama çalma listeleri okunamadı; bu, hesabında liste olmadığı anlamına gelmez. “YouTube Music ile giriş” listelerini doğrudan YouTube Music'ten okur.",
);
/// Aktarma önerisi bekliyorken uygun anın denetlenme aralığı.
const OFFER_CHECK: Duration = Duration::from_secs(1);
/// Beğenilen şarkılar YouTube'da `LM` (TV oturumunda `LL`) kimliğiyle gelir; Flowy'da ayrı
/// liste değil, yerel Beğenilenler'e eklenir.
const LIKED_IDS: [&str; 2] = ["LM", "LL"];
/// Okunan beğenilenler, aktarma düğmesine basılana kadar bellekte bekler.
type LikedCache = Arc<Mutex<Option<Fetched>>>;

#[derive(Default)]
struct Cancel(RefCell<Option<oneshot::Sender<()>>>);

impl Cancel {
    fn start(&self) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        self.0.replace(Some(tx));
        rx
    }

    fn request(&self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}

/// Süren kod girişi. Arayüze değil sürece aittir: Android, kullanıcı tarayıcıdayken etkinliği
/// yıkıp yeniden kurabilir; giriş sürer ve yeni arayüz kodu gösterip iptal edebilir.
struct CodeLogin {
    /// `None`: iptal istendi.
    stop: Option<oneshot::Sender<()>>,
    code: Option<DeviceCode>,
}

static CODE_LOGIN: Mutex<Option<CodeLogin>> = Mutex::new(None);

fn code_login() -> std::sync::MutexGuard<'static, Option<CodeLogin>> {
    CODE_LOGIN.lock().unwrap_or_else(|e| e.into_inner())
}

/// Giriş görevinin sahipliği: görev nasıl biterse bitsin süren giriş kaydı kalkar.
struct CodeLoginTask;

impl CodeLoginTask {
    fn start() -> (Self, oneshot::Receiver<()>) {
        let (stop, rx) = oneshot::channel();
        *code_login() = Some(CodeLogin {
            stop: Some(stop),
            code: None,
        });
        (Self, rx)
    }

    /// Girişi bitirir. Dönüş: iptal istenmiş miydi. Sonuç, iptali bilmeyen yeni bir arayüze
    /// gidebilir.
    fn finish(self) -> bool {
        code_login()
            .as_ref()
            .is_some_and(|login| login.stop.is_none())
    }
}

impl Drop for CodeLoginTask {
    fn drop(&mut self) {
        code_login().take();
        #[cfg(target_os = "android")]
        crate::android_entry::code_login_ended();
    }
}

/// Kod girişi sürüyor mu (Android: etkinlik yokken de çekirdek açık kalmalı).
#[cfg(target_os = "android")]
pub(crate) fn code_login_active() -> bool {
    code_login().is_some()
}

fn cancel_code_login() {
    if let Some(stop) = code_login().as_mut().and_then(|login| login.stop.take()) {
        let _ = stop.send(());
    }
}

/// Yeni kurulan arayüze süren kod girişini gösterir.
fn show_code_login(state: &AccountState) {
    let login = code_login();
    let Some(login) = login.as_ref() else { return };
    state.set_signing_in(true);
    state.set_cancelling(login.stop.is_none());
    if login.stop.is_some()
        && let Some(code) = &login.code
    {
        state.set_code_copied(false);
        state.set_code(safe_text(&code.user_code, 32).into());
        state.set_verification_url(code.verification_url.as_str().into());
    }
}

/// `f`'i iş başlarkenki değil, o anda açık olan arayüzde çalıştırır.
fn on_current_ui(f: impl FnOnce(&AppWindow) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        let mut ui = None;
        with_pages(|p| ui = p.ui());
        if let Some(ui) = ui {
            f(&ui);
        }
    });
}

/// Okunan çalma listeleri ve pencerede gösterilecek açıklama.
struct Lists {
    playlists: Vec<PlaylistSummary>,
    note: Option<&'static str>,
    /// Sayfa anlaşılamadıysa paylaşılabilir tanı metni (yalnız biçim adları ve sayılar).
    diagnostics: Option<String>,
}

/// TV oturumunun üç sonucu: listeler bulundu, hesapta gerçekten yok, sayfa anlaşılamadı.
fn tv_lists(library: flowy_ytmusic::TvLibrary, web_offer: bool) -> Lists {
    let (note, diagnostics) = match library.state {
        TvLibraryState::Found => (library.note, None),
        TvLibraryState::Empty => (Some(t(NO_TV_LISTS)), None),
        TvLibraryState::Unrecognized => (
            Some(t(if web_offer {
                UNREAD_LISTS_WEB
            } else {
                UNREAD_LISTS
            })),
            Some(diagnostics_text(&library.diagnostics)),
        ),
    };
    Lists {
        playlists: library.playlists,
        note,
        diagnostics,
    }
}

fn diagnostics_text(shapes: &str) -> String {
    format!("Flowy {}\n{shapes}", env!("CARGO_PKG_VERSION"))
}

/// Girişten sonra aktarma penceresini bir kez kendiliğinden açar. Uygun an (açık pencere,
/// ilk açılış seçicisi ya da süren giriş yokken) gelene kadar bekler; pencere kapanınca
/// yanıtlanmış sayılır. Uygulama yanıt alınmadan kapanırsa sonraki açılışta sürer.
struct Offer {
    timer: slint::Timer,
    pending: Cell<bool>,
    store: Sender<StoreJob>,
}

impl Offer {
    fn new(store: Sender<StoreJob>) -> Rc<Offer> {
        Rc::new(Offer {
            timer: slint::Timer::default(),
            pending: Cell::new(false),
            store,
        })
    }

    /// Yeni giriş: öneri kaydedilir ve beklemeye başlar.
    fn ask(self: &Rc<Self>, ui: &AppWindow) {
        self.save(true);
        self.wait(ui);
    }

    fn wait(self: &Rc<Self>, ui: &AppWindow) {
        self.pending.set(true);
        self.check(ui);
        if !self.pending.get() || ui.global::<AccountLibraryState>().get_open() {
            return;
        }
        let weak = ui.as_weak();
        let offer = Rc::downgrade(self);
        self.timer
            .start(slint::TimerMode::Repeated, OFFER_CHECK, move || {
                if let (Some(ui), Some(offer)) = (weak.upgrade(), offer.upgrade()) {
                    offer.check(&ui);
                }
            });
    }

    fn check(&self, ui: &AppWindow) {
        if !self.pending.get() {
            self.timer.stop();
            return;
        }
        let account = ui.global::<AccountState>();
        // Oturum yok (ör. yanıttan önce kapatıldı): önerilecek bir şey de yok.
        if meta().is_some() && !account.get_signed_in() && !account.get_signing_in() {
            self.answered();
            return;
        }
        let mut home_ready = false;
        with_pages(|p| home_ready = p.home_allows_offer());
        if home_ready && !account.get_signing_in() && !account.get_signing_out() {
            account.invoke_show_library();
        }
        if ui.global::<AccountLibraryState>().get_open() {
            self.timer.stop();
        }
    }

    /// Kullanıcı pencereyi kapattı ya da oturumu kapattı.
    fn answered(&self) {
        self.timer.stop();
        if self.pending.replace(false) {
            self.save(false);
        }
    }

    fn save(&self, pending: bool) {
        let _ = self.store.send(Box::new(move |st| {
            let saved = if pending {
                st.set(keys::ACCOUNT_IMPORT_OFFER, &true)
            } else {
                st.remove_settings(&[keys::ACCOUNT_IMPORT_OFFER])
            };
            if let Err(e) = saved {
                warn(format!("aktarma önerisi kaydedilemedi: {e:#}"));
            }
        }));
    }
}

/// Web girişinin iptali; her giriş kendi kapısını alır (bkz. [`CommitGate`]).
#[derive(Default)]
struct WebStop(RefCell<Option<Arc<CommitGate>>>);

impl WebStop {
    fn start(&self) -> Arc<CommitGate> {
        let gate = Arc::new(CommitGate::default());
        self.0.replace(Some(gate.clone()));
        gate
    }

    fn request(&self) {
        if let Some(gate) = self.0.take() {
            gate.cancel();
        }
    }
}

/// Beğenilenleri okuyan arka plan işi: liste satırları beklemeden görünür, beğeniler
/// sonradan gelir. `generation` eski bir işin sonucunu eler.
#[derive(Default)]
struct Likes {
    cancel: Cancel,
    generation: Arc<AtomicU64>,
}

impl Likes {
    /// Çalışan okumayı iptal eder ve sonucunu geçersiz kılar.
    fn stop(&self) -> u64 {
        self.cancel.request();
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }
}

/// Mağaza işçisinde `f` çalıştırır; iş kuyruğa alınamazsa ya da yanıt gelmezse `None`.
async fn store_call<T: Send + 'static>(
    store: &Sender<StoreJob>,
    f: impl FnOnce(&flowy_store::Store) -> T + Send + 'static,
) -> Option<T> {
    let (done, wait) = oneshot::channel();
    store
        .send(Box::new(move |st| {
            let _ = done.send(f(st));
        }))
        .ok()?;
    wait.await.ok()
}

pub(super) fn set_caps(ui: &AppWindow, caps: AccountCaps) {
    let state = ui.global::<AccountState>();
    state.set_tv_signed_in(caps.authenticated_playback);
    state.set_web_signed_in(caps.library);
    state.set_signed_in(caps.authenticated_playback || caps.library);
    state.set_sign_out_pending(caps.sign_out_pending);
}

fn meta() -> Option<Meta> {
    let mut meta = None;
    with_pages(|p| meta = p.meta());
    meta
}

/// `cache`: uygulamanın önbellek klasörü (web girişinin geçici profilleri altında açılır).
pub(super) fn install(ui: &AppWindow, store: Sender<StoreJob>, cache: Option<&Path>) {
    let web_stop = Rc::new(WebStop::default());
    let offer = Offer::new(store.clone());
    let profiles = cache
        .filter(|_| web_login::available())
        .map(web_login::profiles_root);
    if let Some(root) = profiles.clone() {
        // Önceki oturumdan kalan geçici tarayıcı profili varsa siler.
        std::thread::spawn(move || web_login::sweep(&root));
    }
    ui.global::<AccountState>()
        .set_web_available(profiles.is_some());
    let library_cancel = Rc::new(Cancel::default());
    let liked_cache = LikedCache::default();
    let likes = Rc::new(Likes::default());
    let (resumed, store_for_offer) = (offer.clone(), store.clone());
    let close_cache = liked_cache.clone();
    let account = ui.global::<AccountState>();
    show_code_login(&account);
    let library = ui.global::<AccountLibraryState>();

    let weak = ui.as_weak();
    account.on_sign_in(move || {
        if let Some(ui) = weak.upgrade() {
            sign_in(&ui);
        }
    });
    let weak = ui.as_weak();
    let stop = web_stop.clone();
    let root = profiles.clone();
    account.on_web_sign_in(move || {
        if let (Some(ui), Some(root)) = (weak.upgrade(), root.clone()) {
            web_sign_in(&ui, &stop, root);
        }
    });
    let weak = ui.as_weak();
    let signed_offer = offer.clone();
    account.on_signed_in_now(move || {
        if let Some(ui) = weak.upgrade() {
            with_pages(|p| p.home_account_changed());
            signed_offer.ask(&ui);
        }
    });
    let weak = ui.as_weak();
    account.on_cancel_login(move || {
        let Some(ui) = weak.upgrade() else { return };
        let state = ui.global::<AccountState>();
        if state.get_signing_in() && !state.get_cancelling() {
            state.set_cancelling(true);
            state.set_code("".into());
            state.set_verification_url("".into());
            cancel_code_login();
            web_stop.request();
        }
    });
    let weak = ui.as_weak();
    account.on_open_verification(move || {
        if let Some(ui) = weak.upgrade() {
            open_verification(&ui);
        }
    });
    let weak = ui.as_weak();
    let logout_store = store.clone();
    let left_offer = offer.clone();
    account.on_sign_out(move || {
        if let Some(ui) = weak.upgrade() {
            left_offer.answered();
            sign_out(&ui, logout_store.clone());
        }
    });
    let weak = ui.as_weak();
    let cancel = library_cancel.clone();
    let cache = liked_cache.clone();
    let likes_job = likes.clone();
    account.on_show_library(move || {
        let Some(ui) = weak.upgrade() else { return };
        let dialog = ui.global::<AccountLibraryState>();
        // Başka bir modal açıkken (app.slint `any-modal`) üstüne açılmaz.
        let other_modal = ui.global::<ModalState>().get_open();
        if !may_open_library(
            ui.global::<AccountState>().get_signed_in(),
            dialog.get_open(),
            other_modal,
        ) {
            return;
        }
        dialog.set_open(true);
        load_library(&ui, &cancel, &likes_job, &cache);
    });
    let weak = ui.as_weak();
    let cancel = library_cancel.clone();
    let cache = liked_cache.clone();
    let likes_job = likes.clone();
    library.on_reload(move || {
        if let Some(ui) = weak.upgrade() {
            load_library(&ui, &cancel, &likes_job, &cache);
        }
    });
    let weak = ui.as_weak();
    library.on_toggle_row(move |index| {
        if let Some(ui) = weak.upgrade() {
            toggle_row(&ui, index);
        }
    });
    let weak = ui.as_weak();
    library.on_toggle_liked(move || {
        if let Some(ui) = weak.upgrade() {
            let dialog = ui.global::<AccountLibraryState>();
            if dialog.get_phase() == AccountLibraryPhase::Idle && dialog.get_liked_count() >= 0 {
                dialog.set_liked_checked(!dialog.get_liked_checked());
            }
        }
    });
    let weak = ui.as_weak();
    let cancel = library_cancel.clone();
    library.on_start_import(move || {
        if let Some(ui) = weak.upgrade() {
            start_import(&ui, &cancel, &liked_cache, store.clone());
        }
    });
    let weak = ui.as_weak();
    let likes_job = likes.clone();
    library.on_cancel(move || {
        if let Some(ui) = weak.upgrade() {
            cancel_library(&ui, &library_cancel, &likes_job);
        }
    });
    let imported = offer.clone();
    library.on_imported(move || imported.answered());
    let weak = ui.as_weak();
    let likes_job = likes.clone();
    library.on_close(move || {
        let Some(ui) = weak.upgrade() else { return };
        let dialog = ui.global::<AccountLibraryState>();
        if dialog.get_phase() == AccountLibraryPhase::Idle {
            likes_job.stop();
            *close_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
            clear_dialog(&dialog);
            dialog.set_message("".into());
            dialog.set_open(false);
            offer.answered();
        }
    });
    library.on_copy_diagnostics({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let text = ui.global::<AccountLibraryState>().get_diagnostics();
            let message = if super::share::copy_text(&text) {
                t("Tanı bilgisi kopyalandı")
            } else {
                t("Panoya kopyalanamadı")
            };
            with_shell(|sh| sh.show_toast(message));
        }
    });
    library.on_web_sign_in({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let dialog = ui.global::<AccountLibraryState>();
            if dialog.get_phase() == AccountLibraryPhase::Idle {
                dialog.invoke_close();
                ui.global::<AccountState>().invoke_web_sign_in();
            }
        }
    });
    resume_offer(ui, &resumed, store_for_offer);
}

/// Yanıtlanmamış öneri varsa bu açılışta sürdürür.
fn resume_offer(ui: &AppWindow, offer: &Rc<Offer>, store: Sender<StoreJob>) {
    let (done, wait) = oneshot::channel::<bool>();
    let _ = store.send(Box::new(move |st| {
        let _ = done.send(st.get(keys::ACCOUNT_IMPORT_OFFER).unwrap_or(false));
    }));
    let weak = ui.as_weak();
    let offer = offer.clone();
    let _ = slint::spawn_local(async move {
        if wait.await == Ok(true)
            && let Some(ui) = weak.upgrade()
        {
            offer.wait(&ui);
        }
    });
}

/// "İptal": süren okuma ya da aktarma durdurulur. Okuma iptalinde beğenilenleri okuyacak
/// arka plan işi de durur (liste yanıtı o sırada gelmiş olabilir).
fn cancel_library(ui: &AppWindow, cancel: &Cancel, likes: &Likes) {
    let dialog = ui.global::<AccountLibraryState>();
    let phase = dialog.get_phase();
    if !matches!(
        phase,
        AccountLibraryPhase::Loading | AccountLibraryPhase::Fetching
    ) {
        return;
    }
    dialog.set_phase(AccountLibraryPhase::Cancelling);
    cancel.request();
    if phase == AccountLibraryPhase::Loading {
        likes.stop();
    }
}

fn clear_dialog(dialog: &AccountLibraryState) {
    dialog.set_rows(ModelRc::default());
    dialog.set_liked_count(-1);
    dialog.set_liked_checked(false);
    dialog.set_selected_lists(0);
    dialog.set_diagnostics("".into());
    dialog.set_offer_web(false);
}

fn sign_in(ui: &AppWindow) {
    let state = ui.global::<AccountState>();
    if state.get_signing_in() || state.get_signing_out() || state.get_tv_signed_in() {
        return;
    }
    let Some(meta) = meta() else {
        state.set_message(t(READY_ERROR).into());
        return;
    };
    state.set_message("".into());
    state.set_code_copied(false);
    state.set_signing_in(true);
    let (task, stop) = CodeLoginTask::start();
    let yt = meta.yt.clone();
    meta.spawn(async move {
        let restored = |caps| on_current_ui(move |ui| show_restored(ui, caps));
        let result = code_sign_in(&yt, stop, restored).await;
        let caps = yt.capabilities();
        // Bundan sonra kurulan arayüz sonucu yeteneklerden görür.
        let cancelled = task.finish();
        on_current_ui(move |ui| finish_code_sign_in(ui, result, caps, cancelled));
    });
}

/// Kod girişinin arka plan işi. `None`: hata yok (giriş tamamlandı ya da vazgeçildi).
async fn code_sign_in(
    yt: &YtMusic,
    mut stop: oneshot::Receiver<()>,
    restored: impl FnOnce(AccountCaps),
) -> Option<WebResult> {
    let failed = |e: ProviderError| {
        login_issue(&e)
            .unwrap_or_else(|| WebResult::Failed(account_error(e.kind, t("Giriş kodu alınamadı."))))
    };
    let ready = tokio::select! {
        biased;
        _ = &mut stop => return None,
        ready = reread_store(yt, restored) => ready,
    };
    match ready {
        Err(e) => return Some(failed(e)),
        // Depo okununca kod oturumu geri geldi: yeni kod istenmez.
        Ok(caps) if caps.authenticated_playback => return Some(WebResult::Restored),
        Ok(_) => {}
    }
    let started = tokio::select! {
        biased;
        _ = &mut stop => return None,
        started = yt.begin_login() => started,
    };
    match started {
        Err(e) => Some(failed(e)),
        Ok(code) => {
            if let Some(login) = code_login().as_mut() {
                login.code = Some(code);
            }
            on_current_ui(|ui| show_code_login(&ui.global::<AccountState>()));
            yt.finish_login_cancellable(async {
                let _ = stop.await;
            })
            .await
            .err()
            .map(tv_login_error)
        }
    }
}

/// Kod girişinin sonucunu o an açık olan arayüze yazar. `was_cancelled`: arayüz yeniden
/// kurulduysa iptali yalnız süren giriş kaydı bilir.
fn finish_code_sign_in(
    ui: &AppWindow,
    result: Option<WebResult>,
    caps: AccountCaps,
    was_cancelled: bool,
) {
    let state = ui.global::<AccountState>();
    let cancelled = was_cancelled || state.get_cancelling();
    state.set_code("".into());
    state.set_code_copied(false);
    state.set_verification_url("".into());
    set_caps(ui, caps);
    state.set_message("".into());
    state.set_signing_in(false);
    state.set_cancelling(false);
    let (result, unrevoked) = match result {
        Some(WebResult::Unrevoked(issue)) => (Some(*issue), true),
        result => (result, false),
    };
    match result {
        Some(WebResult::SessionLost) => session_lost(&state),
        Some(WebResult::Unconfirmed) => unconfirmed_session(&state),
        Some(WebResult::Failed(message)) if !cancelled => state.set_message(message.into()),
        None if state.get_tv_signed_in() => announce_sign_in(&state, cancelled),
        _ => {}
    }
    #[cfg(target_os = "linux")]
    if crate::linux_secrets::temporary()
        && state.get_tv_signed_in()
        && state.get_message().is_empty()
    {
        state.set_message(t(crate::linux_secrets::NOTICE).into());
    }
    // İptal edilen girişte de söylenir: Google tarafındaki yetki duruyor.
    if unrevoked {
        let base = state.get_message();
        let message = if base.is_empty() {
            t("Giriş kaydedilmedi, ancak Google hesabındaki erişim kaldırılamadı.").to_string()
        } else {
            format!(
                "{base} {}",
                t("Google hesabındaki erişim de kaldırılamadı.")
            )
        };
        state.set_message(message.as_str().into());
        with_shell(|sh| sh.show_toast(&message));
    }
}

/// Girişten önce güvenli depoyu denetler. Açılışta okunamayan oturum geri geldiyse `restored`
/// onu bir kez arayüze verir. Dönüş: güncel yetenekler.
async fn reread_store(
    yt: &YtMusic,
    restored: impl FnOnce(AccountCaps),
) -> Result<AccountCaps, ProviderError> {
    let accounts = |c: AccountCaps| (c.authenticated_playback, c.library);
    let before = accounts(yt.capabilities());
    yt.ready_to_sign_in().await?;
    let caps = yt.capabilities();
    if accounts(caps) != before {
        restored(caps);
    }
    Ok(caps)
}

/// Geri gelen oturum yeni giriş değildir: aktarma önerilmez.
fn show_restored(ui: &AppWindow, caps: AccountCaps) {
    set_caps(ui, caps);
    with_pages(|p| p.home_account_changed());
}

fn web_login_error(e: ProviderError) -> WebResult {
    login_issue(&e).unwrap_or_else(|| {
        WebResult::Failed(account_error(
            e.kind,
            t("Giriş tamamlanamadı. Tekrar dene ya da kodla giriş yap."),
        ))
    })
}

/// Tarayıcı penceresinden önce: saklanamayacak bir giriş ya da zaten geri gelmiş kitaplık
/// oturumu için pencere açılmaz (`Some`).
async fn before_web_window(yt: &YtMusic, restored: impl FnOnce(AccountCaps)) -> Option<WebResult> {
    match reread_store(yt, restored).await {
        Err(e) => Some(web_login_error(e)),
        Ok(caps) if caps.library => Some(WebResult::Restored),
        Ok(_) => None,
    }
}

fn login_issue(e: &ProviderError) -> Option<WebResult> {
    match flowy_ytmusic::auth::split_unrevoked(&e.message).0 {
        flowy_ytmusic::auth::SESSION_LOST => Some(WebResult::SessionLost),
        flowy_ytmusic::auth::SESSION_UNCONFIRMED => Some(WebResult::Unconfirmed),
        flowy_ytmusic::auth::ACCOUNT_MISMATCH => Some(WebResult::Failed(t(
            "Hesaplar farklı. Önceki oturum korundu. Aynı hesapla giriş yap.",
        ))),
        _ => None,
    }
}

fn tv_login_error(e: ProviderError) -> WebResult {
    let issue = login_issue(&e).unwrap_or_else(|| {
        WebResult::Failed(match e.kind {
            ErrorKind::Auth | ErrorKind::Timeout => {
                t("Kod onaylanamadı veya süresi doldu. Tekrar dene.")
            }
            kind => account_error(kind, t("Giriş tamamlanamadı.")),
        })
    });
    if flowy_ytmusic::auth::split_unrevoked(&e.message).1 {
        WebResult::Unrevoked(Box::new(issue))
    } else {
        issue
    }
}

fn announce_sign_in(state: &AccountState, cancelled: bool) {
    if cancelled {
        // İptal geç kaldı, oturum saklandı: aktarma önerilmez ama hesap değişti.
        with_pages(|p| p.home_account_changed());
    } else {
        state.invoke_signed_in_now();
    }
}

/// Google'ın giriş sayfasını ayrı süreçte açar ve dönen oturumu güvenli depoya yazar.
fn web_sign_in(ui: &AppWindow, stop: &WebStop, root: PathBuf) {
    let state = ui.global::<AccountState>();
    if state.get_signing_in() || state.get_signing_out() || state.get_web_signed_in() {
        return;
    }
    let Some(meta) = meta() else {
        state.set_message(t(READY_ERROR).into());
        return;
    };
    state.set_message("".into());
    state.set_web_signing_in(true);
    state.set_signing_in(true);
    let gate = stop.start();
    let language = crate::i18n::active();
    let weak = ui.as_weak();
    let yt = meta.yt.clone();
    let restored_ui = weak.clone();
    meta.spawn(async move {
        let restored = |caps| {
            let _ = restored_ui.upgrade_in_event_loop(move |ui| show_restored(&ui, caps));
        };
        let result = match before_web_window(&yt, restored).await {
            Some(result) => result,
            None => {
                let (done, wait) = oneshot::channel();
                // Kendi iş parçacığı: uygulama kapanırken beklenmez, süreç bitince pencere de
                // kapanır.
                let window = gate.clone();
                std::thread::spawn(move || {
                    let _ = done.send(web_login::run(&root, language, || window.is_cancelled()));
                });
                match wait.await.unwrap_or(Outcome::Failed(Failure::Window)) {
                    // İptal doğrulama sırasında da kazanabilir: o zaman hiçbir şey saklanmaz.
                    Outcome::Cookies(cookies) => {
                        match yt.import_cookie(cookies.as_text(), &gate).await {
                            Ok(()) => WebResult::SignedIn,
                            Err(e) => web_login_error(e),
                        }
                    }
                    Outcome::Cancelled => WebResult::Cancelled,
                    Outcome::Failed(Failure::Runtime) => WebResult::NoRuntime,
                    Outcome::Failed(why) => WebResult::Failed(web_failure(why)),
                }
            }
        };
        let caps = yt.capabilities();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let state = ui.global::<AccountState>();
            set_caps(&ui, caps);
            state.set_signing_in(false);
            state.set_web_signing_in(false);
            let cancelled = state.get_cancelling();
            state.set_cancelling(false);
            match result {
                WebResult::SignedIn => announce_sign_in(&state, cancelled),
                WebResult::SessionLost => session_lost(&state),
                WebResult::Unconfirmed => unconfirmed_session(&state),
                // Yalnız kod girişi belirteç alır.
                WebResult::Cancelled | WebResult::Restored | WebResult::Unrevoked(_) => {}
                _ if cancelled => {}
                WebResult::Failed(message) => {
                    state.set_message(message.into());
                    with_shell(|sh| sh.show_toast(message));
                }
                WebResult::NoRuntime => {
                    let message = if state.get_tv_signed_in() {
                        t(
                            "Bu giriş için gereken Microsoft Edge WebView2 bu bilgisayarda yok. Microsoft'un sitesinden kurup tekrar deneyebilirsin.",
                        )
                    } else {
                        state.invoke_sign_in();
                        t(
                            "Bu giriş için gereken Microsoft Edge WebView2 bu bilgisayarda yok; kodla giriş açıldı.",
                        )
                    };
                    state.set_message(message.into());
                    with_shell(|sh| sh.show_toast(message));
                }
            }
        });
    });
}

const UNCONFIRMED: &str =
    mark("Oturumun silindiği doğrulanamadı. Flowy’yi yeniden açınca oturum geri gelebilir.");

fn unconfirmed_session(state: &AccountState) {
    with_pages(|p| p.home_account_changed());
    let message = t(UNCONFIRMED);
    state.set_message(message.into());
    with_shell(|sh| sh.show_toast(message));
}

/// Çıkıştan sonra gösterilecek ileti; boşsa her şey temizlendi.
fn sign_out_message(error: Option<&ProviderError>, cache_cleared: bool) -> String {
    use flowy_ytmusic::auth::{REVOKE_FAILED, SESSION_UNCONFIRMED, split_unrevoked};
    let (base, unrevoked) = error.map_or(("", false), |e| split_unrevoked(&e.message));
    let message = match error {
        Some(_) if base == SESSION_UNCONFIRMED => t(UNCONFIRMED),
        Some(e) if e.kind == ErrorKind::Internal => t("Oturum kapatılamadı. Tekrar dene."),
        Some(_) if base == REVOKE_FAILED => {
            t("Oturum kapandı, ancak Google hesabındaki erişim kaldırılamadı.")
        }
        Some(_) => t("Oturum kapandı, ancak güvenli depoda bir kalıntı silinemedi."),
        None if !cache_cleared => return t("Oturum kapandı. Önbellek temizlenemedi.").to_string(),
        None => return String::new(),
    };
    let mut message = message.to_string();
    // Depo hatası sunucu iptal hatasını, oturum hatası önbellek hatasını gizlemesin.
    if unrevoked {
        message = format!(
            "{message} {}",
            t("Google hesabındaki erişim de kaldırılamadı.")
        );
    }
    if !cache_cleared {
        message = format!("{message} {}", t("Önbellek temizlenemedi."));
    }
    message
}

fn show_sign_out_result(state: &AccountState, error: Option<&ProviderError>, cache_cleared: bool) {
    let message = sign_out_message(error, cache_cleared);
    use flowy_ytmusic::auth::{SESSION_UNCONFIRMED, split_unrevoked};
    if matches!(error, Some(e) if split_unrevoked(&e.message).0 == SESSION_UNCONFIRMED) {
        with_shell(|sh| sh.show_toast(&message));
    }
    state.set_message(message.into());
    if still_signed_in(error) {
        return;
    }
    with_pages(|p| p.home_account_changed());
}

/// Çıkış, yerel oturuma dokunmadan mı başarısız oldu?
fn still_signed_in(error: Option<&ProviderError>) -> bool {
    matches!(error, Some(e) if e.kind == ErrorKind::Internal)
}

fn session_lost(state: &AccountState) {
    with_pages(|p| p.home_account_changed());
    show_session_lost(state);
}

pub(super) fn show_session_lost(state: &AccountState) {
    let message = t("Önceki oturum geri yüklenemedi. Tekrar giriş yap.");
    state.set_message(message.into());
    with_shell(|sh| sh.show_toast(message));
}

enum WebResult {
    SignedIn,
    /// Depo yeniden okununca eski oturum geri geldi; yeni giriş yapılmadı.
    Restored,
    SessionLost,
    Unconfirmed,
    Cancelled,
    NoRuntime,
    Failed(&'static str),
    /// Saklanmayan kod girişinde sunucudaki erişim de kaldırılamadı.
    Unrevoked(Box<WebResult>),
}

fn web_failure(why: Failure) -> &'static str {
    match why {
        Failure::Blocked => t(
            "Bu hesabın girişi Flowy'nin izin vermediği bir sayfaya yönlendi. Kodla giriş yapabilirsin.",
        ),
        Failure::TimedOut => t("Giriş penceresi çok uzun süre açık kaldı. Tekrar dene."),
        Failure::Window | Failure::Runtime => t(WEB_WINDOW_ERROR),
    }
}

fn open_verification(ui: &AppWindow) {
    let state = ui.global::<AccountState>();
    if !state.get_signing_in() || state.get_cancelling() {
        return;
    }
    let Ok(url) = validate_verification_url(&state.get_verification_url()) else {
        state.set_message(t("Doğrulama bağlantısı açılamadı.").into());
        return;
    };
    let Some(meta) = meta() else {
        state.set_message(t(READY_ERROR).into());
        return;
    };
    state.set_message("".into());
    let weak = ui.as_weak();
    meta.spawn(async move {
        if !tokio::task::spawn_blocking(move || launch_browser(&url))
            .await
            .unwrap_or(false)
        {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let state = ui.global::<AccountState>();
                if !state.get_verification_url().is_empty() {
                    state.set_message(t("Varsayılan tarayıcı açılamadı.").into());
                }
            });
        }
    });
}

#[cfg(windows)]
pub(crate) fn launch_browser(url: &str) -> bool {
    use std::ptr::null;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let operation: Vec<_> = "open".encode_utf16().chain([0]).collect();
    let url: Vec<_> = url.encode_utf16().chain([0]).collect();
    // Diziler çağrı boyunca geçerli UTF-16 C dizeleridir; diğer argümanlar isteğe bağlı.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            url.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        ) as isize
            > 32
    }
}

/// Android: `Intent.ACTION_VIEW` (yalnız http/https; bkz. `android_platform::open_url`).
#[cfg(target_os = "android")]
pub(crate) fn launch_browser(url: &str) -> bool {
    crate::android_platform::open_url(url)
}

#[cfg(not(any(windows, target_os = "android")))]
pub(crate) fn launch_browser(url: &str) -> bool {
    use std::process::{Command, Stdio};

    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn sign_out(ui: &AppWindow, store: Sender<StoreJob>) {
    let state = ui.global::<AccountState>();
    if !(state.get_signed_in() || state.get_sign_out_pending())
        || state.get_signing_out()
        || state.get_signing_in()
        || ui.global::<AccountLibraryState>().get_open()
    {
        return;
    }
    let Some(meta) = meta() else {
        state.set_message(t(READY_ERROR).into());
        return;
    };
    state.set_signing_out(true);
    state.set_message("".into());
    let weak = ui.as_weak();
    let yt = meta.yt.clone();
    meta.spawn(async move {
        let logout = yt.logout().await;
        let caps = yt.capabilities();
        let cache_cleared = if still_signed_in(logout.as_ref().err()) {
            true
        } else {
            let (done, wait) = oneshot::channel();
            let _ = store.send(Box::new(move |st| {
                let _ = done.send(st.cache_clear().is_ok());
            }));
            wait.await.unwrap_or(false)
        };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            set_caps(&ui, caps);
            let state = ui.global::<AccountState>();
            state.set_signing_out(false);
            show_sign_out_result(&state, logout.as_ref().err(), cache_cleared);
        });
    });
}

fn load_library(ui: &AppWindow, cancel: &Cancel, likes: &Likes, cache: &LikedCache) {
    let dialog = ui.global::<AccountLibraryState>();
    if !dialog.get_open() || dialog.get_phase() != AccountLibraryPhase::Idle {
        return;
    }
    let generation = likes.stop();
    clear_dialog(&dialog);
    *cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    dialog.set_retry(false);
    let Some(meta) = meta() else {
        dialog.set_message(t(READY_ERROR).into());
        dialog.set_retry(true);
        return;
    };
    let caps = meta.yt.capabilities();
    if !caps.library && !caps.authenticated_playback {
        dialog.set_message(t(LIBRARY_REQUIRED).into());
        return;
    }
    let cookie_library = caps.library;
    let web_offer = !cookie_library && ui.global::<AccountState>().get_web_available();
    dialog.set_message(t("Kitaplık okunuyor…").into());
    dialog.set_phase(AccountLibraryPhase::Loading);
    let stop = cancel.start();
    let likes_stop = likes.cancel.start();
    let live = likes.generation.clone();
    let weak = ui.as_weak();
    let yt = meta.yt.clone();
    let cache = cache.clone();
    meta.spawn(async move {
        let work = profile_sync::with_backoff(profile_sync::RATE_BACKOFF, || async {
            if cookie_library {
                yt.library_playlists().await.map(|playlists| Lists {
                    note: playlists.is_empty().then(|| t(NO_WEB_LISTS)),
                    playlists,
                    diagnostics: None,
                })
            } else {
                yt.tv_account_library()
                    .await
                    .map(|library| tv_lists(library, web_offer))
            }
        });
        let result = tokio::select! {
            biased;
            _ = stop => None,
            result = work => Some(result),
        };
        let caps = yt.capabilities();
        let lists_ok = matches!(result, Some(Ok(_)));
        let note = match &result {
            Some(Ok(lists)) => lists.note,
            _ => None,
        };
        let unread = matches!(&result, Some(Ok(lists)) if lists.diagnostics.is_some());
        let shown = weak.clone();
        let _ = shown.upgrade_in_event_loop(move |ui| {
            show_lists(&ui, result, caps, cookie_library);
        });
        if !lists_ok {
            return;
        }
        // Listeler görünür ve seçilebilir; beğeniler arka planda okunur.
        let progress_ui = weak.clone();
        let progress_live = live.clone();
        let liked = tokio::select! {
            biased;
            _ = likes_stop => return,
            liked = profile_sync::fetch_liked(&*yt, profile_sync::RATE_BACKOFF, move |n| {
                let live = progress_live.clone();
                let _ = progress_ui.upgrade_in_event_loop(move |ui| {
                    let dialog = ui.global::<AccountLibraryState>();
                    if live.load(Ordering::SeqCst) == generation
                        && dialog.get_phase() == AccountLibraryPhase::Idle
                    {
                        dialog.set_message(tn("Beğenilenler okunuyor… {n} şarkı", n).into());
                    }
                });
            }) => liked,
        };
        let caps = yt.capabilities();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if live.load(Ordering::SeqCst) != generation {
                return;
            }
            set_caps(&ui, caps);
            apply_liked(&ui, liked, note, unread, &cache);
        });
    });
}

/// Liste okumasının sonucunu pencereye yansıtır. `caps`: okumadan sonraki yetenekler.
fn show_lists(
    ui: &AppWindow,
    result: Option<Result<Lists, ProviderError>>,
    caps: AccountCaps,
    cookie_library: bool,
) {
    let dialog = ui.global::<AccountLibraryState>();
    set_caps(ui, caps);
    let cancelled = dialog.get_phase() == AccountLibraryPhase::Cancelling;
    // Web oturumu yoksa (hiç olmadı ya da süresi doldu) liste çıkmadığında, okunamadığında
    // ya da oturum reddedildiğinde YouTube Music girişi önerilir.
    let suggest_web = !cancelled
        && !caps.library
        && ui.global::<AccountState>().get_web_available()
        && match &result {
            Some(Ok(lists)) => lists.playlists.is_empty() || lists.diagnostics.is_some(),
            Some(Err(e)) => !matches!(
                e.kind,
                ErrorKind::Network | ErrorKind::Timeout | ErrorKind::RateLimited
            ),
            None => false,
        };
    let cancelled_message = || (vec![], t("Kitaplık okuma iptal edildi."), true);
    let (rows, message, retry) = match result {
        _ if cancelled => cancelled_message(),
        None => cancelled_message(),
        Some(Ok(lists)) => {
            dialog.set_diagnostics(lists.diagnostics.unwrap_or_default().into());
            (
                library_rows(lists.playlists),
                lists.note.unwrap_or(t("Beğenilenler okunuyor…")),
                false,
            )
        }
        Some(Err(e)) if e.kind == ErrorKind::Auth => (
            vec![],
            t(LIBRARY_SESSION_ERROR),
            // Web oturumu düştüyse tekrar deneme kodla girişten okur.
            cookie_library && caps.authenticated_playback,
        ),
        Some(Err(e)) => (
            vec![],
            account_error(e.kind, t("Çalma listeleri alınamadı.")),
            true,
        ),
    };
    dialog.set_rows(ModelRc::new(VecModel::from(rows)));
    refresh_selected(&dialog);
    dialog.set_offer_web(suggest_web);
    dialog.set_retry(retry);
    dialog.set_message(message.into());
    dialog.set_phase(AccountLibraryPhase::Idle);
}

/// Arka planda okunan beğenilerin sonucunu penceresine yansıtır.
fn apply_liked(
    ui: &AppWindow,
    liked: Result<Fetched, flowy_plugin_api::ProviderError>,
    note: Option<&'static str>,
    unread: bool,
    cache: &LikedCache,
) {
    let dialog = ui.global::<AccountLibraryState>();
    if !dialog.get_open() {
        return;
    }
    let idle = dialog.get_phase() == AccountLibraryPhase::Idle;
    let say = |text: &str, retry: bool| {
        if idle {
            dialog.set_message(text.into());
            dialog.set_retry(retry);
        }
    };
    match liked {
        Ok(liked) => {
            let empty = liked.tracks.is_empty();
            dialog.set_liked_count(i32::try_from(liked.tracks.len()).unwrap_or(i32::MAX));
            dialog.set_liked_checked(!empty);
            *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(liked);
            // Okunamayan listeler "hesabın boş" diye gösterilmez.
            if empty && !unread && dialog.get_rows().row_count() == 0 {
                say(t("Hesabında aktarılabilecek bir şey bulunamadı."), false);
            } else {
                say(note.unwrap_or(""), false);
            }
        }
        Err(e) if e.kind == ErrorKind::Auth => {
            if idle {
                clear_dialog(&dialog);
                say(t(LIBRARY_SESSION_ERROR), false);
            }
        }
        // Okunamayan listelerin açıklaması (ve tanı düğmesinin nedeni) ekranda kalır.
        Err(e) if unread && dialog.get_rows().row_count() == 0 => {
            say(
                note.unwrap_or(""),
                e.message != profile_sync::LIKED_VIDEOS_ONLY,
            );
        }
        Err(e) if e.message == profile_sync::LIKED_VIDEOS_ONLY => {
            say(t(profile_sync::LIKED_VIDEOS_ONLY), false);
        }
        Err(_) => say(
            t("Beğenilenler okunamadı. Çalma listelerini yine aktarabilirsin."),
            true,
        ),
    }
}

fn refresh_selected(dialog: &AccountLibraryState) {
    let rows = dialog.get_rows();
    let n = (0..rows.row_count())
        .filter(|&i| rows.row_data(i).is_some_and(|r| r.checked))
        .count();
    dialog.set_selected_lists(i32::try_from(n).unwrap_or(i32::MAX));
}

fn toggle_row(ui: &AppWindow, index: i32) {
    let dialog = ui.global::<AccountLibraryState>();
    if dialog.get_phase() != AccountLibraryPhase::Idle {
        return;
    }
    let Ok(index) = usize::try_from(index) else {
        return;
    };
    let rows = dialog.get_rows();
    if let Some(mut row) = rows.row_data(index) {
        row.checked = !row.checked;
        rows.set_row_data(index, row);
        refresh_selected(&dialog);
    }
}

/// "Aktar": seçili çalma listelerini okur, beğenilenlerle birlikte yerel kitaplığa katar.
fn start_import(ui: &AppWindow, cancel: &Cancel, cache: &LikedCache, store: Sender<StoreJob>) {
    let dialog = ui.global::<AccountLibraryState>();
    if !dialog.get_open() || dialog.get_phase() != AccountLibraryPhase::Idle {
        return;
    }
    let liked = if dialog.get_liked_checked() && dialog.get_liked_count() >= 0 {
        cache.lock().unwrap_or_else(|e| e.into_inner()).clone()
    } else {
        None
    };
    let rows = dialog.get_rows();
    let selected: Vec<(String, String)> = (0..rows.row_count())
        .filter_map(|i| rows.row_data(i))
        .filter(|r| r.checked)
        .map(|r| (r.id.to_string(), r.title.to_string()))
        .collect();
    if liked.is_none() && selected.is_empty() {
        dialog.set_message(t("Aktarılacak bir şey seçilmedi.").into());
        return;
    }
    let Some(meta) = meta() else {
        dialog.set_message(t(READY_ERROR).into());
        return;
    };
    dialog.set_message(
        if selected.is_empty() {
            t("Beğenilenler kaydediliyor…")
        } else {
            t("Çalma listeleri alınıyor…")
        }
        .into(),
    );
    dialog.set_phase(AccountLibraryPhase::Fetching);
    let stop = cancel.start();
    let weak = ui.as_weak();
    let yt = meta.yt.clone();
    let want_lists = !selected.is_empty();
    let want_liked = liked.is_some();
    meta.spawn(async move {
        let step_ui = weak.clone();
        let step = move |index: usize, total: usize, n: usize| {
            let _ = step_ui.upgrade_in_event_loop(move |ui| {
                let dialog = ui.global::<AccountLibraryState>();
                if dialog.get_phase() == AccountLibraryPhase::Fetching {
                    let text = if n == 0 {
                        tf(
                            "Liste {index}/{total} alınıyor…",
                            &[("index", &(index + 1)), ("total", &total)],
                        )
                    } else {
                        tf(
                            "Liste {index}/{total}: {n} şarkı alındı…",
                            &[("index", &(index + 1)), ("total", &total), ("n", &n)],
                        )
                    };
                    dialog.set_message(text.into());
                }
            });
        };
        let mut summary = Summary::default();
        // Listeler okunurken kaydedilir: yarıda kalan aktarım bitirdiğini korur.
        let run = async {
            if let Some(liked) = liked {
                let merged = store_call(&store, move |st| {
                    let mut s = Summary::default();
                    profile_sync::merge_liked(st, &liked, &mut s).map(|()| s)
                })
                .await;
                match merged {
                    Some(Ok(s)) => {
                        summary.likes_added = s.likes_added;
                        summary.likes_existing = s.likes_existing;
                        summary.likes_removed_locally = s.likes_removed_locally;
                        summary.partial |= s.partial;
                    }
                    _ => return Err(None),
                }
            }
            let skip = store_call(&store, |st| {
                st.yt_import_done(profile_sync::RESUME_MAX_AGE_SECS)
                    .unwrap_or_default()
            })
            .await
            .unwrap_or_default();
            let saver = store.clone();
            profile_sync::import_lists(
                &*yt,
                &selected,
                &skip,
                profile_sync::LIST_PACE,
                profile_sync::RATE_BACKOFF,
                step,
                |list| {
                    let saver = saver.clone();
                    async move {
                        store_call(&saver, move |st| profile_sync::save_list(st, &list))
                            .await
                            .unwrap_or_else(|| Err(anyhow::anyhow!("kayıt işçisi yanıt vermedi")))
                    }
                },
                &mut summary,
            )
            .await
            .map_err(|e| Some(e.kind))
        };
        let result = tokio::select! {
            biased;
            _ = stop => None,
            result = run => Some(result),
        };
        let caps = yt.capabilities();
        // Temiz biten aktarım ilerleme kaydını siler; yarım kalan bir sonrakine devredilir.
        if matches!(result, Some(Ok(()))) && summary.clean() {
            let _ = store_call(&store, |st| st.yt_import_clear_done()).await;
        }
        let resume = if summary.changed() || summary.lists_current > 0 || summary.lists_resumed > 0
        {
            t(" Bitenler kaydedildi; Aktar kaldığı yerden devam eder.")
        } else {
            ""
        };
        let _ = weak.upgrade_in_event_loop(move |ui| {
            set_caps(&ui, caps);
            let dialog = ui.global::<AccountLibraryState>();
            if summary.changed() {
                with_pages(|p| p.after_profile_import());
            }
            match result {
                Some(Ok(())) => {
                    let message = summary.message(want_liked, want_lists);
                    with_shell(|sh| sh.show_toast(&message));
                    import_succeeded(&ui, &message);
                }
                Some(Err(Some(ErrorKind::Auth))) => {
                    clear_dialog(&dialog);
                    dialog.set_retry(false);
                    finish_import(&ui, &format!("{}{resume}", t(LIBRARY_SESSION_ERROR)));
                }
                Some(Err(Some(kind))) => {
                    let text = account_error(kind, t("Çalma listeleri alınamadı."));
                    finish_import(&ui, &format!("{text}{resume}"));
                }
                Some(Err(None)) => {
                    finish_import(&ui, t("Aktarım kaydedilemedi. Tekrar dene."));
                }
                None => finish_import(
                    &ui,
                    &tf("Aktarım iptal edildi.{resume}", &[("resume", &resume)]),
                ),
            }
        });
    });
}

/// Hatasız biten aktarım öneriyi de yanıtlar: "Kapat"a basılmadan çıkılsa da yeniden açılmaz.
fn import_succeeded(ui: &AppWindow, message: &str) {
    ui.global::<AccountLibraryState>().invoke_imported();
    finish_import(ui, message);
}

fn finish_import(ui: &AppWindow, message: &str) {
    let dialog = ui.global::<AccountLibraryState>();
    dialog.set_message(message.into());
    dialog.set_phase(AccountLibraryPhase::Idle);
}

fn account_error(kind: ErrorKind, fallback: &'static str) -> &'static str {
    match kind {
        ErrorKind::Network | ErrorKind::Timeout => t("Bağlantı kurulamadı. Tekrar dene."),
        ErrorKind::RateLimited => t("Çok fazla istek gönderildi. Biraz sonra tekrar dene."),
        _ => fallback,
    }
}

fn library_rows(lists: Vec<PlaylistSummary>) -> Vec<AccountLibraryRow> {
    // Beğenilenler ayrı satırdır; listeler arasında ikinci kez görünmez.
    let mut seen: HashSet<String> = LIKED_IDS.iter().map(|id| (*id).to_owned()).collect();
    lists
        .into_iter()
        .filter_map(|p| {
            if p.id.is_empty() || !seen.insert(p.id.clone()) {
                return None;
            }
            Some(AccountLibraryRow {
                id: p.id.into(),
                title: playlist_name(&p.title).into(),
                detail: p
                    .track_count
                    .map(|n| tn("{n} şarkı", n as usize))
                    .unwrap_or_default()
                    .into(),
                checked: true,
            })
        })
        .collect()
}

fn playlist_name(title: &str) -> String {
    let cleaned = safe_text(title, usize::MAX);
    let title = cleaned.trim();
    if title.is_empty() {
        t("YouTube Music listesi").into()
    } else {
        title.chars().take(DISPLAY_MAX_CHARS).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_dialog_never_opens_over_another_modal() {
        assert!(may_open_library(true, false, false));
        assert!(!may_open_library(false, false, false));
        assert!(!may_open_library(true, true, false));
        assert!(!may_open_library(true, false, true));
    }

    #[test]
    fn unreadable_lists_are_not_reported_as_an_empty_account() {
        let library = |state| flowy_ytmusic::TvLibrary {
            playlists: vec![],
            note: None,
            state,
            diagnostics: "FEornek: 0 list(s) [tileRenderer×2]".into(),
        };
        let empty = tv_lists(library(TvLibraryState::Empty), true);
        assert_eq!(empty.note, Some(NO_TV_LISTS));
        assert!(empty.diagnostics.is_none());
        // Web girişi yoksa (telefon) metin olmayan bir düğmeden söz etmez.
        let unread = tv_lists(library(TvLibraryState::Unrecognized), false);
        assert_eq!(unread.note, Some(UNREAD_LISTS));
        let text = unread.diagnostics.unwrap();
        assert!(text.starts_with("Flowy ") && text.ends_with("[tileRenderer×2]"));
        assert_eq!(
            tv_lists(library(TvLibraryState::Unrecognized), true).note,
            Some(UNREAD_LISTS_WEB)
        );
    }

    #[test]
    fn an_unanswered_offer_is_saved_and_cleared_once() {
        let (tx, rx) = crossbeam_channel::unbounded::<StoreJob>();
        let st = flowy_store::Store::open_in_memory().unwrap();
        let offer = Offer::new(tx);
        offer.save(true);
        offer.pending.set(true);
        rx.try_iter().for_each(|job| job(&st));
        assert_eq!(st.get(keys::ACCOUNT_IMPORT_OFFER), Some(true));
        offer.answered();
        offer.answered();
        assert_eq!(rx.len(), 1);
        rx.try_iter().for_each(|job| job(&st));
        assert_eq!(st.get::<bool>(keys::ACCOUNT_IMPORT_OFFER), None);
    }

    fn window() -> AppWindow {
        i_slint_backend_testing::init_no_event_loop();
        new_window()
    }

    fn new_window() -> AppWindow {
        let ui = AppWindow::new().unwrap();
        // Çeviriler ilk bileşenle kaydolur.
        slint::select_bundled_translation("tr").unwrap();
        ui
    }

    #[test]
    fn cancellation_warning_and_account_mismatch_have_distinct_messages() {
        let error = ProviderError::new(ErrorKind::Other, flowy_ytmusic::auth::SESSION_UNCONFIRMED);
        assert!(matches!(tv_login_error(error), WebResult::Unconfirmed));
        let error = ProviderError::new(ErrorKind::Auth, flowy_ytmusic::auth::ACCOUNT_MISMATCH);
        assert!(
            matches!(tv_login_error(error), WebResult::Failed(message) if message.contains("Hesaplar farklı"))
        );
        let ui = window();
        let state = ui.global::<AccountState>();
        unconfirmed_session(&state);
        assert!(state.get_message().contains("geri gelebilir"));
        let error = ProviderError::new(ErrorKind::Other, flowy_ytmusic::auth::SESSION_UNCONFIRMED);
        show_sign_out_result(&state, Some(&error), false);
        let message = state.get_message();
        assert!(message.contains("geri gelebilir"));
        assert!(message.ends_with("Önbellek temizlenemedi."));
        show_sign_out_result(&state, None, true);
        assert!(state.get_message().is_empty());
        let other = |message: &str| ProviderError::new(ErrorKind::Other, message);
        let residue = sign_out_message(Some(&other(flowy_ytmusic::auth::SESSION_RESIDUE)), true);
        assert!(residue.contains("kalıntı"));
        let kept = sign_out_message(Some(&other(flowy_ytmusic::auth::REVOKE_FAILED)), false);
        assert!(kept.contains("Google hesabındaki") && kept.ends_with("Önbellek temizlenemedi."));
        assert!(still_signed_in(Some(&ProviderError::new(
            ErrorKind::Internal,
            "hazırlanamadı"
        ))));
        assert!(!still_signed_in(None) && !still_signed_in(Some(&other("x"))));
    }

    #[test]
    fn a_failed_revoke_reaches_the_user_as_one_message() {
        let unrevoked =
            |base: &str| ProviderError::new(ErrorKind::Auth, format!("{base} (+sunucu erişimi)"));
        let ui = window();
        let state = ui.global::<AccountState>();
        let finish = |error: ProviderError, cancelled| {
            let result = Some(tv_login_error(error));
            finish_code_sign_in(&ui, result, AccountCaps::default(), cancelled);
            state.get_message()
        };
        assert_eq!(
            finish(unrevoked("giriş iptal edildi"), true),
            "Giriş kaydedilmedi, ancak Google hesabındaki erişim kaldırılamadı."
        );
        let mismatch = finish(unrevoked(flowy_ytmusic::auth::ACCOUNT_MISMATCH), false);
        assert!(mismatch.starts_with("Hesaplar farklı"), "{mismatch}");
        assert!(mismatch.ends_with("erişim de kaldırılamadı."), "{mismatch}");
        let lost = finish(unrevoked(flowy_ytmusic::auth::SESSION_LOST), false);
        assert!(lost.starts_with("Önceki oturum") && lost.ends_with("erişim de kaldırılamadı."));

        for base in [
            flowy_ytmusic::auth::SESSION_UNCONFIRMED,
            flowy_ytmusic::auth::SESSION_RESIDUE,
        ] {
            let plain = sign_out_message(Some(&ProviderError::new(ErrorKind::Other, base)), true);
            assert_eq!(
                sign_out_message(Some(&unrevoked(base)), true),
                format!("{plain} Google hesabındaki erişim de kaldırılamadı.")
            );
        }
    }

    /// Android etkinliği kod girişi sürerken yeniden kurar.
    #[test]
    fn a_rebuilt_window_takes_over_the_running_code_login() {
        i_slint_backend_testing::init_no_event_loop();
        let build = || {
            let ui = new_window();
            let (tx, _rx) = crossbeam_channel::unbounded::<StoreJob>();
            install(&ui, tx, None);
            ui
        };
        let first = build();
        assert!(!first.global::<AccountState>().get_signing_in());
        let (task, mut stop) = CodeLoginTask::start();
        code_login().as_mut().unwrap().code = Some(DeviceCode {
            user_code: "ABCD-EFGH".into(),
            verification_url: "https://www.google.com/device".into(),
            expires_in_s: 1800,
        });
        drop(first);
        assert_eq!(
            stop.try_recv(),
            Err(oneshot::error::TryRecvError::Empty),
            "arayüzün kapanması girişi iptal etmez"
        );
        let second = build();
        let state = second.global::<AccountState>();
        assert!(state.get_signing_in() && !state.get_cancelling());
        assert_eq!(state.get_code(), "ABCD-EFGH");
        assert_eq!(
            state.get_verification_url(),
            "https://www.google.com/device"
        );
        state.invoke_cancel_login();
        assert_eq!(stop.try_recv(), Ok(()));
        let third = build();
        assert!(third.global::<AccountState>().get_cancelling());
        assert!(third.global::<AccountState>().get_code().is_empty());
        // Etkinlik, iptal edilen giriş biterken yeniden kurulur: iptali yeni arayüz bilmez.
        let cancelled = task.finish();
        assert!(cancelled);
        let fourth = build();
        let state = fourth.global::<AccountState>();
        assert!(!state.get_signing_in() && !state.get_cancelling());
        let offers = Rc::new(Cell::new(0));
        let count = offers.clone();
        state.on_signed_in_now(move || count.set(count.get() + 1));
        let tv = AccountCaps {
            authenticated_playback: true,
            ..Default::default()
        };
        finish_code_sign_in(
            &fourth,
            Some(WebResult::Failed("süresi doldu")),
            AccountCaps::default(),
            cancelled,
        );
        assert!(state.get_message().is_empty());
        finish_code_sign_in(&fourth, None, tv, cancelled);
        assert_eq!(offers.get(), 0);
        let (task, _stop) = CodeLoginTask::start();
        assert!(!task.finish());
    }

    /// Açılışta okunamayan, sonra okunabilen anahtar deposu.
    fn recovered_store(record: &str) -> (tempfile::TempDir, Arc<YtMusic>) {
        // Parça girdileri dahil hiçbir çağrı gerçek anahtar deposuna gitmez.
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        let entry = keyring::Entry::new("flowy-test", "oturum").unwrap();
        entry.set_password(record).unwrap();
        entry
            .get_credential()
            .downcast_ref::<keyring::mock::MockCredential>()
            .unwrap()
            .set_error(keyring::Error::NoStorageAccess("hata".into()));
        let dir = tempfile::tempdir().unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), entry).unwrap();
        assert_eq!(yt.capabilities(), AccountCaps::default());
        (dir, yt)
    }

    const WEB_RECORD: &str =
        r#"{"auth_cookie":{"cookie":"SAPISID=eski","session_index":"0","user_syncid":"123"}}"#;
    const TV_RECORD: &str = r#"{"oauth_token":{"access_token":"a","refresh_token":"r","expires_at":"2030-01-01T00:00:00Z"}}"#;
    #[tokio::test]
    async fn a_recovered_key_store_is_shown_before_a_web_window() {
        let shown = RefCell::new(Vec::new());
        let show = |caps: AccountCaps| shown.borrow_mut().push(caps);

        // Kitaplık oturumu geri geldi: pencere açılmaz.
        let (_dir, yt) = recovered_store(WEB_RECORD);
        assert!(matches!(
            before_web_window(&yt, show).await,
            Some(WebResult::Restored)
        ));
        assert!(shown.borrow().len() == 1 && shown.borrow()[0].library);

        // Yalnız kod oturumu geri geldi: pencere açılır, ama arayüz bunu önceden bilir.
        shown.borrow_mut().clear();
        let (_dir, yt) = recovered_store(TV_RECORD);
        assert!(before_web_window(&yt, show).await.is_none());
        assert_eq!(*shown.borrow(), [TV_ONLY]);
        // Değişiklik yoksa ana sayfa yeniden yenilenmez.
        assert!(before_web_window(&yt, show).await.is_none());
        assert_eq!(shown.borrow().len(), 1);
    }

    #[tokio::test]
    async fn a_recovered_key_store_ends_the_code_sign_in_without_a_new_code() {
        let shown = Cell::new(0);
        let (_dir, yt) = recovered_store(TV_RECORD);
        let (_stop, rx) = oneshot::channel();
        let result = code_sign_in(&yt, rx, |_| shown.set(shown.get() + 1)).await;
        assert!(matches!(result, Some(WebResult::Restored)));
        assert_eq!(shown.get(), 1);

        // Yalnız web geri geldi ve kullanıcı o sırada vazgeçti: oturum yine gösterilir.
        let (_dir, yt) = recovered_store(WEB_RECORD);
        let (stop, rx) = oneshot::channel();
        let mut stop = Some(stop);
        let result = code_sign_in(&yt, rx, |caps: AccountCaps| {
            assert!(caps.library);
            shown.set(shown.get() + 1);
            let _ = stop.take().map(|stop| stop.send(()));
        })
        .await;
        assert!(result.is_none());
        assert_eq!(shown.get(), 2);

        // Geri gelen oturum yeni giriş sayılmaz.
        let ui = window();
        let state = ui.global::<AccountState>();
        let offers = Rc::new(Cell::new(0));
        let count = offers.clone();
        state.on_signed_in_now(move || count.set(count.get() + 1));
        finish_code_sign_in(&ui, Some(WebResult::Restored), TV_ONLY, false);
        assert!(state.get_tv_signed_in() && state.get_message().is_empty());
        assert_eq!(offers.get(), 0);
    }

    /// Kaydı silinemeyen oturum görünmez, ama çıkış düğmesi yeniden denemek için kalır.
    #[test]
    fn an_unfinished_sign_out_keeps_its_button() {
        use i_slint_backend_testing::ElementHandle;
        let ui = window();
        ui.window().set_size(slint::LogicalSize::new(1280.0, 831.0));
        ui.show().unwrap();
        ui.global::<crate::AppState>()
            .set_page(crate::Page::Settings);
        let button = || {
            i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(1));
            ElementHandle::find_by_accessible_label(&ui, "Çıkış yap")
                .next()
                .is_some()
        };
        assert!(!button());
        set_caps(
            &ui,
            AccountCaps {
                sign_out_pending: true,
                ..Default::default()
            },
        );
        assert!(!ui.global::<AccountState>().get_signed_in());
        assert!(button());
    }

    #[test]
    fn lost_session_requires_a_new_login() {
        let error = ProviderError::new(ErrorKind::Other, flowy_ytmusic::auth::SESSION_LOST);
        assert!(matches!(tv_login_error(error), WebResult::SessionLost));
        let ui = window();
        let state = ui.global::<AccountState>();
        session_lost(&state);
        assert_eq!(
            state.get_message(),
            t("Önceki oturum geri yüklenemedi. Tekrar giriş yap.")
        );
    }

    #[test]
    fn late_cancel_does_not_offer_import() {
        let ui = window();
        let state = ui.global::<AccountState>();
        let offers = Rc::new(std::cell::Cell::new(0));
        let count = offers.clone();
        state.on_signed_in_now(move || count.set(count.get() + 1));
        announce_sign_in(&state, true);
        assert_eq!(offers.get(), 0);
        announce_sign_in(&state, false);
        assert_eq!(offers.get(), 1);
    }

    fn lists() -> Lists {
        Lists {
            playlists: vec![],
            note: Some(NO_WEB_LISTS),
            diagnostics: None,
        }
    }

    const TV_ONLY: AccountCaps = AccountCaps {
        authenticated_playback: true,
        library: false,
        sign_out_pending: false,
    };

    #[test]
    fn a_cancelled_read_offers_nothing_and_stops_the_liked_job() {
        let ui = window();
        let dialog = ui.global::<AccountLibraryState>();
        ui.global::<AccountState>().set_web_available(true);
        dialog.set_open(true);
        dialog.set_phase(AccountLibraryPhase::Loading);
        let (cancel, likes) = (Cancel::default(), Likes::default());
        let mut liked_stop = likes.cancel.start();
        let generation = likes.generation.load(Ordering::SeqCst);
        cancel_library(&ui, &cancel, &likes);
        assert!(
            liked_stop.try_recv().is_ok(),
            "beğenilen okuması durdurulmalı"
        );
        assert_ne!(likes.generation.load(Ordering::SeqCst), generation);
        // Liste yanıtı tam iptal anında geldi.
        show_lists(&ui, Some(Ok(lists())), TV_ONLY, false);
        assert!(!dialog.get_offer_web());
        assert!(dialog.get_retry());
        assert_eq!(dialog.get_message(), "Kitaplık okuma iptal edildi.");
        // Aynı yanıt iptal edilmeden gelseydi YouTube Music girişi önerilirdi.
        show_lists(&ui, Some(Ok(lists())), TV_ONLY, false);
        assert!(dialog.get_offer_web());
    }

    #[test]
    fn an_expired_web_session_offers_web_sign_in_and_a_tv_retry() {
        let ui = window();
        let dialog = ui.global::<AccountLibraryState>();
        ui.global::<AccountState>().set_web_available(true);
        let rejected = || Some(Err(ProviderError::new(ErrorKind::Auth, "reddedildi")));
        // İki oturum da vardı; web çerezinin süresi okuma sırasında doldu.
        show_lists(&ui, rejected(), TV_ONLY, true);
        assert!(dialog.get_offer_web() && dialog.get_retry());
        // Yalnız web oturumu: tekrar denemenin okuyacağı bir şey yok.
        show_lists(&ui, rejected(), AccountCaps::default(), true);
        assert!(dialog.get_offer_web() && !dialog.get_retry());
        // Kodla oturum reddedildiyse tekrar denemek aynı sonucu verir.
        show_lists(&ui, rejected(), TV_ONLY, false);
        assert!(dialog.get_offer_web() && !dialog.get_retry());
    }

    #[test]
    fn a_failed_liked_read_keeps_the_unreadable_lists_explanation() {
        let ui = window();
        let dialog = ui.global::<AccountLibraryState>();
        dialog.set_open(true);
        for (error, retry) in [
            (profile_sync::LIKED_VIDEOS_ONLY, false),
            ("ağ hatası", true),
        ] {
            dialog.set_message(UNREAD_LISTS.into());
            apply_liked(
                &ui,
                Err(ProviderError::new(ErrorKind::Other, error)),
                Some(UNREAD_LISTS),
                true,
                &LikedCache::default(),
            );
            assert_eq!(dialog.get_message(), UNREAD_LISTS);
            assert_eq!(dialog.get_retry(), retry);
        }
    }

    #[test]
    fn a_successful_import_answers_the_offer() {
        let ui = window();
        let (tx, rx) = crossbeam_channel::unbounded::<StoreJob>();
        let st = flowy_store::Store::open_in_memory().unwrap();
        install(&ui, tx, None);
        ui.global::<AccountState>().invoke_signed_in_now();
        rx.try_iter().for_each(|job| job(&st));
        assert_eq!(st.get(keys::ACCOUNT_IMPORT_OFFER), Some(true));
        // "Kapat"a basılmadan çıkılır.
        import_succeeded(&ui, "bitti");
        rx.try_iter().for_each(|job| job(&st));
        assert_eq!(st.get::<bool>(keys::ACCOUNT_IMPORT_OFFER), None);
    }

    #[test]
    fn device_and_year_overlays_count_as_modals() {
        let ui = window();
        let devices = ui.global::<crate::DevicesState>();
        let story = ui.global::<crate::StoryState>();
        let modal = || {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
            ui.global::<ModalState>().get_open()
        };
        assert!(!modal());
        devices.set_approval_open(true);
        assert!(modal());
        devices.set_approval_open(false);
        assert!(!modal());
        devices.set_mig_open(true);
        assert!(modal());
        devices.set_mig_open(false);
        assert!(!modal());
        story.set_slide(0);
        assert!(modal());
    }

    #[test]
    fn names_strip_bidi_and_cap_length() {
        let title = format!(" \u{202e}{} ", "ş".repeat(301));
        assert_eq!(playlist_name(&title), "ş".repeat(300));
        assert_eq!(playlist_name(" \u{2069} "), "YouTube Music listesi");
    }

    #[test]
    fn library_rows_leave_liked_out_and_start_selected() {
        let list = |id: &str, track_count| PlaylistSummary {
            provider: "ytmusic".into(),
            id: id.into(),
            title: " \u{202e}Konser ".into(),
            owner: None,
            thumbnails: vec![],
            track_count,
        };
        let rows = library_rows(vec![
            list("LM", None),
            list("LL", Some(4)),
            list("PL1", Some(0)),
            list("PL1", Some(7)),
            list("PL2", None),
        ]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "PL1");
        assert_eq!(rows[0].title, "Konser");
        assert_eq!(rows[0].detail, "0 şarkı");
        assert!(rows[0].checked && rows[1].checked);
        assert!(rows[1].detail.is_empty());
    }
}
