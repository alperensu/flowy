#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use flowy_audio::PlayerCommand;
use flowy_core::AudioSink;
use flowy_plugin_api::*;

pub fn track(id: &str) -> Track {
    track_by(id, "Artist")
}

pub fn track_by(id: &str, artist: &str) -> Track {
    Track {
        provider: "fake".into(),
        id: id.into(),
        title: format!("Title {id}"),
        artists: vec![ArtistRef {
            id: None,
            name: artist.into(),
        }],
        album: None,
        duration_ms: Some(100_000),
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

pub fn stream(url: &str, codec: AudioCodec) -> AudioStream {
    AudioStream {
        url: url.into(),
        codec,
        bitrate: 128_000,
        content_length: None,
        expires_at: None,
        loudness_db: None,
        headers: vec![],
    }
}

#[derive(Default)]
pub struct RecordingSink {
    pub cmds: Mutex<Vec<PlayerCommand>>,
    /// Emulates the engine: answers every `Load` with `LoadStarted` (before recording it,
    /// so the ack is already queued when a test sees the Load), and the end-of-track mode
    /// (`SetStopAfterCurrent(true)`) and `ClearPreload` with `PreloadDropped` (echoing the
    /// slot's preload id; `ClearPreload` only when the slot was full) unless `crossfading` is
    /// set.
    pub ack: Mutex<Option<crossbeam_channel::Sender<flowy_audio::PlayerEvent>>>,
    /// Emulated engine state: the next track is crossfading in (it is kept).
    pub crossfading: std::sync::atomic::AtomicBool,
    /// Emulated engine state: id of the last `Preload` (0: slot empty).
    pub next_id: std::sync::atomic::AtomicU64,
}

impl AudioSink for RecordingSink {
    fn send(&self, cmd: PlayerCommand) {
        use std::sync::atomic::Ordering::Relaxed;
        match &cmd {
            PlayerCommand::Preload { id, .. } | PlayerCommand::PreloadCached { id, .. } => {
                self.next_id.store(*id, Relaxed)
            }
            PlayerCommand::Load { .. } | PlayerCommand::LoadCached { .. } | PlayerCommand::Stop => {
                self.next_id.store(0, Relaxed)
            }
            _ => {}
        }
        if let Some(tx) = self.ack.lock().unwrap().as_ref() {
            match cmd {
                PlayerCommand::Load { id, .. } | PlayerCommand::LoadCached { id, .. } => {
                    let _ = tx.send(flowy_audio::PlayerEvent::LoadStarted { id });
                }
                PlayerCommand::SetStopAfterCurrent(true) if !self.crossfading.load(Relaxed) => {
                    let id = self.next_id.swap(0, Relaxed);
                    let _ = tx.send(flowy_audio::PlayerEvent::PreloadDropped { id });
                }
                // The engine reports a dropped slot-0 preload (never a crossfading one).
                PlayerCommand::ClearPreload if !self.crossfading.load(Relaxed) => {
                    let id = self.next_id.swap(0, Relaxed);
                    if id != 0 {
                        let _ = tx.send(flowy_audio::PlayerEvent::PreloadDropped { id });
                    }
                }
                _ => {}
            }
        }
        self.cmds.lock().unwrap().push(cmd);
    }
}

impl RecordingSink {
    pub fn set_auto_ack(&self, on: Option<crossbeam_channel::Sender<flowy_audio::PlayerEvent>>) {
        *self.ack.lock().unwrap() = on;
    }

    pub fn snapshot(&self) -> Vec<PlayerCommand> {
        self.cmds.lock().unwrap().clone()
    }

    /// Generation id of the `n`th `Load`/`LoadCached` sent so far.
    pub fn load_id(&self, n: usize) -> u64 {
        self.load_ids()[n]
    }

    /// Generation ids of every load sent so far, in order.
    pub fn load_ids(&self) -> Vec<u64> {
        self.snapshot()
            .into_iter()
            .filter_map(|c| match c {
                PlayerCommand::Load { id, .. } | PlayerCommand::LoadCached { id, .. } => Some(id),
                _ => None,
            })
            .collect()
    }

    /// Generation id of the most recent load (the current stream, once acknowledged).
    pub fn last_load_id(&self) -> u64 {
        *self.load_ids().last().expect("a load was sent")
    }

    /// Stream URLs of all `Load` commands so far.
    pub fn loads(&self) -> Vec<String> {
        self.snapshot()
            .into_iter()
            .filter_map(|c| match c {
                PlayerCommand::Load { stream, .. } => Some(stream.url),
                _ => None,
            })
            .collect()
    }

    /// Polls (real time) until some command satisfies `pred`.
    pub fn wait_for(&self, what: &str, pred: impl Fn(&PlayerCommand) -> bool) -> PlayerCommand {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(c) = self.snapshot().into_iter().find(|c| pred(c)) {
                return c;
            }
            assert!(
                Instant::now() < end,
                "timed out waiting for {what}: {:?}",
                self.snapshot()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

pub struct FakeAudio {
    pub results: Mutex<HashMap<String, ProviderResult<Vec<AudioStream>>>>,
    pub calls: Mutex<Vec<String>>,
    pub delays: Mutex<HashMap<String, Duration>>,
    /// Track ids whose resolve panics (like rustypipe's offline `unwrap`).
    pub panics: Mutex<Vec<String>>,
    /// Stream URLs the provider no longer vouches for.
    pub unusable: Mutex<Vec<String>>,
}

impl FakeAudio {
    /// Every track resolves to one AAC stream `https://fake/<id>.m4a` unless overridden.
    pub fn new() -> Arc<FakeAudio> {
        Arc::new(FakeAudio {
            results: Mutex::new(HashMap::new()),
            calls: Mutex::new(vec![]),
            delays: Mutex::new(HashMap::new()),
            panics: Mutex::new(vec![]),
            unusable: Mutex::new(vec![]),
        })
    }

    pub fn fail(&self, id: &str, kind: ErrorKind) {
        self.results
            .lock()
            .unwrap()
            .insert(id.into(), Err(ProviderError::new(kind, "fake")));
    }

    pub fn panic_on(&self, id: &str) {
        self.panics.lock().unwrap().push(id.into());
    }

    pub fn delay(&self, id: &str, d: Duration) {
        self.delays.lock().unwrap().insert(id.into(), d);
    }

    pub fn calls_for(&self, id: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == id)
            .count()
    }
}

#[async_trait]
impl AudioProvider for FakeAudio {
    fn id(&self) -> &str {
        "fake"
    }

    async fn resolve_streams(&self, t: &Track) -> ProviderResult<Vec<AudioStream>> {
        self.calls.lock().unwrap().push(t.id.clone());
        let delay = self.delays.lock().unwrap().get(&t.id).copied();
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        // No lock is held when panicking, so other calls keep working.
        let panics = self.panics.lock().unwrap().contains(&t.id);
        if panics {
            panic!("fake provider panic for {}", t.id);
        }
        if let Some(r) = self.results.lock().unwrap().get(&t.id) {
            return r.clone();
        }
        Ok(vec![
            stream(&format!("https://fake/{}.m4a", t.id), AudioCodec::Aac),
            stream(&format!("https://fake/{}.webm", t.id), AudioCodec::Opus),
        ])
    }

    fn stream_usable(&self, s: &AudioStream) -> bool {
        !self.unusable.lock().unwrap().contains(&s.url)
    }
}

pub struct FakeMeta;

/// Metadata provider whose radio always panics.
pub struct PanickingMeta;

#[async_trait]
impl MetadataProvider for PanickingMeta {
    fn id(&self) -> &str {
        "fake"
    }
    async fn search(&self, q: &str) -> ProviderResult<SearchResults> {
        FakeMeta.search(q).await
    }
    async fn search_suggestions(&self, q: &str) -> ProviderResult<Vec<String>> {
        FakeMeta.search_suggestions(q).await
    }
    async fn album(&self, id: &str) -> ProviderResult<Album> {
        FakeMeta.album(id).await
    }
    async fn artist(&self, id: &str) -> ProviderResult<Artist> {
        FakeMeta.artist(id).await
    }
    async fn playlist(&self, id: &str) -> ProviderResult<Playlist> {
        FakeMeta.playlist(id).await
    }
    async fn home(&self) -> ProviderResult<Vec<HomeShelf>> {
        FakeMeta.home().await
    }
    async fn radio(&self, _: &str) -> ProviderResult<Vec<Track>> {
        panic!("fake radio panic")
    }
}

/// Metadata provider whose radio answers only after this delay (tokio time).
pub struct SlowRadioMeta(pub Duration);

#[async_trait]
impl MetadataProvider for SlowRadioMeta {
    fn id(&self) -> &str {
        "fake"
    }
    async fn search(&self, q: &str) -> ProviderResult<SearchResults> {
        FakeMeta.search(q).await
    }
    async fn search_suggestions(&self, q: &str) -> ProviderResult<Vec<String>> {
        FakeMeta.search_suggestions(q).await
    }
    async fn album(&self, id: &str) -> ProviderResult<Album> {
        FakeMeta.album(id).await
    }
    async fn artist(&self, id: &str) -> ProviderResult<Artist> {
        FakeMeta.artist(id).await
    }
    async fn playlist(&self, id: &str) -> ProviderResult<Playlist> {
        FakeMeta.playlist(id).await
    }
    async fn home(&self) -> ProviderResult<Vec<HomeShelf>> {
        FakeMeta.home().await
    }
    async fn radio(&self, seed: &str) -> ProviderResult<Vec<Track>> {
        tokio::time::sleep(self.0).await;
        FakeMeta.radio(seed).await
    }
}

/// Metadata provider whose radio answers after a delay and records every seed it is asked for.
pub struct RecordingRadioMeta {
    pub delay: Duration,
    pub seeds: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl MetadataProvider for RecordingRadioMeta {
    fn id(&self) -> &str {
        "fake"
    }
    async fn search(&self, q: &str) -> ProviderResult<SearchResults> {
        FakeMeta.search(q).await
    }
    async fn search_suggestions(&self, q: &str) -> ProviderResult<Vec<String>> {
        FakeMeta.search_suggestions(q).await
    }
    async fn album(&self, id: &str) -> ProviderResult<Album> {
        FakeMeta.album(id).await
    }
    async fn artist(&self, id: &str) -> ProviderResult<Artist> {
        FakeMeta.artist(id).await
    }
    async fn playlist(&self, id: &str) -> ProviderResult<Playlist> {
        FakeMeta.playlist(id).await
    }
    async fn home(&self) -> ProviderResult<Vec<HomeShelf>> {
        FakeMeta.home().await
    }
    async fn radio(&self, seed: &str) -> ProviderResult<Vec<Track>> {
        self.seeds.lock().unwrap().push(seed.to_string());
        tokio::time::sleep(self.delay).await;
        FakeMeta.radio(seed).await
    }
}

/// Metadata provider that records which radio mode each seed was asked in.
pub struct ModeRadioMeta {
    pub plain: Arc<Mutex<Vec<String>>>,
    pub anonymous: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl MetadataProvider for ModeRadioMeta {
    fn id(&self) -> &str {
        "fake"
    }
    async fn search(&self, q: &str) -> ProviderResult<SearchResults> {
        FakeMeta.search(q).await
    }
    async fn search_suggestions(&self, q: &str) -> ProviderResult<Vec<String>> {
        FakeMeta.search_suggestions(q).await
    }
    async fn album(&self, id: &str) -> ProviderResult<Album> {
        FakeMeta.album(id).await
    }
    async fn artist(&self, id: &str) -> ProviderResult<Artist> {
        FakeMeta.artist(id).await
    }
    async fn playlist(&self, id: &str) -> ProviderResult<Playlist> {
        FakeMeta.playlist(id).await
    }
    async fn home(&self) -> ProviderResult<Vec<HomeShelf>> {
        FakeMeta.home().await
    }
    async fn radio(&self, seed: &str) -> ProviderResult<Vec<Track>> {
        self.plain.lock().unwrap().push(seed.to_string());
        FakeMeta.radio(seed).await
    }
    async fn radio_anonymous(&self, seed: &str) -> ProviderResult<Vec<Track>> {
        self.anonymous.lock().unwrap().push(seed.to_string());
        FakeMeta.radio(seed).await
    }
}

/// Lyrics provider that always panics.
pub struct PanickingLyrics;

#[async_trait]
impl LyricsProvider for PanickingLyrics {
    fn id(&self) -> &str {
        "fake"
    }
    async fn lyrics(&self, _: &Track) -> ProviderResult<Option<Lyrics>> {
        panic!("fake lyrics panic")
    }
}

#[async_trait]
impl MetadataProvider for FakeMeta {
    fn id(&self) -> &str {
        "fake"
    }
    async fn search(&self, _: &str) -> ProviderResult<SearchResults> {
        Err(ProviderError::new(ErrorKind::Other, "unused"))
    }
    async fn search_suggestions(&self, _: &str) -> ProviderResult<Vec<String>> {
        Err(ProviderError::new(ErrorKind::Other, "unused"))
    }
    async fn album(&self, _: &str) -> ProviderResult<Album> {
        Err(ProviderError::new(ErrorKind::Other, "unused"))
    }
    async fn artist(&self, _: &str) -> ProviderResult<Artist> {
        Err(ProviderError::new(ErrorKind::Other, "unused"))
    }
    async fn playlist(&self, _: &str) -> ProviderResult<Playlist> {
        Err(ProviderError::new(ErrorKind::Other, "unused"))
    }
    async fn home(&self) -> ProviderResult<Vec<HomeShelf>> {
        Err(ProviderError::new(ErrorKind::Other, "unused"))
    }
    async fn radio(&self, seed: &str) -> ProviderResult<Vec<Track>> {
        Ok(vec![
            track(seed),
            track(&format!("{seed}-r1")),
            track(&format!("{seed}-r2")),
        ])
    }
}

pub struct FakeLyrics;

#[async_trait]
impl LyricsProvider for FakeLyrics {
    fn id(&self) -> &str {
        "fake"
    }
    async fn lyrics(&self, _: &Track) -> ProviderResult<Option<Lyrics>> {
        Ok(Some(Lyrics::Plain("la".into())))
    }
}

/// Metadata provider whose radio has nothing to offer.
pub struct EmptyRadioMeta;

#[async_trait]
impl MetadataProvider for EmptyRadioMeta {
    fn id(&self) -> &str {
        "fake"
    }
    async fn search(&self, q: &str) -> ProviderResult<SearchResults> {
        FakeMeta.search(q).await
    }
    async fn search_suggestions(&self, q: &str) -> ProviderResult<Vec<String>> {
        FakeMeta.search_suggestions(q).await
    }
    async fn album(&self, id: &str) -> ProviderResult<Album> {
        FakeMeta.album(id).await
    }
    async fn artist(&self, id: &str) -> ProviderResult<Artist> {
        FakeMeta.artist(id).await
    }
    async fn playlist(&self, id: &str) -> ProviderResult<Playlist> {
        FakeMeta.playlist(id).await
    }
    async fn home(&self) -> ProviderResult<Vec<HomeShelf>> {
        FakeMeta.home().await
    }
    async fn radio(&self, _: &str) -> ProviderResult<Vec<Track>> {
        Ok(vec![])
    }
}
