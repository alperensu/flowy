mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use flowy_audio::{PlaybackState, PlayerCommand, PlayerEvent};
use flowy_core::{
    AppCommand, Controller, CoreEvent, PreloadMode, QueueSource, RepeatMode, SleepTimer,
};
use flowy_store::Store;

#[tokio::test(start_paused = true)]
async fn clearing_the_timer_cancels_it() {
    let sink = Arc::new(RecordingSink::default());
    let (_player_tx, player_rx) = crossbeam_channel::unbounded();
    let (handle, _events) = Controller::spawn(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        Store::open_in_memory().unwrap(),
    );
    handle.send(AppCommand::SetSleepTimer(Some(SleepTimer::Minutes(1))));
    tokio::time::sleep(Duration::from_secs(10)).await;
    handle.send(AppCommand::SetSleepTimer(None));
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert!(sink.snapshot().is_empty());
}

fn spawn_core(
    audio: Arc<FakeAudio>,
) -> (
    flowy_core::ControllerHandle,
    crossbeam_channel::Receiver<CoreEvent>,
    Arc<RecordingSink>,
    crossbeam_channel::Sender<flowy_audio::PlayerEvent>,
) {
    let sink = Arc::new(RecordingSink::default());
    let (tx, player_rx) = crossbeam_channel::unbounded();
    let (h, ev) = Controller::spawn(
        Arc::new(FakeMeta),
        audio,
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        Store::open_in_memory().unwrap(),
    );
    (h, ev, sink, tx)
}

fn ctx(ids: &[&str]) -> AppCommand {
    AppCommand::PlayContext {
        tracks: ids.iter().map(|i| track(i)).collect(),
        start: 0,
        source: QueueSource::Search,
    }
}

#[tokio::test(start_paused = true)]
async fn stale_resolve_after_a_quick_next_is_dropped() {
    let audio = FakeAudio::new();
    audio.delay("a", Duration::from_secs(5));
    let (h, _ev, sink, _tx) = spawn_core(audio);
    h.send(ctx(&["a", "b"]));
    h.send(AppCommand::Next);
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(sink.loads(), ["https://fake/b.m4a"]);
}

#[tokio::test(start_paused = true)]
async fn late_radio_result_does_not_replace_a_newer_context() {
    let (h, _ev, sink, _tx) = spawn_core(FakeAudio::new());
    h.send(AppCommand::StartRadio(track("seed")));
    h.send(ctx(&["x"]));
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(sink.loads(), ["https://fake/x.m4a"]);
}

#[tokio::test(start_paused = true)]
async fn next_under_repeat_one_loads_the_following_track() {
    let (h, _ev, sink, _tx) = spawn_core(FakeAudio::new());
    h.send(AppCommand::SetRepeat(RepeatMode::One));
    h.send(ctx(&["a", "b"]));
    tokio::time::sleep(Duration::from_secs(1)).await;
    h.send(AppCommand::Next);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(sink.loads(), ["https://fake/a.m4a", "https://fake/b.m4a"]);
}

/// Lets the bridge thread hand pending player events to the core (paused tokio time does not
/// wait for other threads).
async fn settle() {
    std::thread::sleep(Duration::from_millis(60));
    tokio::task::yield_now().await;
    tokio::time::sleep(Duration::from_millis(1)).await;
}

