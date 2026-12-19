mod common;

use std::path::Path;
use std::process::Command;

use common::*;
use flowy_local::{LocalError, validate_rel};

fn is_unsafe<T: std::fmt::Debug>(r: Result<T, LocalError>) -> bool {
    matches!(r, Err(LocalError::UnsafePath(_)))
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

    assert!(validate_rel("kavsak/gizli.wav").is_ok());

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

#[test]
fn a_root_replaced_by_a_junction_is_not_scanned_or_opened() {
    let e = env();
    put(&e.root, "a.wav", &wav_bytes());
    let outside = e.root.parent().unwrap().join("baska");
    put(&outside, "gizli.wav", &wav_bytes());
    let root = e.lib.add_root(&e.root, None).unwrap();
    let opts = e.lib.scan_options();
    e.lib.scan(&root.id, &opts, &mut |_| {}).unwrap();
    let t = e
        .lib
        .store()
        .local_tracks_page(None, 0, 10)
        .unwrap()
        .remove(0);

    let parked = e.root.parent().unwrap().join("park");
    std::fs::rename(&e.root, &parked).unwrap();
    junction(&e.root, &outside);
    assert!(e.lib.scan(&root.id, &opts, &mut |_| {}).is_err());
    assert!(e.lib.open_track(&t.id).is_err());
    assert_eq!(
        e.lib.store().local_tracks_page(None, 0, 10).unwrap().len(),
        1
    );
}

#[test]
fn a_replaced_folder_with_another_identity_is_refused() {
    let e = env();
    put(&e.root, "a.wav", &wav_bytes());
    let root = e.lib.add_root(&e.root, None).unwrap();
    let opts = e.lib.scan_options();
    e.lib.scan(&root.id, &opts, &mut |_| {}).unwrap();
    let t = e
        .lib
        .store()
        .local_tracks_page(None, 0, 10)
        .unwrap()
        .remove(0);
    // Keep the old folder alive so the new one cannot reuse its file id.
    let parked = e.root.parent().unwrap().join("park");
    std::fs::rename(&e.root, &parked).unwrap();
    std::fs::create_dir_all(&e.root).unwrap();
    put(&e.root, "a.wav", &wav_bytes());
    assert!(e.lib.scan(&root.id, &opts, &mut |_| {}).is_err());
    assert!(e.lib.open_track(&t.id).is_err());
}
