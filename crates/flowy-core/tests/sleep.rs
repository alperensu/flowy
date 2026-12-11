mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use flowy_audio::PlayerCommand;
use flowy_core::{AppCommand, Controller, CoreEvent, SleepTimer};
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
