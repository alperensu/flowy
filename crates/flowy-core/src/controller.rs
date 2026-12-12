//! The playback controller: turns UI commands and audio engine events into queue moves,
//! stream resolution, history records and `CoreEvent`s.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender};
use flowy_audio::{
    AudioHandle, EQ_BANDS, EqParams, EqSettings, PlaybackState, PlayerCommand, PlayerEvent,
};
use flowy_plugin_api::{
    AudioCodec, AudioProvider, AudioStream, ErrorKind, Lyrics, LyricsProvider, MetadataProvider,
    ProviderError, ProviderResult, Track, with_timeout,
};
use flowy_store::{EndedReason, ListenEvent, Store};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::listen::{ListenAccumulator, ListenClock, ListenSession, monotonic_clock};
use crate::queue::{Queue, QueueSource, track_key};
use crate::sleep::{SLEEP_FADE_DEFAULT_SECS, SleepState, SleepTimer, clamp_fade_secs};

/// A position step larger than this is treated as a seek (positions come every ~100 ms).
const SEEK_JUMP_MS: u64 = 1000;
/// Equalizer edits are saved this long after the last change (slider drags).
const EQ_SAVE_DELAY: Duration = Duration::from_millis(400);
use crate::state::{AppCommand, AudioSettings, CoreEvent, NowPlaying};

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
    sleep_fade_secs: u32,
    eq: EqSettings,
    /// Set while an equalizer change waits to be saved.
    eq_save_at: Option<tokio::time::Instant>,
    skip_silence: bool,
    /// The sleep timer stopped playback: nothing may start playing by itself (late stream
    /// results, skips past unplayable tracks, expiry reloads) until the user plays again.
    sleep_stopped: bool,
    /// Seek generation of the last engine position: a newer one marks a jump (sleep fade
    /// re-positioning), whatever its size.
    seek_gen: u64,

    /// Bumped for every new current track (guards lyrics and preloads).
    track_gen: u64,
    /// Bumped for every Load (guards stream resolution).
    load_gen: u64,
    position_ms: u64,
    duration_ms: Option<u64>,
    last_pos: u64,
    listened_ms: u64,
    recorded: bool,
    near_end_seen: bool,
    /// Preloads sent to the engine for the current track, by id: what the engine's echoes
    /// (`CrossfadeStarted`, `PreloadDropped`, `PreloadFailed`) refer to.
    preloads: Vec<(u64, Track)>,
    /// Id of the preload in the engine's next slot (the queue's next track). Only a send or
    /// an engine event with this id changes it (besides a new current track).
    preload_slot: Option<u64>,
    /// Id of the preload the engine is crossfading into: committed, it plays next whatever
    /// the queue says, and nothing replaces it until its `TrackEnded` or `PreloadDropped`.
    incoming: Option<u64>,
    skips: u32,
    /// Expiry re-resolves used for the current track.
    expiries: usize,
    /// Playback since the last expiry reload (resets the counter at 30 s).
    played_since_expiry: u64,
    /// Bumped for every Load, expiry reload and new track (guards in-flight preloads).
    preload_epoch: u64,
    /// Last preload id sent to the engine (never reused).
    preload_seq: u64,
    /// Bumped when the user starts something new (guards late radio results).
    radio_epoch: u64,
    /// True once the engine confirmed our latest Load (its `LoadStarted`). Until then,
    /// playback events still belong to the previous track and are ignored.
    engine_ready: bool,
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
            sleep_fade_secs: SLEEP_FADE_DEFAULT_SECS,
            eq: EqSettings::default(),
            eq_save_at: None,
            skip_silence: false,
            sleep_stopped: false,
            seek_gen: 0,
            track_gen: 0,
            load_gen: 0,
            position_ms: 0,
            duration_ms: None,
            last_pos: 0,
            listened_ms: 0,
            recorded: false,
            near_end_seen: false,
            preloads: Vec::new(),
            preload_slot: None,
            incoming: None,
            skips: 0,
            expiries: 0,
            played_since_expiry: 0,
            preload_epoch: 0,
            preload_seq: 0,
            radio_epoch: 0,
            engine_ready: false,
            last_active: PlaybackState::Playing,
            buffering: false,
            listen: None,
            clock,
            preview: None,
        };
        let mut core = core;
        core.restore_audio_settings();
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
            let minutes = core.sleep.is_minutes();
            let wake = core.sleep.wake(core.sleep_fade());
            let save_at = core.eq_save_at;
            tokio::select! {
                cmd = cmd_rx.recv() => match cmd {
                    Some(AppCommand::Shutdown) | None => break,
                    Some(c) => core.on_command(c),
                },
                Some(ev) = player_rx.recv() => core.on_player(ev),
                Some(i) = internal_rx.recv() => core.on_internal(i),
                _ = async {
                    match wake {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                }, if wake.is_some() => core.on_sleep_wake(),
                _ = async {
                    match save_at {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                }, if save_at.is_some() => core.save_eq(),
                // Re-sent every second (also while paused, when it stands still) so the UI's
                // local countdown stays in step with played time.
                _ = tick.tick(), if minutes => {
                    core.emit(CoreEvent::SleepTimerChanged(core.sleep.remaining_ms()));
                }
            }
            core.sync_listen();
            core.sync_sleep();
        }
        // Quit (Shutdown or every handle dropped): save pending settings, flush the listen.
        core.save_eq();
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
        if matches!(
            cmd,
            AppCommand::PlayContext { .. }
                | AppCommand::PlayTrack(_)
                | AppCommand::Next
                | AppCommand::Prev
                | AppCommand::TogglePlay
                | AppCommand::StartRadio(_)
                | AppCommand::Preview(_)
        ) {
            // The user plays again: the sleep-timer stop no longer applies.
            self.sleep_stopped = false;
        }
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
                self.preview = None;
                self.finish_listen(EndedReason::Skipped);
                self.radio_epoch += 1;
                self.queue.set_context(tracks, start, source);
                self.skips = 0;
                self.enter_current(true);
            }
            AppCommand::PlayTrack(t) => {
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
                    self.sink.send(PlayerCommand::Seek(0));
                } else if self.queue.prev().is_some() {
                    self.finish_listen(EndedReason::Skipped);
                    self.skips = 0;
                    self.enter_current(true);
                } else {
                    self.sink.send(PlayerCommand::Seek(0));
                }
            }
            AppCommand::TogglePlay => match self.state {
                PlaybackState::Playing => self.sink.send(PlayerCommand::Pause),
                PlaybackState::Paused => self.sink.send(PlayerCommand::Play),
                PlaybackState::Stopped => {
                    if self.queue.current().is_some() {
                        // A manual retry starts a fresh run of skips.
                        self.skips = 0;
                        self.enter_current(true);
                    }
                }
            },
            AppCommand::Seek(ms) => self.sink.send(PlayerCommand::Seek(ms)),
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
                self.preview = None;
                self.start_radio(seed)
            }
            AppCommand::Preview(t) => {
                if self.preview.is_none() {
                    self.preview = Some(PreviewSnapshot {
                        queue: self.queue.clone(),
                        position_ms: self.position_ms,
                    });
                }
                self.finish_listen(EndedReason::Skipped);
                self.radio_epoch += 1;
                self.queue.set_context(vec![t], 0, QueueSource::Single);
                self.skips = 0;
                self.enter_current(true);
            }
            AppCommand::EndPreview => self.end_preview(),
            AppCommand::ToggleLike(t) => self.toggle_like(t),
            AppCommand::SetPrivateSession(on) => {
                self.private_session = on;
                if on && let Some(s) = &mut self.listen {
                    s.private = true;
                }
                self.emit_now_playing();
            }
            AppCommand::SetSleepTimer(t) => self.set_sleep(t),
            AppCommand::SetSleepFadeSecs(secs) => {
                self.sleep_fade_secs = clamp_fade_secs(secs);
                if self
                    .store
                    .set(flowy_store::keys::SLEEP_FADE_SECS, &self.sleep_fade_secs)
                    .is_err()
                {
                    self.toast("Ses ayarı kaydedilemedi");
                }
                self.emit_audio_settings();
            }
            AppCommand::SetEqEnabled(on) => {
                self.eq.enabled = on;
                self.apply_eq();
            }
            AppCommand::SetEqPreset(id) => {
                if let Some(eq) = self.eq.select(&id) {
                    self.eq = eq;
                    self.apply_eq();
                }
            }
            AppCommand::SetEqBand { band, gain_db } => {
                if band < EQ_BANDS {
                    let mut curve = self.eq.curve();
                    curve.gains_db[band] = gain_db;
                    self.set_custom_curve(curve);
                }
            }
            AppCommand::SetEqPreamp(db) => {
                let mut curve = self.eq.curve();
                curve.preamp_db = db;
                self.set_custom_curve(curve);
            }
            AppCommand::SetSkipSilence(on) => {
                self.skip_silence = on;
                self.sink.send(PlayerCommand::SetSkipSilence(on));
                if self
                    .store
                    .set(flowy_store::keys::AUDIO_SKIP_SILENCE, &on)
                    .is_err()
                {
                    self.toast("Ses ayarı kaydedilemedi");
                }
                self.emit_audio_settings();
            }
            AppCommand::RequestAudioSettings => self.emit_audio_settings(),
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
        let Some(track) = self.queue.current().cloned() else {
            self.listen = None;
            self.track_gen += 1;
            self.load_gen += 1;
            self.preload_epoch += 1;
            self.reset_preload();
            self.engine_ready = false;
            self.position_ms = 0;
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

    // ---- audio settings -------------------------------------------------------------------

    /// Loads the persisted audio settings and sends the non-default ones to the engine.
    fn restore_audio_settings(&mut self) {
        use flowy_store::keys;
        if let Some(eq) = self.store.get::<EqSettings>(keys::AUDIO_EQ) {
            self.eq = eq.sanitized();
        }
        if let Some(secs) = self.store.get::<u32>(keys::SLEEP_FADE_SECS) {
            self.sleep_fade_secs = clamp_fade_secs(secs);
        }
        self.skip_silence = self
            .store
            .get::<bool>(keys::AUDIO_SKIP_SILENCE)
            .unwrap_or(false);
        let params = self.eq.params();
        if !params.is_flat() {
            self.sink.send(PlayerCommand::SetEqualizer(params));
        }
        if self.skip_silence {
            self.sink.send(PlayerCommand::SetSkipSilence(true));
        }
    }

    fn audio_settings(&self) -> AudioSettings {
        AudioSettings {
            eq: self.eq.clone(),
            skip_silence: self.skip_silence,
            sleep_fade_secs: self.sleep_fade_secs,
        }
    }

    fn emit_audio_settings(&self) {
        self.emit(CoreEvent::AudioSettings(self.audio_settings()));
    }

    /// A manual tweak: the curve becomes the user's own ("Özel") and is enabled.
    fn set_custom_curve(&mut self, curve: EqParams) {
        self.eq = EqSettings::custom(curve);
        self.apply_eq();
    }

    /// Sends the equalizer to the engine, tells the UI and schedules a save (one write
    /// per burst of changes).
    fn apply_eq(&mut self) {
        self.eq = std::mem::take(&mut self.eq).sanitized();
        self.sink
            .send(PlayerCommand::SetEqualizer(self.eq.params()));
        if self.eq_save_at.is_none() {
            self.eq_save_at = Some(tokio::time::Instant::now() + EQ_SAVE_DELAY);
        }
        self.emit_audio_settings();
    }

    /// Writes a pending equalizer change (single record: curve and custom curve together).
    fn save_eq(&mut self) {
        if self.eq_save_at.take().is_none() {
            return;
        }
        if self
            .store
            .set(flowy_store::keys::AUDIO_EQ, &self.eq)
            .is_err()
        {
            self.toast("Ekolayzer ayarı kaydedilemedi");
        }
    }

    // ---- sleep timer ----------------------------------------------------------------------

    fn sleep_fade(&self) -> Duration {
        Duration::from_secs(self.sleep_fade_secs as u64)
    }

    fn fade_ms(&self) -> u64 {
        self.sleep_fade().as_millis() as u64
    }

    /// The sleep countdown runs only while audio is actually playing.
    fn sync_sleep(&mut self) {
        let running = self.state == PlaybackState::Playing && !self.buffering;
        if self.sleep.set_running(running, tokio::time::Instant::now()) {
            // Let the UI re-anchor its countdown (it stands still while paused).
            self.emit(CoreEvent::SleepTimerChanged(self.sleep.remaining_ms()));
        }
    }

    /// Ends a running sleep fade (the engine restores the volume).
    fn cancel_sleep_fade(&mut self) {
        if self.sleep.is_fading() {
            self.sink.send(PlayerCommand::CancelFade);
        }
        match &mut self.sleep {
            SleepState::At { fading, .. } => *fading = false,
            SleepState::EndOfTrack { fade_total_ms } => *fade_total_ms = None,
            SleepState::Off => {}
        }
    }

    /// Leaves the timer off: undoes the end-of-track engine mode if it was set.
    fn clear_sleep(&mut self) {
        if self.sleep.is_end_of_track() {
            self.sink.send(PlayerCommand::SetStopAfterCurrent(false));
        }
        self.sleep = SleepState::Off;
    }

    fn set_sleep(&mut self, t: Option<SleepTimer>) {
        self.cancel_sleep_fade();
        let was_eot = self.sleep.is_end_of_track();
        let next = SleepState::from_timer(t);
        if was_eot && !next.is_end_of_track() {
            self.sink.send(PlayerCommand::SetStopAfterCurrent(false));
        }
        self.sleep = next;
        if was_eot
            && !self.sleep.is_end_of_track()
            && self.near_end_seen
            && self.engine_next().is_none()
        {
            // The preload dropped for the timer is needed again (a fresh request: results of
            // earlier ones are stale).
            self.request_preload();
        }
        match self.sleep {
            SleepState::Off => self.emit(CoreEvent::SleepTimerChanged(None)),
            SleepState::At { .. } => {
                self.sync_sleep();
                self.emit(CoreEvent::SleepTimerChanged(self.sleep.remaining_ms()))
            }
            SleepState::EndOfTrack { .. } => {
                if !was_eot {
                    // The engine drops its next track and answers `PreloadFailed`, unless that
                    // track is already crossfading in: then the timer applies to it (see
                    // `on_track_ended`). Preload results still in flight are stale.
                    self.sink.send(PlayerCommand::SetStopAfterCurrent(true));
                    self.preload_epoch += 1;
                }
                let left = self
                    .duration_ms
                    .filter(|d| *d > 0)
                    .map(|d| d.saturating_sub(self.position_ms))
                    .unwrap_or(0);
                self.emit(CoreEvent::SleepTimerChanged(Some(left)));
                // Already inside the fade window: start now.
                self.end_of_track_fade(self.position_ms, self.position_ms, false);
            }
        }
    }

    /// The fade start or the (safety) deadline of a minutes timer was reached.
    fn on_sleep_wake(&mut self) {
        let now = tokio::time::Instant::now();
        if let SleepState::At {
            left,
            since,
            fading: false,
        } = self.sleep
            && let Some(rem) = self.sleep.remaining(now)
            && !rem.is_zero()
        {
            let left_ms = rem.as_millis().min(u32::MAX as u128) as u32;
            let total_ms = (self.fade_ms() as u32).max(left_ms);
            self.sink.send(PlayerCommand::FadeOut {
                left_ms,
                total_ms,
                pause_when_done: true,
            });
            self.sleep = SleepState::At {
                left,
                since,
                fading: true,
            };
            return;
        }
        self.on_sleep_fired();
    }

    /// Stops playback for the sleep timer (the fade has reached silence).
    fn on_sleep_fired(&mut self) {
        let fading = self.sleep.is_fading();
        self.clear_sleep();
        self.sink.send(PlayerCommand::Pause);
        if fading {
            // Paused at silence; the next Play fades back in.
            self.sink.send(PlayerCommand::CancelFade);
        }
        // A stream still being resolved must not start playing afterwards.
        self.sleep_stopped = true;
        self.emit(CoreEvent::SleepTimerChanged(None));
    }

    /// End-of-track timer: fade out over the last seconds of the track, as heard. `prev` is
    /// the previous position; `jumped` (a new seek generation), a step back or a large step
    /// means a seek, and the fade is re-positioned.
    fn end_of_track_fade(&mut self, prev: u64, ms: u64, jumped: bool) {
        let SleepState::EndOfTrack { fade_total_ms } = self.sleep else {
            return;
        };
        if self.engine_next().is_some() {
            // The engine still holds a next track: either its `PreloadDropped` answer to the
            // timer is on the way (it re-arms this), or that track is crossfading in and the
            // timer applies to it instead.
            return;
        }
        let Some(end) = self.duration_ms.filter(|d| *d > 0) else {
            return;
        };
        let left = end.saturating_sub(ms);
        // Positions arrive every ~100 ms: a larger step is a jump too.
        let seeked = jumped || ms < prev || ms - prev > SEEK_JUMP_MS;
        match fade_total_ms {
            None => {
                let fade_ms = self.fade_ms();
                if left > 0 && left <= fade_ms && self.state == PlaybackState::Playing {
                    // Armed inside the window (`prev == ms`): fade over what is left, no jump.
                    // Otherwise the curve is the full fade, positioned at `left`.
                    let total = if prev == ms { left } else { fade_ms };
                    self.send_eot_fade(left, total);
                }
            }
            Some(total) => {
                if seeked {
                    if left > 0 && left <= total {
                        self.send_eot_fade(left, total);
                    } else if left > total {
                        // Seeked back out of the fade window.
                        self.cancel_sleep_fade();
                    }
                }
            }
        }
    }

    fn send_eot_fade(&mut self, left: u64, total: u64) {
        self.sink.send(PlayerCommand::FadeOut {
            left_ms: left.min(u32::MAX as u64) as u32,
            total_ms: total.min(u32::MAX as u64) as u32,
            pause_when_done: false,
        });
        self.sleep = SleepState::EndOfTrack {
            fade_total_ms: Some(total),
        };
    }

    // ---- track flow -----------------------------------------------------------------------

    /// Skips to the next queue track and loads it (stops at the end of the queue).
    fn advance(&mut self) {
        // Manual skips (and unplayable-track skips) ignore Repeat One.
        match self.queue.skip() {
            Some(_) => self.enter_current(true),
            None => {
                self.sink.send(PlayerCommand::Stop);
                self.reset_preload();
                self.state = PlaybackState::Stopped;
                self.emit_now_playing();
            }
        }
    }

    /// The queue's current track just became the playing one: reset per-track state, announce
    /// it, fetch lyrics, and (if `load`) resolve and load its stream.
    fn enter_current(&mut self, load: bool) {
        let Some(track) = self.queue.current().cloned() else {
            return;
        };
        // Normally already flushed with a precise reason by the caller.
        self.finish_listen(EndedReason::Skipped);
        // An end-of-track fade belongs to the track that is being left.
        if self.sleep.is_end_of_track() {
            self.cancel_sleep_fade();
        }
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
        self.last_pos = 0;
        self.listened_ms = 0;
        self.recorded = false;
        self.duration_ms = track.duration_ms;
        self.near_end_seen = false;
        self.reset_preload();
        self.preload_epoch += 1;
        self.last_active = PlaybackState::Playing;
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
            self.spawn_resolve(track, 0, true);
        }
    }

    fn spawn_resolve(&mut self, track: Track, start_ms: u64, autoplay: bool) {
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

    /// Resolves the next track for the engine's preload slot. Every request supersedes the
    /// ones still in flight (their results are dropped), so one `NearEnd` preloads once.
    fn request_preload(&mut self) {
        // A track crossfading in is never replaced.
        if self.sleep.is_end_of_track() || self.incoming.is_some() {
            return;
        }
        self.preload_epoch += 1;
        let Some(next) = self.queue.peek_next() else {
            return;
        };
        let src = self.audio_src.clone();
        let tx = self.internal_tx.clone();
        let epoch = self.preload_epoch;
        tokio::spawn(async move {
            let result = guarded({
                let next = next.clone();
                async move { with_timeout(RESOLVE_TIMEOUT, src.resolve_streams(&next)).await }
            })
            .await;
            let _ = tx.send(Internal::Preload {
                epoch,
                track: next,
                result,
            });
        });
    }

    /// Forgets every preload (new current track, Load, Stop or expiry reload).
    fn reset_preload(&mut self) {
        self.preloads.clear();
        self.preload_slot = None;
        self.incoming = None;
    }

    /// The preload the engine will play after the current track, if any.
    fn engine_next(&self) -> Option<u64> {
        self.incoming.or(self.preload_slot)
    }

    fn preload_track(&self, id: u64) -> Option<&Track> {
        self.preloads.iter().find(|p| p.0 == id).map(|p| &p.1)
    }

    /// The engine no longer holds preload `id`; returns whether it was the one in use.
    fn forget_preload(&mut self, id: u64) -> bool {
        let mut hit = false;
        if self.preload_slot == Some(id) {
            self.preload_slot = None;
            hit = true;
        }
        if self.incoming == Some(id) {
            self.incoming = None;
            hit = true;
        }
        hit
    }

    /// Makes `t` (the track the engine moved on to) the queue's current track, even if the
    /// queue changed while it was crossfading in: it is taken out of the upcoming list.
    fn advance_to(&mut self, t: Track) {
        let key = track_key(&t);
        if self.queue.peek_next().is_some_and(|n| track_key(&n) == key) {
            self.queue.next();
            return;
        }
        match self
            .queue
            .upcoming()
            .iter()
            .position(|u| track_key(u) == key)
        {
            Some(i) => self.queue.move_upcoming(i, 0),
            None => self.queue.add_next(t),
        }
        self.queue.skip();
    }

    /// The upcoming list changed: tell the UI and fix the engine's preload slot if needed.
    fn queue_mutated(&mut self) {
        self.emit_queue();
        if self.incoming.is_some() {
            // The crossfade has begun: that track plays next; the new order applies after it.
            return;
        }
        let want = self.queue.peek_next().map(|t| track_key(&t));
        let have = self
            .preload_slot
            .and_then(|id| self.preload_track(id))
            .map(track_key);
        if have != want {
            self.preload_slot = None;
            if self.near_end_seen {
                self.request_preload();
            }
        }
    }

    fn on_unplayable(&mut self) {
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
        self.advance();
    }

    // ---- engine events --------------------------------------------------------------------

    fn on_player(&mut self, ev: PlayerEvent) {
        if !self.engine_ready
            && matches!(
                ev,
                PlayerEvent::Position { .. }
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
            PlayerEvent::Position {
                ms,
                duration_ms,
                seek_gen,
            } => self.on_position(ms, duration_ms, seek_gen),
            PlayerEvent::NearEnd { .. } => {
                self.near_end_seen = true;
                if self.engine_next().is_none() {
                    self.request_preload();
                }
            }
            PlayerEvent::TrackEnded => self.on_track_ended(),
            PlayerEvent::StreamExpired { at_ms } => {
                let Some(track) = self.queue.current().cloned() else {
                    return;
                };
                self.load_gen += 1;
                self.preload_epoch += 1;
                self.engine_ready = false;
                self.reset_preload();
                self.near_end_seen = false;
                self.last_pos = at_ms;
                self.position_ms = at_ms;
                let autoplay = self.last_active != PlaybackState::Paused;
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
            PlayerEvent::CrossfadeStarted { id } => {
                if self.preload_track(id).is_some() {
                    self.incoming = Some(id);
                    if self.preload_slot == Some(id) {
                        self.preload_slot = None;
                    }
                }
            }
            PlayerEvent::PreloadFailed { id, .. } => {
                // The current track is fine; TrackEnded loads the next track normally. Echoes
                // of older preloads are stale and change nothing.
                self.forget_preload(id);
                // End-of-track timer: the engine dropped the next track, the fade may start.
                self.end_of_track_fade(self.position_ms, self.position_ms, false);
            }
            PlayerEvent::PreloadDropped { id } => {
                // Dropped by the engine (timer, seek), not broken: preload it again when it
                // is still wanted (e.g. the timer was cancelled before this answer came).
                if self.forget_preload(id)
                    && !self.sleep.is_end_of_track()
                    && self.near_end_seen
                    && self.engine_next().is_none()
                {
                    self.request_preload();
                }
                self.end_of_track_fade(self.position_ms, self.position_ms, false);
            }
            PlayerEvent::Buffering(on) => self.buffering = on,
            PlayerEvent::DeviceChanged => {}
            PlayerEvent::FadeFinished => {
                // The minutes fade reached silence and the engine paused: the timer is done.
                if self.sleep.is_minutes() && self.sleep.is_fading() {
                    self.on_sleep_fired();
                }
            }
        }
    }

    fn on_position(&mut self, ms: u64, duration_ms: Option<u64>, seek_gen: u64) {
        let prev = self.position_ms;
        let jumped = seek_gen != self.seek_gen;
        self.seek_gen = seek_gen;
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
        self.end_of_track_fade(prev, ms, jumped);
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
        // What the engine moved on to (gapless or crossfade), whatever the queue says now.
        let moved_on = self
            .engine_next()
            .and_then(|id| self.preload_track(id))
            .cloned();
        if self.sleep.is_end_of_track() {
            let next = self.queue.peek_next();
            if let Some(t) = moved_on {
                // The timer was set during the crossfade into this track: the engine kept it
                // playing and the timer applies to its end instead.
                self.advance_to(t);
                self.enter_current(false);
                let left = self.duration_ms.filter(|d| *d > 0).unwrap_or(0);
                self.emit(CoreEvent::SleepTimerChanged(Some(left)));
                return;
            }
            let fading = self.sleep.is_fading();
            self.clear_sleep();
            self.sleep_stopped = true;
            self.sink.send(PlayerCommand::Pause);
            if fading {
                self.sink.send(PlayerCommand::CancelFade);
            }
            self.emit(CoreEvent::SleepTimerChanged(None));
            // The next track becomes current but is not loaded (the engine dropped it and
            // stopped); Play loads it.
            if next.is_some() {
                self.queue.next();
                self.enter_current(false);
                self.state = PlaybackState::Stopped;
                self.emit_now_playing();
            }
            return;
        }
        if let Some(t) = moved_on {
            // A preloaded track is already playing in the engine (gapless or crossfade).
            self.advance_to(t);
            self.enter_current(false);
            return;
        }
        if self.queue.peek_next().is_none() {
            // End of the queue: the engine stops by itself.
            self.state = PlaybackState::Stopped;
            self.emit_now_playing();
            return;
        }
        self.queue.next();
        self.enter_current(true);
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
                // After the sleep timer stopped playback nothing starts by itself.
                let autoplay = autoplay && !self.sleep_stopped;
                match result {
                    Ok(streams) => match pick_stream(streams) {
                        Some(stream) => {
                            self.sink.send(PlayerCommand::Load {
                                stream,
                                start_ms,
                                autoplay,
                            });
                        }
                        None => self.on_unplayable(),
                    },
                    // A provider panic is treated like an unplayable track: skip (capped by
                    // MAX_SKIPS) instead of leaving the track paused with no duration.
                    Err(e)
                        if matches!(
                            e.kind,
                            ErrorKind::NotFound | ErrorKind::Unavailable | ErrorKind::Internal
                        ) =>
                    {
                        self.on_unplayable()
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
                track,
                result,
            } => {
                let key = track_key(&track);
                let held = self
                    .preload_slot
                    .and_then(|id| self.preload_track(id))
                    .map(track_key);
                if epoch != self.preload_epoch
                    || self.incoming.is_some()
                    || held.as_deref() == Some(key.as_str())
                    || self.queue.peek_next().map(|t| track_key(&t)).as_deref()
                        != Some(key.as_str())
                {
                    return;
                }
                if let Ok(streams) = result
                    && let Some(stream) = pick_stream(streams)
                {
                    self.preload_seq += 1;
                    let id = self.preload_seq;
                    self.sink.send(PlayerCommand::Preload { stream, id });
                    self.preload_slot = Some(id);
                    self.preloads.push((id, track));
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
                    self.spawn_resolve(track, at_ms, autoplay);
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
                    // A late result is not a user action: keep a sleep-timer stop in force.
                    let stopped = self.sleep_stopped;
                    self.on_command(AppCommand::PlayContext {
                        tracks,
                        start: 0,
                        source: QueueSource::Radio,
                    });
                    self.sleep_stopped = stopped;
                }
                _ => self.toast("Radyo başlatılamadı"),
            },
        }
    }
}
