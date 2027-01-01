//! Disk cache in the controller: cached replay without network, prefetch scheduling,
//! offline skipping and the download state machine.

mod common;

use std::sync::Arc;
use std::sync::Mutex;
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
use flowy_plugin_api::{
    AudioCodec, AudioStream, ErrorKind, Lyrics, LyricsProvider, ProviderResult, Track,
};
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
    rig_with_lyrics(Arc::new(FakeLyrics))
}

fn rig_with_lyrics(lyrics: Arc<dyn LyricsProvider>) -> Rig {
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
        lyrics,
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

struct RecordingLyrics(Arc<Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl LyricsProvider for RecordingLyrics {
    fn id(&self) -> &str {
        "fake"
    }

    async fn lyrics(&self, track: &Track) -> ProviderResult<Option<Lyrics>> {
        self.0.lock().unwrap().push(track.id.clone());
        Ok(None)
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
        let body = &mp4(body.to_vec());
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
                    seek_gen: 0,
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
fn a_private_session_leaves_no_cache_metadata_behind() {
    let r = rig();
    for id in ["open", "secret", "late"] {
        r.audio.results.lock().unwrap().insert(
            id.into(),
            Ok(vec![AudioStream {
                url: format!(
                    "https://rr1.googlevideo.com/videoplayback?expire=99999999999&itag=140&id={id}"
                ),
                ..stream("x", AudioCodec::Aac)
            }]),
        );
    }
    let count_is = |n: usize| {
        let end = Instant::now() + Duration::from_secs(5);
        while r.store.audio_cache_tracks_count() != n {
            assert!(Instant::now() < end, "metadata count never became {n}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    r.play(&["open"]);
    r.sink.wait_for(
        "load",
        |c| matches!(c, PlayerCommand::LoadCached { key, .. } if key.track_id == "open"),
    );
    // Nothing is remembered for a file that is not complete (an interrupted fill would leave
    // an orphan behind) ...
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(r.store.audio_cache_tracks_count(), 0);
    // ... the "Çevrimdışı hazır" list remembers what was cached in an ordinary session once
    // the file is complete ...
    r.cache_track("open", &vec![7u8; 4096]);
    count_is(1);
    r.handle.send(AppCommand::SetPrivateSession(true));
    r.play(&["secret"]);
    r.sink.wait_for(
        "load",
        |c| matches!(c, PlayerCommand::LoadCached { key, .. } if key.track_id == "secret"),
    );
    r.cache_track("secret", &vec![8u8; 4096]);
    std::thread::sleep(Duration::from_millis(100));
    // ... but a private session writes nothing about what it played ...
    assert_eq!(r.store.audio_cache_tracks_count(), 1);
    // ... nor does a request it started that is answered after it ended.
    r.audio.delay("late", Duration::from_millis(300));
    r.play(&["late"]);
    std::thread::sleep(Duration::from_millis(50));
    r.handle.send(AppCommand::SetPrivateSession(false));
    r.sink.wait_for(
        "load",
        |c| matches!(c, PlayerCommand::LoadCached { key, .. } if key.track_id == "late"),
    );
    r.cache_track("late", &vec![9u8; 4096]);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(r.store.audio_cache_tracks_count(), 1);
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
fn url_only_preload_mode_does_not_prefetch_audio() {
    let r = rig();
    r.handle
        .send(AppCommand::SetPreload(flowy_core::PreloadMode::UrlOnly));
    r.play(&["a", "b", "c"]);
    r.sink
        .wait_for("load a", |c| matches!(c, PlayerCommand::LoadCached { .. }));
    r.playing_until(8000);
    std::thread::sleep(Duration::from_millis(250));
    assert!(r.prefetches().is_empty());
    assert_eq!(r.audio.calls_for("b"), 0);
}

#[test]
fn offline_skips_uncached_tracks_to_the_next_cached_one() {
    let lyric_calls = Arc::new(Mutex::new(Vec::new()));
    let r = rig_with_lyrics(Arc::new(RecordingLyrics(lyric_calls.clone())));
    r.cache_track("z", &[3u8; 2000]);
    r.cache_track("w", &[4u8; 2000]);
    for id in ["x", "y"] {
        r.audio.fail(id, ErrorKind::Network);
    }
    r.play(&["x", "y", "z"]);
    let c = r.sink.wait_for("cached z", |c| {
        matches!(c, PlayerCommand::LoadCached { .. })
    });
    assert!(is_cached_load(&c, "z"), "{c:?}");
    // The UI learns about offline mode (dims tracks that are not downloaded).
    r.wait_event("offline state", |e| {
        matches!(e, CoreEvent::OfflineChanged(true))
    });
    r.wait_event(
        "offline toast",
        |e| matches!(e, CoreEvent::Toast(m) if m == OFFLINE_SKIP_MESSAGE),
    );
    // "y" was skipped without a network attempt.
    assert_eq!(r.audio.calls_for("y"), 0);

    r.handle.send(AppCommand::PlayTrack(track("w")));
    r.wait_event("offline track w", |e| {
        matches!(e, CoreEvent::NowPlaying(now) if now.track.as_ref().is_some_and(|t| t.id == "w"))
    });
    r.wait_event("offline track lyrics reset", |e| {
        matches!(e, CoreEvent::Lyrics(None))
    });
    r.wait_event("offline track lyrics result", |e| {
        matches!(e, CoreEvent::Lyrics(None))
    });
    assert_eq!(*lyric_calls.lock().unwrap(), ["x"]);
}

#[test]
fn offline_skipping_does_not_pick_a_local_file_that_already_failed() {
    let r = rig();
    let mut gone = track("gone");
    gone.provider = "local".into();
    r.audio.fail("gone", ErrorKind::NotFound);
    r.audio.fail("x", ErrorKind::Network);
    r.handle
        .send(AppCommand::SetRepeat(flowy_core::RepeatMode::All));
    r.handle.send(AppCommand::PlayContext {
        tracks: vec![gone, track("x")],
        start: 0,
        source: QueueSource::Search,
    });
    std::thread::sleep(Duration::from_millis(600));
    // The missing file was announced once as current (plus the final stop); the offline scan
    // did not hand it back again.
    let announced = r
        .events
        .try_iter()
        .filter(|e| {
            matches!(e, CoreEvent::NowPlaying(n) if n.track.as_ref().is_some_and(|t| t.id == "gone"))
        })
        .count();
    assert!(announced <= 2, "yerel dosya yeniden seçildi: {announced}");
    assert!(r.sink.loads().is_empty());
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
        matches!(c, PlayerCommand::PreloadCached { stream, key, .. }
            if key.track_id == "b" && stream.url.is_empty())
    });
    let stem = CacheKey::new("fake", "b", "140").stem();
    assert_eq!(r.store.audio_cache_get(&stem).unwrap().play_count, 1);
    assert_eq!(r.audio.calls_for("b"), 0);
}

// ---- downloads --------------------------------------------------------------------------

/// Range server; `gate` holds every response while set.
/// Gives a test body an MP4 `ftyp` header (cached files are checked for one).
fn mp4(mut body: Vec<u8>) -> Vec<u8> {
    body[4..8].copy_from_slice(b"ftyp");
    body
}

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
    let body: Vec<u8> = mp4((0..(CHUNK as usize * 3 + 99))
        .map(|i| (i % 251) as u8)
        .collect());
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

fn wait_row(r: &Rig, id: &str, st: DownloadState) {
    let end = Instant::now() + Duration::from_secs(10);
    while r.store.download_get("fake", id).map(|row| row.state) != Some(st) {
        assert!(Instant::now() < end, "timed out waiting for {id} {st:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn hold_requeues_running_downloads_and_keeps_user_pauses() {
    let r = rig();
    let body: Vec<u8> = mp4((0..(CHUNK as usize * 2 + 7))
        .map(|i| (i % 251) as u8)
        .collect());
    let gate = Arc::new(AtomicBool::new(true));
    let (base, stop) = serve(body.clone(), gate.clone());
    for id in ["h1", "h2"] {
        r.audio.results.lock().unwrap().insert(
            id.into(),
            Ok(vec![local_stream(&base, id, body.len(), 128_000)]),
        );
    }
    let (t1, t2) = (track("h1"), track("h2"));
    r.handle.send(AppCommand::DownloadTrack(t1.clone()));
    r.handle.send(AppCommand::DownloadTrack(t2.clone()));
    wait_row(&r, "h1", DownloadState::Downloading);
    wait_row(&r, "h2", DownloadState::Downloading);
    // The user pauses h2; then game mode holds everything while both requests hang.
    r.handle.send(AppCommand::PauseDownloads(Some(t2.clone())));
    r.handle.send(AppCommand::HoldDownloads(true));
    gate.store(false, Ordering::SeqCst);
    wait_row(&r, "h1", DownloadState::Queued);
    wait_row(&r, "h2", DownloadState::Paused);
    // Nothing starts while held.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        r.store.download_get("fake", "h1").unwrap().state,
        DownloadState::Queued
    );
    // Release: the held download continues, the user's pause stays.
    r.handle.send(AppCommand::HoldDownloads(false));
    wait_row(&r, "h1", DownloadState::Done);
    assert_eq!(
        r.store.download_get("fake", "h2").unwrap().state,
        DownloadState::Paused
    );
    stop.store(true, Ordering::SeqCst);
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
    let body = mp4(vec![5u8; 3000]);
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

#[test]
fn collections_take_only_valid_tracks_once_and_refuse_oversized_lists() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
    let media = MediaCache::open(dir.path().to_path_buf(), store.clone()).unwrap();
    let audio = FakeAudio::new();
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
    let with = |provider: &str, id: &str| {
        let mut t = track(id);
        t.provider = provider.into();
        t
    };
    // A foreign provider, blank/odd ids and a repeat are never queued.
    dm.download_collection(
        CollectionKind::Playlist,
        "PL",
        "Liste",
        &[
            track("ok"),
            track("ok"),
            with("spotify", "x1"),
            track(" "),
            track("a b"),
            track(""),
            with("local", "l1"),
        ],
    );
    assert!(store.download_collection_exists(CollectionKind::Playlist, "PL"));
    let (_, members) = store
        .download_collection_detail(CollectionKind::Playlist, "PL")
        .unwrap();
    assert_eq!(members.len(), 1);
    assert!(store.download_get("spotify", "x1").is_none());
    assert!(store.download_get("fake", " ").is_none());
    assert!(store.download_get("fake", "a b").is_none());
    // A single download of a foreign provider's track is refused with a toast.
    dm.download_track(&with("spotify", "x2"));
    assert!(store.download_get("spotify", "x2").is_none());
    // More tracks than the hard limit: refused as a whole with a toast, nothing recorded.
    let big: Vec<Track> = (0..flowy_store::Store::MAX_COLLECTION_TRACKS + 1)
        .map(|i| track(&format!("b{i}")))
        .collect();
    dm.download_collection(CollectionKind::Playlist, "BIG", "Büyük", &big);
    assert!(!store.download_collection_exists(CollectionKind::Playlist, "BIG"));
    assert!(store.download_get("fake", "b0").is_none());
    let toasts: Vec<String> = rx
        .try_iter()
        .filter_map(|e| match e {
            CoreEvent::Toast(m) => Some(m),
            _ => None,
        })
        .collect();
    assert!(toasts.iter().any(|m| m.contains("çok büyük")), "{toasts:?}");
    assert!(
        toasts.iter().any(|m| m.contains("indirilemiyor")),
        "{toasts:?}"
    );
    dm.shutdown();
}

// ---- safety and recovery ---

/// A complete cache file for `id` written straight to disk (no index row).
fn stray_file(dir: &std::path::Path, id: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(format!("{}.m4a", CacheKey::new("fake", id, "140").stem()));
    std::fs::write(&p, mp4(vec![1u8; 100])).unwrap();
    p
}

#[test]
fn fallback_in_memory_store_never_deletes_cache_files() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("audio-cache");
    let f = stray_file(&cache_dir, "kept");
    let _m = MediaCache::open(cache_dir, Store::open_in_memory().unwrap()).unwrap();
    assert!(
        f.exists(),
        "an empty fallback index must not wipe the cache"
    );
}

#[test]
fn reconcile_keeps_downloaded_files_and_skips_on_a_failed_query() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("audio-cache");
    let db = dir.path().join("flowy.db");
    let store = Store::open(&db).unwrap();
    // A download points at a file whose index row is missing: never deleted.
    let t = track("dl");
    store.download_enqueue(&t).unwrap();
    let stem = CacheKey::new("fake", "dl", "140").stem();
    store
        .audio_cache_register(&stem, "fake", "dl", "140", 100, None)
        .unwrap();
    store.download_finish("fake", "dl", &stem, 100).unwrap();
    store.audio_cache_remove(&stem).unwrap();
    let downloaded = stray_file(&cache_dir, "dl");
    let orphan = stray_file(&cache_dir, "orphan");
    drop(MediaCache::open(cache_dir.clone(), store.clone()).unwrap());
    assert!(downloaded.exists());
    assert!(!orphan.exists(), "a file nobody knows is still cleaned up");

    // The index cannot be read: nothing is deleted.
    let orphan = stray_file(&cache_dir, "orphan2");
    let raw = rusqlite::Connection::open(&db).unwrap();
    raw.execute_batch("ALTER TABLE audio_cache RENAME TO audio_cache_gone")
        .unwrap();
    drop(raw);
    drop(MediaCache::open(cache_dir, store).unwrap());
    assert!(orphan.exists());
    assert!(downloaded.exists());
}

#[test]
fn corrupt_cached_file_is_dropped_and_fetched_again() {
    let r = rig();
    r.cache_track("c", &[3u8; 2000]);
    let stem = CacheKey::new("fake", "c", "140").stem();
    // Same size, but no audio container header any more.
    let path = r.media.audio_cache().dir().join(format!("{stem}.m4a"));
    std::fs::write(&path, [0u8; 2000]).unwrap();
    r.play(&["c"]);
    r.sink.wait_for("network load of c", |c| {
        matches!(c, PlayerCommand::LoadCached { stream, key, .. }
            if key.track_id == "c" && !stream.url.is_empty())
    });
    assert_eq!(r.audio.calls_for("c"), 1);
    assert!(!path.exists());
}

#[test]
fn decoder_error_on_a_cached_file_refetches_instead_of_skipping() {
    let r = rig();
    r.cache_track("a", &[3u8; 2000]);
    r.play(&["a", "b"]);
    r.sink
        .wait_for("disk load of a", |c| is_cached_load(c, "a"));
    std::thread::sleep(Duration::from_millis(100));
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: "decode failed".into(),
        })
        .unwrap();
    // The file still checks valid: it stays, and the track plays from the network.
    r.sink
        .wait_for("network load of a", |c| network_load_avoiding(c, "a"));
    assert_eq!(r.audio.calls_for("a"), 1);
    assert_eq!(r.audio.calls_for("b"), 0, "the track was not skipped");
    let stem = CacheKey::new("fake", "a", "140").stem();
    assert!(r.media.audio_cache().complete_len(&stem).is_some());
}

#[test]
fn offline_state_is_remembered_so_later_uncached_tracks_skip_at_once() {
    let r = rig();
    r.cache_track("a", &[3u8; 2000]);
    r.cache_track("b", &[4u8; 2000]);
    r.audio.fail("x", ErrorKind::Network);
    r.play(&["x", "a", "y", "b"]);
    r.sink
        .wait_for("disk load of a", |c| is_cached_load(c, "a"));
    std::thread::sleep(Duration::from_millis(100));
    let t0 = Instant::now();
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink
        .wait_for("disk load of b", |c| is_cached_load(c, "b"));
    assert!(t0.elapsed() < Duration::from_secs(1));
    assert_eq!(r.audio.calls_for("y"), 0, "no resolve while known offline");
}

#[test]
fn lost_file_of_a_finished_download_queues_it_again() {
    let r = rig();
    r.cache_track("p", &[3u8; 2000]);
    let t = track("p");
    r.handle.send(AppCommand::DownloadTrack(t.clone()));
    r.wait_event("done", |e| {
        matches!(e, CoreEvent::DownloadChanged(u) if u.track.id == "p" && u.state == DownloadState::Done)
    });
    let stem = CacheKey::new("fake", "p", "140").stem();
    let path = r.media.audio_cache().dir().join(format!("{stem}.m4a"));
    std::fs::remove_file(&path).unwrap(); // lost
    assert!(r.media.lookup(&t).is_none());
    r.wait_event("queued again", |e| {
        matches!(e, CoreEvent::DownloadChanged(u) if u.track.id == "p" && u.state == DownloadState::Queued)
    });
    // The pinned row stays until a new file is in.
    assert!(r.store.audio_cache_get(&stem).is_some_and(|c| c.pinned));
}

#[test]
fn device_error_leaves_a_cached_file_alone() {
    let r = rig();
    r.cache_track("a", &[3u8; 2000]);
    r.play(&["a", "b"]);
    r.sink
        .wait_for("disk load of a", |c| is_cached_load(c, "a"));
    std::thread::sleep(Duration::from_millis(100));
    r.player
        .send(PlayerEvent::DeviceError {
            message: format!("{}: no output", flowy_audio::DEVICE_ERROR_PREFIX),
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let stem = CacheKey::new("fake", "a", "140").stem();
    assert!(r.media.audio_cache().complete_len(&stem).is_some());
    assert!(r.store.audio_cache_get(&stem).is_some());
    assert_eq!(r.audio.calls_for("a"), 0);
}

// ---- 2nd round: budget and offline signals ---

#[test]
fn partial_files_count_against_the_cap_and_idle_ones_are_bounded() {
    let r = rig();
    r.store
        .set(flowy_store::CACHE_MAX_BYTES_KEY, &5000u64)
        .unwrap();
    let cache = r.media.audio_cache();
    let start = |id: &str| {
        let e = cache.entry(&CacheKey::new("fake", id, "140"));
        e.init_total(2000).unwrap();
        CacheKey::new("fake", id, "140").stem()
    };
    start("p1");
    start("p2");
    let open = cache.entry(&CacheKey::new("fake", "p3", "140"));
    open.init_total(2000).unwrap();
    // 3 × 2000 reserved > 5000: an idle partial gave way at once; the open one stays.
    assert_eq!(r.store.audio_cache_usage().entries, 2);
    assert!(
        r.store
            .audio_cache_get(&CacheKey::new("fake", "p3", "140").stem())
            .is_some()
    );
    drop(open);

    r.store
        .set(flowy_store::CACHE_MAX_BYTES_KEY, &u64::MAX)
        .unwrap();
    for i in 0..12 {
        start(&format!("q{i}"));
    }
    let partials = r
        .store
        .audio_cache_all()
        .unwrap()
        .into_iter()
        .filter(|c| !c.complete)
        .count();
    // The cap is applied when a file starts, while that newest one is still open.
    assert_eq!(partials, flowy_core::MAX_IDLE_PARTIALS + 1);
}

#[test]
fn failed_background_resolve_of_the_next_track_marks_offline() {
    let r = rig();
    r.cache_track("a", &[3u8; 2000]);
    r.cache_track("b", &[4u8; 2000]);
    r.audio.fail("y", ErrorKind::Network);
    r.play(&["a", "y", "b"]);
    r.sink
        .wait_for("disk load of a", |c| is_cached_load(c, "a"));
    std::thread::sleep(Duration::from_millis(100));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 9000 })
        .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while r.audio.calls_for("y") == 0 {
        assert!(Instant::now() < end, "no preload resolve");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(100));
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink
        .wait_for("disk load of b", |c| is_cached_load(c, "b"));
    assert_eq!(r.audio.calls_for("y"), 1, "y was not resolved again");
}

#[test]
fn one_timeout_does_not_mark_offline() {
    let r = rig();
    r.cache_track("a", &[3u8; 2000]);
    r.audio.fail("x", ErrorKind::Timeout);
    r.play(&["x", "a", "y"]);
    r.sink
        .wait_for("disk load of a", |c| is_cached_load(c, "a"));
    std::thread::sleep(Duration::from_millis(100));
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    r.sink.wait_for("network load of y", |c| {
        matches!(c, PlayerCommand::LoadCached { stream, key, .. }
            if key.track_id == "y" && !stream.url.is_empty())
    });
}

#[test]
fn unclear_failures_of_one_track_or_after_a_real_answer_do_not_mark_offline() {
    let r = rig();
    r.cache_track("a", &[3u8; 2000]);
    r.cache_track("b", &[4u8; 2000]);
    r.cache_track("c", &[5u8; 2000]);
    // "y" times out twice (prefetch-like preload and its load): one track counts once.
    r.audio.fail("y", ErrorKind::Timeout);
    r.play(&["a", "y", "b", "z", "c"]);
    r.sink
        .wait_for("disk load of a", |c| is_cached_load(c, "a"));
    std::thread::sleep(Duration::from_millis(100));
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 9000 })
        .unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while r.audio.calls_for("y") == 0 {
        assert!(Instant::now() < end, "no preload resolve");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(100));
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    // Not known offline: y is tried (and fails), then b plays from disk.
    r.sink
        .wait_for("disk load of b", |c| is_cached_load(c, "b"));
    assert_eq!(r.audio.calls_for("y"), 2);
    std::thread::sleep(Duration::from_millis(100));
    r.player.send(PlayerEvent::TrackEnded).unwrap();
    // Still online: z is resolved, not skipped to c.
    r.sink.wait_for("network load of z", |c| {
        matches!(c, PlayerCommand::LoadCached { stream, key, .. }
            if key.track_id == "z" && !stream.url.is_empty())
    });
}

/// Holds `path` open with no sharing: every other open fails (an injected I/O error).
#[cfg(windows)]
fn lock_file(path: &std::path::Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

#[cfg(windows)]
#[test]
fn unreadable_downloaded_file_is_skipped_never_dropped_or_requeued() {
    let r = rig();
    r.cache_track("p", &[3u8; 2000]);
    let t = track("p");
    r.handle.send(AppCommand::DownloadTrack(t.clone()));
    r.wait_event("done", |e| {
        matches!(e, CoreEvent::DownloadChanged(u) if u.track.id == "p" && u.state == DownloadState::Done)
    });
    let stem = CacheKey::new("fake", "p", "140").stem();
    let path = r.media.audio_cache().dir().join(format!("{stem}.m4a"));
    let lock = lock_file(&path);
    assert!(r.media.lookup(&t).is_none(), "skipped this time");
    std::thread::sleep(Duration::from_millis(200));
    drop(lock);
    assert!(path.exists());
    let row = r.store.audio_cache_get(&stem).unwrap();
    assert!(row.pinned && row.complete);
    assert_eq!(
        r.store.download_get("fake", "p").unwrap().state,
        DownloadState::Done
    );
    assert!(r.media.lookup(&t).is_some(), "readable again: used again");
}

#[cfg(windows)]
#[test]
fn playback_error_on_an_unreadable_file_keeps_it_and_plays_from_network() {
    let r = rig();
    r.cache_track("a", &[3u8; 2000]);
    r.play(&["a"]);
    r.sink
        .wait_for("disk load of a", |c| is_cached_load(c, "a"));
    std::thread::sleep(Duration::from_millis(100));
    let stem = CacheKey::new("fake", "a", "140").stem();
    let path = r.media.audio_cache().dir().join(format!("{stem}.m4a"));
    let lock = lock_file(&path);
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: "read failed".into(),
        })
        .unwrap();
    // Played from the network; the unreadable file is not used this session.
    let st = stem.clone();
    r.sink.wait_for("network load of a", move |c| match c {
        PlayerCommand::Load { stream, .. } => stream.url.contains("/a."),
        PlayerCommand::LoadCached { stream, key, .. } => {
            stream.url.contains("/a.") && key.stem() != st
        }
        _ => false,
    });
    drop(lock);
    assert!(path.exists());
    assert!(r.store.audio_cache_get(&stem).is_some());
}

