//! Disk cache in the controller: cached replay without network, prefetch scheduling,
//! offline skipping and the download state machine.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::*;
use crossbeam_channel::{Receiver, Sender};
use flowy_audio::cache::CacheKey;
use flowy_audio::range_reader::CHUNK;
use flowy_audio::{NoRewrite, PlaybackState, PlayerCommand, PlayerEvent};
use flowy_core::{
    AppCommand, CollectionKind, Controller, ControllerHandle, CoreEvent, DownloadManager,
    DownloadState, MediaCache, MediaOptions, OFFLINE_SKIP_MESSAGE, QueueSource,
};
use flowy_plugin_api::{AudioCodec, AudioStream, ErrorKind};
use flowy_store::Store;
use tiny_http::{Header, Response, Server};

struct Rig {
    handle: ControllerHandle,
    events: Receiver<CoreEvent>,
    player: Sender<PlayerEvent>,
    sink: Arc<RecordingSink>,
    audio: Arc<FakeAudio>,
    store: Store,
    media: Arc<MediaCache>,
    _dir: tempfile::TempDir,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let media = MediaCache::open(dir.path().join("audio-cache"), store.clone()).unwrap();
    let audio = FakeAudio::new();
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
    Rig {
        handle,
        events,
        player,
        sink,
        audio,
        store,
        media,
        _dir: dir,
    }
}

impl Rig {
    fn play(&self, ids: &[&str]) {
        self.handle.send(AppCommand::PlayContext {
            tracks: ids.iter().map(|i| track(i)).collect(),
            start: 0,
            source: QueueSource::Search,
        });
    }

    /// Puts a complete file for `id` into the cache (as a finished earlier play would).
    fn cache_track(&self, id: &str, body: &[u8]) {
        let e = self
            .media
            .audio_cache()
            .entry(&CacheKey::new("fake", id, "140"));
        e.init_total(body.len() as u64).unwrap();
        for (idx, c) in body.chunks(CHUNK as usize).enumerate() {
            e.write_chunk(idx as u64, c).unwrap();
        }
        assert!(e.is_complete());
    }

    fn wait_event(&self, what: &str, pred: impl Fn(&CoreEvent) -> bool) -> CoreEvent {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(e) if pred(&e) => return e,
                Ok(_) => {}
                Err(_) => panic!("timed out waiting for {what}"),
            }
        }
    }

    fn playing_until(&self, upto_ms: u64) {
        self.player
            .send(PlayerEvent::State(PlaybackState::Playing))
            .unwrap();
        let mut ms = 0;
        while ms <= upto_ms {
            self.player
                .send(PlayerEvent::Position {
                    ms,
                    duration_ms: Some(100_000),
                })
                .unwrap();
            ms += 1000;
        }
    }

    fn prefetches(&self) -> Vec<(String, Option<CacheKey>)> {
        self.sink
            .snapshot()
            .into_iter()
            .filter_map(|c| match c {
                PlayerCommand::Prefetch { stream, key } => Some((stream.url, key)),
                _ => None,
            })
            .collect()
    }
}

fn is_cached_load(c: &PlayerCommand, id: &str) -> bool {
    matches!(c, PlayerCommand::LoadCached { stream, key, .. }
        if key.track_id == id && stream.url.is_empty())
}

#[test]
fn cached_track_replays_from_disk_without_resolving() {
    let r = rig();
    r.cache_track("a", &[7u8; 5000]);
    r.play(&["a"]);
    let c = r.sink.wait_for("cached load", |c| {
        matches!(c, PlayerCommand::LoadCached { .. })
    });
    assert!(is_cached_load(&c, "a"), "{c:?}");
    if let PlayerCommand::LoadCached { stream, .. } = c {
        assert_eq!(stream.content_length, Some(5000));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        r.audio.calls_for("a"),
        0,
        "no network resolve for a cached track"
    );
    // The play counts for eviction.
    let stem = CacheKey::new("fake", "a", "140").stem();
    assert_eq!(r.store.audio_cache_get(&stem).unwrap().play_count, 1);
}

