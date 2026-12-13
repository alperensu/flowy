//! Spotify pano aktarımı. Windows yalnız süreç adlarını ve kullanıcı izin verdiğinde panoyu okur.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use flowy_app::pages::import::{MAX_CLIPBOARD_BYTES, clipboard_import, show_clipboard};
use flowy_app::{AppWindow, ImportState, keys, warn};
use slint::{ComponentHandle, Timer, TimerMode};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, SYSTEMTIME};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
    RemoveClipboardFormatListener,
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
/// Pano başka bir süreçte açıkken en çok bu kadar deneme yapılır (ilki dahil).
const OPEN_ATTEMPTS: u32 = 4;
const OPEN_RETRY_EVERY: Duration = Duration::from_millis(50);
const NOT_DETECTED: &str = "Kopyalanan metinde Spotify şarkı bağlantısı bulunamadı. Spotify’da listeyi açıp Ctrl+A, ardından Ctrl+C dene.";

/// Dinlemeyi değiştirebilecek olaylar. Yalnız `Start` (açık kullanıcı eylemi) dinlemeyi
/// kurar; pencere açılışı ve kurulum kurmaz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trigger {
    Start,
    Stop,
    Installed,
    DialogOpened,
    DialogClosed,
    WindowHidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Arm,
    Disarm,
}

fn decide(trigger: Trigger) -> Option<Change> {
    match trigger {
        Trigger::Start => Some(Change::Arm),
        Trigger::Stop | Trigger::DialogClosed | Trigger::WindowHidden => Some(Change::Disarm),
        Trigger::Installed | Trigger::DialogOpened => None,
    }
}

fn apply(trigger: Trigger) {
    match decide(trigger) {
        Some(Change::Arm) => arm(),
        Some(Change::Disarm) => disarm(),
        None => {}
    }
}

/// Bir okuma denemesinin sonucu sonrası ne yapılır.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Retry {
    Done,
    Again(u32),
}

/// Pano meşgulse (`busy`) sınırlı sayıda yeniden denenir; başka sonuçlar kesindir.
fn retry_step(attempt: u32, busy: bool) -> Retry {
    if busy && attempt + 1 < OPEN_ATTEMPTS {
        Retry::Again(attempt + 1)
    } else {
        Retry::Done
    }
}

enum Read {
    /// Pano başka süreçte açık: yeniden denenebilir.
    Busy,
    /// Eski içerik, metin yok ya da dışlama işaretli: sessizce yok sayılır.
    Skip,
    Text(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Arm {
    expires: Instant,
    baseline: u32,
}

/// Tek pano okuması sürer; bu sıradaki bildirimler en yeni okumada birleşir.
#[derive(Default)]
struct ClipboardReads {
    running: bool,
    pending: Option<(Arm, u32)>,
}

impl ClipboardReads {
    fn start(&mut self, arm: Arm, attempt: u32) -> bool {
        if self.running {
            // Bir kopya bildirimi bekliyorsa eski bir yeniden deneme onun yerine geçmesin.
            if attempt == 0 || self.pending.is_none() {
                self.pending = Some((arm, attempt));
            }
            return false;
        }
        self.running = true;
        true
    }

    fn finish(&mut self) -> Option<(Arm, u32)> {
        self.running = false;
        self.pending.take()
    }
}

/// İşçi iş parçacığı biterken (panik dahil) tamamlamayı tam bir kez bildirir; sonuç
/// yazılmadıysa `None` verilir.
struct CompletionGuard<T, F: FnOnce(Option<T>)> {
    result: Option<T>,
    finish: Option<F>,
}

impl<T, F: FnOnce(Option<T>)> CompletionGuard<T, F> {
    fn new(finish: F) -> Self {
        Self {
            result: None,
            finish: Some(finish),
        }
    }
}

impl<T, F: FnOnce(Option<T>)> Drop for CompletionGuard<T, F> {
    fn drop(&mut self) {
        if let Some(finish) = self.finish.take() {
            finish(self.result.take());
        }
    }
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
        if !eligible {
            // Dönüşte kart eski değerle kalmasın: ilk uygun yoklama hemen yapılır.
            self.last_probe = None;
            return None;
        }
        if self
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
    static CLIPBOARD_READS: RefCell<ClipboardReads> = const {
        RefCell::new(ClipboardReads { running: false, pending: None })
    };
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
    state.set_spotify_capture(true);
    state.on_spotify_start(|| apply(Trigger::Start));
    state.on_spotify_stop(|| apply(Trigger::Stop));
    state.on_spotify_dismiss(dismiss);
    state.on_spotify_dialog(|open| {
        apply(if open {
            Trigger::DialogOpened
        } else {
            Trigger::DialogClosed
        });
        refresh_detection();
    });
    apply(Trigger::Installed);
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
        if let Some(ui) = crate::sh_ui() {
            ui.global::<ImportState>()
                .set_spotify_note(Default::default());
        }
        watch.timeout.start(TimerMode::SingleShot, ARM_FOR, disarm);
        true
    });
    if armed && let Some(ui) = crate::sh_ui() {
        ui.global::<ImportState>().set_spotify_armed(true);
    }
}

