// Windows'ta konsol penceresi açılmasın (release).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
mod linux;
#[cfg(feature = "perf-probe")]
mod perf_probe;
#[cfg(windows)]
mod system;

use flowy_app::i18n::t;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use flowy_app::backend::{self, FALLBACK_TOAST, SOFTWARE_FALLBACK_FLAG};
use flowy_app::bridge::{self, Shell, post, with_shell};
use flowy_app::images::ImageLoader;
use flowy_app::meta::Meta;
use flowy_app::pages::controller::{PagesCtl, post_pages, with_pages};
use flowy_app::pages::settings::{
    CROSSFADE_KEY, NORMALIZE_KEY, apply_ui_prefs, load_ui_prefs, shell_prefs,
};
use flowy_app::titlebar;
use flowy_app::window::{Backdrop, BackdropResult, schedule_backdrop};
use flowy_app::{
    AppState, AppWindow, DataDirs, PaletteState, SearchState, Settings, StoreJob, keys, warn,
};
use flowy_audio::{AudioEngine, EngineConfig};
use flowy_core::{AppCommand, Controller, ControllerHandle, MediaCache, MediaOptions, QueueSource};
use flowy_lrclib::LrcLib;
use flowy_plugin_api::{FallbackLyrics, MetadataProvider};
use flowy_store::Store;
use flowy_ytmusic::YtMusic;
use slint::{ComponentHandle, SharedString};

#[cfg(target_os = "linux")]
fn resolve_dirs() -> DataDirs {
    flowy_app::linux_desktop::data_dirs().expect("XDG_DATA_HOME, XDG_CACHE_HOME veya HOME gerekli")
}

#[cfg(not(target_os = "linux"))]
fn resolve_dirs() -> DataDirs {
    let env = |v: &str| {
        std::env::var_os(v)
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    };
    flowy_app::data_dirs(
        std::env::var_os("FLOWY_DATA_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        env("APPDATA"),
        env("LOCALAPPDATA"),
    )
}

/// Güncelleme klasörü (`%LOCALAPPDATA%\Flowy` ya da `FLOWY_DATA_DIR`); yardımcı ve
/// güncelleyici aynı klasörü kullanmalı.
#[cfg(not(target_os = "linux"))]
fn resolve_update_dir() -> PathBuf {
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    flowy_app::update::update_dir(
        std::env::var_os("FLOWY_DATA_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        &local,
    )
}

/// DLL'ler yalnız System32'den ve açıkça eklenen klasörlerden yüklensin; çalışma klasörüne
/// (ör. güncelleme yardımcısının `updates/run-*` klasörü) bırakılan DLL'ler aranmasın.
#[cfg(windows)]
fn harden_dll_search() {
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_SYSTEM32, LOAD_LIBRARY_SEARCH_USER_DIRS, SetDefaultDllDirectories,
    };
    // SAFETY: yalnız bayrak alan, süreç genelindeki DLL arama sırasını daraltan çağrı.
    unsafe {
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_USER_DIRS);
    }
}

/// Kapanışta çekirdeğin bitmesi (dinleme kaydı yazılır) için en fazla beklenen süre.
const CORE_SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

/// Son başlatılan çekirdeğin olay pompası bitince kopan kanal.
static CORE_DONE: Mutex<Option<Receiver<()>>> = Mutex::new(None);

/// Çekirdeğe `Shutdown` gönderir ve olay pompası boşalana kadar (sınırlı) bekler.
fn shutdown_core() {
    let mut handle = None;
    with_shell(|sh| handle = sh.handle.take());
    let Some(handle) = handle else { return };
    handle.send(AppCommand::Shutdown);
    let done = CORE_DONE.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(done) = done
        && let Err(RecvTimeoutError::Timeout) = done.recv_timeout(CORE_SHUTDOWN_WAIT)
    {
        warn("çekirdek zamanında kapanmadı");
    }
}

/// Üst bardaki küçült, büyüt ve kapat düğmeleri. Kapat, sistemin kapatma isteğiyle aynı yoldan
/// geçer (son kuyruk kaydedilir).
fn wire_window_buttons(ui: &AppWindow) {
    let s = ui.global::<AppState>();
    let w = ui.as_weak();
    s.on_window_minimize(move || {
        if let Some(ui) = w.upgrade() {
            ui.window().set_minimized(true);
        }
    });
    let w = ui.as_weak();
    s.on_window_toggle_maximize(move || {
        if let Some(ui) = w.upgrade() {
            titlebar::toggle_maximize(ui.window());
        }
    });
    let w = ui.as_weak();
    s.on_window_close(move || {
        if let Some(ui) = w.upgrade() {
            // Windows'ta X düğmesi sistem düğmesiyle aynı yoldan (WM_CLOSE) gider: tepsiye
            // küçültme politikası tek yerde (system/shell.rs) uygulanır.
            #[cfg(windows)]
            if system::request_close(ui.window()) {
                return;
            }
            ui.window()
                .dispatch_event(slint::platform::WindowEvent::CloseRequested);
        }
    });
}

/// Pencerenin simge durumu köprüye bildirilir (görev çubuğu, Win+D ve üst bar düğmesi dahil):
/// küçültülünce bekleyen efekt geçişleri durur. Windows küçültme ve geri gelişte `Resized` yollar.
fn watch_minimized(ui: &AppWindow) {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
    let weak = ui.as_weak();
    // Slint pencere başına tek winit olay kaydı tutar: orta tuş kaydırma da buradan geçer.
    let autoscroll = flowy_app::autoscroll::Driver::new(ui);
    // Sürükle-bırak da pencere düzeyinde izlenir (sürüklerken Esc yalnız sürüklemeyi iptal eder).
    let drag = flowy_app::drag::Driver::new(ui);
    ui.window().on_winit_window_event(move |window, event| {
        if let EventResult::PreventDefault = drag.handle(window, event) {
            return EventResult::PreventDefault;
        }
        if let EventResult::PreventDefault = autoscroll.handle(window, event) {
            return EventResult::PreventDefault;
        }
        if matches!(event, WindowEvent::Focused(true)) {
            // Olay işlenirken Slint özelliklerine dokunulmaz: sonraki turda.
            slint::Timer::single_shot(Duration::ZERO, || {
                with_pages(|p| p.refresh_list_order(true));
            });
        }
        if matches!(event, WindowEvent::Resized(_)) {
            let weak = weak.clone();
            // Olay işlenirken Slint özelliklerine dokunulmaz: sonraki turda.
            slint::Timer::single_shot(Duration::ZERO, move || {
                let Some(ui) = weak.upgrade() else { return };
                let minimized = ui
                    .window()
                    .with_winit_window(|w| w.is_minimized())
                    .flatten()
                    .unwrap_or(false);
                with_shell(|sh| sh.set_minimized(minimized));
            });
        }
        EventResult::Propagate
    });
}