fn expired(
    sink: &RecordingSink,
    tx: &crossbeam_channel::Sender<flowy_audio::PlayerEvent>,
    at_ms: u64,
) {
    let id = sink.last_load_id();
    tx.send(flowy_audio::PlayerEvent::StreamExpired { id, at_ms })
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn persistent_expiry_backs_off_then_skips() {
    let (h, ev, sink, tx) = spawn_core(FakeAudio::new());
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b"]));
    settle().await;
    assert_eq!(sink.loads().len(), 1);
    // 1 s, 3 s, 9 s backoff; nothing happens before the delay is over.
    for (n, delay_ms) in [(2usize, 1000u64), (3, 3000), (4, 9000)] {
        expired(&sink, &tx, 1000);
        settle().await;
        tokio::time::sleep(Duration::from_millis(delay_ms - 200)).await;
        assert_eq!(sink.loads().len(), n - 1, "loaded too early (attempt {n})");
        tokio::time::sleep(Duration::from_millis(400)).await;
        settle().await;
        assert_eq!(sink.loads().len(), n, "no reload (attempt {n})");
    }
    // The fourth expiry exceeds the limit: toast and move on to the next track.
    expired(&sink, &tx, 1000);
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(sink.loads().last().unwrap(), "https://fake/b.m4a");
    assert!(ev.try_iter().any(
        |e| matches!(e, CoreEvent::Toast(t) if t == "Bu şarkı çalınamadı, sıradakine geçiliyor")
    ));
}

#[tokio::test(start_paused = true)]
async fn track_change_cancels_a_pending_expiry_retry() {
    let (h, _ev, sink, tx) = spawn_core(FakeAudio::new());
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b"]));
    settle().await;
    expired(&sink, &tx, 1000);
    settle().await;
    h.send(AppCommand::Next);
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(sink.loads(), ["https://fake/a.m4a", "https://fake/b.m4a"]);
}

#[tokio::test(start_paused = true)]
async fn thirty_seconds_of_playback_resets_the_expiry_counter() {
    let (h, _ev, sink, tx) = spawn_core(FakeAudio::new());
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a"]));
    settle().await;
    // First expiry uses the 1 s step.
    expired(&sink, &tx, 1000);
    settle().await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    settle().await;
    assert_eq!(sink.loads().len(), 2);
    for ms in (0..=30_000u64).step_by(1000) {
        tx.send(flowy_audio::PlayerEvent::Position {
            ms,
            duration_ms: Some(300_000),
            seek_gen: 0,
        })
        .unwrap();
    }
    settle().await;
    // Counter is back at zero: the next retry again waits only 1 s.
    expired(&sink, &tx, 31_000);
    settle().await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    settle().await;
    assert_eq!(sink.loads().len(), 3);
}

/// `(left_ms, total_ms, pause_when_done)` of every FadeOut sent.
fn fade_outs(sink: &RecordingSink) -> Vec<(u32, u32, bool)> {
    sink.snapshot()
        .iter()
        .filter_map(|c| match c {
            PlayerCommand::FadeOut {
                left_ms,
                total_ms,
                pause_when_done,
            } => Some((*left_ms, *total_ms, *pause_when_done)),
            _ => None,
        })
        .collect()
}

fn count(sink: &RecordingSink, pred: impl Fn(&PlayerCommand) -> bool) -> usize {
    sink.snapshot().iter().filter(|c| pred(c)).count()
}

fn send(tx: &crossbeam_channel::Sender<PlayerEvent>, ev: PlayerEvent) {
    tx.send(ev).unwrap();
}

fn core_with_player() -> (
    flowy_core::ControllerHandle,
    crossbeam_channel::Receiver<CoreEvent>,
    Arc<RecordingSink>,
    crossbeam_channel::Sender<PlayerEvent>,
) {
    spawn_core(FakeAudio::new())
}

/// The pause comes right after the fade, then the fade gain is reset for the next Play.
fn assert_paused_then_restored(sink: &RecordingSink) {
    let cmds = sink.snapshot();
    let pause = cmds
        .iter()
        .position(|c| matches!(c, PlayerCommand::Pause))
        .expect("pause");
    assert!(
        matches!(cmds.get(pause + 1), Some(PlayerCommand::CancelFade)),
        "{cmds:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn minutes_count_played_time_and_fade_to_silence_before_pausing() {
    let (h, ev, sink, tx) = core_with_player();
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::Minutes(1))));
    // Nothing plays: the countdown does not run.
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert!(sink.snapshot().is_empty());
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    settle().await;
    tokio::time::sleep(Duration::from_secs(30)).await;
    // Paused for five minutes: still 30 s to go afterwards.
    send(&tx, PlayerEvent::State(PlaybackState::Paused));
    settle().await;
    tokio::time::sleep(Duration::from_secs(300)).await;
    assert!(fade_outs(&sink).is_empty());
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    settle().await;
    tokio::time::sleep(Duration::from_secs(9)).await;
    assert!(fade_outs(&sink).is_empty());
    tokio::time::sleep(Duration::from_secs(2)).await;
    let f = fade_outs(&sink);
    assert_eq!(f.len(), 1);
    let (left, total, pause) = f[0];
    assert!((19_000..=20_000).contains(&left), "{left}");
    assert_eq!((total, pause), (20_000, true));
    assert_eq!(count(&sink, |c| matches!(c, PlayerCommand::Pause)), 0);
    // The engine reports silence (and paused itself): the timer ends there.
    send(&tx, PlayerEvent::FadeFinished);
    settle().await;
    assert_paused_then_restored(&sink);
    let evs: Vec<CoreEvent> = ev.try_iter().collect();
    assert_eq!(evs.last(), Some(&CoreEvent::SleepTimerChanged(None)));
}

#[tokio::test(start_paused = true)]
async fn minutes_timer_still_stops_if_the_engine_never_reports_the_fade_end() {
    let (h, _ev, sink, tx) = core_with_player();
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    settle().await;
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::Minutes(1))));
    tokio::time::sleep(Duration::from_secs(61)).await;
    assert_eq!(count(&sink, |c| matches!(c, PlayerCommand::Pause)), 0);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_paused_then_restored(&sink);
}

