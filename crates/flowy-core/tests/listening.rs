//! Listened-time tracking and `record_listen` emission by the controller, driven by a fake
//! monotonic clock.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::*;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use flowy_audio::{PlaybackState, PlayerCommand, PlayerEvent};
use flowy_core::{AppCommand, Controller, ControllerHandle, CoreEvent, QueueSource};
use flowy_store::{ListeningStats, STATS_ENABLED_KEY, StatsRange, Store};

struct Rig {
    handle: ControllerHandle,
    events: Receiver<CoreEvent>,
    player: Sender<PlayerEvent>,
    sink: Arc<RecordingSink>,
    store: Store,
    clock: Arc<AtomicU64>,
    settle_n: AtomicU64,
}

fn rig_with_store(store: Store) -> Rig {
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let clock = Arc::new(AtomicU64::new(1_000));
    let c = clock.clone();
    let (handle, events) = Controller::new_with_sink_and_clock(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
        Arc::new(move || c.load(Ordering::SeqCst)),
    );
    Rig {
        handle,
        events,
        player,
        sink,
        store,
        clock,
        settle_n: AtomicU64::new(0),
    }
}

fn rig() -> Rig {
    rig_with_store(Store::open_in_memory().unwrap())
}

impl Rig {
    fn play(&self, ids: &[&str]) {
        self.play_tracks(ids.iter().map(|i| track(i)).collect());
    }

    fn play_tracks(&self, tracks: Vec<flowy_plugin_api::Track>) {
        self.handle.send(AppCommand::PlayContext {
            tracks,
            start: 0,
            source: QueueSource::Search,
        });
        self.sink
            .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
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

    /// Sends an engine state change and waits until the controller has applied it.
    fn state(&self, s: PlaybackState) {
        self.player.send(PlayerEvent::State(s)).unwrap();
        self.wait_event(
            "state",
            |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == s),
        );
        self.settle();
    }

    /// The controller emits an event before it updates the listen accumulator at the end of the
    /// same loop turn. A command whose echo carries a fresh, unique volume only comes back after
    /// the previous turn has fully finished, so the fake clock can then be advanced safely.
    fn settle(&self) {
        let n = self.settle_n.fetch_add(1, Ordering::SeqCst) + 1;
        let v = 0.1 + n as f32 * 0.0001;
        self.handle.send(AppCommand::SetVolume(v));
        self.wait_event(
            "settle",
            |e| matches!(e, CoreEvent::NowPlaying(np) if np.volume == v),
        );
    }

    /// Sends an engine event without a UI echo, then a position marker to know it was applied.
    fn engine(&self, ev: PlayerEvent, marker_ms: u64) {
        self.player.send(ev).unwrap();
        self.player
            .send(PlayerEvent::Position {
                ms: marker_ms,
                duration_ms: Some(200_000),
                seek_gen: 0,
            })
            .unwrap();
        self.wait_event(
            "marker",
            |e| matches!(e, CoreEvent::Position { ms, .. } if *ms == marker_ms),
        );
        self.settle();
    }

    fn advance(&self, ms: u64) {
        self.clock.fetch_add(ms, Ordering::SeqCst);
    }

    fn wait_now_playing(&self, id: &str) {
        self.wait_event(
            "now playing",
            |e| matches!(e, CoreEvent::NowPlaying(n) if n.track.as_ref().is_some_and(|t| t.id == id)),
        );
    }

    fn stats(&self) -> ListeningStats {
        self.store
            .listening_stats(StatsRange::all_time(flowy_store::unix_now_ms() + 60_000, 0))
            .unwrap()
    }
}

