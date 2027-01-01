//! Android giriş noktası: masaüstü `main.rs` kablolamasının Windows'a özgü parçalar çıkarılmış hâli.
//!
//! Çekirdek (YouTube Music, ses motoru, denetleyici), sayfalar, görsel yükleyici ve depo gerçek
//! olarak bağlıdır. Android'de olmayanlar (tepsi, SMTC, güncelleyici, MCP, Discord, yt-dlp yedeği,
//! dosya pencereleri, yerel klasör taraması, mini oynatıcı) bağlanmaz; bu görevde telefon
//! yerleşimi de yoktur. Not: `wire_callbacks`, `spawn_store_worker`, `persist`, `cover_urls`
//! `main.rs`'ten kopyadır; ortaklaştırma sonraki işte yapılacak.

use std::path::PathBuf;
use std::sync::Arc;

use crossbeam_channel::{Sender, unbounded};
use slint::ComponentHandle;

use crate::bridge::{Shell, post, with_shell};
use crate::i18n::t;
use crate::images::ImageLoader;
use crate::meta::Meta;
use crate::pages::controller::{PagesCtl, post_pages, with_pages};
use crate::pages::settings::{
    CROSSFADE_KEY, NORMALIZE_KEY, apply_ui_prefs, load_ui_prefs, shell_prefs,
};
use crate::{AppState, AppWindow, DataDirs, StoreJob, data_dirs, keys, warn};
use flowy_audio::{AudioEngine, EngineConfig};
use flowy_core::{AppCommand, Controller, ControllerHandle, MediaCache, MediaOptions};
use flowy_lrclib::LrcLib;
use flowy_plugin_api::FallbackLyrics;
use flowy_store::Store;
use flowy_ytmusic::YtMusic;

/// Uygulamanın veri (`filesDir`) ve önbellek (`cacheDir`) klasörleri.
pub struct AndroidPaths {
    pub files_dir: PathBuf,
    pub cache_dir: PathBuf,
    /// Cihazın arayüz dilleri ("tr-TR" gibi), öncelik sırasıyla.
    pub locales: Vec<String>,
    /// Cihaz bölgesinin ülke kodu ("TR" gibi); bilinmiyorsa `None`.
    pub country: Option<String>,
}

/// Cihaz bölgesinin ülke kodu (`run` bir kez yazar); YouTube Music bölgesi buradan seçilir.
static DEVICE_COUNTRY: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

thread_local! {
    static UI: std::cell::RefCell<Option<slint::Weak<AppWindow>>> = const { std::cell::RefCell::new(None) };
}

#[allow(dead_code)]
fn sh_ui() -> Option<AppWindow> {
    UI.with(|u| u.borrow().as_ref().and_then(|w| w.upgrade()))
}

/// Süreç boyunca yaşayan çekirdek: etkinlik yok edilip yeniden yaratılsa da (ya da son uygulamalardan
/// kaydırılsa da) ön plan hizmeti sürdükçe çalar kesilmez; yeni etkinlik aynı çekirdeğe bağlanır.
enum CoreState {
    Idle,
    Starting,
    Ready(Core),
    /// Kapanıyor: eski denetleyici ve ses motoru tam bitene kadar yeni çekirdek başlamaz
    /// (istek [`PENDING_START`]'ta bekler ve kapanış bitince başlar).
    Stopping,
}

/// `start_core` argümanları (kapanış sürerken gelen başlatma isteği için saklanır).
struct StartArgs {
    store: Store,
    volume: f32,
    ytmusic_dir: PathBuf,
    media: Option<Arc<MediaCache>>,
    images_dir: PathBuf,
}

static PENDING_START: std::sync::Mutex<Option<StartArgs>> = std::sync::Mutex::new(None);

/// Çekirdek nesli: her kapatmada artar. Eski nesil çekirdeğin olay iş parçacığı, yeni nesle ait
/// medya oturumuna ya da arayüze olay iletmez.
static CORE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Core {
    handle: ControllerHandle,
    meta: Meta,
    store: Store,
    replay: Arc<std::sync::Mutex<Replay>>,
}

static CORE: std::sync::Mutex<CoreState> = std::sync::Mutex::new(CoreState::Idle);

fn core_lock() -> std::sync::MutexGuard<'static, CoreState> {
    CORE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Yeni arayüze yeniden gösterilecek son durum olayları (arayüz yokken kaçanlar için).
#[derive(Default)]
struct Replay {
    events: Vec<(u8, flowy_core::CoreEvent)>,
}