fn disarm() {
    let done = WATCH.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return false;
        };
        if let Some(watch) = slot.as_mut() {
            stop_listening(watch);
            watch.capture.disarm();
            watch.timeout.stop();
        }
        true
    });
    if !done {
        // Başka bir çağrı durumu tutuyor: sonra yeniden dene.
        let _ = slint::invoke_from_event_loop(disarm);
        return;
    }
    if let Some(ui) = crate::sh_ui() {
        ui.global::<ImportState>().set_spotify_armed(false);
    }
}

/// Pencere tepsiye gizlendi, küçültüldü ya da kapanıyor: dinleme hemen biter.
pub(super) fn window_hidden() {
    apply(Trigger::WindowHidden);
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
    let on_library = ui.global::<flowy_app::AppState>().get_page() == flowy_app::Page::Library;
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
        // Süreç listesi yalnız kartın gösterildiği Kütüphane sayfasında ya da aktarma
        // penceresi açıkken taranır (arayüz iş parçacığı boşuna yorulmasın).
        let probe = eligible && (dialog_open || on_library);
        watch.detection.poll(Instant::now(), probe, spotify_running)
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
        let _ = slint::invoke_from_event_loop(move || clipboard_updated(arm, 0));
    }
}

fn clipboard_target(arm: Arm) -> Option<AppWindow> {
    let active = WATCH.with_borrow(|slot| {
        let watch = slot.as_ref()?;
        watch.capture.active(Instant::now())
    });
    if active != Some(arm) {
        return None;
    }
    // Yazılmış girdi ya da gözden geçirilen sonuçlar ezilmesin; dinleme açık kalır.
    crate::sh_ui().filter(flowy_app::pages::import::clipboard_acceptable)
}

fn clipboard_updated(arm: Arm, attempt: u32) {
    if clipboard_target(arm).is_none()
        || !CLIPBOARD_READS.with_borrow_mut(|reads| reads.start(arm, attempt))
    {
        return;
    }
    // Pano sahibinden gecikmeli biçim beklemek arayüz iş parçacığını durdurmasın.
    if std::thread::Builder::new()
        .spawn(move || {
            // Okuma paniklerse de tamamlama gönderilir: `running` takılı kalmasın.
            let mut guard = CompletionGuard::new(move |read| {
                let read = read.unwrap_or(Read::Skip);
                let _ =
                    slint::invoke_from_event_loop(move || clipboard_read_done(arm, attempt, read));
            });
            guard.result = Some(read_unicode(arm.baseline));
        })
        .is_err()
    {
        warn("Spotify aktarımı için pano okuma iş parçacığı açılamadı");
        clipboard_read_done(arm, attempt, Read::Skip);
    }
}