#[test]
fn importing_a_song_speed_changes_the_listen_weight_from_that_instant() {
    let r = rig();
    r.play(&["a", "b"]);
    r.state(PlaybackState::Playing);
    r.advance(5_000);
    r.store
        .set_song_tune(
            "fake",
            "a",
            flowy_store::SongTune {
                speed: 2.0,
                pitch_semitones: 0.0,
                preserve_pitch: true,
            },
        )
        .unwrap();
    r.handle.send(AppCommand::ReloadAudioSettings);
    r.settle();
    r.advance(6_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    assert_eq!(r.stats().total_listened_ms, 17_000);
}

#[test]
fn a_playing_speed_counts_only_for_the_stream_it_names() {
    let r = rig();
    r.play(&["a", "b"]);
    r.state(PlaybackState::Playing);
    let load = r.sink.last_load_id();
    let told = |id, milli| PlayerEvent::PlayingSpeed { id, milli };
    r.engine(told(load.wrapping_sub(100), 2_000), 1_000);
    r.advance(10_000);
    r.engine(told(load, 1_500), 2_000);
    r.advance(10_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    assert_eq!(r.stats().total_listened_ms, 25_000);
}

#[test]
fn a_playing_speed_for_the_song_that_took_over_counts_for_it() {
    let r = rig();
    r.play(&["a", "b", "c"]);
    r.state(PlaybackState::Playing);
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 1 })
        .unwrap();
    r.sink.wait_for("preload", |c| {
        matches!(c, PlayerCommand::Preload { id: 1, .. })
    });
    r.player.send(PlayerEvent::TakeOver { id: 1 }).unwrap();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.wait_now_playing("b");
    r.engine(
        PlayerEvent::PlayingSpeed {
            id: 1,
            milli: 1_500,
        },
        1_000,
    );
    r.advance(10_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("c");
    assert_eq!(r.stats().total_listened_ms, 15_000);
}

#[test]
fn next_records_a_skip_with_the_listened_time() {
    let r = rig();
    r.play(&["a", "b"]);
    r.state(PlaybackState::Playing);
    r.advance(12_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    let st = r.stats();
    assert_eq!(st.total_events, 1);
    assert_eq!(st.total_listened_ms, 12_000);
    assert_eq!((st.skipped, st.counted_plays), (1, 0));
    assert_eq!(st.top_tracks.len(), 0);
}

#[test]
fn paused_and_buffering_time_is_excluded_and_natural_end_completes() {
    let r = rig();
    let mut a = track("a");
    a.duration_ms = Some(40_000);
    r.play_tracks(vec![a]);
    r.state(PlaybackState::Playing);
    r.advance(20_000);
    r.state(PlaybackState::Paused);
    r.advance(100_000); // paused: not counted
    r.state(PlaybackState::Playing);
    r.advance(5_000);
    r.engine(PlayerEvent::Buffering(true), 1);
    r.advance(30_000); // stalled: not counted
    r.engine(PlayerEvent::Buffering(false), 2);
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.wait_event(
        "stopped",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Stopped),
    );
    let st = r.stats();
    assert_eq!(st.total_listened_ms, 25_000);
    // Completed counts under 30 s once half of the track was heard.
    assert_eq!((st.counted_plays, st.skipped), (1, 0));
    assert_eq!(st.top_tracks[0].track_id, "a");
}

#[test]
fn seeking_to_the_end_does_not_count_a_play() {
    let r = rig();
    r.play(&["a"]); // 100 s track
    r.state(PlaybackState::Playing);
    r.handle.send(AppCommand::Seek(94_000));
    r.sink.wait_for("seek", |c| {
        matches!(c, PlayerCommand::SeekTracked { ms: 94_000, .. })
    });
    r.advance(6_000);
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.wait_event(
        "stopped",
        |e| matches!(e, CoreEvent::NowPlaying(n) if n.state == PlaybackState::Stopped),
    );
    let st = r.stats();
    assert_eq!((st.total_events, st.counted_plays), (1, 0));
}

#[test]
fn listen_starts_when_first_heard_not_when_selected() {
    let r = rig();
    r.play(&["a", "b"]); // current, but not yet audible
    std::thread::sleep(Duration::from_millis(300));
    let heard_from = flowy_store::unix_now_ms();
    r.state(PlaybackState::Playing);
    r.advance(40_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    let mut csv = Vec::new();
    r.store.export_listen_events_csv(&mut csv).unwrap();
    let csv = String::from_utf8(csv).unwrap();
    let started: i64 = csv
        .lines()
        .nth(1)
        .unwrap()
        .split(',')
        .nth(9)
        .unwrap()
        .parse()
        .unwrap();
    assert!(started >= heard_from, "{started} < {heard_from}");
}

#[test]
fn seeking_adds_no_time() {
    let r = rig();
    r.play(&["a", "b"]);
    r.state(PlaybackState::Playing);
    r.advance(10_000);
    r.handle.send(AppCommand::Seek(150_000));
    r.sink.wait_for("seek", |c| {
        matches!(c, PlayerCommand::SeekTracked { ms: 150_000, .. })
    });
    r.advance(25_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    let st = r.stats();
    assert_eq!(st.total_listened_ms, 35_000);
    assert_eq!(
        (st.counted_plays, st.skipped),
        (1, 0),
        "skipped after 30 s counts"
    );
}

#[test]
fn time_before_the_engine_confirms_the_load_is_not_counted() {
    let r = rig();
    r.sink.set_auto_ack(None);
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![track("a"), track("b")],
        start: 0,
        source: QueueSource::Search,
    });
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.state(PlaybackState::Playing); // still the previous engine track
    r.advance(40_000);
    r.engine(
        PlayerEvent::LoadStarted {
            id: r.sink.last_load_id(),
        },
        1,
    );
    r.advance(6_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    assert_eq!(r.stats().total_listened_ms, 6_000);
}

#[test]
fn private_session_records_nothing_but_normal_mode_does() {
    // Positive control: the same sequence without private mode records one listen.
    let run = |private_at_start: bool, private_mid: bool| -> u64 {
        let r = rig();
        if private_at_start {
            r.handle.send(AppCommand::SetPrivateSession(true));
        }
        r.play(&["a", "b"]);
        r.state(PlaybackState::Playing);
        r.advance(60_000);
        if private_mid {
            // Briefly private during the track taints the whole instance.
            r.handle.send(AppCommand::SetPrivateSession(true));
            r.handle.send(AppCommand::SetPrivateSession(false));
        }
        r.handle.send(AppCommand::Next);
        r.wait_now_playing("b");
        r.stats().total_events
    };
    assert_eq!(run(false, false), 1);
    assert_eq!(run(true, false), 0);
    assert_eq!(run(false, true), 0);
}

#[test]
fn disabled_stats_record_nothing() {
    let store = Store::open_in_memory().unwrap();
    store.set(STATS_ENABLED_KEY, &false).unwrap();
    let r = rig_with_store(store);
    r.play(&["a", "b"]);
    r.state(PlaybackState::Playing);
    r.advance(60_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    assert_eq!(r.store.listen_event_count().unwrap(), 0);
}

#[test]
fn engine_error_records_an_error_listen() {
    let r = rig();
    r.play(&["a", "b"]);
    r.state(PlaybackState::Playing);
    r.advance(15_000);
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: "boom".into(),
        })
        .unwrap();
    r.wait_now_playing("b");
    let st = r.stats();
    assert_eq!(st.total_events, 1);
    // Ended by an error: neither a skip nor a counted play at 15 s.
    assert_eq!((st.skipped, st.counted_plays), (0, 0));
}

#[test]
fn shutdown_flushes_the_current_listen_as_stopped() {
    let r = rig();
    r.play(&["a"]);
    r.state(PlaybackState::Playing);
    r.advance(10_000);
    r.handle.send(AppCommand::Shutdown);
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        match r
            .events
            .recv_timeout(end.saturating_duration_since(Instant::now()))
        {
            Ok(_) => {}
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => panic!("controller did not stop"),
        }
    }
    let st = r.stats();
    assert_eq!(st.total_events, 1);
    assert_eq!(st.total_listened_ms, 10_000);
    assert_eq!((st.skipped, st.counted_plays), (0, 0));
}

