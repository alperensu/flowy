//! Yerel ağ (`provider = "lan"`) parçalarının yönlendirmesi: YouTube çözümüne asla gitmezler;
//! kurulu LAN sağlayıcısına çözülürler, sağlayıcı yoksa bir kez atlanırlar.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use common::*;
use crossbeam_channel::{Receiver, Sender};
use flowy_audio::PlayerEvent;
use flowy_core::{
    AppCommand, Controller, ControllerHandle, CoreEvent, QueueSource, clear_lan_audio,
    install_lan_audio, is_local,
};
use flowy_plugin_api::{AudioCodec, AudioProvider, AudioStream, ProviderResult, Track};
use flowy_store::Store;

struct FakeLan;

#[async_trait]
impl AudioProvider for FakeLan {
    fn id(&self) -> &str {
        "lan"
    }

    async fn resolve_streams(&self, t: &Track) -> ProviderResult<Vec<AudioStream>> {
        let mut s = stream(
            &format!("http://127.0.0.1:9/secret/{}", t.id),
            AudioCodec::Mp3,
        );
        s.headers
            .push((flowy_store::LAN_STREAM_HEADER.to_string(), "1".to_string()));
        Ok(vec![s])
    }
}

struct Rig {
    handle: ControllerHandle,
    _events: Receiver<CoreEvent>,
    _player: Sender<PlayerEvent>,
    sink: Arc<RecordingSink>,
    audio: Arc<FakeAudio>,
}

fn rig() -> Rig {
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let audio = FakeAudio::new();
    let clock = Arc::new(AtomicU64::new(1_000));
    let (handle, events) = Controller::new_with_sink_and_clock(
        Arc::new(FakeMeta),
        audio.clone(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        Store::open_in_memory().unwrap(),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    );
    Rig {
        handle,
        _events: events,
        _player: player,
        sink,
        audio,
    }
}

fn lan_track(id: &str) -> Track {
    let mut t = track(id);
    t.provider = "lan".into();
    t
}

fn yt(id: &str) -> Track {
    let mut t = track(id);
    t.provider = "ytmusic".into();
    t
}

fn wait_loads(r: &Rig, n: usize) -> Vec<String> {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let l = r.sink.loads();
        if l.len() >= n {
            return l;
        }
        assert!(Instant::now() < end, "yükleme bekleniyor: {l:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn play(r: &Rig, tracks: Vec<Track>) {
    r.handle.send(AppCommand::PlayContext {
        tracks,
        start: 0,
        source: QueueSource::Search,
    });
}

#[test]
fn lan_tracks_never_reach_youtube_and_follow_the_installed_provider() {
    assert!(is_local(&lan_track("a")));
    // Without a LAN source the track is skipped once and the online one plays; the online
    // resolver is never asked about the LAN id.
    clear_lan_audio();
    let r = rig();
    play(&r, vec![lan_track("L1"), yt("y1")]);
    assert_eq!(wait_loads(&r, 1)[0], "https://fake/y1.m4a");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r.audio.calls_for("L1"), 0);

    // With the source installed the track loads from the gateway address.
    install_lan_audio(Arc::new(FakeLan));
    let r = rig();
    play(&r, vec![lan_track("L2")]);
    assert_eq!(wait_loads(&r, 1)[0], "http://127.0.0.1:9/secret/L2");
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        r.audio.calls.lock().unwrap().is_empty(),
        "YouTube çözümleyicisi çağrıldı: {:?}",
        r.audio.calls
    );
    clear_lan_audio();
}
