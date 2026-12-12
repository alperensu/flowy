//! `eprintln!` çıktısı (her crate'ten) stderr yönlendirmesiyle günlüğe düşer ve maskelenir.

#[cfg(windows)]
#[test]
fn eprintln_lines_reach_the_log_ring_masked() {
    use std::io::Write;
    use std::time::{Duration, Instant};
    assert!(flowy_app::diag::capture_stderr());
    // Test çalıştırıcısı `eprintln!` çıktısını kendisi yakalar; uygulamadaki gibi doğrudan
    // sürecin stderr tutamağına yazılır (`eprintln!` de sonunda bunu yapar).
    std::io::stderr()
        .write_all("[deneme] stderr satırı token=gizli456\n".as_bytes())
        .unwrap();
    let start = Instant::now();
    loop {
        let tail = flowy_app::diag::tail();
        if let Some(line) = tail.iter().find(|l| l.contains("[deneme] stderr satırı")) {
            assert!(line.contains("[stderr]"), "{line}");
            assert!(!line.contains("gizli456"), "{line}");
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "{tail:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}
