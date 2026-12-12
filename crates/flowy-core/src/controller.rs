//! The playback controller: turns UI commands and audio engine events into queue moves,
//! stream resolution, history records and `CoreEvent`s.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender};
use flowy_audio::cache::{CacheKey, format_of};
use flowy_audio::decoder::IO_ERROR_PREFIX;
use flowy_audio::{
    AudioHandle, DEVICE_ERROR_PREFIX, PlaybackState, PlayerCommand, PlayerEvent, UrlRewriter,
};
use flowy_plugin_api::{
    AudioCodec, AudioProvider, AudioStream, ErrorKind, Lyrics, LyricsProvider, MetadataProvider,
    ProviderError, ProviderResult, Track, with_timeout,
};
use flowy_store::{EndedReason, ListenEvent, Store};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::downloads::{CoverUrls, DownloadManager};
use crate::listen::{ListenAccumulator, ListenClock, ListenSession, monotonic_clock};
use crate::media::MediaCache;
use crate::queue::{Queue, QueueSource, track_key};
use crate::sleep::{SleepState, SleepTimer};
use crate::state::{AppCommand, CoreEvent, NowPlaying, PreloadMode};

/// Bulk queue removals that stay undoable.
const MAX_QUEUE_UNDOS: usize = 8;
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(20);
/// Resolve timeout once the connection is known to be down (also bounds a recheck).
const OFFLINE_RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
/// While offline, tracks that are not cached are skipped without trying to resolve them;
/// after this long the next one is tried again (a connectivity check).
const OFFLINE_RECHECK: Duration = Duration::from_secs(60);
/// The "disk full" notice is shown at most this often.
const DISK_FULL_NOTICE_EVERY: Duration = Duration::from_secs(600);
const LYRICS_TIMEOUT: Duration = Duration::from_secs(12);
const RADIO_TIMEOUT: Duration = Duration::from_secs(20);
const RECENT_WINDOW_SECS: i64 = 7 * 24 * 3600;
/// "Prev" restarts the current track when it is past this position.
const PREV_RESTART_MS: u64 = 3000;
/// Position jumps bigger than this (seeks) do not count as listening.
const MAX_LISTEN_STEP_MS: u64 = 3000;
/// Stop skipping unplayable tracks after this many in a row.
const MAX_SKIPS: u32 = 5;
/// Re-resolves allowed per track after stream expiry, with the delay before each attempt.
const EXPIRY_BACKOFF: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(9),
];
/// The expiry counter resets after this much successful playback.
const EXPIRY_RESET_MS: u64 = 30_000;

/// Prefetch of upcoming tracks starts after this much playback of the current one.
const PREFETCH_AFTER_MS: u64 = 4000;
/// Resolved stream URLs kept in memory (never on disk) for the next track change.
const MEMO_MAX: usize = 8;
/// A memoized stream URL is used only while it stays valid this much longer.
const MEMO_MARGIN_SECS: i64 = 10 * 60;
/// Stream URLs without an expiry are reused only this long.
const MEMO_UNDATED: Duration = Duration::from_secs(10 * 60);
/// Shown once per offline spell, when unavailable tracks are skipped for cached ones.
pub const OFFLINE_SKIP_MESSAGE: &str = "Çevrimdışısın: indirilmemiş şarkılar atlanıyor";

/// Error text for a provider call that panicked (see [`guarded`]).
pub const PROVIDER_PANIC_MESSAGE: &str = "Sağlayıcı beklenmedik bir hata verdi";

/// Runs a provider call in its own task. A panic inside the provider (rustypipe `unwrap`s
/// when offline) would otherwise kill the spawned task silently and the controller would
/// never hear back (track left paused with no duration); here it becomes an error.
async fn guarded<T: Send + 'static>(
    fut: impl Future<Output = ProviderResult<T>> + Send + 'static,
) -> ProviderResult<T> {
    match tokio::spawn(fut).await {
        Ok(r) => r,
        Err(e) if e.is_panic() => Err(ProviderError::new(
            ErrorKind::Internal,
            PROVIDER_PANIC_MESSAGE,
        )),
        Err(_) => Err(ProviderError::new(
            ErrorKind::Other,
            "sağlayıcı isteği iptal edildi",
        )),
    }
}

/// Where the controller sends audio commands; implemented for the real engine handle and by fakes in tests.
pub trait AudioSink: Send + Sync {
    fn send(&self, cmd: PlayerCommand);
}

impl AudioSink for AudioHandle {
    fn send(&self, cmd: PlayerCommand) {
        AudioHandle::send(self, cmd)
    }
}

#[derive(Clone)]
pub struct ControllerHandle {
    tx: UnboundedSender<AppCommand>,
}

impl ControllerHandle {
    pub fn send(&self, cmd: AppCommand) {
        let _ = self.tx.send(cmd);
    }
}

enum Internal {
    Resolved {
        epoch: u64,
        track: Track,
        start_ms: u64,
        autoplay: bool,
        result: ProviderResult<Vec<AudioStream>>,
    },
    Preload {
        epoch: u64,
        slot: usize,
        track: Track,
        result: ProviderResult<Vec<AudioStream>>,
    },
    Prefetched {
        generation: u64,
        track: Track,
        result: ProviderResult<Vec<AudioStream>>,
    },
    Lyrics {
        epoch: u64,
        lyrics: Option<Lyrics>,
    },
    RetryResolve {
        epoch: u64,
        track: Track,
        at_ms: u64,
        autoplay: bool,
    },
    Radio {
        epoch: u64,
        seed: Track,
        result: ProviderResult<Vec<Track>>,
    },
}

pub struct Controller {
    queue_revision: u64,
    /// Applied bulk removals that can still be undone: `(op_id, `Queue::revision` right after
    /// the removal, rows)`. An undo applies only if that revision is still current.
    queue_undos: VecDeque<(u64, u64, Vec<crate::queue::RemovedUpcoming>)>,
    queue: Queue,
    sink: Arc<dyn AudioSink>,
    meta: Arc<dyn MetadataProvider>,
    audio_src: Arc<dyn AudioProvider>,
    lyrics: Arc<dyn LyricsProvider>,
    store: Store,
    events: Sender<CoreEvent>,
    internal_tx: UnboundedSender<Internal>,

    state: PlaybackState,
    volume: f32,
    private_session: bool,
    liked: bool,
    sleep: SleepState,

