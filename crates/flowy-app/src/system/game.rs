//! Oyun modu algılayıcısı (Windows).
//!
//! **İş parçacıkları.** Arayüz iş parçacığı hiçbir yabancı pencereye ya da sürece dokunmaz:
//! yalnız "yokla" isteği bırakır (`Slot`, tek yuva, eskisi ezilir) ve sonucu
//! `invoke_from_event_loop` ile geri alır (`Handoff` sıra numarası, eski sonuç atılır). Ön plan
//! penceresi, pencere sınıfı/konumu/stili, QUNS, exe adı ve gerekirse exe yolu tek bir
//! `flowy-oyun` iş parçacığında sorgulanır. Bu iş parçacığı bir hile koruması (Vanguard) yüzünden
//! takılsa bile arayüz çalışmaya devam eder; `stop` onu beklemez.
//!
//! **Tetikleyiciler.** Ön plan değişince (`SetWinEventHook(EVENT_SYSTEM_FOREGROUND)`, süreç dışı;
//! geri çağrı yalnız istek bırakır), ekran ayarı değişince (`WM_DISPLAYCHANGE`, shell.rs) ve
//! zamanlayıcıyla (`flowy_app::game::recheck_interval`): oyun izlenirken ya da mod etkinken 5 sn'de
//! bir (oyunun kapanması için), algılanmamışken yalnız tam ekrana geçebilecek bir pencere ön
//! plandayken 5 sn'de bir.
//!
//! **Exe adı.** Süreç açılmadan, `CreateToolhelp32Snapshot` ile kurulan pid → exe adı
//! haritasından alınır (harita yalnız bilinmeyen bir pid görülünce yenilenir). Hile korumalı
//! oyunlar (VALORANT) böylece adıyla tanınır. Exe yolu (`OpenProcess` +
//! `QueryFullProcessImageNameW`) yalnız ad kuralları karar veremediyse, oyun klasörü ve mağaza
//! bildirimi denetimi için sorgulanır ve pid başına önbelleğe alınır.
//!
//! **Takip.** Ön planda algılanan oyunun süreci izlenir (`game::Sticky`): Alt+Tab modu kaldırmaz,
//! süreç kapanınca kalkar. Süreç `SYNCHRONIZE` hakkıyla açılabildiyse tutamak tutulur (pid
//! yeniden kullanılamaz, kapanış `WaitForSingleObject(0)` ile anlaşılır); açılamıyorsa anlık
//! görüntüde pid + exe adı + üst süreç (+ biliniyorsa oluşturulma zamanı) karşılaştırılır.
//!
//! Başka süreçlere hiçbir şey enjekte edilmez, belleği okunmaz.
//!
//! **Öncelik.** Oyun katmanında süreç sınıfı BELOW_NORMAL olur (normal iş parçacıklarının taban
//! önceliği 8'den 6'ya iner), arayüz iş parçacığı ise `THREAD_PRIORITY_HIGHEST` ile yeniden 8'e
//! çıkarılır: arayüz normalin altına düşmez. Ses çıkış iş parçacığı ve cpal geri çağrısı MMCSS
//! "Pro Audio" görevinde (ya da TIME_CRITICAL), süreç sınıfından etkilenmez. Üreticiler
//! (`flowy_audio::realtime::raise_producer_thread`) HIGHEST ile 8'de kalır. Önbellek doldurma, ön
//! getirme ve indirme işçileri düşük sınıfı alır (istenen davranış). Çıkışta (`stop`) sınıf ve
//! arayüz iş parçacığının önceliği geri yüklenir; yeniden başlatılan süreç NORMAL başlar.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use flowy_app::bridge::with_shell;
use flowy_app::game::{
    self, Action, Applied, Config, Debounce, Foreground, Handoff, ProcId, Quns, Rect, Slot, Step,
    Sticky, WindowInfo,
};
use flowy_app::pages::controller::with_pages;
use flowy_app::{diag, warn};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetCurrentThread, GetPriorityClass,
    GetProcessTimes, OpenProcess, PROCESS_CREATION_FLAGS, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
    SetPriorityClass, SetProcessWorkingSetSize, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    THREAD_PRIORITY_NORMAL, WaitForSingleObject,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{
    QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, GWL_STYLE, GetClassNameW, GetDesktopWindow, GetForegroundWindow,
    GetShellWindow, GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    IsIconic, IsWindowVisible, WINEVENT_OUTOFCONTEXT, WS_CAPTION,
};
use windows::core::PWSTR;

