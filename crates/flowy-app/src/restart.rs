//! Yeniden başlatma devri: eski süreç kapanırken yeni süreç `--yeniden-baslat <eski pid>` ile
//! açılır, eski sürecin bitmesini bekler, sonra tek örnek kilidini (yeniden denemeyle) alır.

use std::time::Duration;

/// Yeni sürece eski sürecin pid'ini veren komut satırı bayrağı.
pub const RESTART_FLAG: &str = "--yeniden-baslat";

/// Çalma, yeniden başlatma sırasında sürüyorduysa yeni süreç kuyruğu geri yükleyince çalmaya devam eder.
pub const RESUME_FLAG: &str = "--devam-et";

static RESTARTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Bu süreç yeniden başlatma için kapanıyor: kapanış kuyruk kaydı, geri yükleme ayarı kapalı olsa
/// da kaydı silmez.
pub fn set_restarting(on: bool) {
    RESTARTING.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_restarting() -> bool {
    RESTARTING.load(std::sync::atomic::Ordering::Relaxed)
}

/// Eski sürecin bitmesi için en fazla beklenen süre.
pub const OLD_EXIT_WAIT: Duration = Duration::from_secs(10);
/// Eski süreç bittikten sonra tek örnek kilidi için en fazla beklenen süre.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);
/// Kilit denemeleri arasındaki bekleme.
pub const LOCK_STEP: Duration = Duration::from_millis(100);

/// `--yeniden-baslat <pid>` varsa eski pid. Değer yoksa ya da sayı değilse bayrak yok sayılır.
pub fn parse_restart_pid<I, S>(args: I) -> Option<u32>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        #[cfg(target_os = "linux")]
        if a.as_ref() == "--open" {
            it.next();
            continue;
        }
        if a.as_ref() == RESTART_FLAG {
            return it.next().and_then(|v| v.as_ref().parse().ok());
        }
    }
    None
}

/// Var olan `--yeniden-baslat <pid>` çiftini (ve `--devam-et`i) atar; bu sürecin pid'iyle yenisini,
/// çalıyorsa `--devam-et`i ekler.
pub fn relaunch_args<I, S>(args: I, own_pid: u32, resume: bool) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        #[cfg(target_os = "linux")]
        if a.as_ref() == "--open" {
            it.next();
            continue;
        }
        #[cfg(target_os = "linux")]
        if !a.as_ref().starts_with('-') && !a.as_ref().chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if a.as_ref() == RESTART_FLAG {
            it.next();
            continue;
        }
        if a.as_ref() == RESUME_FLAG {
            continue;
        }
        // Protokol bağlantısı yeniden başlatmada taşınmaz: yeni süreç aynı sayfayı yeniden açmaz.
        if a.as_ref()
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case("flowy:"))
        {
            continue;
        }
        out.push(a.as_ref().to_string());
    }
    out.push(RESTART_FLAG.to_string());
    out.push(own_pid.to_string());
    if resume {
        out.push(RESUME_FLAG.to_string());
    }
    out
}

/// Açılışta son kuyruğun geri yüklenip yüklenmeyeceği ve çalmaya devam edilip edilmeyeceği.
#[derive(Debug, PartialEq, Eq)]
pub struct RestorePlan {
    pub restore: bool,
    pub resume: bool,
}

/// Yeniden başlatılan süreç, "açılışta son kuyruğu geri yükle" kapalı olsa bile kuyruğu, parçayı
/// ve konumu geri yükler; çalıyorsa devam eder. Normal açılış yalnız ayara bakar ve duraklatılmış
/// yükler.
pub fn restore_plan(restore_pref: bool, restarted: bool, resume_flag: bool) -> RestorePlan {
    RestorePlan {
        restore: restore_pref || restarted,
        resume: restarted && resume_flag,
    }
}

/// Bir ayar değişikliğinin nasıl uygulanacağı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Apply {
    /// Çalışan pencerede hemen.
    Live,
    /// Süreç yeniden başlayınca (otomatik yeniden başlatma).
    Restart,
}