impl Replay {
    fn note(&mut self, ev: &flowy_core::CoreEvent) {
        use flowy_core::CoreEvent as E;
        let slot = match ev {
            E::StreamInfo(_) => 0,
            E::NowPlaying(_) => 1,
            E::QueueChanged { .. } => 2,
            E::Position { .. } => 3,
            E::Lyrics(_) => 4,
            E::AudioSettings(_) => 5,
            E::OfflineChanged(_) => 6,
            E::SleepTimerMode { .. } => 7,
            E::SleepTimerChanged(_) => 8,
            _ => return,
        };
        match self.events.iter_mut().find(|(k, _)| *k == slot) {
            Some(e) => e.1 = ev.clone(),
            None => {
                self.events.push((slot, ev.clone()));
                self.events.sort_by_key(|(k, _)| *k);
            }
        }
    }

    fn snapshot(&self) -> Vec<flowy_core::CoreEvent> {
        self.events.iter().map(|(_, e)| e.clone()).collect()
    }
}

thread_local! {
    /// Bu arayüz (iş parçacığı) çekirdeğe bağlandı mı.
    static ATTACHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// UI iş parçacığında: hazır çekirdeği bu arayüze bağlar ve son durumu yeniden gösterir.
fn attach_ui() {
    if ATTACHED.with(|a| a.get()) {
        return;
    }
    let (handle, meta, replay) = match &*core_lock() {
        CoreState::Ready(c) => (
            c.handle.clone(),
            c.meta.clone(),
            c.replay
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .snapshot(),
        ),
        _ => return,
    };
    ATTACHED.with(|a| a.set(true));
    let h2 = handle.clone();
    with_pages(move |p| {
        p.set_meta(meta);
        p.set_handle(h2);
    });
    with_shell(move |sh| {
        sh.handle = Some(handle);
        if let Some(ui) = sh_ui() {
            ui.global::<AppState>().set_core_ready(true);
        }
    });
    for ev in replay {
        with_shell(|sh| sh.apply(ev));
    }
    drain_incoming();
}

// Son geçerli bağlantı soğuk başlangıçta çekirdeğin kurulmasına kadar bekler.
static INCOMING: std::sync::Mutex<Option<flowy_integrations::deep_link::DeepLink>> =
    std::sync::Mutex::new(None);

pub fn incoming_link(raw: &str, shared: bool) {
    use flowy_integrations::deep_link::{DeepLink, Kind, parse_shared_text};
    let link = if shared {
        parse_shared_text(raw)
    } else {
        DeepLink::parse(raw)
    };
    if let Some(link) = link.filter(|l| l.kind != Kind::Join) {
        *INCOMING.lock().unwrap_or_else(|e| e.into_inner()) = Some(link);
        let _ = slint::invoke_from_event_loop(drain_incoming);
    }
}

fn drain_incoming() {
    if !ATTACHED.with(|a| a.get()) {
        return;
    }
    if let Some(link) = INCOMING.lock().unwrap_or_else(|e| e.into_inner()).take() {
        with_pages(|p| p.open_deep_link(link));
    }
}

fn request_attach() {
    let _ = slint::invoke_from_event_loop(attach_ui);
}

/// Etkinlik de hizmet de yok: kuyruğu kaydet, çekirdeği kapat (ses motoru, ağ, oturum).
/// Durum geçişi ve "gerçekten boşta mı" denetimi aynı kilit altındadır: bu sırada yeni bir
/// etkinlik/hizmet geldiyse çekirdek kapatılmaz; kapanış sürerken gelen başlatma isteği
/// `Stopping` durumunda bekler.
fn shutdown_core() {
    let core = {
        let mut g = core_lock();
        if !crate::android_media::is_idle()
            || crate::pages::account_library::code_login_active()
            || !matches!(*g, CoreState::Ready(_))
        {
            return;
        }
        let CoreState::Ready(core) = std::mem::replace(&mut *g, CoreState::Stopping) else {
            return;
        };
        CORE_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        core
    };
    save_queue(&core.store, &core.handle);
    crate::auto_browse::set_store(None);
    crate::android_media::teardown();
    log::info!("çekirdek kapatılıyor (etkinlik ve hizmet yok)");
}

/// Süren kod girişi etkinlik olmadan da çekirdeği açık tutar (kullanıcı tarayıcıda onaylıyor);
/// bitince bekletilen kapanış yapılır. Kapanış bekleyebildiği için ağ iş parçacığında çalışmaz.
pub(crate) fn code_login_ended() {
    if crate::android_media::is_idle() {
        let _ = std::thread::Builder::new()
            .name("flowy-idle".into())
            .spawn(shutdown_core);
    }
}

/// Eski çekirdeğin olay iş parçacığı bitti: bekleyen başlatma varsa şimdi başlar, yoksa `Idle`.
fn core_stopped() {
    // Kilit sırası: önce CORE, sonra PENDING (start_core da böyle). Bekleyen isteğin okunması ile
    // durumun `Idle` yapılması tek CORE kilidi altındadır: arada gelen istek kaybolmaz.
    let mut g = core_lock();
    let pending = PENDING_START
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    match pending {
        Some(args) => {
            *g = CoreState::Starting;
            drop(g);
            spawn_core(args);
        }
        None => *g = CoreState::Idle,
    }
}

/// Store'a yazma/okuma işleri UI iş parçacığının dışında, sırayla çalışır.
fn spawn_store_worker(store: Store) -> Sender<StoreJob> {
    let (tx, rx) = unbounded::<StoreJob>();
    let _ = std::thread::Builder::new()
        .name("flowy-store".into())
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                // Bir işteki panik işçiyi öldürmesin; sonraki kayıt ve yüklemeler sürsün.
                let run = std::panic::AssertUnwindSafe(|| job(&store));
                if std::panic::catch_unwind(run).is_err() {
                    warn("depo işi beklenmedik biçimde durdu".to_string());
                }
            }
        });
    tx
}

