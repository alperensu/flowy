//! Tek örnek: oturum başına adlandırılmış mutex. İkinci başlatma, adlandırılmış bir olayı
//! işaretler (otomatik sıfırlanan olay işaret edilmiş kalır; ilk örnek pencere kurulumunu
//! bitirdiğinde bile istek kaybolmaz) ve çıkar. İlk örnek bir arka plan iş parçacığında
//! olayı bekler ve pencereyi olay döngüsünde gösterir.

use std::sync::atomic::Ordering;

use flowy_app::warn;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
use windows::core::PCWSTR;

use super::shell::{ACTIVATE_PENDING, apply_pending_activation};

/// `Local\` ad alanı oturum başınadır.
const MUTEX_NAME: &str = "Local\\Flowy.SingleInstance.v1";
const EVENT_NAME: &str = "Local\\Flowy.Activate.v1";

/// Mutex tutamacı süreç boyunca açık kalır (isize olarak, `Send` olması için).
static HELD: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Geliştirme/test için ayrı veri klasörü verilmişse kilit uygulanmaz.
pub(super) fn enforce(data_dir_override: bool) -> bool {
    !data_dir_override
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn activation_event() -> Option<HANDLE> {
    let name = wide(EVENT_NAME);
    // SAFETY: NUL sonlu sabit ad; otomatik sıfırlanan, başlangıçta işaretsiz olay.
    unsafe { CreateEventW(None, false, false, PCWSTR(name.as_ptr())).ok() }
}

fn listen(event: HANDLE) {
    let raw = event.0 as isize;
    let _ = std::thread::Builder::new()
        .name("flowy-activate".into())
        .spawn(move || {
            let event = HANDLE(raw as _);
            // SAFETY: tutamaç süreç boyunca açık kalır.
            while unsafe { WaitForSingleObject(event, INFINITE) } == WAIT_OBJECT_0 {
                ACTIVATE_PENDING.store(true, Ordering::Relaxed);
                let _ = slint::invoke_from_event_loop(apply_pending_activation);
            }
        });
}

/// `true`: bu süreç ilk örnek, devam et. `false`: ilk örnek uyarıldı, çık.
pub(super) fn acquire() -> bool {
    // Olay mutexten önce oluşur: ikinci örnek mutexi görünce olay kesin vardır.
    let event = activation_event();
    let name = wide(MUTEX_NAME);
    // SAFETY: NUL sonlu sabit ad; GetLastError hemen ardından okunur.
    let (handle, exists) = unsafe {
        let h = CreateMutexW(None, false, PCWSTR(name.as_ptr()));
        (h, GetLastError() == ERROR_ALREADY_EXISTS)
    };
    match handle {
        Ok(_) if exists => {
            if let Some(event) = event {
                // SAFETY: kendi tutamacımız; işaret ilk örnek dinleyene kadar saklanır.
                unsafe {
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                    let _ = SetEvent(event);
                }
            }
            false
        }
        Ok(h) => {
            HELD.store(h.0 as isize, Ordering::Relaxed);
            if let Some(event) = event {
                listen(event);
            }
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
        let _ = unsafe { CloseHandle(HANDLE(h as _)) };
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
        assert!(EVENT_NAME.starts_with("Local\\"));
        assert_ne!(MUTEX_NAME, EVENT_NAME);
        assert_eq!(wide(EVENT_NAME).last(), Some(&0));
    }

    #[test]
    fn activation_event_latches_until_consumed() {
        // Olay işaretlenir, dinleyici sonradan gelse de sinyali alır (yarış yok).
        let name = wide("Local\\Flowy.Activate.test");
        // SAFETY: yalnız bu testin kullandığı adlı olay.
        unsafe {
            let ev = CreateEventW(None, false, false, PCWSTR(name.as_ptr())).unwrap();
            SetEvent(ev).unwrap();
            assert_eq!(WaitForSingleObject(ev, 0), WAIT_OBJECT_0);
            assert_ne!(WaitForSingleObject(ev, 0), WAIT_OBJECT_0);
            let _ = CloseHandle(ev);
        }
    }
}
