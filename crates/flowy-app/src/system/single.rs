//! Tek örnek: oturum başına adlandırılmış mutex. İkinci başlatma, ilk örneğe kayıtlı bir
//! pencere iletisi yollar (pencereyi gösterir ve öne getirir) ve çıkar.

use std::sync::atomic::Ordering;

use flowy_app::warn;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, HWND_BROADCAST, PostMessageW, RegisterWindowMessageW,
};
use windows::core::PCWSTR;

use super::shell::SHOW_EXISTING;

/// `Local\` ad alanı oturum başınadır.
const MUTEX_NAME: &str = "Local\\Flowy.SingleInstance.v1";
const SHOW_MESSAGE: &str = "Flowy.ShowExisting.v1";

/// Mutex tutamacı süreç boyunca açık kalır (isize olarak, `Send` olması için).
static HELD: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Geliştirme/test için ayrı veri klasörü verilmişse kilit uygulanmaz.
pub(super) fn enforce(data_dir_override: bool) -> bool {
    !data_dir_override
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// `true`: bu süreç ilk örnek, devam et. `false`: ilk örnek uyarıldı, çık.
pub(super) fn acquire() -> bool {
    let msg_name = wide(SHOW_MESSAGE);
    // SAFETY: NUL sonlu sabit ad.
    let msg = unsafe { RegisterWindowMessageW(PCWSTR(msg_name.as_ptr())) };
    SHOW_EXISTING.store(msg, Ordering::Relaxed);
    let name = wide(MUTEX_NAME);
    // SAFETY: NUL sonlu sabit ad; GetLastError hemen ardından okunur.
    let (handle, exists) = unsafe {
        let h = CreateMutexW(None, false, PCWSTR(name.as_ptr()));
        (h, GetLastError() == ERROR_ALREADY_EXISTS)
    };
    match handle {
        Ok(h) if exists => {
            let _ = h;
            if msg != 0 {
                // SAFETY: yayın, kayıtlı iletiyle; ilk örnek ön plana geçebilsin.
                unsafe {
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                    let _ = PostMessageW(Some(HWND_BROADCAST), msg, WPARAM(0), LPARAM(0));
                }
            }
            false
        }
        Ok(h) => {
            HELD.store(h.0 as isize, Ordering::Relaxed);
            true
        }
        Err(e) => {
            warn(format!("tek örnek kilidi alınamadı: {e}"));
            true
        }
    }
}

/// Yeniden başlatmadan önce (yazılım çizimi) kilidi bırakır.
pub(super) fn release() {
    let h = HELD.swap(0, Ordering::Relaxed);
    if h != 0 {
        // SAFETY: CreateMutexW'nin döndürdüğü tutamaç, bir kez kapatılır.
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(HANDLE(h as _)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_is_skipped_for_custom_data_dirs() {
        assert!(enforce(false));
        assert!(!enforce(true));
    }

    #[test]
    fn names_are_session_local_and_nul_terminated() {
        assert!(MUTEX_NAME.starts_with("Local\\"));
        let w = wide(MUTEX_NAME);
        assert_eq!(w.last(), Some(&0));
        assert!(!SHOW_MESSAGE.is_empty());
    }
}