// ---- 5th round: playback failures never delete good or pinned files ---

/// A network load of `id` that does not use its (skipped) 140-format cache file.
fn network_load_avoiding(c: &PlayerCommand, id: &str) -> bool {
    let skipped = CacheKey::new("fake", id, "140").stem();
    let url = format!("/{id}.");
    match c {
        PlayerCommand::Load { stream, .. } => stream.url.contains(&url),
        PlayerCommand::LoadCached { stream, key, .. } => {
            stream.url.contains(&url) && key.stem() != skipped
        }
        _ => false,
    }
}

fn cached_path(r: &Rig, id: &str) -> std::path::PathBuf {
    let stem = CacheKey::new("fake", id, "140").stem();
    r.media.audio_cache().dir().join(format!("{stem}.m4a"))
}

#[test]
fn io_error_during_playback_keeps_the_file() {
    let r = rig();
    r.cache_track("a", &[3u8; 2000]);
    r.play(&["a"]);
    r.sink
        .wait_for("disk load of a", |c| is_cached_load(c, "a"));
    std::thread::sleep(Duration::from_millis(100));
    // Even if the file is unreadable only for a moment (it checks fine again now).
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: format!(
                "{} read failed (at 5000 ms)",
                flowy_audio::decoder::IO_ERROR_PREFIX
            ),
        })
        .unwrap();
    r.sink
        .wait_for("network load of a", |c| network_load_avoiding(c, "a"));
    assert!(cached_path(&r, "a").exists());
    let stem = CacheKey::new("fake", "a", "140").stem();
    assert!(r.store.audio_cache_get(&stem).is_some());
}

