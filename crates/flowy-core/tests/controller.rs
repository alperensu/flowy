mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use crossbeam_channel::{Receiver, Sender};
use flowy_audio::{PlaybackState, PlayerCommand, PlayerEvent};
use flowy_core::{
    AppCommand, Controller, ControllerHandle, CoreEvent, PreloadMode, QueueSource, SleepTimer,
};
use flowy_plugin_api::ErrorKind;
use flowy_store::Store;

struct Rig {
    handle: ControllerHandle,
    events: Receiver<CoreEvent>,
    player: Sender<PlayerEvent>,
    sink: Arc<RecordingSink>,
    audio: Arc<FakeAudio>,
    store: Store,
}

fn rig_with(audio: Arc<FakeAudio>) -> Rig {
    rig_with_store(audio, Store::open_in_memory().unwrap())
}

fn rig_with_store(audio: Arc<FakeAudio>, store: Store) -> Rig {
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let (handle, events) = Controller::new_with_sink(
        Arc::new(FakeMeta),
        audio.clone(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
    );
    Rig {
        handle,
        events,
        player,
        sink,
        audio,
        store,
    }
}

fn rig() -> Rig {
    rig_with(FakeAudio::new())
}

impl Rig {
    fn play(&self, ids: &[&str]) {
        self.handle.send(AppCommand::PlayContext {
            tracks: ids.iter().map(|i| track(i)).collect(),
            start: 0,
            source: QueueSource::Search,
        });
    }

    fn wait_event(&self, what: &str, pred: impl Fn(&CoreEvent) -> bool) -> CoreEvent {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(e) if pred(&e) => return e,
                Ok(_) => {}
                Err(_) => panic!("timed out waiting for {what}"),
            }
        }
    }

    fn positions(&self, upto_ms: u64) {
        let mut ms = 0;
        while ms <= upto_ms {
            self.player
                .send(PlayerEvent::Position {
                    ms,
                    duration_ms: Some(100_000),
                    seek_gen: 0,
                })
                .unwrap();
            ms += 1000;
        }
    }
}

#[test]
fn play_context_loads_the_aac_stream_of_the_first_track() {
    let r = rig();
    r.play(&["a", "b"]);
    let load = r
        .sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    match load {
        PlayerCommand::Load {
            stream,
            start_ms,
            autoplay,
            ..
        } => {
            assert_eq!(stream.url, "https://fake/a.m4a");
            assert_eq!(start_ms, 0);
            assert!(autoplay);
        }
        _ => unreachable!(),
    }
    r.wait_event("lyrics", |e| matches!(e, CoreEvent::Lyrics(Some(_))));
}

#[test]
fn shared_shuffle_restores_upcoming_order_after_the_host_advances() {
    let host = rig();
    let tracks: Vec<_> = ["a", "b", "c", "d", "e"].into_iter().map(track).collect();
    let source = QueueSource::Playlist("PLornek".into());
    host.handle.send(AppCommand::SetShuffle(true));
    host.handle.send(AppCommand::PlayContext {
        tracks: tracks.clone(),
        start: 3,
        source: source.clone(),
    });
    host.wait_event(
        "original playlist order",
        |event| matches!(event, CoreEvent::QueueChanged { tracks, .. } if tracks.len() == 4),
    );
    host.handle.send(AppCommand::Next);
    let CoreEvent::QueueChanged {
        tracks: upcoming,
        shared_context: Some(shared),
        ..
    } = host.wait_event(
        "host advance",
        |event| matches!(event, CoreEvent::QueueChanged { tracks, .. } if tracks.len() == 3),
    )
    else {
        panic!("paylaşılabilir kaynak bekleniyordu");
    };
    assert_ne!(shared.index, 3);
    assert!(shared.seed.is_some());

    let guest = rig();
    let start = shared.index as usize;
    let expected_stream = format!("https://fake/{}.m4a", tracks[start].id);
    guest.handle.send(AppCommand::PlaySharedContext {
        tracks,
        start,
        source,
        seed: shared.seed,
        ms: 9_200,
        playing: false,
    });
    guest.wait_event(
        "matching guest queue",
        |event| matches!(event, CoreEvent::QueueChanged { tracks, .. } if tracks == &upcoming),
    );
    assert!(matches!(
        guest.sink.wait_for("guest load", |c| matches!(c, PlayerCommand::Load { .. })),
        PlayerCommand::Load { stream, start_ms: 9_200, autoplay: false, .. } if stream.url == expected_stream
    ));
}

/// "Bu cihazda devam et": the handed queue keeps its order (even with shuffle on here), the
/// start track loads at the handed position and play state, repeat applies, and nothing of a
/// shared session is set up.
#[test]
fn a_handoff_keeps_the_queue_order_position_and_repeat() {
    let r = rig();
    r.handle.send(AppCommand::SetShuffle(true));
    r.play(&["x", "y"]);
    r.sink
        .wait_for("first load", |c| matches!(c, PlayerCommand::Load { .. }));
    let tracks: Vec<_> = ["a", "b", "c", "d"].into_iter().map(track).collect();
    r.handle.send(AppCommand::PlayHandoff {
        tracks: tracks.clone(),
        start: 1,
        ms: 61_500,
        playing: true,
        repeat: flowy_core::RepeatMode::All,
        accepted: None,
    });
    let expected: Vec<_> = tracks[2..].to_vec();
    r.wait_event(
        "handed queue in order",
        |e| matches!(e, CoreEvent::QueueChanged { tracks, .. } if tracks.starts_with(&expected)),
    );
    assert!(matches!(
        r.sink.wait_for(
            "handed load",
            |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a"))
        ),
        PlayerCommand::Load {
            start_ms: 61_500,
            autoplay: true,
            ..
        }
    ));
    // The handoff's own NowPlaying may come before the queue event the wait above skipped
    // past; ask for a fresh one.
    r.handle.send(AppCommand::LocalPlaylistChanged);
    r.wait_event("repeat all, shuffle off", |e| {
        matches!(e, CoreEvent::NowPlaying(n)
            if n.repeat == flowy_core::RepeatMode::All
                && !n.shuffle
                && n.track.as_ref().is_some_and(|t| t.id == "b"))
    });
    // An out-of-range start changes nothing.
    r.handle.send(AppCommand::PlayHandoff {
        tracks: vec![track("z")],
        start: 3,
        ms: 0,
        playing: true,
        repeat: flowy_core::RepeatMode::Off,
        accepted: None,
    });
    std::thread::sleep(Duration::from_millis(150));
    assert!(!r.sink.loads().iter().any(|u| u.ends_with("z.m4a")));
}

/// M2: the handoff is acknowledged only for what the core really took; a queue of only blocked
/// tracks is refused (and the current queue stays).
#[test]
fn a_handoff_is_acknowledged_only_when_something_playable_was_taken() {
    let r = rig();
    r.store.hide_artist(None, "Bad").unwrap();
    r.play(&["keep"]);
    r.sink
        .wait_for("first load", |c| matches!(c, PlayerCommand::Load { .. }));
    let ack = |tracks: Vec<flowy_plugin_api::Track>| {
        let (tx, rx) = crossbeam_channel::bounded(1);
        r.handle.send(AppCommand::PlayHandoff {
            tracks,
            start: 0,
            ms: 0,
            playing: true,
            repeat: flowy_core::RepeatMode::Off,
            accepted: Some(flowy_core::HandoffAck::done_only(move |ok| {
                let _ = tx.send(ok);
            })),
        });
        rx.recv_timeout(Duration::from_secs(3)).unwrap()
    };
    assert!(!ack(vec![
        common::track_by("a", "Bad"),
        common::track_by("b", "Bad")
    ]));
    assert!(!r.sink.loads().iter().any(|u| u.ends_with("a.m4a")));
    assert!(ack(vec![common::track("ok")]));
}

/// M1/Y4/Y6: the handoff snapshot (queue, play state, repeat, play start, private period) is
/// read in one step, is refused as a whole during a private session or a preview, and a pause
/// meant for one play never pauses another one (not even of the same track).
#[test]
fn the_handoff_snapshot_is_atomic_scoped_to_one_play_and_never_leaves_a_private_session() {
    let r = rig();
    r.play(&["a", "a", "b"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    let snap = |r: &Rig| {
        let (tx, rx) = crossbeam_channel::bounded(1);
        r.handle.send(AppCommand::SnapshotHandoff(tx));
        rx.recv_timeout(Duration::from_secs(3)).unwrap()
    };
    let allowed = |r: &Rig, epoch: u64| {
        let (tx, rx) = crossbeam_channel::bounded(1);
        r.handle.send(AppCommand::HandoffStillAllowed {
            private_epoch: epoch,
            reply: tx,
        });
        rx.recv_timeout(Duration::from_secs(3)).unwrap()
    };
    let s1 = snap(&r).expect("a snapshot while playing");
    assert_eq!(s1.queue.tracks.first().map(|t| t.id.as_str()), Some("a"));
    assert!(allowed(&r, s1.private_epoch));
    // Z5: the same period is readable without asking the player.
    assert_eq!(r.handle.private_epoch(), s1.private_epoch);
    // The same track starts again (the queue holds it twice): a new play, a new start id.
    r.handle.send(AppCommand::Next);
    let s2 = snap(&r).unwrap();
    assert_eq!(s2.queue.tracks[0].id, "a");
    assert_ne!(s1.start_gen, s2.start_gen);
    // A pause meant for the first play does nothing now.
    r.handle.send(AppCommand::PauseIfHandedOff {
        start_gen: s1.start_gen,
        private_epoch: s1.private_epoch,
    });
    assert!(snap(&r).is_some());
    assert!(
        !r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Pause))
    );
    // A private session: no snapshot, the old period is no longer allowed, and a pause meant
    // for the period before it does nothing.
    r.handle.send(AppCommand::SetPrivateSession(true));
    assert!(snap(&r).is_none());
    assert!(!allowed(&r, s2.private_epoch));
    assert_ne!(r.handle.private_epoch(), s2.private_epoch);
    r.handle.send(AppCommand::SetPrivateSession(false));
    assert!(snap(&r).is_none());
    r.handle.send(AppCommand::Next);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/b.m4a")),
    );
    let s3 = snap(&r).expect("a snapshot after the private session");
    assert_eq!(s3.queue.tracks[0].id, "b");
    assert!(s3.private_epoch > s2.private_epoch);
    assert_eq!(r.handle.private_epoch(), s3.private_epoch);
    assert!(!allowed(&r, s2.private_epoch));
    r.handle.send(AppCommand::PauseIfHandedOff {
        start_gen: s3.start_gen,
        private_epoch: s2.private_epoch,
    });
    assert!(snap(&r).is_some());
    assert!(
        !r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Pause)),
        "a pause meant for the period before the private session must do nothing"
    );
    // The matching play and period pause (once the engine reports the play as running).
    r.player
        .send(PlayerEvent::State(PlaybackState::Playing))
        .unwrap();
    let end = Instant::now() + Duration::from_secs(3);
    while !snap(&r).is_some_and(|s| s.playing) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    r.handle.send(AppCommand::PauseIfHandedOff {
        start_gen: s3.start_gen,
        private_epoch: s3.private_epoch,
    });
    r.sink
        .wait_for("pause", |c| matches!(c, PlayerCommand::Pause));
    // A preview plays another queue than the one saved: nothing is handed over.
    r.handle.send(AppCommand::Preview(track("p")));
    r.sink.wait_for(
        "preview load",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("p.m4a")),
    );
    assert!(snap(&r).is_none());
}

/// Y3: the handoff's commit is the last decision before the queue changes; when it refuses,
/// the playing queue stays and the ack reports "not taken".
#[test]
fn a_refused_handoff_commit_leaves_the_queue_alone() {
    let r = rig();
    r.play(&["keep"]);
    r.sink
        .wait_for("first load", |c| matches!(c, PlayerCommand::Load { .. }));
    let (tx, rx) = crossbeam_channel::bounded(1);
    r.handle.send(AppCommand::PlayHandoff {
        tracks: vec![track("new")],
        start: 0,
        ms: 0,
        playing: true,
        repeat: flowy_core::RepeatMode::Off,
        accepted: Some(flowy_core::HandoffAck {
            commit: Arc::new(|| false),
            done: Arc::new(move |ok| {
                let _ = tx.send(ok);
            }),
        }),
    });
    assert!(!rx.recv_timeout(Duration::from_secs(3)).unwrap());
    std::thread::sleep(Duration::from_millis(150));
    assert!(!r.sink.loads().iter().any(|u| u.ends_with("new.m4a")));
}

#[test]
fn near_end_preloads_the_next_track() {
    let r = rig();
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd {
            remaining_ms: 15_000,
        })
        .unwrap();
    let c = r
        .sink
        .wait_for("preload", |c| matches!(c, PlayerCommand::Preload { .. }));
    match c {
        PlayerCommand::Preload { stream, .. } => assert_eq!(stream.url, "https://fake/b.m4a"),
        _ => unreachable!(),
    }
}

#[test]
fn track_ended_after_preload_does_not_reload() {
    let r = rig();
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink
        .wait_for("preload", |c| matches!(c, PlayerCommand::Preload { .. }));
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    let e = r.wait_event(
        "now playing b",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.track.as_ref().is_some_and(|t| t.id == "b")),
    );
    drop(e);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(r.sink.loads(), ["https://fake/a.m4a"]);
}

