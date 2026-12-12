//! Oyun modu algılayıcısı (Windows). Ön plan olayıyla çalışır: ön plan penceresi değişince
//! (`SetWinEventHook(EVENT_SYSTEM_FOREGROUND)`, süreç dışı, UI iş parçacığının ileti
//! döngüsünde) ve ekran ayarı değişince (`WM_DISPLAYCHANGE`, shell.rs) değerlendirilir.
//! Buna iki zamanlayıcı eklenir (saf mantık: `flowy_app::game::recheck_interval`): mod etkinken
//! ya da oyun algılanmışken 30 sn'de bir (ön plan değişmeden kapanan oyun için); algılanmamışken
//! ise yalnızca Flowy odakta değil ve ön plandaki pencere tam ekrana geçebilirse
//! (`WindowInfo::could_go_fullscreen`) 5 sn'de bir, yani sınırlı bir yoklama (odak değişmeden
//! tam ekrana geçen oyun için). Mod kapalıyken, Flowy odaktayken ya da ön pencere yokken,
//! küçültülmüşken, kabukken ya da hariç tutulmuşken zamanlayıcı çalışmaz. Karar saf mantıkta.
//!
//! Başka süreçlere hiçbir şey enjekte edilmez, belleği okunmaz: yalnız pencere bilgisi
//! (konum, stil, sınıf) ve `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` +
//! `QueryFullProcessImageNameW` ile exe yolu alınır.
//!
//! Öncelik notu: süreç sınıfı BELOW_NORMAL yapılınca normal iş parçacıklarının taban önceliği
//! 8'den 6'ya iner. Ses çıkış iş parçacığı ve cpal geri çağrısı MMCSS "Pro Audio" görevinde (ya
//! da yedek olarak TIME_CRITICAL), süreç sınıfından etkilenmez. Üreticiler (çözücü, aralık
//! okuma, parça açma ve ön yükleme işçileri) başlarken `THREAD_PRIORITY_HIGHEST` alır
//! (`flowy_audio::realtime::raise_producer_thread`): BELOW_NORMAL altında taban 8 kalır, yani
//! ağır bir oyun karşısında müzik üreticileri aç kalmaz. Arka plan önbellek doldurma,
//! ön getirme, indirme ve arayüz iş parçacıkları düşük sınıfı alır (istenen davranış).
//! Çıkışta (`stop`) sınıf geri yüklenir; yeniden başlatılan süreç NORMAL başlar.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flowy_app::bridge::with_shell;
use flowy_app::game::{self, Action, Applied, Config, Debounce, Quns, Rect, Step, WindowInfo};
use flowy_app::pages::controller::with_pages;
use flowy_app::warn;
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass, OpenProcess,
    PROCESS_CREATION_FLAGS, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, SetPriorityClass, SetProcessWorkingSetSize,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{
    QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, GWL_STYLE, GetClassNameW, GetDesktopWindow, GetForegroundWindow,
    GetShellWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, WINEVENT_OUTOFCONTEXT, WS_CAPTION,
};
use windows::core::PWSTR;

struct Detector {
    hook: Option<HWINEVENTHOOK>,
    cfg: Config,
    debounce: Debounce,
    /// Kabul edilen (3 sn kararlı) oyun adı.
    detected: Option<String>,
    /// Son ham algılamadaki ad (kabul edilince gösterilir).
    raw_label: Option<String>,
    applied: Applied,
    status: String,
    debounce_timer: slint::Timer,
    recheck_timer: slint::Timer,
    /// `recheck_timer`ın şu anki aralığı (değişince yeniden kurulur).
    recheck_every: Option<Duration>,
}

/// Kuyrukta bekleyen bir ön plan değerlendirmesi var mı.
static EVAL_QUEUED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static DETECTOR: RefCell<Option<Detector>> = const { RefCell::new(None) };
    /// Girişte kaydedilen süreç önceliği (çıkışta geri yüklenir).
    static SAVED_PRIORITY: Cell<Option<u32>> = const { Cell::new(None) };
}

/// Algılayıcıyı kurar (UI iş parçacığı, pencere bağlandıktan sonra).
pub(super) fn start() {
    // SAFETY: süreç dışı kanca; geri çağrı bu iş parçacığının ileti döngüsünde çalışır ve
    // yalnız olay döngüsüne iş bırakır. Kanca `stop` ile aynı iş parçacığında kaldırılır.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    let hook = (!hook.is_invalid()).then_some(hook);
    if hook.is_none() {
        warn("oyun modu: ön plan kancası kurulamadı; yalnız ekran değişikliklerinde denetlenir");
    }
    DETECTOR.with_borrow_mut(|d| {
        *d = Some(Detector {
            hook,
            cfg: game::config(),
            debounce: Debounce::default(),
            detected: None,
            raw_label: None,
            applied: Applied::default(),
            status: String::new(),
            debounce_timer: slint::Timer::default(),
            recheck_timer: slint::Timer::default(),
            recheck_every: None,
        });
    });
    game::set_config_listener(Box::new(|cfg| {
        let cfg = cfg.clone();
        DETECTOR.with_borrow_mut(|d| {
            if let Some(d) = d {
                d.cfg = cfg;
            }
        });
        evaluate();
    }));
    evaluate();
}

