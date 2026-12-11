//! Windows 11 Mica/Acrylic pencere zemini (window-vibrancy). Pencere ancak olay döngüsü
//! başladıktan sonra var olduğundan uygulama bir `Timer` ile denenir.

use std::time::Duration;

use slint::ComponentHandle;
use slint::winit_030::WinitWindowAccessor;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Backdrop {
    #[default]
    None,
    Mica,
    Acrylic,
}

impl Backdrop {
    /// Ayar değeri: `"mica"`, `"acrylic"`, diğer her şey `None`.
    pub fn parse(s: &str) -> Backdrop {
        match s {
            "mica" => Backdrop::Mica,
            "acrylic" => Backdrop::Acrylic,
            _ => Backdrop::None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum BackdropResult {
    Applied,
    /// winit penceresi henüz yok; daha sonra yeniden denenmeli.
    NotReady,
    Failed(String),
}

/// Zemin efektini uygular. Pencere arka planı (Slint `Settings.backdrop-active`) gösterimden
/// önce saydam yapılmış olmalıdır.
pub fn apply_backdrop(window: &slint::Window, kind: Backdrop) -> BackdropResult {
    if kind == Backdrop::None {
        return BackdropResult::Applied;
    }
    if !window.has_winit_window() {
        return BackdropResult::NotReady;
    }
    let res = window.with_winit_window(|w| {
        #[cfg(target_os = "windows")]
        {
            match kind {
                Backdrop::Mica => window_vibrancy::apply_mica(w, Some(true)),
                Backdrop::Acrylic => window_vibrancy::apply_acrylic(w, Some((14, 15, 19, 140))),
                Backdrop::None => Ok(()),
            }
            .map_err(|e| e.to_string())
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = w;
            Err("bu işletim sisteminde desteklenmiyor".to_string())
        }
    });
    match res {
        Some(Ok(())) => BackdropResult::Applied,
        Some(Err(e)) => BackdropResult::Failed(e),
        None => BackdropResult::NotReady,
    }
}

/// İlk deneme olay döngüsü başlar başlamaz, sonra her karede (~16 ms), en çok ~3 sn.
const RETRY: Duration = Duration::from_millis(16);
const MAX_TRIES: u32 = 180;

/// Pencere hazır olana kadar (en çok ~3 sn) tek seferlik zamanlayıcılarla dener; sonuç
/// `done` ile bildirilir. Kalıcı zamanlayıcı bırakmaz.
pub fn schedule_backdrop<C: ComponentHandle + 'static>(
    weak: slint::Weak<C>,
    kind: Backdrop,
    done: impl FnOnce(BackdropResult) + 'static,
) {
    fn attempt<C: ComponentHandle + 'static>(
        weak: slint::Weak<C>,
        kind: Backdrop,
        tries: u32,
        done: Box<dyn FnOnce(BackdropResult)>,
    ) {
        let delay = if tries == 0 { Duration::ZERO } else { RETRY };
        slint::Timer::single_shot(delay, move || {
            let Some(ui) = weak.upgrade() else { return };
            match apply_backdrop(ui.window(), kind) {
                BackdropResult::NotReady if tries < MAX_TRIES => {
                    attempt(weak, kind, tries + 1, done)
                }
                BackdropResult::NotReady => {
                    done(BackdropResult::Failed("pencere hazır olmadı".into()))
                }
                r => done(r),
            }
        });
    }
    if kind == Backdrop::None {
        return;
    }
    attempt(weak, kind, 0, Box::new(done));
}