#[tokio::test(start_paused = true)]
async fn cancelling_during_the_fade_restores_the_volume() {
    let (h, _ev, sink, tx) = core_with_player();
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    settle().await;
    h.send(AppCommand::SetSleepFadeSecs(30));
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::Minutes(1))));
    tokio::time::sleep(Duration::from_secs(35)).await;
    assert_eq!(fade_outs(&sink).len(), 1);
    assert_eq!(fade_outs(&sink)[0].1, 30_000);
    h.send(AppCommand::SetSleepTimer(None));
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert_eq!(count(&sink, |c| matches!(c, PlayerCommand::CancelFade)), 1);
    assert_eq!(count(&sink, |c| matches!(c, PlayerCommand::Pause)), 0);
}

#[tokio::test(start_paused = true)]
async fn a_resolve_in_flight_when_the_timer_stops_loads_paused() {
    let audio = FakeAudio::new();
    audio.delay("b", Duration::from_secs(15));
    let (h, _ev, sink, tx) = spawn_core(audio);
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b"]));
    settle().await;
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    settle().await;
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::Minutes(1))));
    tokio::time::sleep(Duration::from_secs(55)).await;
    h.send(AppCommand::Next); // b resolves at 70 s; the timer stops at 63 s (no fade report)
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(count(&sink, |c| matches!(c, PlayerCommand::Pause)) >= 1);
    tokio::time::sleep(Duration::from_secs(10)).await;
    settle().await;
    let loads: Vec<bool> = sink
        .snapshot()
        .iter()
        .filter_map(|c| match c {
            PlayerCommand::Load { autoplay, .. } => Some(*autoplay),
            _ => None,
        })
        .collect();
    assert_eq!(loads, [true, false], "b must load paused");
}

#[tokio::test(start_paused = true)]
async fn fade_length_is_clamped_and_persisted() {
    let store = Store::open_in_memory().unwrap();
    let sink = Arc::new(RecordingSink::default());
    let (_player_tx, player_rx) = crossbeam_channel::unbounded();
    let (handle, events) = Controller::spawn(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
    );
    handle.send(AppCommand::SetSleepFadeSecs(90));
    handle.send(AppCommand::SetSleepFadeSecs(2));
    tokio::time::sleep(Duration::from_millis(10)).await;
    let secs: Vec<u32> = events
        .try_iter()
        .filter_map(|e| match e {
            CoreEvent::AudioSettings(s) => Some(s.sleep_fade_secs),
            _ => None,
        })
        .collect();
    assert_eq!(secs, [30, 10]);
    assert_eq!(
        store.get::<u32>(flowy_store::keys::SLEEP_FADE_SECS),
        Some(10)
    );
}

fn pos(tx: &crossbeam_channel::Sender<PlayerEvent>, ms: u64) {
    pos_gen(tx, ms, 0);
}

/// A position from the engine's `seek_gen`-th seek.
fn pos_gen(tx: &crossbeam_channel::Sender<PlayerEvent>, ms: u64, seek_gen: u64) {
    send(
        tx,
        PlayerEvent::Position {
            ms,
            duration_ms: Some(200_000),
            seek_gen,
        },
    );
}

/// Track a playing (200 s), end-of-track timer armed at 0 s.
async fn eot_rig() -> (
    flowy_core::ControllerHandle,
    Arc<RecordingSink>,
    crossbeam_channel::Sender<PlayerEvent>,
) {
    let (h, _ev, sink, tx) = core_with_player();
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b"]));
    settle().await;
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    pos(&tx, 0);
    settle().await;
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    settle().await;
    (h, sink, tx)
}

#[tokio::test(start_paused = true)]
async fn importing_a_song_speed_reschedules_an_active_end_of_track_fade() {
    let (h, sink, tx) = eot_rig().await;
    pos(&tx, 180_000);
    settle().await;
    h.send(AppCommand::SetRememberTune(true));
    h.send(AppCommand::SetSpeed(2.0));
    settle().await;
    // Aynı ayarları yeniden yükleyince etkin sönme de yeniden konumlanır.
    let before = fade_outs(&sink).len();
    h.send(AppCommand::ReloadAudioSettings);
    settle().await;
    assert_eq!(fade_outs(&sink)[before..], [(10_000, 20_000, false)]);
}