#[test]
fn decode_error_drops_an_unpinned_file_only_when_it_checks_corrupt() {
    let r = rig();
    r.cache_track("a", &[3u8; 2000]);
    r.play(&["a"]);
    r.sink
        .wait_for("disk load of a", |c| is_cached_load(c, "a"));
    std::thread::sleep(Duration::from_millis(100));
    std::fs::write(cached_path(&r, "a"), [0u8; 2000]).unwrap(); // corrupted meanwhile
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: "decode failed".into(),
        })
        .unwrap();
    r.sink.wait_for("network load of a", |c| {
        matches!(c, PlayerCommand::LoadCached { stream, key, .. }
            if key.track_id == "a" && !stream.url.is_empty())
    });
    assert!(!cached_path(&r, "a").exists());
}

#[test]
fn pinned_file_with_a_decode_error_is_kept_until_a_checked_copy_replaces_it() {
    let r = rig();
    r.cache_track("p", &[3u8; 2000]);
    let t = track("p");
    r.handle.send(AppCommand::DownloadTrack(t.clone()));
    wait_state(&r, "p", DownloadState::Done);
    let old = std::fs::read(cached_path(&r, "p")).unwrap();

    let fresh = mp4(vec![7u8; 3000]);
    let gate = Arc::new(AtomicBool::new(true));
    let (base, stop) = serve(fresh.clone(), gate.clone());
    r.audio.results.lock().unwrap().insert(
        "p".into(),
        Ok(vec![local_stream(&base, "p", fresh.len(), 128_000)]),
    );
    r.play(&["p"]);
    r.sink
        .wait_for("disk load of p", |c| is_cached_load(c, "p"));
    std::thread::sleep(Duration::from_millis(100));
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: "decode failed".into(),
        })
        .unwrap();
    // Played from the network meanwhile; the repair download waits at the gate.
    r.sink.wait_for(
        "network load of p",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.contains("/p.")),
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        std::fs::read(cached_path(&r, "p")).unwrap(),
        old,
        "original kept"
    );
    assert_eq!(
        r.store.download_get("fake", "p").unwrap().state,
        DownloadState::Done
    );

    while r.events.try_recv().is_ok() {}
    gate.store(false, Ordering::SeqCst);
    // The repair is complete (index size, temp row, session block) on its Done event.
    r.wait_event("repair finished", |e| {
        matches!(e, CoreEvent::DownloadChanged(u) if u.track.id == "p" && u.state == DownloadState::Done)
    });
    let end = Instant::now() + Duration::from_secs(10);
    while std::fs::read(cached_path(&r, "p")).ok().as_deref() != Some(&fresh[..]) {
        assert!(
            Instant::now() < end,
            "the checked copy never replaced the file"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let stem = CacheKey::new("fake", "p", "140").stem();
    let row = r.store.audio_cache_get(&stem).unwrap();
    assert!(row.pinned && row.complete);
    assert_eq!(row.bytes, fresh.len() as u64);
    // The repair copy left no row or file behind.
    let rows = r.store.audio_cache_all().unwrap();
    assert_eq!(rows.iter().filter(|c| c.track_id == "p").count(), 1);
    assert!(
        r.media.lookup(&t).is_some(),
        "the replaced file plays from disk again"
    );
    stop.store(true, Ordering::SeqCst);
}

#[test]
fn a_repair_in_flight_is_held_and_restarts_on_release() {
    let r = rig();
    r.cache_track("p", &[3u8; 2000]);
    let t = track("p");
    r.handle.send(AppCommand::DownloadTrack(t.clone()));
    wait_state(&r, "p", DownloadState::Done);
    let old = std::fs::read(cached_path(&r, "p")).unwrap();

    let fresh = mp4(vec![7u8; 5 * CHUNK as usize / 2]);
    let gate = Arc::new(AtomicBool::new(true));
    let (base, stop) = serve(fresh.clone(), gate.clone());
    r.audio.results.lock().unwrap().insert(
        "p".into(),
        Ok(vec![local_stream(&base, "p", fresh.len(), 128_000)]),
    );
    r.play(&["p"]);
    r.sink
        .wait_for("disk load of p", |c| is_cached_load(c, "p"));
    std::thread::sleep(Duration::from_millis(100));
    r.player
        .send(PlayerEvent::Error {
            id: r.sink.last_load_id(),
            message: "decode failed".into(),
        })
        .unwrap();
    // Played from the network meanwhile; the repair download waits at the gate.
    r.sink.wait_for(
        "network load of p",
        |c| matches!(c, PlayerCommand::Load { stream, .. } if stream.url.contains("/p.")),
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        std::fs::read(cached_path(&r, "p")).unwrap(),
        old,
        "original kept"
    );
    assert_eq!(
        r.store.download_get("fake", "p").unwrap().state,
        DownloadState::Done
    );

    // Game mode holds downloads while the repair request hangs: the copy is dropped before
    // it completes (a later chunk sees the stop) and the old file stays untouched.
    r.handle.send(AppCommand::HoldDownloads(true));
    std::thread::sleep(Duration::from_millis(100));
    gate.store(false, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        std::fs::read(cached_path(&r, "p")).unwrap(),
        old,
        "a held repair must not replace the file"
    );
    // Release: the repair starts over and the checked copy replaces the file.
    r.handle.send(AppCommand::HoldDownloads(false));
    let end = Instant::now() + Duration::from_secs(15);
    while std::fs::read(cached_path(&r, "p")).ok().as_deref() != Some(&fresh[..]) {
        assert!(
            Instant::now() < end,
            "the held repair never restarted after the release"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    stop.store(true, Ordering::SeqCst);
}

#[test]
fn removing_a_collection_whose_tracks_all_stay_still_reports_the_change() {
    let r = rig();
    let tracks = vec![track("s1"), track("s2")];
    r.handle.send(AppCommand::DownloadCollection {
        kind: CollectionKind::Playlist,
        id: "A".into(),
        title: "A".into(),
        tracks: tracks.clone(),
    });
    r.handle.send(AppCommand::DownloadCollection {
        kind: CollectionKind::Album,
        id: "B".into(),
        title: "B".into(),
        tracks,
    });
    // Both announced; then A goes while B keeps every track.
    r.wait_event("B added", |e| {
        matches!(e, CoreEvent::DownloadCollectionsChanged)
    });
    r.wait_event("A added", |e| {
        matches!(e, CoreEvent::DownloadCollectionsChanged)
    });
    r.handle.send(AppCommand::RemoveCollectionDownload {
        kind: CollectionKind::Playlist,
        id: "A".into(),
    });
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match r.events.recv_timeout(left) {
            Ok(CoreEvent::DownloadRemoved { .. }) => panic!("a shared track was removed"),
            Ok(CoreEvent::DownloadCollectionsChanged) => break,
            Ok(_) => {}
            Err(_) => panic!("collection change was not reported"),
        }
    }
    assert!(
        !r.store
            .download_collection_exists(CollectionKind::Playlist, "A")
    );
    assert!(
        r.store
            .download_collection_exists(CollectionKind::Album, "B")
    );
}

#[test]
fn removing_an_unfinished_download_keeps_the_complete_stream_cache_copy() {
    let r = rig();
    let t = track("pc");
    // The track was listened to in full earlier (ordinary cache, format 140)...
    r.cache_track("pc", &[2u8; 2000]);
    // ...then a download in another format was started and paused: partial file, no `stem`.
    r.store.download_enqueue(&t).unwrap();
    r.store
        .download_set_state("fake", "pc", DownloadState::Paused, None)
        .unwrap();
    let e = r
        .media
        .audio_cache()
        .entry(&CacheKey::new("fake", "pc", "251"));
    e.init_total(CHUNK * 3).unwrap();
    e.write_chunk(0, &vec![1u8; CHUNK as usize]).unwrap();
    drop(e);
    let formats = |r: &Rig| -> Vec<String> {
        r.store
            .audio_cache_all()
            .unwrap()
            .into_iter()
            .filter(|c| c.track_id == "pc")
            .map(|c| c.format)
            .collect()
    };
    assert_eq!(formats(&r).len(), 2);
    r.handle.send(AppCommand::RemoveDownload(t));
    r.wait_event("removed", |e| {
        matches!(e, CoreEvent::DownloadRemoved { .. })
    });
    assert_eq!(formats(&r), ["140"], "only the partial copy goes");
}

#[test]
fn removing_a_paused_download_deletes_its_partial_file() {
    let r = rig();
    let t = track("pp");
    // A started download that was paused: a row, a partial cache file, no `stem`.
    r.store.download_enqueue(&t).unwrap();
    r.store
        .download_set_state("fake", "pp", DownloadState::Paused, None)
        .unwrap();
    let e = r
        .media
        .audio_cache()
        .entry(&CacheKey::new("fake", "pp", "140"));
    e.init_total(CHUNK * 3).unwrap();
    e.write_chunk(0, &vec![1u8; CHUNK as usize]).unwrap();
    assert!(!e.is_complete());
    drop(e);
    let partial = |r: &Rig| {
        r.store
            .audio_cache_all()
            .unwrap()
            .into_iter()
            .any(|c| c.track_id == "pp")
    };
    assert!(partial(&r), "the partial file is indexed");
    r.handle.send(AppCommand::RemoveDownload(t));
    r.wait_event("removed", |e| {
        matches!(e, CoreEvent::DownloadRemoved { .. })
    });
    assert!(!partial(&r), "the partial file is gone with the download");
}

#[test]
fn chords_are_analysed_from_the_complete_cache_file_only() {
    use flowy_core::ChordsState;
    let r = rig();
    let wait = |want_ready: bool| loop {
        match r
            .events
            .recv_timeout(Duration::from_secs(10))
            .expect("akor olayı")
        {
            CoreEvent::Chords {
                state: ChordsState::Ready(a),
                ..
            } if want_ready => return Some(a),
            CoreEvent::Chords {
                state: ChordsState::NeedsCache,
                ..
            } if !want_ready => return None,
            _ => {}
        }
    };
    // Önbellekte yok: indirme yok, yalnız bildirim.
    r.handle.send(AppCommand::AnalyzeChords(Some(track("ch"))));
    assert!(wait(false).is_none());
    assert!(r.audio.calls_for("ch") == 0, "akor için akış çözülmemeli");
    // Tam dosya önbelleğe girince çözümlenir ve depoya yazılır.
    let body = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../flowy-audio/tests/fixtures/tone_44k.m4a"),
    )
    .unwrap();
    let e = r
        .media
        .audio_cache()
        .entry(&CacheKey::new("fake", "ch", "140"));
    e.init_total(body.len() as u64).unwrap();
    for (idx, c) in body.chunks(CHUNK as usize).enumerate() {
        e.write_chunk(idx as u64, c).unwrap();
    }
    assert!(e.is_complete());
    r.handle.send(AppCommand::AnalyzeChords(Some(track("ch"))));
    let a = wait(true).expect("çözümleme");
    assert!(a.duration_ms > 1000 && !a.segments.is_empty());
    assert!(
        r.store
            .chords_get("fake", "ch", flowy_chords::ANALYSIS_VERSION)
            .is_some()
    );
}

#[test]
fn chords_start_by_themselves_when_the_cache_file_completes() {
    use flowy_core::ChordsState;
    let r = rig();
    r.handle
        .send(AppCommand::AnalyzeChords(Some(track("auto"))));
    loop {
        if let CoreEvent::Chords {
            state: ChordsState::NeedsCache,
            ..
        } = r
            .events
            .recv_timeout(Duration::from_secs(10))
            .expect("olay")
        {
            break;
        }
    }
    // Komut yok: dosya tamamlanınca analiz kendiliğinden başlar.
    let body = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../flowy-audio/tests/fixtures/tone_44k.m4a"),
    )
    .unwrap();
    let e = r
        .media
        .audio_cache()
        .entry(&CacheKey::new("fake", "auto", "140"));
    e.init_total(body.len() as u64).unwrap();
    for (idx, c) in body.chunks(CHUNK as usize).enumerate() {
        e.write_chunk(idx as u64, c).unwrap();
    }
    loop {
        if let CoreEvent::Chords {
            state: ChordsState::Ready(a),
            ..
        } = r
            .events
            .recv_timeout(Duration::from_secs(10))
            .expect("Ready bekleniyordu")
        {
            assert!(!a.segments.is_empty());
            break;
        }
    }
}

