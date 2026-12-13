//! Mini pencere ve ana oynatıcı arasındaki bağlantı.
//!
//! Yaşam döngüsü: pencere ilk açılışta kurulur ve gizlenip yeniden gösterilir (yok edilmez).
//! "Her zaman üstte" Slint penceresinin `always-on-top` özelliğidir, bu yüzden ilk gösterimden
//! itibaren geçerlidir. Konum her değişimde (150 ms yoklamada, kararlı kalınca), kapatınca ve
//! çıkışta kaydedilir; kayıtlı konum ancak bir monitörün görünür alanındaysa uygulanır. Ana
//! pencere kapanınca mini de kapanır; tepsiye küçültmede ana pencere yalnız gizlenir ve mini
//! açık kalabilir. Mini penceredeki düğme ana pencereyi öne getirir.
use crossbeam_channel::Sender;
use slint::{ComponentHandle, PhysicalPosition, Timer, TimerMode, winit_030::WinitWindowAccessor};
use std::cell::RefCell;
use std::time::Duration;

use crate::bridge::with_shell;
use crate::{Animations, AppState, AppWindow, MiniPlayer, Settings, StoreJob, Theme, warn};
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

/// Kayıtlı sol-üst köşe, bir monitörün içinde ve tutulabilir bir parça görünür mü.
pub(crate) fn visible_on(monitors: &[(i32, i32, u32, u32)], x: i32, y: i32) -> bool {
    monitors.iter().any(|&(mx, my, w, h)| {
        x >= mx
            && y >= my
            && i64::from(x) + 80 < i64::from(mx) + i64::from(w)
            && i64::from(y) + 24 < i64::from(my) + i64::from(h)
    })
}

fn sync(mini: &MiniPlayer, main: &AppWindow) {
    let a = main.global::<AppState>();
    let n = a.get_now();
    let g = main.global::<Settings>();
    let appearance = mini.global::<Settings>();
    appearance.set_light_theme(g.get_light_theme());
    appearance.set_light_mode(g.get_light_mode());
    appearance.set_motion_level(g.get_motion_level());
    let options = main.global::<Animations>();
    let mini_options = mini.global::<Animations>();
    mini_options.set_enabled(options.get_enabled());
    mini_options.set_style(options.get_style());
    mini_options.set_speed(options.get_speed());
    mini_options.set_buttons(options.get_buttons());
    mini_options.set_controls(options.get_controls());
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

/// Ana pencere kapanırken: mini pencere de kapanır (konumu kaydedilir).
pub fn close() {
    MINI.with_borrow_mut(|slot| {
        if let Some(mini) = slot
            && mini.opened
        {
            mini.hide();
        }
    });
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
            ui.on_open_main(move || {
                if let Some(main) = weak.upgrade() {
                    crate::window::show_main(main.window());
                }
            });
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
        // Konum gösterimden önce verilir (pencere bir kez doğru yerde açılır); monitörler
        // ana pencereden sorulur, mini pencerenin kendi winit penceresi henüz yoktur.
        if let Some((x, y)) = mini.stored {
            let monitors: Vec<(i32, i32, u32, u32)> = main
                .window()
                .with_winit_window(|w| {
                    w.available_monitors()
                        .map(|m| {
                            (
                                m.position().x,
                                m.position().y,
                                m.size().width,
                                m.size().height,
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            if visible_on(&monitors, x, y) {
                mini.ui.window().set_position(PhysicalPosition::new(x, y));
            }
        }
        if let Err(e) = mini.ui.show() {
            warn(e);
            return;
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

#[cfg(test)]
mod tests {
    use super::visible_on;

    #[test]
    fn saved_position_must_land_on_a_connected_monitor() {
        let monitors = [(0, 0, 1920, 1080), (1920, 0, 1280, 1024)];
        assert!(visible_on(&monitors, 100, 100));
        assert!(visible_on(&monitors, 2000, 50));
        // Ayrılmış ikinci monitörün koordinatı: yalnız birincisi kalınca geçersiz.
        assert!(!visible_on(&monitors[..1], 2000, 50));
        // Ekranın dışına taşan ya da yalnız kenarı görünen konum.
        assert!(!visible_on(&monitors[..1], 1900, 100));
        assert!(!visible_on(&monitors[..1], 100, 1070));
        assert!(!visible_on(&monitors[..1], -400, 100));
        assert!(!visible_on(&[], 0, 0));
    }
}