#[tokio::test(start_paused = true)]
async fn end_of_track_fade_follows_the_position_and_seeks() {
    let (_h, sink, tx) = eot_rig().await;
    // No next track is mixed in while the timer is armed.
    assert_eq!(
        count(&sink, |c| matches!(
            c,
            PlayerCommand::SetStopAfterCurrent(true)
        )),
        1
    );
    pos(&tx, 170_000);
    settle().await;
    assert!(fade_outs(&sink).is_empty(), "30 s left: no fade yet");
    pos(&tx, 180_500);
    settle().await;
    assert_eq!(fade_outs(&sink), [(19_500, 20_000, false)]);
    // Normal progress does not resend.
    pos(&tx, 181_000);
    settle().await;
    assert_eq!(fade_outs(&sink).len(), 1);
    // Seek back inside the window: re-positioned (louder again).
    pos(&tx, 184_000);
    pos(&tx, 186_000);
    settle().await;
    pos(&tx, 182_000);
    settle().await;
    assert_eq!(fade_outs(&sink).last(), Some(&(18_000, 20_000, false)));
    // Seek forward: re-positioned (quieter).
    pos(&tx, 195_000);
    settle().await;
    assert_eq!(fade_outs(&sink).last(), Some(&(5_000, 20_000, false)));
    // Seek back out of the window: cancelled; coming back re-arms it.
    pos(&tx, 60_000);
    settle().await;
    assert_eq!(count(&sink, |c| matches!(c, PlayerCommand::CancelFade)), 1);
    pos(&tx, 190_000);
    settle().await;
    assert_eq!(fade_outs(&sink).last(), Some(&(10_000, 20_000, false)));
    send(&tx, PlayerEvent::TrackEnded);
    settle().await;
    assert_paused_then_restored(&sink);
    assert_eq!(
        count(&sink, |c| matches!(
            c,
            PlayerCommand::SetStopAfterCurrent(false)
        )),
        1
    );
    assert_eq!(sink.loads(), ["https://fake/a.m4a"]);
}

#[tokio::test(start_paused = true)]
async fn end_of_track_timer_armed_inside_the_window_fades_over_what_is_left() {
    let (h, _ev, sink, tx) = core_with_player();
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b"]));
    settle().await;
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    pos(&tx, 192_000);
    settle().await;
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    settle().await;
    // 8 s left: a full fade over those 8 s (no sudden drop).
    assert_eq!(fade_outs(&sink), [(8_000, 8_000, false)]);
}

#[tokio::test(start_paused = true)]
async fn end_of_track_timer_set_during_a_crossfade_applies_to_the_incoming_track() {
    let (h, ev, sink, tx) = core_with_player();
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b", "c"]));
    settle().await;
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    pos(&tx, 185_000);
    send(
        &tx,
        PlayerEvent::NearEnd {
            remaining_ms: 15_000,
        },
    );
    settle().await;
    assert_eq!(
        count(&sink, |c| matches!(c, PlayerCommand::Preload { .. })),
        1
    );
    // b is crossfading in when the timer is set: the engine keeps it (no PreloadFailed).
    sink.crossfading
        .store(true, std::sync::atomic::Ordering::Relaxed);
    pos(&tx, 195_000);
    settle().await;
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    settle().await;
    pos(&tx, 196_000);
    settle().await;
    assert!(
        fade_outs(&sink).is_empty(),
        "the outgoing track is not faded: the timer is for b"
    );
    // a ends: b plays on (already in the engine, no reload), the timer now counts b.
    while ev.try_recv().is_ok() {}
    send(&tx, PlayerEvent::TrackEnded);
    settle().await;
    sink.crossfading
        .store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(count(&sink, |c| matches!(c, PlayerCommand::Pause)), 0);
    assert_eq!(sink.loads(), ["https://fake/a.m4a"]);
    let evs: Vec<CoreEvent> = ev.try_iter().collect();
    assert!(
        evs.iter()
            .any(|e| matches!(e, CoreEvent::SleepTimerChanged(Some(_)))),
        "{evs:?}"
    );
    assert!(evs.iter().any(|e| matches!(e, CoreEvent::NowPlaying(n)
        if n.track.as_ref().is_some_and(|t| t.id == "b"))));
    // No preload for c while the timer runs.
    send(
        &tx,
        PlayerEvent::NearEnd {
            remaining_ms: 15_000,
        },
    );
    pos(&tx, 190_000);
    settle().await;
    assert_eq!(
        count(&sink, |c| matches!(c, PlayerCommand::Preload { .. })),
        1
    );
    assert_eq!(fade_outs(&sink), [(10_000, 20_000, false)]);
    // b ends: now the timer stops playback.
    send(&tx, PlayerEvent::TrackEnded);
    settle().await;
    assert_paused_then_restored(&sink);
    assert_eq!(sink.loads(), ["https://fake/a.m4a"]);
}