/// Algılayıcı iş parçacığına bırakılan istek.
struct Request {
    seq: u64,
    cfg: Config,
}

/// Algılayıcının arayüze döndürdüğü sonuç.
struct Probe {
    seq: u64,
    /// Algılanmış sayılan oyun (ön planda ya da izlenen süreç).
    raw: Option<String>,
    /// Ön plandaki pencere Flowy'nin kendisi.
    focused: bool,
    /// Ön plandaki pencere tam ekrana geçebilir (boşta 5 sn'lik yoklama için).
    could_go_fullscreen: bool,
    /// Bir oyun süreci izleniyor.
    tracking: bool,
}

/// Algılayıcı iş parçacığının arayüz tarafındaki ucu.
struct Worker {
    slot: Arc<Slot<Request>>,
    wake: Sender<()>,
}

impl Worker {
    fn spawn() -> Option<Worker> {
        let slot = Arc::new(Slot::default());
        let (wake, rx) = bounded::<()>(1);
        let thread_slot = Arc::clone(&slot);
        std::thread::Builder::new()
            .name("flowy-oyun".into())
            .spawn(move || detector_loop(&thread_slot, &rx))
            .ok()?;
        Some(Worker { slot, wake })
    }

    fn post(&self, req: Request) {
        if self.slot.put(req)
            && let Err(TrySendError::Disconnected(_)) = self.wake.try_send(())
        {
            warn("oyun modu: algılayıcı iş parçacığı yok");
        }
    }
}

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
    handoff: Handoff,
    worker: Option<Worker>,
    /// Flowy uygulaması etkin mi (`WM_ACTIVATEAPP`, UI iş parçacığı; bilinmiyorsa `None`). Odak
    /// bilgisinin kaynağı algılayıcıya bağlı değildir: algılayıcı takılsa da Flowy'ye geçince
    /// arayüz katmanı kalkar.
    own_focus: Option<bool>,
    /// Son kabul edilen yoklamanın (izleniyor, Flowy odakta) değerleri: odak ya da ayar
    /// değişince yoklamayı beklemeden yeniden uygulamak için.
    last: Option<(bool, bool)>,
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
    let worker = Worker::spawn();
    if worker.is_none() {
        warn("oyun modu: algılayıcı iş parçacığı başlatılamadı");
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
            handoff: Handoff::default(),
            worker,
            own_focus: None,
            last: None,
        });
    });
    game::set_config_listener(Box::new(|cfg| {
        let cfg = cfg.clone();
        let mut plan = Vec::new();
        DETECTOR.with_borrow_mut(|d| {
            if let Some(d) = d {
                d.cfg = cfg;
                // Eski ayarla yapılmış yoklamalar atılır (ör. mod kapatıldı, oyun hariç tutuldu).
                d.handoff.invalidate();
                // Ayar değişikliği (ör. mod "Kapalı") algılayıcıyı beklemeden hemen uygulanır:
                // algılayıcı takılı olsa da katmanlar kalkar.
                if let Some((tracking, focused)) = d.last {
                    let focused = d.own_focus.unwrap_or(focused);
                    reapply(d, focused, tracking, &mut plan);
                }
            }
        });
        run_plan(plan);
        evaluate();
    }));
    evaluate();
}

/// Kancayı kaldırır (kapanış). Algılayıcı iş parçacığı beklenmez (takılmış olabilir); kanalı
/// kopunca kendiliğinden biter.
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
        // durum ödünç alınmaz, istek olay döngüsünün sonraki turunda bırakılır. Bekleyen bir
        // değerlendirme varken yenisi kuyruğa girmez (olay fırtınası tek işe iner).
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

/// Algılayıcıdan yoklama ister (yabancı pencereye dokunmaz, hemen döner).
pub(super) fn evaluate() {
    DETECTOR.with_borrow_mut(|d| {
        let Some(d) = d else { return };
        let seq = d.handoff.request();
        if let Some(w) = &d.worker {
            w.post(Request {
                seq,
                cfg: d.cfg.clone(),
            });
        }
    });
}