impl Rig {
    /// The `FillCache` / `StopFillCache` commands so far: the track id, or "" for a stop.
    fn fills(&self) -> Vec<String> {
        self.sink
            .snapshot()
            .into_iter()
            .filter_map(|c| match c {
                PlayerCommand::FillCache { stream, key } => {
                    assert!(!stream.url.is_empty());
                    Some(key.track_id)
                }
                PlayerCommand::StopFillCache => Some(String::new()),
                _ => None,
            })
            .collect()
    }

    /// Asks for the waveform of `id` the way the lyrics card does.
    fn want_wave(&self, id: &str) {
        self.handle.send(AppCommand::ComputePeaks(Some(track(id))));
        self.handle.send(AppCommand::FinishPeaksFile(true));
    }

    /// Everything sent so far has been handled.
    fn settle(&self) {
        std::thread::sleep(Duration::from_millis(300));
    }

    fn streams(&self, id: &str) {
        self.sink.wait_for(
            "load",
            |c| matches!(c, PlayerCommand::LoadCached { key, .. } if key.track_id == id),
        );
    }
}

#[test]
fn a_waveform_the_user_waits_for_finishes_the_playing_file() {
    let r = rig();
    r.play(&["a", "b"]);
    r.streams("a");
    let e = r
        .media
        .audio_cache()
        .entry(&CacheKey::new("fake", "a", "140"));
    let body = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../flowy-audio/tests/fixtures/tone_44k.m4a"),
    )
    .unwrap();
    e.init_total(body.len() as u64).unwrap();
    // The mini player and the player bar only wait, as before.
    r.handle.send(AppCommand::ComputePeaks(Some(track("a"))));
    r.settle();
    assert!(r.fills().is_empty());
    // The card does not: the same cache file is completed, asked for once.
    r.want_wave("a");
    r.settle();
    r.playing_until(3000);
    r.settle();
    assert_eq!(r.fills(), vec!["a"]);
    for (idx, c) in body.chunks(CHUNK as usize).enumerate() {
        e.write_chunk(idx as u64, c).unwrap();
    }
    r.wait_event(
        "Peaks",
        |e| matches!(e, CoreEvent::Peaks { key, peaks } if key == "fake:a" && !peaks.is_empty()),
    );
    // Known now: asking again fetches nothing.
    r.want_wave("a");
    r.settle();
    assert_eq!(r.fills(), vec!["a", ""]);
}

