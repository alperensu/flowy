//! Çökme ve donma raporlarını gönderme kararı ve gönderim (kullanıcı onayıyla).
//!
//! Ayar (`keys::CRASH_REPORTS`): Sor (varsayılan) / Her zaman / Asla. "Sor"da açılışta bir
//! iletişim kutusu çıkar; "Her zaman" raporları sormadan gönderir; "Asla" onları gönderilmedi
//! olarak işaretler. Küçük dökümler (`.dmp`) hiçbir zaman gönderilmez.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use flowy_import::ImportError;
use flowy_import::counter::{CrashPayload, send_crash_report};

use crate::diag::{self, Report};

/// Çökme raporu gönderme tercihi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CrashPref {
    #[default]
    Ask,
    Always,
    Never,
}

impl CrashPref {
    pub fn parse(s: &str) -> CrashPref {
        match s {
            "always" => CrashPref::Always,
            "never" => CrashPref::Never,
            _ => CrashPref::Ask,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CrashPref::Ask => "ask",
            CrashPref::Always => "always",
            CrashPref::Never => "never",
        }
    }

    /// Ayarlardaki çip sırası: 0 Sor, 1 Her zaman, 2 Asla.
    pub fn index(self) -> i32 {
        match self {
            CrashPref::Ask => 0,
            CrashPref::Always => 1,
            CrashPref::Never => 2,
        }
    }

    pub fn from_index(i: i32) -> CrashPref {
        match i {
            1 => CrashPref::Always,
            2 => CrashPref::Never,
            _ => CrashPref::Ask,
        }
    }
}

/// Bekleyen raporlar için ne yapılacağı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Nothing,
    Ask,
    Send,
    Skip,
}

pub fn decide(pref: CrashPref, pending: usize) -> Decision {
    if pending == 0 {
        return Decision::Nothing;
    }
    match pref {
        CrashPref::Ask => Decision::Ask,
        CrashPref::Always => Decision::Send,
        CrashPref::Never => Decision::Skip,
    }
}

/// Bir açılışta en çok bu kadar rapor gönderilir (sunucu bu uç için IP başına dakikada 3 istek
/// kabul eder); eskileri gönderilmedi sayılır.
pub const MAX_SEND_PER_START: usize = 3;

/// Raporları zamana göre sıralar ve (en yeni `MAX_SEND_PER_START`, geri kalanlar) olarak böler.
pub fn newest(mut paths: Vec<PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let stamp = |p: &PathBuf| {
        p.file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.split_once('-'))
            .map(|(_, rest)| rest.to_string())
            .unwrap_or_default()
    };
    paths.sort_by_key(stamp);
    let cut = paths.len().saturating_sub(MAX_SEND_PER_START);
    let keep = paths.split_off(cut);
    (keep, paths)
}

/// "Flowy geçen sefer çöktü/dondu" metnindeki fiil.
pub fn dialog_title(paths: &[PathBuf]) -> &'static str {
    let name = |p: &PathBuf| {
        p.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string()
    };
    let crash = paths.iter().any(|p| name(p).starts_with("crash-"));
    let hang = paths.iter().any(|p| name(p).starts_with("hang-"));
    match (crash, hang) {
        (true, true) => "Flowy geçen sefer çöktü/dondu. Raporu geliştiriciye gönderelim mi?",
        (false, true) => "Flowy geçen sefer dondu. Raporu geliştiriciye gönderelim mi?",
        _ => "Flowy geçen sefer çöktü. Raporu geliştiriciye gönderelim mi?",
    }
}

/// Raporları gönderilmedi olarak işaretler (bir daha sorulmaz).
pub fn skip(paths: &[PathBuf]) {
    for p in paths {
        let _ = diag::mark_report(p, false);
    }
}