#[test]
fn listens_under_five_seconds_are_ignored() {
    let r = rig();
    r.play(&["a", "b"]);
    r.state(PlaybackState::Playing);
    r.advance(4_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    assert_eq!(r.store.listen_event_count().unwrap(), 0);
}

#[test]
fn preview_is_never_recorded_and_restores_the_queue_paused() {
    let r = rig();
    r.play(&["a", "b"]);
    r.state(PlaybackState::Playing);
    r.advance(12_000);
    r.engine(PlayerEvent::Buffering(false), 12_000);
    // Two previews (playlist import), each heard long enough to count normally.
    for id in ["p", "q"] {
        r.handle.send(AppCommand::Preview(track(id)));
        r.wait_now_playing(id);
        r.sink.wait_for("preview load", |c| {
            matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with(&format!("/{id}.m4a")))
        });
        r.state(PlaybackState::Playing);
        let mut ms = 0;
        while ms <= 40_000 {
            r.engine(PlayerEvent::Buffering(false), ms);
            ms += 1_000;
        }
        r.advance(60_000);
    }
    r.handle.send(AppCommand::EndPreview);
    r.wait_now_playing("a");
    r.wait_event(
        "restored queue",
        |e| matches!(e, CoreEvent::QueueChanged { tracks, .. } if tracks.first().is_some_and(|t| t.id == "b")),
    );
    let c = r.sink.wait_for("paused reload", |c| {
        matches!(
            c,
            PlayerCommand::Load {
                start_ms: 12_000,
                ..
            }
        )
    });
    assert!(matches!(
        c,
        PlayerCommand::Load { autoplay: false, ref stream, .. } if stream.url.ends_with("/a.m4a")
    ));
    // Only the user's own 12 s of "a" is in the statistics; previews are not in history.
    let st = r.stats();
    assert_eq!(st.total_events, 1, "{st:?}");
    assert_eq!(st.total_listened_ms, 12_000);
    let played = r.store.played_since(0).unwrap();
    assert!(
        !played.contains("fake:p") && !played.contains("fake:q"),
        "{played:?}"
    );
}