#[test]
fn finishing_the_file_ends_with_the_card_or_the_track() {
    let r = rig();
    r.play(&["a", "b"]);
    r.streams("a");
    // Another track than the playing one is never fetched.
    r.want_wave("b");
    r.settle();
    assert!(r.fills().is_empty());
    r.want_wave("a");
    r.settle();
    r.handle.send(AppCommand::FinishPeaksFile(false));
    r.settle();
    r.playing_until(3000);
    r.settle();
    assert_eq!(r.fills(), vec!["a", ""]);
    r.want_wave("a");
    r.settle();
    r.handle.send(AppCommand::Next);
    r.streams("b");
    r.settle();
    assert_eq!(r.fills(), vec!["a", "", "a", ""]);
}

#[test]
fn a_fill_that_gave_up_is_not_repeated_at_once_but_a_new_card_tries_again() {
    let r = rig();
    r.play(&["a"]);
    r.streams("a");
    r.want_wave("a");
    r.settle();
    let url = r
        .sink
        .snapshot()
        .into_iter()
        .find_map(|c| match c {
            PlayerCommand::FillCache { stream, .. } => Some(stream.url),
            _ => None,
        })
        .expect("FillCache");
    r.player.send(PlayerEvent::FillCacheFailed { url }).unwrap();
    r.playing_until(3000);
    r.settle();
    assert_eq!(r.fills(), vec!["a"]);
    r.handle.send(AppCommand::FinishPeaksFile(false));
    r.want_wave("a");
    r.settle();
    assert_eq!(r.fills(), vec!["a", "a"]);
}

