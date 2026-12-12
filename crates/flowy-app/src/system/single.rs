//! Tek örnek: oturum başına adlandırılmış mutex. İkinci başlatma, adlandırılmış bir olayı
//! işaretler (otomatik sıfırlanan olay işaret edilmiş kalır; ilk örnek pencere kurulumunu
//! bitirdiğinde bile istek kaybolmaz) ve çıkar. İlk örnek bir arka plan iş parçacığında
//! olayı bekler ve pencereyi olay döngüsünde gösterir.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flowy_app::warn;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, ResetEvent, SetEvent,
    WaitForSingleObject,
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

/// Etkinleştirmeler arasındaki en kısa süre (önceden açılmış işaretli bir olaya karşı).
const MIN_GAP: Duration = Duration::from_millis(500);

/// Bir önceki etkinleştirmeden bu yana `MIN_GAP` dolana kadar beklenecek süre.
fn wait_needed(last: Option<Instant>, now: Instant, min: Duration) -> Duration {
    match last {
        Some(t) => min.saturating_sub(now.saturating_duration_since(t)),
        None => Duration::ZERO,
    }
}

/// En çok bir bekleyen etkinleştirme: `true` yalnız bekleyen yoksa (ve işaretler).
fn claim_pending(pending: &AtomicBool) -> bool {
    !pending.swap(true, Ordering::Relaxed)
}

/// Olayı oluşturur ya da açar; ikinci değer, olayın zaten var olup olmadığıdır.
fn activation_event() -> (Option<HANDLE>, bool) {
    let name = wide(EVENT_NAME);
    // SAFETY: NUL sonlu sabit ad; otomatik sıfırlanan, başlangıçta işaretsiz olay.
    unsafe {
        let h = CreateEventW(None, false, false, PCWSTR(name.as_ptr())).ok();
        (h, GetLastError() == ERROR_ALREADY_EXISTS)
    }
}

fn listen(event: HANDLE) {
    let raw = event.0 as isize;
    let _ = std::thread::Builder::new()
        .name("flowy-activate".into())
        .spawn(move || {
            let event = HANDLE(raw as _);
            let mut last: Option<Instant> = None;
            // SAFETY: tutamaç süreç boyunca açık kalır.
            while unsafe { WaitForSingleObject(event, INFINITE) } == WAIT_OBJECT_0 {
                // Elle sıfırlamalı işaretli olay önceden açılmış olsa bile döngü dönmesin.
                let _ = unsafe { ResetEvent(event) };
                let wait = wait_needed(last, Instant::now(), MIN_GAP);
                if !wait.is_zero() {
                    std::thread::sleep(wait);
                    let _ = unsafe { ResetEvent(event) };
                }
                last = Some(Instant::now());
                if claim_pending(&ACTIVATE_PENDING) {
                    let _ = slint::invoke_from_event_loop(apply_pending_activation);
                }
            }
        });
}

/// `true`: bu süreç ilk örnek, devam et. `false`: ilk örnek uyarıldı, çık.
pub(super) fn acquire() -> bool {
    // Olay mutexten önce oluşur: ikinci örnek mutexi görünce olay kesin vardır.
    let (event, event_existed) = activation_event();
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
            if event_existed {
                // İlk örnekken olay zaten varsa başka biri önceden açmıştır.
                warn("etkinleştirme olayı önceden açılmış; sınırlamalarla kullanılıyor");
            }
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

/// Yeniden başlatma devrinde kilidi sessizce dener: kilit başkasındaysa ilk örneği uyarmaz
/// (`SetEvent` yok), tutamacı bırakır ve `false` döner.
pub(super) fn try_acquire_quiet() -> bool {
    let (event, _) = activation_event();
    let name = wide(MUTEX_NAME);
    // SAFETY: NUL sonlu sabit ad; GetLastError hemen ardından okunur.
    let (handle, exists) = unsafe {
        let h = CreateMutexW(None, false, PCWSTR(name.as_ptr()));
        (h, GetLastError() == ERROR_ALREADY_EXISTS)
    };
    match handle {
        Ok(h) if exists => {
            // SAFETY: az önce açılan kendi tutamacımız.
            let _ = unsafe { CloseHandle(h) };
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

/// `pid` süreci en çok `timeout` içinde bitti mi (ya da hiç açılamadı: yok sayılır)?
pub(super) fn wait_for_process_exit(pid: u32, timeout: Duration) -> bool {
    // SAFETY: yalnız SYNCHRONIZE hakkıyla açılan tutamaç, bir kez kapatılır.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return true;
        };
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        let r = WaitForSingleObject(h, ms);
        let _ = CloseHandle(h);
        r == WAIT_OBJECT_0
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
    fn rate_limit_waits_out_the_gap() {
        let t0 = Instant::now();
        let min = Duration::from_millis(500);
        assert_eq!(wait_needed(None, t0, min), Duration::ZERO);
        assert_eq!(
            wait_needed(Some(t0), t0 + Duration::from_millis(100), min),
            Duration::from_millis(400)
        );
        assert_eq!(
            wait_needed(Some(t0), t0 + Duration::from_millis(900), min),
            Duration::ZERO
        );
        // Saat geriye giderse taşma olmaz.
        assert!(wait_needed(Some(t0 + min), t0, min) <= min);
    }

    #[test]
    fn pending_activations_coalesce() {
        let pending = AtomicBool::new(false);
        assert!(claim_pending(&pending));
        assert!(!claim_pending(&pending));
        assert!(!claim_pending(&pending));
        pending.store(false, Ordering::Relaxed);
        assert!(claim_pending(&pending));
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