fn clipboard_read_done(arm: Arm, attempt: u32, read: Read) {
    let pending = CLIPBOARD_READS.with_borrow_mut(ClipboardReads::finish);
    if let Some(ui) = clipboard_target(arm) {
        match read {
            Read::Busy if pending.is_none() => {
                if let Retry::Again(next) = retry_step(attempt, true) {
                    Timer::single_shot(OPEN_RETRY_EVERY, move || clipboard_updated(arm, next));
                }
            }
            Read::Text(text) => apply_clipboard_text(&ui, arm, &text),
            _ => {}
        }
    }
    if let Some((arm, attempt)) = pending {
        clipboard_updated(arm, attempt);
    }
}

fn apply_clipboard_text(ui: &AppWindow, arm: Arm, text: &str) {
    let Some(input) = clipboard_import(text) else {
        let state = ui.global::<ImportState>();
        state.set_spotify_note(NOT_DETECTED.into());
        if !(state.get_open() && state.get_step() == 0) {
            // Not yalnız bağlantı adımında görünür: pencere kapalıyken ya da başka
            // adımdayken de geri bildirim ver.
            flowy_app::bridge::post(|sh| sh.show_toast(flowy_app::i18n::t(NOT_DETECTED)));
        }
        return;
    };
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
        ui.global::<ImportState>()
            .set_spotify_note(Default::default());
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

fn history_allows_monitoring(value: &[u8]) -> bool {
    value.starts_with(&1u32.to_le_bytes())
}

/// Parola yöneticilerinin koyduğu "izleme dışı" pano biçimleri.
fn excluded_from_monitoring() -> bool {
    // SAFETY: pano açık. Geçmiş biçimi HGLOBAL içinde bir DWORD taşır; bellek kilitli
    // tutulur ve yalnız GlobalSize ile doğrulanan ilk dört bayt okunur.
    unsafe {
        let exclude = RegisterClipboardFormatW(windows_sys::w!(
            "ExcludeClipboardContentFromMonitorProcessing"
        ));
        if exclude != 0 && IsClipboardFormatAvailable(exclude) != 0 {
            return true;
        }
        let history = RegisterClipboardFormatW(windows_sys::w!("CanIncludeInClipboardHistory"));
        if history == 0 || IsClipboardFormatAvailable(history) == 0 {
            return false;
        }
        let data = GetClipboardData(history);
        if data.is_null() || GlobalSize(data) < size_of::<u32>() {
            return true;
        }
        let ptr = GlobalLock(data).cast::<u8>();
        if ptr.is_null() {
            return true;
        }
        let _lock = LockedData(data);
        !history_allows_monitoring(std::slice::from_raw_parts(ptr, size_of::<u32>()))
    }
}

fn read_unicode(baseline: u32) -> Read {
    // SAFETY: pano aynı iş parçacığında açılıp kapanır. CF_UNICODETEXT bir HGLOBAL verir; kilit
    // açıkken yalnız GlobalSize ile doğrulanmış aralık okunur ve NUL dışarı taşınmaz.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Read::Busy;
        }
        let _clipboard = OpenedClipboard;
        if excluded_from_monitoring() {
            return Read::Skip;
        }
        let data = GetClipboardData(u32::from(CF_UNICODETEXT));
        // Gecikmeli içeriğin değişiklik numarası ancak GetClipboardData sonrasında artabilir.
        if data.is_null() || GetClipboardSequenceNumber() == baseline {
            return Read::Skip;
        }
        let bytes = GlobalSize(data);
        if !(2..=MAX_CLIPBOARD_BYTES).contains(&bytes) {
            return Read::Skip;
        }
        let ptr = GlobalLock(data).cast::<u16>();
        if ptr.is_null() {
            return Read::Skip;
        }
        let _lock = LockedData(data);
        let units = std::slice::from_raw_parts(ptr, bytes / size_of::<u16>());
        let Some(end) = units.iter().position(|&unit| unit == 0) else {
            return Read::Skip;
        };
        String::from_utf16(&units[..end]).map_or(Read::Skip, Read::Text)
    }
}