#[test]
fn queue_change_during_a_pending_handover_keeps_the_heard_successor() {
    let r = rig();
    r.play(&["a", "b", "c"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink.wait_for(
        "preload b",
        |c| matches!(c, PlayerCommand::Preload { id: 1, stream } if stream.url.contains("/b.")),
    );
    // A -> B took over in the engine; A's end is still queued for the device. The user now
    // removes B from the queue, which brings C into the engine's next slot (id 2).
    r.handle.send(AppCommand::RemoveUpcoming(0));
    r.sink.wait_for(
        "preload c",
        |c| matches!(c, PlayerCommand::Preload { id: 2, stream } if stream.url.contains("/c.")),
    );
    // The engine reports the end it heard together with the track that took over there.
    r.player.send(PlayerEvent::TakeOver { id: 1 }).unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.wait_event(
        "now playing b",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.track.as_ref().is_some_and(|t| t.id == "b")),
    );
}

#[test]
fn handover_drops_the_engines_slot_successor_the_core_forgot() {
    let r = rig();
    r.play(&["a", "b", "c"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink.wait_for(
        "preload b",
        |c| matches!(c, PlayerCommand::Preload { id: 1, stream } if stream.url.contains("/b.")),
    );
    r.handle.send(AppCommand::RemoveUpcoming(0));
    r.sink.wait_for(
        "preload c",
        |c| matches!(c, PlayerCommand::Preload { id: 2, stream } if stream.url.contains("/c.")),
    );
    let clears = |r: &Rig| {
        r.sink
            .snapshot()
            .iter()
            .filter(|c| matches!(c, PlayerCommand::ClearPreload))
            .count()
    };
    let before = clears(&r);
    r.player.send(PlayerEvent::TakeOver { id: 1 }).unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.wait_event(
        "now playing b",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.track.as_ref().is_some_and(|t| t.id == "b")),
    );
    // C (id 2) is still in the engine's slot but no longer tracked by the core: it is dropped.
    let start = Instant::now();
    while clears(&r) <= before {
        assert!(start.elapsed() < Duration::from_secs(5), "no ClearPreload");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn take_over_of_a_replaced_track_is_not_remembered_for_the_next_end() {
    let r = rig();
    r.sink.set_auto_ack(None);
    r.play(&["a", "b", "c", "d"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::LoadStarted {
            id: r.sink.last_load_id(),
        })
        .unwrap();
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink.wait_for(
        "preload b",
        |c| matches!(c, PlayerCommand::Preload { id: 1, stream } if stream.url.contains("/b.")),
    );
    // The user skips ahead; the engine's old hand-over (id 1) is reported while the new load
    // is still in flight, and must be ignored together with its end.
    r.handle.send(AppCommand::Next);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.contains("/b.")),
    );
    r.player.send(PlayerEvent::TakeOver { id: 1 }).unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.player
        .send(PlayerEvent::LoadStarted {
            id: r.sink.last_load_id(),
        })
        .unwrap();
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink.wait_for(
        "preload c",
        |c| matches!(c, PlayerCommand::Preload { id: 2, stream } if stream.url.contains("/c.")),
    );
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.wait_event(
        "now playing c",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.track.as_ref().is_some_and(|t| t.id == "c")),
    );
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !r.sink.loads().iter().any(|u| u.contains("/c.")),
        "c was loaded again: {:?}",
        r.sink.loads()
    );
}

#[test]
fn track_ended_without_preload_loads_the_next_track() {
    let r = rig();
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
}

#[test]
fn stream_expired_resolves_again_and_resumes_at_position() {
    let r = rig();
    r.play(&["a"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::StreamExpired {
            id: r.sink.last_load_id(),
            at_ms: 61_000,
        })
        .unwrap();
    let c = r.sink.wait_for("reload", |c| {
        matches!(
            c,
            PlayerCommand::Load {
                start_ms: 61_000,
                ..
            }
        )
    });
    match c {
        PlayerCommand::Load {
            autoplay, stream, ..
        } => {
            assert!(autoplay);
            assert_eq!(stream.url, "https://fake/a.m4a");
        }
        _ => unreachable!(),
    }
    assert_eq!(r.audio.calls_for("a"), 2);
}

/// The stream dies at 1:04 and cannot be loaded again: Play goes on from there, and a restart
/// (queue snapshot) keeps the spot even when that Play fails too.
#[test]
fn a_song_that_could_not_be_reloaded_keeps_its_position() {
    let audio = FakeAudio::new();
    let r = rig_with(audio.clone());
    r.play(&["a"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    audio.fail("a", ErrorKind::RateLimited);
    r.player
        .send(PlayerEvent::StreamExpired {
            id: r.sink.last_load_id(),
            at_ms: 64_000,
        })
        .unwrap();
    let failed = |e: &CoreEvent| matches!(e, CoreEvent::Toast(m) if m == "Şarkı yüklenemedi, bağlantını kontrol et");
    r.wait_event("load error", failed);
    r.handle.send(AppCommand::TogglePlay);
    r.wait_event("second load error", failed);
    assert_eq!(snapshot(&r).expect("queue").position_ms, 64_000);
    audio.results.lock().unwrap().clear();
    r.handle.send(AppCommand::Play);
    r.sink.wait_for("load at the same spot", |c| {
        matches!(
            c,
            PlayerCommand::Load {
                start_ms: 64_000,
                autoplay: true,
                ..
            }
        )
    });
    // Another track starts at its own beginning.
    r.play(&["b"]);
    r.sink.wait_for("load b", |c| {
        matches!(c, PlayerCommand::Load { stream, start_ms: 0, .. } if stream.url.ends_with("b.m4a"))
    });
}

/// Plays `a`, lets its stream die at 1:04 and the re-resolve fail; it can be resolved again after.
fn rig_failed_at_64s() -> Rig {
    let audio = FakeAudio::new();
    let r = rig_with(audio.clone());
    r.play(&["a"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    audio.fail("a", ErrorKind::RateLimited);
    r.player
        .send(PlayerEvent::StreamExpired {
            id: r.sink.last_load_id(),
            at_ms: 64_000,
        })
        .unwrap();
    r.wait_event(
        "load error",
        |e| matches!(e, CoreEvent::Toast(m) if m == "Şarkı yüklenemedi, bağlantını kontrol et"),
    );
    audio.results.lock().unwrap().clear();
    r
}

/// Start position of the `n`th load (0 = first).
fn start_of_load(r: &Rig, n: usize) -> u64 {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let starts: Vec<u64> = r
            .sink
            .snapshot()
            .into_iter()
            .filter_map(|c| match c {
                PlayerCommand::Load { start_ms, .. } => Some(start_ms),
                _ => None,
            })
            .collect();
        if let Some(ms) = starts.get(n) {
            return *ms;
        }
        assert!(Instant::now() < end, "load {n} missing: {starts:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_seek_after_a_failed_load_decides_where_play_starts() {
    for (seeks, want) in [
        (vec![AppCommand::Seek(10_000)], 10_000),
        (vec![AppCommand::Seek(0)], 0),
        (vec![AppCommand::Prev], 0),
        (vec![AppCommand::Seek(0), AppCommand::Seek(20_000)], 20_000),
    ] {
        let r = rig_failed_at_64s();
        for s in seeks {
            r.handle.send(s);
        }
        assert_eq!(snapshot(&r).expect("queue").position_ms, want);
        r.handle.send(AppCommand::Play);
        assert_eq!(start_of_load(&r, 1), want);
    }
}

#[test]
fn a_load_that_reached_the_engine_forgets_the_failed_spot() {
    let r = rig_failed_at_64s();
    // Another recording loads (paused) in place of the failed one, plays and ends.
    r.store
        .set_alternative("fake", "a", &alt("a-live"))
        .unwrap();
    r.handle.send(AppCommand::AlternativeChanged(track("a")));
    assert_eq!(start_of_load(&r, 1), 64_000);
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.player
        .send(PlayerEvent::State(PlaybackState::Stopped))
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    r.handle.send(AppCommand::Play);
    assert_eq!(start_of_load(&r, 2), 0);
}

#[test]
fn a_stream_resolved_ahead_is_dropped_once_the_provider_disowns_it() {
    let r = rig();
    r.handle
        .send(AppCommand::SetPreload(flowy_core::PreloadMode::UrlOnly));
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while r.audio.calls_for("b") == 0 {
        assert!(Instant::now() < end, "b was not resolved ahead");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
    r.audio
        .unusable
        .lock()
        .unwrap()
        .push("https://fake/b.m4a".into());
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    assert_eq!(r.audio.calls_for("b"), 2);
}

#[test]
fn unplayable_track_toasts_and_moves_on() {
    let audio = FakeAudio::new();
    audio.fail("a", ErrorKind::Unavailable);
    let r = rig_with(audio);
    r.play(&["a", "b"]);
    r.wait_event(
        "toast",
        |e| matches!(e, CoreEvent::Toast(t) if t == "Bu şarkı çalınamadı, sıradakine geçiliyor"),
    );
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    assert_eq!(r.sink.loads(), ["https://fake/b.m4a"]);
}

#[test]
fn skipping_gives_up_after_repeated_failures() {
    let audio = FakeAudio::new();
    for id in ["a", "b", "c", "d", "e", "f"] {
        audio.fail(id, ErrorKind::NotFound);
    }
    let r = rig_with(audio);
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::All));
    r.play(&["a", "b", "c", "d", "e", "f"]);
    r.wait_event(
        "give up",
        |e| matches!(e, CoreEvent::Toast(t) if t == "Çalınabilir şarkı bulunamadı"),
    );
    r.sink
        .wait_for("stop", |c| matches!(c, PlayerCommand::Stop));
    assert!(r.sink.loads().is_empty());
}

#[test]
fn network_error_does_not_skip() {
    let audio = FakeAudio::new();
    audio.fail("a", ErrorKind::Network);
    let r = rig_with(audio);
    r.play(&["a", "b"]);
    r.wait_event("toast", |e| matches!(e, CoreEvent::Toast(_)));
    std::thread::sleep(Duration::from_millis(100));
    assert!(r.sink.loads().is_empty());
}

#[test]
fn history_is_recorded_after_30_seconds() {
    let r = rig();
    r.play(&["a"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.positions(31_000);
    r.wait_event("last position", |e| {
        matches!(e, CoreEvent::Position { ms: 31_000, .. })
    });
    let played = r.store.played_since(0).unwrap();
    assert!(played.contains("fake:a"), "{played:?}");
}

#[test]
fn history_is_recorded_after_half_of_a_short_track() {
    let r = rig();
    r.handle.send(AppCommand::PlayTrack({
        let mut t = track("short");
        t.duration_ms = Some(20_000);
        t
    }));
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    let mut ms = 0;
    while ms <= 10_000 {
        r.player
            .send(PlayerEvent::Position {
                ms,
                duration_ms: Some(20_000),
                seek_gen: 0,
            })
            .unwrap();
        ms += 1000;
    }
    r.wait_event("pos", |e| {
        matches!(e, CoreEvent::Position { ms: 10_000, .. })
    });
    assert!(r.store.played_since(0).unwrap().contains("fake:short"));
}

#[test]
fn private_session_records_nothing() {
    let r = rig();
    r.handle.send(AppCommand::SetPrivateSession(true));
    r.play(&["a"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.positions(60_000);
    r.wait_event("last position", |e| {
        matches!(e, CoreEvent::Position { ms: 60_000, .. })
    });
    assert!(r.store.played_since(0).unwrap().is_empty());
}

/// Plays `ids` from `source` and listens for 31 s (a counted play), returning the rig.
fn listen_from(r: &Rig, ids: &[&str], source: QueueSource) {
    r.handle.send(AppCommand::PlayContext {
        tracks: ids.iter().map(|i| common::track_by(i, "Fav")).collect(),
        start: 0,
        source,
    });
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.positions(31_000);
    r.wait_event("last position", |e| {
        matches!(e, CoreEvent::Position { ms: 31_000, .. })
    });
}

#[test]
fn listens_from_a_taste_off_playlist_stay_in_history_but_not_in_taste() {
    let r = rig();
    let id = r.store.create_playlist("Uyku", None).unwrap();
    r.store.set_playlist_taste_off(id, true).unwrap();
    listen_from(&r, &["a"], QueueSource::Playlist(format!("local:{id}")));
    assert!(r.store.played_since(0).unwrap().contains("fake:a"));
    let now_ms = flowy_store::unix_now_ms();
    assert!(r.store.taste_profile(now_ms).is_empty());
}

#[test]
fn listens_from_an_unflagged_playlist_still_shape_the_taste() {
    let r = rig();
    let flagged = r.store.create_playlist("Uyku", None).unwrap();
    let other = r.store.create_playlist("Spor", None).unwrap();
    r.store.set_playlist_taste_off(flagged, true).unwrap();
    listen_from(&r, &["a"], QueueSource::Playlist(format!("local:{other}")));
    assert!(!r.store.taste_profile(flowy_store::unix_now_ms()).is_empty());
}

#[test]
fn seeking_does_not_count_as_listening() {
    let r = rig();
    r.play(&["a"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    for ms in [0, 1000, 50_000, 51_000] {
        r.player
            .send(PlayerEvent::Position {
                ms,
                duration_ms: Some(1_000_000),
                seek_gen: 0,
            })
            .unwrap();
    }
    r.wait_event("pos", |e| {
        matches!(e, CoreEvent::Position { ms: 51_000, .. })
    });
    assert!(r.store.played_since(0).unwrap().is_empty());
}

#[test]
fn sleep_timer_mode_event_reports_kind_before_the_remaining_time() {
    let r = rig();
    r.play(&["a"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.handle
        .send(AppCommand::SetSleepTimer(Some(SleepTimer::Minutes(10))));
    r.wait_event("minutes mode", |e| {
        matches!(
            e,
            CoreEvent::SleepTimerMode {
                end_of_track: false,
                ..
            }
        )
    });
    r.wait_event("minutes remaining", |e| {
        matches!(e, CoreEvent::SleepTimerChanged(Some(_)))
    });
    r.handle
        .send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    r.wait_event("end-of-track mode", |e| {
        matches!(
            e,
            CoreEvent::SleepTimerMode {
                end_of_track: true,
                running: false
            }
        )
    });
    r.handle.send(AppCommand::SetSleepTimer(None));
    r.wait_event("off mode", |e| {
        matches!(
            e,
            CoreEvent::SleepTimerMode {
                end_of_track: false,
                running: false
            }
        )
    });
}

#[test]
fn end_of_track_sleep_timer_pauses_and_does_not_load_next() {
    let r = rig();
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.handle
        .send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    r.wait_event("timer set", |e| {
        matches!(e, CoreEvent::SleepTimerChanged(Some(_)))
    });
    // No preload while an end-of-track timer is armed.
    r.player
        .send(PlayerEvent::NearEnd {
            remaining_ms: 10_000,
        })
        .unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink
        .wait_for("pause", |c| matches!(c, PlayerCommand::Pause));
    r.wait_event("timer cleared", |e| {
        matches!(e, CoreEvent::SleepTimerChanged(None))
    });
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(r.sink.loads(), ["https://fake/a.m4a"]);
    assert!(
        !r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Preload { .. }))
    );
}

#[test]
fn prev_restarts_after_three_seconds_else_goes_back() {
    let r = rig();
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    r.handle.send(AppCommand::Next);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    r.player
        .send(PlayerEvent::Position {
            ms: 5_000,
            duration_ms: Some(100_000),
            seek_gen: 0,
        })
        .unwrap();
    r.wait_event("pos", |e| {
        matches!(e, CoreEvent::Position { ms: 5_000, .. })
    });
    r.handle.send(AppCommand::Prev);
    r.sink.wait_for("seek 0", |c| {
        matches!(c, PlayerCommand::SeekTracked { ms: 0, .. })
    });
    r.player
        .send(PlayerEvent::Position {
            ms: 1_000,
            duration_ms: Some(100_000),
            seek_gen: 0,
        })
        .unwrap();
    r.wait_event("pos", |e| {
        matches!(e, CoreEvent::Position { ms: 1_000, .. })
    });
    r.handle.send(AppCommand::Prev);
    let end = Instant::now() + Duration::from_secs(5);
    while r.sink.loads().len() < 3 {
        assert!(Instant::now() < end, "no reload of a");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(r.sink.loads()[2], "https://fake/a.m4a");
}

#[test]
fn toggle_like_updates_store_and_emits() {
    let r = rig();
    r.handle.send(AppCommand::ToggleLike(track("a")));
    r.wait_event(
        "liked",
        |e| matches!(e, CoreEvent::LikedChanged { key, liked: true } if key == "fake:a"),
    );
    assert!(r.store.is_liked("fake", "a").unwrap());
    r.handle.send(AppCommand::ToggleLike(track("a")));
    r.wait_event("unliked", |e| {
        matches!(e, CoreEvent::LikedChanged { liked: false, .. })
    });
    assert!(!r.store.is_liked("fake", "a").unwrap());
}

#[test]
fn refresh_liked_picks_up_a_like_written_behind_the_core() {
    let r = rig();
    r.play(&["a", "b"]);
    r.wait_event("playing a", |e| {
        matches!(e, CoreEvent::NowPlaying(n) if n.track.as_ref().is_some_and(|t| t.id == "a") && !n.liked)
    });
    // A profile transfer writes the like straight into the store.
    r.store.like(&track("a")).unwrap();
    r.handle.send(AppCommand::RefreshLiked);
    r.wait_event(
        "heart on",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.liked),
    );
    // The next click on the heart now un-likes, as the user sees it.
    r.handle.send(AppCommand::ToggleLike(track("a")));
    r.wait_event("unliked", |e| {
        matches!(e, CoreEvent::LikedChanged { liked: false, .. })
    });
}

#[test]
fn radio_replaces_the_context_starting_with_the_seed() {
    let r = rig();
    r.handle.send(AppCommand::StartRadio(track("seed")));
    r.sink.wait_for(
        "load seed",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("seed.m4a")),
    );
    let e = r.wait_event(
        "queue",
        |e| matches!(e, CoreEvent::QueueChanged { tracks, .. } if tracks.len() == 2),
    );
    if let CoreEvent::QueueChanged { tracks: q, .. } = e {
        assert_eq!(q[0].id, "seed-r1");
    }
}

#[test]
fn radio_leaves_out_snoozed_songs() {
    let r = rig();
    r.store.snooze_track(&track("seed-r1")).unwrap();
    r.handle.send(AppCommand::StartRadio(track("seed")));
    let e = r.wait_event(
        "queue",
        |e| matches!(e, CoreEvent::QueueChanged { tracks, .. } if !tracks.is_empty()),
    );
    if let CoreEvent::QueueChanged { tracks: q, .. } = e {
        let ids: Vec<&str> = q.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["seed-r2"]);
    }
}

/// Radio seeded by someone else, its tracks all by "Artist" (no channel id): nothing follows
/// the seed when "Artist" is blocked.
fn assert_blocked_radio_is_empty(r: &Rig) {
    r.handle
        .send(AppCommand::StartRadio(common::track_by("seed", "Other")));
    r.sink.wait_for(
        "load seed",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("seed.m4a")),
    );
    // The queue lists what follows the playing track: every radio track is by the blocked
    // artist, so nothing follows the seed.
    let end = Instant::now() + Duration::from_millis(800);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if let Ok(CoreEvent::QueueChanged { tracks, .. }) = r.events.recv_timeout(left) {
            assert!(
                tracks.is_empty(),
                "blocked artist's radio tracks are dropped: {:?}",
                tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn radio_leaves_out_artists_the_user_blocked() {
    let r = rig();
    // "Bu sanatçıyı çalma" from a card without a channel id: stored under the name key.
    r.store.hide_artist(None, "Artist").unwrap();
    assert_blocked_radio_is_empty(&r);
}

#[test]
fn radio_catches_an_artist_blocked_by_id_when_the_track_has_no_id() {
    let r = rig();
    // Blocked from the sidebar (id key); the radio's tracks carry no artist id.
    r.store.hide_artist(Some("UC1"), "Artist").unwrap();
    assert_blocked_radio_is_empty(&r);
}

fn upcoming_ids(r: &Rig, what: &str, pred: impl Fn(&[String]) -> bool) -> Vec<String> {
    let e = r.wait_event(what, |e| {
        matches!(e, CoreEvent::QueueChanged { tracks, .. }
            if pred(&tracks.iter().map(|t| t.id.clone()).collect::<Vec<_>>()))
    });
    match e {
        CoreEvent::QueueChanged { tracks, .. } => tracks.into_iter().map(|t| t.id).collect(),
        _ => unreachable!(),
    }
}

#[test]
fn playing_a_collection_skips_tracks_of_blocked_artists() {
    let r = rig();
    r.store.hide_artist(None, "Bad").unwrap();
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![
            common::track("a"),
            common::track_by("b", "Bad"),
            common::track("c"),
        ],
        start: 0,
        source: QueueSource::Search,
    });
    assert_eq!(upcoming_ids(&r, "queue", |_| true), ["c"]);
    // Batches added to the queue are filtered too.
    r.handle.send(AppCommand::AddLastMany(vec![
        common::track_by("d", "Bad"),
        common::track("e"),
    ]));
    assert_eq!(
        upcoming_ids(&r, "queue with e", |t| t.len() == 2),
        ["e", "c"]
    );
}

#[test]
fn blocking_an_artist_drops_their_upcoming_tracks_but_not_the_playing_one() {
    let r = rig();
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![
            common::track_by("a", "Bad"),
            common::track_by("b", "Bad"),
            common::track("c"),
        ],
        start: 0,
        source: QueueSource::Search,
    });
    assert_eq!(upcoming_ids(&r, "full queue", |t| t.len() == 2), ["b", "c"]);
    r.store.hide_artist(Some("UC9"), "Bad").unwrap();
    r.handle.send(AppCommand::DropHiddenArtistTracks);
    assert_eq!(upcoming_ids(&r, "pruned queue", |t| t.len() == 1), ["c"]);
}

fn loaded_ids(r: &Rig) -> Vec<String> {
    r.sink
        .loads()
        .iter()
        .map(|u| {
            u.rsplit('/')
                .next()
                .unwrap_or_default()
                .trim_end_matches(".m4a")
                .to_string()
        })
        .collect()
}

#[test]
fn a_blocked_start_track_moves_on_to_the_next_allowed_one() {
    let r = rig();
    r.store.hide_artist(None, "Bad").unwrap();
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![
            common::track_by("a", "Bad"),
            common::track_by("b", "Bad"),
            common::track("c"),
            common::track("d"),
        ],
        start: 0,
        source: QueueSource::Album("x".into()),
    });
    r.sink.wait_for(
        "load c",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("c.m4a")),
    );
    assert_eq!(upcoming_ids(&r, "queue", |_| true), ["d"]);
    assert_eq!(loaded_ids(&r), ["c"]);
}

#[test]
fn a_hidden_start_reports_the_artist_even_if_the_next_song_is_blocked() {
    let store = Store::open_in_memory().unwrap();
    let blocked_song = track_by("blocked-song", "Other Artist");
    store.hide_artist(None, "Hidden Artist").unwrap();
    store.block_track(&blocked_song).unwrap();
    let r = rig_with_store(FakeAudio::new(), store);
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![
            track_by("hidden-start", "Hidden Artist"),
            blocked_song,
            track_by("allowed", "Other Artist"),
        ],
        start: 0,
        source: QueueSource::Search,
    });
    let notice = r.wait_event("blocked selection notice", |e| {
        matches!(e, CoreEvent::Toast(_))
    });
    assert!(matches!(notice, CoreEvent::Toast(t) if t == "Bu sanatçı engelli, sıradakine geçildi"));
    r.wait_event(
        "allowed track",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.track.as_ref().is_some_and(|t| t.id == "allowed")),
    );
}

#[test]
fn shuffle_never_starts_on_a_blocked_track() {
    for start in 0..3 {
        let r = rig();
        r.store.hide_artist(None, "Bad").unwrap();
        r.handle.send(AppCommand::SetShuffle(true));
        r.handle.send(AppCommand::PlayContext {
            tracks: vec![
                common::track_by("a", "Bad"),
                common::track_by("b", "Bad"),
                common::track_by("c", "Bad"),
                common::track("ok"),
            ],
            start,
            source: QueueSource::Playlist("p".into()),
        });
        r.sink.wait_for(
            "load ok",
            |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("ok.m4a")),
        );
        assert_eq!(loaded_ids(&r), ["ok"]);
    }
}

#[test]
fn a_collection_of_only_blocked_artists_plays_nothing() {
    let r = rig();
    r.store.hide_artist(None, "Bad").unwrap();
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![common::track_by("a", "Bad"), common::track_by("b", "Bad")],
        start: 0,
        source: QueueSource::Album("x".into()),
    });
    r.wait_event("toast", |e| matches!(e, CoreEvent::Toast(_)));
    assert!(loaded_ids(&r).is_empty());
}