/// Pencere kapandıktan sonra: indirmeyi kes, çekirdeği kapat, son kuyruğu kaydet.
fn on_exit(store: &Store) {
    flowy_app::update::begin_shutdown();
    // Çekirdek kapanmadan: kuyruğu ancak o verebilir. Kapanışta en iyi çaba: yeniden başlatma
    // isteği, kuyruk kaydı `wire_restart`ta başarıyla bittikten sonra verilir. Yeni süreç bu
    // sürecin bitmesini bekler (restart.rs), bu yüzden bu kapanıştan sonra yazılanları okur.
    if !save_queue_with(store, flowy_app::restart::is_restarting()) {
        warn("kapanışta son kuyruk kaydedilemedi");
    }
    flowy_app::mcp::shutdown();
    // Cihaz paylaşımı: dinleyici ve çalma geçidi kapanır ("paylaşım açık" ayarı korunur).
    flowy_app::pages::devices::shutdown();
    shutdown_core();
    flowy_app::update::finish_shutdown();
}

/// Depo işçisinin kuyruğundaki işler bitene kadar (en çok 3 sn) bekler.
fn flush_store(store_tx: &Sender<StoreJob>) -> bool {
    let (tx, rx) = crossbeam_channel::bounded::<()>(1);
    let job: StoreJob = Box::new(move |_st: &Store| {
        let _ = tx.send(());
    });
    store_tx.send(job).is_ok() && rx.recv_timeout(Duration::from_secs(3)).is_ok()
}

fn wire_restart(ui: &AppWindow, store: Store, store_tx: Sender<StoreJob>) {
    ui.global::<flowy_app::SettingsState>().on_restart(move || {
        // Bu kısa bekleme sırasında UI yeni ayar yazıları kuyruğa ekleyemez. Başarısız
        // olursa pencere açık kalır ve kullanıcı bildirimi görür.
        match restart_gate(|| flush_store(&store_tx), || save_queue_with(&store, true)) {
            Ok(()) => flowy_app::pages::controller::restart_app(),
            Err(msg) => {
                warn(format!("yeniden başlatma iptal edildi: {msg}"));
                with_shell(|sh| sh.show_toast(t(msg)));
            }
        }
    });
}

/// Yalnız hata ayıklama derlemesi: `FLOWY_TEST_RESTART_AFTER_MS` verilmişse o kadar sonra
/// "Yeniden başlat" yolunu kendisi çalıştırır (yeniden başlatılan süreç yinelemez).
#[cfg(debug_assertions)]
fn schedule_test_restart(store: &Store, store_tx: &Sender<StoreJob>) {
    if flowy_app::restart::parse_restart_pid(std::env::args()).is_some() {
        return;
    }
    let Some(ms) = std::env::var("FLOWY_TEST_RESTART_AFTER_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    else {
        return;
    };
    let (store, store_tx) = (store.clone(), store_tx.clone());
    slint::Timer::single_shot(Duration::from_millis(ms), move || {
        match restart_gate(|| flush_store(&store_tx), || save_queue_with(&store, true)) {
            Ok(()) => flowy_app::pages::controller::restart_app(),
            Err(msg) => warn(format!("sınama yeniden başlatması iptal: {msg}")),
        }
    });
}

const RESTART_SETTINGS_TOAST: &str = "Yeniden başlatılamadı, lütfen Flowy'yi kapatıp açın";
const RESTART_QUEUE_TOAST: &str = "Yeniden başlatılamadı, sıra kaydedilemedi";

/// Yeniden başlatma yalnız ayar kuyruğu boşaldıktan ve çalma sırası kaydedildikten sonra
/// sürer; aksi halde yeni süreç eski kayıtla açılabilirdi. Hata, kullanıcıya gösterilecek metindir.
fn restart_gate(
    flush_settings: impl FnOnce() -> bool,
    save_queue: impl FnOnce() -> bool,
) -> Result<(), &'static str> {
    if !flush_settings() {
        return Err(RESTART_SETTINGS_TOAST);
    }
    if !save_queue() {
        return Err(RESTART_QUEUE_TOAST);
    }
    Ok(())
}

/// Çekirdeğin kuyruk yanıtı için en fazla beklenen süre (kapanışta).
const SNAPSHOT_WAIT: Duration = Duration::from_millis(800);

/// "Açılışta son kuyruğu geri yükle" açıksa çekirdeğin gerçek kuyruğunu (önizleme sırasında
/// saklanan kuyruğu) yazar, kapalıysa eski kaydı siler. Çekirdek henüz yoksa ya da kuyruk boşsa
/// var olan kayıt korunur (erken kapanış sağlam kaydı silmez). Çekirdek zamanında yanıt vermezse
/// ya da yazma başarısızsa `false` döner: kayıt güncel değildir.
fn save_queue(store: &Store) -> bool {
    save_queue_with(store, false)
}

/// `force`: yeniden başlatma için; "açılışta geri yükle" kapalı olsa da kuyruk yazılır.
fn save_queue_with(store: &Store, force: bool) -> bool {
    if !force && !store.get::<bool>(keys::RESTORE_QUEUE).unwrap_or(true) {
        if let Err(e) = store.remove_settings(&[keys::LAST_QUEUE]) {
            warn(format!("son kuyruk silinemedi: {e:#}"));
            return false;
        }
        return true;
    }
    let mut handle = None;
    with_shell(|sh| handle = sh.handle.clone());
    let Some(handle) = handle else { return true };
    let (tx, rx) = crossbeam_channel::bounded(1);
    handle.send(AppCommand::SnapshotQueue(tx));
    store_snapshot(store, &rx, SNAPSHOT_WAIT)
}

/// Çekirdeğin kuyruk yanıtını bekleyip yazar; yanıt gelmezse kayda dokunmaz ve `false` döner.
fn store_snapshot(
    store: &Store,
    rx: &Receiver<Option<flowy_core::QueueSnapshot>>,
    wait: Duration,
) -> bool {
    let snap = match rx.recv_timeout(wait) {
        Ok(Some(snap)) => snap,
        Ok(None) => return true,
        Err(e) => {
            warn(format!("çekirdek kuyruğu zamanında vermedi: {e}"));
            return false;
        }
    };
    match store.set(keys::LAST_QUEUE, &bridge::SavedQueue::from_snapshot(snap)) {
        Ok(()) => true,
        Err(e) => {
            warn(format!("son kuyruk kaydedilemedi: {e:#}"));
            false
        }
    }
}

