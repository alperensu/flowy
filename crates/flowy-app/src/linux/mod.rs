//! Linux masaüstü. D-Bus ve kapak dosyası işlemleri arayüz iş parçacığından ayrıdır.
pub mod instance;
mod media;
mod startup;
mod tray;

use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use flowy_app::{AppWindow, SettingsState, keys};
use flowy_core::{CoreEvent, track_key};
use flowy_store::Store;
use slint::ComponentHandle;
use zbus::blocking::Connection;

#[derive(Default)]
struct State {
    now: Option<flowy_core::NowPlaying>,
    serial: u64,
    position: u64,
    duration: Option<u64>,
    cover: Option<String>,
    seeked: u64,
}

type Shared = Arc<Mutex<State>>;
static STATE: OnceLock<Shared> = OnceLock::new();
static MEDIA: AtomicBool = AtomicBool::new(true);
static HOST: AtomicBool = AtomicBool::new(false);

pub fn apply(event: &CoreEvent) {
    let Some(shared) = STATE.get() else { return };
    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
    match event {
        CoreEvent::NowPlaying(now) => {
            let previous = s.now.as_ref().and_then(|n| n.track.as_ref());
            if previous.map(track_key) != now.track.as_ref().map(track_key) {
                s.serial = s.serial.wrapping_add(1);
                s.position = 0;
                s.duration = now.track.as_ref().and_then(|t| t.duration_ms);
                s.cover = None;
            }
            s.now = Some(now.clone());
        }
        CoreEvent::Position { ms, duration_ms } => {
            if s.position.abs_diff(*ms) > 1000 {
                s.seeked = s.seeked.wrapping_add(1);
            }
            s.position = *ms;
            s.duration = duration_ms.or(s.duration);
        }
        _ => {}
    }
}

pub fn close_to_tray() -> bool {
    // Pencere simge durumunda kalır. Tepsi sonradan kaybolsa bile geri açılabilir.
    if !flowy_app::window::close_to_tray() || !HOST.load(Ordering::Acquire) {
        return false;
    }
    if let Some(ui) = crate::sh_ui() {
        ui.window().set_minimized(true);
        return true;
    }
    false
}

pub fn install(ui: &AppWindow, store: &Store, images: PathBuf) {
    let state = Shared::default();
    if STATE.set(state.clone()).is_err() {
        return;
    }
    flowy_app::window::set_close_to_tray(store.get(keys::CLOSE_TO_TRAY).unwrap_or(false));
    let enabled = store.get(keys::MEDIA_CONTROLS).unwrap_or(true);
    MEDIA.store(enabled, Ordering::Release);
    startup::bind(ui);
    let settings = ui.global::<SettingsState>();
    settings.set_media_controls(enabled);
    let store = store.clone();
    let weak = ui.as_weak();
    settings.on_set_media_controls(move |on| {
        if store.set(keys::MEDIA_CONTROLS, &on).is_ok() {
            MEDIA.store(on, Ordering::Release);
            if let Some(ui) = weak.upgrade() {
                ui.global::<SettingsState>().set_media_controls(on);
            }
        }
    });
    let weak = ui.as_weak();
    let _ = std::thread::Builder::new()
        .name("flowy-dbus".into())
        .spawn(move || {
            let Ok(bus) = Connection::session() else {
                return;
            };
            let mut player = media::Player::install(&bus, &state).ok();
            let supported = player.is_some();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.global::<SettingsState>()
                    .set_media_controls_supported(supported);
            });
            let mut tray = tray::Tray::install(&bus, &state).ok();
            let mut next_probe = std::time::Instant::now();
            loop {
                if let Some(player) = &mut player {
                    player.update(&bus, &images);
                }
                if let Some(tray) = &mut tray {
                    tray.update(&bus);
                    if std::time::Instant::now() >= next_probe {
                        let registered = tray.register(&bus);
                        if HOST.swap(registered, Ordering::AcqRel) != registered {
                            let _ = weak.upgrade_in_event_loop(move |ui| {
                                ui.global::<flowy_app::Settings>()
                                    .set_tray_ready(registered);
                            });
                        }
                        next_probe = std::time::Instant::now() + Duration::from_secs(3);
                    }
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
}

fn raise() {
    let _ = slint::invoke_from_event_loop(crate::activate_window);
}

fn quit() {
    let _ = slint::invoke_from_event_loop(|| {
        let _ = slint::quit_event_loop();
    });
}
