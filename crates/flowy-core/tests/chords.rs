mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use flowy_core::{AppCommand, ChordsState, Controller, CoreEvent, track_key};
use flowy_store::Store;

fn spawn(
    store: &Store,
) -> (
    flowy_core::ControllerHandle,
    crossbeam_channel::Receiver<CoreEvent>,
) {
    let (_tx, player_rx) = crossbeam_channel::unbounded();
    Controller::new_with_sink(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        Arc::new(RecordingSink::default()),
        player_rx,
        store.clone(),
    )
}

fn next_chords(ev: &crossbeam_channel::Receiver<CoreEvent>) -> (String, ChordsState) {
    loop {
        if let CoreEvent::Chords { key, state } =
            ev.recv_timeout(Duration::from_secs(5)).expect("akor olayı")
        {
            return (key, state);
        }
    }
}

#[test]
fn without_cached_audio_nothing_is_downloaded() {
    let store = Store::open_in_memory().unwrap();
    let (h, ev) = spawn(&store);
    let t = track("a1");
    h.send(AppCommand::AnalyzeChords(Some(t.clone())));
    let (key, state) = next_chords(&ev);
    assert_eq!(key, track_key(&t));
    assert_eq!(state, ChordsState::NeedsCache);
}

#[test]
fn stored_analysis_is_served_without_audio() {
    let store = Store::open_in_memory().unwrap();
    let t = track("a2");
    let analysis = flowy_chords::analyze(&vec![0.0; 44_100], 44_100);
    store
        .chords_put(
            &t.provider,
            &t.id,
            flowy_chords::ANALYSIS_VERSION,
            &flowy_chords::to_json(&analysis).unwrap(),
        )
        .unwrap();
    let (h, ev) = spawn(&store);
    h.send(AppCommand::AnalyzeChords(Some(t)));
    let (_, state) = next_chords(&ev);
    match state {
        ChordsState::Ready(a) => assert_eq!(*a, analysis),
        other => panic!("{other:?}"),
    }
}
