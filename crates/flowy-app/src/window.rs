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
    if !window.has_winit_window() {
        return BackdropResult::NotReady;
    }
    hide_caption_brand(window);
    if kind == Backdrop::None {
        return BackdropResult::Applied;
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

/// Yerel başlık çubuğundaki simgeyi ve başlık metnini çizdirmez (kenar çubuğunda marka zaten
/// var). Pencere başlığı ("Flowy") değişmez: görev çubuğu, Alt+Tab ve erişilebilirlik kullanır;
/// küçült/büyüt/kapat düğmeleri, sürükleme ve yaslama etkilenmez.
#[cfg(target_os = "windows")]
fn hide_caption_brand(window: &slint::Window) {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::Controls::{
        SetWindowThemeAttribute, WTA_NONCLIENT, WTA_OPTIONS, WTNCA_NODRAWCAPTION, WTNCA_NODRAWICON,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateIcon, ICON_SMALL, SendMessageW, WM_SETICON,
    };
    window.with_winit_window(|w| {
        let Ok(handle) = w.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(h) = handle.as_raw() else {
            return;
        };
        let opts = WTA_OPTIONS {
            dwFlags: WTNCA_NODRAWCAPTION | WTNCA_NODRAWICON,
            dwMask: WTNCA_NODRAWCAPTION | WTNCA_NODRAWICON,
        };
        // SAFETY: geçerli pencere tutamacı ve doğru boyutta WTA_OPTIONS.
        unsafe {
            let hr = SetWindowThemeAttribute(
                h.hwnd.get() as _,
                WTA_NONCLIENT,
                &opts as *const _ as *const _,
                std::mem::size_of::<WTA_OPTIONS>() as u32,
            );
            if hr < 0 {
                crate::warn(format!("başlık çubuğu metni gizlenemedi (HRESULT {hr:#x})"));
            }
            // Başlıktaki küçük simge NODRAWICON ile gizlenmiyor: saydam 16x16 küçük simge ata
            // (görev çubuğu ve Alt+Tab büyük simgeyi kullanır, o değişmez).
            // Süreç başına bir kez oluşturulur; WM_SETICON'un döndürdüğü eski simge yok edilmez.
            static ICON: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
            let icon = *ICON.get_or_init(|| {
                let and_mask = [0xFFu8; 32];
                let xor_mask = [0u8; 16 * 16 * 4];
                CreateIcon(
                    std::ptr::null_mut(),
                    16,
                    16,
                    1,
                    32,
                    and_mask.as_ptr(),
                    xor_mask.as_ptr(),
                ) as usize
            });
            if icon == 0 {
                crate::warn("saydam başlık simgesi oluşturulamadı");
            } else {
                SendMessageW(h.hwnd.get() as _, WM_SETICON, ICON_SMALL as _, icon as _);
            }
        }
    });
}

#[cfg(not(target_os = "windows"))]
fn hide_caption_brand(_window: &slint::Window) {}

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
    attempt(weak, kind, 0, Box::new(done));
}

/// Klasörü Dosya Gezgini'nde açar. Yalnız var olan mutlak bir klasör kabul edilir;
/// `explorer.exe` PATH'te aranmaz (kabuk "open" fiili doğrudan klasöre uygulanır).
pub fn open_folder(dir: &std::path::Path) -> bool {
    if !dir.is_absolute() || !dir.is_dir() {
        return false;
    }
    let Ok(dir) = dir.canonicalize() else {
        return false;
    };
    open_folder_impl(&dir)
}

#[cfg(target_os = "windows")]
fn open_folder_impl(dir: &std::path::Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let path = wide(dir.as_os_str());
    let verb = wide(std::ffi::OsStr::new("open"));
    // SAFETY: sıfırla biten UTF-16 dizgiler çağrı boyunca yaşar; diğer işaretçiler boş.
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // 32'den büyük değer başarı demektir.
    r as isize > 32
}

#[cfg(not(target_os = "windows"))]
fn open_folder_impl(_dir: &std::path::Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn open_folder_rejects_relative_and_missing_paths() {
        assert!(!super::open_folder(std::path::Path::new("relative\\dir")));
        assert!(!super::open_folder(std::path::Path::new(
            "C:\\flowy-yok-boyle-bir-klasor-9f3c"
        )));
    }
}