/// Ayar anahtarına göre uygulama biçimi. Çizim arka ucu (hafif mod, OpenGL) pencere
/// oluşturulurken seçilir; diğer her şey canlı uygulanır.
pub fn apply_mode(key: &str) -> Apply {
    match key {
        "ui.light_mode" | "ui.gl_failed" => Apply::Restart,
        _ => Apply::Live,
    }
}

/// Ardışık düğme basışları tek yeniden başlatmaya iner.
pub const RESTART_DEBOUNCE: Duration = Duration::from_millis(600);

/// Yeniden başlatma gerektiren ayarın açılıştaki ve şimdiki etkin değeri (hafif mod ya da OpenGL
/// geri düşüşü = yazılım çizimi). Değer eski haline dönerse yeniden başlatma hiç yapılmaz.
#[derive(Debug)]
pub struct RestartGate {
    original: bool,
    current: bool,
    changed_at: Option<Duration>,
}

impl RestartGate {
    pub fn new(effective_software: bool) -> RestartGate {
        RestartGate {
            original: effective_software,
            current: effective_software,
            changed_at: None,
        }
    }

    /// Yeni etkin değer (`now`: ttutarlı bir saatten geçen süre).
    pub fn change(&mut self, effective_software: bool, now: Duration) {
        self.current = effective_software;
        self.changed_at = (self.current != self.original).then_some(now);
    }

    /// Son değişiklikten beri `RESTART_DEBOUNCE` geçtiyse ve değer hâlâ farklıysa `true`.
    pub fn due(&self, now: Duration) -> bool {
        self.current != self.original
            && self
                .changed_at
                .is_some_and(|t| now.saturating_sub(t) >= RESTART_DEBOUNCE)
    }

    pub fn pending(&self) -> bool {
        self.current != self.original
    }
}

/// Yeni süreci çalıştırılabilir dosyanın klasörü çalışma klasörü olacak biçimde açar
/// (NSIS kurulumunda `%LOCALAPPDATA%\Flowy`).
pub fn spawn(exe: &std::path::Path, args: Vec<String>) -> std::io::Result<std::process::Child> {
    #[cfg(target_os = "linux")]
    let appimage = std::env::var_os("APPIMAGE")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute());
    #[cfg(target_os = "linux")]
    let exe = appimage.as_deref().unwrap_or(exe);
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    if let Some(dir) = exe.parent().filter(|d| !d.as_os_str().is_empty()) {
        cmd.current_dir(dir);
    }
    // Oyun modu bu süreci BELOW_NORMAL yapmış olabilir; Windows çocuğa sınıfı miras bırakır.
    // Yeni süreç kendi önceliğini "önceki" diye kaydedip düşük kalmasın: açıkça normal başlar.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(NORMAL_PRIORITY_CLASS);
    }
    cmd.spawn()
}

/// Windows `NORMAL_PRIORITY_CLASS` süreç oluşturma bayrağı.
#[cfg(windows)]
pub const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;

/// Devrin sonucu: kilit alındı mı, eski süreç zamanında bitti mi.
#[derive(Debug, PartialEq, Eq)]
pub struct Handover {
    pub old_exited: bool,
    pub locked: bool,
}

