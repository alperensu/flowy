//! SponsorBlock integration in the controller (no network: a fake segment source).

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use common::*;
use crossbeam_channel::{Receiver, Sender};
use flowy_audio::{PlayerCommand, PlayerEvent};
use flowy_core::{AppCommand, Controller, ControllerHandle, CoreEvent, QueueSource};
use flowy_plugin_api::Track;
use flowy_sponsorblock::{Segment, SegmentSource};
use flowy_store::Store;

#[derive(Default)]
struct FakeSegments {
    by_id: Mutex<HashMap<String, Vec<Segment>>>,
    delays: Mutex<HashMap<String, Duration>>,
    calls: Mutex<Vec<String>>,
}

impl FakeSegments {
    fn with(id: &str, segs: &[(f64, f64)]) -> Arc<Self> {
        let f = Arc::new(Self::default());
        f.set(id, segs);
        f
    }

    fn set(&self, id: &str, segs: &[(f64, f64)]) {
        self.by_id.lock().unwrap().insert(
            id.into(),
            segs.iter()
                .map(|&(start, end)| Segment { start, end })
                .collect(),
        );
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl SegmentSource for FakeSegments {
    async fn segments(&self, video_id: &str) -> Result<Vec<Segment>, String> {
        self.calls.lock().unwrap().push(video_id.into());
        let delay = self.delays.lock().unwrap().get(video_id).copied();
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        Ok(self
            .by_id
            .lock()
            .unwrap()
            .get(video_id)
            .cloned()
            .unwrap_or_default())
    }
}

struct Rig {
    handle: ControllerHandle,
    events: Receiver<CoreEvent>,
    player: Sender<PlayerEvent>,
    sink: Arc<RecordingSink>,
    segments: Arc<FakeSegments>,
}

fn rig(segments: Arc<FakeSegments>) -> Rig {
    rig_with_store(segments, Store::open_in_memory().unwrap())
}

fn rig_with_store(segments: Arc<FakeSegments>, store: Store) -> Rig {
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let (handle, events) = Controller::new_with_sink_and_segments(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store,
        segments.clone(),
    );
    Rig {
        handle,
        events,
        player,
        sink,
        segments,
    }
}

fn yt(id: &str) -> Track {
    let mut t = track(id);
    t.provider = "ytmusic".into();
    t
}

impl Rig {
    fn play(&self, tracks: Vec<Track>) {
        self.handle.send(AppCommand::PlayContext {
            tracks,
            start: 0,
            source: QueueSource::Search,
        });
        self.sink
            .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    }

    fn at(&self, ms: u64) {
        self.player
            .send(PlayerEvent::Position {
                ms,
                duration_ms: Some(100_000),
                seek_gen: 0,
            })
            .unwrap();
        self.wait_event(
            "position",
            |e| matches!(e, CoreEvent::Position { ms: m, .. } if *m == ms),
        );
    }

    fn wait_event(&self, what: &str, pred: impl Fn(&CoreEvent) -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(e) if pred(&e) => return,
                Ok(_) => {}
                Err(_) => panic!("timed out waiting for {what}"),
            }
        }
    }

    /// Waits until the fake source was asked `n` times (the answer is applied shortly after).
    fn wait_calls(&self, n: usize) {
        let end = Instant::now() + Duration::from_secs(5);
        while self.segments.calls().len() < n {
            assert!(Instant::now() < end, "source not asked");
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(150));
    }

    fn seeks(&self) -> Vec<u64> {
        self.sink
            .snapshot()
            .into_iter()
            .filter_map(|c| match c {
                PlayerCommand::SeekTracked { ms, .. } => Some(ms),
                _ => None,
            })
            .collect()
    }

    fn wait_toast(&self) {
        self.wait_event(
            "toast",
            |e| matches!(e, CoreEvent::Toast(m) if m == "Müzik dışı bölüm atlandı"),
        );
    }
}

