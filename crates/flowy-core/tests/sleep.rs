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
