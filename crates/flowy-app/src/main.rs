// Windows'ta konsol penceresi açılmasın (release).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

use crossbeam_channel::{Sender, unbounded};
use flowy_app::backend::{self, FALLBACK_TOAST, SOFTWARE_FALLBACK_FLAG};
use flowy_app::bridge::{self, Shell, post, with_shell};
use flowy_app::images::ImageLoader;
use flowy_app::window::{Backdrop, BackdropResult, schedule_backdrop};
use flowy_app::{AppState, AppWindow, Settings, keys};
use flowy_audio::{AudioEngine, EngineConfig};
use flowy_core::{AppCommand, Controller, QueueSource};
use flowy_lrclib::LrcLib;
use flowy_plugin_api::MetadataProvider;
use flowy_store::Store;
use flowy_ytmusic::YtMusic;
use slint::ComponentHandle;

type StoreJob = Box<dyn FnOnce(&Store) + Send>;

fn env_dir(var: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Flowy")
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

/// `--demo-play "sorgu"`: gerçek arama + gerçek çalma (ölçüm ve ekran görüntüsü için).
fn demo_query() -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == "--demo-play")
        .and_then(|i| args.get(i + 1).cloned())
}

/// Arka ucu (YouTube Music, ses motoru, sözler, denetleyici) ayrı iş parçacığında kurar.
fn start_core(store: Store, volume: f32) {
    let _ = std::thread::Builder::new()
        .name("flowy-startup".into())
        .spawn(move || {
            let yt = match YtMusic::new(&env_dir("LOCALAPPDATA").join("ytmusic")) {
                Ok(yt) => yt,
                Err(e) => {
                    let msg = format!("YouTube Music başlatılamadı: {e:#}");
                    post(move |sh| sh.show_toast(&msg));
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
                    let msg = format!("Ses aygıtı açılamadı: {e:#}");
                    post(move |sh| sh.show_toast(&msg));
                    return;
                }
            };
            // `Controller::new` kendi çalışma zamanını yalnız zamanlayıcıyla kurar; sağlayıcıların
            // ağ isteği (rustypipe/reqwest) G/Ç sürücüsü ister. Bu yüzden denetleyici, G/Ç ve
            // zamanlayıcısı açık kendi çalışma zamanımızda `Controller::spawn` ile başlatılır.
            let (ready_tx, ready_rx) = crossbeam_channel::bounded(1);
            {
                let yt = yt.clone();
                let spawned =
                    std::thread::Builder::new()
                        .name("flowy-core".into())
                        .spawn(move || {
                            let rt = match tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                            {
                                Ok(rt) => rt,
                                Err(e) => {
                                    eprintln!("flowy: çekirdek çalışma zamanı kurulamadı: {e}");
                                    return;
                                }
                            };
                            rt.block_on(async move {
                                let pair = Controller::spawn(
                                    yt.clone(),
                                    yt,
                                    Arc::new(LrcLib::new()),
                                    Arc::new(audio),
                                    player_events,
                                    store,
                                );
                                let _ = ready_tx.send(pair);
                                std::future::pending::<()>().await
                            });
                        });
                if spawned.is_err() {
                    post(|sh| sh.show_toast("Çekirdek başlatılamadı"));
                    return;
                }
            }
            let Ok((handle, events)) = ready_rx.recv() else {
                post(|sh| sh.show_toast("Çekirdek başlatılamadı"));
                return;
            };
            let demo = demo_query();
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
                let yt = yt.clone();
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

fn demo_play(yt: Arc<YtMusic>, handle: flowy_core::ControllerHandle, q: &str) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    match rt.block_on(yt.search(q)) {
        Ok(res) if !res.tracks.is_empty() => handle.send(AppCommand::PlayContext {
            tracks: res.tracks,
            start: 0,
            source: QueueSource::Search,
        }),
        Ok(_) => post(|sh| sh.show_toast("Demo araması sonuç vermedi")),
        Err(e) => {
            let msg = format!("Demo araması başarısız: {e}");
            post(move |sh| sh.show_toast(&msg));
        }
    }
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
        let _ = tx.send(Box::new(move |st: &Store| {
            let _ = st.set(keys::VOLUME, &v);
        }));
    });
    let tx = store_tx.clone();
    s.on_toggle_mute(move || {
        let mut v = 0.0;
        with_shell(|sh| v = sh.toggle_mute());
        let _ = tx.send(Box::new(move |st: &Store| {
            let _ = st.set(keys::VOLUME, &v);
        }));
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

    // Ayarlar pencereden önce gerekir (arka uç ve saydam pencere gösterimden önce seçilir).
    let (store, store_error) = match Store::open(&env_dir("APPDATA").join("flowy.db")) {
        Ok(s) => (s, None),
        Err(e) => (
            Store::open_in_memory().expect("bellek içi veritabanı"),
            Some(format!(
                "Veritabanı açılamadı, ayarlar kaydedilmeyecek: {e:#}"
            )),
        ),
    };
    let light_pref: bool = store.get(keys::LIGHT_MODE).unwrap_or(false);
    let light = light_pref || fallback_run;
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

    let switched = match backend::apply(light) {
        Ok(sw) => sw,
        Err(e) => {
            eprintln!("flowy: çizim arka ucu seçilemedi: {e}");
            std::process::exit(1);
        }
    };

    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            eprintln!("flowy: pencere oluşturulamadı: {e}");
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
    let loader = ImageLoader::spawn(env_dir("LOCALAPPDATA").join("images"), |res| {
        post(move |sh| sh.on_image(res))
    });
    with_shell(|sh| sh.set_images(loader));

    let store_tx = spawn_store_worker(store.clone());
    wire_callbacks(&ui, &store_tx);
    let _ = store_tx.send(Box::new(|st: &Store| {
        let (pinned, lists) = bridge::load_sidebar(st);
        post(move |sh| sh.set_sidebar(pinned, lists));
    }));

    start_core(store, volume);

    if let Some(msg) = store_error {
        with_shell(|sh| sh.show_toast(&msg));
    }
    if switched || fallback_run {
        with_shell(|sh| sh.show_toast(FALLBACK_TOAST));
    }
    schedule_backdrop(ui.as_weak(), backdrop, |res| {
        if let BackdropResult::Failed(e) = res {
            eprintln!("flowy: pencere zemini uygulanamadı: {e}");
            if let Some(ui) = sh_ui() {
                ui.global::<Settings>().set_backdrop_active(false);
            }
        }
    });

    if let Err(e) = ui.run() {
        eprintln!("flowy: olay döngüsü hatası: {e}");
        if !light && relaunch_software() {
            return;
        }
        std::process::exit(1);
    }
}
