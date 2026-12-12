//! Needs a real audio output device: run with `cargo test -p flowy-audio -- --ignored --nocapture`.
mod common;

use std::time::{Duration, Instant};

use common::{Behavior, fixture, fixture_named, serve, stream};
use crossbeam_channel::Receiver;
use flowy_audio::{AudioEngine, EngineConfig, PlaybackState, PlayerCommand, PlayerEvent};

fn wait_for(
    rx: &Receiver<PlayerEvent>,
    secs: u64,
    mut f: impl FnMut(&PlayerEvent) -> bool,
) -> Option<PlayerEvent> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(ev) => {
                println!("event: {ev:?}");
                if f(&ev) {
                    return Some(ev);
                }
            }
            Err(_) => return None,
        }
    }
    None
}

#[test]
#[ignore = "needs an audio output device"]
fn plays_seeks_and_ends() {
    let body = fixture();
    let srv = serve(body.clone(), Behavior::Normal);
    let (handle, rx) = AudioEngine::start(EngineConfig::default()).expect("start engine");

    handle.send(PlayerCommand::SetVolume(0.2));
    handle.send(PlayerCommand::Load {
        stream: stream(srv.url("/tone.m4a"), Some(body.len() as u64)),
        start_ms: 0,
        autoplay: true,
    });

    let t = Instant::now();
    let pos = wait_for(
        &rx,
        5,
        |e| matches!(e, PlayerEvent::Position { ms, .. } if *ms > 0),
    );
    assert!(pos.is_some(), "no Position.ms > 0");
    assert!(
        t.elapsed() < Duration::from_secs(1),
        "position took {:?}",
        t.elapsed()
    );

    handle.send(PlayerCommand::Seek(3000));
    let after = wait_for(
        &rx,
        3,
        |e| matches!(e, PlayerEvent::Position { ms, .. } if *ms >= 3000),
    );
    assert!(after.is_some(), "position never reached 3000 after seek");

    let ended = wait_for(&rx, 6, |e| matches!(e, PlayerEvent::TrackEnded));
    assert!(ended.is_some(), "no TrackEnded");
    let stopped = wait_for(&rx, 2, |e| {
        matches!(e, PlayerEvent::State(PlaybackState::Stopped))
    });
    assert!(stopped.is_some(), "state did not return to Stopped");
}

#[test]
#[ignore = "needs an audio output device"]
fn crossfades_into_preloaded_track() {
    let body = fixture();
    let srv = serve(body.clone(), Behavior::Normal);
    let (handle, rx) = AudioEngine::start(EngineConfig::default()).expect("start engine");
    let st = || stream(srv.url("/tone.m4a"), Some(body.len() as u64));

    handle.send(PlayerCommand::SetVolume(0.2));
    handle.send(PlayerCommand::SetCrossfadeMs(1000));
    handle.send(PlayerCommand::Load {
        stream: st(),
        start_ms: 0,
        autoplay: true,
    });
    handle.send(PlayerCommand::Preload { stream: st() });

    let t = Instant::now();
    let mut ended = 0;
    wait_for(&rx, 14, |e| {
        if matches!(e, PlayerEvent::TrackEnded) {
            ended += 1;
        }
        ended == 2
    });
    assert_eq!(ended, 2, "both tracks should end");
    // 2 x ~5 s minus a 1 s overlap.
    assert!(
        t.elapsed() < Duration::from_millis(10_000),
        "took {:?}",
        t.elapsed()
    );
    assert!(
        t.elapsed() > Duration::from_millis(8_000),
        "took {:?}",
        t.elapsed()
    );
}