const CHANNEL: &str = "UCabcdefghijklmnopqrstuv";

/// Plays "a" for `ms`, skips to "b" and returns the artists reported to the Flowy-wide counter.
fn counted_reports(store: Store, channel: Option<&str>, private: bool, ms: u64) -> Vec<String> {
    let r = rig_with_store(store);
    r.handle.send(AppCommand::SetPrivateSession(private));
    let mut a = track("a");
    a.artists[0].id = channel.map(str::to_owned);
    r.play_tracks(vec![a, track("b")]);
    r.state(PlaybackState::Playing);
    r.advance(ms);
    r.handle.send(AppCommand::Next);
    let mut reports = Vec::new();
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        match r
            .events
            .recv_timeout(end.saturating_duration_since(Instant::now()))
        {
            Ok(CoreEvent::ListenCounted { artist_id, .. }) => reports.push(artist_id),
            Ok(CoreEvent::NowPlaying(n)) if n.track.as_ref().is_some_and(|t| t.id == "b") => break,
            Ok(_) => {}
            Err(_) => panic!("timed out"),
        }
    }
    r.settle();
    reports.extend(r.events.try_iter().filter_map(|e| match e {
        CoreEvent::ListenCounted { artist_id, .. } => Some(artist_id),
        _ => None,
    }));
    reports
}

