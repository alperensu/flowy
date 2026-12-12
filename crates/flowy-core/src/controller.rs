//! The playback controller: turns UI commands and audio engine events into queue moves,
//! stream resolution, history records and `CoreEvent`s.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender};
use flowy_audio::{AudioHandle, PlaybackState, PlayerCommand, PlayerEvent};
use flowy_plugin_api::{
    AudioCodec, AudioProvider, AudioStream, ErrorKind, Lyrics, LyricsProvider, MetadataProvider,
    ProviderError, ProviderResult, Track, with_timeout,
};
use flowy_store::{EndedReason, ListenEvent, Store};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::listen::{ListenAccumulator, ListenClock, ListenSession, monotonic_clock};
use crate::queue::{Queue, QueueSource, track_key};
use crate::sleep::{SleepState, SleepTimer};
use crate::state::{AppCommand, CoreEvent, NowPlaying, PreloadMode};

const RESOLVE_TIMEOUT: Duration = Duration::from_secs(20);
const LYRICS_TIMEOUT: Duration = Duration::from_secs(12);
const RADIO_TIMEOUT: Duration = Duration::from_secs(20);
const RECENT_WINDOW_SECS: i64 = 7 * 24 * 3600;
/// "Prev" restarts the current track when it is past this position.
const PREV_RESTART_MS: u64 = 3000;
/// History counts after this much listening, or half of the track.
const HISTORY_MS: u64 = 30_000;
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
        start_ms: u64,
        autoplay: bool,
        result: ProviderResult<Vec<AudioStream>>,
    },
    Preload {
        epoch: u64,
        slot: usize,
        key: String,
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
        let (w, handle, rx) = Self::wire(meta, audio_src, lyrics, sink, events, store, clock);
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
        );
        tokio::spawn(w.run());
        (handle, rx)
    }

    fn wire(
        meta: Arc<dyn MetadataProvider>,
        audio_src: Arc<dyn AudioProvider>,
        lyrics: Arc<dyn LyricsProvider>,
        sink: Arc<dyn AudioSink>,
        events: Receiver<PlayerEvent>,
        store: Store,
        clock: ListenClock,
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
        let core = Controller {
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

    fn emit_queue(&self) {
        self.emit(CoreEvent::QueueChanged {
            tracks: self.queue.upcoming(),
            manual: self.queue.manual_len(),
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
            AppCommand::ClearUpcoming => {
                self.queue.clear_upcoming();
                self.queue_mutated();
            }
            // Handled by the run loop.
            AppCommand::Shutdown => {}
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
        self.queue = snap.queue;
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
        self.spawn_resolve(track, snap.position_ms, false);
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
        self.spawn_resolve(track, position_ms, false);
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
        self.engine_ready = !load;
        self.expiries = 0;
        self.played_since_expiry = 0;
        if load {
            if let Some(stream) = self.take_resolved(&track) {
                self.load_stream(stream, 0, autoplay);
            } else {
                self.spawn_resolve(track, 0, autoplay);
            }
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

    fn load_stream(&self, stream: AudioStream, start_ms: u64, autoplay: bool) {
        self.sink.send(PlayerCommand::Load {
            stream,
            start_ms: self.pending_seek.map_or(start_ms, |(_, ms)| ms),
            autoplay: autoplay && !self.restored_awaiting_play,
        });
        if let Some((id, ms)) = self.pending_seek {
            self.sink.send(PlayerCommand::SeekTracked { ms, id });
        }
    }

    fn spawn_resolve(&mut self, track: Track, start_ms: u64, autoplay: bool) {
        self.paused_resolve = !autoplay;
        self.pending_play = false;
        let src = self.audio_src.clone();
        let tx = self.internal_tx.clone();
        let epoch = self.load_gen;
        tokio::spawn(async move {
            let result =
                guarded(
                    async move { with_timeout(RESOLVE_TIMEOUT, src.resolve_streams(&track)).await },
                )
                .await;
            let _ = tx.send(Internal::Resolved {
                epoch,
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
            if let Some(stream) = self.take_resolved(&next) {
                self.preload_resolved(slot, key, stream);
                continue;
            }
            let src = self.audio_src.clone();
            let tx = self.internal_tx.clone();
            let epoch = self.preload_epoch;
            tokio::spawn(async move {
                let result = guarded(async move {
                    with_timeout(RESOLVE_TIMEOUT, src.resolve_streams(&next)).await
                })
                .await;
                let _ = tx.send(Internal::Preload {
                    epoch,
                    slot,
                    key,
                    result,
                });
            });
        }
    }

    fn preload_resolved(&mut self, slot: usize, key: String, stream: AudioStream) {
        if self.preload_mode != PreloadMode::UrlOnly {
            if slot == 0 {
                self.sink.send(PlayerCommand::Preload {
                    stream: stream.clone(),
                });
                self.preload_key = Some(key.clone());
            } else {
                self.sink.send(PlayerCommand::Prime {
                    stream: stream.clone(),
                });
            }
        }
        self.resolved_ahead[slot] = Some((key, stream));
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
            PlayerEvent::Error(_) => {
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
        let half = self
            .duration_ms
            .is_some_and(|d| d > 0 && self.listened_ms * 2 >= d);
        if self.listened_ms >= HISTORY_MS || half {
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
                start_ms,
                autoplay,
                result,
            } => {
                if epoch != self.load_gen {
                    return;
                }
                // A Play pressed while this paused load was resolving starts it now.
                let autoplay = (autoplay || std::mem::take(&mut self.pending_play))
                    && !self.restored_awaiting_play;
                self.paused_resolve = false;
                match result {
                    Ok(streams) => match pick_stream(streams) {
                        Some(stream) => self.load_stream(stream, start_ms, autoplay),
                        None => self.on_unplayable_with(autoplay),
                    },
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
                key,
                result,
            } => {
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
                if let Ok(streams) = result
                    && let Some(stream) = pick_stream(streams)
                {
                    self.preload_resolved(slot, key, stream);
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