/// Yoklama sonucunu uygular (UI iş parçacığı): kararlılık beklemesini işletir ve gerekirse
/// kısıtları uygular ya da kaldırır.
fn apply(probe: Probe) {
    let now = Instant::now();
    let mut plan = Vec::new();
    let mut status = None;
    DETECTOR.with_borrow_mut(|d| {
        let Some(d) = d else { return };
        if !d.handoff.accept(probe.seq) {
            return;
        }
        let raw = probe.raw;
        if raw.is_some() {
            d.raw_label.clone_from(&raw);
        }
        match d.debounce.observe(raw.is_some(), now) {
            Step::Changed(true) => {
                d.detected = d.raw_label.clone();
                d.debounce_timer.stop();
                diag::log(
                    "oyun modu",
                    format!("oyun algılandı: {}", d.detected.as_deref().unwrap_or("?")),
                );
            }
            Step::Changed(false) => {
                d.detected = None;
                d.debounce_timer.stop();
                diag::log("oyun modu", "oyun bitti");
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
        let focused = d.own_focus.unwrap_or(probe.focused);
        d.last = Some((probe.tracking, focused));
        let next = reapply(d, focused, probe.tracking, &mut plan);
        let every = game::recheck_interval(
            d.cfg.mode,
            next.engaged || d.debounce.active() || probe.tracking,
            focused,
            probe.could_go_fullscreen,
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
    run_plan(plan);
}

/// Hedef durumu hesaplar, geçiş eylemlerini `plan`a ekler ve uygulanan durumu günceller.
fn reapply(d: &mut Detector, focused: bool, tracking: bool, plan: &mut Vec<Action>) -> Applied {
    let next = game::target(d.cfg.mode, d.debounce.active(), focused, &d.cfg);
    plan.extend(game::transition(d.applied, next));
    d.applied = next;
    game::set_engaged(next.engaged);
    game::set_ui_quiet(next.ui_quiet);
    diag::set_game_state(format!(
        "mod: {} | algılanan: {} | oyun katmanı: {} | arayüz katmanı: {} | izleniyor: {} | Flowy odakta: {}",
        d.cfg.mode.as_str(),
        d.detected.as_deref().unwrap_or("yok"),
        next.engaged,
        next.ui_quiet,
        tracking,
        focused,
    ));
    next
}

/// Flowy etkinleşti ya da etkinliğini yitirdi (UI iş parçacığı, `WM_ACTIVATEAPP`). Arayüz
/// katmanı algılayıcının sonucunu beklemeden hemen kalkar ya da uygulanır; yabancı pencereye
/// dokunulmaz. Ardından algılayıcıdan taze yoklama istenir.
pub(super) fn own_focus(active: bool) {
    let mut plan = Vec::new();
    DETECTOR.with_borrow_mut(|d| {
        let Some(d) = d else { return };
        d.own_focus = Some(active);
        if let Some((tracking, _)) = d.last {
            d.last = Some((tracking, active));
            reapply(d, active, tracking, &mut plan);
        }
    });
    run_plan(plan);
    evaluate();
}

fn run_plan(plan: Vec<Action>) {
    let drop = plan.contains(&Action::DropImageCaches);
    let trim = plan.contains(&Action::TrimWorkingSet);
    for action in plan {
        diag::note_action(action_label(action));
        run(action);
    }
    if drop || trim {
        release_memory(drop, trim);
    }
}

fn action_label(action: Action) -> &'static str {
    match action {
        Action::MuteToasts(_) => "oyun modu: bildirimler",
        Action::MotionOff(_) => "oyun modu: hareket",
        Action::QuietRedraws(_) => "oyun modu: sessiz çizim",
        Action::LimitPreload(_) => "oyun modu: ön yükleme",
        Action::HoldBackground(_) => "oyun modu: arka plan işleri",
        Action::HoldDownloads(_) => "oyun modu: indirmeler",
        Action::DropImageCaches => "oyun modu: önbellek bırakma",
        Action::TrimWorkingSet => "oyun modu: çalışma kümesi",
        Action::LowerPriority(_) => "oyun modu: öncelik",
        Action::TraySuffix(_) => "oyun modu: tepsi",
    }
}

fn run(action: Action) {
    match action {
        // Bildirim kapısı `game::ui_quiet()` bayrağını okur (köprüdeki `show_toast`).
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
        // `release_memory` arka planda yapar.
        Action::DropImageCaches | Action::TrimWorkingSet => {}
        Action::LowerPriority(on) => set_low_priority(on),
        Action::TraySuffix(on) => super::set_tray_game_suffix(on),
    }
}

/// Görsel önbellekleri bırakır ve çalışma kümesini küçültür; arayüz iş parçacığında beklenmez.
/// Arayüzün kendi küçük resim önbelleği (Slint görselleri, iş parçacığına taşınamaz) olay
/// döngüsünün sonraki turunda bırakılır; paylaşılan önbellek ve `SetProcessWorkingSetSize` arka
/// plandaki tek seferlik bir iş parçacığında, bu sırayla yapılır.
fn release_memory(drop: bool, trim: bool) {
    let releaser = if drop {
        let mut r = None;
        with_shell(|sh| r = sh.image_memory_releaser());
        slint::Timer::single_shot(Duration::ZERO, || {
            let mut freed = 0;
            with_pages(|p| freed = p.drop_art_cache());
            diag::log(
                "oyun modu",
                format!("arayüz görsel önbelleği bırakıldı ({} KB)", freed / 1024),
            );
        });
        r
    } else {
        None
    };
    let spawned = std::thread::Builder::new()
        .name("flowy-oyun-bellek".into())
        .spawn(move || {
            if let Some(release) = releaser {
                let freed = release();
                diag::log(
                    "oyun modu",
                    format!("görsel önbellek bırakıldı ({} KB)", freed / 1024),
                );
            }
            if trim {
                // SAFETY: kendi süreç tutamağımız; (-1, -1) çalışma kümesini boşaltır.
                if let Err(e) =
                    unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) }
                {
                    warn(format!("oyun modu: çalışma kümesi küçültülemedi: {e}"));
                }
            }
        });
    if spawned.is_err() {
        warn("oyun modu: bellek iş parçacığı başlatılamadı");
    }
}

fn set_low_priority(on: bool) {
    // SAFETY: kendi süreç ve iş parçacığı tutamaklarımız (sahte tutamaklar, kapatılmaz). Bu
    // işlev yalnız arayüz iş parçacığında çağrılır: `GetCurrentThread` arayüz iş parçacığıdır.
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
            // BELOW_NORMAL tabanı 6 + HIGHEST (2) = 8: arayüz normal öncelikte kalır.
            if let Err(e) = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) {
                warn(format!("oyun modu: arayüz önceliği yükseltilemedi: {e}"));
            }
        } else if let Some(saved) = SAVED_PRIORITY.take() {
            if let Err(e) = SetPriorityClass(me, PROCESS_CREATION_FLAGS(saved)) {
                warn(format!("oyun modu: öncelik geri yüklenemedi: {e}"));
            }
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL);
        }
    }
}