#[tokio::test(start_paused = true)]
async fn end_of_track_timer_without_a_known_duration_just_stops() {
    let sink = Arc::new(RecordingSink::default());
    let (player_tx, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player_tx.clone()));
    let (handle, _events) = Controller::spawn(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        Store::open_in_memory().unwrap(),
    );
    let mut t = track("a");
    t.duration_ms = None;
    handle.send(AppCommand::PlayTrack(t));
    settle().await;
    handle.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    // Commands and engine events use separate channels: apply the timer first.
    settle().await;
    player_tx
        .send(flowy_audio::PlayerEvent::Position {
            ms: 5_000,
            duration_ms: None,
            seek_gen: 0,
        })
        .unwrap();
    player_tx
        .send(flowy_audio::PlayerEvent::TrackEnded)
        .unwrap();
    settle().await;
    assert!(fade_outs(&sink).is_empty());
    assert_eq!(count(&sink, |c| matches!(c, PlayerCommand::Pause)), 1);
    assert_eq!(count(&sink, |c| matches!(c, PlayerCommand::CancelFade)), 0);
}

#[tokio::test(start_paused = true)]
async fn a_small_forward_seek_in_the_fade_window_repositions_the_fade() {
    let (h, sink, tx) = eot_rig().await;
    pos(&tx, 196_000);
    settle().await;
    assert_eq!(fade_outs(&sink).last(), Some(&(4_000, 20_000, false)));
    // 3 s before the end, 2 s forward (a position jump bigger than the ~100 ms cadence).
    pos(&tx, 197_000);
    settle().await;
    assert_eq!(fade_outs(&sink).len(), 1, "normal progress does not resend");
    pos(&tx, 199_000);
    settle().await;
    assert_eq!(fade_outs(&sink).last(), Some(&(1_000, 20_000, false)));
    // A seek is always a jump, however small: the engine's seek generation tells. A stale
    // position from before the seek (old generation) does not count as the jump.
    h.send(AppCommand::Seek(199_300));
    settle().await;
    pos_gen(&tx, 199_050, 0);
    settle().await;
    assert_eq!(fade_outs(&sink).len(), 2, "stale position: no resend");
    pos_gen(&tx, 199_300, 1);
    settle().await;
    assert_eq!(fade_outs(&sink).last(), Some(&(700, 20_000, false)));
}