#[test]
fn nothing_is_fetched_for_the_waveform_with_the_audio_cache_off() {
    let r = rig();
    r.play(&["a"]);
    r.streams("a");
    // Turned off while the song plays.
    r.store.set("cache.max_bytes", &0u64).unwrap();
    r.want_wave("a");
    r.settle();
    assert!(r.fills().is_empty());
}

#[test]
fn nothing_is_fetched_for_the_waveform_while_offline() {
    let r = rig();
    r.audio.fail("b", ErrorKind::Network);
    r.play(&["a", "b"]);
    r.streams("a");
    r.settle();
    r.player
        .send(PlayerEvent::NearEnd { remaining_ms: 9000 })
        .unwrap();
    r.wait_event("offline", |e| matches!(e, CoreEvent::OfflineChanged(true)));
    r.want_wave("a");
    r.settle();
    assert!(r.fills().is_empty());
}

struct CountingLyrics(Arc<Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl LyricsProvider for CountingLyrics {
    fn id(&self) -> &str {
        "fake"
    }

    async fn lyrics(&self, track: &Track) -> ProviderResult<Option<Lyrics>> {
        self.0.lock().unwrap().push(track.id.clone());
        Ok(Some(Lyrics::Plain(format!("söz {}", track.id))))
    }
}

#[test]
fn lyrics_are_cached_on_disk_and_used_before_the_network() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let r = rig_with_lyrics(Arc::new(CountingLyrics(calls.clone())));
    r.play(&["a"]);
    r.wait_event(
        "first lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(Lyrics::Plain(p))) if p == "söz a"),
    );
    assert_eq!(*calls.lock().unwrap(), ["a"]);
    // The result reached the disk cache.
    assert_eq!(
        flowy_core::lyrics_cache::load(&r.store, &track("a")),
        Some(Some(Lyrics::Plain("söz a".into())))
    );
    // Playing it again is answered from the cache: the provider is not asked twice.
    r.handle.send(AppCommand::PlayTrack(track("b")));
    r.wait_event(
        "second track lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(Lyrics::Plain(p))) if p == "söz b"),
    );
    r.handle.send(AppCommand::PlayTrack(track("a")));
    r.wait_event(
        "cached lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(Lyrics::Plain(p))) if p == "söz a"),
    );
    assert_eq!(*calls.lock().unwrap(), ["a", "b"]);
}