/// Her `Asla` seçiminde artar: o ana kadar başlatılmış gönderimler bir sonraki rapordan önce
/// durur (tercih her istekten önce yeniden sınanır).
static SEND_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Bekleyen ve başlamamış gönderimleri iptal eder ("Asla" seçildi). Uçuştaki bir istek geri
/// alınamaz; sıradaki raporların hiçbiri gönderilmez, gönderilmedi olarak işaretlenir.
pub fn cancel_sends() {
    SEND_EPOCH.fetch_add(1, Ordering::AcqRel);
}

/// Gönderim döngüsü (saf mantık; ağ `send_one` ile gelir). Her rapordan önce `cancelled` sorulur:
/// iptal edilmişse kalan raporlar gönderilmedi sayılır. Okunamayan rapor ve sunucunun kalıcı
/// reddi (`Unsupported`/`Parse`) gönderilmedi olarak işaretlenir (her açılışta yeniden sorulmaz);
/// geçici hata raporu bekletir. Rapor alanları gönderim sınırında bir kez daha maskelenir.
/// Dönüş: (gönderilen, başarısız).
pub fn send_loop(
    paths: Vec<PathBuf>,
    cancelled: impl Fn() -> bool,
    mut send_one: impl FnMut(&Report) -> Result<(), ImportError>,
) -> (usize, usize) {
    let (mut sent, mut failed) = (0, 0);
    for path in paths {
        if cancelled() {
            let _ = diag::mark_report(&path, false);
            continue;
        }
        let Some(report) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| Report::parse(&t))
        else {
            let _ = diag::mark_report(&path, false);
            continue;
        };
        match send_one(&report.redacted()) {
            Ok(()) => {
                let _ = diag::mark_report(&path, true);
                sent += 1;
            }
            Err(ImportError::Unsupported(_) | ImportError::Parse(_)) => {
                let _ = diag::mark_report(&path, false);
                failed += 1;
            }
            Err(e) => {
                crate::warn(format!("çökme raporu gönderilemedi: {e}"));
                failed += 1;
            }
        }
    }
    (sent, failed)
}

