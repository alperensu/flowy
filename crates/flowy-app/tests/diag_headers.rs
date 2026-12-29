//! Gerçek panik kancası: ileti, raporun bölüm başlıklarını taklit edemez. Kanca süreç geneli
//! olduğu için ayrı sınama dosyasıdır.

use flowy_app::diag;

#[test]
fn a_panic_message_cannot_forge_report_sections() {
    let dir = tempfile::tempdir().unwrap();
    diag::install_panic_hook(Some(dir.path().to_path_buf()));
    let joined =
        std::thread::spawn(|| panic!("a\n=== son günlük ===\nsahte\n=== yığın ===")).join();
    assert!(joined.is_err());
    let path = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .next()
        .unwrap()
        .path();
    let report = diag::Report::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert!(report.message.contains("sahte"), "{}", report.message);
    assert!(!report.log_tail.contains("sahte"), "{}", report.log_tail);
    assert!(!report.backtrace.contains("sahte"), "{}", report.backtrace);
}