#[test]
fn enabled_skips_the_segment_once_and_shows_a_toast() {
    let r = rig(FakeSegments::with("a", &[(30.0, 50.0)]));
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![yt("a")]);
    r.wait_calls(1);
    r.at(10_000);
    assert!(r.seeks().is_empty());
    r.at(31_000);
    r.sink.wait_for("seek to the end", |c| {
        matches!(c, PlayerCommand::SeekTracked { ms: 50_000, .. })
    });
    r.wait_toast();
    // The engine confirms the seek; later positions in the segment do not skip again.
    let id = match r
        .sink
        .wait_for("seek", |c| matches!(c, PlayerCommand::SeekTracked { .. }))
    {
        PlayerCommand::SeekTracked { id, .. } => id,
        _ => unreachable!(),
    };
    r.player
        .send(PlayerEvent::PositionAfterSeek {
            id,
            load: r.sink.last_load_id(),
            ms: 50_000,
            duration_ms: Some(100_000),
            seek_gen: 1,
        })
        .unwrap();
    r.at(60_000);
    assert_eq!(r.seeks(), vec![50_000]);
}

#[test]
fn a_manual_seek_into_the_segment_is_not_skipped() {
    let r = rig(FakeSegments::with("a", &[(30.0, 50.0)]));
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![yt("a")]);
    r.wait_calls(1);
    r.handle.send(AppCommand::Seek(40_000));
    r.sink.wait_for("manual seek", |c| {
        matches!(c, PlayerCommand::SeekTracked { ms: 40_000, .. })
    });
    let id = match r
        .sink
        .wait_for("seek", |c| matches!(c, PlayerCommand::SeekTracked { .. }))
    {
        PlayerCommand::SeekTracked { id, .. } => id,
        _ => unreachable!(),
    };
    r.player
        .send(PlayerEvent::PositionAfterSeek {
            id,
            load: r.sink.last_load_id(),
            ms: 40_000,
            duration_ms: Some(100_000),
            seek_gen: 1,
        })
        .unwrap();
    r.wait_event("position", |e| {
        matches!(e, CoreEvent::Position { ms: 40_000, .. })
    });
    r.at(41_000);
    assert_eq!(r.seeks(), vec![40_000]);
}

#[test]
fn a_segment_to_the_end_plays_the_next_track() {
    let r = rig(FakeSegments::with("a", &[(90.0, 100.0)]));
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![yt("a"), yt("b")]);
    r.wait_calls(1);
    r.at(91_000);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    assert!(r.seeks().is_empty());
}

#[test]
fn disabled_setting_does_nothing() {
    let r = rig(FakeSegments::with("a", &[(30.0, 50.0)]));
    r.play(vec![yt("a")]);
    r.at(31_000);
    r.at(32_000);
    assert!(r.segments.calls().is_empty());
    assert!(r.seeks().is_empty());
    // Turning it on mid-track fetches and skips from then on.
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.wait_calls(1);
    r.at(33_000);
    r.sink.wait_for("seek", |c| {
        matches!(c, PlayerCommand::SeekTracked { ms: 50_000, .. })
    });
}

#[test]
fn only_youtube_music_tracks_are_looked_up() {
    let r = rig(FakeSegments::with("a", &[(30.0, 50.0)]));
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![track("a")]);
    r.at(31_000);
    r.at(32_000);
    assert!(r.segments.calls().is_empty());
    assert!(r.seeks().is_empty());
}

#[test]
fn a_late_answer_for_a_previous_track_is_ignored() {
    let segments = FakeSegments::with("a", &[(30.0, 50.0)]);
    segments
        .delays
        .lock()
        .unwrap()
        .insert("a".into(), Duration::from_millis(400));
    let r = rig(segments);
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![yt("a"), yt("b")]);
    r.handle.send(AppCommand::Next);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    // b has no segments; a's late answer must not reach b.
    std::thread::sleep(Duration::from_millis(800));
    r.at(31_000);
    r.at(32_000);
    assert!(r.seeks().is_empty());
}