#[test]
fn counted_listen_is_reported_to_the_flowy_counter_once_and_only_when_allowed() {
    let agreed = || {
        let s = Store::open_in_memory().unwrap();
        s.set(flowy_store::COUNTER_ENABLED_KEY, &true).unwrap();
        s
    };
    // Nothing is sent before the user said "Evet".
    assert!(
        counted_reports(
            Store::open_in_memory().unwrap(),
            Some(CHANNEL),
            false,
            60_000
        )
        .is_empty()
    );
    assert_eq!(
        counted_reports(agreed(), Some(CHANNEL), false, 60_000),
        [CHANNEL]
    );
    // Local history does not count a 12 s skip, so the counter must not either.
    assert!(counted_reports(agreed(), Some(CHANNEL), false, 12_000).is_empty());
    assert!(counted_reports(agreed(), Some(CHANNEL), true, 60_000).is_empty());
    assert!(counted_reports(agreed(), None, false, 60_000).is_empty());
    let off = agreed();
    off.set(flowy_store::COUNTER_ENABLED_KEY, &false).unwrap();
    assert!(counted_reports(off, Some(CHANNEL), false, 60_000).is_empty());
    // Statistics off: nothing is recorded locally, so nothing is reported either.
    let no_stats = agreed();
    no_stats.set(STATS_ENABLED_KEY, &false).unwrap();
    assert!(counted_reports(no_stats, Some(CHANNEL), false, 60_000).is_empty());
}

/// A play that was private at any moment enters neither the history nor the statistics, also
/// after private mode is off again; the next song does.
#[test]
fn a_play_that_was_private_is_never_recorded() {
    for meanwhile in ["nothing", "statistics cleared", "preview"] {
        let r = rig();
        let play_on = |r: &Rig| {
            r.state(PlaybackState::Playing);
            for ms in (0..=40_000).step_by(1_000) {
                r.engine(PlayerEvent::Buffering(false), ms);
            }
        };
        r.play(&["a", "b"]);
        r.state(PlaybackState::Playing);
        r.handle.send(AppCommand::SetPrivateSession(true));
        if meanwhile == "statistics cleared" {
            let (reply, done) = crossbeam_channel::bounded(1);
            r.handle.send(AppCommand::ClearStats(reply));
            assert!(done.recv_timeout(Duration::from_secs(5)).unwrap());
        }
        r.handle.send(AppCommand::SetPrivateSession(false));
        if meanwhile == "preview" {
            r.handle.send(AppCommand::Preview(track("p")));
            r.wait_now_playing("p");
            r.handle.send(AppCommand::EndPreview);
            r.wait_now_playing("a");
            r.sink.wait_for("paused reload", |c| {
                matches!(c, PlayerCommand::Load { autoplay: false, stream, .. }
                    if stream.url.ends_with("/a.m4a"))
            });
        }
        play_on(&r);
        assert!(r.store.played_since(0).unwrap().is_empty(), "{meanwhile}");
        r.advance(60_000);
        r.play(&["c"]);
        r.sink.wait_for(
            "next load",
            |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/c.m4a")),
        );
        assert_eq!(r.stats().total_events, 0, "{meanwhile}");
        play_on(&r);
        let played = r.store.played_since(0).unwrap();
        assert!(
            played.contains("fake:c") && !played.contains("fake:a"),
            "{meanwhile}: {played:?}"
        );
    }
}

/// Blocking a previously private track saved in the preview snapshot must not taint the
/// next normal track that replaces it on EndPreview.
#[test]
fn blocking_a_private_track_during_preview_does_not_taint_the_next_track() {
    let r = rig();
    r.play(&["a", "b"]);
    r.state(PlaybackState::Playing);
    r.handle.send(AppCommand::SetPrivateSession(true));
    r.handle.send(AppCommand::SetPrivateSession(false));
    r.handle.send(AppCommand::Preview(track("p")));
    r.wait_now_playing("p");
    r.handle.send(AppCommand::TrackBlockChanged {
        track: track("a"),
        blocked: true,
    });
    r.handle.send(AppCommand::EndPreview);
    r.wait_now_playing("b");
    r.sink.wait_for("load b", |c| {
        matches!(c, PlayerCommand::Load { autoplay: false, stream, .. }
            if stream.url.ends_with("/b.m4a"))
    });
    r.state(PlaybackState::Playing);
    for ms in (0..=40_000).step_by(1_000) {
        r.engine(PlayerEvent::Buffering(false), ms);
    }
    r.advance(60_000);
    r.play(&["c"]);
    r.sink.wait_for(
        "load c",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.ends_with("/c.m4a")),
    );
    let played = r.store.played_since(0).unwrap();
    assert!(
        played.contains("fake:b") && !played.contains("fake:a"),
        "{played:?}"
    );
    let st = r.stats();
    assert_eq!((st.total_events, st.counted_plays), (1, 1));
}