/// Kaydedilmiş kuyruğu duraklatılmış olarak yükler (demo kipinde yapılmaz).
fn restore_queue(store: &Store, handle: &ControllerHandle) {
    let args: Vec<String> = std::env::args().collect();
    let plan = flowy_app::restart::restore_plan(
        store.get::<bool>(keys::RESTORE_QUEUE).unwrap_or(true),
        flowy_app::restart::parse_restart_pid(&args).is_some(),
        args.iter().any(|a| a == flowy_app::restart::RESUME_FLAG),
    );
    if !plan.restore {
        return;
    }
    // Aşırı büyük kayıt ayrıştırılmaz.
    if store
        .setting_len(keys::LAST_QUEUE)
        .is_none_or(|n| n > bridge::SAVED_QUEUE_MAX_BYTES)
    {
        return;
    }
    let Some(q) = store.get::<bridge::SavedQueue>(keys::LAST_QUEUE) else {
        return;
    };
    let q = q.sanitized();
    if q.tracks.is_empty() {
        return;
    }
    handle.send(AppCommand::RestoreQueue {
        tracks: q.tracks,
        start: 0,
        source: flowy_app::pages::settings::source_from_string(&q.source),
        position_ms: q.position_ms,
        from_source: q.from_source,
    });
    if plan.resume {
        // Çekirdek yükleme bitince çalmaya başlar (duraklatılmış yükleme sürerken Play hatırlanır).
        handle.send(AppCommand::TogglePlay);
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

/// `--demo-play "sorgu"`: gerçek arama + gerçek çalma (ölçüm ve ekran görüntüsü için).
fn demo_query() -> Option<String> {
    // Yalnız geliştirme derlemesinde: dağıtımda gizli bayraklar yok sayılır.
    if cfg!(not(debug_assertions)) {
        return None;
    }
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == "--demo-play")
        .and_then(|i| args.get(i + 1).cloned())
}

/// Gizli geliştirme bayrağı (dağıtım derlemesinde yok sayılır).
fn demo_flag(name: &str) -> bool {
    cfg!(debug_assertions) && std::env::args().any(|a| a == name)
}

/// `--demo-download "sorgu"`: aramanın ilk 5 şarkısını liste olarak indirir (ölçüm için).
fn demo_download_query() -> Option<String> {
    if cfg!(not(debug_assertions)) {
        return None;
    }
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == "--demo-download")
        .and_then(|i| args.get(i + 1).cloned())
}