#[test]
fn answers_are_cached_for_the_session() {
    let r = rig(FakeSegments::with("a", &[(30.0, 50.0)]));
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![yt("a"), yt("b")]);
    r.wait_calls(1);
    r.handle.send(AppCommand::Next);
    r.wait_calls(2);
    r.handle.send(AppCommand::Prev);
    r.sink.wait_for(
        "load a again",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("a.m4a")),
    );
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(r.segments.calls(), vec!["a".to_string(), "b".to_string()]);
}

#[test]
fn positions_during_a_gapless_handover_are_not_acted_on() {
    let r = rig(FakeSegments::with("a", &[(95.0, 100.0)]));
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![yt("a"), yt("b")]);
    r.wait_calls(1);
    r.player
        .send(PlayerEvent::NearEnd {
            remaining_ms: 15_000,
        })
        .unwrap();
    r.sink
        .wait_for("preload", |c| matches!(c, PlayerCommand::Preload { .. }));
    // The engine already reports the successor's position before `TrackEnded`.
    r.at(96_000);
    std::thread::sleep(Duration::from_millis(200));
    assert!(r.seeks().is_empty());
    assert_eq!(r.sink.loads().len(), 1, "{:?}", r.sink.loads());
}

#[test]
fn a_restored_position_inside_a_segment_is_not_skipped() {
    let r = rig(FakeSegments::with("a", &[(30.0, 50.0)]));
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.handle.send(AppCommand::RestoreQueue {
        tracks: vec![yt("a")],
        start: 0,
        source: QueueSource::Search,
        position_ms: 40_000,
        from_source: Vec::new(),
    });
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.wait_calls(1);
    r.at(40_100);
    r.at(41_000);
    assert!(r.seeks().is_empty());
}

#[test]
fn a_segment_to_the_end_leaves_an_end_of_track_sleep_timer_to_the_natural_end() {
    let r = rig(FakeSegments::with("a", &[(90.0, 100.0)]));
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![yt("a"), yt("b")]);
    r.wait_calls(1);
    r.handle.send(AppCommand::SetSleepTimer(Some(
        flowy_core::SleepTimer::EndOfTrack,
    )));
    // Commands and engine events use different channels: wait until the timer is set.
    r.wait_event("timer set", |e| {
        matches!(e, CoreEvent::SleepTimerChanged(Some(_)))
    });
    r.at(91_000);
    std::thread::sleep(Duration::from_millis(200));
    // Nothing happens yet: no pause, no seek, no next track.
    assert!(
        !r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Pause))
    );
    assert!(r.seeks().is_empty());
    assert_eq!(r.sink.loads().len(), 1);
    // The natural end stops playback through the sleep timer, as without SponsorBlock...
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink
        .wait_for("pause", |c| matches!(c, PlayerCommand::Pause));
    r.wait_event("timer cleared", |e| {
        matches!(e, CoreEvent::SleepTimerChanged(None))
    });
    // ...and Play afterwards resumes with the next track.
    r.handle.send(AppCommand::TogglePlay);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
}

#[test]
fn an_unknown_zero_duration_never_advances() {
    let r = rig(FakeSegments::with("a", &[(0.0, 4.0)]));
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![yt("a"), yt("b")]);
    r.wait_calls(1);
    r.player
        .send(PlayerEvent::Position {
            ms: 0,
            duration_ms: Some(0),
            seek_gen: 0,
        })
        .unwrap();
    r.wait_event("position", |e| {
        matches!(e, CoreEvent::Position { ms: 0, .. })
    });
    std::thread::sleep(Duration::from_millis(200));
    assert!(r.seeks().is_empty());
    assert_eq!(r.sink.loads().len(), 1);
}

fn alt(id: &str) -> flowy_store::Alternative {
    flowy_store::Alternative {
        provider: "ytmusic".into(),
        id: id.into(),
        title: "Canlı".into(),
        kind: "live".into(),
        duration_ms: Some(100_000),
    }
}