// --- Algılayıcı iş parçacığı ---

fn detector_loop(slot: &Slot<Request>, wake: &Receiver<()>) {
    let mut state = DetectorThread::default();
    while wake.recv().is_ok() {
        while let Some(req) = slot.take() {
            let started = Instant::now();
            let probe = state.probe(&req);
            let took = started.elapsed();
            if took > Duration::from_secs(1) {
                warn(format!(
                    "oyun modu: yoklama yavaş ({} ms)",
                    took.as_millis()
                ));
            }
            if slint::invoke_from_event_loop(move || apply(probe)).is_err() {
                return;
            }
            // Sonuç gönderildikten sonra: yeni izlenen süreç için tutamak açılır.
            state.open_tracked();
        }
    }
}

/// Tutulan süreç tutamağı (kapanınca bırakılır).
struct OwnedProcess(HANDLE);

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        // SAFETY: `OpenProcess` ile açılan, yalnız bu yapının sahip olduğu tutamak.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[derive(Default)]
struct DetectorThread {
    /// pid → (exe adı, üst süreç); Toolhelp anlık görüntüsü.
    names: HashMap<u32, (String, u32)>,
    /// pid → exe yolu (açılamadıysa `None`).
    paths: game::PathCache,
    /// Son yoklamadaki ön plan pid'i (değişince süreç listesi yenilenir: pid yeniden kullanımı).
    last_fg: Option<u32>,
    sticky: Sticky,
    /// İzlenen sürecin tutamağı (`SYNCHRONIZE`): pid ve tutamak.
    handle: Option<(u32, OwnedProcess)>,
    /// Tutamak açmayı denediğimiz son pid (başarısızsa her turda yeniden denenmez).
    opened_for: Option<u32>,
}