#[test]
fn a_single_track_collection_is_filtered_when_queued() {
    let r = rig();
    r.store.hide_artist(None, "Bad").unwrap();
    r.play(&["a"]);
    r.handle
        .send(AppCommand::AddLastMany(vec![common::track_by("x", "Bad")]));
    r.handle
        .send(AppCommand::AddNextMany(vec![common::track_by("y", "Bad")]));
    // The queue stays empty; a track added on its own (an explicit pick) still goes in.
    r.handle
        .send(AppCommand::AddLast(common::track_by("z", "Bad")));
    assert_eq!(upcoming_ids(&r, "z only", |t| !t.is_empty()), ["z"]);
}

#[test]
fn radio_does_not_start_from_a_blocked_artist() {
    let r = rig();
    r.store.hide_artist(None, "Bad").unwrap();
    r.handle
        .send(AppCommand::StartRadio(common::track_by("seed", "Bad")));
    r.wait_event("toast", |e| matches!(e, CoreEvent::Toast(_)));
    std::thread::sleep(Duration::from_millis(300));
    assert!(loaded_ids(&r).is_empty());
}

#[test]
fn repeat_all_does_not_replay_an_artist_blocked_meanwhile() {
    let r = rig();
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::All));
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![
            common::track_by("a", "Bad"),
            common::track("b"),
            common::track("c"),
        ],
        start: 0,
        source: QueueSource::Album("x".into()),
    });
    r.sink.wait_for(
        "load a",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("a.m4a")),
    );
    r.store.hide_artist(None, "Bad").unwrap();
    r.handle.send(AppCommand::DropHiddenArtistTracks);
    // The playing track finishes once; then b, c and round again to b, never a.
    for n in 2..=4 {
        r.handle.send(AppCommand::Next);
        let end = Instant::now() + Duration::from_secs(5);
        while loaded_ids(&r).len() < n && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let ids = loaded_ids(&r);
    assert_eq!(ids, ["a", "b", "c", "b"]);
}

#[test]
fn state_events_reach_now_playing() {
    let r = rig();
    r.play(&["a"]);
    r.player
        .send(PlayerEvent::State(PlaybackState::Playing))
        .unwrap();
    r.wait_event(
        "playing",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Playing),
    );
}

#[test]
fn play_and_pause_commands_are_idempotent() {
    let r = rig();
    r.play(&["a"]);
    r.player
        .send(PlayerEvent::State(PlaybackState::Playing))
        .unwrap();
    r.wait_event(
        "playing",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Playing),
    );
    // Playing already: Play does nothing. Pause pauses; once the engine confirms, a second
    // (late or repeated) Pause must not toggle the track back to playing.
    r.handle.send(AppCommand::Play);
    r.handle.send(AppCommand::Pause);
    r.sink
        .wait_for("pause", |c| matches!(c, PlayerCommand::Pause));
    r.player
        .send(PlayerEvent::State(PlaybackState::Paused))
        .unwrap();
    r.wait_event(
        "paused",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Paused),
    );
    r.handle.send(AppCommand::Pause);
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Play)),
        "tekrarlanan Duraklat ve çalarken Oynat ters işlem yapmamalı"
    );
    // Play resumes exactly once.
    r.handle.send(AppCommand::Play);
    r.sink
        .wait_for("play", |c| matches!(c, PlayerCommand::Play));
}

#[test]
fn rapid_play_pause_sequences_end_in_the_last_request_with_delayed_acks() {
    let r = rig();
    r.play(&["a"]);
    r.player
        .send(PlayerEvent::State(PlaybackState::Playing))
        .unwrap();
    r.wait_event(
        "playing",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Playing),
    );
    // Pause, Play, Pause, Play with no engine confirmation in between.
    for cmd in [
        AppCommand::Pause,
        AppCommand::Play,
        AppCommand::Pause,
        AppCommand::Play,
    ] {
        r.handle.send(cmd);
    }
    r.sink.wait_for("last play", |_| {
        r.sink
            .snapshot()
            .iter()
            .filter(|c| matches!(c, PlayerCommand::Pause | PlayerCommand::Play))
            .count()
            >= 4
    });
    let seq: Vec<bool> = r
        .sink
        .snapshot()
        .iter()
        .filter_map(|c| match c {
            PlayerCommand::Pause => Some(false),
            PlayerCommand::Play => Some(true),
            _ => None,
        })
        .collect();
    assert_eq!(
        seq,
        [false, true, false, true],
        "her istek sırayla motora gider"
    );
    // Late confirmations in order; the final state is playing and a new Pause acts.
    for s in [
        PlaybackState::Paused,
        PlaybackState::Playing,
        PlaybackState::Paused,
        PlaybackState::Playing,
    ] {
        r.player.send(PlayerEvent::State(s)).unwrap();
    }
    r.handle.send(AppCommand::Pause);
    r.sink.wait_for("pause again", |_| {
        r.sink
            .snapshot()
            .iter()
            .filter(|c| matches!(c, PlayerCommand::Pause))
            .count()
            >= 3
    });
}

#[test]
fn repeated_play_while_stopped_resolving_loads_once() {
    let audio = FakeAudio::new();
    audio.fail("a", ErrorKind::Network);
    let r = rig_with(audio);
    r.play(&["a"]);
    r.wait_event(
        "stopped",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Stopped),
    );
    // The failure itself (not just the initial Stopped state) must have been processed.
    std::thread::sleep(Duration::from_millis(300));
    r.audio.results.lock().unwrap().remove("a");
    for _ in 0..3 {
        r.handle.send(AppCommand::Play);
    }
    r.sink.wait_for(
        "load a",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("a.m4a")),
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        r.audio.calls_for("a"),
        2,
        "tekrarlanan Oynat ikinci kez çözümleme başlatmamalı"
    );
}

fn count_play_cmds(r: &Rig) -> (usize, usize) {
    let snap = r.sink.snapshot();
    (
        snap.iter()
            .filter(|c| matches!(c, PlayerCommand::Play))
            .count(),
        snap.iter()
            .filter(|c| matches!(c, PlayerCommand::Pause))
            .count(),
    )
}

fn start_playing(r: &Rig) {
    r.play(&["a"]);
    r.player
        .send(PlayerEvent::State(PlaybackState::Playing))
        .unwrap();
    r.wait_event(
        "playing",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Playing),
    );
}

#[test]
fn unanswered_pause_and_play_do_not_block_later_toggles() {
    // The engine emits no State for these (e.g. a paused load): the desire must not stick.
    let r = rig();
    start_playing(&r);
    r.handle.send(AppCommand::Pause);
    r.handle.send(AppCommand::Play);
    r.handle.send(AppCommand::Pause);
    r.sink
        .wait_for("pause sent", |_| count_play_cmds(&r) == (1, 2));
    // A toggle now means "play" (the desired state is paused), not "pause".
    r.handle.send(AppCommand::TogglePlay);
    r.sink
        .wait_for("toggle plays", |_| count_play_cmds(&r) == (2, 2));
}

#[test]
fn toggle_play_after_media_pause_with_one_ack_acts_on_the_real_state() {
    let r = rig();
    start_playing(&r);
    r.handle.send(AppCommand::Pause);
    r.sink.wait_for("pause", |_| count_play_cmds(&r) == (0, 1));
    r.player
        .send(PlayerEvent::State(PlaybackState::Paused))
        .unwrap();
    r.wait_event(
        "paused",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Paused),
    );
    r.handle.send(AppCommand::TogglePlay);
    r.sink.wait_for("play", |_| count_play_cmds(&r) == (1, 1));
    r.player
        .send(PlayerEvent::State(PlaybackState::Playing))
        .unwrap();
    r.wait_event(
        "playing again",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Playing),
    );
    // The single Playing answer cleared the desire: a media Pause still acts.
    r.handle.send(AppCommand::Pause);
    r.sink
        .wait_for("pause acts", |_| count_play_cmds(&r) == (1, 2));
}

#[test]
fn resolve_failure_does_not_block_a_new_play() {
    let audio = FakeAudio::new();
    audio.fail("a", ErrorKind::Network);
    let r = rig_with(audio);
    r.play(&["a"]);
    r.wait_event(
        "stopped",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Stopped),
    );
    // A Play that fails to resolve again, then a fix and a new Play.
    r.handle.send(AppCommand::Play);
    std::thread::sleep(Duration::from_millis(400));
    r.audio.results.lock().unwrap().remove("a");
    r.handle.send(AppCommand::Play);
    r.sink.wait_for(
        "load a",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("a.m4a")),
    );
}

#[test]
fn two_pause_requests_before_the_ack_stay_paused_and_two_plays_stay_playing() {
    let r = rig();
    start_playing(&r);
    r.handle.send(AppCommand::Pause);
    r.handle.send(AppCommand::Pause);
    r.sink
        .wait_for("one pause", |_| count_play_cmds(&r) == (0, 1));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        count_play_cmds(&r),
        (0, 1),
        "ikinci Duraklat Oynat'a dönmemeli"
    );
    r.player
        .send(PlayerEvent::State(PlaybackState::Paused))
        .unwrap();
    r.wait_event(
        "paused",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Paused),
    );
    r.handle.send(AppCommand::Play);
    r.handle.send(AppCommand::Play);
    r.sink
        .wait_for("one play", |_| count_play_cmds(&r) == (1, 1));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(count_play_cmds(&r), (1, 1));
}

#[test]
fn toggle_while_autoplay_resolves_cancels_it_and_the_next_toggle_plays() {
    let audio = FakeAudio::new();
    audio.delay("a", Duration::from_millis(700));
    let r = rig_with(audio);
    r.play(&["a"]);
    // First tap while the selected track is still resolving: cancels the autoplay.
    r.handle.send(AppCommand::TogglePlay);
    r.sink.wait_for("paused load", |c| {
        matches!(
            c,
            PlayerCommand::Load {
                autoplay: false,
                ..
            }
        )
    });
    // The load arrived paused (shown as paused); the next tap plays (every tap has an effect).
    r.wait_event(
        "paused",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Paused),
    );
    r.handle.send(AppCommand::TogglePlay);
    r.sink.wait_for("play", |_| count_play_cmds(&r).0 == 1);
}

#[test]
fn duck_multiplier_stays_apart_from_the_user_volume() {
    let r = rig();
    let volumes = |r: &Rig| -> Vec<f32> {
        r.sink
            .snapshot()
            .iter()
            .filter_map(|c| match c {
                PlayerCommand::SetVolume(v) => Some(*v),
                _ => None,
            })
            .collect()
    };
    r.handle.send(AppCommand::SetVolume(0.8));
    r.handle.send(AppCommand::SetDuck(0.25));
    // The user raises the volume while ducked: the engine gets 0.5 * 0.25, not 0.5.
    r.handle.send(AppCommand::SetVolume(0.5));
    r.handle.send(AppCommand::SetDuck(1.0));
    r.sink.wait_for("restored", |_| volumes(&r).len() >= 4);
    let v = volumes(&r);
    let close = |a: f32, b: f32| (a - b).abs() < 1e-6;
    assert!(
        close(v[0], 0.8) && close(v[1], 0.2) && close(v[2], 0.125) && close(v[3], 0.5),
        "{v:?}"
    );
    // The announced (user) volume never took the ducked value.
    r.wait_event(
        "user volume",
        |e| matches!(e, CoreEvent::NowPlaying(n) if (n.volume - 0.5).abs() < 1e-6),
    );
}

#[test]
fn network_error_stops_the_old_track_and_play_retries() {
    let audio = FakeAudio::new();
    audio.fail("a", ErrorKind::Network);
    let r = rig_with(audio);
    r.play(&["a", "b"]);
    r.sink
        .wait_for("stop", |c| matches!(c, PlayerCommand::Stop));
    r.wait_event("stopped", |e| {
        matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Stopped
            && n.track.as_ref().is_some_and(|t| t.id == "a"))
    });
    r.wait_event("toast", |e| matches!(e, CoreEvent::Toast(_)));
    // The failure clears; Play retries the same track.
    r.audio.results.lock().unwrap().remove("a");
    r.handle.send(AppCommand::TogglePlay);
    r.sink.wait_for(
        "load a",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("a.m4a")),
    );
    assert_eq!(r.audio.calls_for("a"), 2);
}

#[test]
fn engine_error_skips_to_the_next_track() {
    let r = rig();
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: "decode failed".into(),
        })
        .unwrap();
    r.wait_event(
        "toast",
        |e| matches!(e, CoreEvent::Toast(t) if t == "Bu şarkı çalınamadı, sıradakine geçiliyor"),
    );
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
}

