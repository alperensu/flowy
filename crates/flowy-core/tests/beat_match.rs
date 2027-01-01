//! Vuruşa uyumlu geçiş: çekirdeğin motora söyledikleri.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use crossbeam_channel::Sender;
use flowy_audio::{BeatGrid, PlayerCommand, PlayerEvent};
use flowy_core::{AppCommand, Controller, ControllerHandle, QueueSource};
use flowy_store::{SongTrim, Store, StoredBeats};

struct Rig {
    handle: ControllerHandle,
    player: Sender<PlayerEvent>,
    sink: Arc<RecordingSink>,
    store: Store,
}

/// Songs "a" and "b" with a stored pulse at both ends.
fn rig() -> Rig {
    let store = Store::open_in_memory().unwrap();
    for id in ["a", "b"] {
        let beats = StoredBeats {
            head: Some((500.0, 100.0)),
            tail: Some((510.0, 200.0)),
        };
        store.beats_put("fake", id, 1, beats).unwrap();
    }
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let (handle, _events) = Controller::new_with_sink(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
    );
    handle.send(AppCommand::SetCrossfadeMs(4000));
    Rig {
        handle,
        player,
        sink,
        store,
    }
}

impl Rig {
    /// Plays "a" then `next` up to the preload of `next`.
    fn preload(&self, next: flowy_plugin_api::Track) {
        self.handle.send(AppCommand::PlayContext {
            tracks: vec![track("a"), next],
            start: 0,
            source: QueueSource::Search,
        });
        self.sink
            .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
        self.player
            .send(PlayerEvent::NearEnd { remaining_ms: 1 })
            .unwrap();
        self.sink
            .wait_for("preload", |c| matches!(c, PlayerCommand::Preload { .. }));
        std::thread::sleep(Duration::from_millis(300));
    }

    fn cues(&self) -> Vec<Option<(BeatGrid, BeatGrid)>> {
        self.sink
            .snapshot()
            .iter()
            .filter_map(|c| match c {
                PlayerCommand::SetBeatCue { cue, .. } => Some(*cue),
                _ => None,
            })
            .collect()
    }

    fn sent(&self, pick: impl Fn(&PlayerCommand) -> bool) -> bool {
        self.sink.snapshot().iter().any(pick)
    }
}

fn grid(period_ms: f64, anchor_ms: f64) -> BeatGrid {
    BeatGrid {
        period_ms,
        anchor_ms,
    }
}

#[test]
fn nothing_is_sent_while_the_setting_is_off() {
    let r = rig();
    r.preload(track("b"));
    assert!(r.cues().is_empty());
    assert!(!r.sent(|c| matches!(
        c,
        PlayerCommand::SetBeatMatch(_) | PlayerCommand::PreloadHint { .. }
    )));
}

#[test]
fn the_cue_carries_the_end_of_this_song_and_the_start_of_the_next() {
    let r = rig();
    r.handle.send(AppCommand::SetBeatMatch(true));
    r.preload(track("b"));
    assert_eq!(r.cues(), [Some((grid(510.0, 200.0), grid(500.0, 100.0)))]);
    // Turning it off takes the cue back.
    r.handle.send(AppCommand::SetBeatMatch(false));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r.cues().last(), Some(&None));
}

#[test]
fn turning_it_on_after_the_preload_still_keeps_an_album_gapless() {
    let album = |id: &str| {
        let mut t = track(id);
        t.album = Some(flowy_plugin_api::AlbumRef {
            id: "x".into(),
            name: "X".into(),
        });
        t
    };
    let r = rig();
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![album("a"), album("b")],
        start: 0,
        source: QueueSource::Search,
    });
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink
        .wait_for("preload", |c| matches!(c, PlayerCommand::Preload { .. }));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!r.sent(|c| matches!(c, PlayerCommand::PreloadHint { .. })));
    r.handle.send(AppCommand::SetBeatMatch(true));
    r.sink.wait_for("same album", |c| {
        matches!(
            c,
            PlayerCommand::PreloadHint {
                same_album: true,
                ..
            }
        )
    });
}

#[test]
fn no_cue_for_one_album_a_deep_trim_or_a_shared_session() {
    let album = |id: &str| {
        let mut t = track(id);
        t.album = Some(flowy_plugin_api::AlbumRef {
            id: "x".into(),
            name: "X".into(),
        });
        t
    };
    let r = rig();
    r.handle.send(AppCommand::SetBeatMatch(true));
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![album("a"), album("b")],
        start: 0,
        source: QueueSource::Search,
    });
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink.wait_for("same album", |c| {
        matches!(c, PlayerCommand::PreloadHint { .. })
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(r.cues().is_empty());

    let r = rig();
    let trim = SongTrim {
        start_ms: 30_000,
        end_ms: None,
    };
    r.store.set_song_trim("fake", "b", "", trim).unwrap();
    r.handle.send(AppCommand::SetBeatMatch(true));
    r.preload(track("b"));
    assert!(r.cues().is_empty());

    let r = rig();
    r.handle.send(AppCommand::SetBeatMatch(true));
    r.handle.send(AppCommand::SetHosting(true));
    r.preload(track("b"));
    assert!(r.cues().is_empty());
}