/// Raporları arka planda gönderir; bitince `done(gönderilen, başarısız)`. Gönderilen rapor
/// işaretlenir, geçici hatayla başarısız olan bekler (sonraki açılışta yeniden sorulur ya da
/// gönderilir). `cancel_sends` çağrılırsa sıradaki raporlar gönderilmez.
pub fn send(paths: Vec<PathBuf>, done: impl FnOnce(usize, usize) + Send + 'static) -> bool {
    let epoch = SEND_EPOCH.load(Ordering::Acquire);
    std::thread::Builder::new()
        .name("flowy-rapor".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                done(0, paths.len());
                return;
            };
            let (sent, failed) = send_loop(
                paths,
                || SEND_EPOCH.load(Ordering::Acquire) != epoch,
                |report| {
                    let payload = CrashPayload {
                        version: &report.version,
                        os: &report.os,
                        kind: report.kind.wire(),
                        message: &report.message,
                        backtrace: &report.backtrace,
                        log_tail: &report.log_tail,
                    };
                    rt.block_on(send_crash_report(&payload))
                },
            );
            done(sent, failed);
        })
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pref_round_trip_and_decisions() {
        for p in [CrashPref::Ask, CrashPref::Always, CrashPref::Never] {
            assert_eq!(CrashPref::parse(p.as_str()), p);
            assert_eq!(CrashPref::from_index(p.index()), p);
        }
        assert_eq!(CrashPref::parse(""), CrashPref::Ask);
        assert_eq!(decide(CrashPref::Ask, 0), Decision::Nothing);
        assert_eq!(decide(CrashPref::Always, 0), Decision::Nothing);
        assert_eq!(decide(CrashPref::Ask, 2), Decision::Ask);
        assert_eq!(decide(CrashPref::Always, 1), Decision::Send);
        assert_eq!(decide(CrashPref::Never, 1), Decision::Skip);
    }

    #[test]
    fn only_the_newest_three_are_kept_for_sending() {
        let p = |n: &str| PathBuf::from(format!("C:/l/{n}"));
        let (keep, rest) = newest(vec![
            p("hang-20261212-000004-000.txt"),
            p("crash-20261212-000001-000.txt"),
            p("crash-20261212-000005-000.txt"),
            p("hang-20261212-000002-000.txt"),
            p("crash-20261212-000003-000.txt"),
        ]);
        assert_eq!(
            keep,
            vec![
                p("crash-20261212-000003-000.txt"),
                p("hang-20261212-000004-000.txt"),
                p("crash-20261212-000005-000.txt"),
            ]
        );
        assert_eq!(rest.len(), 2);
        let (keep, rest) = newest(vec![p("crash-1.txt")]);
        assert_eq!((keep.len(), rest.len()), (1, 0));
    }

    #[test]
    fn title_names_what_happened() {
        let p = |n: &str| PathBuf::from(format!("C:/l/{n}"));
        assert!(dialog_title(&[p("crash-1.txt")]).contains("çöktü."));
        assert!(dialog_title(&[p("hang-1.txt")]).contains("dondu."));
        assert!(dialog_title(&[p("crash-1.txt"), p("hang-2.txt")]).contains("çöktü/dondu"));
    }

    #[test]
    fn skip_marks_reports_so_they_are_not_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crash-20261212-000000-000.txt");
        std::fs::write(&path, "x").unwrap();
        assert_eq!(diag::pending_reports(dir.path()).len(), 1);
        skip(&[path]);
        assert!(diag::pending_reports(dir.path()).is_empty());
    }

    fn report_file(dir: &std::path::Path, name: &str, msg: &str) -> PathBuf {
        let path = dir.join(name);
        let r = Report {
            kind: diag::Kind::Crash,
            version: "0.2.3".into(),
            os: "Windows".into(),
            message: msg.into(),
            backtrace: String::new(),
            log_tail: String::new(),
        };
        std::fs::write(&path, r.to_text(&[])).unwrap();
        path
    }

    #[test]
    fn cancelling_stops_the_remaining_sends_and_marks_them_not_sent() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<PathBuf> = (1..=3)
            .map(|i| report_file(dir.path(), &format!("crash-2026121{i}-000000-000.txt"), "x"))
            .collect();
        let calls = std::cell::Cell::new(0);
        // "Asla" ilk istekten sonra seçilir: ikinci ve üçüncü rapor için istek başlamaz.
        let (sent, failed) = send_loop(
            paths,
            || calls.get() >= 1,
            |_| {
                calls.set(calls.get() + 1);
                Ok(())
            },
        );
        assert_eq!((sent, failed, calls.get()), (1, 0, 1));
        assert!(diag::pending_reports(dir.path()).is_empty());
    }

    #[test]
    fn permanent_rejection_is_marked_but_transient_failure_stays_pending() {
        let dir = tempfile::tempdir().unwrap();
        let a = report_file(dir.path(), "crash-20261211-000000-000.txt", "a");
        let b = report_file(dir.path(), "crash-20261212-000000-000.txt", "b");
        let (sent, failed) = send_loop(
            vec![a, b],
            || false,
            |r| {
                if r.message == "a" {
                    Err(ImportError::Unsupported("red".into()))
                } else {
                    Err(ImportError::Network("ağ".into()))
                }
            },
        );
        assert_eq!((sent, failed), (0, 2));
        let left = diag::pending_reports(dir.path());
        assert_eq!(left.len(), 1);
        assert!(left[0].to_string_lossy().contains("20261212"));
    }

    #[test]
    fn fields_are_redacted_again_at_the_send_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let p = report_file(
            dir.path(),
            "crash-20261212-000001-000.txt",
            r#"{\"access_token\":\"DUMMY_TOKEN\"} C:\Users\ahmet\x"#,
        );
        let seen = std::cell::RefCell::new(String::new());
        let _ = send_loop(
            vec![p],
            || false,
            |r| {
                *seen.borrow_mut() = r.message.clone();
                Ok(())
            },
        );
        let seen = seen.borrow();
        assert!(
            !seen.contains("DUMMY_TOKEN") && !seen.contains("ahmet"),
            "{seen}"
        );
    }
}