/// Kancayı kaldırır (kapanış).
pub(super) fn stop() {
    // Çıkış ya da yeniden başlatmadan önce süreç önceliği geri yüklenir: yeniden başlatılan
    // süreç BELOW_NORMAL sınıfını miras almasın.
    set_low_priority(false);
    let detector = DETECTOR.with_borrow_mut(Option::take);
    if let Some(d) = detector
        && let Some(hook) = d.hook
    {
        // SAFETY: kanca bu iş parçacığında kuruldu.
        let _ = unsafe { UnhookWinEvent(hook) };
    }
}

unsafe extern "system" fn win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND {
        // Geri çağrı iç içe ileti döngülerinde (menü, sürükleme) de gelebilir: burada hiçbir
        // durum ödünç alınmaz, değerlendirme olay döngüsünün sonraki turunda yapılır. Bekleyen
        // bir değerlendirme varken yenisi kuyruğa girmez (olay fırtınası tek işe iner).
        if !EVAL_QUEUED.swap(true, Ordering::AcqRel)
            && slint::invoke_from_event_loop(|| {
                EVAL_QUEUED.store(false, Ordering::Release);
                evaluate();
            })
            .is_err()
        {
            EVAL_QUEUED.store(false, Ordering::Release);
        }
    }
}

/// Ön plandaki pencereyi sınıflandırır, kararlılık beklemesini işletir ve gerekirse kısıtları
/// uygular ya da kaldırır.
pub(super) fn evaluate() {
    // SAFETY: yalnız okuma yapan pencere sorguları.
    let fg = unsafe { GetForegroundWindow() };
    let info = window_info(fg);
    let quns = query_quns();
    let focused = info.as_ref().is_some_and(|w| w.own);
    let now = Instant::now();
    let mut plan = Vec::new();
    let mut status = None;
    DETECTOR.with_borrow_mut(|d| {
        let Some(d) = d else { return };
        let raw = game::classify(info.as_ref(), quns, &d.cfg, has_game_manifest);
        if raw.is_some() {
            d.raw_label.clone_from(&raw);
        }
        match d.debounce.observe(raw.is_some(), now) {
            Step::Changed(true) => {
                d.detected = d.raw_label.clone();
                d.debounce_timer.stop();
                eprintln!(
                    "[oyun modu] oyun algılandı: {}",
                    d.detected.as_deref().unwrap_or("?")
                );
            }
            Step::Changed(false) => {
                d.detected = None;
                d.debounce_timer.stop();
                eprintln!("[oyun modu] oyun bitti");
            }
            Step::Wait(wait) => {
                d.debounce_timer.start(
                    slint::TimerMode::SingleShot,
                    wait + Duration::from_millis(50),
                    evaluate,
                );
            }
            Step::Stable => {
                d.debounce_timer.stop();
                // Bir oyundan doğrudan başka bir oyuna geçildi: ad güncellenir.
                if d.debounce.active() && raw.is_some() {
                    d.detected = raw.clone();
                }
            }
        }
        if std::env::var_os("FLOWY_GAME_LOG").is_some() {
            eprintln!(
                "[oyun modu] ön plan: {} | QUNS {:?} | ham: {} | kabul: {} | odak Flowy: {focused}",
                info.as_ref()
                    .and_then(|w| w.exe.as_deref())
                    .map(game::exe_name)
                    .unwrap_or_else(|| "-".into()),
                quns,
                raw.as_deref().unwrap_or("oyun değil"),
                d.detected.as_deref().unwrap_or("yok"),
            );
        }
        let next = game::target(d.cfg.mode, d.debounce.active(), focused, &d.cfg);
        plan = game::transition(d.applied, next);
        d.applied = next;
        game::set_engaged(next.engaged);
        // Etkinken 30 sn, aksi halde yalnız tam ekrana geçebilecek başka bir pencere ön
        // plandayken 5 sn: odak değişmeden tam ekrana geçen oyun yakalanır. Ön pencere yokken,
        // küçültülmüş/kabuk/hariç tutulmuşken ya da Flowy odaktayken zamanlayıcı çalışmaz.
        let every = game::recheck_interval(
            d.cfg.mode,
            next.engaged || d.debounce.active(),
            focused,
            info.as_ref().is_some_and(|w| w.could_go_fullscreen(&d.cfg)),
        );
        if every != d.recheck_every || (every.is_some() && !d.recheck_timer.running()) {
            d.recheck_every = every;
            match every {
                Some(period) => d
                    .recheck_timer
                    .start(slint::TimerMode::Repeated, period, evaluate),
                None => d.recheck_timer.stop(),
            }
        }
        let text = game::status_text(d.detected.as_deref());
        if text != d.status {
            d.status.clone_from(&text);
            status = Some(text);
        }
    });
    if let Some(text) = status {
        with_pages(|p| p.set_game_status(&text));
    }
    for action in plan {
        run(action);
    }
}