#[test]
fn streamed_track_loads_through_cache_unless_disabled() {
    let r = rig();
    r.audio.results.lock().unwrap().insert(
        "b".into(),
        Ok(vec![AudioStream {
            url: "https://rr1.googlevideo.com/videoplayback?expire=99999999999&itag=140".into(),
            ..stream("x", AudioCodec::Aac)
        }]),
    );
    r.play(&["b"]);
    let c = r
        .sink
        .wait_for("load", |c| matches!(c, PlayerCommand::LoadCached { .. }));
    match c {
        PlayerCommand::LoadCached { key, stream, .. } => {
            assert_eq!(key, CacheKey::new("fake", "b", "140"));
            assert!(stream.url.contains("googlevideo"));
        }
        _ => unreachable!(),
    }
    // cache.max_bytes = 0: played tracks are not cached.
    r.store
        .set(flowy_store::CACHE_MAX_BYTES_KEY, &0u64)
        .unwrap();
    r.play(&["c"]);
    r.sink.wait_for(
        "plain load",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.contains("/c.m4a")),
    );
}

#[test]
fn prefetch_resolves_the_next_track_once_and_preload_reuses_it() {
    let r = rig();
    r.play(&["a", "b", "c"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::LoadCached { .. }));
    // Not before the track has played a few seconds.
    r.playing_until(2000);
    std::thread::sleep(Duration::from_millis(150));
    assert!(r.prefetches().is_empty());
    r.playing_until(6000);
    r.sink.wait_for("prefetch b", |c| {
        matches!(c, PlayerCommand::Prefetch { stream, key: Some(k) }
            if stream.url.ends_with("/b.m4a") && k.track_id == "b")
    });
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(r.prefetches().len(), 1, "default mode prefetches one track");
    assert_eq!(r.audio.calls_for("b"), 1);
    // Near the end the preload uses the prefetched URL: no second resolve.
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 9000 })
        .unwrap();
    r.sink.wait_for(
        "preload b",
        |c| matches!(c, PlayerCommand::PreloadCached { key, .. } if key.track_id == "b"),
    );
    assert_eq!(r.audio.calls_for("b"), 1);
}

#[test]
fn prefetch_mode_next2_and_off() {
    let r = rig();
    r.store
        .set(flowy_store::CACHE_PREFETCH_KEY, &"next2")
        .unwrap();
    r.cache_track("c", &[1u8; 100]);
    r.play(&["a", "b", "c", "d"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::LoadCached { .. }));
    r.playing_until(5000);
    r.sink.wait_for(
        "prefetch b",
        |c| matches!(c, PlayerCommand::Prefetch { key: Some(k), .. } if k.track_id == "b"),
    );
    std::thread::sleep(Duration::from_millis(200));
    // "c" is already cached, so only "b" goes out; "d" is beyond two tracks.
    assert_eq!(r.prefetches().len(), 1);
    assert_eq!(r.audio.calls_for("c"), 0);

    let r = rig();
    r.store
        .set(flowy_store::CACHE_PREFETCH_KEY, &"off")
        .unwrap();
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::LoadCached { .. }));
    r.playing_until(8000);
    std::thread::sleep(Duration::from_millis(200));
    assert!(r.prefetches().is_empty());
    assert_eq!(r.audio.calls_for("b"), 0);
}

#[test]
fn offline_skips_uncached_tracks_to_the_next_cached_one() {
    let r = rig();
    r.cache_track("z", &[3u8; 2000]);
    for id in ["x", "y"] {
        r.audio.fail(id, ErrorKind::Network);
    }
    r.play(&["x", "y", "z"]);
    let c = r.sink.wait_for("cached z", |c| {
        matches!(c, PlayerCommand::LoadCached { .. })
    });
    assert!(is_cached_load(&c, "z"), "{c:?}");
    r.wait_event(
        "offline toast",
        |e| matches!(e, CoreEvent::Toast(m) if m == OFFLINE_SKIP_MESSAGE),
    );
    // "y" was skipped without a network attempt.
    assert_eq!(r.audio.calls_for("y"), 0);
}