#[tokio::test(start_paused = true)]
async fn nothing_autoplays_after_the_timer_stopped_until_the_user_plays() {
    let audio = FakeAudio::new();
    // b resolves late and turns out unplayable: the skip to c must not start playback.
    audio.delay("b", Duration::from_secs(15));
    audio.fail("b", flowy_plugin_api::ErrorKind::NotFound);
    let (h, _ev, sink, tx) = spawn_core(audio);
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b", "c"]));
    settle().await;
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    settle().await;
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::Minutes(1))));
    tokio::time::sleep(Duration::from_secs(55)).await;
    h.send(AppCommand::Next);
    tokio::time::sleep(Duration::from_secs(30)).await;
    settle().await;
    let autoplays = |sink: &RecordingSink| -> Vec<(String, bool)> {
        sink.snapshot()
            .iter()
            .filter_map(|c| match c {
                PlayerCommand::Load {
                    stream, autoplay, ..
                } => Some((stream.url.clone(), *autoplay)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        autoplays(&sink),
        [
            ("https://fake/a.m4a".to_string(), true),
            ("https://fake/c.m4a".to_string(), false)
        ]
    );
    // The user plays again: loads autoplay normally.
    h.send(AppCommand::PlayTrack(track("d")));
    tokio::time::sleep(Duration::from_secs(1)).await;
    settle().await;
    assert_eq!(autoplays(&sink).last().map(|l| l.1), Some(true));
}

#[tokio::test(start_paused = true)]
async fn cancelling_the_end_of_track_timer_requests_the_preload_again() {
    let (h, _ev, sink, tx) = core_with_player();
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b"]));
    settle().await;
    send(
        &tx,
        PlayerEvent::NearEnd {
            remaining_ms: 10_000,
        },
    );
    settle().await;
    let preloads =
        |sink: &RecordingSink| count(sink, |c| matches!(c, PlayerCommand::Preload { .. }));
    assert_eq!(preloads(&sink), 1);
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    settle().await;
    h.send(AppCommand::SetSleepTimer(None));
    settle().await;
    assert_eq!(
        count(&sink, |c| matches!(
            c,
            PlayerCommand::SetStopAfterCurrent(false)
        )),
        1
    );
    assert_eq!(preloads(&sink), 2);
}

#[tokio::test(start_paused = true)]
async fn a_quick_timer_set_and_cancel_preloads_only_once() {
    let audio = FakeAudio::new();
    audio.delay("b", Duration::from_secs(2));
    let (h, _ev, sink, tx) = spawn_core(audio);
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b"]));
    settle().await;
    send(
        &tx,
        PlayerEvent::NearEnd {
            remaining_ms: 10_000,
        },
    );
    settle().await;
    // The first resolution of b is still running when the timer is set and cancelled.
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    settle().await;
    h.send(AppCommand::SetSleepTimer(None));
    settle().await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    settle().await;
    assert_eq!(
        count(&sink, |c| matches!(c, PlayerCommand::Preload { .. })),
        1,
        "{:?}",
        sink.snapshot()
    );
}

fn preloads(sink: &RecordingSink) -> usize {
    count(sink, |c| matches!(c, PlayerCommand::Preload { .. }))
}

fn now_playing(evs: &[CoreEvent]) -> Option<(String, PlaybackState)> {
    evs.iter().rev().find_map(|e| match e {
        CoreEvent::NowPlaying(n) => Some((n.track.as_ref()?.id.clone(), n.state)),
        _ => None,
    })
}

/// a playing at 185 s of 200 s, b preloaded (id 1) and crossfading in.
async fn crossfade_rig(
    ids: &[&str],
) -> (
    flowy_core::ControllerHandle,
    crossbeam_channel::Receiver<CoreEvent>,
    Arc<RecordingSink>,
    crossbeam_channel::Sender<PlayerEvent>,
) {
    let (h, ev, sink, tx) = core_with_player();
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(ids));
    settle().await;
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    pos(&tx, 185_000);
    send(
        &tx,
        PlayerEvent::NearEnd {
            remaining_ms: 15_000,
        },
    );
    settle().await;
    assert_eq!(preloads(&sink), 1);
    sink.crossfading
        .store(true, std::sync::atomic::Ordering::Relaxed);
    send(&tx, PlayerEvent::CrossfadeStarted { id: 1 });
    pos(&tx, 195_000);
    settle().await;
    (h, ev, sink, tx)
}

#[tokio::test(start_paused = true)]
async fn cancelling_the_timer_before_the_engine_reports_the_drop_preloads_again() {
    let (h, _ev, sink, tx) = core_with_player();
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b"]));
    settle().await;
    // From here the engine's answers are sent by hand.
    sink.set_auto_ack(None);
    send(
        &tx,
        PlayerEvent::NearEnd {
            remaining_ms: 10_000,
        },
    );
    settle().await;
    assert_eq!(preloads(&sink), 1);
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    settle().await;
    h.send(AppCommand::SetSleepTimer(None));
    settle().await;
    // The engine's answer to the timer arrives only now: b was dropped and is needed again.
    send(&tx, PlayerEvent::PreloadDropped { id: 1 });
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    settle().await;
    assert_eq!(preloads(&sink), 2, "{:?}", sink.snapshot());
}

#[tokio::test(start_paused = true)]
async fn a_queue_change_during_a_crossfade_sends_no_second_preload() {
    let (h, _ev, sink, _tx) = crossfade_rig(&["a", "b", "c"]).await;
    h.send(AppCommand::AddNext(track("d")));
    settle().await;
    h.send(AppCommand::RemoveUpcoming(1));
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    settle().await;
    assert_eq!(preloads(&sink), 1, "{:?}", sink.snapshot());
}

#[tokio::test(start_paused = true)]
async fn a_preload_preset_change_before_the_crossfade_preloads_the_next_track_again() {
    let (h, _ev, sink, tx) = core_with_player();
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b", "c"]));
    settle().await;
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    pos(&tx, 185_000);
    send(
        &tx,
        PlayerEvent::NearEnd {
            remaining_ms: 15_000,
        },
    );
    settle().await;
    assert_eq!(preloads(&sink), 1);
    // No crossfade yet: the engine drops b (`PreloadDropped`) and b is preloaded again.
    h.send(AppCommand::SetPreload(PreloadMode::TwoTracks));
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    settle().await;
    let ids: Vec<u64> = sink
        .snapshot()
        .iter()
        .filter_map(|c| match c {
            PlayerCommand::Preload { stream, id } if stream.url.ends_with("/b.m4a") => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(ids, [1, 2], "{:?}", sink.snapshot());
}

#[tokio::test(start_paused = true)]
async fn a_preload_preset_change_during_a_crossfade_keeps_the_incoming_track() {
    let (h, ev, sink, tx) = crossfade_rig(&["a", "b", "c"]).await;
    // The preset is toggled while b crossfades in: the core asks the engine to clear its
    // slots, and the engine keeps the committed track (no `PreloadDropped`).
    h.send(AppCommand::SetPreload(PreloadMode::TwoTracks));
    settle().await;
    h.send(AppCommand::SetPreload(PreloadMode::FirstChunk));
    settle().await;
    assert_eq!(
        count(&sink, |c| matches!(c, PlayerCommand::ClearPreload)),
        2,
        "{:?}",
        sink.snapshot()
    );
    // a ends: b, already playing in the engine, becomes current without a reload.
    send(&tx, PlayerEvent::TrackEnded);
    settle().await;
    sink.crossfading
        .store(false, std::sync::atomic::Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(1)).await;
    settle().await;
    assert_eq!(
        sink.loads(),
        ["https://fake/a.m4a"],
        "{:?}",
        sink.snapshot()
    );
    assert_eq!(preloads(&sink), 1, "{:?}", sink.snapshot());
    assert_eq!(
        count(&sink, |c| matches!(
            c,
            PlayerCommand::Seek(_) | PlayerCommand::SeekTracked { .. }
        )),
        0
    );
    let evs: Vec<CoreEvent> = ev.try_iter().collect();
    assert_eq!(
        now_playing(&evs),
        Some(("b".to_string(), PlaybackState::Playing))
    );
}

#[tokio::test(start_paused = true)]
async fn a_queue_change_during_a_crossfade_keeps_the_timer_on_the_incoming_track() {
    let (h, ev, sink, tx) = crossfade_rig(&["a", "b", "c"]).await;
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    settle().await;
    h.send(AppCommand::AddNext(track("d")));
    settle().await;
    // a ends: b (already heard) plays on and carries the timer; d comes after it.
    send(&tx, PlayerEvent::TrackEnded);
    settle().await;
    sink.crossfading
        .store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(count(&sink, |c| matches!(c, PlayerCommand::Pause)), 0);
    assert_eq!(sink.loads(), ["https://fake/a.m4a"]);
    let evs: Vec<CoreEvent> = ev.try_iter().collect();
    assert_eq!(
        now_playing(&evs),
        Some(("b".to_string(), PlaybackState::Playing))
    );
    // b ends: the timer stops playback there, d is selected next.
    send(&tx, PlayerEvent::TrackEnded);
    settle().await;
    assert_eq!(count(&sink, |c| matches!(c, PlayerCommand::Pause)), 1);
    assert_eq!(sink.loads(), ["https://fake/a.m4a"]);
    let evs: Vec<CoreEvent> = ev.try_iter().collect();
    assert_eq!(
        now_playing(&evs),
        Some(("d".to_string(), PlaybackState::Stopped))
    );
}

#[tokio::test(start_paused = true)]
async fn a_seek_that_drops_the_incoming_track_stops_at_the_end_of_the_heard_one() {
    let (h, ev, sink, tx) = crossfade_rig(&["a", "b", "c"]).await;
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    settle().await;
    // Seeking inside a cancels the crossfade: the engine drops b and says so.
    h.send(AppCommand::Seek(100_000));
    settle().await;
    pos_gen(&tx, 100_000, 1);
    send(&tx, PlayerEvent::PreloadDropped { id: 1 });
    settle().await;
    // The timer is a's again: its fade starts in a's last 20 s.
    pos_gen(&tx, 185_000, 1);
    settle().await;
    assert_eq!(fade_outs(&sink), [(15_000, 20_000, false)]);
    while ev.try_recv().is_ok() {}
    send(&tx, PlayerEvent::TrackEnded);
    settle().await;
    assert_paused_then_restored(&sink);
    assert_eq!(sink.loads(), ["https://fake/a.m4a"]);
    let evs: Vec<CoreEvent> = ev.try_iter().collect();
    assert!(evs.contains(&CoreEvent::SleepTimerChanged(None)), "{evs:?}");
    assert_eq!(
        now_playing(&evs),
        Some(("b".to_string(), PlaybackState::Stopped))
    );
}

#[tokio::test(start_paused = true)]
async fn a_stale_drop_answer_keeps_a_newer_preload() {
    let audio = FakeAudio::new();
    audio.delay("b", Duration::from_secs(2));
    let (h, _ev, sink, tx) = spawn_core(audio);
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b"]));
    settle().await;
    sink.set_auto_ack(None);
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    send(
        &tx,
        PlayerEvent::NearEnd {
            remaining_ms: 10_000,
        },
    );
    settle().await;
    // b is still resolving when the timer is set (the engine's slot is empty) and cancelled.
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    settle().await;
    h.send(AppCommand::SetSleepTimer(None));
    settle().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    settle().await;
    assert_eq!(preloads(&sink), 1);
    // The engine's late answer to the timer (empty slot) must not forget the new preload.
    send(&tx, PlayerEvent::PreloadDropped { id: 0 });
    settle().await;
    send(&tx, PlayerEvent::TrackEnded);
    settle().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    settle().await;
    assert_eq!(sink.loads(), ["https://fake/a.m4a"], "b plays gapless");
}

#[tokio::test(start_paused = true)]
async fn a_seek_after_the_crossfade_finished_moves_the_timer_to_the_incoming_track() {
    let (h, ev, sink, tx) = crossfade_rig(&["a", "b", "c"]).await;
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    settle().await;
    // The mixer already swapped to b, a's end is still queued for the device. A seek (in b)
    // discards that audio: the engine reports a's end first, then b's new position.
    while ev.try_recv().is_ok() {}
    h.send(AppCommand::Seek(1_000));
    settle().await;
    send(&tx, PlayerEvent::TrackEnded);
    send(&tx, PlayerEvent::Buffering(true));
    pos_gen(&tx, 1_000, 1);
    settle().await;
    sink.crossfading
        .store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(count(&sink, |c| matches!(c, PlayerCommand::Pause)), 0);
    assert_eq!(sink.loads(), ["https://fake/a.m4a"]);
    let evs: Vec<CoreEvent> = ev.try_iter().collect();
    assert_eq!(
        now_playing(&evs),
        Some(("b".to_string(), PlaybackState::Playing))
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, CoreEvent::SleepTimerChanged(Some(_)))),
        "{evs:?}"
    );
    // The timer belongs to b now: its fade follows b's position, its end stops playback.
    pos_gen(&tx, 185_000, 1);
    settle().await;
    assert_eq!(fade_outs(&sink), [(15_000, 20_000, false)]);
    send(&tx, PlayerEvent::TrackEnded);
    settle().await;
    assert_paused_then_restored(&sink);
    assert_eq!(sink.loads(), ["https://fake/a.m4a"]);
    let evs: Vec<CoreEvent> = ev.try_iter().collect();
    assert!(evs.contains(&CoreEvent::SleepTimerChanged(None)), "{evs:?}");
    assert_eq!(
        now_playing(&evs),
        Some(("c".to_string(), PlaybackState::Stopped))
    );
}

#[tokio::test]
async fn late_radio_result_does_not_autoplay_a_cached_seed_after_the_sleep_stop() {
    use flowy_audio::NoRewrite;
    use flowy_audio::cache::CacheKey;
    use flowy_audio::range_reader::CHUNK;
    use flowy_core::{MediaCache, MediaOptions};

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let media = MediaCache::open(dir.path().join("audio-cache"), store.clone()).unwrap();
    // The radio seed is fully cached: its load is synchronous (no resolve step to hold back).
    let mut body = vec![7u8; 2000];
    body[4..8].copy_from_slice(b"ftyp");
    let e = media
        .audio_cache()
        .entry(&CacheKey::new("fake", "seed", "0"));
    e.init_total(body.len() as u64).unwrap();
    for (idx, c) in body.chunks(CHUNK as usize).enumerate() {
        e.write_chunk(idx as u64, c).unwrap();
    }
    assert!(e.is_complete());

    let sink = Arc::new(RecordingSink::default());
    let (tx, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(tx.clone()));
    let (h, _ev) = Controller::new_with_media(
        Arc::new(SlowRadioMeta(Duration::from_millis(700))),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store,
        MediaOptions {
            media,
            rewriter: Arc::new(NoRewrite),
            images_dir: None,
            cover_urls: None,
        },
    );
    let pause = Duration::from_millis(150);
    h.send(ctx(&["a"]));
    std::thread::sleep(pause);
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    std::thread::sleep(pause);
    // The radio request is issued before the timer stops playback; its answer comes later.
    h.send(AppCommand::StartRadio(track("seed")));
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    std::thread::sleep(pause);
    send(&tx, PlayerEvent::TrackEnded);
    std::thread::sleep(pause);
    assert!(
        count(&sink, |c| matches!(c, PlayerCommand::Pause)) >= 1,
        "the timer stopped playback"
    );
    std::thread::sleep(Duration::from_millis(1200));
    let seed_loads = |sink: &RecordingSink| -> Vec<bool> {
        sink.snapshot()
            .iter()
            .filter_map(|c| match c {
                PlayerCommand::LoadCached { key, autoplay, .. } if key.track_id == "seed" => {
                    Some(*autoplay)
                }
                _ => None,
            })
            .collect()
    };
    assert_eq!(seed_loads(&sink), [false], "loaded but not started");
    // An explicit user play lifts the stop again.
    h.send(AppCommand::PlayTrack(track("seed")));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(seed_loads(&sink).last(), Some(&true));
}

#[tokio::test(start_paused = true)]
async fn the_end_of_track_fade_runs_on_wall_time_at_any_speed() {
    let (h, _ev, sink, tx) = core_with_player();
    sink.set_auto_ack(Some(tx.clone()));
    h.send(ctx(&["a", "b"]));
    settle().await;
    h.send(AppCommand::SetSpeed(2.0));
    send(&tx, PlayerEvent::State(PlaybackState::Playing));
    pos(&tx, 192_000);
    settle().await;
    h.send(AppCommand::SetSleepTimer(Some(SleepTimer::EndOfTrack)));
    settle().await;
    // 8 s of the track left at 2x are 4 s on the clock: the fade fits them.
    assert_eq!(fade_outs(&sink), [(4_000, 4_000, false)]);
}
