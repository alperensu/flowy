// Windows'ta konsol penceresi açılmasın (release).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

use crossbeam_channel::{Sender, unbounded};
use flowy_app::backend::{self, FALLBACK_TOAST, SOFTWARE_FALLBACK_FLAG};
use flowy_app::bridge::{self, Shell, post, with_shell};
use flowy_app::images::ImageLoader;
use flowy_app::window::{Backdrop, BackdropResult, schedule_backdrop};
use flowy_app::{AppState, AppWindow, DataDirs, Settings, data_dirs, keys, warn};
use flowy_audio::{AudioEngine, EngineConfig};
use flowy_core::{AppCommand, Controller, ControllerHandle, QueueSource};
use flowy_lrclib::LrcLib;
use flowy_plugin_api::MetadataProvider;
use flowy_store::Store;
use flowy_ytmusic::YtMusic;
use slint::ComponentHandle;

type StoreJob = Box<dyn FnOnce(&Store) + Send>;

fn resolve_dirs() -> DataDirs {
    let env = |v: &str| {
        std::env::var_os(v)
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    };
    data_dirs(
        std::env::var_os("FLOWY_DATA_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        env("APPDATA"),
        env("LOCALAPPDATA"),
    )
}

/// Store'a yazma/okuma işleri UI iş parçacığının dışında, sırayla çalışır.
fn spawn_store_worker(store: Store) -> Sender<StoreJob> {
    let (tx, rx) = unbounded::<StoreJob>();
    let _ = std::thread::Builder::new()
        .name("flowy-store".into())
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                job(&store);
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
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == "--demo-play")
        .and_then(|i| args.get(i + 1).cloned())
}

/// Arka ucu (YouTube Music, ses motoru, sözler, denetleyici) ayrı iş parçacığında kurar.
fn start_core(store: Store, volume: f32, ytmusic_dir: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("flowy-startup".into())
        .spawn(move || {
            let yt = match YtMusic::new(&ytmusic_dir) {
                Ok(yt) => yt,
                Err(e) => {
                    warn(format!("YouTube Music başlatılamadı: {e:#}"));
                    post(|sh| sh.show_toast("YouTube Music başlatılamadı"));
                    return;
                }
            };
            let config = EngineConfig {
                rewriter: yt.url_rewriter(),
                position_interval_ms: 100,
                near_end_ms: 15_000,
            };
            let (audio, player_events) = match AudioEngine::start(config) {
                Ok(v) => v,
                Err(e) => {
                    warn(format!("ses aygıtı açılamadı: {e:#}"));
                    post(|sh| sh.show_toast("Ses aygıtı açılamadı"));
                    return;
                }
            };
            let (handle, events) = Controller::new(
                yt.clone(),
                yt.clone(),
                Arc::new(LrcLib::new()),
                audio,
                player_events,
                store,
            );
            let demo = demo_query();
            // Demo (ölçüm/ekran görüntüsü) her zaman kısık seste çalar.
            handle.send(AppCommand::SetVolume(if demo.is_some() {
                volume.min(0.15)
            } else {
                volume
            }));
            {
                let handle = handle.clone();
                post(move |sh| {
                    sh.handle = Some(handle);
                    if let Some(ui) = sh_ui() {
                        ui.global::<AppState>().set_core_ready(true);
                    }
                });
            }
            if let Some(q) = demo {
                let handle = handle.clone();
                let _ = std::thread::Builder::new()
                    .name("flowy-demo".into())
                    .spawn(move || demo_play(yt, handle, &q));
            }
            // Olay pompası: her olay UI iş parçacığında uygulanır.
            while let Ok(ev) = events.recv() {
                if slint::invoke_from_event_loop(move || with_shell(|sh| sh.apply(ev))).is_err() {
                    break;
                }
            }
        });
}

thread_local! {
    static UI: std::cell::RefCell<Option<slint::Weak<AppWindow>>> = const { std::cell::RefCell::new(None) };
}

fn sh_ui() -> Option<AppWindow> {
    UI.with(|u| u.borrow().as_ref().and_then(|w| w.upgrade()))
}