/// Ayarı arka planda yazar; hata kaydedilir.
fn persist<T: serde::Serialize + Send + 'static>(
    tx: &Sender<StoreJob>,
    key: &'static str,
    value: T,
) {
    let _ = tx.send(Box::new(move |st: &Store| {
        if let Err(e) = st.set(key, &value) {
            warn(format!("ayar kaydedilemedi ({key}): {e:#}"));
        }
    }));
}

/// İndirilen şarkının kapakları: arayüzün görsel önbelleğinden istediği adres ve boyutların
/// aynısı (çevrimdışıyken aynı anahtarla bulunsun diye) ve kilit ekranı kapağının boyutu.
fn cover_urls(t: &flowy_plugin_api::Track) -> Vec<(String, Option<u32>)> {
    crate::session_cover::ui_cover_urls(t)
}

/// Ses önbelleği (`<veri>/audio-cache`); açılamazsa önbelleksiz çalınır.
fn open_media(store: &Store, images_dir: &std::path::Path) -> Option<Arc<MediaCache>> {
    let dir = images_dir.parent()?.join("audio-cache");
    match MediaCache::open(dir, store.clone()) {
        Ok(m) => Some(m),
        Err(e) => {
            warn(format!("ses önbelleği açılamadı: {e}"));
            None
        }
    }
}

