//! Giriş penceresi sürecini ve açtığı tarayıcı süreçlerini tek bir Windows işine (Job Object)
//! bağlar. İşin tek tutamacı ana süreçtedir: tutamaç kapanınca (iş bitti, süreç takıldı ya da
//! ana süreç çöktü) içindeki bütün süreçler sonlanır.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::Child;

use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};

pub(super) struct Job(
    /// Yalnız kapanışı için tutulur.
    #[allow(dead_code)]
    OwnedHandle,
);

impl Job {
    /// `child`'ı yeni bir işe koyar. Yalnız bundan sonra açtığı süreçler işe girer: çocuk,
    /// süreç açmadan önce ana süreçten "başla" baytını beklemelidir.
    pub(super) fn contain(child: &Child) -> io::Result<Job> {
        let done = |ok: i32| {
            if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        };
        // SAFETY: adsız ve miras alınmayan bir iş açılır; güvenlik tanımı ve ad istenmez.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: tutamaç az önce açıldı ve başka sahibi yok.
        let job = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` bu bilgi sınıfının yapısıdır ve boyutu birlikte verilir.
        done(unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        })?;
        // SAFETY: iki tutamaç da bu çağrı boyunca açıktır.
        done(unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) })?;
        Ok(Job(job))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn closing_the_job_ends_the_grandchildren_too() {
        // Çocuk önce bir satır bekler, sonra uzun süren bir torun açar (giriş penceresinin
        // tarayıcıyı açması gibi). Torun aynı çıktı borusunu tutar.
        let mut child = Command::new("cmd")
            .args(["/d", "/c", "set /p basla= & ping -n 60 127.0.0.1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let job = Job::contain(&child).unwrap();
        child.stdin.take().unwrap().write_all(b"x\r\n").unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        // `ping`'in ilk satırları: torun çalışıyor.
        let mut line = Vec::new();
        while !line.windows(9).any(|w| w == b"127.0.0.1") {
            line.clear();
            assert!(
                out.read_until(b'\n', &mut line).unwrap() > 0,
                "torun açılmadı"
            );
        }
        drop(job);
        // Boru ancak torun da öldüyse kapanır.
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut rest = Vec::new();
            let _ = out.read_to_end(&mut rest);
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(10)).is_ok(),
            "torun iş kapanınca sonlanmadı"
        );
        let _ = child.wait();
    }
}