/// Önce eski sürecin bitmesi beklenir (`wait_old` verilen süreyle bir kez çağrılır, bittiyse
/// `true`), sonra kilit `LOCK_WAIT` boyunca `LOCK_STEP` aralıkla denenir.
/// Eski süreç kapanmazsa veya kilit alınamazsa devir başarısızdır.
pub fn handover(
    wait_old: impl FnOnce(Duration) -> bool,
    mut try_lock: impl FnMut() -> bool,
    mut sleep: impl FnMut(Duration),
) -> Handover {
    if !wait_old(OLD_EXIT_WAIT) {
        return Handover {
            old_exited: false,
            locked: false,
        };
    }
    let mut waited = Duration::ZERO;
    loop {
        if try_lock() {
            return Handover {
                old_exited: true,
                locked: true,
            };
        }
        if waited >= LOCK_WAIT {
            return Handover {
                old_exited: true,
                locked: false,
            };
        }
        sleep(LOCK_STEP);
        waited += LOCK_STEP;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Düşük öncelikli süreçten yeniden başlatılan çocuk normal öncelikle açılır.
    #[cfg(windows)]
    #[test]
    fn restart_child_does_not_inherit_below_normal_priority() {
        use windows::Win32::System::Threading::{
            BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass, OpenProcess,
            PROCESS_QUERY_LIMITED_INFORMATION, SetPriorityClass,
        };
        let ping = std::path::Path::new(r"C:\Windows\System32\PING.EXE");
        if !ping.exists() {
            return;
        }
        /// Test süreci önceliğini (assert paniklese bile) geri yükler.
        struct Restore(u32);
        impl Drop for Restore {
            fn drop(&mut self) {
                // SAFETY: kendi süreç tutamağı (sahte tutamak).
                unsafe {
                    let _ = SetPriorityClass(
                        GetCurrentProcess(),
                        windows::Win32::System::Threading::PROCESS_CREATION_FLAGS(self.0),
                    );
                }
            }
        }
        // SAFETY: kendi süreç tutamağı (sahte tutamak) ve çocuğun sorgu tutamağı.
        let (before, child_class) = unsafe {
            let me = GetCurrentProcess();
            let before = GetPriorityClass(me);
            let _restore = Restore(before);
            SetPriorityClass(me, BELOW_NORMAL_PRIORITY_CLASS).unwrap();
            let mut child = spawn(ping, vec!["-n".into(), "4".into(), "127.0.0.1".into()]).unwrap();
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, child.id()).unwrap();
            let class = GetPriorityClass(handle);
            let _ = windows::Win32::Foundation::CloseHandle(handle);
            let _ = child.kill();
            let _ = child.wait();
            SetPriorityClass(
                me,
                windows::Win32::System::Threading::PROCESS_CREATION_FLAGS(before),
            )
            .unwrap();
            (before, class)
        };
        assert_ne!(before, 0);
        assert_eq!(child_class, 0x20, "çocuk NORMAL_PRIORITY_CLASS olmalı");
    }

    #[test]
    fn parses_the_flag_and_pid() {
        assert_eq!(parse_restart_pid(["--yeniden-baslat", "4242"]), Some(4242));
        assert_eq!(
            parse_restart_pid(["--demo-play", "x", "--yeniden-baslat", "7"]),
            Some(7)
        );
        assert_eq!(parse_restart_pid(["--yeniden-baslat"]), None);
        assert_eq!(parse_restart_pid(["--yeniden-baslat", "abc"]), None);
        assert_eq!(parse_restart_pid(["--software-fallback"]), None);
        assert_eq!(parse_restart_pid(Vec::<String>::new()), None);
    }

    #[test]
    fn relaunch_args_replace_the_old_pair() {
        let a = relaunch_args(
            ["--x", "--yeniden-baslat", "1", "--devam-et", "--y"],
            99,
            false,
        );
        assert_eq!(a, ["--x", "--y", "--yeniden-baslat", "99"]);
        // Bağlantıyla açılan süreç yeniden başlatılırken bağlantı düşer, bayraklar kalır.
        let a = relaunch_args(
            ["flowy://sarki/dQw4w9WgXcQ", "--software-fallback"],
            99,
            false,
        );
        assert_eq!(a, ["--software-fallback", "--yeniden-baslat", "99"]);
        assert_eq!(parse_restart_pid(&a), Some(99));
        assert_eq!(
            relaunch_args(Vec::<String>::new(), 5, true),
            ["--yeniden-baslat", "5", "--devam-et"]
        );
    }

    #[test]
    fn waits_for_old_process_then_takes_the_lock_after_retries() {
        let log = std::cell::RefCell::new(Vec::new());
        let mut tries = 0;
        let r = handover(
            |t| {
                log.borrow_mut().push(format!("wait {}", t.as_secs()));
                true
            },
            || {
                tries += 1;
                log.borrow_mut().push(format!("lock {tries}"));
                tries == 3
            },
            |_| log.borrow_mut().push("sleep".into()),
        );
        assert_eq!(
            r,
            Handover {
                old_exited: true,
                locked: true
            }
        );
        // Kilit, eski süreç beklendikten sonra denenir.
        assert_eq!(log.borrow()[0], "wait 10");
        assert_eq!(log.borrow()[1], "lock 1");
        assert_eq!(tries, 3);
    }

    #[test]
    fn handover_fails_when_another_process_keeps_the_lock() {
        let mut tries = 0u32;
        let mut slept = Duration::ZERO;
        let r = handover(
            |_| true,
            || {
                tries += 1;
                false
            },
            |d| slept += d,
        );
        assert_eq!(
            r,
            Handover {
                old_exited: true,
                locked: false
            }
        );
        assert_eq!(slept, LOCK_WAIT);
        assert_eq!(tries, 51);
    }

    #[test]
    fn handover_fails_before_trying_the_lock_if_the_old_process_is_still_running() {
        let r = handover(
            |_| false,
            || panic!("eski süreç kapanmadan kilit denenmemeli"),
            |_| panic!("eski süreç kapanmadığında tekrar beklenmemeli"),
        );
        assert!(!r.old_exited && !r.locked);
    }

    #[test]
    fn immediate_lock_never_sleeps() {
        let mut slept = false;
        let r = handover(|_| true, || true, |_| slept = true);
        assert!(r.locked && !slept);
    }

    #[test]
    fn only_the_renderer_needs_a_restart() {
        assert_eq!(apply_mode("ui.light_mode"), Apply::Restart);
        assert_eq!(apply_mode("ui.gl_failed"), Apply::Restart);
        for live in [
            "ui.backdrop",
            "appearance.titlebar",
            "cache.images",
            "ui.transparency",
            "player.preload",
            "motion.level",
        ] {
            assert_eq!(apply_mode(live), Apply::Live, "{live}");
        }
    }

    #[test]
    fn restart_restores_the_queue_and_resumes_only_when_it_was_playing() {
        // Normal launch: only the setting decides, never auto-plays.
        assert_eq!(
            restore_plan(true, false, true),
            RestorePlan {
                restore: true,
                resume: false
            }
        );
        assert!(!restore_plan(false, false, false).restore);
        // Restarted: restores even with the setting off; resumes only with the flag.
        assert_eq!(
            restore_plan(false, true, true),
            RestorePlan {
                restore: true,
                resume: true
            }
        );
        assert!(!restore_plan(true, true, false).resume);
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn gate_waits_out_the_debounce_after_the_last_change() {
        let mut g = RestartGate::new(false);
        assert!(!g.due(ms(10_000)));
        g.change(true, ms(1000));
        assert!(g.pending());
        assert!(!g.due(ms(1599)));
        assert!(g.due(ms(1600)));
        // A second flip inside the window restarts the wait.
        let mut g = RestartGate::new(false);
        g.change(true, ms(0));
        g.change(false, ms(300));
        g.change(true, ms(500));
        assert!(!g.due(ms(1000)));
        assert!(g.due(ms(1100)));
    }

    #[test]
    fn gate_does_not_restart_when_the_setting_is_back_to_its_original_value() {
        let mut g = RestartGate::new(false);
        g.change(true, ms(0));
        g.change(false, ms(200));
        assert!(!g.pending());
        assert!(!g.due(ms(60_000)));
        // Starting in software mode, switching to GL and back is a no-op as well.
        let mut g = RestartGate::new(true);
        g.change(false, ms(0));
        g.change(true, ms(100));
        assert!(!g.due(ms(60_000)));
    }
}
