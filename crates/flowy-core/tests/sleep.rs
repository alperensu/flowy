mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use flowy_audio::PlayerCommand;
use flowy_core::{AppCommand, Controller, CoreEvent, QueueSource, RepeatMode, SleepTimer};
use flowy_store::Store;

#[tokio::test(start_paused = true)]
async fn minutes_timer_pauses_after_the_delay() {
    let sink = Arc::new(RecordingSink::default());
    let (_player_tx, player_rx) = crossbeam_channel::unbounded();
    let (handle, events) = Controller::spawn(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        Store::open_in_memory().unwrap(),
    );
    handle.send(AppCommand::SetSleepTimer(Some(SleepTimer::Minutes(1))));
    tokio::time::sleep(Duration::from_secs(59)).await;
    assert!(
        !sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Pause))
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        sink.snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::Pause)),
        "{:?}",
        sink.snapshot()
    );
    let evs: Vec<CoreEvent> = events.try_iter().collect();
    assert!(evs.contains(&CoreEvent::SleepTimerChanged(Some(60_000))));
    assert_eq!(evs.last(), Some(&CoreEvent::SleepTimerChanged(None)));
}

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

fn expired(tx: &crossbeam_channel::Sender<flowy_audio::PlayerEvent>, at_ms: u64) {
    tx.send(flowy_audio::PlayerEvent::StreamExpired { at_ms })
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
        expired(&tx, 1000);
        settle().await;
        tokio::time::sleep(Duration::from_millis(delay_ms - 200)).await;
        assert_eq!(sink.loads().len(), n - 1, "loaded too early (attempt {n})");
        tokio::time::sleep(Duration::from_millis(400)).await;
        settle().await;
        assert_eq!(sink.loads().len(), n, "no reload (attempt {n})");
    }
    // The fourth expiry exceeds the limit: toast and move on to the next track.
    expired(&tx, 1000);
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
    expired(&tx, 1000);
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
    expired(&tx, 1000);
    settle().await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    settle().await;
    assert_eq!(sink.loads().len(), 2);
    for ms in (0..=30_000u64).step_by(1000) {
        tx.send(flowy_audio::PlayerEvent::Position {
            ms,
            duration_ms: Some(300_000),
        })
        .unwrap();
    }
    settle().await;
    // Counter is back at zero: the next retry again waits only 1 s.
    expired(&tx, 31_000);
    settle().await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    settle().await;
    assert_eq!(sink.loads().len(), 3);
}