fn wire_callbacks(ui: &AppWindow, store_tx: &Sender<StoreJob>) {
    let s = ui.global::<AppState>();
    s.on_toggle_play(|| with_shell(|sh| sh.send(AppCommand::TogglePlay)));
    s.on_start_playing(|| with_shell(|sh| sh.send(AppCommand::Play)));
    s.on_next(|| with_shell(|sh| sh.send(AppCommand::Next)));
    s.on_prev(|| with_shell(|sh| sh.send(AppCommand::Prev)));
    s.on_seek(|ms| with_shell(|sh| sh.seek(ms)));
    s.on_set_volume(|v| with_shell(|sh| sh.set_volume(v)));
    let tx = store_tx.clone();
    s.on_commit_volume(move |v| {
        with_shell(|sh| sh.commit_volume(v));
        // The core's normalized 0..1 position represents 0..200% on Android.
        // Keep the persisted value in percentage units so old 0..1 settings
        // still mean the same percentage and new boost settings survive restart.
        persist(&tx, keys::VOLUME, v.clamp(0.0, 1.0) * 2.0);
    });
    let tx = store_tx.clone();
    s.on_toggle_mute(move || {
        let mut v = 0.0;
        with_shell(|sh| v = sh.toggle_mute());
        persist(&tx, keys::VOLUME, v * 2.0);
    });
    s.on_toggle_shuffle(|| with_shell(|sh| sh.toggle_shuffle()));
    s.on_cycle_repeat(|| with_shell(|sh| sh.cycle_repeat()));
    s.on_toggle_like(|| with_shell(|sh| sh.toggle_like()));
    s.on_accept_current_recommendation(|| {
        with_shell(|sh| sh.accept_current_recommendation());
    });
    s.on_reject_current_recommendation(|| {
        with_shell(|sh| sh.reject_current_recommendation());
    });
    s.on_navigate(|page, id| {
        with_shell(|sh| sh.navigate(page, &id));
        with_pages(|p| p.route_changed());
    });
    s.on_go_back(|| {
        with_shell(|sh| sh.go_back());
        with_pages(|p| p.route_changed());
    });
    s.on_go_forward(|| {
        with_shell(|sh| sh.go_forward());
        with_pages(|p| p.route_changed());
    });
    s.on_queue_move(|from, to| {
        if let (Ok(f), Ok(t)) = (usize::try_from(from), usize::try_from(to)) {
            with_shell(|sh| sh.move_queue_selection(f, t));
        }
    });
    s.on_queue_remove(|i| {
        if let Ok(i) = usize::try_from(i) {
            with_shell(|sh| sh.send(AppCommand::RemoveUpcoming(i)));
        }
    });
    s.on_queue_accept_recommendation(|i| {
        if let Ok(i) = usize::try_from(i) {
            with_shell(|sh| sh.accept_recommendation(i));
        }
    });
    s.on_queue_reject_recommendation(|i| {
        if let Ok(i) = usize::try_from(i) {
            with_shell(|sh| sh.reject_recommendation(i));
        }
    });
    s.on_queue_clear(|| with_shell(|sh| sh.send(AppCommand::ClearUpcoming)));
    s.on_queue_select(|i, ctrl, shift| {
        if let Ok(i) = usize::try_from(i) {
            with_shell(|sh| sh.select_queue_row(i, ctrl, shift));
        }
    });
    s.on_queue_filter(|text| with_shell(|sh| sh.set_queue_filter(&text)));
    s.on_queue_save_list(|| with_shell(|sh| sh.queue_save_list()));
    s.on_queue_select_all(|| with_shell(|sh| sh.select_all_queue()));
    s.on_queue_clear_selection(|| with_shell(|sh| sh.clear_queue_selection()));
    s.on_queue_delete_selection(|i| {
        if let Ok(i) = usize::try_from(i) {
            with_shell(|sh| sh.delete_queue_selection(i));
        }
    });
    s.on_toast_undo(|| with_shell(|sh| sh.undo_toast()));
    ui.global::<crate::NowState>()
        .on_set_fullscreen(|on| with_shell(|sh| sh.set_lyrics_fullscreen(on)));
}

/// Son kuyruğu (duraklatılmış) geri yükler.
fn restore_queue(store: &Store, handle: &ControllerHandle) {
    if !store.get::<bool>(keys::RESTORE_QUEUE).unwrap_or(true) {
        return;
    }
    if store
        .setting_len(keys::LAST_QUEUE)
        .is_none_or(|n| n > crate::bridge::SAVED_QUEUE_MAX_BYTES)
    {
        return;
    }
    let Some(q) = store.get::<crate::bridge::SavedQueue>(keys::LAST_QUEUE) else {
        return;
    };
    let q = q.sanitized();
    if q.tracks.is_empty() {
        return;
    }
    handle.send(AppCommand::RestoreQueue {
        tracks: q.tracks,
        start: 0,
        source: crate::pages::settings::source_from_string(&q.source),
        position_ms: q.position_ms,
        from_source: q.from_source,
    });
}

/// Kuyruğu depoya yazar (Android'de pencere kapanış olayı yok: zamanlayıcıyla ve arka plana
/// geçerken çağrılır).
fn save_queue(store: &Store, handle: &ControllerHandle) {
    // Periyodik, etkinlik kapanışı ve çekirdek kapanışı kayıtları tek sırada çalışır: anlık
    // görüntü de yazma da kilit altındadır, eski bir görüntü yenisinin üstüne yazılmaz.
    static SAVE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = SAVE.lock().unwrap_or_else(|e| e.into_inner());
    if !store.get::<bool>(keys::RESTORE_QUEUE).unwrap_or(true) {
        return;
    }
    let (tx, rx) = crossbeam_channel::bounded(1);
    handle.send(AppCommand::SnapshotQueue(tx));
    match rx.recv_timeout(std::time::Duration::from_millis(800)) {
        Ok(Some(snap)) => {
            if let Err(e) = store.set(
                keys::LAST_QUEUE,
                &crate::bridge::SavedQueue::from_snapshot(snap),
            ) {
                warn(format!("son kuyruk kaydedilemedi: {e:#}"));
            }
        }
        Ok(None) => {}
        Err(e) => warn(format!("çekirdek kuyruğu zamanında vermedi: {e}")),
    }
}

