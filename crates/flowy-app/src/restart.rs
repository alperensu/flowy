//! Yeniden başlatma devri: eski süreç kapanırken yeni süreç `--yeniden-baslat <eski pid>` ile
//! açılır, eski sürecin bitmesini bekler, sonra tek örnek kilidini (yeniden denemeyle) alır.

use std::time::Duration;

/// Yeni sürece eski sürecin pid'ini veren komut satırı bayrağı.
pub const RESTART_FLAG: &str = "--yeniden-baslat";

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
        if a.as_ref() == RESTART_FLAG {
            return it.next().and_then(|v| v.as_ref().parse().ok());
        }
    }
    None
}

/// Var olan `--yeniden-baslat <pid>` çiftini atar ve bu sürecin pid'iyle yenisini ekler.
pub fn relaunch_args<I, S>(args: I, own_pid: u32) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        if a.as_ref() == RESTART_FLAG {
            it.next();
            continue;
        }
        out.push(a.as_ref().to_string());
    }
    out.push(RESTART_FLAG.to_string());
    out.push(own_pid.to_string());
    out
}

/// Yeni süreci çalıştırılabilir dosyanın klasörü çalışma klasörü olacak biçimde açar
/// (NSIS kurulumunda `%LOCALAPPDATA%\Flowy`).
pub fn spawn(exe: &std::path::Path, args: Vec<String>) -> std::io::Result<std::process::Child> {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    if let Some(dir) = exe.parent().filter(|d| !d.as_os_str().is_empty()) {
        cmd.current_dir(dir);
    }
    cmd.spawn()
}

/// Devrin sonucu: kilit alındı mı, eski süreç zamanında bitti mi.
#[derive(Debug, PartialEq, Eq)]
pub struct Handover {
    pub old_exited: bool,
    pub locked: bool,
}

/// Önce eski sürecin bitmesi beklenir (`wait_old` verilen süreyle bir kez çağrılır, bittiyse
/// `true`), sonra kilit `LOCK_WAIT` boyunca `LOCK_STEP` aralıkla denenir. Kilit alınamazsa da
/// süreç çıkmaz: çağıran pencereyi yine açar (sessiz çıkış yok).
pub fn handover(
    wait_old: impl FnOnce(Duration) -> bool,
    mut try_lock: impl FnMut() -> bool,
    mut sleep: impl FnMut(Duration),
) -> Handover {
    let old_exited = wait_old(OLD_EXIT_WAIT);
    let mut waited = Duration::ZERO;
    loop {
        if try_lock() {
            return Handover {
                old_exited,
                locked: true,
            };
        }
        if waited >= LOCK_WAIT {
            return Handover {
                old_exited,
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
        let a = relaunch_args(["--x", "--yeniden-baslat", "1", "--y"], 99);
        assert_eq!(a, ["--x", "--y", "--yeniden-baslat", "99"]);
        assert_eq!(parse_restart_pid(&a), Some(99));
        assert_eq!(
            relaunch_args(Vec::<String>::new(), 5),
            ["--yeniden-baslat", "5"]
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
    fn gives_up_after_the_lock_wait_without_exiting() {
        let mut tries = 0u32;
        let mut slept = Duration::ZERO;
        let r = handover(
            |_| false,
            || {
                tries += 1;
                false
            },
            |d| slept += d,
        );
        assert_eq!(
            r,
            Handover {
                old_exited: false,
                locked: false
            }
        );
        assert_eq!(slept, LOCK_WAIT);
        assert_eq!(tries, 51);
    }

    #[test]
    fn immediate_lock_never_sleeps() {
        let mut slept = false;
        let r = handover(|_| true, || true, |_| slept = true);
        assert!(r.locked && !slept);
    }
}