    /// Bumped for every new current track (guards lyrics and preloads).
    track_gen: u64,
    /// Bumped for every Load (guards stream resolution).
    load_gen: u64,
    position_ms: u64,
    seek_id: u64,
    pending_seek: Option<(u64, u64)>,
    duration_ms: Option<u64>,
    last_pos: u64,
    listened_ms: u64,
    recorded: bool,
    near_end_seen: bool,
    /// Key of the track whose stream sits in the engine's preload slot.
    preload_key: Option<String>,
    preload_targets: [Option<String>; 2],
    resolved_ahead: [Option<(String, AudioStream)>; 2],
    skips: u32,
    /// Expiry re-resolves used for the current track.
    expiries: usize,
    /// Playback since the last expiry reload (resets the counter at 30 s).
    played_since_expiry: u64,
    /// Bumped for every Load, expiry reload and new track (guards in-flight preloads).
    preload_epoch: u64,
    /// Bumped when the user starts something new (guards late radio results).
    radio_epoch: u64,
    /// True once the engine confirmed our latest Load (its `LoadStarted`). Until then,
    /// playback events still belong to the previous track and are ignored.
    engine_ready: bool,
    /// A paused load (restored queue) is still resolving: no Load has reached the engine yet,
    /// so a Play now would be ignored there. Play is remembered in `pending_play` instead.
    paused_resolve: bool,
    pending_play: bool,
    restored_awaiting_play: bool,
    preload_mode: PreloadMode,
    /// Last non-stopped engine state; decides autoplay after a stream expiry.
    last_active: PlaybackState,
    /// Mirrors the engine's buffering flag.
    buffering: bool,
    /// The current track instance for the listening statistics.
    listen: Option<ListenSession>,
    clock: ListenClock,
    /// Set while previewing (playlist import): the user's queue and position to restore.
    preview: Option<PreviewSnapshot>,
    /// Disk audio cache (played tracks, prefetch, downloads); `None` disables all of it.
    media: Option<Arc<MediaCache>>,
    downloads: Option<DownloadManager>,
    /// Resolved stream URLs by track key (memory only; dropped when close to expiry).
    memo: HashMap<String, (AudioStream, Instant)>,
    /// `track_gen` for which the upcoming tracks were already prefetched.
    prefetched_gen: u64,
    /// The offline skip message was shown (reset by the next successful resolve).
    offline_notified: bool,
    /// Set by a resolve that failed for lack of connection, cleared by one that worked.
    offline_since: Option<Instant>,
    /// Timeouts and internal errors in a row (two of them count as offline).
    unclear_failures: u32,
    /// When the first of those failures happened, and the tracks that failed (a track that
    /// fails in prefetch and again in preload counts once).
    unclear_since: Option<Instant>,
    unclear_tracks: Vec<String>,
    /// The current track plays from a complete cache file: `(track key, cache key)`. A decoder
    /// error then means the file is bad: it is dropped and the track is fetched again.
    disk_load: Option<(String, CacheKey)>,
    /// The same for the track preloaded from the cache.
    preload_disk: Option<(String, CacheKey)>,
    /// When the "disk full" notice was last shown.
    disk_full_notice: Option<Instant>,
    /// When the current load started and where it is served from (timing log).
    ttfa: Option<(Instant, &'static str)>,
}

/// Disk cache and downloads for [`Controller::new_with_media`].
#[derive(Clone)]
pub struct MediaOptions {
    pub media: Arc<MediaCache>,
    /// The engine's URL rewriter (node failover) for downloads.
    pub rewriter: Arc<dyn UrlRewriter>,
    /// Image cache directory: covers of downloaded tracks are pinned there.
    pub images_dir: Option<PathBuf>,
    /// The image keys the UI requests for a track (default: best thumbnail per size).
    pub cover_urls: Option<CoverUrls>,
}

/// What `AppCommand::EndPreview` restores.
struct PreviewSnapshot {
    queue: Queue,
    position_ms: u64,
    /// The saved queue was restored at startup and not yet played: ending the preview re-arms
    /// the no-autoplay latch.
    restored_awaiting_play: bool,
}

struct Wiring {
    core: Controller,
    cmd_rx: UnboundedReceiver<AppCommand>,
    player_rx: UnboundedReceiver<PlayerEvent>,
    internal_rx: UnboundedReceiver<Internal>,
}

impl Controller {
    #[allow(clippy::new_ret_no_self)]
    /// Starts the controller on its own thread (with its own small tokio runtime).
    pub fn new(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        audio: AudioHandle,
        events: Receiver<PlayerEvent>,
        store: Store,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        Self::new_with_sink(meta, audio_src, lyrics, Arc::new(audio), events, store)
    }

    /// Like [`Controller::new`] with any audio sink.
    pub fn new_with_sink(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        Self::new_with_sink_and_clock(
            meta,
            audio_src,
            lyrics,
            sink,
            events,
            store,
            monotonic_clock(),
        )
    }

    /// Like [`Controller::new_with_sink`] with an injected monotonic clock (milliseconds)
    /// for listened-time tracking; used by tests.
    pub fn new_with_sink_and_clock(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
        clock: ListenClock,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        Self::start_thread(meta, audio_src, lyrics, sink, events, store, clock, None)
    }