/// Reports "no lyrics" but says it could not ask every source.
struct InconclusiveLyrics;

#[async_trait::async_trait]
impl LyricsProvider for InconclusiveLyrics {
    fn id(&self) -> &str {
        "fake"
    }

    async fn lyrics(&self, _: &Track) -> ProviderResult<Option<Lyrics>> {
        Ok(None)
    }

    async fn lyrics_checked(&self, _: &Track) -> ProviderResult<(Option<Lyrics>, bool)> {
        Ok((None, false))
    }
}

#[test]
fn a_none_after_a_partly_failed_lookup_is_not_cached() {
    let r = rig_with_lyrics(Arc::new(InconclusiveLyrics));
    r.play(&["a"]);
    r.wait_event("empty lyrics", |e| matches!(e, CoreEvent::Lyrics(None)));
    assert_eq!(
        flowy_core::lyrics_cache::load(&r.store, &track("a")),
        None,
        "inconclusive none must not be remembered for days"
    );
}

#[test]
fn offline_playback_uses_cached_lyrics() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let r = rig_with_lyrics(Arc::new(CountingLyrics(calls.clone())));
    r.cache_track("z", &[3u8; 2000]);
    r.cache_track("w", &[4u8; 2000]);
    flowy_core::lyrics_cache::save(
        &r.store,
        &track("w"),
        Some(&Lyrics::Plain("kayıtlı".into())),
    );
    for id in ["x", "y"] {
        r.audio.fail(id, ErrorKind::Network);
    }
    r.play(&["x", "y", "z"]);
    r.wait_event("offline state", |e| {
        matches!(e, CoreEvent::OfflineChanged(true))
    });
    r.handle.send(AppCommand::PlayTrack(track("w")));
    r.wait_event(
        "offline cached lyrics",
        |e| matches!(e, CoreEvent::Lyrics(Some(Lyrics::Plain(p))) if p == "kayıtlı"),
    );
    assert!(!calls.lock().unwrap().contains(&"w".to_string()));
}