/// Arka ucu (YouTube Music, ses motoru, denetleyici) ayrı iş parçacığında kurar. Çekirdek zaten
/// kuruluyorsa ya da hazırsa bir şey yapmaz; eski çekirdek kapanıyorsa (`Stopping`) kapanış
/// bitince başlamak üzere bekletilir.
fn start_core(
    store: Store,
    volume: f32,
    ytmusic_dir: PathBuf,
    media: Option<Arc<MediaCache>>,
    images_dir: PathBuf,
) {
    let args = StartArgs {
        store,
        volume,
        ytmusic_dir,
        media,
        images_dir,
    };
    let mut g = core_lock();
    match *g {
        CoreState::Idle => {
            *g = CoreState::Starting;
            drop(g);
            spawn_core(args);
        }
        CoreState::Stopping => {
            *PENDING_START.lock().unwrap_or_else(|e| e.into_inner()) = Some(args);
        }
        CoreState::Starting | CoreState::Ready(_) => {}
    }
}

/// Durum `Starting`'e alındıktan sonra başlatma iş parçacığını açar. İş parçacığı açılamazsa
/// durum `Idle`'a döner ve yeniden denenebilir (sonsuza dek `Starting` kalmaz).
fn spawn_core(args: StartArgs) {
    let gen_id = CORE_GEN.load(std::sync::atomic::Ordering::Acquire);
    let spawned = std::thread::Builder::new()
        .name("flowy-startup".into())
        .spawn(move || {
            let ok = start_core_inner(
                args.store,
                args.volume,
                args.ytmusic_dir,
                args.media,
                args.images_dir,
                gen_id,
            );
            if !ok {
                *core_lock() = CoreState::Idle;
            } else {
                core_stopped();
            }
        });
    if let Err(e) = spawned {
        warn(format!("çekirdek iş parçacığı açılamadı: {e}"));
        *core_lock() = CoreState::Idle;
        post(|sh| sh.show_toast(t("YouTube Music başlatılamadı")));
        post_pages(|p| p.set_core_failed());
    }
}

