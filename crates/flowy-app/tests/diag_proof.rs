//! Başsız kanıt: zorla oluşturulan bir panik çökme raporu yazar, duran kalp atışı donma raporu
//! (ve oturumun tek küçük dökümünü) yazar. Gerçek kullanıcı verisine dokunulmaz: her şey geçici
//! klasörde.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use flowy_app::diag;

fn files(dir: &Path, prefix: &str, ext: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy().to_string();
            n.starts_with(prefix) && n.ends_with(ext)
        })
        .collect();
    v.sort();
    v
}

fn wait_for(dir: &Path, prefix: &str, ext: &str, limit: Duration) -> Vec<PathBuf> {
    let start = Instant::now();
    loop {
        let v = files(dir, prefix, ext);
        if !v.is_empty() || start.elapsed() > limit {
            return v;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn forced_panic_writes_a_crash_report_and_stalled_heartbeat_writes_a_hang_report() {
    let tmp = tempfile::tempdir().unwrap();
    let crash_dir = tmp.path().join("crash");
    let hang_dir = tmp.path().join("hang");
    let dump_dir = tmp.path().join("dumps");
    std::fs::create_dir_all(&crash_dir).unwrap();
    std::fs::create_dir_all(&hang_dir).unwrap();
    std::fs::create_dir_all(&dump_dir).unwrap();
    let profile = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\Users\\deneme".into());
    diag::log(
        "uyarı",
        format!(
            "veritabanı açılamadı: {profile}\\AppData\\Roaming\\Flowy\\flowy.db token=gizli123"
        ),
    );
    diag::set_game_state("mod: auto | algılanan: VALORANT".into());
    diag::note_action("oyun modu: öncelik");

    // 1) Zorla panik (ayrı iş parçacığında): çökme raporu.
    diag::install_panic_hook(Some(crash_dir.clone()));
    let r = std::thread::Builder::new()
        .name("kanit-panik".into())
        .spawn(|| {
            let v: Vec<u8> = Vec::new();
            let i = v.len() + 3;
            v[i]
        })
        .unwrap()
        .join();
    assert!(r.is_err());
    let crashes = files(&crash_dir, "crash-", ".txt");
    assert_eq!(crashes.len(), 1, "{crashes:?}");
    let text = std::fs::read_to_string(&crashes[0]).unwrap();
    println!(
        "ÇÖKME RAPORU: {}\n{}",
        crashes[0].display(),
        &text[..text.len().min(1500)]
    );
    let report = diag::Report::parse(&text).unwrap();
    assert_eq!(report.kind, diag::Kind::Crash);
    assert_eq!(report.version, env!("CARGO_PKG_VERSION"));
    assert!(
        report.message.contains("index out of bounds"),
        "{}",
        report.message
    );
    assert!(report.message.contains("kanit-panik"));
    assert!(!report.backtrace.is_empty());
    // Sembol olmasa da çözülebilir: modül tabanı ve modül+uzaklık çerçeveleri gönderilen alanda.
    assert!(
        report.backtrace.contains("modül tabanı: 0x"),
        "{}",
        report.backtrace
    );
    assert!(report.backtrace.contains(".exe+0x"), "{}", report.backtrace);
    assert!(
        report
            .log_tail
            .contains("%USERPROFILE%\\AppData\\Roaming\\Flowy\\flowy.db")
    );
    assert!(!report.log_tail.contains("gizli123"));
    if profile.len() > 3 {
        assert!(!text.to_lowercase().contains(&profile.to_lowercase()));
    }

    // 2) Kalp atışı durur: donma raporu ve tek küçük döküm.
    diag::beat();
    assert!(diag::start_watchdog(diag::WatchdogConfig {
        dir: hang_dir.clone(),
        threshold: Duration::from_millis(400),
        poll: Duration::from_millis(100),
        dump_dir: Some(dump_dir.clone()),
    }));
    let hangs = wait_for(&hang_dir, "hang-", ".txt", Duration::from_secs(10));
    assert_eq!(hangs.len(), 1, "{hangs:?}");
    let text = std::fs::read_to_string(&hangs[0]).unwrap();
    println!(
        "DONMA RAPORU: {}\n{}",
        hangs[0].display(),
        &text[..text.len().min(1500)]
    );
    let report = diag::Report::parse(&text).unwrap();
    assert_eq!(report.kind, diag::Kind::Hang);
    assert!(report.message.contains("yanıt vermedi"));
    assert!(report.message.contains("algılanan: VALORANT"));
    assert!(
        report
            .message
            .contains("son arayüz eylemi: oyun modu: öncelik")
    );
    let dumps = wait_for(&dump_dir, "hang-", ".dmp", Duration::from_secs(10));
    assert_eq!(dumps.len(), 1, "{dumps:?}");
    let size = std::fs::metadata(&dumps[0]).unwrap().len();
    println!("KÜÇÜK DÖKÜM: {} ({size} bayt)", dumps[0].display());
    assert!(size > 0 && size <= diag::DUMP_MAX_BYTES);
    // Aynı duraklama için ikinci rapor yok.
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(files(&hang_dir, "hang-", ".txt").len(), 1);
    // Atış geri gelip yeniden durunca yeni rapor; döküm oturumda bir kez.
    // Pencere tutamağı yokken rapor için eşiğin üç katı duraklama gerekir (3 x 400 ms).
    diag::beat();
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(files(&hang_dir, "hang-", ".txt").len(), 2);
    assert_eq!(files(&dump_dir, "hang-", ".dmp").len(), 1);
    // Döküm rapor klasörüne hiç yazılmaz; gönderim kodu o klasörü görmez.
    assert!(files(&hang_dir, "hang-", ".dmp").is_empty());
    // Bekleyen raporlar sonraki açılışta sorulacaklar listesinde.
    assert_eq!(diag::pending_reports(&hang_dir).len(), 2);
    assert_eq!(diag::pending_reports(&crash_dir).len(), 1);
}