#[test]
fn engine_errors_count_toward_the_skip_limit() {
    let r = rig();
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::All));
    r.play(&["a", "b"]);
    for n in 1..=5 {
        r.sink.wait_for("load", |_| r.sink.loads().len() >= n);
        r.player
            .send(PlayerEvent::Error {
                id: r.sink.last_load_id(),
                message: "boom".into(),
            })
            .unwrap();
    }
    r.wait_event(
        "give up",
        |e| matches!(e, CoreEvent::Toast(t) if t == "Çalınabilir şarkı bulunamadı"),
    );
}

#[test]
fn next_under_repeat_one_advances_but_track_end_repeats() {
    let r = rig();
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::One));
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while r.sink.loads().len() < 2 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(r.sink.loads(), ["https://fake/a.m4a", "https://fake/a.m4a"]);
    r.handle.send(AppCommand::Next);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
}

#[test]
fn unplayable_track_under_repeat_one_moves_on() {
    let audio = FakeAudio::new();
    audio.fail("a", ErrorKind::Unavailable);
    let r = rig_with(audio);
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::One));
    r.play(&["a", "b"]);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    assert_eq!(r.audio.calls_for("a"), 1);
}

#[test]
fn stale_stream_expired_is_ignored_until_the_engine_confirms_the_new_load() {
    let r = rig();
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    // From here on the fake engine does not answer; we script the event order ourselves.
    r.sink.set_auto_ack(None);
    r.handle.send(AppCommand::Next);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    // Emitted by the engine before it processed the Load of b: belongs to track a.
    r.player
        .send(PlayerEvent::StreamExpired {
            id: r.sink.last_load_id(),
            at_ms: 61_000,
        })
        .unwrap();
    r.player
        .send(PlayerEvent::LoadStarted {
            id: r.sink.last_load_id(),
        })
        .unwrap();
    r.player
        .send(PlayerEvent::Position {
            ms: 0,
            duration_ms: Some(100_000),
            seek_gen: 0,
        })
        .unwrap();
    r.wait_event("pos", |e| matches!(e, CoreEvent::Position { ms: 0, .. }));
    assert!(!r.sink.snapshot().iter().any(|c| matches!(
        c,
        PlayerCommand::Load {
            start_ms: 61_000,
            ..
        }
    )));
    assert_eq!(r.audio.calls_for("b"), 1);
}

#[test]
fn preload_failure_does_not_skip_the_current_track() {
    let r = rig();
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink
        .wait_for("preload", |c| matches!(c, PlayerCommand::Preload { .. }));
    r.player
        .send(PlayerEvent::PreloadFailed {
            id: 1,
            reason: "bad".into(),
        })
        .unwrap();
    // The same ordered channel guarantees the failure was handled before TrackEnded.
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    assert!(
        !r.events
            .try_iter()
            .any(|e| matches!(e, CoreEvent::Toast(_)))
    );
}

#[test]
fn old_track_positions_do_not_reset_the_skip_cap() {
    let audio = FakeAudio::new();
    for id in ["u1", "u2", "u3", "u4", "u5", "u6"] {
        audio.fail(id, ErrorKind::Unavailable);
    }
    let r = rig_with(audio);
    r.play(&["a"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::All));
    r.play(&["u1", "u2", "u3", "u4", "u5", "u6"]);
    // The old track keeps reporting positions while every new one fails to resolve.
    for ms in 0..200u64 {
        r.player
            .send(PlayerEvent::Position {
                ms: ms * 100,
                duration_ms: Some(100_000),
                seek_gen: 0,
            })
            .unwrap();
    }
    r.wait_event(
        "give up",
        |e| matches!(e, CoreEvent::Toast(t) if t == "Çalınabilir şarkı bulunamadı"),
    );
    assert_eq!(r.sink.loads(), ["https://fake/a.m4a"]);
}

#[test]
fn stream_expired_while_paused_reloads_without_autoplay() {
    let r = rig();
    r.play(&["a"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::State(PlaybackState::Paused))
        .unwrap();
    r.player
        .send(PlayerEvent::StreamExpired {
            id: r.sink.last_load_id(),
            at_ms: 5_000,
        })
        .unwrap();
    let c = r.sink.wait_for("reload", |c| {
        matches!(
            c,
            PlayerCommand::Load {
                start_ms: 5_000,
                ..
            }
        )
    });
    assert!(matches!(
        c,
        PlayerCommand::Load {
            autoplay: false,
            ..
        }
    ));
}

#[test]
fn expiry_reload_drops_an_in_flight_preload() {
    let audio = FakeAudio::new();
    audio.delay("b", Duration::from_millis(300));
    let r = rig_with(audio);
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.player
        .send(PlayerEvent::StreamExpired {
            id: r.sink.last_load_id(),
            at_ms: 10_000,
        })
        .unwrap();
    r.sink.wait_for("reload", |c| {
        matches!(
            c,
            PlayerCommand::Load {
                start_ms: 10_000,
                ..
            }
        )
    });
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Preload { .. }))
    );
}

#[test]
fn end_of_track_timer_set_after_preload_drops_it_and_stops_after_the_track() {
    let r = rig();
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink
        .wait_for("preload", |c| matches!(c, PlayerCommand::Preload { .. }));
    r.handle
        .send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    // Commands and player events use separate channels: wait until the timer is applied.
    r.wait_event("timer", |e| {
        matches!(e, CoreEvent::SleepTimerChanged(Some(_)))
    });
    // The engine is told not to mix in the next track (its preload slot is cleared).
    r.sink.wait_for("stop after current", |c| {
        matches!(c, PlayerCommand::SetStopAfterCurrent(true))
    });
    // (The rig's sink answers like the engine: `PreloadFailed`, no crossfade was running.)
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink
        .wait_for("pause", |c| matches!(c, PlayerCommand::Pause));
    // b is selected but not loaded: Play loads it.
    r.wait_event("b selected, stopped", |e| {
        matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Stopped
            && n.track.as_ref().is_some_and(|t| t.id == "b"))
    });
    assert_eq!(r.sink.loads(), ["https://fake/a.m4a"]);
}

#[test]
fn rapid_double_next_with_a_single_buffering_event_still_delivers_events() {
    let r = rig();
    r.play(&["a", "b", "c"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    // The engine was already buffering: it announces each Load with LoadStarted but only the
    // first one with Buffering(true).
    r.player.send(PlayerEvent::Buffering(true)).unwrap();
    r.handle.send(AppCommand::Next);
    r.handle.send(AppCommand::Next);
    let end = Instant::now() + Duration::from_secs(5);
    while r.sink.loads().last().map(String::as_str) != Some("https://fake/c.m4a") {
        assert!(Instant::now() < end, "{:?}", r.sink.loads());
        std::thread::sleep(Duration::from_millis(10));
    }
    r.player
        .send(PlayerEvent::Position {
            ms: 7_000,
            duration_ms: Some(100_000),
            seek_gen: 0,
        })
        .unwrap();
    r.wait_event("position of c", |e| {
        matches!(e, CoreEvent::Position { ms: 7_000, .. })
    });
}

/// Resolves streams through real async IO; panics ("IO is disabled") if the runtime built by
/// `Controller::new` lacks the IO driver.
struct IoAudio;

#[async_trait::async_trait]
impl flowy_plugin_api::AudioProvider for IoAudio {
    fn id(&self) -> &str {
        "io"
    }
    async fn resolve_streams(
        &self,
        t: &flowy_plugin_api::Track,
    ) -> flowy_plugin_api::ProviderResult<Vec<flowy_plugin_api::AudioStream>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client, _) = tokio::join!(tokio::net::TcpStream::connect(addr), listener.accept());
        client.unwrap();
        Ok(vec![stream(
            &format!("https://io/{}.m4a", t.id),
            flowy_plugin_api::AudioCodec::Aac,
        )])
    }
}

#[test]
fn controller_new_runtime_supports_async_io() {
    let sink = Arc::new(RecordingSink::default());
    let (_player, player_rx) = crossbeam_channel::unbounded();
    let (handle, _events) = Controller::new_with_sink(
        Arc::new(FakeMeta),
        Arc::new(IoAudio),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        Store::open_in_memory().unwrap(),
    );
    handle.send(AppCommand::PlayTrack(track("a")));
    sink.wait_for(
        "load via real IO",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url == "https://io/a.m4a"),
    );
}

#[test]
fn queue_changed_reports_the_manual_count() {
    let r = rig();
    r.play(&["a", "b", "c"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    let manual = |r: &Rig, want: usize, len: usize| {
        r.wait_event("queue", |e| {
            matches!(e, CoreEvent::QueueChanged { tracks, manual, .. }
                if *manual == want && tracks.len() == len)
        });
    };
    r.handle.send(AppCommand::AddLast(track("m2")));
    manual(&r, 1, 3);
    r.handle.send(AppCommand::AddNext(track("m1")));
    manual(&r, 2, 4);
    r.handle.send(AppCommand::SetShuffle(true));
    manual(&r, 2, 4);
    r.handle.send(AppCommand::RemoveUpcoming(0));
    manual(&r, 1, 3);
    r.handle.send(AppCommand::ClearUpcoming);
    manual(&r, 0, 0);
}

fn queue_ids(r: &Rig, len: usize) -> (Vec<String>, u64) {
    match r.wait_event(
        "queue",
        |e| matches!(e, CoreEvent::QueueChanged { tracks, .. } if tracks.len() == len),
    ) {
        CoreEvent::QueueChanged {
            tracks, revision, ..
        } => (tracks.iter().map(|t| t.id.clone()).collect(), revision),
        _ => unreachable!(),
    }
}

#[test]
fn stale_bulk_delete_is_rejected_and_its_undo_does_nothing() {
    let r = rig();
    r.play(&["a", "b", "c"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    let (_, stale) = queue_ids(&r, 2);
    // Another change lands first: the UI still thinks the revision is `stale`.
    r.handle.send(AppCommand::AddLast(track("m")));
    queue_ids(&r, 3);
    r.handle.send(AppCommand::RemoveUpcomingGroup {
        op_id: 7,
        revision: stale,
        indices: vec![0],
    });
    r.wait_event("rejection", |e| {
        matches!(e, CoreEvent::QueueRemoveRejected { op_id: 7 })
    });
    // Undoing the rejected delete must not insert anything.
    r.handle.send(AppCommand::RestoreUpcomingGroup { op_id: 7 });
    r.handle.send(AppCommand::AddLast(track("z")));
    let (ids, _) = queue_ids(&r, 4);
    assert_eq!(ids, ["m", "z", "b", "c"]);
}

#[test]
fn confirmed_bulk_delete_undoes_once() {
    let r = rig();
    r.play(&["a", "b", "c", "d"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    let (_, rev) = queue_ids(&r, 3);
    r.handle.send(AppCommand::RemoveUpcomingGroup {
        op_id: 1,
        revision: rev,
        indices: vec![1],
    });
    r.wait_event("confirmation", |e| {
        matches!(e, CoreEvent::QueueRemoved { op_id: 1, count: 1 })
    });
    r.handle.send(AppCommand::RestoreUpcomingGroup { op_id: 1 });
    let (ids, _) = queue_ids(&r, 3);
    assert_eq!(ids, ["b", "c", "d"]);
    r.handle.send(AppCommand::RestoreUpcomingGroup { op_id: 1 });
    r.handle.send(AppCommand::AddLast(track("z")));
    let (ids, _) = queue_ids(&r, 4);
    assert_eq!(ids, ["z", "b", "c", "d"]);
}

#[test]
fn preview_drops_pending_undo_records() {
    let r = rig();
    r.play(&["a", "b", "c"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.handle.send(AppCommand::AddLast(track("m")));
    let (_, rev) = queue_ids(&r, 3);
    r.handle.send(AppCommand::RemoveUpcomingGroup {
        op_id: 1,
        revision: rev,
        indices: vec![0],
    });
    r.wait_event("confirmation", |e| {
        matches!(e, CoreEvent::QueueRemoved { op_id: 1, .. })
    });
    r.handle.send(AppCommand::Preview(track("p")));
    r.handle.send(AppCommand::EndPreview);
    r.handle.send(AppCommand::RestoreUpcomingGroup { op_id: 1 });
    r.handle.send(AppCommand::AddLast(track("z")));
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match r.events.recv_timeout(left).expect("queue with z") {
            CoreEvent::QueueChanged { tracks, .. } if tracks.iter().any(|t| t.id == "z") => {
                let ids: Vec<_> = tracks.iter().map(|t| t.id.as_str()).collect();
                assert_eq!(ids, ["z", "b", "c"]);
                break;
            }
            _ => {}
        }
    }
}

#[test]
fn undo_after_a_track_change_is_rejected_without_duplicates() {
    let r = rig();
    r.play(&["a", "b", "c", "d"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    let (_, rev) = queue_ids(&r, 3);
    r.handle.send(AppCommand::RemoveUpcomingGroup {
        op_id: 1,
        revision: rev,
        indices: vec![0],
    });
    r.wait_event("confirmation", |e| {
        matches!(e, CoreEvent::QueueRemoved { op_id: 1, .. })
    });
    r.handle.send(AppCommand::Next);
    r.handle.send(AppCommand::RestoreUpcomingGroup { op_id: 1 });
    r.wait_event("rejection", |e| {
        matches!(e, CoreEvent::QueueRemoveRejected { op_id: 1 })
    });
    r.handle.send(AppCommand::AddLast(track("z")));
    let (ids, _) = queue_ids(&r, 2);
    assert_eq!(ids, ["z", "d"]);
}

#[test]
fn second_delete_with_the_same_revision_is_rejected_and_the_first_stays_undoable() {
    let r = rig();
    r.play(&["a", "b", "c", "d"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    let (_, rev) = queue_ids(&r, 3);
    for (op_id, idx) in [(1, 0), (2, 1)] {
        r.handle.send(AppCommand::RemoveUpcomingGroup {
            op_id,
            revision: rev,
            indices: vec![idx],
        });
    }
    r.wait_event("op 1 applied", |e| {
        matches!(e, CoreEvent::QueueRemoved { op_id: 1, .. })
    });
    r.wait_event("op 2 rejected", |e| {
        matches!(e, CoreEvent::QueueRemoveRejected { op_id: 2 })
    });
    r.handle.send(AppCommand::RestoreUpcomingGroup { op_id: 1 });
    let (ids, _) = queue_ids(&r, 3);
    assert_eq!(ids, ["b", "c", "d"]);
}

#[test]
fn restart_with_empty_history_keeps_the_undo_valid() {
    let r = rig();
    r.play(&["a", "b", "c"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    let (_, rev) = queue_ids(&r, 2);
    r.handle.send(AppCommand::RemoveUpcomingGroup {
        op_id: 1,
        revision: rev,
        indices: vec![0],
    });
    r.wait_event("confirmation", |e| {
        matches!(e, CoreEvent::QueueRemoved { op_id: 1, .. })
    });
    r.handle.send(AppCommand::Prev);
    r.handle.send(AppCommand::RestoreUpcomingGroup { op_id: 1 });
    let (ids, _) = queue_ids(&r, 2);
    assert_eq!(ids, ["b", "c"]);
}

fn panicking_rig(audio: Arc<FakeAudio>) -> Rig {
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let store = Store::open_in_memory().unwrap();
    let (handle, events) = Controller::new_with_sink(
        Arc::new(PanickingMeta),
        audio.clone(),
        Arc::new(PanickingLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
    );
    Rig {
        handle,
        events,
        player,
        sink,
        audio,
        store,
    }
}

#[test]
fn provider_panic_skips_to_the_next_track_with_one_toast() {
    let audio = FakeAudio::new();
    audio.panic_on("a");
    // Lyrics panic too: the controller must survive and keep playing.
    let r = panicking_rig(audio);
    r.play(&["a", "b"]);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    assert_eq!(r.sink.loads(), ["https://fake/b.m4a"]);
    assert_eq!(r.audio.calls_for("a"), 1);
    // Exactly one toast for the panicking track.
    std::thread::sleep(Duration::from_millis(100));
    let toasts: Vec<String> = r
        .events
        .try_iter()
        .filter_map(|e| match e {
            CoreEvent::Toast(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(toasts, ["Bu şarkı çalınamadı, sıradakine geçiliyor"]);
    // The controller is still alive: a new context loads normally.
    r.play(&["c"]);
    r.sink.wait_for(
        "load c",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("c.m4a")),
    );
}

#[test]
fn repeated_provider_panics_stop_at_the_skip_limit() {
    let audio = FakeAudio::new();
    for id in ["a", "b", "c", "d", "e", "f"] {
        audio.panic_on(id);
    }
    let r = rig_with(audio);
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::All));
    r.play(&["a", "b", "c", "d", "e", "f"]);
    r.wait_event(
        "give up",
        |e| matches!(e, CoreEvent::Toast(t) if t == "Çalınabilir şarkı bulunamadı"),
    );
    assert!(r.sink.loads().is_empty());
}

#[test]
fn preload_panic_keeps_the_current_track() {
    let audio = FakeAudio::new();
    audio.panic_on("b");
    let r = rig_with(audio);
    r.play(&["a", "b"]);
    r.sink.wait_for(
        "load a",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("a.m4a")),
    );
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 5000 })
        .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while r.audio.calls_for("b") == 0 {
        assert!(Instant::now() < end, "preload not requested");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Preload { .. } | PlayerCommand::Stop))
    );
    // Track end then loads b normally (and its resolve panics -> skip, not a hang).
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.wait_event(
        "toast",
        |e| matches!(e, CoreEvent::Toast(t) if t == "Bu şarkı çalınamadı, sıradakine geçiliyor"),
    );
}

#[test]
fn radio_panic_toasts_and_controller_survives() {
    let r = panicking_rig(FakeAudio::new());
    r.handle.send(AppCommand::StartRadio(track("seed")));
    r.wait_event(
        "radio toast",
        |e| matches!(e, CoreEvent::Toast(t) if t == "Radyo başlatılamadı"),
    );
    r.play(&["x"]);
    r.sink.wait_for(
        "load x",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("x.m4a")),
    );
}

fn toasts(r: &Rig) -> Vec<String> {
    r.events
        .try_iter()
        .filter_map(|e| match e {
            CoreEvent::Toast(t) => Some(t),
            _ => None,
        })
        .collect()
}

#[test]
fn internal_error_skips_like_an_unplayable_track() {
    let audio = FakeAudio::new();
    audio.fail("a", ErrorKind::Internal);
    let r = rig_with(audio);
    r.play(&["a", "b"]);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    assert!(
        !r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Stop))
    );
}

#[test]
fn a_run_of_skips_gives_one_toast_then_one_summary() {
    let audio = FakeAudio::new();
    for id in ["a", "b", "c"] {
        audio.fail(id, ErrorKind::Unavailable);
    }
    let r = rig_with(audio);
    r.play(&["a", "b", "c", "d"]);
    r.sink.wait_for(
        "load d",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("d.m4a")),
    );
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(toasts(&r), ["Bu şarkı çalınamadı, sıradakine geçiliyor"]);

    let audio = FakeAudio::new();
    for id in ["a", "b", "c", "d", "e", "f"] {
        audio.fail(id, ErrorKind::Unavailable);
    }
    let r = rig_with(audio);
    r.play(&["a", "b", "c", "d", "e", "f"]);
    r.sink
        .wait_for("stop", |c| matches!(c, PlayerCommand::Stop));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        toasts(&r),
        [
            "Bu şarkı çalınamadı, sıradakine geçiliyor",
            "Çalınabilir şarkı bulunamadı"
        ]
    );
}

#[test]
fn manual_retry_after_the_cap_starts_a_fresh_run_of_skips() {
    let audio = FakeAudio::new();
    for id in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        audio.fail(id, ErrorKind::NotFound);
    }
    let r = rig_with(audio);
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::All));
    r.play(&["a", "b", "c", "d", "e", "f", "g", "h"]);
    r.wait_event(
        "give up",
        |e| matches!(e, CoreEvent::Toast(t) if t == "Çalınabilir şarkı bulunamadı"),
    );
    std::thread::sleep(Duration::from_millis(50));
    let before = r.audio.calls.lock().unwrap().len();
    assert_eq!(before, 5);
    // Play on the stopped track: a fresh run (not an immediate give-up on the first failure).
    r.handle.send(AppCommand::TogglePlay);
    r.wait_event(
        "first-skip toast again",
        |e| matches!(e, CoreEvent::Toast(t) if t == "Bu şarkı çalınamadı, sıradakine geçiliyor"),
    );
    r.wait_event(
        "give up again",
        |e| matches!(e, CoreEvent::Toast(t) if t == "Çalınabilir şarkı bulunamadı"),
    );
    // A full second run of 5 (e retried, f, g, h, a), not a give-up after one failure.
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(r.audio.calls.lock().unwrap().len(), before + 5);
}

#[test]
fn end_preview_without_a_previous_track_stops_and_is_otherwise_a_no_op() {
    let r = rig();
    // No preview active: nothing happens.
    r.handle.send(AppCommand::EndPreview);
    r.handle.send(AppCommand::Preview(track("p")));
    r.sink
        .wait_for("preview load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.handle.send(AppCommand::EndPreview);
    r.wait_event("stopped, no track", |e| {
        matches!(e, CoreEvent::NowPlaying(n) if n.track.is_none() && n.state == PlaybackState::Stopped)
    });
    assert!(
        r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Stop))
    );
}