fn run(action: Action) {
    match action {
        // Bildirim kapısı `game::engaged()` bayrağını okur (köprüdeki `show_toast`).
        Action::MuteToasts(_) => {}
        Action::MotionOff(_) => with_pages(|p| p.game_motion()),
        Action::QuietRedraws(on) => {
            with_shell(|sh| sh.set_quiet(on));
            with_pages(|p| p.game_quiet(on));
        }
        Action::LimitPreload(_) => with_pages(|p| p.game_preload()),
        Action::HoldBackground(on) => game::set_background_held(on),
        Action::HoldDownloads(on) => {
            game::set_downloads_held(on);
            with_pages(|p| p.game_hold_downloads(on));
        }
        Action::DropImageCaches => {
            let mut freed = 0;
            with_shell(|sh| freed += sh.drop_image_memory());
            with_pages(|p| freed += p.drop_art_cache());
            eprintln!(
                "[oyun modu] görsel önbellekleri bırakıldı ({} KB)",
                freed / 1024
            );
        }
        Action::TrimWorkingSet => {
            // SAFETY: kendi süreç tutamağımız; (-1, -1) çalışma kümesini boşaltır.
            if let Err(e) =
                unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) }
            {
                warn(format!("oyun modu: çalışma kümesi küçültülemedi: {e}"));
            }
        }
        Action::LowerPriority(on) => set_low_priority(on),
        Action::TraySuffix(on) => super::set_tray_game_suffix(on),
    }
}

fn set_low_priority(on: bool) {
    // SAFETY: kendi süreç tutamağımız (sahte tutamak, kapatılmaz).
    unsafe {
        let me = GetCurrentProcess();
        if on {
            let current = GetPriorityClass(me);
            if current != 0 && SAVED_PRIORITY.get().is_none() {
                SAVED_PRIORITY.set(Some(current));
            }
            if let Err(e) = SetPriorityClass(me, BELOW_NORMAL_PRIORITY_CLASS) {
                warn(format!("oyun modu: öncelik düşürülemedi: {e}"));
            }
        } else if let Some(saved) = SAVED_PRIORITY.take()
            && let Err(e) = SetPriorityClass(me, PROCESS_CREATION_FLAGS(saved))
        {
            warn(format!("oyun modu: öncelik geri yüklenemedi: {e}"));
        }
    }
}

fn query_quns() -> Quns {
    // SAFETY: çıktıyı yazan basit kabuk sorgusu.
    match unsafe { SHQueryUserNotificationState() } {
        Ok(s) if s == QUNS_RUNNING_D3D_FULL_SCREEN => Quns::D3dFullScreen,
        Ok(s) if s == QUNS_BUSY => Quns::Busy,
        _ => Quns::Other,
    }
}

fn rect(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: tampon yerel ve boyutu verilir.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0)])
}

fn window_info(hwnd: HWND) -> Option<WindowInfo> {
    if hwnd.0.is_null() {
        return None;
    }
    // SAFETY: yalnız okuma yapan pencere sorguları; çıktılar yerel değişkenlere yazılır.
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let own = pid == std::process::id();
        let class = class_name(hwnd);
        let shell = hwnd == GetShellWindow()
            || hwnd == GetDesktopWindow()
            || matches!(
                class.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            );
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let mut wr = RECT::default();
        let _ = GetWindowRect(hwnd, &mut wr);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let monitor = if GetMonitorInfoW(mon, &mut mi).as_bool() {
            rect(mi.rcMonitor)
        } else {
            Rect::default()
        };
        Some(WindowInfo {
            own,
            shell,
            visible: IsWindowVisible(hwnd).as_bool(),
            minimized: IsIconic(hwnd).as_bool(),
            caption: style & WS_CAPTION.0 == WS_CAPTION.0,
            rect: rect(wr),
            monitor,
            exe: if own || pid == 0 {
                None
            } else {
                process_path(pid)
            },
        })
    }
}

/// Sürecin exe yolu. Yükseltilmiş ya da korumalı süreçlerde açılamaz: `None`.
fn process_path(pid: u32) -> Option<String> {
    // SAFETY: yalnız sorgu hakkıyla açılan tutamak her yolda kapatılır; tampon yerel.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let r =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Mağaza oyunları exe'nin yanında `MicrosoftGame.config` taşır (en iyi çaba; klasör
/// okunamıyorsa oyun sayılmaz).
fn has_game_manifest(dir: &Path) -> bool {
    dir.join("MicrosoftGame.config").is_file()
}