impl DetectorThread {
    fn probe(&mut self, req: &Request) -> Probe {
        let cfg = &req.cfg;
        // SAFETY: yalnız okuma yapan pencere sorgusu.
        let fg = unsafe { GetForegroundWindow() };
        let mut info = self.window_info(fg);
        if let Some(w) = info.as_mut()
            && game::needs_path(w, cfg)
            && let Some(pid) = window_pid(fg)
        {
            let exe = w.exe.clone().unwrap_or_default();
            w.path = if let Some(cached) = self.paths.get(pid, &exe) {
                cached
            } else {
                let path = process_path(pid);
                self.paths.put(pid, &exe, path.clone());
                path
            };
        }
        let quns = query_quns();
        let detail = game::classify_detail(info.as_ref(), quns, cfg, has_game_manifest);
        let fg_game = detail.as_ref().map(|(label, _)| label.clone());
        let foreground = detail.and_then(|(label, latch)| {
            let pid = window_pid(fg)?;
            let (exe, parent) = self.names.get(&pid).cloned().unwrap_or_default();
            Some(Foreground {
                id: ProcId {
                    pid,
                    exe,
                    parent,
                    created: None,
                },
                label,
                latch,
            })
        });
        let raw = {
            let names = &mut self.names;
            let handle = &mut self.handle;
            self.sticky.update(foreground, cfg, Instant::now(), |id| {
                process_alive(id, handle, names)
            })
        };
        // Kapanmış süreçlerin ya da pid'i devralan başka süreçlerin yolları atılır.
        self.paths.retain_known(&self.names);
        let tracked_pid = self.sticky.tracked().map(|t| t.id.pid);
        if self.handle.as_ref().map(|(p, _)| *p) != tracked_pid {
            self.handle = None;
        }
        if tracked_pid.is_none() {
            self.opened_for = None;
        }
        if std::env::var_os("FLOWY_GAME_LOG").is_some() {
            diag::log(
                "oyun modu",
                format!(
                    "ön plan: {} | sınıf: {} | QUNS {:?} | ön plan oyunu: {} | algılanan: {} | izlenen: {}",
                    info.as_ref().and_then(|w| w.exe.as_deref()).unwrap_or("-"),
                    info.as_ref().map_or("-", |w| w.class.as_str()),
                    quns,
                    fg_game.as_deref().unwrap_or("yok"),
                    raw.as_deref().unwrap_or("yok"),
                    self.sticky
                        .tracked()
                        .map_or("-".to_string(), |t| t.id.exe.clone()),
                ),
            );
        }
        Probe {
            seq: req.seq,
            raw,
            focused: info.as_ref().is_some_and(|w| w.own),
            could_go_fullscreen: info.as_ref().is_some_and(|w| w.could_go_fullscreen(cfg)),
            tracking: tracked_pid.is_some(),
        }
    }

    /// Yeni izlenen süreç için `SYNCHRONIZE` tutamağı açar; oluşturulma zamanını kaydeder.
    fn open_tracked(&mut self) {
        let Some(pid) = self.sticky.tracked().map(|t| t.id.pid) else {
            return;
        };
        if self.opened_for == Some(pid) {
            return;
        }
        self.opened_for = Some(pid);
        // SAFETY: yalnız bekleme ve sınırlı sorgu hakkıyla açılır; tutamak `OwnedProcess`e geçer.
        let h = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            )
            .or_else(|_| OpenProcess(PROCESS_SYNCHRONIZE, false, pid))
        };
        match h {
            Ok(h) => {
                let owned = OwnedProcess(h);
                let created = creation_time(owned.0);
                self.sticky.set_created(pid, created);
                self.handle = Some((pid, owned));
            }
            Err(_) => {
                // Korumalı süreç: anlık görüntüyle izlenir; mümkünse oluşturulma zamanı alınır.
                let created = query_creation_time(pid);
                self.sticky.set_created(pid, created);
            }
        }
    }

    /// pid için exe adı ve üst süreç; bilinmiyorsa anlık görüntü yenilenir.
    fn name_of(&mut self, pid: u32) -> Option<(String, u32)> {
        // Ön plan pid'i değiştiyse ya da bilinmiyorsa liste yenilenir: kapanmış bir oyunun pid'i
        // yeni bir sürece verilmişse eski ad ve yol (oyun klasörü) kalmaz.
        if self.last_fg != Some(pid) || !self.names.contains_key(&pid) {
            refresh_names(&mut self.names);
            self.paths.retain_known(&self.names);
            self.last_fg = Some(pid);
        }
        self.names.get(&pid).cloned()
    }

    fn window_info(&mut self, hwnd: HWND) -> Option<WindowInfo> {
        if hwnd.0.is_null() {
            return None;
        }
        let pid = window_pid(hwnd).unwrap_or(0);
        let own = pid == std::process::id();
        let exe = if own || pid == 0 {
            None
        } else {
            self.name_of(pid).map(|(n, _)| n)
        };
        // SAFETY: yalnız okuma yapan pencere sorguları; çıktılar yerel değişkenlere yazılır.
        unsafe {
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
            // Başlık yalnız Java süreçlerinde (Minecraft) okunur; kaydedilmez.
            let title = exe
                .as_deref()
                .filter(|e| {
                    let e = e.to_ascii_lowercase();
                    e == "javaw.exe" || e == "java.exe"
                })
                .map(|_| window_title(hwnd));
            Some(WindowInfo {
                own,
                shell,
                visible: IsWindowVisible(hwnd).as_bool(),
                minimized: IsIconic(hwnd).as_bool(),
                caption: style & WS_CAPTION.0 == WS_CAPTION.0,
                rect: rect(wr),
                monitor,
                exe,
                path: None,
                class,
                title,
            })
        }
    }
}