/// Demo araması. Çalışma zamanı süreç boyunca bu iş parçacığında açık kalır: `YtMusic`in
/// HTTP bağlantı havuzu bu çalışma zamanında açılan bağlantıları da tutar; çalışma zamanı
/// bırakılırsa denetleyicinin sonraki istekleri ölü bağlantılara düşebilir.
fn demo_play(yt: Arc<YtMusic>, handle: ControllerHandle, q: &str) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            warn(format!("demo çalışma zamanı kurulamadı: {e}"));
            return;
        }
    };
    rt.block_on(async move {
        match yt.search(q).await {
            Ok(res) if !res.tracks.is_empty() => handle.send(AppCommand::PlayContext {
                tracks: res.tracks,
                start: 0,
                source: QueueSource::Search,
            }),
            Ok(_) => post(|sh| sh.show_toast("Demo araması sonuç vermedi")),
            Err(e) => {
                warn(format!("demo araması başarısız: {e}"));
                post(|sh| sh.show_toast("Demo araması başarısız"));
            }
        }
        std::future::pending::<()>().await
    });
}

fn wire_callbacks(ui: &AppWindow, store_tx: &Sender<StoreJob>) {
    let s = ui.global::<AppState>();
    s.on_toggle_play(|| with_shell(|sh| sh.send(AppCommand::TogglePlay)));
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
    s.on_navigate(|page, id| with_shell(|sh| sh.navigate(page, &id)));
    s.on_go_back(|| with_shell(|sh| sh.go_back()));
}

/// OpenGL ile açılamadıysa kendini yazılım çizimiyle yeniden başlatır.
fn relaunch_software() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    args.push(SOFTWARE_FALLBACK_FLAG.into());
    std::process::Command::new(exe).args(args).spawn().is_ok()
}

fn main() {
    let fallback_run = std::env::args().any(|a| a == SOFTWARE_FALLBACK_FLAG);
    let dirs = resolve_dirs();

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
    let light_pref: bool = store.get(keys::LIGHT_MODE).unwrap_or(false);
    let gl_failed: bool = store.get(keys::GL_FAILED).unwrap_or(false);
    let light = light_pref || gl_failed || fallback_run;
    let transparency: bool = store.get(keys::TRANSPARENCY).unwrap_or(true);
    let backdrop = if light {
        // Yazılım çizicisi saydam pencereyi düzgün çizmiyor (Faz 0).
        Backdrop::None
    } else {
        Backdrop::parse(&store.get::<String>(keys::BACKDROP).unwrap_or_default())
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
    UI.with(|u| *u.borrow_mut() = Some(ui.as_weak()));

    let settings = ui.global::<Settings>();
    settings.set_light_mode(light);
    settings.set_transparency(transparency);
    settings.set_backdrop_active(backdrop != Backdrop::None);
    ui.global::<AppState>().set_volume(volume);

    Shell::install(&ui);
    let loader = ImageLoader::spawn(dirs.images.clone(), |res| post(move |sh| sh.on_image(res)));
    with_shell(|sh| sh.set_images(loader));

    let store_tx = spawn_store_worker(store.clone());
    wire_callbacks(&ui, &store_tx);
    let _ = store_tx.send(Box::new(|st: &Store| {
        let (pinned, lists) = bridge::load_sidebar(st);
        post(move |sh| sh.set_sidebar(pinned, lists));
    }));

    start_core(store, volume, dirs.ytmusic.clone());

    if store_error {
        with_shell(|sh| sh.show_toast("Veritabanı açılamadı, ayarlar kaydedilmeyecek"));
    }
    if switched {
        // OpenGL arka ucu seçilemedi: sonraki açılışlar doğrudan yazılım çizimiyle başlar.
        // (`--software-fallback` ile yeniden başlatmada bayrağı yeniden başlatan süreç yazar.)
        persist(&store_tx, keys::GL_FAILED, true);
    }
    if switched || fallback_run {
        with_shell(|sh| sh.show_toast(FALLBACK_TOAST));
    }
    schedule_backdrop(ui.as_weak(), backdrop, |res| {
        if let BackdropResult::Failed(e) = res {
            warn(format!("pencere zemini uygulanamadı: {e}"));
            if let Some(ui) = sh_ui() {
                ui.global::<Settings>().set_backdrop_active(false);
            }
        }
    });

    if let Err(e) = ui.run() {
        warn(format!("olay döngüsü hatası: {e}"));
        if !light && relaunch_software() {
            return;
        }
        std::process::exit(1);
    }
}
