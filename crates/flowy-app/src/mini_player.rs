//! Mini pencere ve ana oynatıcı arasındaki bağlantı.
use crossbeam_channel::Sender;
use slint::{ComponentHandle, PhysicalPosition, Timer, TimerMode, winit_030::WinitWindowAccessor};
use std::cell::RefCell;
use std::time::Duration;

use crate::bridge::with_shell;
use crate::{AppState, AppWindow, MiniPlayer, Settings, StoreJob, Theme, warn};
use flowy_core::AppCommand;
use flowy_store::Store;

const POSITION_KEY: &str = "ui.mini_position";

struct Mini {
    ui: MiniPlayer,
    main: slint::Weak<AppWindow>,
    timer: Timer,
    opened: bool,
    stored: Option<(i32, i32)>,
    pending: Option<(i32, i32)>,
    tx: Sender<StoreJob>,
}

thread_local! {
    static MINI: RefCell<Option<Mini>> = const { RefCell::new(None) };
}

fn sync(mini: &MiniPlayer, main: &AppWindow) {
    let a = main.global::<AppState>();
    let n = a.get_now();
    let g = main.global::<Settings>();
    let appearance = mini.global::<Settings>();
    appearance.set_light_theme(g.get_light_theme());
    appearance.set_light_mode(g.get_light_mode());
    appearance.set_motion_level(g.get_motion_level());
    appearance.set_text_scale(g.get_text_scale());
    mini.global::<Theme>()
        .set_source_accent(main.global::<Theme>().get_source_accent());
    mini.set_track_title(if n.has_track {
        n.title
    } else {
        "Şu an bir şey çalmıyor".into()
    });
    mini.set_artist(n.artist);
    mini.set_cover(a.get_cover());
    mini.set_has_track(n.has_track);
    mini.set_seekable(n.has_track && n.duration_ms > 0);
    mini.set_is_playing(n.playing);
    mini.set_progress(a.get_position_ms() as f32 / n.duration_ms.max(1) as f32);
}

impl Mini {
    fn save(&mut self, position: (i32, i32)) {
        if self.stored == Some(position) {
            return;
        }
        self.stored = Some(position);
        let _ = self.tx.send(Box::new(move |s| {
            if let Err(e) = s.set(POSITION_KEY, &position) {
                warn(format!("mini oynatıcı konumu kaydedilemedi: {e}"));
            }
        }));
    }

    fn position(&self) -> (i32, i32) {
        let p = self.ui.window().position();
        (p.x, p.y)
    }

    fn hide(&mut self) {
        self.save(self.position());
        self.opened = false;
        self.timer.stop();
        if let Some(main) = self.main.upgrade() {
            main.global::<AppState>().set_mini_open(false);
        }
        let _ = self.ui.hide();
    }
}

pub fn flush_position() {
    MINI.with_borrow_mut(|slot| {
        if let Some(mini) = slot
            && mini.opened
        {
            mini.save(mini.position());
        }
    });
}

pub fn install(main: &AppWindow, store: &Store, tx: Sender<StoreJob>) {
    let stored = store.get(POSITION_KEY);
    let weak = main.as_weak();
    main.global::<AppState>().on_toggle_mini(move || {
        if let Some(main) = weak.upgrade() {
            toggle(&main, stored, &tx);
        }
    });
}

fn toggle(main: &AppWindow, saved: Option<(i32, i32)>, tx: &Sender<StoreJob>) {
    MINI.with_borrow_mut(|slot| {
        if slot.as_ref().is_some_and(|mini| mini.opened) {
            if let Some(mini) = slot {
                mini.hide();
            }
            return;
        }
        if slot.is_none() {
            let ui = match MiniPlayer::new() {
                Ok(ui) => ui,
                Err(e) => {
                    warn(e);
                    return;
                }
            };
            ui.on_previous(|| with_shell(|s| s.send(AppCommand::Prev)));
            ui.on_toggle_play(|| with_shell(|s| s.send(AppCommand::TogglePlay)));
            ui.on_next(|| with_shell(|s| s.send(AppCommand::Next)));
            let weak = main.as_weak();
            ui.on_seek(move |fraction| {
                if let Some(main) = weak.upgrade() {
                    let app = main.global::<AppState>();
                    app.invoke_seek(
                        (app.get_now().duration_ms as f32 * fraction.clamp(0.0, 1.0)) as i32,
                    );
                }
            });
            ui.window().on_close_requested(|| {
                MINI.with_borrow_mut(|slot| {
                    if let Some(m) = slot {
                        m.hide();
                    }
                });
                slint::CloseRequestResponse::KeepWindowShown
            });
            *slot = Some(Mini {
                ui,
                main: main.as_weak(),
                stored: saved,
                pending: None,
                timer: Timer::default(),
                tx: tx.clone(),
                opened: false,
            });
        }
        let Some(mini) = slot else { return };
        sync(&mini.ui, main);
        mini.ui.window().with_winit_window(|window| {
            window.set_window_level(slint::winit_030::winit::window::WindowLevel::AlwaysOnTop)
        });
        if let Err(e) = mini.ui.show() {
            warn(e);
            return;
        }
        if let Some((x, y)) = mini.stored {
            let visible = mini
                .ui
                .window()
                .with_winit_window(|w| {
                    w.available_monitors().any(|m| {
                        let p = m.position();
                        let s = m.size();
                        x >= p.x
                            && y >= p.y
                            && i64::from(x) + 80 < i64::from(p.x) + i64::from(s.width)
                            && i64::from(y) + 24 < i64::from(p.y) + i64::from(s.height)
                    })
                })
                .unwrap_or(false);
            if visible {
                mini.ui.window().set_position(PhysicalPosition::new(x, y));
            }
        }
        mini.opened = true;
        main.global::<AppState>().set_mini_open(true);
        mini.timer
            .start(TimerMode::Repeated, Duration::from_millis(150), || {
                MINI.with_borrow_mut(|slot| {
                    let Some(mini) = slot else { return };
                    if let Some(main) = mini.main.upgrade() {
                        sync(&mini.ui, &main);
                    }
                    let position = mini.position();
                    if mini.pending == Some(position) {
                        mini.save(position);
                    }
                    mini.pending = Some(position);
                });
            });
    });
}
