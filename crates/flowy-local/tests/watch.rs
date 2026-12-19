#![cfg(feature = "watch")]
mod common;

use std::sync::mpsc;
use std::time::Duration;

use common::*;
use flowy_local::watch_root;

#[test]
fn a_new_file_triggers_one_debounced_callback() {
    let e = env();
    let (tx, rx) = mpsc::channel();
    let _w = watch_root(&e.root, Duration::from_millis(300), move || {
        let _ = tx.send(());
    })
    .unwrap();
    put(&e.root, "yeni.wav", &wav_bytes());
    put(&e.root, "yeni2.wav", &wav_bytes());
    rx.recv_timeout(Duration::from_secs(15)).expect("callback");
    // The burst produced a single callback.
    assert!(rx.recv_timeout(Duration::from_secs(1)).is_err());
}