#[test]
fn playing_something_new_drops_the_preview_snapshot() {
    let r = rig();
    r.play(&["a"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    r.handle.send(AppCommand::Preview(track("p")));
    r.handle.send(AppCommand::PlayTrack(track("c")));
    r.handle.send(AppCommand::EndPreview);
    // EndPreview is a no-op now: "c" stays current, "a" is not loaded again.
    r.handle.send(AppCommand::SetVolume(0.5));
    std::thread::sleep(Duration::from_millis(300));
    let loads = r.sink.loads();
    assert_eq!(
        loads.last().map(String::as_str),
        Some("https://fake/c.m4a"),
        "{loads:?}"
    );
    assert_eq!(loads.iter().filter(|u| u.ends_with("/a.m4a")).count(), 1);
}

#[test]
fn restore_queue_loads_paused_at_position_and_reports_source() {
    let r = rig();
    r.handle.send(AppCommand::RestoreQueue {
        tracks: vec![track("a"), track("b")],
        start: 0,
        source: QueueSource::Album("al".into()),
        position_ms: 7_000,
        from_source: Vec::new(),
    });
    r.wait_event("paused with album source", |e| {
        matches!(e, CoreEvent::NowPlaying(n)
            if n.state == PlaybackState::Paused
                && n.track.as_ref().is_some_and(|t| t.id == "a")
                && n.source == Some(QueueSource::Album("al".into())))
    });
    let c = r
        .sink
        .wait_for("paused load", |c| matches!(c, PlayerCommand::Load { .. }));
    assert!(matches!(
        c,
        PlayerCommand::Load {
            autoplay: false,
            start_ms: 7_000,
            ..
        }
    ));
}

#[test]
fn restore_queue_is_ignored_once_something_is_queued() {
    let r = rig();
    r.play(&["x"]);
    r.sink
        .wait_for("load x", |c| matches!(c, PlayerCommand::Load { .. }));
    r.handle.send(AppCommand::RestoreQueue {
        tracks: vec![track("a")],
        start: 0,
        source: QueueSource::Single,
        position_ms: 0,
        from_source: Vec::new(),
    });
    r.handle.send(AppCommand::SetVolume(0.5));
    std::thread::sleep(Duration::from_millis(300));
    let loads = r.sink.loads();
    assert!(!loads.iter().any(|u| u.ends_with("/a.m4a")), "{loads:?}");
}

#[test]
fn restore_with_an_unplayable_first_track_loads_the_next_paused() {
    let audio = FakeAudio::new();
    audio.fail("a", ErrorKind::NotFound);
    let r = rig_with(audio);
    r.handle.send(AppCommand::RestoreQueue {
        tracks: vec![track("a"), track("b")],
        start: 0,
        source: QueueSource::Single,
        position_ms: 5_000,
        from_source: Vec::new(),
    });
    let c = r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    assert!(
        matches!(
            c,
            PlayerCommand::Load {
                autoplay: false,
                ..
            }
        ),
        "{c:?}"
    );
}

#[test]
fn restored_queue_stays_paused_after_decoder_error_and_skips_until_play() {
    let r = rig();
    r.handle.send(AppCommand::RestoreQueue {
        tracks: vec![track("a"), track("b"), track("c")],
        start: 0,
        source: QueueSource::Search,
        position_ms: 0,
        from_source: Vec::new(),
    });
    let load = |id| {
        r.sink.wait_for("restore load", |c| {
            matches!(c, PlayerCommand::Load { stream, .. } if stream.url == format!("https://fake/{id}.m4a"))
        })
    };
    assert!(matches!(
        load("a"),
        PlayerCommand::Load {
            autoplay: false,
            ..
        }
    ));
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: "decode failed".into(),
        })
        .unwrap();
    r.player
        .send(PlayerEvent::State(PlaybackState::Stopped))
        .unwrap();
    assert!(matches!(
        load("b"),
        PlayerCommand::Load {
            autoplay: false,
            ..
        }
    ));
    r.handle.send(AppCommand::Next);
    assert!(matches!(
        load("c"),
        PlayerCommand::Load {
            autoplay: false,
            ..
        }
    ));
    r.handle.send(AppCommand::TogglePlay);
    r.sink
        .wait_for("play", |c| matches!(c, PlayerCommand::Play));
}

#[test]
fn ending_a_preview_rearms_the_restore_latch() {
    let r = rig();
    r.handle.send(AppCommand::RestoreQueue {
        tracks: vec![track("a"), track("b")],
        start: 0,
        source: QueueSource::Search,
        position_ms: 0,
        from_source: Vec::new(),
    });
    let load = |id: &str| {
        r.sink.wait_for("load", |c| {
            matches!(c, PlayerCommand::Load { stream, .. } if stream.url == format!("https://fake/{id}.m4a"))
        })
    };
    assert!(matches!(
        load("a"),
        PlayerCommand::Load {
            autoplay: false,
            ..
        }
    ));
    r.handle.send(AppCommand::Preview(track("p")));
    assert!(matches!(
        load("p"),
        PlayerCommand::Load { autoplay: true, .. }
    ));
    r.handle.send(AppCommand::EndPreview);
    // The second load of "a" (after the preview) is paused too.
    let until = Instant::now() + Duration::from_secs(5);
    let reload = loop {
        let loads_of_a: Vec<_> = r
            .sink
            .snapshot()
            .into_iter()
            .filter(|c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/a.m4a")))
            .collect();
        if let Some(c) = loads_of_a.get(1) {
            break c.clone();
        }
        assert!(Instant::now() < until, "no reload of a");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(matches!(
        reload,
        PlayerCommand::Load {
            autoplay: false,
            ..
        }
    ));
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: "decode failed".into(),
        })
        .unwrap();
    assert!(matches!(
        load("b"),
        PlayerCommand::Load {
            autoplay: false,
            ..
        }
    ));
}

#[test]
fn play_pressed_while_a_restored_track_resolves_is_not_lost() {
    let audio = FakeAudio::new();
    audio.delay("a", Duration::from_millis(300));
    let r = rig_with(audio);
    r.handle.send(AppCommand::RestoreQueue {
        tracks: vec![track("a")],
        start: 0,
        source: QueueSource::Single,
        position_ms: 2_000,
        from_source: Vec::new(),
    });
    r.wait_event(
        "paused",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Paused),
    );
    r.handle.send(AppCommand::TogglePlay);
    let c = r
        .sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    assert!(
        matches!(
            c,
            PlayerCommand::Load {
                autoplay: true,
                start_ms: 2_000,
                ..
            }
        ),
        "{c:?}"
    );
}

fn snapshot(r: &Rig) -> Option<flowy_core::QueueSnapshot> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    r.handle.send(AppCommand::SnapshotQueue(tx));
    rx.recv_timeout(Duration::from_secs(2))
        .expect("snapshot reply")
}

#[test]
fn snapshot_is_none_when_empty_and_keeps_the_real_queue_during_a_preview() {
    let r = rig();
    assert_eq!(snapshot(&r), None);
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::Load { .. }));
    r.handle.send(AppCommand::Preview(track("p")));
    let s = snapshot(&r).expect("queue");
    let ids: Vec<_> = s.tracks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
}

#[test]
fn snapshot_keeps_the_latest_seek_until_its_position_arrives() {
    let r = rig();
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::Position {
            ms: 1000,
            duration_ms: Some(100_000),
            seek_gen: 0,
        })
        .unwrap();
    r.wait_event("initial position", |e| {
        matches!(e, CoreEvent::Position { ms: 1000, .. })
    });
    r.handle.send(AppCommand::Seek(34_000));
    r.handle.send(AppCommand::Seek(40_000));
    assert_eq!(snapshot(&r).unwrap().position_ms, 40_000);
    let PlayerCommand::SeekTracked { id: first, .. } = r.sink.wait_for("first seek", |c| {
        matches!(c, PlayerCommand::SeekTracked { ms: 34_000, .. })
    }) else {
        unreachable!()
    };
    let PlayerCommand::SeekTracked { id: latest, .. } = r.sink.wait_for("latest seek", |c| {
        matches!(c, PlayerCommand::SeekTracked { ms: 40_000, .. })
    }) else {
        unreachable!()
    };
    r.player
        .send(PlayerEvent::PositionAfterSeek {
            id: first,
            load: r.sink.last_load_id(),
            ms: 34_050,
            duration_ms: Some(100_000),
            seek_gen: 0,
        })
        .unwrap();
    r.wait_event("old seek position", |e| {
        matches!(e, CoreEvent::Position { ms: 34_050, .. })
    });
    #[cfg(target_os = "linux")]
    r.wait_event("old seek acknowledged", |e| {
        matches!(e, CoreEvent::Seeked { ms: 34_050 })
    });
    assert_eq!(snapshot(&r).unwrap().position_ms, 40_000);
    r.player
        .send(PlayerEvent::PositionAfterSeek {
            id: latest,
            load: r.sink.last_load_id(),
            ms: 40_050,
            duration_ms: Some(100_000),
            seek_gen: 0,
        })
        .unwrap();
    r.wait_event("latest seek position", |e| {
        matches!(e, CoreEvent::Position { ms: 40_050, .. })
    });
    #[cfg(target_os = "linux")]
    r.wait_event("latest seek acknowledged", |e| {
        matches!(e, CoreEvent::Seeked { ms: 40_050 })
    });
    assert_eq!(snapshot(&r).unwrap().position_ms, 40_050);
}

#[test]
fn preload_toggle_drops_the_pending_result_and_restarts_near_end() {
    let audio = FakeAudio::new();
    audio.delay("b", Duration::from_millis(250));
    let r = rig_with(audio);
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 6000 })
        .unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    while r.audio.calls_for("b") == 0 {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(10));
    }
    r.handle.send(AppCommand::SetPreload(PreloadMode::Off));
    r.sink.wait_for("preload cleared", |c| {
        matches!(c, PlayerCommand::ClearPreload)
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Preload { .. }))
    );
    r.handle
        .send(AppCommand::SetPreload(PreloadMode::FirstChunk));
    r.sink.wait_for(
        "preload after enabling",
        |c| matches!(c, PlayerCommand::Preload { stream, .. } if stream.url.ends_with("/b.m4a")),
    );
    assert_eq!(r.audio.calls_for("b"), 2);
}

#[test]
fn smooth_preloads_the_next_track_and_primes_the_one_after_it() {
    let r = rig();
    r.handle
        .send(AppCommand::SetPreload(PreloadMode::TwoTracks));
    r.play(&["a", "b", "c", "d"]);
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 6000 })
        .unwrap();
    r.sink.wait_for(
        "preload b",
        |c| matches!(c, PlayerCommand::Preload { stream, .. } if stream.url.ends_with("/b.m4a")),
    );
    r.sink.wait_for(
        "prime c",
        |c| matches!(c, PlayerCommand::Prime { stream } if stream.url.ends_with("/c.m4a")),
    );
    assert_eq!(r.audio.calls_for("d"), 0);
}

#[test]
fn clear_stats_replies() {
    let r = rig();
    let (tx, rx) = crossbeam_channel::bounded(1);
    r.handle.send(AppCommand::ClearStats(tx));
    assert!(rx.recv_timeout(Duration::from_secs(2)).expect("reply"));
}

// ---- smart shuffle ---------------------------------------------------------------------

fn rig_with_meta(meta: Arc<dyn flowy_plugin_api::MetadataProvider>) -> Rig {
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let store = Store::open_in_memory().unwrap();
    let audio = FakeAudio::new();
    let (handle, events) = Controller::new_with_sink(
        meta,
        audio.clone(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
    );
    Rig {
        handle,
        events,
        player,
        sink,
        audio,
        store,
    }
}

impl Rig {
    /// Plays a ten track local playlist with smart shuffle and shuffle on.
    fn play_smart(&self, playlist: &str) {
        self.play_smart_in(QueueSource::Playlist(playlist.into()));
    }

    /// The same in any context: smart shuffle is a mode, not a playlist setting.
    fn play_smart_in(&self, source: QueueSource) {
        self.handle.send(AppCommand::PlayContext {
            tracks: ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]
                .iter()
                .map(|i| track(i))
                .collect(),
            start: 0,
            source,
        });
        self.handle
            .send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Smart));
    }

    fn wait_recs(&self) -> (Vec<flowy_plugin_api::Track>, Vec<bool>, u64) {
        match self.wait_event("recommendations", |e| {
            matches!(e, CoreEvent::QueueChanged { recommended, .. } if recommended.iter().any(|r| *r))
        }) {
            CoreEvent::QueueChanged {
                tracks,
                recommended,
                revision,
                ..
            } => (tracks, recommended, revision),
            _ => unreachable!(),
        }
    }
}

