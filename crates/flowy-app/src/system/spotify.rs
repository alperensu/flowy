//! Spotify pano aktarımı. Windows yalnız süreç adlarını ve kullanıcı izin verdiğinde panoyu okur.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use flowy_app::pages::import::{MAX_CLIPBOARD_BYTES, clipboard_import, show_clipboard};
use flowy_app::{AppWindow, ImportState, keys, warn};
use slint::{ComponentHandle, Timer, TimerMode};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, SYSTEMTIME};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardSequenceNumber,
    OpenClipboard, RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindowVisible};

use super::{persist_bool, with_integration};

const DETECT_EVERY: Duration = Duration::from_secs(5);
const ARM_FOR: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Arm {
    expires: Instant,
    baseline: u32,
}

#[derive(Default)]
struct Capture(Option<Arm>);

impl Capture {
    fn arm(&mut self, now: Instant, baseline: u32) {
        self.0 = Some(Arm {
            expires: now + ARM_FOR,
            baseline,
        });
    }

    fn disarm(&mut self) {
        self.0 = None;
    }

    fn active(&self, now: Instant) -> Option<Arm> {
        self.0.filter(|arm| now < arm.expires)
    }

    fn consume(&mut self, now: Instant, arm: Arm) -> bool {
        if self.active(now) != Some(arm) {
            return false;
        }
        self.disarm();
        true
    }
}

#[derive(Default)]
struct Detection {
    last_probe: Option<Instant>,
}

impl Detection {
    fn poll(&mut self, now: Instant, eligible: bool, probe: impl FnOnce() -> bool) -> Option<bool> {
        if !eligible
            || self
                .last_probe
                .is_some_and(|last| now < last + DETECT_EVERY)
        {
            return None;
        }
        self.last_probe = Some(now);
        Some(probe())
    }
}

struct Watch {
    hwnd: HWND,
    capture: Capture,
    timeout: Timer,
    detect: Timer,
    detection: Detection,
    dismissed: bool,
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

pub(super) fn install(ui: &AppWindow, hwnd: HWND, dismissed: bool) {
    WATCH.with_borrow_mut(|slot| {
        *slot = Some(Watch {
            hwnd,
            capture: Capture::default(),
            timeout: Timer::default(),
            detect: Timer::default(),
            detection: Detection::default(),
            dismissed,
        });
    });
    let state = ui.global::<ImportState>();
    state.on_spotify_start(arm);
    state.on_spotify_stop(disarm);
    state.on_spotify_dismiss(dismiss);
    state.on_spotify_dialog(|open| {
        if open {
            arm();
        } else {
            disarm();
        }
        refresh_detection();
    });
    if state.get_open() {
        arm();
    }
    refresh_detection();
}

pub(super) fn uninstall() {
    if let Some(watch) = WATCH.with_borrow_mut(Option::take) {
        stop_listening(&watch);
    }
}

fn arm() {
    // SAFETY: pano içeriğini okumaz, yalnız sistemin değişiklik numarasını alır.
    let baseline = unsafe { GetClipboardSequenceNumber() };
    let armed = WATCH.with_borrow_mut(|slot| {
        let Some(watch) = slot else { return false };
        // SAFETY: geçerli, alt sınıfı kurulmuş pencere; kayıt UI iş parçacığında yapılır.
        if watch.capture.0.is_none() && unsafe { AddClipboardFormatListener(watch.hwnd) } == 0 {
            warn("Spotify aktarımı için pano bildirimleri açılamadı");
            return false;
        }
        watch.capture.arm(Instant::now(), baseline);
        watch.timeout.start(TimerMode::SingleShot, ARM_FOR, disarm);
        true
    });
    if armed && let Some(ui) = crate::sh_ui() {
        ui.global::<ImportState>().set_spotify_armed(true);
    }
}

fn disarm() {
    WATCH.with_borrow_mut(|slot| {
        if let Some(watch) = slot {
            stop_listening(watch);
            watch.capture.disarm();
            watch.timeout.stop();
        }
    });
    if let Some(ui) = crate::sh_ui() {
        ui.global::<ImportState>().set_spotify_armed(false);
    }
}

fn stop_listening(watch: &Watch) {
    if watch.capture.0.is_some() {
        // SAFETY: kayıt aynı pencere ve iş parçacığında yapılmıştı.
        unsafe { RemoveClipboardFormatListener(watch.hwnd) };
    }
}

fn dismiss() {
    disarm();
    WATCH.with_borrow_mut(|slot| {
        if let Some(watch) = slot {
            watch.dismissed = true;
            watch.detect.stop();
        }
    });
    with_integration(|integration| {
        if let Some(tx) = &integration.persist {
            persist_bool(tx, keys::SPOTIFY_IMPORT_DISMISSED, true);
        }
    });
    if let Some(ui) = crate::sh_ui() {
        ui.global::<ImportState>().set_spotify_available(false);
    }
}

pub(super) fn refresh_detection() {
    let Some(ui) = crate::sh_ui() else { return };
    let state = ui.global::<ImportState>();
    let dialog_open = state.get_open();
    let running = WATCH.with_borrow_mut(|slot| {
        let watch = slot.as_mut()?;
        // SAFETY: pencere yok edildiğinde kayıt alt sınıf yordamından kaldırılır.
        let eligible = !watch.dismissed
            && unsafe {
                IsWindowVisible(watch.hwnd) != 0
                    && IsIconic(watch.hwnd) == 0
                    && (dialog_open || GetForegroundWindow() == watch.hwnd)
            };
        if !eligible {
            watch.detect.stop();
        } else if !watch.detect.running() {
            watch
                .detect
                .start(TimerMode::Repeated, DETECT_EVERY, refresh_detection);
        }
        watch
            .detection
            .poll(Instant::now(), eligible, spotify_running)
    });
    if let Some(running) = running {
        state.set_spotify_available(running);
    }
}

fn spotify_running() -> bool {
    // SAFETY: yalnız süreç listesi görüntülenir. Spotify'a ait bir süreç tutamacı açılmaz.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut next = Process32FirstW(snapshot, &mut entry);
        let name = b"spotify.exe";
        let mut found = false;
        while next != 0 {
            if entry.szExeFile[name.len()] == 0
                && entry.szExeFile.iter().zip(name).all(|(&wide, &ascii)| {
                    u8::try_from(wide).is_ok_and(|byte| byte.eq_ignore_ascii_case(&ascii))
                })
            {
                found = true;
                break;
            }
            next = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
        found
    }
}

pub(super) fn queue_clipboard_update() {
    let arm = WATCH.with_borrow(|slot| slot.as_ref()?.capture.active(Instant::now()));
    if let Some(arm) = arm {
        let _ = slint::invoke_from_event_loop(move || clipboard_updated(arm));
    }
}

fn clipboard_updated(arm: Arm) {
    let Some(ui) = crate::sh_ui() else { return };
    let state = ui.global::<ImportState>();
    if state.get_open() && state.get_step() != 0 {
        return;
    }
    let Some(hwnd) = WATCH.with_borrow(|slot| {
        let watch = slot.as_ref()?;
        (watch.capture.active(Instant::now()) == Some(arm)).then_some(watch.hwnd)
    }) else {
        return;
    };
    let Some(input) = read_unicode(hwnd, arm.baseline).and_then(|text| clipboard_import(&text))
    else {
        return;
    };
    // Pano sahibinin gecikmeli verisi işlenirken pencere iletileri çalışmış olabilir.
    let accepted = WATCH.with_borrow_mut(|slot| {
        let Some(watch) = slot.as_mut() else {
            return false;
        };
        if !watch.capture.consume(Instant::now(), arm) {
            return false;
        }
        // SAFETY: bu pencerenin tüketilen oturumuna ait kayıt.
        unsafe { RemoveClipboardFormatListener(watch.hwnd) };
        true
    });
    if accepted {
        disarm();
        show_clipboard(input, &default_name());
        refresh_detection();
    }
}

struct OpenedClipboard;

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        // SAFETY: yalnız OpenClipboard başarılı olunca oluşturulur.
        unsafe { CloseClipboard() };
    }
}