    /// Like [`Controller::new_with_sink`] with the disk cache, prefetch and downloads.
    pub fn new_with_media(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
        media: MediaOptions,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        Self::start_thread(
            meta,
            audio_src,
            lyrics,
            sink,
            events,
            store,
            monotonic_clock(),
            Some(media),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_thread(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
        clock: ListenClock,
        media: Option<MediaOptions>,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        let (w, handle, rx) =
            Self::wire(meta, audio_src, lyrics, sink, events, store, clock, media);
        std::thread::Builder::new()
            .name("flowy-core".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                rt.block_on(w.run());
            })
            .expect("spawn core thread");
        (handle, rx)
    }

    /// Starts the controller as a task on the current tokio runtime.
    pub fn spawn(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
    ) -> (ControllerHandle, Receiver<CoreEvent>) {
        let (w, handle, rx) = Self::wire(
            meta,
            audio_src,
            lyrics,
            sink,
            events,
            store,
            monotonic_clock(),
            None,
        );
        tokio::spawn(w.run());
        (handle, rx)
    }

    #[allow(clippy::too_many_arguments)]
    fn wire(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
        clock: ListenClock,
        media: Option<MediaOptions>,
    ) -> (Wiring, ControllerHandle, Receiver<CoreEvent>) {
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (player_tx, player_rx) = unbounded_channel();
        let (internal_tx, internal_rx) = unbounded_channel();
        let (ev_tx, ev_rx) = crossbeam_channel::unbounded();
        // Bridge the blocking engine channel into the async loop.
        std::thread::Builder::new()
            .name("flowy-core-events".into())
            .spawn(move || {
                while let Ok(ev) = events.recv() {
                    if player_tx.send(ev).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn event bridge");
        let downloads = media.as_ref().map(|m| {
            let d = DownloadManager::start(
                store.clone(),
                m.media.clone(),
                audio_src.clone(),
                m.rewriter.clone(),
                m.images_dir.clone(),
                ev_tx.clone(),
            );
            if let Some(f) = &m.cover_urls {
                d.set_cover_urls(f.clone());
            }
            d
        });
        let core = Controller {
            queue_revision: 0,
            queue_undos: VecDeque::new(),
            queue: Queue::new(),
            sink,
            meta,
            audio_src,
            lyrics,
            store,
            events: ev_tx,
            internal_tx,
            state: PlaybackState::Stopped,
            volume: 1.0,
            private_session: false,
            liked: false,
            sleep: SleepState::Off,
            track_gen: 0,
            load_gen: 0,
            position_ms: 0,
            seek_id: 0,
            pending_seek: None,
            duration_ms: None,
            last_pos: 0,
            listened_ms: 0,
            recorded: false,
            near_end_seen: false,
            preload_key: None,
            preload_targets: Default::default(),
            resolved_ahead: Default::default(),
            skips: 0,
            expiries: 0,
            played_since_expiry: 0,
            preload_epoch: 0,
            radio_epoch: 0,
            engine_ready: false,
            paused_resolve: false,
            pending_play: false,
            restored_awaiting_play: false,
            preload_mode: PreloadMode::default(),
            last_active: PlaybackState::Playing,
            buffering: false,
            listen: None,
            clock,
            preview: None,
            media: media.map(|m| m.media),
            downloads,
            memo: HashMap::new(),
            prefetched_gen: 0,
            offline_notified: false,
            offline_since: None,
            unclear_failures: 0,
            unclear_since: None,
            unclear_tracks: Vec::new(),
            disk_load: None,
            preload_disk: None,
            disk_full_notice: None,
            ttfa: None,
        };
        (
            Wiring {
                core,
                cmd_rx,
                player_rx,
                internal_rx,
            },
            ControllerHandle { tx: cmd_tx },
            ev_rx,
        )
    }
}

impl Wiring {
    async fn run(self) {
        let Wiring {
            mut core,
            mut cmd_rx,
            mut player_rx,
            mut internal_rx,
        } = self;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let deadline = core.sleep.deadline();
            tokio::select! {
                cmd = cmd_rx.recv() => match cmd {
                    Some(AppCommand::Shutdown) | None => break,
                    Some(c) => core.on_command(c),
                },
                Some(ev) = player_rx.recv() => core.on_player(ev),
                Some(i) = internal_rx.recv() => core.on_internal(i),
                _ = async {
                    match deadline {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                }, if deadline.is_some() => core.on_sleep_fired(),
                _ = tick.tick(), if deadline.is_some() => {
                    core.emit(CoreEvent::SleepTimerChanged(core.sleep.remaining_ms()));
                }
            }
            core.sync_listen();
        }
        // Quit (Shutdown or every handle dropped): flush the in-progress listen.
        core.finish_listen(EndedReason::Stopped);
        if let Some(d) = &core.downloads {
            d.shutdown();
        }
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The engine decodes AAC only; resolve results come sorted AAC-first.
fn pick_stream(streams: Vec<AudioStream>) -> Option<AudioStream> {
    streams.into_iter().find(|s| s.codec == AudioCodec::Aac)
}

impl Controller {
    fn emit(&self, ev: CoreEvent) {
        let _ = self.events.send(ev);
    }

    fn toast(&self, msg: &str) {
        if std::env::var_os("FLOWY_TIMING").is_some() {
            eprintln!("[ölçüm] bildirim: {msg}");
        }
        self.emit(CoreEvent::Toast(msg.to_string()));
    }

    fn emit_now_playing(&self) {
        self.emit(CoreEvent::NowPlaying(NowPlaying {
            track: self.queue.current().cloned(),
            state: self.state,
            repeat: self.queue.repeat(),
            shuffle: self.queue.shuffle(),
            volume: self.volume,
            liked: self.liked,
            private_session: self.private_session,
            source: self.queue.source().cloned(),
        }));
    }

    fn emit_queue(&mut self) {
        self.queue_revision = self.queue_revision.wrapping_add(1);
        self.emit(CoreEvent::QueueChanged {
            tracks: self.queue.upcoming(),
            manual: self.queue.manual_len(),
            revision: self.queue_revision,
        });
    }

    // ---- commands -------------------------------------------------------------------------

    fn on_command(&mut self, cmd: AppCommand) {
        match cmd {
            AppCommand::PlayContext {
                tracks,
                start,
                source,
            } => {
                if start >= tracks.len() {
                    return;
                }
                // The user chose something new: a running preview is not restored.
                self.restored_awaiting_play = false;
                self.preview = None;
                self.finish_listen(EndedReason::Skipped);
                self.radio_epoch += 1;
                self.queue.set_context(tracks, start, source);
                self.skips = 0;
                self.enter_current(true);
            }
            AppCommand::PlayTrack(t) => {
                self.restored_awaiting_play = false;
                self.preview = None;
                self.finish_listen(EndedReason::Skipped);
                self.radio_epoch += 1;
                self.queue.set_context(vec![t], 0, QueueSource::Single);
                self.skips = 0;
                self.enter_current(true);
            }
            AppCommand::AddNext(t) => {
                self.queue.add_next(t);
                self.queue_mutated();
            }
            AppCommand::AddLast(t) => {
                self.queue.add_last(t);
                self.queue_mutated();
            }
            AppCommand::Next => {
                self.finish_listen(EndedReason::Skipped);
                self.skips = 0;
                self.advance();
            }
            AppCommand::Prev => {
                if self.position_ms > PREV_RESTART_MS {
                    self.seek(0);
                } else if self.queue.prev().is_some() {
                    self.finish_listen(EndedReason::Skipped);
                    self.skips = 0;
                    self.enter_current(true);
                } else {
                    self.seek(0);
                }
            }
            AppCommand::TogglePlay => match self.state {
                PlaybackState::Playing if self.paused_resolve => {
                    self.pending_play = false;
                    self.state = PlaybackState::Paused;
                    self.emit_now_playing();
                }
                PlaybackState::Paused if self.paused_resolve => {
                    self.restored_awaiting_play = false;
                    self.pending_play = true;
                    self.state = PlaybackState::Playing;
                    self.emit_now_playing();
                }
                PlaybackState::Playing => self.sink.send(PlayerCommand::Pause),
                PlaybackState::Paused => {
                    self.restored_awaiting_play = false;
                    self.sink.send(PlayerCommand::Play);
                }
                PlaybackState::Stopped => {
                    if self.queue.current().is_some() {
                        self.restored_awaiting_play = false;
                        // A manual retry starts a fresh run of skips.
                        self.skips = 0;
                        self.enter_current(true);
                    }
                }
            },
            AppCommand::Seek(ms) => self.seek(ms),
            AppCommand::SetVolume(v) => {
                self.volume = v.clamp(0.0, 1.0);
                self.sink.send(PlayerCommand::SetVolume(self.volume));
                self.emit_now_playing();
            }
            AppCommand::SetRepeat(r) => {
                self.queue.set_repeat(r);
                self.emit_now_playing();
                self.queue_mutated();
            }
            AppCommand::SetShuffle(on) => {
                let recent = self
                    .store
                    .played_since(now_unix() - RECENT_WINDOW_SECS)
                    .unwrap_or_default();
                self.queue.set_shuffle(on, &recent);
                self.emit_now_playing();
                self.queue_mutated();
            }
            AppCommand::SetCrossfadeMs(ms) => self.sink.send(PlayerCommand::SetCrossfadeMs(ms)),
            AppCommand::SetNormalize(on) => self.sink.send(PlayerCommand::SetNormalize(on)),
            AppCommand::StartRadio(seed) => {
                self.restored_awaiting_play = false;
                self.preview = None;
                self.start_radio(seed)
            }
            AppCommand::Preview(t) => {
                self.queue_undos.clear();
                if self.preview.is_none() {
                    self.preview = Some(PreviewSnapshot {
                        queue: self.queue.clone(),
                        position_ms: self.snapshot_position(),
                        restored_awaiting_play: self.restored_awaiting_play,
                    });
                }
                // The preview itself plays; the restored queue stays unplayed (see `end_preview`).
                self.restored_awaiting_play = false;
                self.finish_listen(EndedReason::Skipped);
                self.radio_epoch += 1;
                self.queue.set_context(vec![t], 0, QueueSource::Single);
                self.skips = 0;
                self.enter_current(true);
            }
            AppCommand::EndPreview => self.end_preview(),
            AppCommand::RestoreQueue {
                tracks,
                start,
                source,
                position_ms,
            } => self.restore_queue(tracks, start, source, position_ms),
            AppCommand::SnapshotQueue(reply) => {
                let _ = reply.send(self.snapshot_queue());
            }
            AppCommand::SetPreload(mode) => {
                if self.preload_mode != mode {
                    self.preload_mode = mode;
                    self.clear_preload();
                    self.request_preload();
                }
            }
            AppCommand::ClearStats(reply) => {
                // The running listen started before the clear: it is not recorded.
                self.listen = None;
                let ok = self.store.clear_listen_events().is_ok();
                let _ = reply.send(ok);
            }
            AppCommand::ToggleLike(t) => self.toggle_like(t),
            AppCommand::SetPrivateSession(on) => {
                self.private_session = on;
                if on && let Some(s) = &mut self.listen {
                    s.private = true;
                }
                self.emit_now_playing();
            }
            AppCommand::SetSleepTimer(t) => self.set_sleep(t),
            AppCommand::RemoveUpcoming(i) => {
                self.queue.remove_upcoming(i);
                self.queue_mutated();
            }
            AppCommand::MoveUpcoming(from, to) => {
                self.queue.move_upcoming(from, to);
                self.queue_mutated();
            }
            AppCommand::RemoveUpcomingGroup {
                op_id,
                revision,
                indices,
            } => {
                let items = if revision == self.queue_revision {
                    self.queue.describe_removal(&indices)
                } else {
                    Vec::new()
                };
                if items.is_empty() {
                    self.emit(CoreEvent::QueueRemoveRejected { op_id });
                } else {
                    self.queue.remove_upcoming_group(&indices);
                    self.queue_mutated();
                    self.queue_undos
                        .push_back((op_id, self.queue.revision(), items.clone()));
                    while self.queue_undos.len() > MAX_QUEUE_UNDOS {
                        self.queue_undos.pop_front();
                    }
                    self.emit(CoreEvent::QueueRemoved {
                        op_id,
                        count: items.len(),
                    });
                }
            }
            AppCommand::RestoreUpcomingGroup { op_id } => {
                if let Some(at) = self.queue_undos.iter().position(|u| u.0 == op_id)
                    && let Some((_, after, items)) = self.queue_undos.remove(at)
                {
                    // Single use; only valid while nothing at all changed since the removal.
                    if self.queue.undo_removal(&items, after) {
                        self.queue_mutated();
                    } else {
                        self.emit(CoreEvent::QueueRemoveRejected { op_id });
                    }
                }
            }
            AppCommand::MoveUpcomingGroup {
                revision,
                indices,
                from,
                to,
            } => {
                if revision == self.queue_revision {
                    self.queue.move_upcoming_group(&indices, from, to);
                    self.queue_mutated();
                }
            }
            AppCommand::ClearUpcoming => {
                self.queue.clear_upcoming();
                self.queue_mutated();
            }
            AppCommand::DownloadTrack(t) => self.with_downloads(|d| d.download_track(&t)),
            AppCommand::DownloadCollection {
                kind,
                id,
                title,
                tracks,
            } => self.with_downloads(|d| d.download_collection(kind, &id, &title, &tracks)),
            AppCommand::RemoveDownload(t) => self.with_downloads(|d| d.remove(&t)),
            AppCommand::RemoveCollectionDownload { kind, id } => {
                self.with_downloads(|d| d.remove_collection(kind, &id))
            }
            AppCommand::PauseDownloads(t) => self.with_downloads(|d| d.pause(t.as_ref())),
            AppCommand::ResumeDownloads(t) => self.with_downloads(|d| d.resume(t.as_ref())),
            AppCommand::CancelDownload(t) => self.with_downloads(|d| d.cancel(&t)),
            AppCommand::EnforceCacheLimit => {
                if let Some(m) = &self.media {
                    m.enforce_limit();
                }
            }
            AppCommand::ClearCache => {
                if let Some(m) = &self.media {
                    m.clear();
                }
            }
            // Handled by the run loop.
            AppCommand::Shutdown => {}
        }
    }

    fn with_downloads(&self, f: impl FnOnce(&DownloadManager)) {
        match &self.downloads {
            Some(d) => f(d),
            None => self.toast("İndirme şu an kullanılamıyor"),
        }
    }

    fn snapshot_position(&self) -> u64 {
        self.pending_seek.map_or(self.position_ms, |(_, ms)| ms)
    }

    fn seek(&mut self, ms: u64) {
        if self.queue.current().is_none() {
            return;
        }
        self.seek_id += 1;
        self.pending_seek = Some((self.seek_id, ms));
        if self.near_end_seen {
            self.near_end_seen = false;
            self.clear_preload();
        }
        if self.engine_ready {
            self.sink.send(PlayerCommand::SeekTracked {
                ms,
                id: self.seek_id,
            });
        }
    }

    /// Restores the queue saved by the first `Preview`, paused at the saved position.
    fn end_preview(&mut self) {
        let Some(snap) = self.preview.take() else {
            return;
        };
        // The preview listen is private: nothing is recorded.
        self.finish_listen(EndedReason::Skipped);
        self.radio_epoch += 1;
        self.skips = 0;
        self.sink.send(PlayerCommand::Stop);
        self.queue_undos.clear();
        let floor = self.queue.next_entry_id();
        self.queue = snap.queue;
        self.queue.raise_entry_id_floor(floor);
        self.restored_awaiting_play = snap.restored_awaiting_play;
        let Some(track) = self.queue.current().cloned() else {
            self.listen = None;
            self.track_gen += 1;
            self.load_gen += 1;
            self.preload_epoch += 1;
            self.preload_key = None;
            self.engine_ready = false;
            self.position_ms = 0;
            self.pending_seek = None;
            self.state = PlaybackState::Stopped;
            self.emit_now_playing();
            self.emit_queue();
            self.emit(CoreEvent::Lyrics(None));
            return;
        };
        self.enter_current(false);
        // A paused load at the saved position follows; until the engine confirms it, its
        // events still belong to the preview.
        self.engine_ready = false;
        self.position_ms = snap.position_ms;
        self.last_pos = snap.position_ms;
        self.last_active = PlaybackState::Paused;
        self.state = PlaybackState::Paused;
        self.emit_now_playing();
        self.emit(CoreEvent::Position {
            ms: snap.position_ms,
            duration_ms: self.duration_ms,
        });
        self.start_load(track, snap.position_ms, false);
    }

    fn restore_queue(
        &mut self,
        tracks: Vec<Track>,
        start: usize,
        source: QueueSource,
        position_ms: u64,
    ) {
        if start >= tracks.len() || self.queue.current().is_some() || self.preview.is_some() {
            return;
        }
        self.queue.set_context(tracks, start, source);
        let Some(track) = self.queue.current().cloned() else {
            return;
        };
        let position_ms = match track.duration_ms {
            Some(d) if position_ms >= d => 0,
            _ => position_ms,
        };
        self.skips = 0;
        self.radio_epoch += 1;
        self.restored_awaiting_play = true;
        self.enter_current(false);
        // Like `end_preview`: a paused load at the saved position follows.
        self.engine_ready = false;
        self.position_ms = position_ms;
        self.last_pos = position_ms;
        self.last_active = PlaybackState::Paused;
        self.state = PlaybackState::Paused;
        self.emit_now_playing();
        self.emit(CoreEvent::Position {
            ms: position_ms,
            duration_ms: self.duration_ms,
        });
        self.start_load(track, position_ms, false);
    }

    fn start_radio(&mut self, seed: Track) {
        self.radio_epoch += 1;
        let epoch = self.radio_epoch;
        let meta = self.meta.clone();
        let tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let id = seed.id.clone();
            let result =
                guarded(async move { with_timeout(RADIO_TIMEOUT, meta.radio(&id)).await }).await;
            let _ = tx.send(Internal::Radio {
                epoch,
                seed,
                result,
            });
        });
    }

    fn toggle_like(&mut self, t: Track) {
        let liked = match self.store.is_liked(&t.provider, &t.id) {
            Ok(l) => l,
            Err(_) => {
                self.toast("Beğeni durumu okunamadı");
                return;
            }
        };
        let res = if liked {
            self.store.unlike(&t.provider, &t.id)
        } else {
            self.store.like(&t)
        };
        if res.is_err() {
            self.toast("Beğeni kaydedilemedi");
            return;
        }
        let key = track_key(&t);
        let now = !liked;
        if self.queue.current().map(track_key).as_deref() == Some(key.as_str()) {
            self.liked = now;
            self.emit_now_playing();
        }
        self.emit(CoreEvent::LikedChanged { key, liked: now });
    }

    fn set_sleep(&mut self, t: Option<SleepTimer>) {
        self.sleep = SleepState::from_timer(t);
        match self.sleep {
            SleepState::Off => self.emit(CoreEvent::SleepTimerChanged(None)),
            SleepState::At(_) => self.emit(CoreEvent::SleepTimerChanged(self.sleep.remaining_ms())),
            SleepState::EndOfTrack => {
                let left = self
                    .duration_ms
                    .map(|d| d.saturating_sub(self.position_ms))
                    .unwrap_or(0);
                self.emit(CoreEvent::SleepTimerChanged(Some(left)));
            }
        }
    }

    fn on_sleep_fired(&mut self) {
        self.sleep = SleepState::Off;
        self.sink.send(PlayerCommand::Pause);
        self.emit(CoreEvent::SleepTimerChanged(None));
    }

    // ---- track flow -----------------------------------------------------------------------

    /// Skips to the next queue track and loads it (stops at the end of the queue).
    fn advance(&mut self) {
        // Manual skips (and unplayable-track skips) ignore Repeat One.
        match self.queue.skip() {
            Some(_) => self.enter_current(true),
            None => {
                self.sink.send(PlayerCommand::Stop);
                self.state = PlaybackState::Stopped;
                self.emit_now_playing();
            }
        }
    }

    /// The queue's current track just became the playing one: reset per-track state, announce
    /// it, fetch lyrics, and (if `load`) resolve and load its stream.
    fn enter_current(&mut self, load: bool) {
        self.enter_current_with(load, true);
    }

    fn enter_current_with(&mut self, load: bool, autoplay: bool) {
        let Some(track) = self.queue.current().cloned() else {
            return;
        };
        self.paused_resolve = false;
        self.pending_play = false;
        // Normally already flushed with a precise reason by the caller.
        self.finish_listen(EndedReason::Skipped);
        self.listen = Some(ListenSession {
            track: track.clone(),
            started_at_ms: flowy_store::unix_now_ms(),
            utc_offset_min: flowy_store::local_utc_offset_min(),
            acc: ListenAccumulator::default(),
            // Previews (playlist import) never reach the listening statistics.
            private: self.private_session || self.preview.is_some(),
            audible: false,
        });
        self.track_gen += 1;
        self.load_gen += 1;
        self.position_ms = 0;
        self.pending_seek = None;
        self.last_pos = 0;
        self.listened_ms = 0;
        self.recorded = false;
        self.duration_ms = track.duration_ms;
        self.near_end_seen = false;
        self.preload_key = None;
        self.preload_epoch += 1;
        self.preload_targets = Default::default();
        let autoplay = autoplay && !self.restored_awaiting_play;
        self.last_active = if autoplay {
            PlaybackState::Playing
        } else {
            self.state = PlaybackState::Paused;
            PlaybackState::Paused
        };
        self.liked = self
            .store
            .is_liked(&track.provider, &track.id)
            .unwrap_or(false);
        self.emit_now_playing();
        self.emit_queue();
        self.emit(CoreEvent::Lyrics(None));
        self.spawn_lyrics(track.clone());
        let preload_disk = self.preload_disk.take();
        self.disk_load = preload_disk.filter(|(k, _)| !load && *k == track_key(&track));
        self.engine_ready = !load;
        self.expiries = 0;
        self.played_since_expiry = 0;
        self.ttfa = Some((Instant::now(), "önyüklü"));
        if load {
            self.start_load(track, 0, autoplay);
        }
    }

    fn take_resolved(&mut self, track: &Track) -> Option<AudioStream> {
        let key = track_key(track);
        self.resolved_ahead
            .iter_mut()
            .find(|entry| entry.as_ref().is_some_and(|(k, _)| *k == key))
            .and_then(Option::take)
            .map(|(_, stream)| stream)
            .filter(|stream| stream.expires_at.is_none_or(|t| t > now_unix()))
    }

    /// Sends the engine a load (through the cache entry `key` if any). A seek made while the
    /// track was resolving wins over `start_ms`, and a restored queue never starts by itself.
    fn dispatch_load(
        &mut self,
        stream: AudioStream,
        key: Option<CacheKey>,
        start_ms: u64,
        autoplay: bool,
    ) {
        // The load reaches the engine now: a later Play goes straight to it.
        self.paused_resolve = false;
        let start_ms = self.pending_seek.map_or(start_ms, |(_, ms)| ms);
        let autoplay = autoplay && !self.restored_awaiting_play;
        match key {
            Some(key) => self.sink.send(PlayerCommand::LoadCached {
                stream,
                key,
                start_ms,
                autoplay,
            }),
            None => self.sink.send(PlayerCommand::Load {
                stream,
                start_ms,
                autoplay,
            }),
        }
        if let Some((id, ms)) = self.pending_seek {
            self.sink.send(PlayerCommand::SeekTracked { ms, id });
        }
    }

    /// Loads `track`: straight from a complete cache file (no network at all), else with a
    /// still-valid memoized stream URL, else after resolving one.
    fn start_load(&mut self, track: Track, start_ms: u64, autoplay: bool) {
        if let Some(m) = self.media.clone()
            && let Some(hit) = m.lookup(&track)
        {
            self.ttfa = Some((Instant::now(), "disk"));
            m.touch(&hit.key);
            self.disk_load = Some((track_key(&track), hit.key.clone()));
            self.dispatch_load(hit.stream(), Some(hit.key), start_ms, autoplay);
            return;
        }
        self.disk_load = None;
        if let Some(stream) = self
            .take_resolved(&track)
            .or_else(|| self.memo_take(&track))
        {
            self.ttfa = Some((Instant::now(), "ağ, önceden çözülmüş"));
            self.send_load(&track, stream, start_ms, autoplay);
            return;
        }
        // Known to be offline: go straight to the next cached track instead of waiting for
        // a resolve that cannot work.
        if self.known_offline() && self.skip_to_cached(autoplay) {
            return;
        }
        self.ttfa = Some((Instant::now(), "ağ"));
        self.spawn_resolve(track, start_ms, autoplay);
    }

    /// A resolve failed for lack of connection within the last [`OFFLINE_RECHECK`].
    fn known_offline(&self) -> bool {
        self.offline_since
            .is_some_and(|t| t.elapsed() < OFFLINE_RECHECK)
    }

    /// Short while offline is known; the full timeout again after [`OFFLINE_RECHECK`], so a
    /// slow but working connection is not mistaken for none for long.
    fn resolve_timeout(&self) -> Duration {
        if self.known_offline() {
            OFFLINE_RESOLVE_TIMEOUT
        } else {
            RESOLVE_TIMEOUT
        }
    }

    fn set_online(&mut self) {
        self.offline_since = None;
        self.offline_notified = false;
        self.reset_unclear();
    }

    fn reset_unclear(&mut self) {
        self.unclear_failures = 0;
        self.unclear_since = None;
        self.unclear_tracks.clear();
    }

    /// Records a failed resolve: a network error means offline at once; a timeout or an
    /// internal error (rustypipe panics when offline) only when it happens twice in a row, so
    /// one bad track does not hide the others for a minute.
    ///
    /// The count covers two different tracks within [`OFFLINE_RECHECK`]; any other kind of
    /// error (the provider answered) starts it over.
    fn note_resolve_failure(&mut self, kind: ErrorKind, track: &Track) {
        match kind {
            ErrorKind::Network => self.offline_since = Some(Instant::now()),
            ErrorKind::Timeout | ErrorKind::Internal => {
                if self
                    .unclear_since
                    .is_some_and(|t| t.elapsed() >= OFFLINE_RECHECK)
                {
                    self.reset_unclear();
                }
                let key = track_key(track);
                if self.unclear_tracks.contains(&key) {
                    return;
                }
                self.unclear_tracks.push(key);
                self.unclear_since.get_or_insert_with(Instant::now);
                self.unclear_failures += 1;
                if self.unclear_failures >= 2 {
                    self.offline_since = Some(Instant::now());
                }
            }
            _ => self.reset_unclear(),
        }
    }

    /// Cache key of a resolved stream when played tracks are cached.
    fn cache_key(&self, track: &Track, stream: &AudioStream) -> Option<CacheKey> {
        let m = self.media.as_ref().filter(|m| m.enabled())?;
        let key = CacheKey::new(&track.provider, &track.id, &format_of(&stream.url));
        // A corrupt file that is still open would be read again: play without the cache.
        m.usable(&key.stem()).then_some(key)
    }

    fn send_load(&mut self, track: &Track, stream: AudioStream, start_ms: u64, autoplay: bool) {
        let key = self.cache_key(track, &stream);
        self.dispatch_load(stream, key, start_ms, autoplay);
    }

    fn send_preload(&mut self, track: &Track, stream: AudioStream) {
        match self.cache_key(track, &stream) {
            Some(key) => self.sink.send(PlayerCommand::PreloadCached { stream, key }),
            None => self.sink.send(PlayerCommand::Preload { stream }),
        }
        self.preload_key = Some(track_key(track));
    }

    fn memo_fresh(stream: &AudioStream, at: Instant) -> bool {
        match stream.expires_at {
            Some(exp) => exp - now_unix() > MEMO_MARGIN_SECS,
            None => at.elapsed() < MEMO_UNDATED,
        }
    }

    /// A memoized, still-valid stream of `track` (used once).
    fn memo_take(&mut self, track: &Track) -> Option<AudioStream> {
        let (stream, at) = self.memo.remove(&track_key(track))?;
        Self::memo_fresh(&stream, at).then_some(stream)
    }

    fn memo_put(&mut self, track: &Track, stream: AudioStream) {
        self.memo.retain(|_, (s, at)| Self::memo_fresh(s, *at));
        if self.memo.len() >= MEMO_MAX
            && let Some(oldest) = self
                .memo
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
        {
            self.memo.remove(&oldest);
        }
        self.memo.insert(track_key(track), (stream, Instant::now()));
    }

    /// Once the current track plays steadily, resolves the next track(s) and fetches their
    /// first chunk into the cache (also warming the connection to their host).
    fn maybe_prefetch(&mut self, ms: u64) {
        let Some(media) = self.media.clone() else {
            return;
        };
        if self.prefetched_gen == self.track_gen
            || ms < PREFETCH_AFTER_MS
            || self.buffering
            || self.state != PlaybackState::Playing
            || self.sleep == SleepState::EndOfTrack
        {
            return;
        }
        self.prefetched_gen = self.track_gen;
        let count = media.prefetch_mode().count();
        let current = self.queue.current().map(track_key);
        let upcoming: Vec<Track> = self
            .queue
            .upcoming()
            .into_iter()
            .filter(|t| Some(track_key(t)) != current)
            .take(count)
            .collect();
        let offline = self.known_offline();
        let timeout = self.resolve_timeout();
        for t in upcoming {
            if media.lookup(&t).is_some() || offline {
                continue;
            }
            if let Some((s, at)) = self.memo.get(&track_key(&t))
                && Self::memo_fresh(s, *at)
            {
                let stream = s.clone();
                let key = self.cache_key(&t, &stream);
                self.sink.send(PlayerCommand::Prefetch { stream, key });
                continue;
            }
            let src = self.audio_src.clone();
            let tx = self.internal_tx.clone();
            let generation = self.track_gen;
            tokio::spawn(async move {
                let t2 = t.clone();
                let result =
                    guarded(async move { with_timeout(timeout, src.resolve_streams(&t2)).await })
                        .await;
                let _ = tx.send(Internal::Prefetched {
                    generation,
                    track: t,
                    result,
                });
            });
        }
    }

    /// Offline: skips ahead to the next track that is fully cached. False if there is none.
    /// `autoplay` false: the skip comes from a paused load; the cached track loads paused.
    fn skip_to_cached(&mut self, autoplay: bool) -> bool {
        let Some(media) = self.media.clone() else {
            return false;
        };
        let mut probe = self.queue.clone();
        let limit = probe.upcoming().len() + 1;
        let mut found = false;
        for _ in 0..limit {
            match probe.skip() {
                Some(t) if media.lookup(&t).is_some() => {
                    found = true;
                    break;
                }
                Some(_) => {}
                None => break,
            }
        }
        if !found {
            return false;
        }
        self.finish_listen(EndedReason::Error);
        if !self.offline_notified {
            self.offline_notified = true;
            self.toast(OFFLINE_SKIP_MESSAGE);
        }
        self.queue = probe;
        self.enter_current_with(true, autoplay);
        true
    }

    fn spawn_resolve(&mut self, track: Track, start_ms: u64, autoplay: bool) {
        self.paused_resolve = !autoplay;
        self.pending_play = false;
        let src = self.audio_src.clone();
        let tx = self.internal_tx.clone();
        let epoch = self.load_gen;
        let timeout = self.resolve_timeout();
        tokio::spawn(async move {
            let t2 = track.clone();
            let result =
                guarded(async move { with_timeout(timeout, src.resolve_streams(&t2)).await }).await;
            let _ = tx.send(Internal::Resolved {
                epoch,
                track,
                start_ms,
                autoplay,
                result,
            });
        });
    }

    fn spawn_lyrics(&self, track: Track) {
        let p = self.lyrics.clone();
        let tx = self.internal_tx.clone();
        let epoch = self.track_gen;
        tokio::spawn(async move {
            let lyrics =
                guarded(async move { with_timeout(LYRICS_TIMEOUT, p.lyrics(&track)).await })
                    .await
                    .ok()
                    .flatten();
            let _ = tx.send(Internal::Lyrics { epoch, lyrics });
        });
    }

    fn snapshot_queue(&self) -> Option<crate::state::QueueSnapshot> {
        let (queue, position_ms) = match &self.preview {
            Some(snap) => (&snap.queue, snap.position_ms),
            None => (&self.queue, self.snapshot_position()),
        };
        let current = queue.current()?.clone();
        let mut tracks = vec![current];
        tracks.extend(queue.upcoming());
        Some(crate::state::QueueSnapshot {
            tracks,
            source: queue.source().cloned().unwrap_or(QueueSource::Single),
            position_ms,
        })
    }

    fn clear_preload(&mut self) {
        self.preload_epoch += 1;
        self.preload_key = None;
        self.preload_targets = Default::default();
        self.resolved_ahead = Default::default();
        self.preload_disk = None;
        self.sink.send(PlayerCommand::ClearPreload);
    }

    fn request_preload(&mut self) {
        if !self.near_end_seen
            || self.restored_awaiting_play
            || self.sleep == SleepState::EndOfTrack
        {
            return;
        }
        let count = match self.preload_mode {
            PreloadMode::Off => 0,
            PreloadMode::UrlOnly | PreloadMode::FirstChunk => 1,
            PreloadMode::TwoTracks => 2,
        };
        for slot in 0..count {
            let Some(next) = self.queue.peek_ahead(slot) else {
                break;
            };
            let key = track_key(&next);
            if self.preload_targets.iter().flatten().any(|k| *k == key) {
                continue;
            }
            self.preload_targets[slot] = Some(key.clone());
            // A complete cache file needs no stream URL: only the engine's next slot uses it.
            if let Some(m) = self.media.clone()
                && let Some(hit) = m.lookup(&next)
            {
                if slot == 0 && self.preload_mode != PreloadMode::UrlOnly {
                    m.touch(&hit.key);
                    self.preload_disk = Some((key.clone(), hit.key.clone()));
                    self.sink.send(PlayerCommand::PreloadCached {
                        stream: hit.stream(),
                        key: hit.key,
                    });
                    self.preload_key = Some(key);
                }
                continue;
            }
            if let Some(stream) = self.take_resolved(&next).or_else(|| self.memo_take(&next)) {
                self.preload_resolved(slot, &next, stream);
                continue;
            }
            if self.known_offline() {
                continue; // TrackEnded then skips to the next cached track
            }
            let src = self.audio_src.clone();
            let tx = self.internal_tx.clone();
            let epoch = self.preload_epoch;
            let timeout = self.resolve_timeout();
            tokio::spawn(async move {
                let t2 = next.clone();
                let result =
                    guarded(async move { with_timeout(timeout, src.resolve_streams(&t2)).await })
                        .await;
                let _ = tx.send(Internal::Preload {
                    epoch,
                    slot,
                    track: next,
                    result,
                });
            });
        }
    }

    fn preload_resolved(&mut self, slot: usize, track: &Track, stream: AudioStream) {
        if self.preload_mode != PreloadMode::UrlOnly {
            let cache = self.cache_key(track, &stream);
            if slot == 0 {
                self.send_preload(track, stream.clone());
            } else {
                let stream = stream.clone();
                self.sink.send(match cache {
                    Some(key) => PlayerCommand::PrimeCached { stream, key },
                    None => PlayerCommand::Prime { stream },
                });
            }
        }
        self.resolved_ahead[slot] = Some((track_key(track), stream));
    }

    /// The upcoming list changed: tell the UI and fix the engine's preload slot if needed.
    fn queue_mutated(&mut self) {
        self.emit_queue();
        if self.preload_targets.iter().enumerate().any(|(i, target)| {
            target.is_some() && *target != self.queue.peek_ahead(i).as_ref().map(track_key)
        }) {
            self.clear_preload();
        }
        self.request_preload();
    }

    fn on_unplayable(&mut self) {
        self.on_unplayable_with(true);
    }

    /// `autoplay` false: the failed load was a paused one (restored queue); the next track is
    /// loaded paused too, nothing starts playing by itself.
    fn on_unplayable_with(&mut self, autoplay: bool) {
        self.finish_listen(EndedReason::Error);
        self.skips += 1;
        if self.skips >= MAX_SKIPS {
            // One summary at the cap (the run's earlier skips stayed silent).
            self.toast("Çalınabilir şarkı bulunamadı");
            self.sink.send(PlayerCommand::Stop);
            self.engine_ready = false;
            self.state = PlaybackState::Stopped;
            self.emit_now_playing();
            return;
        }
        // Only the first skip of a run is announced.
        if self.skips == 1 {
            self.toast("Bu şarkı çalınamadı, sıradakine geçiliyor");
        }
        match self.queue.skip() {
            Some(_) => self.enter_current_with(true, autoplay),
            None => {
                self.sink.send(PlayerCommand::Stop);
                self.state = PlaybackState::Stopped;
                self.emit_now_playing();
            }
        }
    }

    // ---- engine events --------------------------------------------------------------------

    fn on_player(&mut self, ev: PlayerEvent) {
        if !self.engine_ready
            && matches!(
                ev,
                PlayerEvent::State(PlaybackState::Stopped)
                    | PlayerEvent::Position { .. }
                    | PlayerEvent::PositionAfterSeek { .. }
                    | PlayerEvent::NearEnd { .. }
                    | PlayerEvent::TrackEnded
                    | PlayerEvent::StreamExpired { .. }
                    | PlayerEvent::Error(_)
            )
        {
            return;
        }
        match ev {
            PlayerEvent::State(s) => {
                self.state = s;
                if s != PlaybackState::Stopped {
                    self.last_active = s;
                }
                self.emit_now_playing();
            }
            PlayerEvent::Position { ms, duration_ms } => self.on_position(ms, duration_ms),
            PlayerEvent::PositionAfterSeek {
                id,
                ms,
                duration_ms,
            } => {
                if self.pending_seek.is_some_and(|(pending, _)| pending == id) {
                    self.pending_seek = None;
                }
                self.on_position(ms, duration_ms);
            }
            PlayerEvent::NearEnd { .. } => {
                self.near_end_seen = true;
                self.request_preload();
            }
            PlayerEvent::TrackEnded => self.on_track_ended(),
            PlayerEvent::StreamExpired { at_ms } => {
                let Some(track) = self.queue.current().cloned() else {
                    return;
                };
                self.memo.remove(&track_key(&track));
                self.load_gen += 1;
                self.clear_preload();
                self.engine_ready = false;
                self.near_end_seen = false;
                self.last_pos = at_ms;
                self.position_ms = at_ms;
                let autoplay = self.last_active != PlaybackState::Paused;
                self.paused_resolve = !autoplay || self.restored_awaiting_play;
                // A persistent 403/410 must not hammer the server: back off, then give up.
                let Some(&delay) = EXPIRY_BACKOFF.get(self.expiries) else {
                    self.on_unplayable();
                    return;
                };
                self.expiries += 1;
                self.played_since_expiry = 0;
                let tx = self.internal_tx.clone();
                let epoch = self.load_gen;
                tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    let _ = tx.send(Internal::RetryResolve {
                        epoch,
                        track,
                        at_ms,
                        autoplay,
                    });
                });
            }
            PlayerEvent::Error(msg) => {
                // A complete cache file that fails to open or decode is corrupt: drop it and
                // fetch the track again instead of skipping it on every play. A device error
                // says nothing about the file.
                let device = msg.starts_with(DEVICE_ERROR_PREFIX);
                if !device
                    && let Some((k, key)) = self.disk_load.take()
                    && let Some(track) = self.queue.current().cloned()
                    && track_key(&track) == k
                    && let Some(m) = self.media.clone()
                {
                    // Only a corrupt file is dropped; an unreadable one stays on disk.
                    let io_error = msg.starts_with(IO_ERROR_PREFIX);
                    m.playback_failed(&key.provider, &key.track_id, &key.stem(), io_error);
                    self.load_gen += 1;
                    self.engine_ready = false;
                    let at = self.position_ms;
                    self.start_load(track, at, true);
                    return;
                }
                // The engine stopped on this track; skip it like an unplayable one.
                if self.queue.current().is_some() {
                    self.on_unplayable();
                }
            }
            PlayerEvent::LoadStarted => self.engine_ready = true,
            PlayerEvent::PreloadFailed(_) => {
                // The engine's next slot is empty; the current track is fine. TrackEnded loads
                // the next track normally.
                self.preload_key = None;
            }
            PlayerEvent::Buffering(on) => self.buffering = on,
            PlayerEvent::DeviceChanged => {}
        }
    }

    fn on_position(&mut self, ms: u64, duration_ms: Option<u64>) {
        // Real playback progress ends a run of failed tracks.
        self.skips = 0;
        if ms >= self.last_pos && ms - self.last_pos <= MAX_LISTEN_STEP_MS {
            self.listened_ms += ms - self.last_pos;
            self.played_since_expiry += ms - self.last_pos;
            if self.played_since_expiry >= EXPIRY_RESET_MS {
                self.expiries = 0;
            }
        }
        self.last_pos = ms;
        self.position_ms = ms;
        if duration_ms.is_some() {
            self.duration_ms = duration_ms;
        }
        self.maybe_record();
        if let Some((at, source)) = self.ttfa.take()
            && std::env::var_os("FLOWY_TIMING").is_some()
        {
            eprintln!(
                "[ölçüm] ilk sese kadar {} ms ({source})",
                at.elapsed().as_millis()
            );
        }
        self.maybe_prefetch(ms);
        if self
            .media
            .as_ref()
            .is_some_and(|m| m.audio_cache().take_disk_full())
            && self
                .disk_full_notice
                .is_none_or(|t| t.elapsed() >= DISK_FULL_NOTICE_EVERY)
        {
            self.disk_full_notice = Some(Instant::now());
            self.toast("Disk dolu: çalınan şarkılar önbelleğe alınamıyor");
        }
        self.emit(CoreEvent::Position {
            ms,
            duration_ms: self.duration_ms,
        });
    }

    /// Updates the listened-time accumulator from the current playback state.
    fn sync_listen(&mut self) {
        let running = self.state == PlaybackState::Playing && !self.buffering && self.engine_ready;
        let now = (self.clock)();
        if let Some(s) = &mut self.listen {
            if running && !s.audible {
                // The listen starts when it is first heard, not when the track became
                // current (it may sit paused for hours, e.g. after an end-of-track timer).
                s.audible = true;
                s.started_at_ms = flowy_store::unix_now_ms();
                s.utc_offset_min = flowy_store::local_utc_offset_min();
            }
            s.acc.set_running(running, now);
        }
    }

    /// Ends the current listen instance and records it (unless private, disabled or too
    /// short). Idempotent: a second call finds no session.
    fn finish_listen(&mut self, reason: EndedReason) {
        let Some(s) = self.listen.take() else {
            return;
        };
        if s.private || self.private_session {
            return;
        }
        let duration = s.track.duration_ms.or(self.duration_ms);
        let listened = s.listened_ms((self.clock)(), duration);
        if listened < flowy_store::MIN_LISTEN_MS {
            return;
        }
        let mut ev = ListenEvent::from_track(
            &s.track,
            listened,
            s.started_at_ms,
            reason,
            s.utc_offset_min,
        );
        ev.duration_ms = duration;
        // Synchronous like the other store writes; this runs on the core thread, not the UI's.
        let _ = self.store.record_listen(ev);
    }

    fn maybe_record(&mut self) {
        if self.recorded || self.private_session || self.preview.is_some() {
            return;
        }
        if crate::listen::listen_complete(self.listened_ms, self.duration_ms) {
            if let Some(t) = self.queue.current() {
                let _ = self.store.record_play(t, now_unix());
            }
            self.recorded = true;
        }
    }

    fn on_track_ended(&mut self) {
        self.finish_listen(EndedReason::Completed);
        if self.sleep == SleepState::EndOfTrack {
            self.sleep = SleepState::Off;
            self.sink.send(PlayerCommand::Pause);
            self.emit(CoreEvent::SleepTimerChanged(None));
            // The next track becomes current but is not loaded; Play loads it. If a preload had
            // already been sent, the engine swapped to it and holds it paused.
            let preloaded = self
                .queue
                .peek_next()
                .is_some_and(|t| self.preload_key.as_deref() == Some(track_key(&t).as_str()));
            if self.queue.next().is_some() {
                self.enter_current(false);
                self.state = if preloaded {
                    PlaybackState::Paused
                } else {
                    PlaybackState::Stopped
                };
                self.emit_now_playing();
            }
            return;
        }
        let Some(next) = self.queue.peek_next() else {
            // End of the queue: the engine stops by itself.
            self.state = PlaybackState::Stopped;
            self.emit_now_playing();
            return;
        };
        let preloaded = self.preload_key.as_deref() == Some(track_key(&next).as_str());
        self.queue.next();
        // A preloaded track is already playing in the engine (gapless); otherwise load it.
        self.enter_current(!preloaded);
    }

    // ---- async results --------------------------------------------------------------------

    fn on_internal(&mut self, i: Internal) {
        match i {
            Internal::Resolved {
                epoch,
                track,
                start_ms,
                autoplay,
                result,
            } => {
                if epoch != self.load_gen {
                    return;
                }
                if let Err(e) = &result {
                    self.note_resolve_failure(e.kind, &track);
                }
                // A Play pressed while this paused load was resolving starts it now.
                let autoplay = (autoplay || std::mem::take(&mut self.pending_play))
                    && !self.restored_awaiting_play;
                self.paused_resolve = false;
                match result {
                    Ok(streams) => match pick_stream(streams) {
                        Some(stream) => {
                            self.set_online();
                            self.send_load(&track, stream, start_ms, autoplay);
                        }
                        None => self.on_unplayable_with(autoplay),
                    },
                    // Offline (or the provider is unreachable): jump to the next track that
                    // plays from the disk cache instead of stopping or skipping one by one.
                    // `Internal` is ambiguous: rustypipe panics when offline, so it counts too.
                    Err(e)
                        if matches!(
                            e.kind,
                            ErrorKind::Network | ErrorKind::Timeout | ErrorKind::Internal
                        ) && self.skip_to_cached(autoplay) => {}
                    // A provider panic is treated like an unplayable track: skip (capped by
                    // MAX_SKIPS) instead of leaving the track paused with no duration.
                    Err(e)
                        if matches!(
                            e.kind,
                            ErrorKind::NotFound | ErrorKind::Unavailable | ErrorKind::Internal
                        ) =>
                    {
                        self.on_unplayable_with(autoplay)
                    }
                    Err(_) => {
                        // A failed re-resolve after stream expiry ends a partly heard track.
                        self.finish_listen(EndedReason::Error);
                        // Do not leave the previous track playing under the new title; the new
                        // track stays selected so Play retries.
                        self.sink.send(PlayerCommand::Stop);
                        self.engine_ready = false;
                        self.state = PlaybackState::Stopped;
                        self.emit_now_playing();
                        self.toast("Şarkı yüklenemedi, bağlantını kontrol et");
                    }
                }
            }
            Internal::Preload {
                epoch,
                slot,
                track,
                result,
            } => {
                let key = track_key(&track);
                if epoch != self.preload_epoch
                    || self.preload_mode == PreloadMode::Off
                    || self.sleep == SleepState::EndOfTrack
                    || self
                        .queue
                        .peek_ahead(slot)
                        .as_ref()
                        .map(track_key)
                        .as_deref()
                        != Some(key.as_str())
                {
                    return;
                }
                if let Err(e) = &result {
                    self.note_resolve_failure(e.kind, &track);
                }
                if let Ok(streams) = result
                    && let Some(stream) = pick_stream(streams)
                {
                    self.set_online();
                    self.preload_resolved(slot, &track, stream);
                }
            }
            Internal::Prefetched {
                generation,
                track,
                result,
            } => {
                if generation != self.track_gen {
                    return;
                }
                if let Err(e) = &result {
                    self.note_resolve_failure(e.kind, &track);
                }
                if let Ok(streams) = result
                    && let Some(stream) = pick_stream(streams)
                {
                    self.set_online();
                    let key = self.cache_key(&track, &stream);
                    self.memo_put(&track, stream.clone());
                    self.sink.send(PlayerCommand::Prefetch { stream, key });
                }
            }
            Internal::Lyrics { epoch, lyrics } => {
                if epoch == self.track_gen {
                    self.emit(CoreEvent::Lyrics(lyrics));
                }
            }
            Internal::RetryResolve {
                epoch,
                track,
                at_ms,
                autoplay,
            } => {
                // Dropped if the user changed track (or another load started) in the meantime.
                if epoch == self.load_gen {
                    let pending_play = self.pending_play;
                    self.spawn_resolve(track, at_ms, autoplay && !self.restored_awaiting_play);
                    self.pending_play = pending_play;
                }
            }
            Internal::Radio {
                epoch,
                seed,
                result,
            } => match result {
                _ if epoch != self.radio_epoch => {}
                Ok(mut tracks) if !tracks.is_empty() => {
                    let seed_key = track_key(&seed);
                    tracks.retain(|t| track_key(t) != seed_key);
                    tracks.insert(0, seed);
                    self.on_command(AppCommand::PlayContext {
                        tracks,
                        start: 0,
                        source: QueueSource::Radio,
                    });
                }
                _ => self.toast("Radyo başlatılamadı"),
            },
        }
    }
}