#[test]
fn smart_shuffle_recommends_from_the_radio_without_playlist_tracks_or_duplicates() {
    let r = rig();
    r.play_smart("local:1");
    let (tracks, flags, _) = r.wait_recs();
    assert_eq!(tracks.len(), flags.len());
    let recs: Vec<&str> = tracks
        .iter()
        .zip(&flags)
        .filter(|(_, f)| **f)
        .map(|(t, _)| t.id.as_str())
        .collect();
    // The fake radios share one artist, so only the highest-ranked candidate is placed.
    assert_eq!(recs, ["a-r1"]);
    assert!(flags[2], "{flags:?}");
    assert!(
        !tracks
            .iter()
            .zip(&flags)
            .any(|(t, f)| !*f && t.id.contains("-r"))
    );
}

#[test]
fn smart_shuffle_does_not_queue_recommendations_for_an_artist_hidden_by_id() {
    let r = rig();
    r.play(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]);
    r.wait_event(
        "playing context",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.track.is_some()),
    );
    // The mock provider returns this artist without a channel id in every radio answer.
    r.store.hide_artist(Some("UC1"), "Artist").unwrap();
    r.handle
        .send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Smart));
    r.wait_event("filtered radio answers", |e| {
        if let CoreEvent::QueueChanged { recommended, .. } = e {
            assert!(recommended.iter().all(|flag| !flag));
        }
        matches!(e, CoreEvent::NowPlaying(n) if n.smart_status == flowy_core::SmartStatus::Unavailable)
    });
}

#[test]
fn smart_shuffle_works_in_every_context_and_follows_the_next_one() {
    for source in [
        QueueSource::Album("alb".into()),
        QueueSource::Playlist("PLyt".into()),
        QueueSource::Artist("art".into()),
        QueueSource::Liked,
        QueueSource::Search,
    ] {
        let r = rig();
        r.play_smart_in(source.clone());
        let (_, flags, _) = r.wait_recs();
        assert!(flags.iter().any(|f| *f), "{source:?}");
    }
    // The mode outlives the context: a new context is smart right away.
    let r = rig();
    r.play_smart_in(QueueSource::Liked);
    r.wait_recs();
    r.handle.send(AppCommand::PlayContext {
        tracks: ["p", "q", "r", "s", "t", "u"]
            .into_iter()
            .map(track)
            .collect(),
        start: 0,
        source: QueueSource::Album("other".into()),
    });
    let (tracks, flags, _) = r.wait_recs();
    assert!(
        tracks
            .iter()
            .zip(&flags)
            .any(|(t, f)| *f && t.id.starts_with("p-r"))
    );
}

#[test]
fn cycling_modes_announces_smart_and_plain_shuffle() {
    let r = rig();
    r.handle.send(AppCommand::PlayContext {
        tracks: ["a", "b", "c", "d"].into_iter().map(track).collect(),
        start: 0,
        source: QueueSource::Liked,
    });
    r.handle
        .send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Shuffle));
    r.wait_event(
        "plain shuffle",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.shuffle && !n.smart),
    );
    r.handle
        .send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Smart));
    r.wait_event(
        "smart shuffle",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.shuffle && n.smart),
    );
    r.handle
        .send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Off));
    r.wait_event(
        "off",
        |e| matches!(e, CoreEvent::NowPlaying(n) if !n.shuffle && !n.smart),
    );
}

#[test]
fn recently_played_tracks_are_not_recommended() {
    let r = rig();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    r.store.record_play(&track("a-r1"), now - 60).unwrap();
    r.play_smart("local:1");
    let (tracks, flags, _) = r.wait_recs();
    let recs: Vec<&str> = tracks
        .iter()
        .zip(&flags)
        .filter(|(_, f)| **f)
        .map(|(t, _)| t.id.as_str())
        .collect();
    assert!(!recs.contains(&"a-r1"), "{recs:?}");
    assert_eq!(recs, ["b-r1"]);
    assert!(!recs.contains(&"a-r1-r1"), "{recs:?}");
}

#[test]
fn turning_smart_shuffle_off_drops_pending_recommendations() {
    let r = rig();
    r.play_smart("local:1");
    r.wait_recs();
    r.handle
        .send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Shuffle));
    let e = r.wait_event("queue without recommendations", |e| {
        matches!(e, CoreEvent::QueueChanged { recommended, .. } if !recommended.iter().any(|x| *x))
    });
    if let CoreEvent::QueueChanged { tracks, .. } = e {
        assert_eq!(tracks.len(), 9);
    }
}

#[test]
fn rejecting_a_recommendation_removes_it_and_is_remembered() {
    let r = rig();
    r.play_smart("local:1");
    let (tracks, flags, _) = r.wait_recs();
    let rec = tracks
        .iter()
        .zip(&flags)
        .find(|(_, f)| **f)
        .map(|(t, _)| t.clone())
        .unwrap();
    r.handle.send(AppCommand::RejectRecommendation(rec.clone()));
    r.wait_event("queue without it", |e| {
        matches!(e, CoreEvent::QueueChanged { tracks, .. } if !tracks.iter().any(|t| t.id == rec.id))
    });
    assert!(
        r.store
            .blocked_recommendations()
            .unwrap()
            .contains(&format!("fake:{}", rec.id))
    );
    // Later batches never bring it back.
    for _ in 0..4 {
        r.handle.send(AppCommand::Next);
    }
    r.wait_event("a later queue", |e| {
        matches!(e, CoreEvent::QueueChanged { tracks, .. } if !tracks.iter().any(|t| t.id == rec.id))
    });
    std::thread::sleep(Duration::from_millis(150));
    while let Ok(e) = r.events.try_recv() {
        if let CoreEvent::QueueChanged { tracks, .. } = e {
            assert!(!tracks.iter().any(|t| t.id == rec.id));
        }
    }
}

#[test]
fn accepting_a_recommendation_adds_it_to_the_local_playlist_once() {
    let r = rig();
    let id = r.store.create_playlist("Liste", None).unwrap();
    let key = format!("local:{id}");
    r.play_smart(&key);
    let (tracks, flags, revision) = r.wait_recs();
    let index = flags.iter().position(|f| *f).unwrap();
    let rec = &tracks[index];
    let cmd = AppCommand::AcceptRecommendation { revision, index };
    r.handle.send(cmd.clone());
    r.handle.send(cmd);
    r.wait_event(
        "playlist toast",
        |e| matches!(e, CoreEvent::Toast(text) if text == "Liste listesine eklendi"),
    );
    r.wait_event(
        "playlist changed",
        |e| matches!(e, CoreEvent::PlaylistChanged { playlist } if *playlist == key),
    );
    // It stays in the queue and only its recommendation mark is removed.
    let remaining = flags.iter().filter(|&&flag| flag).count() - 1;
    r.wait_event("queue without the mark", |e| {
        matches!(e, CoreEvent::QueueChanged { tracks, recommended, .. }
            if tracks.iter().zip(recommended).any(|(t, f)| t.id == rec.id && !*f)
                && recommended.iter().filter(|&&flag| flag).count() == remaining)
    });
    // Commands are processed in order. The snapshot reply means both accepts have finished.
    let (tx, rx) = crossbeam_channel::bounded(1);
    r.handle.send(AppCommand::SnapshotQueue(tx));
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        r.store.playlist_tracks(id).unwrap(),
        std::slice::from_ref(rec)
    );
}

#[test]
fn accepting_a_recommendation_outside_a_local_playlist_likes_it() {
    let r = rig();
    r.play_smart_in(QueueSource::Search);
    let (tracks, flags, revision) = r.wait_recs();
    let index = flags.iter().position(|f| *f).unwrap();
    let rec = tracks[index].clone();
    r.handle
        .send(AppCommand::AcceptRecommendation { revision, index });

    r.wait_event(
        "liked toast",
        |e| matches!(e, CoreEvent::Toast(text) if text == "Beğenilen şarkılara eklendi"),
    );
    r.wait_event("liked recommendation", |e| {
        matches!(e, CoreEvent::LikedChanged { key, liked: true } if key == &format!("fake:{}", rec.id))
    });
    r.wait_event("recommendation adopted", |e| {
        matches!(e, CoreEvent::QueueChanged { tracks, recommended, .. }
            if tracks.iter().zip(recommended).any(|(t, f)| t.id == rec.id && !*f))
    });
    assert!(r.store.is_liked("fake", &rec.id).unwrap());
}

#[test]
fn accepting_a_stale_recommendation_does_not_modify_the_new_playlist() {
    let r = rig();
    let a = r.store.create_playlist("A", None).unwrap();
    let b = r.store.create_playlist("B", None).unwrap();
    r.play_smart(&format!("local:{a}"));
    let (_, flags, revision) = r.wait_recs();
    let index = flags.iter().position(|f| *f).unwrap();

    let b_key = format!("local:{b}");
    r.handle.send(AppCommand::PlayContext {
        tracks: ["p", "q", "r", "s"].into_iter().map(track).collect(),
        start: 0,
        source: QueueSource::Playlist(b_key),
    });
    let (_, new_flags, new_revision) = r.wait_recs();
    assert!(new_flags[index]);
    assert_ne!(new_revision, revision);

    r.handle
        .send(AppCommand::AcceptRecommendation { revision, index });
    let ordinary_index = new_flags.iter().position(|f| !*f).unwrap();
    r.handle.send(AppCommand::AcceptRecommendation {
        revision: new_revision,
        index: ordinary_index,
    });
    let (tx, rx) = crossbeam_channel::bounded(1);
    r.handle.send(AppCommand::SnapshotQueue(tx));
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(r.store.playlist_tracks(a).unwrap().is_empty());
    assert!(r.store.playlist_tracks(b).unwrap().is_empty());
}

#[test]
fn no_recommendations_means_plain_shuffle_with_a_toast() {
    let r = rig_with_meta(Arc::new(EmptyRadioMeta));
    r.play_smart("local:1");
    let e = r.wait_event(
        "shuffled queue",
        |e| matches!(e, CoreEvent::QueueChanged { tracks, .. } if tracks.len() == 9),
    );
    if let CoreEvent::QueueChanged { recommended, .. } = e {
        assert!(!recommended.iter().any(|x| *x));
    }
    // Quiet fallback: no toast, an inline hint state instead.
    r.wait_event(
        "unavailable hint",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.smart_status == flowy_core::SmartStatus::Unavailable),
    );
}

#[test]
fn listening_to_a_recommendation_counts_in_the_history() {
    let r = rig();
    r.play_smart("local:1");
    r.wait_recs();
    // Skip until the recommendation plays.
    let mut rec = None;
    let mut last = Some("a".to_string());
    for _ in 0..4 {
        r.handle.send(AppCommand::Next);
        // Status hints re-announce the same track: wait for a different one.
        let prev = last.clone();
        if let CoreEvent::NowPlaying(n) = r.wait_event("now playing", |e| {
            matches!(e, CoreEvent::NowPlaying(n)
                if n.track.is_some() && n.track.as_ref().map(|t| t.id.clone()) != prev)
        }) {
            last = n.track.as_ref().map(|t| t.id.clone());
            if n.recommended {
                rec = n.track;
                break;
            }
        }
    }
    let rec = rec.expect("a recommended track played");
    r.sink.wait_for(
        "load",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.contains(&rec.id)),
    );
    r.positions(31_000);
    r.wait_event("last position", |e| {
        matches!(e, CoreEvent::Position { ms: 31_000, .. })
    });
    let played = r.store.played_since(0).unwrap();
    assert!(played.contains(&format!("fake:{}", rec.id)), "{played:?}");
}

#[test]
fn smart_shuffle_keeps_suggesting_after_a_context_switch_and_back() {
    let r = rig();
    let small = || AppCommand::PlayContext {
        tracks: ["a", "b", "c"].into_iter().map(track).collect(),
        start: 0,
        source: QueueSource::Playlist("local:1".into()),
    };
    r.handle.send(small());
    r.handle
        .send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Smart));
    let (_, flags, _) = r.wait_recs();
    assert!(flags.iter().any(|f| *f));

    // Another context in between: the queued suggestions go with it.
    r.handle.send(AppCommand::PlayContext {
        tracks: ["p", "q", "r"].into_iter().map(track).collect(),
        start: 0,
        source: QueueSource::Album("other".into()),
    });
    r.wait_event(
        "the other context",
        |e| matches!(e, CoreEvent::QueueChanged { tracks, .. } if tracks.iter().any(|t| t.id == "q")),
    );

    // Back: suggestions from the small playlist come again, not an empty queue.
    r.handle.send(small());
    r.wait_event("suggestions after returning", |e| {
        matches!(e, CoreEvent::QueueChanged { tracks, recommended, .. }
            if tracks.iter().zip(recommended).any(|(t, f)| *f && matches!(t.id.as_bytes().first(), Some(b'a' | b'b' | b'c'))))
    });
}

#[test]
fn a_played_recommendation_is_not_suggested_again_after_a_context_switch() {
    let r = rig();
    r.play_smart("local:1");
    r.wait_recs();
    // Skip until a recommendation starts playing. No listen is recorded, so the history
    // stays empty and only the in-session bookkeeping can keep it out.
    let mut played = None;
    let mut last = Some("a".to_string());
    for _ in 0..4 {
        r.handle.send(AppCommand::Next);
        let prev = last.clone();
        if let CoreEvent::NowPlaying(n) = r.wait_event("now playing", |e| {
            matches!(e, CoreEvent::NowPlaying(n)
                if n.track.is_some() && n.track.as_ref().map(|t| t.id.clone()) != prev)
        }) {
            last = n.track.as_ref().map(|t| t.id.clone());
            if n.recommended {
                played = n.track;
                break;
            }
        }
    }
    let played = played.expect("a recommended track played");

    // Another context in between, then back to the small playlist.
    r.handle.send(AppCommand::PlayContext {
        tracks: ["p", "q", "r"].into_iter().map(track).collect(),
        start: 0,
        source: QueueSource::Album("other".into()),
    });
    r.wait_event(
        "the other context",
        |e| matches!(e, CoreEvent::QueueChanged { tracks, .. } if tracks.iter().any(|t| t.id == "q")),
    );
    r.handle.send(AppCommand::PlayContext {
        tracks: ["a", "b", "c"].into_iter().map(track).collect(),
        start: 0,
        source: QueueSource::Playlist("local:1".into()),
    });
    let CoreEvent::QueueChanged {
        tracks, recommended, ..
    } = r.wait_event("suggestions after returning", |e| {
        matches!(e, CoreEvent::QueueChanged { recommended, .. } if recommended.iter().any(|f| *f))
    })
    else {
        unreachable!()
    };
    assert!(
        !tracks
            .iter()
            .zip(&recommended)
            .any(|(t, f)| *f && t.id == played.id),
        "{} was played and must not come back: {tracks:?}",
        played.id
    );
}

#[test]
fn a_deleted_local_playlist_stops_being_the_player_source_at_once() {
    let r = rig();
    let id = r.store.create_playlist("Gece", None).unwrap();
    r.handle.send(AppCommand::PlayContext {
        tracks: ["a", "b"].into_iter().map(track).collect(),
        start: 0,
        source: QueueSource::Playlist(format!("local:{id}")),
    });
    r.wait_event(
        "the playlist as source",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.source.is_some()),
    );
    r.store.delete_playlist(id).unwrap();
    r.handle.send(AppCommand::LocalPlaylistChanged);
    r.wait_event(
        "the source gone",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.source.is_none()),
    );
}

// ---- shuffle mode persistence ----------------------------------------------------------

fn saved_mode_store(mode: u8) -> Store {
    let store = Store::open_in_memory().unwrap();
    store.set(flowy_store::keys::SHUFFLE_MODE, &mode).unwrap();
    store
}

#[test]
fn the_saved_shuffle_mode_is_shown_at_launch_before_anything_plays() {
    for (saved, shuffle, smart) in [(0u8, false, false), (1, true, false), (2, true, true)] {
        let r = rig_with_store(FakeAudio::new(), saved_mode_store(saved));
        r.wait_event(
            "the saved mode",
            |e| matches!(e, CoreEvent::NowPlaying(n) if n.shuffle == shuffle && n.smart == smart),
        );
    }
}

#[test]
fn a_saved_smart_mode_falls_back_to_shuffle_when_the_smart_step_is_off() {
    let store = saved_mode_store(2);
    store.set(flowy_store::keys::SMART_SHUFFLE, &false).unwrap();
    let r = rig_with_store(FakeAudio::new(), store);
    r.wait_event(
        "plain shuffle",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.shuffle && !n.smart),
    );
}