#[test]
fn non_network_resolve_errors_do_not_trigger_offline_skipping() {
    let r = rig();
    r.cache_track("z", &[3u8; 2000]);
    r.audio.fail("x", ErrorKind::RateLimited);
    r.play(&["x", "y", "z"]);
    r.wait_event(
        "old error toast",
        |e| matches!(e, CoreEvent::Toast(m) if m == "Şarkı yüklenemedi, bağlantını kontrol et"),
    );
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !r.sink
            .snapshot()
            .iter()
            .any(|c| matches!(c, PlayerCommand::LoadCached { .. })),
        "a rate limit is not offline"
    );
}

#[test]
fn cached_preload_counts_as_a_play() {
    let r = rig();
    r.cache_track("b", &[2u8; 3000]);
    r.play(&["a", "b"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::LoadCached { .. }));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 9000 })
        .unwrap();
    r.sink.wait_for("preload b", |c| {
        matches!(c, PlayerCommand::PreloadCached { stream, key }
            if key.track_id == "b" && stream.url.is_empty())
    });
    let stem = CacheKey::new("fake", "b", "140").stem();
    assert_eq!(r.store.audio_cache_get(&stem).unwrap().play_count, 1);
    assert_eq!(r.audio.calls_for("b"), 0);
}

// ---- downloads --------------------------------------------------------------------------

/// Range server; `gate` holds every response while set.
fn serve(body: Vec<u8>, gate: Arc<AtomicBool>) -> (String, Arc<AtomicBool>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    std::thread::spawn(move || {
        while !stop2.load(Ordering::SeqCst) {
            let Ok(Some(rq)) = server.recv_timeout(Duration::from_millis(50)) else {
                continue;
            };
            while gate.load(Ordering::SeqCst) && !stop2.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
            let total = body.len();
            let range = rq
                .headers()
                .iter()
                .find(|h| h.field.equiv("Range"))
                .and_then(|h| h.value.as_str().strip_prefix("bytes=").map(str::to_string));
            let (a, b) = range
                .as_deref()
                .and_then(|r| r.split_once('-'))
                .map(|(a, b)| {
                    (
                        a.parse::<usize>().unwrap(),
                        b.parse::<usize>().unwrap_or(total - 1).min(total - 1),
                    )
                })
                .unwrap_or((0, total - 1));
            let cr = format!("bytes {a}-{b}/{total}");
            let _ = rq.respond(
                Response::from_data(body[a..=b].to_vec())
                    .with_status_code(206)
                    .with_header(Header::from_bytes(&b"Content-Range"[..], cr.as_bytes()).unwrap()),
            );
        }
    });
    (format!("http://{addr}"), stop)
}

fn wait_state(r: &Rig, id: &str, st: DownloadState) {
    r.wait_event(
        &format!("{id} {st:?}"),
        |e| matches!(e, CoreEvent::DownloadChanged(u) if u.track.id == id && u.state == st),
    );
}

fn local_stream(base: &str, id: &str, len: usize, bitrate: u32) -> AudioStream {
    AudioStream {
        url: format!("{base}/{id}.m4a?itag=140&expire=99999999999"),
        bitrate,
        content_length: Some(len as u64),
        ..stream("x", AudioCodec::Aac)
    }
}