/// While the network stalls mid-stream the engine must stay responsive and report buffering.
#[test]
#[ignore = "needs an audio output device"]
fn stays_responsive_while_network_stalls() {
    let body = fixture_named("tone_long_40s.m4a");
    // Probe + first read-ahead pass; later chunk requests stall for 5 s.
    let srv = serve(
        body.clone(),
        Behavior::StallAfter(1, Duration::from_secs(5)),
    );
    let (handle, rx) = AudioEngine::start(EngineConfig::default()).expect("start engine");
    handle.send(PlayerCommand::SetVolume(0.2));
    handle.send(PlayerCommand::Load {
        stream: stream(srv.url("/long.m4a"), Some(body.len() as u64)),
        start_ms: 36_000,
        autoplay: true,
    });
    // Wait for a starvation Buffering(true) after playback started.
    let mut started = false;
    let stalled = wait_for(&rx, 8, |e| {
        if matches!(e, PlayerEvent::State(PlaybackState::Playing)) {
            started = true;
        }
        started && matches!(e, PlayerEvent::Buffering(true))
    });
    assert!(stalled.is_some(), "no Buffering(true) during the stall");

    let t = Instant::now();
    handle.send(PlayerCommand::Pause);
    let paused = wait_for(&rx, 2, |e| {
        matches!(e, PlayerEvent::State(PlaybackState::Paused))
    });
    assert!(paused.is_some());
    assert!(
        t.elapsed() < Duration::from_millis(100),
        "pause took {:?}",
        t.elapsed()
    );

    let t = Instant::now();
    handle.send(PlayerCommand::Stop);
    let stopped = wait_for(&rx, 2, |e| {
        matches!(e, PlayerEvent::State(PlaybackState::Stopped))
    });
    assert!(stopped.is_some());
    assert!(
        t.elapsed() < Duration::from_millis(100),
        "stop took {:?}",
        t.elapsed()
    );
}

#[test]
#[ignore = "needs an audio output device"]
fn every_load_emits_load_started() {
    let body = fixture();
    let srv = serve(body.clone(), Behavior::Normal);
    let (handle, rx) = AudioEngine::start(EngineConfig::default()).expect("start engine");
    handle.send(PlayerCommand::SetVolume(0.2));
    for _ in 0..2 {
        handle.send(PlayerCommand::Load {
            stream: stream(srv.url("/tone.m4a"), Some(body.len() as u64)),
            start_ms: 0,
            autoplay: true,
        });
    }
    let mut started = 0;
    wait_for(&rx, 5, |e| {
        if matches!(e, PlayerEvent::LoadStarted) {
            started += 1;
        }
        started == 2
    });
    assert_eq!(started, 2, "expected one LoadStarted per Load");
}

#[test]
#[ignore = "needs an audio output device"]
fn stop_after_current_drops_a_crossfade_already_in_the_ring() {
    let body = fixture();
    let srv = serve(body.clone(), Behavior::Normal);
    let (handle, rx) = AudioEngine::start(EngineConfig::default()).expect("start engine");
    handle.send(PlayerCommand::SetVolume(0.1));
    handle.send(PlayerCommand::SetCrossfadeMs(3000));
    let s = || stream(srv.url("/tone.m4a"), Some(body.len() as u64));
    handle.send(PlayerCommand::Load {
        stream: s(),
        start_ms: 0,
        autoplay: true,
    });
    handle.send(PlayerCommand::Preload { stream: s() });
    // The 5 s tone crossfades over its last 3 s: at 2.6 s heard the next track is mixed in.
    assert!(
        wait_for(
            &rx,
            10,
            |e| matches!(e, PlayerEvent::Position { ms, .. } if *ms >= 2600)
        )
        .is_some()
    );
    handle.send(PlayerCommand::SetStopAfterCurrent(true));
    let mut ended = false;
    let deadline = Instant::now() + Duration::from_secs(6);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(PlayerEvent::TrackEnded) => ended = true,
            Ok(PlayerEvent::State(PlaybackState::Stopped)) if ended => break,
            Ok(PlayerEvent::Position { ms, .. }) => {
                assert!(ms >= 2000, "the next track is playing (position {ms})");
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(ended, "the current track did not end");
}