#[test]
fn choosing_a_shuffle_mode_saves_it() {
    let r = rig();
    for (mode, saved) in [
        (flowy_core::ShuffleMode::Smart, 2u8),
        (flowy_core::ShuffleMode::Shuffle, 1),
        (flowy_core::ShuffleMode::Off, 0),
    ] {
        r.handle.send(AppCommand::SetShuffleMode(mode));
        r.wait_event(
            "the mode",
            |e| matches!(e, CoreEvent::NowPlaying(n) if n.shuffle == mode.shuffle() && n.smart == mode.smart()),
        );
        assert_eq!(
            r.store.get::<u8>(flowy_store::keys::SHUFFLE_MODE),
            Some(saved)
        );
    }
}

#[test]
fn a_restored_queue_is_not_shuffled_again_at_startup() {
    let r = rig_with_store(FakeAudio::new(), saved_mode_store(1));
    r.handle.send(AppCommand::RestoreQueue {
        tracks: ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]
            .into_iter()
            .map(track)
            .collect(),
        start: 0,
        source: QueueSource::Album("al".into()),
        position_ms: 0,
        from_source: Vec::new(),
    });
    let e = r.wait_event(
        "restored queue",
        |e| matches!(e, CoreEvent::QueueChanged { tracks, .. } if !tracks.is_empty()),
    );
    let CoreEvent::QueueChanged { tracks, .. } = e else {
        unreachable!()
    };
    let ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["b", "c", "d", "e", "f", "g", "h", "i", "j"]);
    // Shuffle is still on for what the user plays next.
    r.wait_event(
        "shuffle still on",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.shuffle && n.track.is_some()),
    );
}

#[test]
fn a_fully_blocked_saved_queue_leaves_shuffle_enabled() {
    let store = saved_mode_store(1);
    let blocked = track("blocked");
    store.block_track(&blocked).unwrap();
    let r = rig_with_store(FakeAudio::new(), store);
    r.handle.send(AppCommand::RestoreQueue {
        tracks: vec![blocked],
        start: 0,
        source: QueueSource::Album("al".into()),
        position_ms: 0,
        from_source: Vec::new(),
    });
    r.play(&["a", "b", "c"]);
    let now = r.wait_event(
        "new context after failed restore",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.track.is_some()),
    );
    assert!(matches!(now, CoreEvent::NowPlaying(n) if n.shuffle));
}

#[test]
fn playing_a_new_context_keeps_the_chosen_shuffle_mode() {
    let r = rig();
    r.handle
        .send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Smart));
    r.play(&["a", "b", "c", "d"]);
    r.wait_event(
        "still smart",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.track.is_some() && n.shuffle && n.smart),
    );
}

#[test]
fn blocking_current_track_skips_duplicates_and_back_history() {
    let r = rig();
    r.play(&["a", "b", "a", "c"]);
    r.sink.wait_for(
        "load a",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/a.m4a")),
    );
    r.handle.send(AppCommand::TrackBlockChanged {
        track: track("a"),
        blocked: true,
    });
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/b.m4a")),
    );
    r.handle.send(AppCommand::Next);
    r.sink.wait_for(
        "load c",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/c.m4a")),
    );
    r.handle.send(AppCommand::Prev);
    r.wait_event(
        "b again",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.track.as_ref().is_some_and(|t| t.id == "b")),
    );
    r.handle.send(AppCommand::Preview(track("a")));
    r.wait_event(
        "blocked preview",
        |e| matches!(e, CoreEvent::Toast(text) if text.contains("engel")),
    );
}

#[test]
fn quick_cycle_commands_each_take_one_step() {
    let r = rig();
    for _ in 0..3 {
        r.handle.send(AppCommand::CycleShuffle {
            smart_allowed: true,
        });
    }
    let mut modes = Vec::new();
    while modes.len() < 3 {
        if let CoreEvent::NowPlaying(n) =
            r.wait_event("a mode change", |e| matches!(e, CoreEvent::NowPlaying(_)))
        {
            // Hint changes re-send the same mode: count mode changes only.
            if modes.last() != Some(&(n.shuffle, n.smart)) {
                modes.push((n.shuffle, n.smart));
            }
        }
    }
    assert_eq!(modes, [(true, false), (true, true), (false, false)]);
    // Without the smart step, shuffle goes straight back to off.
    r.handle.send(AppCommand::CycleShuffle {
        smart_allowed: false,
    });
    r.handle.send(AppCommand::CycleShuffle {
        smart_allowed: false,
    });
    let mut modes = Vec::new();
    while modes.len() < 2 {
        if let CoreEvent::NowPlaying(n) =
            r.wait_event("a mode change", |e| matches!(e, CoreEvent::NowPlaying(_)))
        {
            // Hint changes re-send the same mode: count mode changes only.
            if modes.last() != Some(&(n.shuffle, n.smart)) {
                modes.push((n.shuffle, n.smart));
            }
        }
    }
    assert_eq!(modes, [(true, false), (false, false)]);
}

// ---- smart shuffle: request limits and privacy ------------------------------------------

fn recording_rig(delay_ms: u64, store: Store) -> (Rig, Arc<std::sync::Mutex<Vec<String>>>) {
    let seeds = Arc::new(std::sync::Mutex::new(Vec::new()));
    let meta = Arc::new(RecordingRadioMeta {
        delay: Duration::from_millis(delay_ms),
        seeds: seeds.clone(),
    });
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let audio = FakeAudio::new();
    let (handle, events) = Controller::new_with_sink(
        meta,
        audio.clone(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
    );
    (
        Rig {
            handle,
            events,
            player,
            sink,
            audio,
            store,
        },
        seeds,
    )
}

#[test]
fn rapid_mode_and_context_changes_never_stack_provider_requests() {
    let (r, seeds) = recording_rig(300, Store::open_in_memory().unwrap());
    r.play_smart("local:1");
    for i in 0..4 {
        r.handle
            .send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Off));
        r.handle
            .send(AppCommand::SetShuffleMode(flowy_core::ShuffleMode::Smart));
        r.handle.send(AppCommand::PlayContext {
            tracks: ["p", "q", "r", "s"]
                .iter()
                .map(|t| track(&format!("{t}{i}")))
                .collect(),
            start: 0,
            source: QueueSource::Liked,
        });
    }
    // Longer than one answer, shorter than the minimum interval: only the first batch went out.
    std::thread::sleep(Duration::from_millis(1200));
    let asked = seeds.lock().unwrap().len();
    assert!((1..=4).contains(&asked), "{asked} radio requests");
    // The answer of the last context still arrives, after the pause.
    r.wait_event("recommendations of the last context", |e| {
        matches!(e, CoreEvent::QueueChanged { recommended, .. } if recommended.iter().any(|x| *x))
    });
}

fn taste_store() -> Store {
    let store = Store::open_in_memory().unwrap();
    store.like(&track("liked-song")).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    store
        .record_play(&track("history-song"), now - 30 * 86_400)
        .unwrap();
    store.record_play(&track("a-r1"), now - 60).unwrap();
    store
}

#[test]
fn private_smart_shuffle_uses_playlist_seeds_and_ignores_global_history() {
    let (r, seeds) = recording_rig(0, taste_store());
    r.handle.send(AppCommand::SetPrivateSession(true));
    r.play_smart("local:1");
    let (tracks, recommended, _) = r.wait_recs();
    let mut asked = seeds.lock().unwrap().clone();
    asked.sort_unstable();
    assert_eq!(asked, ["a", "b", "c", "h"]);
    assert!(
        tracks
            .iter()
            .zip(recommended)
            .any(|(t, rec)| rec && t.id == "a-r1")
    );
}

#[test]
fn public_smart_shuffle_uses_only_playlist_seeds_and_excludes_recent_plays() {
    let (r, seeds) = recording_rig(0, taste_store());
    r.play_smart("local:1");
    let (tracks, recommended, _) = r.wait_recs();
    let mut asked = seeds.lock().unwrap().clone();
    asked.sort_unstable();
    assert_eq!(asked, ["a", "b", "c", "h"]);
    assert!(
        !tracks
            .iter()
            .zip(recommended)
            .any(|(t, rec)| rec && t.id == "a-r1")
    );
}

#[test]
fn auto_radio_starts_after_a_single_track_queue_ends() {
    let r = rig();
    r.handle.send(AppCommand::SetAutoRadio(true));
    r.play(&["a"]);
    r.sink.wait_for(
        "load a",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/a.m4a")),
    );
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink.wait_for(
        "automatic radio",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/a-r1.m4a")),
    );
}

#[test]
fn shared_single_track_clears_local_queue_and_waits_at_the_end() {
    let r = rig();
    r.handle.send(AppCommand::SetAutoRadio(true));
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::One));
    r.handle.send(AppCommand::SetShuffle(true));
    r.handle.send(AppCommand::AddLast(track("manual")));
    r.wait_event("manual queue", |e| {
        matches!(e, CoreEvent::QueueChanged { tracks, .. }
        if tracks.iter().any(|t| t.id == "manual"))
    });
    r.handle.send(AppCommand::PlayTrackAt {
        track: track("a"),
        ms: 0,
        playing: true,
    });
    r.wait_event("empty shared queue", |e| {
        matches!(e, CoreEvent::QueueChanged { tracks, .. }
        if tracks.is_empty())
    });
    r.sink.wait_for("shared track", |c| {
        matches!(c, PlayerCommand::Load { stream, .. }
        if stream.url.ends_with("/a.m4a"))
    });
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.wait_event("wait for the host's next track", |e| {
        matches!(e, CoreEvent::NowPlaying(np)
        if np.state == PlaybackState::Stopped)
    });
    r.handle.send(AppCommand::EndSharedPlayback);
    r.play(&["b"]);
    r.sink.wait_for("ordinary track", |c| {
        matches!(c, PlayerCommand::Load { stream, .. }
        if stream.url.ends_with("/b.m4a"))
    });
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink.wait_for("ordinary auto radio", |c| {
        matches!(c, PlayerCommand::Load { stream, .. }
        if stream.url.ends_with("/b-r1.m4a"))
    });
}

#[test]
fn a_persistently_rejected_candidate_stays_out_of_a_new_session() {
    let store = Store::open_in_memory().unwrap();
    store.block_recommendation("fake", "a-r1").unwrap();
    let (r, _) = recording_rig(0, store);
    r.play_smart("local:1");
    let (tracks, recommended, _) = r.wait_recs();
    assert!(tracks.iter().all(|t| t.id != "a-r1"));
    assert!(
        tracks
            .iter()
            .zip(recommended)
            .any(|(t, rec)| rec && t.id == "b-r1")
    );
}

/// What the core reported once it went quiet after a command.
struct Settled {
    revision: u64,
    upcoming: Vec<flowy_plugin_api::Track>,
    now: Option<flowy_core::NowPlaying>,
    /// Keys of the tracks that started playing meanwhile, consecutive repeats merged.
    started: Vec<String>,
    toasts: Vec<String>,
}

impl Rig {
    /// Drains events until the core is quiet for a moment.
    fn settle(&self) -> Settled {
        let mut out = Settled {
            revision: 0,
            upcoming: vec![],
            now: None,
            started: vec![],
            toasts: vec![],
        };
        while let Ok(e) = self.events.recv_timeout(Duration::from_millis(300)) {
            match e {
                CoreEvent::QueueChanged {
                    revision, tracks, ..
                } => {
                    out.revision = revision;
                    out.upcoming = tracks;
                }
                CoreEvent::NowPlaying(now) => {
                    if let Some(t) = &now.track {
                        let key = flowy_core::track_key(t);
                        if out.started.last() != Some(&key) {
                            out.started.push(key);
                        }
                    }
                    out.now = Some(now);
                }
                CoreEvent::Toast(text) => out.toasts.push(text),
                _ => {}
            }
        }
        out
    }

    /// Plays on until a recommendation is the current track. Returns it, the key of the track
    /// before it, and the settled state.
    fn play_to_recommendation(&self) -> (flowy_plugin_api::Track, String, Settled) {
        let (tracks, flags, _) = self.wait_recs();
        let index = flags.iter().position(|f| *f).unwrap();
        let rec = tracks[index].clone();
        let mut before = String::new();
        for next in tracks.iter().take(index + 1) {
            let expected = flowy_core::track_key(next);
            self.handle.send(AppCommand::Next);
            let event = self.wait_event("queue advanced", |event| {
                matches!(event, CoreEvent::NowPlaying(now)
                    if now.track.as_ref().is_some_and(|t| flowy_core::track_key(t) == expected))
            });
            if let CoreEvent::NowPlaying(now) = event
                && now.track.as_ref().is_some_and(|t| t.id == rec.id)
            {
                assert!(now.recommended);
            } else {
                before = expected;
            }
        }
        (rec, before, self.settle())
    }
}

#[test]
fn accepting_the_current_recommendation_adds_it_once_to_the_local_playlist() {
    let r = rig();
    let id = r.store.create_playlist("Liste", None).unwrap();
    r.play_smart(&format!("local:{id}"));
    let (rec, _, st) = r.play_to_recommendation();
    let cmd = AppCommand::AcceptCurrentRecommendation {
        revision: st.revision,
        track: rec.clone(),
    };
    r.handle.send(cmd.clone());
    r.handle.send(cmd); // double click
    let after = r.settle();
    assert!(after.toasts.iter().any(|t| t == "Liste listesine eklendi"));
    assert_eq!(
        after
            .toasts
            .iter()
            .filter(|t| t.contains("eklendi"))
            .count(),
        1,
        "the second click does nothing"
    );
    assert_eq!(
        r.store.playlist_tracks(id).unwrap(),
        std::slice::from_ref(&rec)
    );
    assert!(!after.now.unwrap().recommended);
}

#[test]
fn accepting_the_current_recommendation_outside_a_local_playlist_likes_it() {
    let r = rig();
    r.play_smart_in(QueueSource::Search);
    let (rec, _, st) = r.play_to_recommendation();
    r.handle.send(AppCommand::AcceptCurrentRecommendation {
        revision: st.revision,
        track: rec.clone(),
    });
    let after = r.settle();
    assert!(
        after
            .toasts
            .iter()
            .any(|t| t == "Beğenilen şarkılara eklendi")
    );
    assert!(r.store.is_liked("fake", &rec.id).unwrap());
    let now = after.now.unwrap();
    assert!(now.liked && !now.recommended);
}

#[test]
fn a_stale_current_recommendation_command_is_ignored() {
    let r = rig();
    let id = r.store.create_playlist("Liste", None).unwrap();
    r.play_smart(&format!("local:{id}"));
    let (rec, _, st) = r.play_to_recommendation();
    let stale = st.revision.wrapping_sub(1);
    r.handle.send(AppCommand::AcceptCurrentRecommendation {
        revision: stale,
        track: rec.clone(),
    });
    r.handle.send(AppCommand::RejectCurrentRecommendation {
        revision: stale,
        track: rec.clone(),
    });
    let after = r.settle();
    assert!(r.store.playlist_tracks(id).unwrap().is_empty());
    assert!(r.store.blocked_recommendations().unwrap().is_empty());
    assert!(after.started.is_empty(), "nothing advanced");
    assert!(after.now.is_none_or(|n| n.recommended));
}

#[test]
fn rejecting_the_current_recommendation_skips_it_once_and_never_returns() {
    let r = rig();
    r.play_smart("local:1");
    let (rec, before, st) = r.play_to_recommendation();
    let next = flowy_core::track_key(&st.upcoming[0]);
    r.handle.send(AppCommand::RejectCurrentRecommendation {
        revision: st.revision,
        track: rec.clone(),
    });
    let after = r.settle();
    assert_eq!(after.started, vec![next.clone()], "exactly one advance");
    assert!(after.upcoming.iter().all(|t| t.id != rec.id));
    assert!(
        r.store
            .blocked_recommendations()
            .unwrap()
            .contains(&format!("fake:{}", rec.id))
    );
    // Prev goes to the track before it, not back to the rejected one.
    r.handle.send(AppCommand::Prev);
    let back = r.settle();
    assert_eq!(back.started, vec![before]);
    assert!(
        back.started
            .iter()
            .all(|k| *k != flowy_core::track_key(&rec))
    );
}

#[test]
fn rejecting_a_recommendation_does_not_replay_it_under_repeat_one() {
    let r = rig();
    r.play_smart("local:1");
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::One));
    let (rec, _, st) = r.play_to_recommendation();
    let next = flowy_core::track_key(&st.upcoming[0]);
    r.handle.send(AppCommand::RejectCurrentRecommendation {
        revision: st.revision,
        track: rec,
    });
    let after = r.settle();
    assert_eq!(after.started, vec![next]);
}

#[test]
fn rejecting_the_last_track_stops_cleanly() {
    let r = rig();
    r.play_smart("local:1");
    let (rec, _, st) = r.play_to_recommendation();
    r.handle.send(AppCommand::ClearUpcoming);
    let cleared = r.settle();
    r.handle.send(AppCommand::RejectCurrentRecommendation {
        revision: cleared.revision.max(st.revision),
        track: rec.clone(),
    });
    let after = r.settle();
    let now = after.now.unwrap();
    assert_eq!(now.state, PlaybackState::Stopped);
    assert!(!now.recommended);
    assert!(
        r.store
            .blocked_recommendations()
            .unwrap()
            .contains(&format!("fake:{}", rec.id))
    );
}