#[test]
fn track_details_report_cache_and_stream_facts_without_the_network() {
    let r = rig();
    r.cache_track("a", &[1u8; 2000]);
    r.play(&["a"]);
    r.wait_event("stream info", |e| matches!(e, CoreEvent::StreamInfo(_)));
    let (tx, rx) = crossbeam_channel::bounded(1);
    r.handle.send(AppCommand::TrackDetails {
        track: track("a"),
        reply: tx,
    });
    let d = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(d.key, "fake:a");
    let stream = d.stream.expect("stream of this session");
    assert!(stream.from_cache, "played from the complete cache file");
    let cache = d.cache.expect("cache row");
    assert!(cache.bytes >= 2000);
    assert!(!cache.pinned);
    assert_eq!(d.alternative, None);
    assert_eq!(d.import, None);
    // A track never loaded in this session has no stream facts.
    let (tx, rx) = crossbeam_channel::bounded(1);
    r.handle.send(AppCommand::TrackDetails {
        track: track("zzz"),
        reply: tx,
    });
    let other = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(other.stream.is_none() && other.cache.is_none());
}

#[test]
fn beats_are_measured_from_the_cached_file_only_while_wanted() {
    let r = rig();
    r.play(&["a"]);
    r.streams("a");
    let body = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../flowy-audio/tests/fixtures/tone_44k.m4a"),
    )
    .unwrap();
    let e = r
        .media
        .audio_cache()
        .entry(&CacheKey::new("fake", "a", "140"));
    e.init_total(body.len() as u64).unwrap();
    for (idx, c) in body.chunks(CHUNK as usize).enumerate() {
        e.write_chunk(idx as u64, c).unwrap();
    }
    // Off, without a crossfade, and asked to be quiet: nothing is measured.
    r.handle.send(AppCommand::SetBeatMatch(true));
    r.handle.send(AppCommand::SetBeatQuiet(true));
    r.handle.send(AppCommand::SetCrossfadeMs(4000));
    r.settle();
    assert_eq!(r.store.beats_get("fake", "a", 1), None);
    r.handle.send(AppCommand::SetBeatQuiet(false));
    let end = Instant::now() + Duration::from_secs(10);
    while r.store.beats_get("fake", "a", 1).is_none() {
        assert!(Instant::now() < end, "not measured");
        std::thread::sleep(Duration::from_millis(20));
    }
    // A steady tone has no pulse, and that is stored too.
    assert_eq!(
        r.store.beats_get("fake", "a", 1),
        Some(flowy_store::StoredBeats::default())
    );
}
