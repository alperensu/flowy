use std::sync::atomic::{AtomicBool, Ordering};

use flowy_audio::pcm::decode_mono;

fn fixture_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

#[test]
fn decodes_a_local_file_to_mono_chunks() {
    let cancel = AtomicBool::new(false);
    let (mut frames, mut rate, mut last) = (0usize, 0u32, 0.0f32);
    let finished = decode_mono(&fixture_path("tone_44k.m4a"), &cancel, |s, r, p| {
        frames += s.len();
        rate = r;
        last = p;
        true
    })
    .unwrap();
    assert!(finished);
    assert_eq!(rate, 44_100);
    assert!(frames > 44_100, "{frames}");
    assert!(last > 0.9 && last <= 1.0, "{last}");
}

#[test]
fn stops_when_cancelled_or_declined() {
    let path = fixture_path("tone_long_40s.m4a");
    let cancel = AtomicBool::new(false);
    let mut n = 0;
    let finished = decode_mono(&path, &cancel, |_, _, _| {
        n += 1;
        n < 5
    })
    .unwrap();
    assert!(!finished);
    assert_eq!(n, 5);
    cancel.store(true, Ordering::Relaxed);
    assert!(!decode_mono(&path, &cancel, |_, _, _| true).unwrap());
}

#[test]
fn missing_file_is_an_error() {
    let cancel = AtomicBool::new(false);
    assert!(decode_mono(&fixture_path("yok.m4a"), &cancel, |_, _, _| true).is_err());
}