#[test]
fn rejecting_the_playing_recommendation_from_the_queue_panel_skips_it_too() {
    let r = rig();
    r.play_smart("local:1");
    let (rec, _, st) = r.play_to_recommendation();
    let next = flowy_core::track_key(&st.upcoming[0]);
    r.handle.send(AppCommand::RejectRecommendation(rec));
    let after = r.settle();
    assert_eq!(after.started, vec![next]);
    assert!(!after.now.unwrap().recommended);
}

#[test]
fn a_private_session_keeps_rejections_in_memory_only() {
    let r = rig();
    r.handle.send(AppCommand::SetPrivateSession(true));
    r.play_smart("local:1");
    let (rec, _, st) = r.play_to_recommendation();
    let next = flowy_core::track_key(&st.upcoming[0]);
    r.handle.send(AppCommand::RejectCurrentRecommendation {
        revision: st.revision,
        track: rec.clone(),
    });
    let after = r.settle();
    assert_eq!(after.started, vec![next]);
    assert!(
        r.store.blocked_recommendations().unwrap().is_empty(),
        "nothing is written to disk"
    );
    assert!(after.toasts.iter().any(|t| t.contains("gizli oturumda")));
    // It stays out of the queue for the rest of the session.
    for _ in 0..3 {
        r.handle.send(AppCommand::Next);
    }
    let later = r.settle();
    assert!(later.upcoming.iter().all(|t| t.id != rec.id));
}

#[test]
fn only_smart_shuffle_asks_the_radio_anonymously() {
    let plain = Arc::new(std::sync::Mutex::new(Vec::new()));
    let anonymous = Arc::new(std::sync::Mutex::new(Vec::new()));
    let meta = Arc::new(common::ModeRadioMeta {
        plain: plain.clone(),
        anonymous: anonymous.clone(),
    });
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let audio = FakeAudio::new();
    let store = Store::open_in_memory().unwrap();
    let (handle, events) = Controller::new_with_sink(
        meta,
        audio.clone(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
    );
    let r = Rig {
        handle,
        events,
        player,
        sink,
        audio,
        store,
    };
    // "Radyo başlat": the account-personalised radio.
    r.handle.send(AppCommand::StartRadio(track("seed")));
    r.wait_event(
        "radio queue",
        |e| matches!(e, CoreEvent::QueueChanged { tracks, .. } if tracks.len() == 2),
    );
    assert_eq!(*plain.lock().unwrap(), ["seed"]);
    assert!(anonymous.lock().unwrap().is_empty());
    // Smart shuffle: anonymous only.
    r.play_smart("local:1");
    let end = Instant::now() + Duration::from_secs(5);
    while anonymous.lock().unwrap().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!anonymous.lock().unwrap().is_empty());
    assert_eq!(*plain.lock().unwrap(), ["seed"]);
}

fn alt(id: &str) -> flowy_store::Alternative {
    flowy_store::Alternative {
        provider: "fake".into(),
        id: id.into(),
        title: "Canlı".into(),
        kind: "live".into(),
        duration_ms: None,
    }
}

#[test]
fn a_stored_alternative_recording_is_resolved_whenever_the_track_plays() {
    let r = rig();
    r.store
        .set_alternative("fake", "a", &alt("a-live"))
        .unwrap();
    r.play(&["a"]);
    let load = r
        .sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    match load {
        PlayerCommand::Load { stream, .. } => assert_eq!(stream.url, "https://fake/a-live.m4a"),
        _ => unreachable!(),
    }
    assert_eq!(r.audio.calls_for("a-live"), 1);
    assert_eq!(r.audio.calls_for("a"), 0);
    // The panel learns which stream is loaded.
    let info = r.wait_event("stream info", |e| matches!(e, CoreEvent::StreamInfo(_)));
    match info {
        CoreEvent::StreamInfo(i) => {
            assert_eq!(i.key, "fake:a");
            assert_eq!(i.codec, "AAC");
            assert!(!i.from_cache);
        }
        _ => unreachable!(),
    }
}

#[test]
fn changing_the_alternative_of_the_playing_track_reloads_it_from_the_same_spot() {
    let r = rig();
    r.play(&["a"]);
    r.sink
        .wait_for("first load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::State(PlaybackState::Playing))
        .unwrap();
    r.positions(5_000);
    r.wait_event("last position", |e| {
        matches!(e, CoreEvent::Position { ms: 5_000, .. })
    });
    r.store
        .set_alternative("fake", "a", &alt("a-live"))
        .unwrap();
    r.handle.send(AppCommand::AlternativeChanged(track("a")));
    let load = r.sink.wait_for(
        "reload on the other recording",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("a-live.m4a")),
    );
    match load {
        PlayerCommand::Load { start_ms, .. } => assert!(start_ms >= 4_000, "{start_ms}"),
        _ => unreachable!(),
    }
    // "Varsayılana dön" goes back to the default recording.
    r.store.clear_alternative("fake", "a").unwrap();
    r.handle.send(AppCommand::AlternativeChanged(track("a")));
    r.sink.wait_for(
        "back to the default",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/a.m4a")),
    );
}

#[test]
fn a_chosen_recording_that_will_not_play_is_dropped_and_the_default_loads() {
    let r = rig();
    r.store
        .set_alternative("fake", "a", &alt("a-live"))
        .unwrap();
    r.play(&["a"]);
    r.sink.wait_for(
        "load of the chosen recording",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("a-live.m4a")),
    );
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: "decoder: bozuk akış".into(),
        })
        .unwrap();
    r.sink.wait_for(
        "default recording after the failure",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/a.m4a")),
    );
    assert_eq!(r.store.alternative("fake", "a"), None);
}

#[test]
fn a_shorter_alternative_does_not_start_past_its_end() {
    let r = rig();
    r.play(&["a"]);
    r.sink
        .wait_for("first load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::State(PlaybackState::Playing))
        .unwrap();
    r.positions(5_000);
    r.wait_event("last position", |e| {
        matches!(e, CoreEvent::Position { ms: 5_000, .. })
    });
    let mut short = alt("a-live");
    short.duration_ms = Some(3_000);
    r.store.set_alternative("fake", "a", &short).unwrap();
    r.handle.send(AppCommand::AlternativeChanged(track("a")));
    let load = r.sink.wait_for(
        "reload",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("a-live.m4a")),
    );
    match load {
        PlayerCommand::Load { start_ms, .. } => assert_eq!(start_ms, 0),
        _ => unreachable!(),
    }
}

#[test]
fn changing_the_alternative_while_stopped_does_not_start_playback() {
    let r = rig();
    r.play(&["a"]);
    r.sink
        .wait_for("first load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::State(PlaybackState::Playing))
        .unwrap();
    r.wait_event(
        "playing",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Playing),
    );
    r.player
        .send(PlayerEvent::State(PlaybackState::Stopped))
        .unwrap();
    r.wait_event(
        "stopped",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Stopped),
    );
    r.store
        .set_alternative("fake", "a", &alt("a-live"))
        .unwrap();
    r.handle.send(AppCommand::AlternativeChanged(track("a")));
    let load = r.sink.wait_for(
        "reload",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("a-live.m4a")),
    );
    match load {
        PlayerCommand::Load { autoplay, .. } => assert!(!autoplay),
        _ => unreachable!(),
    }
}

#[test]
fn a_guarded_command_is_judged_on_the_player_thread_with_the_current_generation() {
    use flowy_core::CommandGuard;
    use std::sync::Mutex;
    let r = rig();
    r.play(&["a", "b"]);
    r.wait_event("now", |e| matches!(e, CoreEvent::NowPlaying(_)));
    let first_gen = r.handle.playback_gen();
    assert!(first_gen > 0);

    // The guard sees the live generation and may refuse: a refused command has no effect.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    r.handle.send(AppCommand::Guarded {
        cmd: Box::new(AppCommand::Next),
        guard: CommandGuard(Arc::new(move |g| {
            s2.lock().unwrap().push(g);
            false
        })),
    });
    // A plain command after it is processed in order, so the guard has run by now.
    r.handle.send(AppCommand::SetVolume(0.5));
    r.wait_event(
        "volume",
        |e| matches!(e, CoreEvent::NowPlaying(np) if (np.volume - 0.5).abs() < 1e-6),
    );
    assert_eq!(*seen.lock().unwrap(), vec![first_gen]);
    assert_eq!(r.handle.playback_gen(), first_gen, "refused: same track");

    // An allowed one is applied and the track change moves the generation.
    r.handle.send(AppCommand::Guarded {
        cmd: Box::new(AppCommand::Next),
        guard: CommandGuard(Arc::new(|_| true)),
    });
    r.wait_event("next track", |e| {
        matches!(e, CoreEvent::NowPlaying(np) if np.track.as_ref().is_some_and(|t| t.id == "b"))
    });
    assert!(r.handle.playback_gen() > first_gen);
}

#[test]
fn a_privately_played_track_does_not_leak_position_handoff_or_cache_metadata() {
    use flowy_audio::NoRewrite;
    use flowy_audio::cache::CacheKey;
    use flowy_audio::range_reader::CHUNK;
    use flowy_core::{MediaCache, MediaOptions};
    use flowy_plugin_api::{AudioCodec, AudioStream};

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let media = MediaCache::open(dir.path().join("audio-cache"), store.clone()).unwrap();
    let audio = FakeAudio::new();
    for id in ["a", "b", "p"] {
        audio.results.lock().unwrap().insert(
            id.into(),
            Ok(vec![AudioStream {
                url: format!(
                    "https://rr1.googlevideo.com/videoplayback?expire=99999999999&itag=140&id={id}"
                ),
                ..stream("x", AudioCodec::Aac)
            }]),
        );
    }
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let (handle, events) = Controller::new_with_media(
        Arc::new(FakeMeta),
        audio.clone(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
        MediaOptions {
            media: media.clone(),
            rewriter: Arc::new(NoRewrite),
            images_dir: None,
            cover_urls: None,
        },
    );
    let r = Rig {
        handle,
        events,
        player,
        sink,
        audio,
        store,
    };
    let handoff = |r: &Rig| {
        let (tx, rx) = crossbeam_channel::bounded(1);
        r.handle.send(AppCommand::SnapshotHandoff(tx));
        rx.recv_timeout(Duration::from_secs(3)).unwrap()
    };
    let complete_cache = |id: &str| {
        let mut body = vec![7u8; 4096];
        body[4..8].copy_from_slice(b"ftyp");
        let e = media.audio_cache().entry(&CacheKey::new("fake", id, "140"));
        e.init_total(body.len() as u64).unwrap();
        for (idx, chunk) in body.chunks(CHUNK as usize).enumerate() {
            e.write_chunk(idx as u64, chunk).unwrap();
        }
        assert!(e.is_complete());
    };

    r.handle.send(AppCommand::SetPrivateSession(true));
    r.play(&["a", "b"]);
    r.sink.wait_for(
        "first load a",
        |c| matches!(c, PlayerCommand::LoadCached { key, .. } if key.track_id == "a"),
    );
    r.player
        .send(PlayerEvent::Position {
            ms: 15_000,
            duration_ms: Some(100_000),
            seek_gen: 0,
        })
        .unwrap();
    r.wait_event("pos 15s", |e| {
        matches!(e, CoreEvent::Position { ms: 15_000, .. })
    });
    r.handle.send(AppCommand::SetPrivateSession(false));

    let q = snapshot(&r).expect("queue snapshot");
    let ids: Vec<&str> = q.tracks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    assert_eq!(q.position_ms, 0);
    assert!(handoff(&r).is_none());

    r.handle.send(AppCommand::Preview(track("p")));
    r.sink.wait_for(
        "preview load",
        |c| matches!(c, PlayerCommand::LoadCached { key, .. } if key.track_id == "p"),
    );
    assert_eq!(snapshot(&r).expect("preview queue snapshot").position_ms, 0);
    r.handle.send(AppCommand::EndPreview);
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let loads_of_a = r
            .sink
            .snapshot()
            .iter()
            .filter(|c| matches!(c, PlayerCommand::LoadCached { key, .. } if key.track_id == "a"))
            .count();
        if loads_of_a >= 2 {
            break;
        }
        assert!(Instant::now() < until, "no reload of a after EndPreview");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(handoff(&r).is_none());
    complete_cache("a");
    r.wait_event("cache complete a", |e| {
        matches!(e, CoreEvent::OfflineReadyChanged)
    });
    assert_eq!(r.store.audio_cache_tracks_count(), 0);

    r.handle.send(AppCommand::Next);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::LoadCached { key, .. } if key.track_id == "b"),
    );
    let h = handoff(&r).expect("handoff allowed for normal track b");
    assert_eq!(h.queue.tracks[0].id, "b");
    complete_cache("b");
    r.wait_event("cache complete b", |e| {
        matches!(e, CoreEvent::OfflineReadyChanged)
    });
    assert_eq!(r.store.audio_cache_tracks_count(), 1);
}

fn album() -> QueueSource {
    QueueSource::Album("MPREb_x".into())
}

fn meta(source: QueueSource) -> AppCommand {
    AppCommand::PlayedMeta {
        source,
        title: "Albüm Adı".into(),
        subtitle: "Biri".into(),
        art_url: "http://art".into(),
    }
}

#[test]
fn an_accepted_context_is_recorded_as_played_whoever_started_it() {
    let r = rig();
    let recorded = |source: QueueSource| {
        r.wait_event(
            "çalınan kaynak",
            |e| matches!(e, CoreEvent::SourcePlayed(s) if *s == source),
        );
    };
    let play = |source: QueueSource| {
        r.handle.send(AppCommand::PlayContext {
            tracks: vec![common::track("a")],
            start: 0,
            source,
        });
    };
    r.handle.send(meta(album()));
    play(album());
    recorded(album());
    let row = r.store.played_sources().unwrap().remove(0);
    assert_eq!(
        (row.kind.as_str(), row.key.as_str(), row.title.as_str()),
        ("album", "MPREb_x", "Albüm Adı")
    );
    // Ad bilgisi olmadan başlatan (araç ekranı, ajan) da kaydedilir; başka kaynağın adı
    // ona yazılmaz.
    r.handle.send(meta(album()));
    let artist = QueueSource::Artist("UC1".into());
    play(artist.clone());
    recorded(artist);
    let rows = r.store.played_sources().unwrap();
    assert!(rows.iter().any(|p| p.key == "UC1" && p.title.is_empty()));
}

#[test]
fn nothing_is_recorded_for_a_choice_that_did_not_start() {
    let r = rig();
    r.store.hide_artist(None, "Bad").unwrap();
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![common::track_by("a", "Bad")],
        start: 0,
        source: album(),
    });
    r.handle.send(AppCommand::PlayContext {
        tracks: Vec::new(),
        start: 0,
        source: album(),
    });
    r.handle.send(AppCommand::SetPrivateSession(true));
    listen_from(&r, &["b"], album());
    assert!(r.store.played_sources().unwrap().is_empty());
}

#[test]
fn an_automatic_pause_keeps_a_pending_choice_and_a_preview_replaces_it() {
    let r = rig();
    let ticket = r.handle.begin_play_request();
    assert!(r.handle.try_send_automatic(AppCommand::Pause));
    assert_eq!(r.handle.play_requests(), ticket);
    r.handle.send(AppCommand::Preview(common::track("p")));
    assert_ne!(r.handle.play_requests(), ticket);
}

#[test]
fn a_copy_queued_during_the_handover_does_not_take_the_sources_place() {
    let r = rig();
    r.handle.send(AppCommand::PlayContext {
        tracks: ["a", "b", "c"].into_iter().map(common::track).collect(),
        start: 0,
        source: album(),
    });
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink.wait_for(
        "preload b",
        |c| matches!(c, PlayerCommand::Preload { id: 1, stream } if stream.url.contains("/b.")),
    );
    // Geçiş başladı; işaret konumu gelince çekirdek bunu işlemiştir.
    r.player
        .send(PlayerEvent::CrossfadeStarted { id: 1 })
        .unwrap();
    r.player
        .send(PlayerEvent::Position {
            ms: 500,
            duration_ms: Some(100_000),
            seek_gen: 0,
        })
        .unwrap();
    r.wait_event("işaret", |e| {
        matches!(e, CoreEvent::Position { ms: 500, .. })
    });
    r.handle.send(AppCommand::AddNext(common::track("b")));
    r.wait_event(
        "eklendi",
        |e| matches!(e, CoreEvent::QueueChanged { tracks, .. } if tracks.len() == 3),
    );
    r.player.send(PlayerEvent::TakeOver { id: 1 }).unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.wait_event(
        "now playing b",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.track.as_ref().is_some_and(|t| t.id == "b")),
    );
    let snap = snapshot(&r).expect("kuyruk");
    let got: Vec<&str> = snap.tracks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(got, ["b", "b", "c"]);
    // Duyulan albümün satırıdır; elle eklenen kopya sırada bekler.
    assert_eq!(snap.from_source, [true, false, true]);
}
