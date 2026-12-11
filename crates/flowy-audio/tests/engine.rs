//! Needs a real audio output device: run with `cargo test -p flowy-audio -- --ignored --nocapture`.
mod common;

use std::time::{Duration, Instant};

use common::{Behavior, fixture, serve, stream};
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
        t.elapsed() < Duration::from_secs(2),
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