fn default_name() -> String {
    let mut date = SYSTEMTIME::default();
    // SAFETY: GetLocalTime geçerli yerel SYSTEMTIME değişkenini doldurur.
    unsafe { GetLocalTime(&mut date) };
    flowy_app::pages::import::pasted_list_name(
        u32::from(date.wDay),
        u32::from(date.wMonth),
        i32::from(date.wYear),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_guard_reports_even_when_the_worker_panics() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let s = seen.clone();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = CompletionGuard::new(move |r: Option<u32>| s.lock().unwrap().push(r));
            panic!("okuma çöktü");
        }));
        assert!(panicked.is_err());
        assert_eq!(*seen.lock().unwrap(), vec![None]);

        let s = seen.clone();
        {
            let mut guard = CompletionGuard::new(move |r: Option<u32>| s.lock().unwrap().push(r));
            guard.result = Some(7);
        }
        assert_eq!(*seen.lock().unwrap(), vec![None, Some(7)]);
    }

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
    fn only_an_explicit_start_arms_the_listener() {
        assert_eq!(decide(Trigger::Start), Some(Change::Arm));
        // Pencere açılışı ve kurulum dinlemeyi kurmaz.
        assert_eq!(decide(Trigger::DialogOpened), None);
        assert_eq!(decide(Trigger::Installed), None);
    }

    #[test]
    fn hiding_closing_or_stopping_disarms() {
        for t in [Trigger::WindowHidden, Trigger::DialogClosed, Trigger::Stop] {
            assert_eq!(decide(t), Some(Change::Disarm), "{t:?}");
        }
        let now = Instant::now();
        let mut capture = Capture::default();
        capture.arm(now, 1);
        capture.disarm();
        assert!(capture.active(now).is_none());
    }

    #[test]
    fn busy_clipboard_is_retried_a_bounded_number_of_times() {
        let mut attempt = 0;
        let mut reads = 1;
        while let Retry::Again(next) = retry_step(attempt, true) {
            attempt = next;
            reads += 1;
            assert!(reads <= OPEN_ATTEMPTS, "sınırsız yeniden deneme");
        }
        assert_eq!(reads, OPEN_ATTEMPTS);
        assert_eq!(retry_step(0, false), Retry::Done);
        assert_eq!(retry_step(OPEN_ATTEMPTS - 1, true), Retry::Done);
    }

    #[test]
    fn clipboard_reads_coalesce_while_a_worker_is_busy() {
        let now = Instant::now();
        let mut capture = Capture::default();
        capture.arm(now, 1);
        let old = capture.active(now).unwrap();
        let mut reads = ClipboardReads::default();
        assert!(reads.start(old, 0));
        assert!(!reads.start(old, 0));

        capture.disarm();
        capture.arm(now, 2);
        let current = capture.active(now).unwrap();
        assert!(!reads.start(current, 0));
        assert!(!reads.start(current, 1));
        assert!(!capture.consume(now, old));
        assert_eq!(reads.finish(), Some((current, 0)));
        assert!(reads.start(current, 0));
        assert_eq!(reads.finish(), None);
    }

    #[test]
    fn clipboard_history_requires_an_explicit_dword_one() {
        assert!(history_allows_monitoring(&1u32.to_le_bytes()));
        assert!(!history_allows_monitoring(&0u32.to_le_bytes()));
        assert!(!history_allows_monitoring(&2u32.to_le_bytes()));
        assert!(!history_allows_monitoring(&[1, 0, 0]));
        assert!(!history_allows_monitoring(&[]));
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
        // Uygun olmayan döneme girip çıkınca ilk uygun yoklama beklemeden yapılır.
        assert_eq!(detection.poll(now + DETECT_EVERY, false, || true), None);
        assert_eq!(
            detection.poll(now + DETECT_EVERY, true, || true),
            Some(true)
        );
    }
}