/// İndirilen şarkının kapakları: arayüzün görsel önbelleğinden istediği adres ve boyutların
/// aynısı (çevrimdışıyken aynı anahtarla bulunsun diye).
fn cover_urls(t: &flowy_plugin_api::Track) -> Vec<(String, Option<u32>)> {
    use flowy_app::pages::{LARGE_ART_PX, NOW_ART_PX, ROW_ART_PX};
    let mut v = vec![
        (
            flowy_app::pages::row_art_url(t).to_string(),
            Some(ROW_ART_PX),
        ),
        (
            flowy_app::pages::large_art_url(&t.thumbnails),
            Some(LARGE_ART_PX),
        ),
    ];
    if let Some(th) = t.best_thumbnail(flowy_app::images::COVER_PX) {
        v.push((th.url.clone(), Some(flowy_app::images::COVER_PX)));
    }
    if let Some(th) = t.best_thumbnail(400) {
        v.push((th.url.clone(), None));
    }
    let (now, fallback) = flowy_app::pages::now_art_urls(&t.thumbnails);
    v.push((now, Some(NOW_ART_PX)));
    if let Some(f) = fallback {
        v.push((f, Some(NOW_ART_PX)));
    }
    v.retain(|(u, _)| !u.is_empty());
    v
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

/// Arka ucu (YouTube Music, ses motoru, sözler, denetleyici) ayrı iş parçacığında kurar.
fn start_core(
    store: Store,
    volume: f32,
    ytmusic_dir: PathBuf,
    media: Option<Arc<MediaCache>>,
    images_dir: PathBuf,
) {
    let _ = std::thread::Builder::new()
        .name("flowy-startup".into())
        .spawn(move || {
            // Bölge Windows ayarından; geçersiz ya da okunamazsa varsayılan (TR).
            #[cfg(windows)]
            let country = system::user_country();
            #[cfg(not(windows))]
            let country: Option<String> = None;
            let region = flowy_ytmusic::region::resolve_region(country.as_deref());
            let yt = match YtMusic::with_region(&ytmusic_dir, &region)
                .or_else(|_| YtMusic::new(&ytmusic_dir))
            {
                Ok(yt) => yt,
                Err(e) => {
                    warn(format!("YouTube Music başlatılamadı: {e:#}"));
                    post(|sh| sh.show_toast(t("YouTube Music başlatılamadı")));
                    post_pages(|p| p.set_meta_failed());
                    return;
                }
            };
            // Sayfalar sağlayıcıyı ses aygıtından bağımsız kullanır.
            let mut meta = match Meta::start(yt.clone()) {
                Ok(m) => m,
                Err(e) => {
                    warn(format!("ağ iş parçacığı başlatılamadı: {e:#}"));
                    post(|sh| sh.show_toast(t("YouTube Music başlatılamadı")));
                    post_pages(|p| p.set_meta_failed());
                    return;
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
                output_device: store.get(flowy_app::audio_ui::OUTPUT_DEVICE_KEY),
            };
            let (audio, player_events) = match AudioEngine::start(config) {
                Ok(v) => v,
                Err(e) => {
                    warn(format!("ses aygıtı açılamadı: {e:#}"));
                    post(|sh| sh.show_toast(t("Ses aygıtı açılamadı")));
                    return;
                }
            };
            flowy_app::pulse::set_source(audio.level_source());
            flowy_app::audio_ui::set_spectrum_source(audio.spectrum_source());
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
            let demo = demo_query();
            let demo_offline = demo_flag("--demo-offline");
            let demo_dl = demo_download_query();
            // Demo (ölçüm/ekran görüntüsü) her zaman kısık seste çalar.
            handle.send(AppCommand::SetVolume(if demo.is_some() || demo_offline {
                volume.min(0.15)
            } else {
                volume
            }));
            handle.send(AppCommand::SetCrossfadeMs(crossfade.min(12_000)));
            handle.send(AppCommand::SetNormalize(normalize));
            // Ekolayzer ve sessizliği atla kayıtlı değerleri çekirdekte; arayüz bunu ister.
            handle.send(AppCommand::RequestAudioSettings);
            handle.send(AppCommand::SetPreload(
                load_ui_prefs(&store)
                    .perf
                    .effective_preload_mode(flowy_app::game::engaged()),
            ));
            if demo.is_none() {
                restore_queue(&store, &handle);
            }
            flowy_app::mcp::set_backend(Some(flowy_app::mcp::Backend {
                handle: handle.clone(),
                meta: meta.clone(),
            }));
            {
                let h2 = handle.clone();
                let lists = meta.lists.clone();
                post_pages(move |p| {
                    p.set_lists(lists);
                    p.set_handle(h2);
                });
                let handle = handle.clone();
                post(move |sh| {
                    #[cfg(windows)]
                    system::set_handle(handle.clone());
                    sh.handle = Some(handle);
                    if let Some(ui) = sh_ui() {
                        ui.global::<AppState>().set_core_ready(true);
                    }
                });
            }
            if let Some(q) = demo {
                let handle = handle.clone();
                let yt = yt.clone();
                meta.spawn(async move { demo_play(yt, handle, &q).await });
            }
            if let Some(q) = demo_dl {
                let handle = handle.clone();
                let yt = yt.clone();
                meta.spawn(async move { demo_download(yt, handle, &q).await });
            }
            if demo_offline {
                // Önce indirilmemiş bir şarkı (çevrimdışıyken atlanmalı), sonra indirilenler.
                let mut tracks = vec![flowy_plugin_api::Track {
                    provider: "ytmusic".into(),
                    id: "jNQXAC9IVRw".into(),
                    title: "İndirilmemiş şarkı".into(),
                    artists: Vec::new(),
                    album: None,
                    duration_ms: None,
                    thumbnails: Vec::new(),
                    explicit: false,
                    view_count: None,
                }];
                tracks.extend(store.downloaded_tracks().unwrap_or_default());
                handle.send(AppCommand::PlayContext {
                    tracks,
                    start: 0,
                    source: QueueSource::Search,
                });
            }
            let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(0);
            *CORE_DONE.lock().unwrap_or_else(|p| p.into_inner()) = Some(done_rx);
            // Olay pompası: her olay UI iş parçacığında uygulanır. Olay döngüsü bittiyse
            // (kapanış) olaylar atılır, çekirdek kapanana kadar kanal boşaltılır.
            // İsteğe bağlı entegrasyonlar (scrobble, Discord): ayarlarla kapalı gelir.
            let integrations = Arc::new(flowy_integrations::Integrations::start(store.clone()));
            flowy_app::connections::set_integrations(Some(integrations.clone()));
            while let Ok(ev) = events.recv() {
                integrations.feed(&ev);
                flowy_app::mcp::observe(&ev);
                let _ = slint::invoke_from_event_loop(move || {
                    #[cfg(windows)]
                    system::apply(&ev);
                    #[cfg(target_os = "linux")]
                    linux::apply(&ev);
                    with_shell(|sh| sh.apply(ev));
                });
            }
            flowy_app::connections::set_integrations(None);
            flowy_app::mcp::set_backend(None);
            // Ayarlar sayfasında bir ağ işi hâlâ bir kopya tutsa bile kapanış burada biter.
            integrations.shutdown();
            drop(integrations);
            drop(done_tx);
        });
}

thread_local! {
    static UI: std::cell::RefCell<Option<slint::Weak<AppWindow>>> = const { std::cell::RefCell::new(None) };
}

fn sh_ui() -> Option<AppWindow> {
    UI.with(|u| u.borrow().as_ref().and_then(|w| w.upgrade()))
}

/// Demo araması (ölçüm/ekran görüntüsü): sayfaların kalıcı ağ çalışma zamanında çalışır.
async fn demo_play(yt: Arc<YtMusic>, handle: ControllerHandle, q: &str) {
    let q = q.to_string();
    match flowy_app::meta::guarded(async move { yt.search(&q).await }).await {
        Ok(res) if !res.tracks.is_empty() => handle.send(AppCommand::PlayContext {
            tracks: res.tracks,
            start: 0,
            source: QueueSource::Search,
        }),
        Ok(_) => post(|sh| sh.show_toast(t("Demo araması sonuç vermedi"))),
        Err(e) => {
            warn(format!("demo araması başarısız: {e}"));
            post(|sh| sh.show_toast(t("Demo araması başarısız")));
        }
    }
}

/// Demo indirmesi: aramanın ilk 5 şarkısı tek liste olarak indirilir.
async fn demo_download(yt: Arc<YtMusic>, handle: ControllerHandle, q: &str) {
    let q = q.to_string();
    match flowy_app::meta::guarded(async move { yt.search(&q).await }).await {
        Ok(res) if !res.tracks.is_empty() => {
            let tracks: Vec<_> = res.tracks.into_iter().take(5).collect();
            handle.send(AppCommand::DownloadCollection {
                kind: flowy_core::CollectionKind::Playlist,
                id: "demo".into(),
                title: "Demo indirme".into(),
                tracks,
            });
        }
        _ => warn("demo indirme araması başarısız"),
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
        persist(&tx, keys::VOLUME, v.clamp(0.0, 1.0));
    });
    let tx = store_tx.clone();
    s.on_toggle_mute(move || {
        let mut v = 0.0;
        with_shell(|sh| v = sh.toggle_mute());
        persist(&tx, keys::VOLUME, v);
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
    ui.global::<flowy_app::NowState>()
        .on_set_fullscreen(|on| with_shell(|sh| sh.set_lyrics_fullscreen(on)));
}

/// `--demo-route` ile verilen arama sorgusunun gönderilmeden önce beklediği süre.
const DEMO_QUERY_DELAY: std::time::Duration = std::time::Duration::from_secs(4);

/// `--demo-route <sayfa>[:kimlik]` (ekran görüntüsü için gizli bayrak): açılışta o sayfaya
/// gider. `search:<sorgu>` aramayı yapar; `palette[:<sorgu>]` hızlı arama paletini açar;
/// `settings:<kategori no>` ayrıntılı ayar kategorisini, `settings:?<sorgu>` ayar aramasını açar.
fn apply_demo_route(ui: &AppWindow) {
    use flowy_app::Page;
    // Yalnız geliştirme derlemesinde: dağıtımda gizli bayraklar yok sayılır.
    if cfg!(not(debug_assertions)) {
        return;
    }
    let args: Vec<String> = std::env::args().collect();
    let Some(spec) = args
        .iter()
        .position(|a| a == "--demo-route")
        .and_then(|i| args.get(i + 1).cloned())
    else {
        return;
    };
    let (name, id) = spec.split_once(':').unwrap_or((spec.as_str(), ""));
    let page = match name {
        "home" => Page::Home,
        "search" => Page::Search,
        "library" => Page::Library,
        "artist" => Page::Artist,
        "album" => Page::Album,
        "playlist" => Page::Playlist,
        "now" => Page::NowPlaying,
        "settings" => Page::Settings,
        "statistics" => Page::Statistics,
        "queue" => {
            ui.global::<AppState>().set_queue_open(true);
            return;
        }
        "palette" => {
            ui.global::<PaletteState>().invoke_show();
            if !id.is_empty() {
                let (weak, q) = (ui.as_weak(), SharedString::from(id));
                slint::Timer::single_shot(DEMO_QUERY_DELAY, move || {
                    if let Some(ui) = weak.upgrade() {
                        let p = ui.global::<PaletteState>();
                        p.set_text(q.clone());
                        p.invoke_edited(q);
                    }
                });
            }
            return;
        }
        _ => return,
    };
    if page == Page::Search && !id.is_empty() {
        with_shell(|sh| sh.navigate(page, ""));
        with_pages(|p| p.route_changed());
        // Ağ istemcisi arka planda hazırlanır; sorguyu biraz sonra gönder.
        let (weak, q) = (ui.as_weak(), SharedString::from(id));
        slint::Timer::single_shot(DEMO_QUERY_DELAY, move || {
            if let Some(ui) = weak.upgrade() {
                ui.global::<SearchState>().invoke_submit(q);
            }
        });
        return;
    }
    if page == Page::Settings && !id.is_empty() {
        // `settings:<kategori no>` ya da `settings:?<arama>`.
        with_shell(|sh| sh.navigate(page, ""));
        with_pages(|p| p.route_changed());
        let st = ui.global::<flowy_app::SettingsState>();
        match id.strip_prefix('?') {
            Some(q) => st.invoke_search(q.into()),
            None => st.set_category(id.parse().unwrap_or(0)),
        }
        return;
    }
    let id = id.to_string();
    with_shell(|sh| sh.navigate(page, &id));
    with_pages(|p| p.route_changed());
}

/// OpenGL ile açılamadıysa kendini yazılım çizimiyle yeniden başlatır.
fn relaunch_software() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut args =
        flowy_app::restart::relaunch_args(std::env::args().skip(1), std::process::id(), false);
    args.insert(0, SOFTWARE_FALLBACK_FLAG.into());
    flowy_app::restart::spawn(&exe, args).is_ok()
}

#[cfg(debug_assertions)]
fn probe_yt_library() {
    // The diagnostic never prints panic payloads, provider messages or paths.
    std::panic::set_hook(Box::new(|_| {}));
    let Ok(yt) = YtMusic::new(&resolve_dirs().ytmusic) else {
        eprintln!("setup error=Internal");
        return;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        eprintln!("setup error=Internal");
        return;
    };
    if let Err(e) = runtime.block_on(yt.probe_tv_library()) {
        eprintln!("setup error={:?}", e.kind);
    }
}

/// `--probe-home` (yalnız hata ayıklama derlemesi): ilk açılış ana sayfasını pencere açmadan
/// kurar ve rafları düz metin olarak yazar. Geçici, boş bir veri klasörü ve sahte anahtar
/// deposu kullanır: kullanıcının oturumu, geçmişi ve veritabanı okunmaz. Bölge `TR`.
#[cfg(debug_assertions)]
fn probe_home() {
    // Uygulamadaki gibi varsayılan yığınlı ayrı bir iş parçacığında (ana iş parçacığının
    // Windows yığını daha küçük).
    let _ = std::thread::Builder::new()
        .name("flowy-meta".into())
        .spawn(probe_home_run)
        .map(|h| h.join());
}

#[cfg(debug_assertions)]
fn probe_home_run() {
    use flowy_app::pages::controller::build_home_raw;
    use flowy_app::pages::home::{self, ArtistSet};
    use flowy_app::pages::home_filter::classify;
    use flowy_plugin_api::{HomeShelf, MediaItem};

    fn line(m: &MediaItem) -> String {
        let (kind, title) = match m {
            MediaItem::Track(t) => ("şarkı", t.title.as_str()),
            MediaItem::Album(a) => ("albüm", a.title.as_str()),
            MediaItem::Artist(a) => ("sanatçı", a.name.as_str()),
            MediaItem::Playlist(p) => ("liste", p.title.as_str()),
        };
        let by = match m {
            MediaItem::Playlist(p) => p.owner.clone().unwrap_or_default(),
            _ => home::item_artists(m)
                .iter()
                .map(|(_, n)| *n)
                .collect::<Vec<_>>()
                .join(", "),
        };
        format!("  - [{kind}] {title} | {by}")
    }
    fn print_shelf(s: &HomeShelf) {
        println!("== {} ({} öğe)", s.title, s.items.len());
        for m in &s.items {
            println!("{}", line(m));
        }
    }
    fn print_dropped(label: &str, items: &[MediaItem]) {
        let dropped: Vec<_> = items
            .iter()
            .filter_map(|m| classify(m).map(|r| (r, m)))
            .collect();
        println!("-- {label}: süzgeçte kalan {} öğe", dropped.len());
        for (r, m) in dropped {
            println!("{} <{r:?}>", line(m));
        }
    }

    // Tanı çıktısı panik içeriği, sağlayıcı iletisi ya da yol yazmaz.
    std::panic::set_hook(Box::new(|_| {}));
    let dir = std::env::temp_dir().join(format!("flowy-probe-home-{}", std::process::id()));
    if std::fs::create_dir_all(&dir).is_err() {
        eprintln!("setup error=Internal");
        return;
    }
    keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
    let yt = keyring::Entry::new("flowy-probe-home", "anon")
        .ok()
        .and_then(|e| YtMusic::with_keyring_entry(&dir, e).ok());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok();
    let (Some(yt), Some(runtime)) = (yt, runtime) else {
        eprintln!("setup error=Internal");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    println!("bölge={}", yt.region_code());

    // 1) Seçici ekranı: altındaki ülke rafı (uygulamadaki `picker_popular` ile aynı süzgeç).
    let title = flowy_ytmusic::region::popular_title(yt.region_code());
    match runtime.block_on(Box::pin(yt.popular_tracks())) {
        Ok(tracks) => {
            let clean = home::clean_popular(&tracks, &ArtistSet::default());
            let shelf = HomeShelf {
                title: format!("{title} [seçici]"),
                items: clean
                    .into_iter()
                    .take(home::SHELF_LIMIT)
                    .map(MediaItem::Track)
                    .collect(),
            };
            print_shelf(&shelf);
            let raw: Vec<MediaItem> = tracks.into_iter().map(MediaItem::Track).collect();
            print_dropped("seçici ham liste", &raw);
        }
        Err(e) => println!("seçici ülke rafı error={:?}", e.kind),
    }

    // 2) Seçici geçildikten sonraki ilk ana sayfa: geçmiş, tohum ve hesap yok.
    let raw = runtime.block_on(Box::pin(build_home_raw(
        yt.clone(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        ArtistSet::default(),
        false,
    )));
    match raw {
        Ok(raw) => {
            for s in home::compose_remote(&raw, &ArtistSet::default(), false) {
                print_shelf(&s);
            }
            let popular: Vec<MediaItem> =
                raw.popular.iter().cloned().map(MediaItem::Track).collect();
            print_dropped("ülke ham liste", &popular);
            let albums: Vec<MediaItem> = raw
                .new_albums
                .iter()
                .cloned()
                .map(MediaItem::Album)
                .collect();
            print_dropped("yeni albümler ham liste", &albums);
        }
        Err(e) => println!("ana sayfa error={:?}", e.kind),
    }
    drop(runtime);
    let _ = std::fs::remove_dir_all(&dir);
}

fn open_deep_link(link: flowy_integrations::deep_link::DeepLink) {
    with_pages(|p| p.open_deep_link(link));
}

/// Birlikte dinleme daveti gelince pencereyi gösterir (tepsideyse geri getirir) ve öne alır.
fn activate_window() {
    #[cfg(windows)]
    system::show_main_window();
    #[cfg(target_os = "linux")]
    if let Some(ui) = sh_ui() {
        flowy_app::window::show_main(ui.window());
    }
}

/// Discord "Katıl" Flowy kapalıyken uygulamayı başlatabilsin diye `discord-<kimlik>` protokolünü
/// ayarlara göre eşitler (etkinse yazar, kapalıysa siler; yalnız kurulu kopyada). Özel veri
/// klasöründe (geliştirme/test) kayıt defterine dokunulmaz.
#[cfg(windows)]
fn apply_discord_launch(enabled: bool, app_id: &str, previous: Option<&str>) {
    if std::env::var_os("FLOWY_DATA_DIR").is_some_and(|v| !v.is_empty()) {
        return;
    }
    if let Err(e) = system::sync_discord_launch(enabled, app_id, previous) {
        warn(format!("Discord başlatma komutu eşitlenemedi: {e}"));
    }
}

/// Açılışta mevcut ayara göre eşitler; ayarlar değiştikçe bağlantı kaydı (connections) yeniden eşitler.
#[cfg(windows)]
fn register_discord_launch(store: &Store) {
    use flowy_integrations::{DEFAULT_DISCORD_APP_ID, keys, resolve_discord_app_id};
    let app_id = resolve_discord_app_id(
        &store
            .get::<String>(keys::DISCORD_APP_ID)
            .unwrap_or_default(),
        DEFAULT_DISCORD_APP_ID,
    );
    apply_discord_launch(flowy_integrations::discord_enabled(store), &app_id, None);
    flowy_app::connections::set_discord_launch_sync(apply_discord_launch);
}

/// Deneme derlemesi kendi klasöründe çalışır: `%LOCALAPPDATA%\Flowy Deneme`. Kurulu Flowy'nin
/// kitaplığı, ayarları ve güncelleme klasörü açılmaz.
fn use_trial_dir() {
    let given = std::env::var_os("FLOWY_DATA_DIR").is_some_and(|v| !v.is_empty());
    if option_env!("FLOWY_DENEME").is_none() || given {
        return;
    }
    #[cfg(target_os = "linux")]
    let dir = flowy_app::linux_desktop::xdg("XDG_DATA_HOME", ".local/share")
        .expect("HOME")
        .join("flowy-trial");
    #[cfg(not(target_os = "linux"))]
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Flowy Deneme");
    // SAFETY: `main`in ilk işi; henüz başka iş parçacığı yok.
    unsafe { std::env::set_var("FLOWY_DATA_DIR", dir) };
}

fn main() {
    use_trial_dir();
    #[cfg(windows)]
    harden_dll_search();
    // Giriş penceresi (ayrı süreç) günlük, çökme raporu, tek örnek kilidi ve veritabanından
    // önce ayrılır (bkz. `web_login`).
    if flowy_app::web_login::run_child_if_requested() {
        return;
    }
    // Protokol bağlantısı yalnız izin listesindeki bayraklarla birleşebilir (bkz. `launch`).
    #[cfg(not(target_os = "linux"))]
    let deep_link = match flowy_app::launch::parse_args(std::env::args_os().skip(1)) {
        flowy_app::launch::Launch::Run(link) => link,
        flowy_app::launch::Launch::Reject => return,
    };
    if cfg!(debug_assertions) && std::env::args_os().any(|arg| arg == "--probe-yt-library") {
        #[cfg(debug_assertions)]
        probe_yt_library();
        return;
    }
    if cfg!(debug_assertions) && std::env::args_os().any(|arg| arg == "--probe-home") {
        #[cfg(debug_assertions)]
        probe_home();
        return;
    }
    #[cfg(target_os = "linux")]
    let instance = match linux::instance::Instance::acquire() {
        Ok(Some(instance)) => instance,
        Ok(None) => return,
        Err(e) => {
            eprintln!("Flowy: {e}");
            return;
        }
    };
    #[cfg(target_os = "linux")]
    flowy_app::linux_secrets::install();
    // Dosya günlüğü, panik kancası ve stderr yönlendirmesi her şeyden önce: açılıştaki
    // hatalar da `logs/` altına düşer. Panik iletisi ve yığın maskelenerek yalnız yerel rapora
    // yazılır; gönderim kullanıcının onayıyla olur (Ayarlar > Gizlilik).
    let dirs = resolve_dirs();
    #[cfg(target_os = "linux")]
    if let Err(e) = flowy_app::linux_desktop::prepare_dirs(&dirs) {
        eprintln!("Flowy: {e}");
        return;
    }
    flowy_app::diag::init(&dirs.logs, env!("CARGO_PKG_VERSION"));
    #[cfg(windows)]
    flowy_app::diag::capture_stderr();
    flowy_app::diag::install_panic_hook(None);
    // `--apply-update` ile başlatıldıysa güncellemeyi uygular ve çıkar; yoksa hemen döner.
    #[cfg(target_os = "linux")]
    let update_dir = PathBuf::new();
    #[cfg(not(target_os = "linux"))]
    let update_dir = resolve_update_dir();
    #[cfg(not(target_os = "linux"))]
    flowy_update::apply_pending_update_and_exit(
        std::env::args_os(),
        env!("CARGO_PKG_VERSION"),
        &update_dir,
    );

    #[cfg(windows)]
    {
        let custom_dir = std::env::var_os("FLOWY_DATA_DIR").is_some_and(|v| !v.is_empty());
        // Yeniden başlatılan süreç "var olan örneği öne getirip çık" yoluna hiç girmez: eski
        // sürecin bitmesini bekler ve kilidi aldıktan sonra açılır.
        let can_start = match flowy_app::restart::parse_restart_pid(std::env::args()) {
            Some(old_pid) => {
                system::handover_after_restart(old_pid, custom_dir, deep_link.as_ref())
            }
            None => system::single_instance(custom_dir, deep_link.as_ref()),
        };
        if !can_start {
            return;
        }
        if !custom_dir && let Err(e) = system::register_portable_protocol() {
            warn(format!("Flowy bağlantı protokolü kaydedilemedi: {e}"));
        }
    }
    let fallback_run = std::env::args().any(|a| a == SOFTWARE_FALLBACK_FLAG);

    // Ayarlar pencereden önce gerekir: arka uç, zemin efekti ve saydam pencere gösterimden
    // önce seçilir. Bu tek SQLite açılışı olay döngüsü başlamadan yapılır.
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
    if !store_error && let Err(e) = flowy_app::setup::prepare(&store) {
        warn(format!("kurulum başlangıcı kaydedilemedi: {e:#}"));
    }
    #[cfg(windows)]
    if !store_error {
        register_discord_launch(&store);
    }
    let light_pref: bool = store.get(keys::LIGHT_MODE).unwrap_or(false);
    let gl_failed: bool = store.get(keys::GL_FAILED).unwrap_or(false);
    let light = light_pref || gl_failed || fallback_run;
    let language = store.get::<String>(keys::LANGUAGE).unwrap_or_default();
    let language_index = flowy_app::i18n::option_index(&language);
    #[cfg(target_os = "linux")]
    let backdrop = Backdrop::None;
    #[cfg(not(target_os = "linux"))]
    let backdrop = if light {
        // Yazılım çizicisi saydam pencereyi düzgün çizmiyor (Faz 0).
        Backdrop::None
    } else {
        Backdrop::parse(&flowy_app::pages::settings::stored_backdrop(&store))
    };
    let volume: f32 = store
        .get::<f32>(keys::VOLUME)
        .unwrap_or(0.6)
        .clamp(0.0, 1.0);

    let switched = match backend::apply(light, backdrop) {
        Ok(sw) => sw,
        Err(e) => {
            warn(format!("çizim arka ucu seçilemedi: {e}"));
            std::process::exit(1);
        }
    };
    let backdrop = if switched { Backdrop::None } else { backdrop };

    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            warn(format!("pencere oluşturulamadı: {e}"));
            if !light {
                // Gerçek OpenGL başlatma hatası: sonraki açılışlar doğrudan yazılım çizimiyle.
                if let Err(e) = store.set(keys::GL_FAILED, &true) {
                    warn(format!("ayar kaydedilemedi ({}): {e:#}", keys::GL_FAILED));
                }
            }
            if !light && relaunch_software() {
                return;
            }
            std::process::exit(1);
        }
    };
    let tag = flowy_app::i18n::resolve(&language);
    if let Err(e) = flowy_app::i18n::select(tag) {
        warn(format!("arayüz dili seçilemedi ({tag}): {e}"));
    }
    let prefs = load_ui_prefs(&store);
    ui.global::<flowy_app::SettingsState>()
        .set_language(language_index);
    UI.with(|u| *u.borrow_mut() = Some(ui.as_weak()));

    let settings = ui.global::<Settings>();
    settings.set_japanese_font(flowy_app::i18n::active() == "ja");
    settings.set_light_mode(light);
    // Pencere (hafif mod dışında) saydam oluşturulur: Mica/Acrylic sonradan, yeniden
    // başlatmadan açılıp kapanabilir. Gerçek değer pencere hazır olunca yazılır.
    #[cfg(target_os = "linux")]
    settings.set_linux(true);
    settings.set_backdrop_active(!cfg!(target_os = "linux") && !light && !switched);
    apply_ui_prefs(&ui, &prefs);
    #[cfg(target_os = "linux")]
    flowy_app::linux_desktop::watch_settings();
    let _display_watch = flowy_app::display_prefs::watch(&ui);
    ui.global::<AppState>().set_volume(volume);

    Shell::install(&ui);
    flowy_app::audio_ui::install(&ui);
    flowy_app::headphones::install(&ui, dirs.images.with_file_name("headphones"));
    flowy_app::pulse::install(&ui);
    with_shell(|sh| sh.set_prefs(shell_prefs(&prefs, light)));
    let (loader, thumbs) = ImageLoader::spawn(
        dirs.images.clone(),
        prefs.perf.image_cache.disk_bytes(),
        light,
        |res| post(move |sh| sh.on_image(res)),
        |res| post_pages(move |p| p.on_thumb(res)),
    );
    with_shell(|sh| sh.set_images(loader));

    let store_tx = spawn_store_worker(store.clone());
    let language_tx = store_tx.clone();
    let language_ui = ui.as_weak();
    ui.global::<flowy_app::SettingsState>()
        .on_set_language(move |index| {
            let (Some(value), Some(ui)) = (flowy_app::i18n::option(index), language_ui.upgrade())
            else {
                return;
            };
            let st = ui.global::<flowy_app::SettingsState>();
            let previous_index = st.get_language();
            let previous_restart = st.get_language_restart();
            st.set_language(index);
            st.set_language_restart(flowy_app::i18n::resolve(value) != flowy_app::i18n::active());
            if language_tx
                .send(Box::new(move |store: &Store| {
                    if let Err(e) = store.set(keys::LANGUAGE, &value) {
                        warn(format!("dil ayarı kaydedilemedi: {e:#}"));
                        let previous = store.get::<String>(keys::LANGUAGE).unwrap_or_default();
                        let prev_index = flowy_app::i18n::option_index(&previous);
                        let prev_restart =
                            flowy_app::i18n::resolve(&previous) != flowy_app::i18n::active();
                        post(move |shell| {
                            if let Some(ui) = sh_ui() {
                                let st = ui.global::<flowy_app::SettingsState>();
                                if st.get_language() == index {
                                    st.set_language(prev_index);
                                    st.set_language_restart(prev_restart);
                                }
                            }
                            shell.show_toast(t("Dil ayarı kaydedilemedi."));
                        });
                    }
                }))
                .is_err()
            {
                warn("dil ayarı kaydedilemedi: depo işçisi kapalı");
                st.set_language(previous_index);
                st.set_language_restart(previous_restart);
                with_shell(|shell| shell.show_toast(t("Dil ayarı kaydedilemedi.")));
            }
        });
    if prefs.perf.preload && store.get::<bool>(keys::PRELOAD) == Some(false) {
        persist(&store_tx, keys::PRELOAD, "on");
    }
    wire_callbacks(&ui, &store_tx);
    flowy_app::mini_player::install(&ui, &store, store_tx.clone());
    let _output_watch = flowy_app::audio_ui::watch_outputs(&ui, &store, store_tx.clone());
    PagesCtl::install(
        &ui,
        store_tx.clone(),
        dirs.images.clone(),
        prefs.perf.image_cache.ui_bytes(),
        store.counter_enabled(),
    );
    if !store_error {
        flowy_app::setup::install(&ui, &store, &store_tx);
    }
    flowy_app::listen_together::install(&ui, activate_window);
    if let Some(dir) = dirs.db.parent() {
        let dir = dir.to_path_buf();
        // Yapay zekâ ajanları için isteğe bağlı yerel bağlantı (varsayılan kapalı).
        #[cfg(not(target_os = "linux"))]
        flowy_app::mcp::install(&ui, &store, &store_tx, dir.clone());
        with_pages(|p| p.set_data_dir(dir));
    }
    with_pages(|p| p.set_thumbs(thumbs));
    // Açılışta çalışan çizim arka ucu: bunu değiştiren ayar otomatik yeniden başlatma getirir.
    with_pages(|p| p.set_renderer_baseline(light || switched));
    with_pages(|p| {
        p.set_crash_pref(
            flowy_app::reports::CrashPref::parse(
                &store.get::<String>(keys::CRASH_REPORTS).unwrap_or_default(),
            ),
            false,
        )
    });
    {
        // Önceki oturumların gönderilmemiş raporları (bu oturumun bekçisi daha kurulmadı).
        let logs = dirs.logs.clone();
        let _ = std::thread::Builder::new()
            .name("flowy-rapor-tara".into())
            .spawn(move || {
                // Kancanın maskesiz yazdığı önceki raporlar sorulmadan önce maskelenir.
                flowy_app::diag::sanitize_pending(&logs);
                let pending = flowy_app::diag::pending_reports(&logs);
                if !pending.is_empty() {
                    post_pages(move |p| p.crash_reports_found(pending));
                }
            });
    }
    #[cfg(not(target_os = "linux"))]
    {
        flowy_app::game::init_config(flowy_app::game::Config::load(&store));
        with_pages(|p| p.show_game_config(&flowy_app::game::config()));
    }
    flowy_app::update::start(&ui, store.clone(), update_dir);
    apply_demo_route(&ui);
    #[cfg(target_os = "linux")]
    instance.open_initial();
    #[cfg(not(target_os = "linux"))]
    if let Some(link) = deep_link {
        open_deep_link(link);
    }
    #[cfg(feature = "perf-probe")]
    perf_probe::start(&ui);
    let _ = store_tx.send(Box::new(|st: &Store| {
        let (pinned, lists, folders) = bridge::load_sidebar_with_folders(st);
        post(move |sh| sh.set_sidebar(pinned, lists, folders));
    }));

    // Without the real database the cache index is empty: the cache stays off rather than
    // treating every cached and downloaded file as unknown.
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
    #[cfg(target_os = "linux")]
    linux::install(&ui, &store, dirs.images.clone());
    start_core(
        store.clone(),
        volume,
        dirs.ytmusic.clone(),
        media,
        dirs.images.clone(),
    );

    if store_error {
        with_shell(|sh| {
            sh.show_toast(t(
                "Veritabanı açılamadı: ayarlar kaydedilmeyecek, önbellek ve indirmeler kapalı",
            ))
        });
    }
    if switched {
        // OpenGL arka ucu seçilemedi: sonraki açılışlar doğrudan yazılım çizimiyle başlar.
        // (`--software-fallback` ile yeniden başlatmada bayrağı yeniden başlatan süreç yazar.)
        persist(&store_tx, keys::GL_FAILED, true);
    }
    if switched || fallback_run {
        with_shell(|sh| sh.show_toast(t(FALLBACK_TOAST)));
    }
    #[cfg(windows)]
    {
        system::prepare(dirs.images, &store, &store_tx);
        system::bind_settings(
            &ui,
            std::env::var_os("FLOWY_DATA_DIR").is_some_and(|v| !v.is_empty()),
        );
        system::restore_window(ui.window(), &store);
    }
    schedule_backdrop(ui.as_weak(), backdrop, move |res| {
        #[cfg(windows)]
        if let Some(ui) = sh_ui() {
            system::attach(&ui);
            if let Some(h) = flowy_app::window::win32_hwnd(ui.window()) {
                flowy_app::diag::set_ui_window(h.0 as isize);
            }
        }
        if res == BackdropResult::Applied
            && let Some(ui) = sh_ui()
        {
            ui.global::<Settings>()
                .set_backdrop_active(backdrop != Backdrop::None);
        }
        if let BackdropResult::Failed(e) = res {
            warn(format!("pencere zemini uygulanamadı: {e}"));
            if let Some(ui) = sh_ui() {
                ui.global::<Settings>().set_backdrop_active(false);
                ui.global::<flowy_app::SettingsState>()
                    .set_backdrop_failed(true);
            }
        }
    });

    #[cfg(not(target_os = "linux"))]
    let bar_style =
        titlebar::BarStyle::from_setting(store.get::<String>(keys::TITLEBAR).as_deref());
    #[cfg(not(target_os = "linux"))]
    ui.global::<flowy_app::SettingsState>()
        .set_titlebar(titlebar::BarStyle::index_of(bar_style));
    #[cfg(not(target_os = "linux"))]
    if let Some(style) = bar_style {
        ui.global::<Settings>().set_tb_style(style.slint_index());
        ui.global::<Settings>().set_titlebar(true);
        titlebar::schedule_install(ui.as_weak(), 0);
    }
    wire_window_buttons(&ui);
    watch_minimized(&ui);
    wire_restart(&ui, store.clone(), store_tx.clone());
    #[cfg(debug_assertions)]
    schedule_test_restart(&store, &store_tx);

    // Kuyruk pencere kapanırken kaydedilir: kapanış sonrası adımlar (çekirdeği bekleme,
    // güncelleme) uzasa ya da süreç zorla bitirilse de son kuyruk kaybolmaz.
    {
        let store = store.clone();
        ui.window().on_close_requested(move || {
            #[cfg(target_os = "linux")]
            if linux::close_to_tray() {
                return slint::CloseRequestResponse::KeepWindowShown;
            }
            save_queue(&store);
            // Ana pencere kapanınca mini oynatıcı arkada uygulamayı canlı tutmasın.
            flowy_app::mini_player::close();
            slint::CloseRequestResponse::HideWindow
        });
    }
    // Donma bekçisi: arayüz 500 ms'de bir kalp atışı bırakır; 5 sn atış yoksa ve pencere
    // iletilere yanıt vermiyorsa `logs/hang-*.txt` (ve oturumda bir küçük döküm) yazılır.
    let heartbeat = slint::Timer::default();
    heartbeat.start(
        slint::TimerMode::Repeated,
        flowy_app::diag::BEAT_EVERY,
        flowy_app::diag::beat,
    );
    flowy_app::diag::start_watchdog(flowy_app::diag::WatchdogConfig {
        dir: dirs.logs.clone(),
        threshold: flowy_app::diag::HANG_AFTER,
        poll: Duration::from_secs(1),
        dump_dir: flowy_app::diag::local_dump_dir(),
    });
    let run = ui.run();
    // Kapanış işleri (konum yazma, çekirdeği bekleme, güncelleme) donma sayılmaz.
    drop(heartbeat);
    flowy_app::diag::disarm();
    flowy_app::mini_player::flush_position();
    flowy_app::listen_together::shutdown();
    #[cfg(windows)]
    {
        system::save_window(&store);
        system::shutdown();
    }
    on_exit(&store);
    if let Err(e) = run {
        warn(format!("olay döngüsü hatası: {e}"));
        if !light && relaunch_software() {
            return;
        }
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_is_aborted_when_the_queue_was_not_saved() {
        assert_eq!(restart_gate(|| true, || false), Err(RESTART_QUEUE_TOAST));
        assert_eq!(restart_gate(|| false, || true), Err(RESTART_SETTINGS_TOAST));
        assert_eq!(restart_gate(|| true, || true), Ok(()));
    }

    #[test]
    fn queue_save_is_not_attempted_when_settings_did_not_flush() {
        let mut saved = false;
        assert!(
            restart_gate(
                || false,
                || {
                    saved = true;
                    true
                }
            )
            .is_err()
        );
        assert!(!saved);
    }

    #[test]
    fn missing_snapshot_reply_is_a_failed_save_and_keeps_the_old_record() {
        let store = Store::open_in_memory().unwrap();
        let old = bridge::SavedQueue {
            tracks: Vec::new(),
            source: "single".into(),
            position_ms: 42,
            from_source: Vec::new(),
        };
        store.set(keys::LAST_QUEUE, &old).unwrap();

        // The core never answers within the wait.
        let (_tx, rx) = crossbeam_channel::bounded(1);
        assert!(!store_snapshot(&store, &rx, Duration::from_millis(10)));
        // The core is gone.
        let (tx, rx) = crossbeam_channel::bounded(1);
        drop(tx);
        assert!(!store_snapshot(&store, &rx, Duration::from_millis(10)));
        assert_eq!(store.get::<bridge::SavedQueue>(keys::LAST_QUEUE), Some(old));
    }

    #[test]
    fn empty_queue_reply_completes_the_save() {
        let store = Store::open_in_memory().unwrap();
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(None).unwrap();
        assert!(store_snapshot(&store, &rx, Duration::from_millis(10)));
    }
}