struct LockedData(HANDLE);

impl Drop for LockedData {
    fn drop(&mut self) {
        // SAFETY: yalnız GlobalLock başarılı olunca oluşturulur.
        unsafe { GlobalUnlock(self.0) };
    }
}

fn read_unicode(hwnd: HWND, baseline: u32) -> Option<String> {
    // SAFETY: pano UI iş parçacığında açılır. CF_UNICODETEXT bir HGLOBAL verir; kilit
    // açıkken yalnız GlobalSize ile doğrulanmış aralık okunur ve NUL dışarı taşınmaz.
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return None;
        }
        let _clipboard = OpenedClipboard;
        let data = GetClipboardData(u32::from(CF_UNICODETEXT));
        // Gecikmeli içeriğin değişiklik numarası ancak GetClipboardData sonrasında artabilir.
        if data.is_null() || GetClipboardSequenceNumber() == baseline {
            return None;
        }
        let bytes = GlobalSize(data);
        if !(2..=MAX_CLIPBOARD_BYTES).contains(&bytes) {
            return None;
        }
        let ptr = GlobalLock(data).cast::<u16>();
        if ptr.is_null() {
            return None;
        }
        let _lock = LockedData(data);
        let units = std::slice::from_raw_parts(ptr, bytes / size_of::<u16>());
        let end = units.iter().position(|&unit| unit == 0)?;
        String::from_utf16(&units[..end]).ok()
    }
}

fn default_name() -> String {
    let mut date = SYSTEMTIME::default();
    // SAFETY: GetLocalTime geçerli yerel SYSTEMTIME değişkenini doldurur.
    unsafe { GetLocalTime(&mut date) };
    format!(
        "Spotify aktarımı {:02}.{:02}.{}",
        date.wDay, date.wMonth, date.wYear
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_only_reads_new_events_and_expires_or_consumes_once() {
        let now = Instant::now();
        let mut capture = Capture::default();
        assert!(capture.active(now).is_none());
        capture.arm(now, 2);
        let first = capture.active(now).unwrap();
        assert_eq!(first.baseline, 2);
        assert!(capture.active(now + ARM_FOR).is_none());
        assert!(!capture.consume(now + ARM_FOR, first));
        capture.arm(now + ARM_FOR, 3);
        assert!(!capture.consume(now + ARM_FOR, first));
        let second = capture.active(now + ARM_FOR).unwrap();
        assert!(capture.consume(now + ARM_FOR, second));
        assert!(capture.active(now + ARM_FOR).is_none());
        capture.arm(now + ARM_FOR, 5);
        capture.disarm();
        assert!(capture.active(now + ARM_FOR).is_none());
    }

    #[test]
    fn detection_checks_only_when_eligible_and_debounces_focus_changes() {
        let now = Instant::now();
        let mut detection = Detection::default();
        assert_eq!(
            detection.poll(now, false, || panic!("ineligible probe")),
            None
        );
        assert_eq!(detection.poll(now, true, || true), Some(true));
        assert_eq!(
            detection.poll(
                now + DETECT_EVERY - Duration::from_millis(1),
                true,
                || panic!("early probe")
            ),
            None
        );
        assert_eq!(
            detection.poll(now + DETECT_EVERY, false, || panic!("minimized probe")),
            None
        );
        assert_eq!(
            detection.poll(now + DETECT_EVERY, true, || false),
            Some(false)
        );
    }
}
