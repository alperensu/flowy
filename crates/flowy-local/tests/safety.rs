mod common;

use std::path::Path;
use std::process::Command;

use common::*;
use flowy_local::{LocalError, open_under_root, validate_rel};

fn is_unsafe(r: Result<impl std::fmt::Debug, LocalError>) -> bool {
    matches!(r, Err(LocalError::UnsafePath(_)))
}

#[test]
fn traversal_and_stream_and_device_paths_are_rejected() {
    let e = env();
    put(&e.root, "a.wav", &wav_bytes());
    put(e.root.parent().unwrap(), "disarda.wav", &wav_bytes());
    assert!(open_under_root(&e.root, "a.wav").is_ok());
    for bad in [
        "../disarda.wav",
        "alt/../a.wav",
        "a.wav:gizli",
        "a.wav::$DATA",
        "C:/Windows/win.ini",
        "/a.wav",
        "CON",
        "nul.wav",
        "a.wav.",
    ] {
        assert!(is_unsafe(open_under_root(&e.root, bad)), "{bad}");
        assert!(validate_rel(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_directory_is_not_a_track() {
    let e = env();
    std::fs::create_dir_all(e.root.join("klasor.mp3")).unwrap();
    assert!(is_unsafe(open_under_root(&e.root, "klasor.mp3")));
}

#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let out = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[cfg(unix)]
fn junction(link: &Path, target: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn junctions_are_not_followed_by_open_or_scan() {
    let e = env();
    let outside = e.root.parent().unwrap().join("disarida");
    put(&outside, "gizli.wav", &wav_bytes());
    put(&e.root, "gercek/a.wav", &wav_bytes());
    junction(&e.root.join("kavsak"), &outside);

    // Direct open through the junction.
    assert!(is_unsafe(open_under_root(&e.root, "kavsak/gizli.wav")));

    // The scanner does not enter it.
    let root = e.lib.add_root(&e.root, None).unwrap();
    let opts = e.lib.scan_options();
    let r = e.lib.scan(&root.id, &opts, &mut |_| {}).unwrap();
    assert_eq!(r.files_seen, 1);
    assert_eq!(
        e.lib.store().local_tracks_page(None, 0, 10).unwrap().len(),
        1
    );

    // A directory swapped for a junction after indexing is refused at open time.
    let t = e
        .lib
        .store()
        .local_tracks_page(None, 0, 10)
        .unwrap()
        .remove(0);
    assert!(e.lib.open_track(&t.id).is_ok());
    std::fs::rename(e.root.join("gercek"), e.root.join("gercek_eski")).unwrap();
    junction(&e.root.join("gercek"), &outside);
    std::fs::copy(outside.join("gizli.wav"), outside.join("a.wav")).unwrap();
    assert!(is_unsafe(e.lib.open_track(&t.id)));
}

#[cfg(windows)]
#[test]
fn a_junction_as_the_root_input_resolves_and_is_stored_canonically() {
    let e = env();
    let outside = e.root.parent().unwrap().join("hedef");
    std::fs::create_dir_all(&outside).unwrap();
    let link = e.root.parent().unwrap().join("bag");
    junction(&link, &outside);
    let root = e.lib.add_root(&link, None).unwrap();
    assert!(!root.path.starts_with(r"\\?\"));
    assert!(root.path.to_lowercase().ends_with("hedef"));
}