/// `start_core` iş parçacığının gövdesi; kurulamazsa `false` (durum `Idle`'a döner).
fn start_core_inner(
    store: Store,
    volume: f32,
    ytmusic_dir: PathBuf,
    media: Option<Arc<MediaCache>>,
    images_dir: PathBuf,
    gen_id: u64,
) -> bool {
    {
        {
            let country = DEVICE_COUNTRY.get().cloned().flatten();
            let region = flowy_ytmusic::region::resolve_region(country.as_deref());
            let yt = match YtMusic::with_region(&ytmusic_dir, &region)
                .or_else(|_| YtMusic::new(&ytmusic_dir))
            {
                Ok(yt) => yt,
                Err(e) => {
                    warn(format!("YouTube Music başlatılamadı: {e:#}"));
                    post(|sh| sh.show_toast(t("YouTube Music başlatılamadı")));
                    post_pages(|p| p.set_meta_failed());
                    return false;
                }
            };
            let mut meta = match Meta::start(yt.clone()) {
                Ok(m) => m,
                Err(e) => {
                    warn(format!("ağ iş parçacığı başlatılamadı: {e:#}"));
                    post(|sh| sh.show_toast(t("YouTube Music başlatılamadı")));
                    post_pages(|p| p.set_meta_failed());
                    return false;
                }
            };
            {
                let meta = meta.clone();
                post_pages(move |p| p.set_meta(meta));
            }
            let config = EngineConfig {
                rewriter: yt.url_rewriter(),
                cache: media.as_ref().map(|m| m.audio_cache()),
                position_interval_ms: 100,
                near_end_ms: 15_000,
                output_device: store.get(crate::audio_ui::OUTPUT_DEVICE_KEY),
            };
            let (audio, player_events) = match AudioEngine::start(config) {
                Ok(v) => v,
                Err(e) => {
                    warn(format!("ses aygıtı açılamadı: {e:#}"));
                    post(|sh| sh.show_toast(t("Ses aygıtı açılamadı")));
                    // Ağ iş parçacığı önceden bağlandı: sayfaların "yeniden dene" yolu açılsın.
                    post_pages(|p| p.set_core_failed());
                    return false;
                }
            };
            log::info!("ses motoru başladı (AAudio)");
            crate::pulse::set_source(audio.level_source());
            crate::audio_ui::set_spectrum_source(audio.spectrum_source());
            let store_for_core = store.clone();
            let (handle, events) = match media {
                Some(media) => Controller::new_with_media(
                    yt.clone(),
                    yt.clone(),
                    Arc::new(FallbackLyrics(Arc::new(LrcLib::new()), yt.clone())),
                    Arc::new(audio),
                    player_events,
                    store_for_core,
                    MediaOptions {
                        media,
                        rewriter: yt.url_rewriter(),
                        images_dir: Some(images_dir),
                        cover_urls: Some(Arc::new(cover_urls)),
                    },
                ),
                None => Controller::new(
                    yt.clone(),
                    yt.clone(),
                    Arc::new(FallbackLyrics(Arc::new(LrcLib::new()), yt.clone())),
                    audio,
                    player_events,
                    store_for_core,
                ),
            };
            meta.start_lists(&store, handle.clone());
            let crossfade: u32 = store.get(CROSSFADE_KEY).unwrap_or(0);
            let normalize: bool = store.get(NORMALIZE_KEY).unwrap_or(false);
            handle.send(AppCommand::SetVolume(volume));
            handle.send(AppCommand::SetCrossfadeMs(crossfade.min(12_000)));
            handle.send(AppCommand::SetNormalize(normalize));
            handle.send(AppCommand::RequestAudioSettings);
            handle.send(AppCommand::SetPreload(
                load_ui_prefs(&store)
                    .perf
                    .effective_preload_mode(crate::game::engaged()),
            ));
            restore_queue(&store, &handle);
            crate::android_media::set_handle(Some(handle.clone()));
            crate::auto_browse::set_store(Some(store.clone()));
            let integrations = Arc::new(flowy_integrations::Integrations::start(store.clone()));
            crate::connections::set_integrations(Some(integrations.clone()));
            let replay = Arc::new(std::sync::Mutex::new(Replay::default()));
            *core_lock() = CoreState::Ready(Core {
                handle: handle.clone(),
                meta: meta.clone(),
                store: store.clone(),
                replay: replay.clone(),
            });
            request_attach();
            // Başlarken etkinlik de hizmet de kalmadıysa çekirdek boşa açık kalmasın.
            if crate::android_media::is_idle() {
                shutdown_core();
            }
            // Olay döngüsü süreç ömürlü çekirdeğe aittir: son kuyruk kaydı da burada, etkinlik
            // olmasa bile düzenli yapılır (son uygulamalardan kaydırıldıktan sonra çalarken de).
            let mut last_save = std::time::Instant::now();
            let mut stopped_since: Option<std::time::Instant> = None;
            loop {
                let ev = match events.recv_timeout(std::time::Duration::from_secs(1)) {
                    Ok(ev) => Some(ev),
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => None,
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                };
                let current = CORE_GEN.load(std::sync::atomic::Ordering::Acquire) == gen_id;
                if let Some(ev) = ev {
                    integrations.feed(&ev);
                    if current {
                        replay.lock().unwrap_or_else(|e| e.into_inner()).note(&ev);
                        // Medya oturumu (bildirim/kilit ekranı) arayüzden bağımsız, doğrudan beslenir.
                        crate::android_media::on_event(&ev);
                        let _ = slint::invoke_from_event_loop(move || {
                            with_shell(|sh| sh.apply(ev));
                        });
                    }
                }
                if !current {
                    // Kapanıyor: eski nesil olayları yeni nesle ulaşmaz; denetleyici kapanışı
                    // sonsuza dek sürmesin diye üst sınır var.
                    let since = *stopped_since.get_or_insert_with(std::time::Instant::now);
                    if since.elapsed() > std::time::Duration::from_secs(8) {
                        warn("eski çekirdeğin olay akışı kapanmadı, zorla bırakılıyor".to_string());
                        break;
                    }
                    continue;
                }
                if last_save.elapsed() >= std::time::Duration::from_secs(15) {
                    last_save = std::time::Instant::now();
                    save_queue(&store, &handle);
                }
            }
            if CORE_GEN.load(std::sync::atomic::Ordering::Acquire) == gen_id {
                // Denetleyici kendiliğinden bitti (beklenmedik): oturumdan sapı kaldır.
                crate::android_media::set_handle(None);
                crate::auto_browse::set_store(None);
            }
            crate::connections::set_integrations(None);
            integrations.shutdown();
        }
    }
    true
}