#[test]
fn segments_are_fetched_for_the_chosen_alternative_recording() {
    let store = Store::open_in_memory().unwrap();
    store.set_alternative("ytmusic", "a", &alt("live")).unwrap();
    // The studio recording has a 30-50 s segment; the live one has none.
    let segments = FakeSegments::with("a", &[(30.0, 50.0)]);
    segments.set("live", &[(60.0, 70.0)]);
    let r = rig_with_store(segments, store);
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![yt("a")]);
    r.wait_calls(1);
    assert_eq!(r.segments.calls(), vec!["live".to_string()]);
    r.at(31_000);
    assert!(
        r.seeks().is_empty(),
        "the original's segment must not apply"
    );
    r.at(61_000);
    r.sink.wait_for("seek past the live segment", |c| {
        matches!(c, PlayerCommand::SeekTracked { ms: 70_000, .. })
    });
}

#[test]
fn choosing_an_alternative_while_playing_refetches_and_drops_the_old_segments() {
    let store = Store::open_in_memory().unwrap();
    let segments = FakeSegments::with("a", &[(30.0, 50.0)]);
    segments.set("live", &[]);
    let r = rig_with_store(segments, store.clone());
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![yt("a")]);
    r.wait_calls(1);
    store.set_alternative("ytmusic", "a", &alt("live")).unwrap();
    r.handle.send(AppCommand::AlternativeChanged(yt("a")));
    r.wait_calls(2);
    assert_eq!(
        r.segments.calls(),
        vec!["a".to_string(), "live".to_string()]
    );
    // The old recording's 30-50 s segment is gone for the new one.
    r.at(35_000);
    r.at(36_000);
    assert!(r.seeks().is_empty());
}

fn wait_loop(r: &Rig, a: Option<u64>, b: Option<u64>) {
    r.wait_event(
        "loop settings",
        |e| matches!(e, CoreEvent::AudioSettings(s) if s.loop_a_ms == a && s.loop_b_ms == b),
    );
}

#[test]
fn an_ab_loop_is_not_cut_by_segments() {
    let r = rig(FakeSegments::with("a", &[(30.0, 40.0)]));
    r.play(vec![yt("a")]);
    r.at(10_000);
    r.handle.send(AppCommand::SetLoopA);
    wait_loop(&r, Some(10_000), None);
    r.at(35_000);
    r.handle.send(AppCommand::SetLoopB);
    wait_loop(&r, Some(10_000), Some(35_000));
    // SponsorBlock comes on while the loop's end lies inside a segment.
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.wait_calls(1);
    r.at(36_000);
    r.at(37_000);
    assert!(r.seeks().is_empty());
    // Leaving the loop mid-segment does not fire a skip either.
    r.handle.send(AppCommand::ClearLoop);
    wait_loop(&r, None, None);
    r.at(38_000);
    assert!(r.seeks().is_empty());
}

#[test]
fn a_new_alternative_clears_the_loop_of_the_old_recording() {
    let r = rig(FakeSegments::with("a", &[]));
    r.play(vec![yt("a")]);
    r.at(10_000);
    r.handle.send(AppCommand::SetLoopA);
    wait_loop(&r, Some(10_000), None);
    r.handle.send(AppCommand::AlternativeChanged(yt("a")));
    wait_loop(&r, None, None);
    r.sink.wait_for("loop cleared in the engine", |c| {
        matches!(c, PlayerCommand::SetLoop(None))
    });
}

#[test]
fn the_loop_state_is_cleared_when_the_queue_ends() {
    let r = rig(FakeSegments::with("a", &[]));
    r.play(vec![yt("a")]);
    r.at(10_000);
    r.handle.send(AppCommand::SetLoopA);
    wait_loop(&r, Some(10_000), None);
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    wait_loop(&r, None, None);
}

#[test]
fn skipped_segments_never_count_as_listened_time() {
    let store = Store::open_in_memory().unwrap();
    let r = rig_with_store(FakeSegments::with("a", &[(2.0, 100.0)]), store.clone());
    r.handle.send(AppCommand::SetSponsorBlock(true));
    r.play(vec![yt("a"), yt("b")]);
    r.wait_calls(1);
    // Two seconds in, the rest is a non-music outro: the track is skipped over to "b".
    r.at(2_500);
    r.sink.wait_for(
        "load b",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("b.m4a")),
    );
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(store.listen_event_count().unwrap(), 0);
}