#[test]
fn download_pause_resume_finish_offline_and_remove() {
    let r = rig();
    let body: Vec<u8> = (0..(CHUNK as usize * 3 + 99))
        .map(|i| (i % 251) as u8)
        .collect();
    let gate = Arc::new(AtomicBool::new(true));
    let (base, stop) = serve(body.clone(), gate.clone());
    // "Best" picks the higher bitrate; the other URL does not exist.
    r.audio.results.lock().unwrap().insert(
        "d1".into(),
        Ok(vec![
            AudioStream {
                url: format!("{base}/missing?itag=139"),
                ..local_stream(&base, "x", body.len(), 48_000)
            },
            local_stream(&base, "d1", body.len(), 128_000),
        ]),
    );
    let t = track("d1");
    r.handle.send(AppCommand::DownloadTrack(t.clone()));
    wait_state(&r, "d1", DownloadState::Queued);
    wait_state(&r, "d1", DownloadState::Downloading);
    // Paused while its first request hangs.
    r.handle.send(AppCommand::PauseDownloads(Some(t.clone())));
    gate.store(false, Ordering::SeqCst);
    wait_state(&r, "d1", DownloadState::Paused);
    assert_eq!(
        r.store.download_get("fake", "d1").unwrap().state,
        DownloadState::Paused
    );
    r.handle.send(AppCommand::ResumeDownloads(Some(t.clone())));
    wait_state(&r, "d1", DownloadState::Done);
    let row = r.store.download_get("fake", "d1").unwrap();
    assert_eq!(row.bytes_done, body.len() as u64);
    assert_eq!(r.store.downloaded_tracks().unwrap(), vec![t.clone()]);
    let stem = CacheKey::new("fake", "d1", "140").stem();
    assert!(r.store.audio_cache_get(&stem).unwrap().pinned);
    // Pinned files survive a zero cache cap.
    r.store
        .set(flowy_store::CACHE_MAX_BYTES_KEY, &0u64)
        .unwrap();
    r.handle.send(AppCommand::EnforceCacheLimit);
    // Offline: server gone, the download plays from disk.
    stop.store(true, Ordering::SeqCst);
    let resolves = r.audio.calls_for("d1");
    r.play(&["d1"]);
    let c = r.sink.wait_for("cached d1", |c| {
        matches!(c, PlayerCommand::LoadCached { .. })
    });
    assert!(is_cached_load(&c, "d1"));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        r.audio.calls_for("d1"),
        resolves,
        "playback needs no resolve"
    );
    // Remove: unpinned and deleted (not in use: the fake sink opened nothing).
    r.handle.send(AppCommand::RemoveDownload(t.clone()));
    r.wait_event("removed", |e| {
        matches!(e, CoreEvent::DownloadRemoved { .. })
    });
    assert!(r.store.downloaded_tracks().unwrap().is_empty());
    assert!(r.media.audio_cache().complete_len(&stem).is_none());
}

#[test]
fn failed_download_retries_with_backoff_then_fails_and_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let media = MediaCache::open(dir.path().to_path_buf(), store.clone()).unwrap();
    let audio = FakeAudio::new();
    audio.fail("n", ErrorKind::Network);
    audio.fail("u", ErrorKind::Unavailable);
    let (tx, rx) = crossbeam_channel::unbounded();
    let dm = DownloadManager::start_with_backoff(
        store.clone(),
        media,
        audio.clone(),
        Arc::new(NoRewrite),
        None,
        tx,
        vec![Duration::from_millis(10); 3],
    );
    dm.download_collection(
        CollectionKind::Playlist,
        "PL",
        "Liste",
        &[track("n"), track("u")],
    );
    let end = Instant::now() + Duration::from_secs(10);
    let failed = |id: &str| {
        store
            .download_get("fake", id)
            .is_some_and(|r| r.state == DownloadState::Failed)
    };
    while !(failed("n") && failed("u")) {
        assert!(Instant::now() < end, "downloads did not fail");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Network errors are retried (1 + 3 attempts); an unavailable track is not.
    assert_eq!(audio.calls_for("n"), 4);
    assert_eq!(audio.calls_for("u"), 1);
    assert_eq!(
        store.download_get("fake", "u").unwrap().error.as_deref(),
        Some("Bu şarkı indirilemiyor")
    );
    let evs: Vec<CoreEvent> = rx.try_iter().collect();
    assert!(evs.iter().any(|e| matches!(e,
        CoreEvent::DownloadChanged(u) if u.track.id == "n" && u.state == DownloadState::Failed)));
    // Resume all retries the failed ones; "n" now resolves to a working stream.
    let body = vec![5u8; 3000];
    let (base, stop) = serve(body.clone(), Arc::new(AtomicBool::new(false)));
    audio.results.lock().unwrap().insert(
        "n".into(),
        Ok(vec![local_stream(&base, "n", body.len(), 128_000)]),
    );
    dm.resume(None);
    let end = Instant::now() + Duration::from_secs(10);
    while store
        .download_get("fake", "n")
        .is_none_or(|r| r.state != DownloadState::Done)
    {
        assert!(Instant::now() < end, "resume did not retry");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(store.downloaded_tracks().unwrap(), vec![track("n")]);
    stop.store(true, Ordering::SeqCst);
    dm.shutdown();
}