/// Android'de masaüstüne özgü özellikler (tepsi, SMTC, güncelleyici, MCP, Discord, yt-dlp yedeği,
/// dosya pencereleri, yerel klasör taraması, mini oynatıcı) bağlanmaz.
pub fn run(paths: AndroidPaths) {
    let _ = DEVICE_COUNTRY.set(paths.country.clone().filter(|c| !c.trim().is_empty()));
    crate::i18n::set_android_locales(paths.locales.clone());
    let dirs: DataDirs = data_dirs(
        Some(paths.files_dir.clone()),
        paths.files_dir.clone(),
        paths.cache_dir.clone(),
    );
    for d in [&dirs.images, &dirs.ytmusic, &dirs.logs] {
        let _ = std::fs::create_dir_all(d);
    }
    crate::diag::init(&dirs.logs, env!("CARGO_PKG_VERSION"));
    // Panik metni yol/adres içerebilir: logcat'e yalnız konum gider, tam metin maskelenerek
    // dosya günlüğüne yazılır.
    std::panic::set_hook(Box::new(|info| {
        match info.location() {
            Some(l) => log::error!("PANIK: {}:{}", l.file(), l.line()),
            None => log::error!("PANIK"),
        }
        crate::diag::log("panik", info);
    }));
    let (store, store_error) = match Store::open(&dirs.db) {
        Ok(s) => (s, false),
        Err(e) => {
            warn(format!("veritabanı açılamadı: {e:#}"));
            (
                Store::open_in_memory().expect("bellek içi veritabanı"),
                true,
            )
        }
    };
    if !store_error && let Err(e) = crate::setup::prepare(&store) {
        warn(format!("kurulum başlangıcı kaydedilemedi: {e:#}"));
    }
    log::info!("depo açıldı: flowy.db (hata={store_error})");
    let language = store.get::<String>(keys::LANGUAGE).unwrap_or_default();
    let language_index = crate::i18n::option_index(&language);
    let volume: f32 = store
        .get::<f32>(keys::VOLUME)
        .unwrap_or(0.6)
        .clamp(0.0, 2.0)
        / 2.0;
    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            log::error!("pencere oluşturulamadı: {e}");
            return;
        }
    };
    ui.global::<crate::Phone>().set_enabled(true);
    let tag = crate::i18n::resolve(&language);
    if let Err(e) = crate::i18n::select(tag) {
        warn(format!("arayüz dili seçilemedi ({tag}): {e}"));
    }
    log::info!("arayüz dili: {}", crate::i18n::active());
    let prefs = load_ui_prefs(&store);
    ui.global::<crate::SettingsState>()
        .set_language(language_index);
    UI.with(|u| *u.borrow_mut() = Some(ui.as_weak()));
    let settings = ui.global::<crate::Settings>();
    settings.set_japanese_font(crate::i18n::active() == "ja");
    // Android'de cam efekti ve zemin efekti yok: hafif mod açık, zemin efekti kapalı. Hareket ise
    // kayıtlı tercihi izler (telefonda hafif mod hareketi kısmaz).
    settings.set_light_mode(true);
    settings.set_motion_capped(false);
    crate::android_platform::refresh_system_animations();
    settings.set_backdrop_active(false);
    apply_ui_prefs(&ui, &prefs);
    crate::android_platform::keep_display_watch(crate::display_prefs::watch(&ui));
    crate::android_platform::install_system_bars(&ui);
    ui.global::<AppState>().set_volume(volume);
    Shell::install(&ui);
    crate::audio_ui::install(&ui);
    crate::headphones::install(&ui, paths.cache_dir.join("headphones"));
    crate::pulse::install(&ui);
    // Uygulama içi güncelleyici (platform köprüsü yoksa hiçbir şey yapmaz).
    crate::android_platform::set_share_dir(&paths.cache_dir);

    with_shell(|sh| sh.set_prefs(shell_prefs(&prefs, true)));
    let (loader, thumbs) = ImageLoader::spawn(
        dirs.images.clone(),
        prefs.perf.image_cache.disk_bytes(),
        true,
        |res| post(move |sh| sh.on_image(res)),
        |res| post_pages(move |p| p.on_thumb(res)),
    );
    with_shell(|sh| sh.set_images(loader));
    // Kilit ekranı/bildirim kapağı ve çevrimdışı kapak tamamlama: aynı görsel önbelleği.
    crate::session_cover::configure(dirs.images.clone(), prefs.perf.image_cache.disk_bytes());
    crate::session_cover::start_backfill(store.clone());
    static NET_WATCH: std::sync::Once = std::sync::Once::new();
    NET_WATCH.call_once(|| {
        flowy_core::network::on_change(Box::new(|| {
            crate::session_cover::poke();
            crate::session_cover::poke_backfill();
            true
        }));
    });
    let store_tx = spawn_store_worker(store.clone());
    crate::likes::set_worker(store_tx.clone());
    wire_callbacks(&ui, &store_tx);
    PagesCtl::install(
        &ui,
        store_tx.clone(),
        dirs.images.clone(),
        prefs.perf.image_cache.ui_bytes(),
        store.counter_enabled(),
    );
    if !store_error {
        crate::setup::install(&ui, &store, &store_tx);
    }
    crate::android_update::start(&ui, store.clone(), paths.cache_dir.clone());
    if let Some(dir) = dirs.db.parent() {
        with_pages(|p| p.set_data_dir(dir.to_path_buf()));
    }
    with_pages(|p| p.set_thumbs(thumbs));
    with_pages(|p| p.set_renderer_baseline(true));
    crate::game::init_config(crate::game::Config::load(&store));
    let _ = store_tx.send(Box::new(|st: &Store| {
        let (pinned, lists, folders) = crate::bridge::load_sidebar_with_folders(st);
        post(move |sh| sh.set_sidebar(pinned, lists, folders));
    }));
    let media = if store_error {
        None
    } else {
        open_media(&store, &dirs.images)
    };
    with_pages(|p| p.set_offline_cache(media.clone()));
    {
        let (store, dir, media, images) = (
            store.clone(),
            dirs.ytmusic.clone(),
            media.clone(),
            dirs.images.clone(),
        );
        with_pages(|p| {
            p.set_core_retry(std::rc::Rc::new(move || {
                start_core(
                    store.clone(),
                    volume,
                    dir.clone(),
                    media.clone(),
                    images.clone(),
                )
            }))
        });
    }
    crate::android_media::set_idle_hook(shutdown_core);
    crate::android_media::set_loop_ended(false);
    crate::android_media::activity_alive(true);
    // Çekirdek yoksa kurar; hazırsa ya da kuruluyorsa dokunmaz; eski çekirdek kapanıyorsa kapanış
    // bitince başlamak üzere sıraya girer. Hazır olunca (ya da hazırsa hemen) bu arayüze bağlanır.
    start_core(
        store.clone(),
        volume,
        dirs.ytmusic.clone(),
        media,
        dirs.images.clone(),
    );
    if matches!(*core_lock(), CoreState::Ready(_)) {
        request_attach();
    } else {
        let _ = std::thread::Builder::new()
            .name("flowy-attach".into())
            .spawn(|| {
                for _ in 0..600 {
                    match &*core_lock() {
                        CoreState::Ready(_) => {
                            request_attach();
                            return;
                        }
                        CoreState::Idle => return,
                        CoreState::Starting | CoreState::Stopping => {}
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            });
    }
    if store_error {
        with_shell(|sh| {
            sh.show_toast(t(
                "Veritabanı açılamadı: ayarlar kaydedilmeyecek, önbellek ve indirmeler kapalı",
            ))
        });
    }
    if let Err(e) = ui.run() {
        log::error!("olay döngüsü hatası: {e}");
    }
    // Bundan sonra gelen istekler (bildirimdeki kalp) arayüzü beklemez.
    crate::android_media::set_loop_ended(true);
    // Etkinlik arayüzü bitti: eşleşme penceresi kapanır, bekleyen onaylar reddedilir; LAN
    // hizmeti çalışmaya devam eder.
    crate::pages::devices::detach_ui();
    // Etkinlik yok edildi: kuyruğu kaydet (süreç öldürülürse geri yükleme yedeği). Ön plan hizmeti
    // sürüyorsa çekirdek (ve çalma) açık kalır; yoksa kanca çekirdeği kapatır.
    let saved = match &*core_lock() {
        CoreState::Ready(c) => Some((c.store.clone(), c.handle.clone())),
        _ => None,
    };
    if let Some((store, handle)) = saved {
        save_queue(&store, &handle);
    }
    crate::android_media::activity_alive(false);
    // Arayüze yetişemeyen son beğeni değişiklikleri bildirimde kalmasın.
    crate::likes::refresh_without_ui();
}