/// Çalınan kaynağı arayüz yazar; çekirdek yalnız dinlendi sayılınca sayısını artırır.
fn play_source(r: &Rig, source: QueueSource, ids: &[&str]) {
    r.handle.send(AppCommand::PlayContext {
        tracks: ids.iter().map(|i| track(i)).collect(),
        start: 0,
        source,
    });
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
}

fn plays(store: &Store, kind: &str) -> u32 {
    store
        .played_sources()
        .unwrap()
        .iter()
        .filter(|p| p.kind == kind)
        .map(|p| p.plays)
        .sum()
}

fn source_rows(store: &Store) {
    for (kind, key) in [("artist", "ar"), ("album", "al"), ("local", "3")] {
        store.touch_played_source(kind, key, "Ad", "", "").unwrap();
    }
}

#[test]
fn a_counted_listen_goes_to_the_source_it_was_started_from_only() {
    let r = rig();
    source_rows(&r.store);
    play_source(&r, QueueSource::Artist("ar".into()), &["a", "b", "c"]);
    r.state(PlaybackState::Playing);
    r.advance(60_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    r.settle();
    assert_eq!(plays(&r.store, "artist"), 1);
    // Şarkının albümü sayılmaz.
    assert_eq!(plays(&r.store, "album"), 0);
    // Kısa dinlenip geçilen şarkı dinlenmiş sayılmaz.
    r.state(PlaybackState::Playing);
    r.advance(6_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("c");
    r.settle();
    assert_eq!(plays(&r.store, "artist"), 1);
}

#[test]
fn a_local_playlist_is_counted_by_its_number() {
    let r = rig();
    source_rows(&r.store);
    play_source(&r, QueueSource::Playlist("local:3".into()), &["a", "b"]);
    r.state(PlaybackState::Playing);
    r.advance(60_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    r.settle();
    assert_eq!(plays(&r.store, "local"), 1);
}

#[test]
fn a_private_session_counts_no_source() {
    let r = rig();
    source_rows(&r.store);
    r.handle.send(AppCommand::SetPrivateSession(true));
    play_source(&r, QueueSource::Artist("ar".into()), &["a", "b"]);
    r.state(PlaybackState::Playing);
    r.advance(60_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    r.settle();
    assert_eq!(plays(&r.store, "artist"), 0);
}

/// Bir albümden 40 sn dinleyip sonraki şarkıya geçer; kaynağın sayısını döner.
fn source_plays_after_a_listen(r: &Rig) -> u32 {
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![track("a"), track("b")],
        start: 0,
        source: QueueSource::Album("MPREb_x".into()),
    });
    r.sink
        .wait_for("load", |c| matches!(c, PlayerCommand::Load { .. }));
    r.state(PlaybackState::Playing);
    r.advance(40_000);
    r.handle.send(AppCommand::Next);
    r.wait_now_playing("b");
    r.settle();
    r.store.played_sources().unwrap()[0].plays
}

#[test]
fn a_counted_listen_counts_for_its_source_unless_statistics_are_off() {
    assert_eq!(source_plays_after_a_listen(&rig()), 1);
    let off = rig();
    off.store.set(STATS_ENABLED_KEY, &false).unwrap();
    assert_eq!(source_plays_after_a_listen(&off), 0);
}