/// İzlenen süreç hâlâ çalışıyor ve aynı süreç mi.
fn process_alive(
    id: &ProcId,
    handle: &mut Option<(u32, OwnedProcess)>,
    names: &mut HashMap<u32, (String, u32)>,
) -> bool {
    let mut release = false;
    if let Some((pid, h)) = handle.as_ref()
        && *pid == id.pid
    {
        // Tutamak açıkken pid yeniden kullanılamaz: tek soru sürecin bitip bitmediği.
        // SAFETY: geçerli, sahip olunan tutamak; 0 ms bekleme.
        let code = unsafe { WaitForSingleObject(h.0, 0) }.0;
        // Yalnız `WAIT_TIMEOUT` "çalışıyor" demektir; `WAIT_FAILED` (tutamaktan erişim hakkı
        // silinmiş) belirsizdir ve aşağıdaki anlık görüntü karşılaştırmasına düşer.
        if let Some(alive) = game::wait_result_alive(code) {
            return alive;
        }
        // Tutamak işe yaramıyor (hakları silinmiş): bırakılır, böylece bitmiş süreç tutamakla
        // açık tutulmaz ve anlık görüntü karşılaştırması doğru sonuç verir. `opened_for`
        // korunduğu için aynı pid için yeniden açılmaz.
        release = true;
    }
    if release {
        *handle = None;
    }
    refresh_names(names);
    let Some((exe, parent)) = names.get(&id.pid).cloned() else {
        return false;
    };
    let created = id.created.and_then(|_| query_creation_time(id.pid));
    game::same_process(
        id,
        &ProcId {
            pid: id.pid,
            exe,
            parent,
            created,
        },
    )
}

/// Toolhelp anlık görüntüsüyle pid → (exe adı, üst süreç) haritasını yeniden kurar. Hiçbir
/// süreç açılmaz.
fn refresh_names(names: &mut HashMap<u32, (String, u32)>) {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    // SAFETY: anlık görüntü tutamağı her yolda kapatılır; yapı boyutu verilir.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return;
        }
        names.clear();
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            let len = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            names.insert(
                e.th32ProcessID,
                (
                    String::from_utf16_lossy(&e.szExeFile[..len]),
                    e.th32ParentProcessID,
                ),
            );
            ok = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
}

fn window_pid(hwnd: HWND) -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY: çıktı yerel değişkene yazılır.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

fn creation_time(h: HANDLE) -> Option<u64> {
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: geçerli tutamak; çıktılar yerel değişkenlere yazılır.
    unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) }.ok()?;
    Some((u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime))
}

fn query_creation_time(pid: u32) -> Option<u64> {
    // SAFETY: yalnız sorgu hakkıyla açılan tutamak hemen kapatılır.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let owned = OwnedProcess(h);
    creation_time(owned.0)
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

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: tampon yerel ve boyutu verilir. Başka süreçteki pencerede ileti gönderilmez,
    // pencerenin saklanan başlığı okunur.
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0)])
}

/// Sürecin exe yolu. Yükseltilmiş ya da korumalı süreçlerde açılamaz: `None`.
fn process_path(pid: u32) -> Option<String> {
    // SAFETY: yalnız sorgu hakkıyla açılan tutamak her yolda kapatılır; tampon yerel.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let owned = OwnedProcess(h);
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        QueryFullProcessImageNameW(
            owned.0,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Mağaza oyunları exe'nin yanında `MicrosoftGame.config` taşır (en iyi çaba; klasör
/// okunamıyorsa oyun sayılmaz).
fn has_game_manifest(dir: &Path) -> bool {
    dir.join("MicrosoftGame.config").is_file()
}
