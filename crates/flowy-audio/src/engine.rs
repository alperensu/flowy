//! The audio thread: owns the output device, the mixer and all decoding; controlled by commands.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use flowy_plugin_api::{AudioStream, NoRewrite, UrlRewriter};

use crate::beat::BeatGrid;
use crate::cache::{AudioCache, CacheKey};
use crate::crossfeed::{Crossfeed, CrossfeedLevel};
use crate::decoder::{DecodeError, SourceOptions, TrackSource};
use crate::effects::{Effect, Effects};
use crate::eq::{EqParams, Equalizer};
use crate::fade::VolumeFade;
use crate::mixer::{FrameSource, MixResult, Mixer, SourceFailure};
use crate::output::{Output, Taps};
use crate::parametric::{FixedProfile, ParametricEq};
use crate::range_reader::{RangeReader, shared_client};
use crate::spectrum::SpectrumShared;
use crate::stretch::Tune;
use crate::tuned::{SpareStretch, Tuned};

const MIX_FRAMES: usize = 1024;
const MIN_MIX_FRAMES: usize = 128;
const IDLE_WAIT: Duration = Duration::from_millis(5);
const DEVICE_RETRY: Duration = Duration::from_secs(1);
/// A playing output that asks for no data this long is reopened; doubled up to the maximum
/// while reopening does not help.
const STALL_WAIT: Duration = Duration::from_secs(2);
const STALL_WAIT_MAX: Duration = Duration::from_secs(32);
/// Shortest A-B loop.
/// After a loop wrap the re-seek may starve the source briefly without a "Buffering" flicker.
const LOOP_REWRAP_QUIET: Duration = Duration::from_millis(1_500);
const MIN_LOOP_MS: u64 = 500;
/// A beat-matched song is back at its own speed this long after it took over.
const BEAT_RAMP_SECS: f64 = 8.0;
/// A source at the loop's end is wrapped only within this window past B: a seek beyond it
/// leaves the loop dormant instead of snapping the listener back.
const LOOP_WRAP_WINDOW_MS: u64 = 50;

#[derive(Debug, Clone)]
pub enum PlayerCommand {
    /// `id` is the caller's non-zero generation id of this load: every event about the
    /// stream (`LoadStarted`, `StreamExpired`, `Error`, the take-over of a preload) echoes it,
    /// so a late event of an earlier load can never be taken for this one.
    Load {
        stream: AudioStream,
        start_ms: u64,
        autoplay: bool,
        id: u64,
    },
    /// Puts the next track into the preload slot (replacing what was there). `id` is the
    /// caller's non-zero tag for this preload; every event about the slot echoes it.
    Preload {
        stream: AudioStream,
        id: u64,
    },
    /// Like `Load`, read through the disk cache entry of `key` (needs `EngineConfig::cache`).
    /// A complete entry plays without any network request (`stream.url` is then unused).
    LoadCached {
        stream: AudioStream,
        key: CacheKey,
        start_ms: u64,
        autoplay: bool,
        id: u64,
    },
    /// Like `Preload`, through the disk cache (same `id` echoes).
    PreloadCached {
        stream: AudioStream,
        key: CacheKey,
        id: u64,
    },
    /// Fetches the start of an upcoming track into the cache (or just warms the connection
    /// to its host when `key` is `None` or caching is off). Never affects playback.
    Prefetch {
        stream: AudioStream,
        key: Option<CacheKey>,
    },
    /// Completes the cache file of the playing track without waiting for playback (someone
    /// waits for the whole file). Replaces an earlier one; never affects playback.
    FillCache {
        stream: AudioStream,
        key: CacheKey,
    },
    /// Ends `FillCache`; what is on disk stays.
    StopFillCache,
    /// Warm a second upcoming track without scheduling it in the mixer.
    Prime {
        stream: AudioStream,
    },
    /// Like `Prime`, through the disk cache.
    PrimeCached {
        stream: AudioStream,
        key: CacheKey,
    },
    /// Empties the preload slots. The slot-0 preload is reported with `PreloadDropped`,
    /// except a track already crossfading in: it is committed and kept.
    ClearPreload,
    Play,
    Pause,
    Seek(u64),
    /// A seek tagged with its own `id` (echoed by `PositionAfterSeek`) and the `load` id it
    /// targets: the engine drops it when it is not the stream it is decoding now.
    SeekTracked {
        ms: u64,
        id: u64,
        load: u64,
    },
    SetVolume(f32),
    SetOutputDevice(Option<String>),
    SetCrossfadeMs(u32),
    SetNormalize(bool),
    /// Playback speed (0.5-2.0) and pitch shift (±6 semitones). With `preserve_pitch` the speed
    /// does not change the pitch (time stretch); without it speed and pitch move together.
    /// Speed 1.0 with no shift costs nothing until the next flush (seek, load).
    /// It is the current track's; the next track gets the same values unless `SetNextTune`
    /// named its own.
    SetTune {
        speed: f32,
        pitch_semitones: f32,
        preserve_pitch: bool,
    },
    /// Speed and pitch of preload `id`: it plays with them from its first sample, also while it
    /// fades in over the current track.
    SetNextTune {
        id: u64,
        tune: Tune,
    },
    /// Per-song trim of preload `id`: where it starts and, when cut, ends.
    SetNextTrim {
        id: u64,
        start_ms: u64,
        end_ms: Option<u64>,
    },
    /// Per-song end cut of the stream `load` (ignored once another stream is current). A
    /// position past it plays on to the natural end; seeking back before it arms it again.
    SetTrim {
        load: u64,
        end_ms: Option<u64>,
    },
    /// A-B loop between `a_ms` and `b_ms` of the current track (`None` clears it). The decoder
    /// jumps back to A when it reaches B while the already queued audio keeps playing, so the
    /// loop is gapless. Ignored when B is not at least 500 ms after A. A track change or end clears it.
    SetLoop(Option<(u64, u64)>),
    /// Headphone crossfeed strength (default off).
    SetCrossfeed(CrossfeedLevel),
    /// Sound effect on the mixed output (default off: not in the signal path). It belongs to
    /// the output, not to a track: at a gapless or crossfaded handover its tail simply carries
    /// on under the next track; a flush (seek, manual load, stop) empties it.
    SetEffect(Effect),
    /// Smart transitions: no crossfade between consecutive tracks of one album (see
    /// `PreloadHint`) and a crossfade that starts where the outgoing track's own fade-out starts.
    SetSmartTransitions(bool),
    /// Beat-matched transitions (a mode of the crossfade): same-album tracks then hand over
    /// gaplessly, and a transition with a [`PlayerCommand::SetBeatCue`] starts on a beat.
    SetBeatMatch(bool),
    /// The pulse at the end of the current song (`out`) and at the start of preload `id`
    /// (`inc`); `None` takes it back.
    SetBeatCue {
        id: u64,
        cue: Option<(BeatGrid, BeatGrid)>,
    },
    /// Tells the engine whether preload `id` follows the current track on the same album.
    PreloadHint {
        id: u64,
        same_album: bool,
    },
    /// Spectrum visualizer on or off (zero cost while off).
    SetSpectrum(bool),
    /// Equalizer curve; flat means bypass. Changes are smoothed.
    SetEqualizer(EqParams),
    /// Headphone parametric equalizer stage before the 10-band equalizer; `None` bypasses.
    /// Changes crossfade smoothly without disturbing the 10-band setting.
    SetHeadphoneEq(Option<FixedProfile>),
    /// "Şarkı başındaki sessizliği atla": cuts the silence at the very start of a track
    /// (≥1.5 s, at most 10 s; peak ≤ −70 dBFS and RMS ≤ −80 dBFS). Nothing after the first
    /// audible moment is touched, so durations and track ends stay as reported.
    SetSkipSilence(bool),
    /// Sleep timer: fades the output to silence (the user's volume is untouched). The fade
    /// is `total_ms` long and positioned so that `left_ms` of playback remain; sending it
    /// again (e.g. after a seek) re-positions it. With `pause_when_done` the engine pauses
    /// itself once silent and emits `FadeFinished`; otherwise it holds silence.
    FadeOut {
        left_ms: u32,
        total_ms: u32,
        pause_when_done: bool,
    },
    /// Ends a fade: the gain comes back to normal over 400 ms of playback.
    CancelFade,
    /// End-of-track sleep timer: no next track is mixed in (the preload slot is cleared and
    /// further `Preload`s fail with `PreloadFailed`); playback stops at the end.
    ///
    /// Turning it on emits `PreloadDropped` when the next slot was emptied (with id 0 when it
    /// was already empty). The one exception is a crossfade already in progress: the incoming
    /// track is then effectively the current one, it keeps playing, nothing is emitted and
    /// the stop applies at *its* end (the outgoing track is neither flushed nor re-opened).
    SetStopAfterCurrent(bool),
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
}

const REASON_STOP_AFTER: &str = "stop after the current track";
const REASON_CROSSFADE: &str = "a crossfade is in progress";
const REASON_ENDED: &str = "current track already ended";
const REASON_NOT_READY: &str = "next track was not ready at handover";

/// True when a [`PlayerEvent::PreloadFailed`] reason is the engine's own policy (the preload
/// was refused or came too late), not a statement about the stream: the track may still
/// be fine to open later.
pub fn is_policy_refusal(reason: &str) -> bool {
    [
        REASON_STOP_AFTER,
        REASON_CROSSFADE,
        REASON_ENDED,
        REASON_NOT_READY,
    ]
    .contains(&reason)
}

/// Start of the [`PlayerEvent::Error`] message when the output device failed (the source
/// itself is fine).
pub const DEVICE_ERROR_PREFIX: &str = "audio device unavailable";

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    /// The speed beat matching plays the current song at, in thousandths: sent with the
    /// position while it is not the user's, and once more when it is again.
    PlayingSpeed {
        /// The stream the listener hears: the load id, or the preload id that took over.
        id: u64,
        milli: u32,
    },
    State(PlaybackState),
    Position {
        ms: u64,
        duration_ms: Option<u64>,
        /// Bumped by every seek (also one requested while loading): a position with a newer
        /// generation than the last one seen is the first after a jump.
        seek_gen: u64,
    },
    /// The first position after the engine applied a tracked seek.
    PositionAfterSeek {
        id: u64,
        /// The load the seek was aimed at (and was applied to).
        load: u64,
        ms: u64,
        duration_ms: Option<u64>,
        /// As in `Position` (the tracked seek bumped it).
        seek_gen: u64,
    },
    NearEnd {
        remaining_ms: u64,
    },
    TrackEnded,
    /// Sent right before the `TrackEnded` of a track whose end record carries the preload `id`
    /// that actually took over there (gapless or crossfade): the track the listener now hears,
    /// whatever was requested for the next slot since.
    TakeOver {
        id: u64,
    },
    Buffering(bool),
    /// A `Load` command (`id`) was just accepted. Emitted unconditionally, before any other
    /// event of that load; events emitted earlier belong to the previously loaded track.
    LoadStarted {
        id: u64,
    },
    /// The stream URL of stream `id` expired at this position; resolve a fresh URL and `Load`
    /// it with `start_ms = at_ms`.
    StreamExpired {
        id: u64,
        at_ms: u64,
    },
    DeviceChanged,
    /// The chosen output device could not be opened; the system default plays instead.
    DeviceFallback,
    /// Stream `id` opened (decoder ready): its source is readable. Sent for the current
    /// load only, after `LoadStarted`.
    Loaded {
        id: u64,
    },
    /// A tracked seek aimed at `load` (the heard stream) could not be applied: the mixer
    /// already switched to its successor, whose take-over is not heard yet. Nothing was
    /// seeked; the caller decides what to do with the request `id` once the take-over came.
    SeekDeferred {
        id: u64,
        load: u64,
    },
    /// The output device failed or could not be (re)opened. Says nothing about any stream.
    DeviceError {
        message: String,
    },
    /// Playback of stream `id` failed; the engine is stopped. `id` is the load (or preload)
    /// id of the stream that failed, which after a gapless or crossfade switch may be the
    /// successor of the track the listener still hears.
    Error {
        id: u64,
        message: String,
    },
    /// The preload `id` was refused (a crossfade is running, or the end-of-track stop is
    /// on) or its stream failed to open or decode; the current track is unaffected.
    PreloadFailed {
        id: u64,
        reason: String,
    },
    /// The engine discarded the preload `id` itself (end-of-track stop, or a seek or device
    /// change cancelled the crossfade into it): nothing is wrong with its stream. Id 0: the
    /// slot was already empty.
    PreloadDropped {
        id: u64,
    },
    /// The crossfade into the preload `id` began: from now on that track is committed (a
    /// later `Preload` is refused) until its `TrackEnded`-announced take-over or a
    /// `PreloadDropped`.
    CrossfadeStarted {
        id: u64,
    },
    /// `FillCache` of the stream at `url` gave up: the network kept failing.
    FillCacheFailed {
        url: String,
    },
    /// A `FadeOut` with `pause_when_done` reached silence and the engine paused.
    FadeFinished,
}

#[derive(Clone)]
pub struct EngineConfig {
    pub rewriter: Arc<dyn UrlRewriter>,
    /// Disk cache for `LoadCached` / `PreloadCached` / `Prefetch`.
    pub cache: Option<Arc<AudioCache>>,
    pub position_interval_ms: u32,
    pub near_end_ms: u32,
    pub output_device: Option<String>,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            rewriter: Arc::new(NoRewrite),
            cache: None,
            position_interval_ms: 100,
            near_end_ms: 15_000,
            output_device: None,
        }
    }
}

#[derive(Clone)]
pub struct AudioHandle {
    tx: Sender<PlayerCommand>,
    level: Arc<AtomicU32>,
    spectrum: Arc<SpectrumShared>,
}

impl AudioHandle {
    pub fn send(&self, cmd: PlayerCommand) {
        let _ = self.tx.send(cmd);
    }

    /// Lock-free source of the level the listener hears (see [`AudioHandle::level`]).
    pub fn level_source(&self) -> Arc<AtomicU32> {
        self.level.clone()
    }

    /// The spectrum bars (see [`crate::spectrum`]); `set_enabled` turns the analysis on and off.
    pub fn spectrum_source(&self) -> Arc<SpectrumShared> {
        self.spectrum.clone()
    }

    /// Linear RMS of what is playing right now (about 0.0 to 0.5 for loud music, measured per
    /// output callback with a short release). Never blocks; 0.0 when paused.
    pub fn level(&self) -> f32 {
        crate::output::read_level(&self.level)
    }
}

pub struct AudioEngine;

impl AudioEngine {
    /// Starts the audio thread. Fails if no output device can be opened.
    pub fn start(config: EngineConfig) -> anyhow::Result<(AudioHandle, Receiver<PlayerEvent>)> {
        let (cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<anyhow::Result<()>>(1);
        let level = Arc::new(AtomicU32::new(0));
        let level_for_thread = level.clone();
        let spectrum = SpectrumShared::new();
        let spectrum_for_thread = spectrum.clone();
        std::thread::Builder::new()
            .name("flowy-audio".into())
            .spawn(move || {
                // The mixer thread feeds the output ring: keep it ahead of UI and decoder work.
                crate::realtime::boost_current_thread();
                // The cpal stream is created on, and never leaves, this thread.
                let out = match Output::open(
                    config.output_device.as_deref(),
                    false,
                    1.0,
                    Taps {
                        level: level_for_thread,
                        spectrum: Some(spectrum_for_thread.clone()),
                    },
                ) {
                    Ok(o) => {
                        let _ = ready_tx.send(Ok(()));
                        o
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let mut engine = Engine::new(config, cmd_rx, ev_tx, out);
                engine.spectrum = spectrum_for_thread;
                engine.run();
            })?;
        ready_rx
            .recv()
            .map_err(|_| anyhow::anyhow!("audio thread died during start"))??;
        Ok((
            AudioHandle {
                tx: cmd_tx,
                level,
                spectrum,
            },
            ev_rx,
        ))
    }
}

/// A device request changes the stream only when the device really in use differs from it.
fn needs_reopen(opened: Option<&str>, preferred: &Option<String>) -> bool {
    opened != preferred.as_deref()
}

#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Current,
    Next,
}

struct Loaded {
    token: u64,
    /// Generation id of the stream that was being opened (load or preload id).
    id: u64,
    slot: Slot,
    result: Result<TrackSource, DecodeError>,
    /// For a next song that may be beat matched: built here, not on the mixer thread.
    spare: Option<SpareStretch>,
}

struct Priming {
    token: u64,
    stream: AudioStream,
    /// Cache entry the primed reader was built on.
    key: Option<CacheKey>,
    ready: bool,
    reader: Option<RangeReader>,
}

struct Engine {
    cfg: EngineConfig,
    client: reqwest::blocking::Client,
    cmd_rx: Receiver<PlayerCommand>,
    ev_tx: Sender<PlayerEvent>,
    load_tx: Sender<Loaded>,
    load_rx: Receiver<Loaded>,
    prime_tx: Sender<(u64, Option<RangeReader>)>,
    /// Stop flag of the running `FillCache`.
    fill_stop: Option<Arc<AtomicBool>>,
    prime_rx: Receiver<(u64, Option<RangeReader>)>,
    primes: [Option<Priming>; 2],
    out: Option<Output>,
    /// Tests only: no output device; positions are reported as if nothing were queued.
    headless: bool,
    device_retry_at: Option<Instant>,
    stall_wait: Duration,
    device_resume_ms: Option<u64>,
    /// The preferred device the listener was last told could not be opened (one notice each).
    fallback_told: Option<String>,
    /// The output the user asked for (`None`: system default).
    output_device: Option<String>,
    /// The output the stream really plays on (`None`: system default, also when the preferred
    /// device could not be opened). Differs from `output_device` while the preferred device is
    /// missing, so it is adopted as soon as it shows up.
    opened_device: Option<String>,
    level: Arc<AtomicU32>,
    mixer: Mixer<Tuned<TrackSource>>,
    buf: Vec<f32>,
    state: PlaybackState,
    volume: f32,
    normalize: bool,
    skip_silence: bool,
    eq: Equalizer,
    headphone: ParametricEq,
    crossfeed: Crossfeed,
    effects: Effects,
    /// Speed and pitch of the current track (each source stretches for itself, see [`Tuned`]).
    tune: Tune,
    /// `(preload id, tune)` from the last `SetNextTune`.
    next_tune: (u64, Tune),
    /// End cut of the stream in the current slot, kept for a source still opening.
    trim_end_ms: Option<u64>,
    /// `(preload id, start, end)` from the last `SetNextTrim`.
    next_trim: (u64, u64, Option<u64>),
    smart: bool,
    beat_on: bool,
    /// Preload id and the grids of both songs, from the core.
    beat_cue: Option<(u64, BeatGrid, BeatGrid)>,
    /// A [`PlayerEvent::PlayingSpeed`] other than the user's was the last one sent.
    beat_speed_told: bool,
    /// The preload id whose beat plan is in force in the mixer (0: none).
    beat_planned: u64,
    /// The song that took over returning to its own speed: where it started and when.
    beat_ramp: Option<(f64, u64)>,
    /// A loop wrap re-seeks the decoder; a short starve right after it is not "Buffering".
    loop_wrap_at: Option<Instant>,
    /// `(preload id, same album)` from the last `PreloadHint`.
    hint: (u64, bool),
    spectrum: Arc<SpectrumShared>,
    /// A-B loop (ms) and where, in frames produced, the decoder jumped back (not heard yet).
    loop_ab: Option<(u64, u64)>,
    loop_wraps: VecDeque<(u64, u64)>,
    fade: VolumeFade,
    /// Fade gain last written to the output volume.
    applied_fade: f32,
    fade_tick: Instant,
    pause_after_fade: bool,
    stop_after_current: bool,
    /// Seek generation carried by `Position` events.
    seek_gen: u64,
    token_counter: u64,
    current_token: u64,
    next_token: u64,
    /// Caller id of the track in (or opening for) the next slot; 0 when the slot is empty.
    next_id: u64,
    /// Id of the stream in the mixer's current slot (the load id, or the preload id that
    /// took over there); 0 when none. Failures of that stream carry it.
    stream_id: u64,
    /// Id of the stream the listener hears (differs from `stream_id` between the mixer's
    /// switch to a successor and its take-over being heard); 0 when none.
    heard_id: u64,
    loading_current: bool,
    load_autoplay: bool,
    load_start_ms: u64,
    pending_seek: Option<u64>,
    crossfade_ms: u32,
    /// Frames written to the ring since the last flush; with `ends` it dates TrackEnded events.
    produced: u64,
    /// `(boundary, id)`: where a track ended in the ring, and the preload id that took over
    /// there (0: none).
    ends: VecDeque<(u64, u64)>,
    last_position: Instant,
    last_audio_stats_log: Instant,
    near_end_sent: bool,
    buffering: bool,
}

impl Engine {
    fn new(
        cfg: EngineConfig,
        cmd_rx: Receiver<PlayerCommand>,
        ev_tx: Sender<PlayerEvent>,
        out: Output,
    ) -> Self {
        let (rate, ch) = (out.rate, out.channels);
        Self::with_output(cfg, cmd_rx, ev_tx, Some(out), rate, ch)
    }

    fn with_output(
        cfg: EngineConfig,
        cmd_rx: Receiver<PlayerCommand>,
        ev_tx: Sender<PlayerEvent>,
        out: Option<Output>,
        rate: u32,
        ch: usize,
    ) -> Self {
        let (load_tx, load_rx) = unbounded();
        let (prime_tx, prime_rx) = unbounded();
        let mixer = Mixer::new(rate, ch);
        let eq = Equalizer::new(rate, ch);
        let headphone = ParametricEq::new(rate, ch);
        let crossfeed = Crossfeed::new(rate, ch);
        let effects = Effects::new(rate, ch);
        Engine {
            output_device: cfg.output_device.clone(),
            opened_device: out.as_ref().and_then(|o| o.device_id.clone()),
            level: out.as_ref().map_or_else(Arc::default, |o| o.level.clone()),
            cfg,
            client: shared_client(),
            cmd_rx,
            ev_tx,
            load_tx,
            load_rx,
            prime_tx,
            fill_stop: None,
            prime_rx,
            primes: Default::default(),
            out,
            headless: false,
            device_retry_at: None,
            stall_wait: STALL_WAIT,
            device_resume_ms: None,
            fallback_told: None,
            mixer,
            buf: Vec::with_capacity(MIX_FRAMES * ch),
            state: PlaybackState::Stopped,
            volume: if cfg!(target_os = "android") {
                0.5
            } else {
                1.0
            },
            normalize: false,
            skip_silence: false,
            eq,
            headphone,
            crossfeed,
            effects,
            tune: Tune::default(),
            next_tune: (0, Tune::default()),
            trim_end_ms: None,
            next_trim: (0, 0, None),
            smart: false,
            beat_on: false,
            beat_cue: None,
            beat_speed_told: false,
            beat_planned: 0,
            beat_ramp: None,
            loop_wrap_at: None,
            hint: (0, false),
            spectrum: SpectrumShared::new(),
            loop_ab: None,
            loop_wraps: VecDeque::new(),
            fade: VolumeFade::new(),
            applied_fade: 1.0,
            fade_tick: Instant::now(),
            pause_after_fade: false,
            stop_after_current: false,
            seek_gen: 0,
            token_counter: 0,
            current_token: 0,
            next_token: 0,
            next_id: 0,
            stream_id: 0,
            heard_id: 0,
            loading_current: false,
            load_autoplay: false,
            load_start_ms: 0,
            pending_seek: None,
            crossfade_ms: 0,
            produced: 0,
            ends: VecDeque::new(),
            last_position: Instant::now(),
            last_audio_stats_log: Instant::now(),
            near_end_sent: false,
            buffering: false,
        }
    }

    fn emit(&self, e: PlayerEvent) {
        let _ = self.ev_tx.send(e);
    }

    /// Sets (or clears) the A-B loop. A running loop switches the crossfade off: the mixer must
    /// not start a hand-over before B.
    fn set_loop(&mut self, range: Option<(u64, u64)>) {
        self.loop_ab = range;
        if let Some(s) = self.mixer.current_mut() {
            s.source_mut().set_loop_b_ms(range.map(|(_, b)| b));
        }
        self.sync_crossfade();
    }

    fn sync_crossfade(&mut self) {
        let ms = if self.loop_ab.is_some() {
            0
        } else {
            self.crossfade_ms
        };
        self.mixer.set_crossfade_ms(ms);
    }

    /// How far ahead the decoders run: smart transitions need the whole fade-out decoded.
    fn lookahead_ms(&self) -> u32 {
        if self.smart && self.crossfade_ms > 0 {
            self.crossfade_ms.saturating_add(3_000)
        } else {
            2_000
        }
    }

    fn apply_lookahead(&mut self) {
        let ms = self.lookahead_ms();
        if let Some(s) = self.mixer.current_mut() {
            set_lookahead(s, ms);
        }
        if let Some(s) = self.mixer.next_mut() {
            set_lookahead(s, ms);
        }
    }

    /// Tells the listener once when the chosen output could not be opened and the system default
    /// plays instead.
    fn note_device_fallback(&mut self) {
        let Some(wanted) = self.output_device.clone() else {
            self.fallback_told = None;
            return;
        };
        if self.opened_device.as_deref() == Some(wanted.as_str()) {
            self.fallback_told = None;
        } else if self.out.is_some() && self.fallback_told.as_deref() != Some(wanted.as_str()) {
            self.fallback_told = Some(wanted);
            self.emit(PlayerEvent::DeviceFallback);
        }
    }

    fn run(mut self) {
        self.note_device_fallback();
        loop {
            let mut idle = true;
            loop {
                match self.cmd_rx.try_recv() {
                    Ok(cmd) => {
                        self.handle(cmd);
                        idle = false;
                    }
                    Err(crossbeam_channel::TryRecvError::Empty) => break,
                    Err(crossbeam_channel::TryRecvError::Disconnected) => return,
                }
            }
            while let Ok(l) = self.load_rx.try_recv() {
                self.on_loaded(l);
                idle = false;
            }
            while let Ok((token, reader)) = self.prime_rx.try_recv() {
                if let Some(prime) = self.primes.iter_mut().flatten().find(|p| p.token == token) {
                    prime.ready = true;
                    prime.reader = reader;
                }
            }
            self.check_device();
            if let Some(o) = &mut self.out {
                o.rest(self.state == PlaybackState::Playing);
            }
            self.prepare_next();
            if self.produce() > 0 {
                idle = false;
            }
            self.emit_ended();
            self.emit_periodic();
            self.update_fade();
            if idle {
                let busy =
                    self.state == PlaybackState::Playing || self.loading_current || self.buffering;
                let wait = if busy {
                    IDLE_WAIT
                } else if self.mixer.current().is_some() || self.mixer.has_next() {
                    Duration::from_millis(25)
                } else {
                    Duration::from_millis(100)
                };
                crossbeam_channel::select! {
                    recv(self.cmd_rx) -> msg => match msg {
                        Ok(cmd) => self.handle(cmd),
                        Err(_) => return,
                    },
                    recv(self.load_rx) -> msg => if let Ok(l) = msg { self.on_loaded(l) },
                    default(wait) => {}
                }
            }
        }
    }

    fn set_state(&mut self, s: PlaybackState) {
        if let Some(o) = &mut self.out {
            if s == PlaybackState::Playing {
                o.wake();
            }
            o.shared
                .playing
                .store(s == PlaybackState::Playing, Ordering::Relaxed);
        }
        if self.state != s {
            self.state = s;
            self.emit(PlayerEvent::State(s));
        }
    }

    /// Reports the track ends still queued for the device, in order: their audio is being
    /// discarded (seek, device change), so the listener has moved past them. A `Load` or
    /// `Stop` drops them instead: the caller already left those tracks.
    fn report_pending_ends(&mut self) {
        while let Some((_, id)) = self.ends.pop_front() {
            self.end_heard(id);
        }
    }

    /// A track end was reached for the listener (popped from `ends`): report it; with nothing
    /// left to play the engine is stopped (Play then needs a new Load).
    fn end_heard(&mut self, successor: u64) {
        if successor != 0 {
            self.heard_id = successor;
            self.emit(PlayerEvent::TakeOver { id: successor });
        }
        self.emit(PlayerEvent::TrackEnded);
        // The successor is what is heard from here: its speed counts from this boundary.
        self.emit_playing_speed();
        self.near_end_sent = false;
        self.set_loop(None);
        if self.mixer.current().is_none() && self.ends.is_empty() && !self.loading_current {
            self.set_state(PlaybackState::Stopped);
        }
    }

    fn flush_output(&mut self) {
        if let Some(o) = &mut self.out {
            o.flush();
        }
        self.eq.reset();
        self.headphone.reset();
        self.crossfeed.reset();
        self.effects.reset();
        // The stretcher leaves the path at a flush when nothing asks for it any more.
        if let Some(s) = self.mixer.current_mut() {
            s.reset();
        }
        self.produced = 0;
        self.ends.clear();
        self.loop_wraps.clear();
    }

    fn dev_format(&self) -> (u32, usize) {
        self.out
            .as_ref()
            .map(|o| (o.rate, o.channels))
            .unwrap_or((48_000, 2))
    }

    fn spawn_load(
        &mut self,
        stream: AudioStream,
        key: Option<CacheKey>,
        start_ms: u64,
        slot: Slot,
        reader: Option<RangeReader>,
        id: u64,
    ) -> u64 {
        self.token_counter += 1;
        let token = self.token_counter;
        let device = self.dev_format();
        let opts = SourceOptions {
            normalize: self.normalize,
            skip_silence: self.skip_silence,
        };
        let (client, rewriter, tx) = (
            self.client.clone(),
            self.cfg.rewriter.clone(),
            self.load_tx.clone(),
        );
        let entry = key.and_then(|k| self.cfg.cache.as_ref().map(|c| c.entry(&k)));
        if let Some(e) = &entry {
            e.set_loudness(stream.loudness_db);
        }
        let beat_next = self.beat_on && matches!(slot, Slot::Next);
        std::thread::spawn(move || {
            crate::realtime::raise_producer_thread();
            let spare = beat_next.then(|| SpareStretch::new(device.0, device.1));
            let result = TrackSource::open_with_reader(
                client, stream, rewriter, device, start_ms, opts, entry, reader,
            );
            let _ = tx.send(Loaded {
                token,
                id,
                slot,
                result,
                spare,
            });
        });
        token
    }

    fn load(
        &mut self,
        stream: AudioStream,
        key: Option<CacheKey>,
        start_ms: u64,
        autoplay: bool,
        id: u64,
    ) {
        self.device_resume_ms = None;
        // A loop survives only a reload inside it (the stream URL expired mid-loop).
        if self
            .loop_ab
            .is_some_and(|(a, b)| start_ms == 0 || !(a..=b).contains(&start_ms))
        {
            self.set_loop(None);
        }
        self.stream_id = id;
        self.heard_id = id;
        self.emit(PlayerEvent::LoadStarted { id });
        let reader = self.take_prime(&stream, &key).and_then(|p| p.reader);
        self.mixer.set_current(None);
        self.mixer.set_next(None);
        self.next_token = 0;
        self.next_id = 0;
        self.trim_end_ms = None;
        self.next_trim = (0, 0, None);
        self.primes[0] = None;
        self.pending_seek = None;
        self.flush_output();
        self.near_end_sent = false;
        self.loading_current = true;
        self.load_autoplay = autoplay;
        self.load_start_ms = start_ms;
        self.set_buffering(true);
        self.current_token = self.spawn_load(stream, key, start_ms, Slot::Current, reader, id);
    }

    fn stop_fill(&mut self) {
        if let Some(stop) = self.fill_stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
    }

    /// A primed reader of `stream` built on the same cache entry (`key`), if any.
    fn take_prime(&mut self, stream: &AudioStream, key: &Option<CacheKey>) -> Option<Priming> {
        self.primes
            .iter_mut()
            .find(|prime| {
                prime
                    .as_ref()
                    .is_some_and(|p| p.stream == *stream && p.key == *key)
            })
            .and_then(Option::take)
    }

    fn prime(&mut self, stream: AudioStream, key: Option<CacheKey>, slot: usize) {
        if let Some(prime) = self.take_prime(&stream, &key) {
            self.primes[slot] = Some(prime);
            return;
        }
        self.token_counter += 1;
        let token = self.token_counter;
        let entry = key
            .as_ref()
            .and_then(|k| self.cfg.cache.as_ref().map(|c| c.entry(k)));
        let (client, rewriter, tx, request) = (
            self.client.clone(),
            self.cfg.rewriter.clone(),
            self.prime_tx.clone(),
            stream.clone(),
        );
        if crate::local::track_id_of(&request.url).is_some() {
            // A local file has no connection to warm: it is ready at once (opened at the handover).
            let _ = tx.send((token, None));
        } else {
            std::thread::spawn(move || {
                crate::realtime::raise_producer_thread();
                let reader = RangeReader::prime(client, request, rewriter, entry).ok();
                let _ = tx.send((token, reader));
            });
        }
        self.primes[slot] = Some(Priming {
            token,
            stream,
            key,
            ready: false,
            reader: None,
        });
    }

    /// `(start, end)` cut of preload `id`.
    fn next_trim_of(&self, id: u64) -> (u64, Option<u64>) {
        match self.next_trim {
            (of, start, end) if of == id => (start, end),
            _ => (0, None),
        }
    }

    fn prepare_next(&mut self) {
        let Some(current) = self.mixer.current() else {
            return;
        };
        // Keep exactly the first chunk warm until audio is needed for the handover.
        let transition_ms = u64::from(self.crossfade_ms) + 2000;
        if self.state == PlaybackState::Playing
            && self.primes[0].as_ref().is_some_and(|p| p.ready)
            && current.source().end_ms().is_none_or(|d| {
                let left = d.saturating_sub(current.source().position_ms());
                left as f64 / current.speed() <= transition_ms as f64
            })
            && let Some(prime) = self.primes[0].take()
        {
            let start_ms = self.next_trim_of(self.next_id).0;
            self.next_token = self.spawn_load(
                prime.stream,
                prime.key,
                start_ms,
                Slot::Next,
                prime.reader,
                self.next_id,
            );
        }
    }

    /// Empties both preload slots silently (Load, Stop and expiry: the caller resets its own
    /// preload records then).
    fn clear_preload(&mut self) {
        self.mixer.set_next(None);
        self.next_token = 0;
        self.next_id = 0;
        self.next_trim = (0, 0, None);
        self.primes = Default::default();
    }

    /// `ClearPreload`: empties the preload slots and reports the dropped slot-0 preload with
    /// `PreloadDropped`. A track already crossfading in is committed: it is kept (nothing is
    /// reported) and still plays next.
    fn clear_preload_requested(&mut self) {
        self.primes[1] = None;
        if self.mixer.is_fading() {
            return;
        }
        self.mixer.set_next(None);
        self.next_token = 0;
        self.primes[0] = None;
        let id = std::mem::take(&mut self.next_id);
        if id != 0 {
            self.emit(PlayerEvent::PreloadDropped { id });
        }
    }

    /// Schedules `stream` as the next track (preload `id`): primed first, opened near the
    /// handover. Refused while the end-of-track stop is on or a crossfade is running.
    fn preload(&mut self, stream: AudioStream, key: Option<CacheKey>, id: u64) {
        if self.stop_after_current {
            self.emit(PlayerEvent::PreloadFailed {
                id,
                reason: REASON_STOP_AFTER.into(),
            });
            return;
        }
        if self.mixer.is_fading() {
            // The next track is already crossfading in: never replace it mid-fade.
            self.emit(PlayerEvent::PreloadFailed {
                id,
                reason: REASON_CROSSFADE.into(),
            });
            return;
        }
        self.mixer.set_next(None);
        self.next_token = 0;
        if self.mixer.current().is_some() || self.loading_current {
            self.next_id = id;
            self.prime(stream, key, 0);
        } else {
            self.next_id = 0;
            self.primes[0] = None;
            self.emit(PlayerEvent::PreloadFailed {
                id,
                reason: REASON_ENDED.into(),
            });
        }
    }

    fn handle(&mut self, cmd: PlayerCommand) {
        match cmd {
            PlayerCommand::SetOutputDevice(preferred) => {
                // Compared with the device really in use: a preferred device that was missing at
                // start (so the default was opened) is adopted when it is announced later.
                let reopen =
                    !self.headless && needs_reopen(self.opened_device.as_deref(), &preferred);
                if self.output_device != preferred {
                    self.fallback_told = None;
                }
                self.output_device = preferred;
                if reopen {
                    self.reopen_device(false);
                }
            }
            PlayerCommand::Load {
                stream,
                start_ms,
                autoplay,
                id,
            } => self.load(stream, None, start_ms, autoplay, id),
            PlayerCommand::LoadCached {
                stream,
                key,
                start_ms,
                autoplay,
                id,
            } => self.load(stream, Some(key), start_ms, autoplay, id),
            PlayerCommand::Preload { stream, id } => self.preload(stream, None, id),
            PlayerCommand::PreloadCached { stream, key, id } => self.preload(stream, Some(key), id),
            // A local file has nothing to fetch ahead of time.
            PlayerCommand::Prefetch { stream, .. }
                if crate::local::track_id_of(&stream.url).is_some() => {}
            PlayerCommand::Prefetch { stream, key } => {
                let entry = key.and_then(|k| self.cfg.cache.as_ref().map(|c| c.entry(&k)));
                let (client, rewriter) = (self.client.clone(), self.cfg.rewriter.clone());
                let _ = std::thread::Builder::new()
                    .name("flowy-prefetch".into())
                    .spawn(move || {
                        let _ = crate::cache::prefetch(client, &stream, rewriter, entry.as_deref());
                    });
            }
            PlayerCommand::FillCache { stream, key } => {
                self.stop_fill();
                let Some(cache) = &self.cfg.cache else { return };
                let entry = cache.entry(&key);
                let stop = Arc::new(AtomicBool::new(false));
                self.fill_stop = Some(stop.clone());
                let (client, rewriter) = (self.client.clone(), self.cfg.rewriter.clone());
                let events = self.ev_tx.clone();
                let _ = std::thread::Builder::new()
                    .name("flowy-cache-finish".into())
                    .spawn(move || {
                        let res = crate::cache::finish(client, &stream, rewriter, &entry, &stop);
                        if res.is_err_and(|e| e.is_network()) {
                            let _ = events.send(PlayerEvent::FillCacheFailed { url: stream.url });
                        }
                    });
            }
            PlayerCommand::StopFillCache => self.stop_fill(),
            PlayerCommand::Prime { stream } => self.prime(stream, None, 1),
            PlayerCommand::PrimeCached { stream, key } => self.prime(stream, Some(key), 1),
            PlayerCommand::ClearPreload => self.clear_preload_requested(),
            PlayerCommand::Play => {
                if self.fade.is_finished() {
                    // Played again after a sleep fade: come back smoothly.
                    self.fade.cancel();
                    self.pause_after_fade = false;
                }
                // A track end still queued for the device counts too: the callback only drains
                // the ring while playing, so resuming lets the end be heard and reported.
                if self.mixer.current().is_some() || self.loading_current || !self.ends.is_empty() {
                    if self.loading_current {
                        self.load_autoplay = true;
                    } else {
                        self.set_state(PlaybackState::Playing);
                    }
                }
            }
            PlayerCommand::Pause => {
                self.load_autoplay = false;
                if self.state == PlaybackState::Playing {
                    self.set_state(PlaybackState::Paused);
                }
            }
            PlayerCommand::Seek(ms) => self.seek(ms, None),
            PlayerCommand::SeekTracked { ms, id, load } => {
                // Aimed at a stream that is no longer the one decoding: dropped (its ack would
                // otherwise clear the pending position of the stream that is).
                if load == self.stream_id {
                    self.seek(ms, Some(id));
                } else if load == self.heard_id && load != 0 {
                    // The mixer moved on to the successor; the heard stream cannot be seeked.
                    self.emit(PlayerEvent::SeekDeferred { id, load });
                }
            }
            PlayerCommand::SetVolume(v) => {
                self.volume = v;
                self.store_volume();
            }
            PlayerCommand::SetEqualizer(p) => self.eq.set_params(p),
            PlayerCommand::SetHeadphoneEq(p) => self.headphone.set_profile(p),
            PlayerCommand::SetTune {
                speed,
                pitch_semitones,
                preserve_pitch,
            } => {
                let tune = Tune {
                    speed,
                    pitch_semitones,
                    preserve_pitch,
                }
                .sanitized();
                self.tune = tune;
                if let Some(s) = self.mixer.current_mut() {
                    s.set_tune(tune);
                }
                self.tune_next();
                self.apply_lookahead();
            }
            PlayerCommand::SetNextTune { id, tune } => {
                self.next_tune = (id, tune.sanitized());
                self.tune_next();
                self.apply_lookahead();
            }
            PlayerCommand::SetNextTrim {
                id,
                start_ms,
                end_ms,
            } => {
                let start_before = self.next_trim_of(id).0;
                self.next_trim = (id, start_ms, end_ms);
                let fading = self.mixer.is_fading();
                if id == self.next_id
                    && let Some(s) = self.mixer.next_mut()
                {
                    s.source_mut().set_trim_end_ms(end_ms);
                    // Never restart a song that is already being heard in a crossfade.
                    if start_ms != start_before && !fading {
                        s.source_mut().seek_ms(start_ms);
                        s.reset();
                    }
                }
            }
            PlayerCommand::SetTrim { load, end_ms } => {
                if load == self.stream_id {
                    // A moved end is announced again when it gets near.
                    if self.trim_end_ms != end_ms {
                        self.near_end_sent = false;
                    }
                    self.trim_end_ms = end_ms;
                    if let Some(s) = self.mixer.current_mut() {
                        s.source_mut().set_trim_end_ms(end_ms);
                    }
                }
            }
            PlayerCommand::SetLoop(range) => {
                self.set_loop(range.filter(|(a, b)| *b >= a.saturating_add(MIN_LOOP_MS)));
            }
            PlayerCommand::SetCrossfeed(level) => self.crossfeed.set_level(level),
            PlayerCommand::SetEffect(effect) => self.effects.set(effect),
            PlayerCommand::SetSmartTransitions(on) => {
                self.smart = on;
                self.mixer.set_smart(on);
                self.apply_lookahead();
            }
            PlayerCommand::PreloadHint { id, same_album } => self.hint = (id, same_album),
            PlayerCommand::SetBeatMatch(on) => self.beat_on = on,
            PlayerCommand::SetBeatCue { id, cue } => {
                self.beat_cue = cue.map(|(out, inc)| (id, out, inc));
            }
            PlayerCommand::SetSpectrum(on) => self.spectrum.set_enabled(on),
            PlayerCommand::SetSkipSilence(on) => {
                self.skip_silence = on;
                if let Some(s) = self.mixer.current_mut() {
                    s.source().set_skip_silence(on);
                }
                if let Some(s) = self.mixer.next_mut() {
                    s.source().set_skip_silence(on);
                }
            }
            PlayerCommand::FadeOut {
                left_ms,
                total_ms,
                pause_when_done,
            } => {
                self.fade_tick = Instant::now();
                self.fade.start_out(total_ms, left_ms);
                self.pause_after_fade = pause_when_done;
                self.store_volume();
            }
            PlayerCommand::CancelFade => {
                self.fade_tick = Instant::now();
                self.fade.cancel();
                self.pause_after_fade = false;
            }
            PlayerCommand::SetStopAfterCurrent(on) => {
                self.stop_after_current = on;
                if on {
                    self.drop_next_track();
                }
            }
            PlayerCommand::SetCrossfadeMs(ms) => {
                self.crossfade_ms = ms;
                self.sync_crossfade();
                self.apply_lookahead();
            }
            PlayerCommand::SetNormalize(on) => {
                self.normalize = on;
                if let Some(s) = self.mixer.current_mut() {
                    s.source_mut().set_normalize(on);
                }
                if let Some(s) = self.mixer.next_mut() {
                    s.source_mut().set_normalize(on);
                }
            }
            PlayerCommand::Stop => {
                self.device_resume_ms = None;
                self.mixer.set_current(None);
                self.clear_preload();
                self.current_token = 0;
                self.stream_id = 0;
                self.heard_id = 0;
                self.pending_seek = None;
                self.loading_current = false;
                self.flush_output();
                self.set_state(PlaybackState::Stopped);
            }
        }
    }

    /// End-of-track timer: makes sure nothing of the next track is heard. Drops the preload
    /// slot and also audio of the next track already mixed into the output ring, and reports
    /// it with `PreloadDropped`. A running crossfade is left alone: its incoming track is
    /// effectively the current one and the stop applies at its end.
    fn drop_next_track(&mut self) {
        if self.mixer.is_fading() {
            return;
        }
        self.next_token = 0;
        self.primes[0] = None;
        // The slot's track and any track that already took over in the ring (not heard yet).
        let mut dropped: Vec<u64> = self
            .ends
            .iter()
            .map(|e| e.1)
            .filter(|&id| id != 0)
            .collect();
        if self.next_id != 0 {
            dropped.push(self.next_id);
        }
        self.next_id = 0;
        if dropped.is_empty() {
            dropped.push(0);
        }
        for id in dropped {
            self.emit(PlayerEvent::PreloadDropped { id });
        }
        if !self.ends.is_empty() {
            // The mixer already switched to the next track, the listener has not reached it
            // yet: drop it and end the heard track now (its last ≤0.3 s are skipped).
            let pending = self.ends.len();
            self.mixer.set_current(None);
            self.mixer.set_next(None);
            self.flush_output();
            for _ in 0..pending {
                self.emit(PlayerEvent::TrackEnded);
            }
            self.near_end_sent = false;
            self.set_state(PlaybackState::Stopped);
        } else {
            self.mixer.set_next(None);
        }
    }

    fn seek(&mut self, ms: u64, id: Option<u64>) {
        self.device_resume_ms = None;
        self.seek_gen += 1;
        if self.loading_current {
            self.load_start_ms = ms;
            self.pending_seek = id;
            return;
        }
        if self.mixer.current().is_none() {
            return;
        }
        let dropped = self.mixer.cancel_crossfade();
        self.pending_seek = id;
        if let Some(s) = self.mixer.current_mut() {
            s.source_mut().seek_ms(ms); // asynchronous: failures arrive through the source's failure path
        }
        // Ends still queued (the mixer already moved on) come before the new position.
        self.report_pending_ends();
        self.flush_output();
        self.near_end_sent = false;
        self.set_buffering(true);
        self.emit_position();
        if dropped {
            // After the new position, so the drop is judged against where playback now is.
            let id = std::mem::take(&mut self.next_id);
            self.emit(PlayerEvent::PreloadDropped { id });
        }
    }

    /// Aborts a running crossfade; the dropped incoming track is reported.
    fn cancel_crossfade(&mut self) {
        if self.mixer.cancel_crossfade() {
            let id = std::mem::take(&mut self.next_id);
            self.emit(PlayerEvent::PreloadDropped { id });
        }
    }

    /// What the next track plays with: its own values or, without any, the current ones.
    fn wanted_next_tune(&self) -> Tune {
        match self.next_tune {
            (id, tune) if id != 0 && id == self.next_id => tune,
            _ => self.tune,
        }
    }

    fn tune_next(&mut self) {
        let tune = self.wanted_next_tune();
        if let Some(s) = self.mixer.next_mut() {
            s.set_tune(tune);
        }
    }

    fn set_buffering(&mut self, on: bool) {
        if self.buffering != on {
            self.buffering = on;
            self.emit(PlayerEvent::Buffering(on));
        }
    }

    fn on_loaded(&mut self, l: Loaded) {
        let is_current = l.slot == Slot::Current;
        if (is_current && (l.token != self.current_token || l.id != self.stream_id))
            || (!is_current && l.token != self.next_token)
        {
            return; // superseded
        }
        if is_current {
            self.loading_current = false;
            self.set_buffering(false);
        } else {
            self.next_token = 0;
        }
        match l.result {
            Ok(mut src) => {
                // The setting may have changed while the source was opening.
                src.set_skip_silence(self.skip_silence);
                let (rate, ch) = self.dev_format();
                if src.format() != (rate, ch) {
                    let p = src.position_ms();
                    src.reconfigure(rate, ch, p);
                }
                if is_current {
                    if self.load_start_ms != src.position_ms() {
                        src.seek_ms(self.load_start_ms);
                    }
                    src.set_loop_b_ms(self.loop_ab.map(|(_, b)| b));
                    src.set_trim_end_ms(self.trim_end_ms);
                    let mut src = Tuned::new(src, rate, ch, self.tune);
                    // After `reconfigure`, which resets the decode-ahead cap.
                    set_lookahead(&mut src, self.lookahead_ms());
                    self.mixer.set_current(Some(src));
                    self.emit(PlayerEvent::Loaded { id: l.id });
                    self.near_end_sent = false;
                    self.set_state(if self.load_autoplay {
                        PlaybackState::Playing
                    } else {
                        PlaybackState::Paused
                    });
                    self.emit_position();
                } else {
                    // The start may have been set while the source was opening at 0.
                    let (start_ms, end_ms) = self.next_trim_of(l.id);
                    // Also back to 0: the trim may have been taken off while it opened.
                    if src.position_ms() != start_ms {
                        src.seek_ms(start_ms);
                    }
                    src.set_trim_end_ms(end_ms);
                    let mut src = Tuned::new(src, rate, ch, self.wanted_next_tune());
                    if let Some(spare) = l.spare {
                        src.give_spare(spare);
                    }
                    set_lookahead(&mut src, self.lookahead_ms());
                    self.mixer.set_next(Some(src));
                }
            }
            Err(DecodeError::Expired) if is_current => self.expired(self.load_start_ms),
            Err(e) if is_current => {
                self.emit(PlayerEvent::Error {
                    id: self.stream_id,
                    message: e.to_string(),
                });
                self.set_state(PlaybackState::Stopped);
            }
            Err(e) => {
                let id = std::mem::take(&mut self.next_id);
                self.emit(PlayerEvent::PreloadFailed {
                    id: if id != 0 { id } else { l.id },
                    reason: e.to_string(),
                });
            }
        }
    }

    fn expired(&mut self, at_ms: u64) {
        self.expired_stream(self.stream_id, at_ms);
    }

    fn expired_after_mix(&mut self, id: u64, at_ms: u64, queued: u64, rate: u32, speed: f64) {
        let queued_ms = source_ms(queued, rate, speed);
        self.expired_stream(id, at_ms.saturating_sub(queued_ms));
    }

    fn expired_stream(&mut self, id: u64, at_ms: u64) {
        self.mixer.set_current(None);
        self.clear_preload();
        self.emit(PlayerEvent::StreamExpired { id, at_ms });
        self.set_state(PlaybackState::Stopped);
    }

    /// Rebuilds the output after a device error, keeping the playback position.
    fn check_device(&mut self) {
        // Android only: desktop back ends report a lost device themselves.
        if cfg!(target_os = "android")
            && let Some(o) = &mut self.out
        {
            if o.runs_well() {
                self.stall_wait = STALL_WAIT;
            }
            if o.stalled(self.state == PlaybackState::Playing, self.stall_wait) {
                eprintln!("[uyarı] flowy-audio: çıkış veri istemiyor, yeniden açılıyor");
                self.stall_wait = (self.stall_wait * 2).min(STALL_WAIT_MAX);
                o.shared.failed.store(true, Ordering::Release);
            }
        }
        let failed = self
            .out
            .as_ref()
            .is_some_and(|o| o.shared.failed.load(Ordering::Acquire));
        let due = self.out.is_none() && self.device_retry_at.is_some_and(|t| Instant::now() >= t);
        if !failed && !due {
            return;
        }
        self.reopen_device(failed);
    }

    fn reopen_device(&mut self, failed: bool) {
        let heard = self.heard_position().map(|h| h.0).or(self.device_resume_ms);
        if failed {
            self.emit(PlayerEvent::DeviceChanged);
            self.out = None;
        }
        match Output::open(
            self.output_device.as_deref(),
            self.state == PlaybackState::Playing,
            self.output_gain(),
            Taps {
                level: self.level.clone(),
                spectrum: Some(self.spectrum.clone()),
            },
        ) {
            Ok(out) => {
                let (rate, ch) = (out.rate, out.channels);
                self.opened_device = out.device_id.clone();
                self.out = Some(out);
                self.note_device_fallback();
                self.device_retry_at = None;
                self.device_resume_ms = None;
                self.produced = 0;
                self.report_pending_ends();
                self.cancel_crossfade();
                self.buf = Vec::with_capacity(MIX_FRAMES * ch);
                self.mixer.set_format(rate, ch);
                self.eq.set_format(rate, ch);
                self.headphone.set_format(rate, ch);
                self.crossfeed.set_format(rate, ch);
                self.effects.set_format(rate, ch);
                self.loop_wraps.clear();
                self.spectrum.set_rate(rate);
                if let Some(s) = self.mixer.current_mut() {
                    let p = heard.unwrap_or_else(|| s.source().position_ms());
                    s.source_mut().reconfigure(rate, ch, p);
                    s.set_format(rate, ch);
                }
                if let Some(s) = self.mixer.next_mut() {
                    // What was stretched ahead is decoded again.
                    let p = s.source().position_ms().saturating_sub(s.held_source_ms());
                    s.source_mut().reconfigure(rate, ch, p);
                    s.set_format(rate, ch);
                }
                // `reconfigure` resets the decode-ahead cap: restore the smart-transition one.
                self.apply_lookahead();
            }
            Err(e) => {
                self.emit(PlayerEvent::DeviceError {
                    message: format!("{DEVICE_ERROR_PREFIX}: {e}"),
                });
                if self.out.is_none() {
                    self.device_resume_ms = heard;
                    self.device_retry_at = Some(Instant::now() + DEVICE_RETRY);
                }
            }
        }
    }

    /// Position the listener actually hears: source read position minus what is still queued.
    fn heard_position(&self) -> Option<(u64, Option<u64>)> {
        let cur = self.mixer.current()?;
        let (queued, rate) = match &self.out {
            Some(out) => (out.queued_frames(), out.rate),
            None if self.headless => (0, 48_000),
            None => return None,
        };
        let duration = cur.source().duration_ms();
        // While a beat-matched speed eases back, the queued frames were mixed a little
        // faster or slower than now: weigh them with the speed at their middle.
        let speed = match self.beat_ramp {
            Some((from, since)) if cur.exact_speed().is_some() => ramped_speed(
                from,
                self.produced
                    .saturating_sub(queued / 2)
                    .saturating_sub(since),
                rate,
            ),
            _ => cur.speed(),
        };
        // A loop wrap still in the queue: audio before it is the end of the previous lap.
        if let Some(&(boundary, b)) = self.loop_wraps.front() {
            let before_b = queued
                .saturating_add(boundary)
                .saturating_sub(self.produced);
            if before_b > 0 {
                return Some((
                    b.saturating_sub(source_ms(before_b, rate, cur.speed())),
                    duration,
                ));
            }
        }
        Some((
            cur.source()
                .position_ms()
                .saturating_sub(source_ms(queued, rate, speed))
                .saturating_sub(cur.held_source_ms()),
            duration,
        ))
    }

    /// The beat-matched length and incoming speed of the coming hand-over, if everything
    /// allows it: the user's own speed, pitch, loop and silence skipping win over it.
    fn wanted_beat(&self, rate: u32) -> Option<(u64, f64)> {
        let (id, out, inc) = self.beat_cue?;
        let plain = |t: Tune| t.is_identity();
        if !self.beat_on
            || id != self.next_id
            || id == 0
            || self.crossfade_ms == 0
            || self.skip_silence
            || self.loop_ab.is_some()
            || self.hint == (id, true)
            || !plain(self.tune)
            || !plain(self.wanted_next_tune())
        {
            return None;
        }
        let current = self.mixer.current()?;
        let end_ms = current.source().end_ms()?;
        let start_ms = self.next_trim_of(id).0;
        let t =
            crate::beat::plan_transition(out, end_ms, inc, start_ms, u64::from(self.crossfade_ms))?;
        let frames = t.fade_ms * u64::from(rate) / 1000;
        // Too late to start on the beat: decided here, before the incoming song is read at
        // the beat speed.
        if !self.mixer.is_fading()
            && current
                .remaining_frames()
                .is_some_and(|left| left + u64::from(rate / 20) < frames)
        {
            return None;
        }
        Some((frames, t.speed))
    }

    /// Puts the plan into the mixer and the incoming source, or takes it back.
    fn plan_beat(&mut self, rate: u32) {
        if self.mixer.is_fading() {
            return;
        }
        let mut wanted = self.wanted_beat(rate);
        // The mixer thread builds no stretcher: an incoming song that has none prepared keeps
        // its own speed, with a normal crossfade.
        if wanted.is_some_and(|w| w.1 != 1.0)
            && self
                .mixer
                .next_mut()
                .is_some_and(|n| !n.can_set_exact_speed())
        {
            wanted = None;
        }
        if wanted.is_none() && self.beat_planned == 0 {
            return;
        }
        self.beat_planned = wanted.map_or(0, |_| self.next_id);
        self.mixer.set_beat_fade(wanted.map(|w| w.0));
        if let Some(next) = self.mixer.next_mut() {
            next.set_exact_speed(wanted.map_or(1.0, |w| w.1));
        }
    }

    /// Steps the current song's speed back to 1.0 over [`BEAT_RAMP_SECS`].
    fn ramp_beat_speed(&mut self, rate: u32) {
        let Some((from, since)) = self.beat_ramp else {
            return;
        };
        // A reopened device counts from zero again.
        let since = since.min(self.produced);
        self.beat_ramp = Some((from, since));
        let speed = ramped_speed(from, self.produced - since, rate);
        match self.mixer.current_mut() {
            // A speed the user set meanwhile has cleared it: nothing left to do.
            Some(cur) if cur.exact_speed().is_some() => {
                cur.set_exact_speed(speed);
                if speed == 1.0 {
                    self.beat_ramp = None;
                }
            }
            _ => self.beat_ramp = None,
        }
    }

    /// Mixes into the ring buffer; returns frames written.
    fn produce(&mut self) -> usize {
        if let Some(rate) = self.out.as_ref().map(|o| o.rate) {
            self.plan_beat(rate);
            self.ramp_beat_speed(rate);
        }
        let Some(out) = self.out.as_mut() else {
            return 0;
        };
        let ch = out.channels;
        let free_frames = out.free_samples() / ch;
        if free_frames < MIN_MIX_FRAMES {
            return 0;
        }
        let frames = free_frames.min(MIX_FRAMES);
        if self.mixer.current().is_none() && !self.mixer.has_next() {
            return 0;
        }
        self.mixer.set_next_gapless(
            (self.smart || self.beat_on) && self.next_id != 0 && self.hint == (self.next_id, true),
        );

        // A-B loop: stop reading exactly at B, then jump the decoder back to A. Audio already
        // queued (also inside the stretcher) keeps playing, so the loop has no gap (when the
        // decoder is quick enough).
        let mut want = frames;
        let fading = self.mixer.is_fading();
        if let Some(cur) = self.mixer.current_mut() {
            let mut limit = None;
            if let Some((a, b)) = self.loop_ab
                && !fading
            {
                match loop_step(cur.source().position_ms(), b, out.rate) {
                    LoopStep::Wrap => {
                        cur.source_mut().seek_ms(a);
                        self.loop_wrap_at = Some(Instant::now());
                        self.loop_wraps
                            .push_back((self.produced + cur.held_output_frames(), b));
                    }
                    LoopStep::Limit(frames) => limit = Some(frames),
                    LoopStep::Free => {}
                }
            }
            if cur.is_stretching() {
                cur.set_limit(limit);
                cur.pump();
            } else if let Some(frames) = limit {
                want = want.min(frames);
            }
        }
        if let Some(next) = self.mixer.next_mut() {
            next.pump();
        }

        let had_next = self.mixer.has_next();
        // The mixer can drop the failed source or switch to a different speed in this call.
        let outgoing_speed = self.mixer.current().map_or(1.0, Tuned::speed);
        self.buf.resize(want * ch, 0.0);
        let mut res = self.mixer.mix(&mut self.buf);
        if self.mixer.take_beat_missed() {
            if let Some(next) = self.mixer.next_mut() {
                next.set_exact_speed(1.0);
            }
            self.beat_planned = 0;
            self.beat_cue = None;
        }
        // Short only because the loop end was reached: the next round jumps back to A.
        res.starved &= !self.mixer.current().is_some_and(|c| c.at_limit());
        if self.mixer.take_crossfade_started() && self.next_id != 0 {
            let _ = self
                .ev_tx
                .send(PlayerEvent::CrossfadeStarted { id: self.next_id });
        }
        // Priming gate: no playable next track at the handover; reported below as
        // `PreloadFailed` with the slot's id.
        let missed = preload_missed(
            &res,
            self.mixer.current().is_some(),
            self.next_token != 0 || self.primes[0].is_some(),
        );
        // The next track took over (crossfade or gapless): tag the end where it happened. An
        // unprimed next track was dropped by the mixer instead (`missed`).
        let mut took_over = 0;
        if had_next && !self.mixer.has_next() && !res.next_unprimed {
            took_over = std::mem::take(&mut self.next_id);
        }
        // A failure belongs to the stream that was current when it failed: the outgoing one,
        // unless it ended cleanly and its successor failed after the switch. The mixer is on
        // the successor from now on, whatever the listener still hears.
        let successor_failed = took_over != 0 && res.ended > 0;
        let failed_id = if successor_failed {
            took_over
        } else {
            self.stream_id
        };
        // The successor itself can already be gone, including its tune.
        let failed_speed = if successor_failed && self.next_tune.0 == took_over {
            f64::from(self.next_tune.1.speed)
        } else {
            outgoing_speed
        };
        if took_over != 0 {
            self.stream_id = took_over;
            self.next_tune = (0, Tune::default());
            let (of, _, end) = self.next_trim;
            self.trim_end_ms = end.filter(|_| of == took_over);
            if let Some(cur) = self.mixer.current() {
                self.tune = cur.tune();
                // A beat-matched song eases back to its own speed from here.
                self.beat_ramp = cur.exact_speed().map(|speed| (speed, self.produced));
            }
            self.beat_planned = 0;
            self.beat_cue = None;
        }
        let written = res.samples / ch;
        let data = &mut self.buf[..res.samples];
        self.crossfeed.process(data);
        self.effects.process(data);
        self.headphone.process(data);
        self.eq.process(data);
        // A controller-side Load can follow TrackEnded even with no mixer successor.
        // Fade within the final frames, keeping the end boundary and sleep timer intact.
        if !had_next && self.next_id == 0 && res.failure.is_none() {
            let remaining = match self.mixer.current() {
                Some(s) if s.is_stretching() => s.draining_frames(),
                Some(s) => s.source().eof_frames(),
                None if res.ended > 0 => Some(0),
                None => None,
            };
            if let Some(left) = remaining {
                self.effects.fade_end(data, left);
            }
        }
        out.write(data);
        out.shared.track_ended.store(
            self.mixer.current().is_none() && !self.mixer.has_next(),
            // Release pairs with the callback's Acquire load: the ring commit above is
            // visible to a callback that sees the flag.
            Ordering::Release,
        );
        self.produced += written as u64;
        let queued = out.queued_frames();
        let rate = out.rate;
        let queued_ms = queued * 1000 / rate.max(1) as u64;
        let rewrapping = self
            .loop_wrap_at
            .is_some_and(|t| t.elapsed() < LOOP_REWRAP_QUIET);
        if res.starved && self.state == PlaybackState::Playing && queued_ms < 100 && !rewrapping {
            self.set_buffering(true);
        } else if self.buffering && written > 0 && !res.starved {
            self.set_buffering(false);
        }
        for _ in 0..res.ended {
            self.ends
                .push_back((self.produced, std::mem::take(&mut took_over)));
        }
        if missed {
            self.next_token = 0;
            // Keep a completed chunk available for an ordinary Load after TrackEnded.
            let id = std::mem::take(&mut self.next_id);
            self.emit(PlayerEvent::PreloadFailed {
                id,
                reason: REASON_NOT_READY.into(),
            });
        }
        match res.failure {
            Some(SourceFailure::Expired { at_ms }) => {
                self.expired_after_mix(failed_id, at_ms, queued, rate, failed_speed);
            }
            Some(SourceFailure::Other(m)) => {
                self.emit(PlayerEvent::Error {
                    id: failed_id,
                    message: m,
                });
                self.set_state(PlaybackState::Stopped);
            }
            None => {}
        }
        written
    }

    /// TrackEnded fires once the listener has heard the end (not when it was merely decoded).
    fn emit_ended(&mut self) {
        let Some(out) = &self.out else { return };
        let consumed = self.produced.saturating_sub(out.queued_frames());
        while self.loop_wraps.front().is_some_and(|w| w.0 <= consumed) {
            self.loop_wraps.pop_front();
        }
        while let Some(&(boundary, successor)) = self.ends.front() {
            if consumed < boundary || self.state != PlaybackState::Playing {
                break;
            }
            self.ends.pop_front();
            self.end_heard(successor);
        }
    }

    /// User volume (perceptual curve) times the sleep-timer fade.
    fn output_gain(&self) -> f32 {
        let gain = if cfg!(target_os = "android") {
            crate::gain::phone_volume_curve(self.volume * 2.0)
        } else {
            crate::gain::volume_curve(self.volume)
        };
        gain * self.fade.gain()
    }

    fn store_volume(&mut self) {
        self.applied_fade = self.fade.gain();
        let g = self.output_gain();
        if let Some(o) = &self.out {
            o.shared.volume.store(g.to_bits(), Ordering::Relaxed);
        }
    }

    /// Advances the sleep fade by the playback time since the last call (it holds while
    /// paused or buffering) and pushes the gain to the audio callback, which ramps to it.
    fn update_fade(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.fade_tick);
        self.fade_tick = now;
        if self.fade.is_idle() {
            return;
        }
        if self.state == PlaybackState::Playing && !self.buffering {
            self.fade.advance(dt.as_secs_f64() * 1000.0);
        }
        if self.fade.gain() != self.applied_fade {
            self.store_volume();
        }
        if self.pause_after_fade && self.fade.is_finished() && self.state == PlaybackState::Playing
        {
            // Silent now: the pause cannot be heard.
            self.pause_after_fade = false;
            self.load_autoplay = false;
            self.set_state(PlaybackState::Paused);
            self.emit(PlayerEvent::FadeFinished);
        }
    }

    fn emit_position(&mut self) {
        if let Some((ms, duration_ms)) = self.heard_position() {
            let event = match self.pending_seek.take() {
                Some(id) => PlayerEvent::PositionAfterSeek {
                    id,
                    load: self.stream_id,
                    ms,
                    duration_ms,
                    seek_gen: self.seek_gen,
                },
                None => PlayerEvent::Position {
                    ms,
                    duration_ms,
                    seek_gen: self.seek_gen,
                },
            };
            self.emit(event);
            self.last_position = Instant::now();
            if !self.near_end_sent
                && let Some(d) = self
                    .mixer
                    .current()
                    .and_then(|s| s.source().end_ms())
                    .map(|end| duration_ms.map_or(end, |d| d.min(end)))
                    .or(duration_ms)
                && near_end(
                    d.saturating_sub(ms),
                    self.mixer.current().map_or(1.0, Tuned::speed),
                    self.cfg.near_end_ms,
                )
                && self.state == PlaybackState::Playing
            {
                self.near_end_sent = true;
                self.emit(PlayerEvent::NearEnd {
                    remaining_ms: d.saturating_sub(ms),
                });
            }
        }
        self.emit_playing_speed();
    }

    /// Reports the speed of the heard stream while beat matching plays it at its own, and once
    /// more when the user's is back.
    fn emit_playing_speed(&mut self) {
        // Between the mixer's switch and the heard take-over the mixer holds the successor:
        // its speed says nothing about what is heard.
        if self.heard_id == 0 || self.heard_id != self.stream_id {
            return;
        }
        let Some((matched, speed)) = self
            .mixer
            .current()
            .map(|c| (c.exact_speed().is_some(), c.speed()))
        else {
            return;
        };
        if matched || self.beat_speed_told {
            self.beat_speed_told = matched;
            self.emit(PlayerEvent::PlayingSpeed {
                id: self.heard_id,
                milli: (speed * 1000.0).round() as u32,
            });
        }
    }

    fn emit_periodic(&mut self) {
        if self.state == PlaybackState::Playing
            && self.last_audio_stats_log.elapsed() >= Duration::from_secs(60)
        {
            if let Some(out) = &self.out {
                // Per-window deltas: a single early glitch is reported once, not every
                // minute, and the normal end of the last track is not counted. `xrun` is
                // printed only when non-zero: cpal's WASAPI backend never reports an
                // output xrun, so its absence says nothing.
                let underruns = out.shared.take_underruns();
                let xruns = out.shared.take_xruns();
                if underruns != 0 || xruns != 0 {
                    let xrun = if xruns != 0 {
                        format!(", xrun={xruns}")
                    } else {
                        String::new()
                    };
                    eprintln!(
                        "[uyarı] flowy-audio: son pencere ses sayaçları underrun_kare={underruns}{xrun}"
                    );
                }
            }
            self.last_audio_stats_log = Instant::now();
        }
        if self.state == PlaybackState::Playing
            && self.last_position.elapsed()
                >= Duration::from_millis(self.cfg.position_interval_ms as u64)
        {
            self.emit_position();
        }
    }
}

/// The speed `frames` after a beat-matched song at `from` took over.
fn ramped_speed(from: f64, frames: u64, rate: u32) -> f64 {
    let t = frames as f64 / (f64::from(rate.max(1)) * BEAT_RAMP_SECS);
    if t >= 1.0 {
        1.0
    } else {
        from + (1.0 - from) * t
    }
}

/// Source milliseconds represented by a number of output frames.
fn source_ms(frames: u64, rate: u32, speed: f64) -> u64 {
    (frames as f64 * 1000.0 * speed / f64::from(rate.max(1))) as u64
}

fn near_end(remaining_ms: u64, speed: f64, window_ms: u32) -> bool {
    remaining_ms as f64 / speed <= f64::from(window_ms)
}

/// What the A-B loop asks of the next mix call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopStep {
    /// B was reached: jump the decoder back to A.
    Wrap,
    /// Mix at most this many frames: B is that close.
    Limit(usize),
    /// Past B beyond the wrap window (the listener sought away): the loop stays dormant.
    Free,
}

fn loop_step(pos_ms: u64, b_ms: u64, rate: u32) -> LoopStep {
    if pos_ms < b_ms {
        let frames = ((b_ms - pos_ms) * u64::from(rate) / 1000).max(1);
        LoopStep::Limit(frames as usize)
    } else if pos_ms < b_ms + LOOP_WRAP_WINDOW_MS {
        LoopStep::Wrap
    } else {
        LoopStep::Free
    }
}

/// Decode-ahead is source time: a faster track needs proportionally more of it.
fn set_lookahead(s: &mut Tuned<TrackSource>, ms: u32) {
    let ms = (f64::from(ms) * s.speed().max(1.0)) as u32;
    s.source_mut().set_lookahead_ms(ms);
}

/// The handover found no playable next track: it was still opening (`next_pending`) or it was
/// open but had no PCM yet (dropped by the mixer). The core then loads the next track normally.
fn preload_missed(res: &MixResult, has_current: bool, next_pending: bool) -> bool {
    res.next_unprimed || (res.ended > 0 && !has_current && next_pending)
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod test_common;

#[cfg(test)]
mod tests {
    #[test]
    fn headphone_command_payload_is_copy() {
        fn assert_copy<T: Copy>(_: fn(T) -> PlayerCommand) {}
        assert_copy(PlayerCommand::SetHeadphoneEq);
    }

    #[test]
    fn a_missing_preferred_device_is_adopted_when_it_appears() {
        // Started on the default because "bt" was unplugged: the stream plays on `None`.
        assert!(needs_reopen(None, &Some("bt".into())));
        // Already on it, or the default asked for the default: nothing to do.
        assert!(!needs_reopen(Some("bt"), &Some("bt".into())));
        assert!(!needs_reopen(None, &None));
        // Back to the default from a named device.
        assert!(needs_reopen(Some("bt"), &None));
        assert!(needs_reopen(Some("bt"), &Some("usb".into())));
    }

    use super::*;
    use crate::decoder::SourceOptions;
    use test_common::{Behavior, fixture, serve, stream};

    #[test]
    fn changing_output_device_resets_fallback_notice_without_reopening() {
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, _ev_rx) = unbounded();
        let mut engine =
            Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        engine.headless = true;
        engine.output_device = Some("broken".into());
        engine.fallback_told = Some("broken".into());

        engine.handle(PlayerCommand::SetOutputDevice(None));
        assert_eq!(engine.fallback_told, None);

        engine.fallback_told = Some("broken".into());
        engine.handle(PlayerCommand::SetOutputDevice(Some("broken".into())));
        assert_eq!(engine.fallback_told, None);
    }

    #[test]
    fn near_end_uses_output_time_at_both_fast_and_slow_speeds() {
        assert!(near_end(30_000, 2.0, 15_000));
        assert!(!near_end(30_001, 2.0, 15_000));
        assert!(!near_end(15_000, 0.5, 15_000));
        assert!(near_end(7_500, 0.5, 15_000));
        assert!(near_end(15_000, 1.0, 15_000));
    }

    #[test]
    fn an_expired_source_rewinds_the_queued_audio_at_its_own_speed() {
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        for (speed, expected) in [(2.0, 9_400), (0.5, 9_850), (1.0, 9_700)] {
            e.expired_after_mix(7, 10_000, 14_400, 48_000, speed);
            assert!(ev_rx.try_iter().any(|event| matches!(
                event,
                PlayerEvent::StreamExpired { id: 7, at_ms } if at_ms == expected
            )));
        }
    }

    #[test]
    fn a_loop_boundary_still_inside_the_stretcher_counts_towards_the_lag() {
        let (mut e, _rx, _srv) = headless_with_current();
        e.mixer.current_mut().unwrap().set_tune(Tune {
            speed: 2.0,
            ..Tune::default()
        });
        e.produced = 4_800;
        e.loop_wraps.push_back((7_200, 10_000));
        assert_eq!(e.heard_position().unwrap().0, 9_900);
        e.produced = 6_000;
        assert_eq!(e.heard_position().unwrap().0, 9_950);
    }

    #[test]
    fn loop_boundaries() {
        // Before B: mix only up to B (1 ms = 48 frames at 48 kHz), never zero frames.
        assert_eq!(loop_step(9_000, 10_000, 48_000), LoopStep::Limit(48_000));
        assert_eq!(loop_step(9_999, 10_000, 48_000), LoopStep::Limit(48));
        // At B (and a hair past it): wrap.
        assert_eq!(loop_step(10_000, 10_000, 48_000), LoopStep::Wrap);
        assert_eq!(loop_step(10_049, 10_000, 48_000), LoopStep::Wrap);
        // A seek well beyond B leaves the loop dormant.
        assert_eq!(loop_step(10_050, 10_000, 48_000), LoopStep::Free);
        assert_eq!(loop_step(60_000, 10_000, 48_000), LoopStep::Free);
    }

    #[test]
    fn loop_commands_validate_clear_and_disable_the_crossfade() {
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, _ev_rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;
        e.handle(PlayerCommand::SetCrossfadeMs(4_000));
        // Too short: ignored.
        e.handle(PlayerCommand::SetLoop(Some((1_000, 1_300))));
        assert_eq!(e.loop_ab, None);
        e.handle(PlayerCommand::SetLoop(Some((1_000, 9_000))));
        assert_eq!(e.loop_ab, Some((1_000, 9_000)));
        e.handle(PlayerCommand::SetLoop(None));
        assert_eq!(e.loop_ab, None);
    }

    #[test]
    fn a_loop_survives_only_a_reload_inside_it() {
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, _ev_rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;
        let stream = stream("http://127.0.0.1:9/x.m4a".into(), None);
        e.handle(PlayerCommand::SetLoop(Some((1_000, 9_000))));
        e.handle(PlayerCommand::Load {
            stream: stream.clone(),
            start_ms: 4_000,
            autoplay: true,
            id: 1,
        });
        assert_eq!(e.loop_ab, Some((1_000, 9_000)), "expiry reload mid-loop");
        e.handle(PlayerCommand::Load {
            stream,
            start_ms: 0,
            autoplay: true,
            id: 1,
        });
        assert_eq!(e.loop_ab, None, "a new track clears the loop");
    }

    #[test]
    fn tune_engages_the_stretcher_and_a_flush_releases_it_at_the_identity() {
        let (mut e, _rx, _srv) = headless_with_current();
        let set = |e: &mut Engine, speed: f32| {
            e.handle(PlayerCommand::SetTune {
                speed,
                pitch_semitones: 0.0,
                preserve_pitch: true,
            });
        };
        let stretching = |e: &Engine| e.mixer.current().unwrap().is_stretching();
        assert!(!stretching(&e));
        set(&mut e, 1.25);
        assert!(stretching(&e));
        // Back to normal: the stretcher stays in the path (cutting it mid-stream would click)…
        set(&mut e, 1.0);
        assert!(stretching(&e));
        // …until a flush (seek, load) restarts the stream.
        e.flush_output();
        assert!(!stretching(&e));
        // Out-of-range values are clamped.
        e.handle(PlayerCommand::SetTune {
            speed: 9.0,
            pitch_semitones: -40.0,
            preserve_pitch: false,
        });
        assert_eq!(e.tune.speed, 2.0);
        assert_eq!(e.tune.pitch_semitones, -6.0);
    }

    #[test]
    fn the_next_track_gets_its_own_speed_or_the_current_one() {
        let (mut e, _rx, _srv) = headless_with_current();
        let (mut next, _rx2, _srv2) = headless_with_current();
        let speed = |v: f32| Tune {
            speed: v,
            ..Tune::default()
        };
        let set = |e: &mut Engine, v: f32| {
            e.handle(PlayerCommand::SetTune {
                speed: v,
                pitch_semitones: 0.0,
                preserve_pitch: true,
            });
        };
        e.next_id = 7;
        set(&mut e, 1.5);
        assert_eq!(e.wanted_next_tune(), speed(1.5), "no values of its own");
        // Values for a preload that is not the next one are ignored.
        e.handle(PlayerCommand::SetNextTune {
            id: 6,
            tune: speed(0.5),
        });
        assert_eq!(e.wanted_next_tune(), speed(1.5));
        // The preloaded source is open and waits for the handover.
        e.mixer.set_next(next.mixer.take_current());
        e.handle(PlayerCommand::SetNextTune {
            id: 7,
            tune: speed(0.75),
        });
        assert_eq!(e.mixer.next_mut().unwrap().tune(), speed(0.75));
        // The current track's slider does not touch it any more.
        set(&mut e, 2.0);
        assert_eq!(e.mixer.next_mut().unwrap().tune(), speed(0.75));
        assert_eq!(e.mixer.current().unwrap().tune(), speed(2.0));
        // A loaded track starts with the last `SetTune`.
        assert_eq!(e.tune, speed(2.0));
    }

    #[test]
    fn unprimed_next_at_the_boundary_is_a_preload_failure() {
        let res = MixResult {
            ended: 1,
            next_unprimed: true,
            ..MixResult::default()
        };
        assert!(preload_missed(&res, false, false));
    }

    #[test]
    fn next_still_opening_at_the_boundary_is_a_preload_failure() {
        let res = MixResult {
            ended: 1,
            ..MixResult::default()
        };
        assert!(preload_missed(&res, false, true));
        assert!(!preload_missed(&res, false, false), "nothing queued");
        assert!(
            !preload_missed(&res, true, true),
            "the next track took over"
        );
    }

    #[test]
    fn ordinary_mixing_is_not_a_preload_failure() {
        assert!(!preload_missed(&MixResult::default(), true, true));
    }

    /// An engine without an output device, with a real (local HTTP) track as current.
    fn headless_with_current() -> (Engine, Receiver<PlayerEvent>, test_common::TestServer) {
        let body = fixture();
        let srv = serve(body.clone(), Behavior::Normal);
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;
        let src = TrackSource::open_with(
            shared_client(),
            stream(srv.url("/tone.m4a"), Some(body.len() as u64)),
            Arc::new(NoRewrite),
            48_000,
            2,
            0,
            SourceOptions {
                normalize: false,
                skip_silence: false,
            },
        )
        .expect("open fixture");
        e.mixer
            .set_current(Some(Tuned::new(src, 48_000, 2, Tune::default())));
        e.state = PlaybackState::Playing;
        (e, ev_rx, srv)
    }

    #[test]
    fn a_seek_reports_a_pending_track_end_before_the_new_position() {
        let (mut e, rx, _srv) = headless_with_current();
        // The mixer already moved on to the incoming track (current); the end of the
        // outgoing one still waits in the output ring, not heard yet.
        e.ends.push_back((48_000, 1));
        e.handle(PlayerCommand::Seek(1_000));
        let evs: Vec<PlayerEvent> = rx.try_iter().collect();
        let ended: Vec<usize> = evs
            .iter()
            .enumerate()
            .filter(|(_, ev)| matches!(ev, PlayerEvent::TrackEnded))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(ended.len(), 1, "{evs:?}");
        let position = evs
            .iter()
            .position(|ev| matches!(ev, PlayerEvent::Position { seek_gen: 1, .. }))
            .expect("position after the seek");
        assert!(ended[0] < position, "{evs:?}");
        assert!(e.ends.is_empty());
        // Nothing is reported twice later on.
        e.emit_ended();
        assert!(
            rx.try_iter()
                .all(|ev| !matches!(ev, PlayerEvent::TrackEnded))
        );
    }

    #[test]
    fn a_discarded_last_track_end_stops_the_engine() {
        // Device reopen after the last track was fully mixed: no current source, its end
        // still queued for the lost device. Reported like a heard end, the engine stops.
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;
        e.state = PlaybackState::Playing;
        e.ends.push_back((48_000, 0));
        e.report_pending_ends();
        let evs: Vec<PlayerEvent> = rx.try_iter().collect();
        assert_eq!(
            evs,
            [
                PlayerEvent::TrackEnded,
                PlayerEvent::State(PlaybackState::Stopped)
            ]
        );
        assert_eq!(e.state, PlaybackState::Stopped);
    }

    #[test]
    fn a_seek_reported_end_keeps_playing_the_current_track() {
        let (mut e, rx, _srv) = headless_with_current();
        e.ends.push_back((48_000, 1));
        e.handle(PlayerCommand::Seek(1_000));
        assert!(
            rx.try_iter()
                .all(|ev| ev != PlayerEvent::State(PlaybackState::Stopped))
        );
        assert_eq!(e.state, PlaybackState::Playing);
    }

    #[test]
    fn a_heard_end_reports_the_track_that_took_over() {
        let (mut e, rx, _srv) = headless_with_current();
        // A -> B happened (id 1); C was requested for the next slot afterwards (id 2).
        e.ends.push_back((48_000, 1));
        e.next_id = 2;
        e.report_pending_ends();
        let evs: Vec<PlayerEvent> = rx.try_iter().collect();
        assert_eq!(
            evs,
            [PlayerEvent::TakeOver { id: 1 }, PlayerEvent::TrackEnded],
            "{evs:?}"
        );
        assert_eq!(e.next_id, 2, "the new slot request is untouched");
    }

    #[test]
    fn play_resumes_when_only_a_track_end_is_left_in_the_ring() {
        // The minute timer paused the engine after the last source was consumed, its end
        // audio still in the output ring: Play must resume so the end can be heard.
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, _rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;
        e.state = PlaybackState::Paused;
        e.ends.push_back((48_000, 0));
        e.handle(PlayerCommand::Play);
        assert_eq!(e.state, PlaybackState::Playing);
        assert_eq!(
            e.ends.len(),
            1,
            "the end is still reported when it is heard"
        );
    }

    #[test]
    fn stop_drops_pending_track_ends() {
        let (mut e, rx, _srv) = headless_with_current();
        e.ends.push_back((48_000, 1));
        e.handle(PlayerCommand::Stop);
        let evs: Vec<PlayerEvent> = rx.try_iter().collect();
        assert!(
            !evs.iter().any(|ev| matches!(ev, PlayerEvent::TrackEnded)),
            "{evs:?}"
        );
        assert!(e.ends.is_empty());
    }

    /// Local files through the engine's own load, seek, preload and handover paths (no device).
    struct OneDir(std::path::PathBuf);

    impl crate::local::LocalFiles for OneDir {
        fn open(&self, id: &str) -> Result<crate::local::LocalFile, crate::local::LocalOpenError> {
            let path = self.0.join(id);
            let file = std::fs::File::open(&path)
                .map_err(|_| crate::local::LocalOpenError::Missing("dosya yok".into()))?;
            let len = file.metadata().map(|m| m.len()).unwrap_or(0);
            Ok(crate::local::LocalFile {
                file,
                len,
                ext: Some("wav".into()),
            })
        }
    }

    fn tiny_wav(secs: f32) -> Vec<u8> {
        let rate = 44_100u32;
        let frames = (rate as f32 * secs) as usize;
        let mut data = Vec::new();
        for i in 0..frames {
            let v =
                ((i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 9000.0) as i16;
            data.extend(v.to_le_bytes());
            data.extend(v.to_le_bytes());
        }
        let mut w = Vec::new();
        w.extend(b"RIFF");
        w.extend((36 + data.len() as u32).to_le_bytes());
        w.extend(b"WAVEfmt ");
        w.extend(16u32.to_le_bytes());
        w.extend(1u16.to_le_bytes());
        w.extend(2u16.to_le_bytes());
        w.extend(rate.to_le_bytes());
        w.extend((rate * 4).to_le_bytes());
        w.extend(4u16.to_le_bytes());
        w.extend(16u16.to_le_bytes());
        w.extend(b"data");
        w.extend((data.len() as u32).to_le_bytes());
        w.extend(data);
        w
    }

    fn wait_loaded(e: &mut Engine) {
        let l = e
            .load_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("a source finished opening");
        e.on_loaded(l);
    }

    /// The local opener is process-global: tests that install one run one at a time.
    static LOCAL_OPENER: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn local_files_play_through_load_seek_preload_and_handover() {
        let _serial = LOCAL_OPENER.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one"), tiny_wav(1.5)).unwrap();
        std::fs::write(dir.path().join("two"), tiny_wav(1.5)).unwrap();
        crate::local::install(Arc::new(OneDir(dir.path().to_path_buf())));
        let local = |id: &str| crate::local::stream_for(id, 1, Some("wav"));

        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;

        // Load: no network, no cache.
        e.handle(PlayerCommand::Load {
            stream: local("one"),
            start_ms: 0,
            autoplay: true,
            id: 1,
        });
        wait_loaded(&mut e);
        assert!(e.mixer.current().is_some());
        assert_eq!(e.state, PlaybackState::Playing);
        let dur = e.mixer.current().unwrap().source().duration_ms().unwrap();
        assert!((1450..=1550).contains(&dur), "duration {dur}");

        // Seek.
        e.handle(PlayerCommand::Seek(900));
        assert_eq!(e.mixer.current().unwrap().source().position_ms(), 900);

        // Preload: ready at once (nothing to warm), opened at the handover.
        e.handle(PlayerCommand::Preload {
            stream: local("two"),
            id: 7,
        });
        let (token, reader) = e.prime_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(reader.is_none());
        let prime = e
            .primes
            .iter_mut()
            .flatten()
            .find(|p| p.token == token)
            .unwrap();
        prime.ready = true;
        e.prepare_next();
        wait_loaded(&mut e);
        assert!(
            e.mixer.has_next(),
            "the next local file is queued for the handover"
        );

        // A file that vanished reports a load failure for the current track.
        std::fs::remove_file(dir.path().join("one")).unwrap();
        e.handle(PlayerCommand::Load {
            stream: local("one"),
            start_ms: 0,
            autoplay: true,
            id: 41,
        });
        wait_loaded(&mut e);
        let evs: Vec<PlayerEvent> = ev_rx.try_iter().collect();
        assert!(
            evs.contains(&PlayerEvent::LoadStarted { id: 41 }),
            "the load is acknowledged under its own id: {evs:?}"
        );
        assert!(
            evs.iter()
                .any(|ev| matches!(ev, PlayerEvent::Error { id: 41, .. })),
            "the failure carries the failed load's id: {evs:?}"
        );
        assert_eq!(e.state, PlaybackState::Stopped);
    }

    #[test]
    fn a_seek_at_the_boundary_is_deferred_not_applied_to_the_successor() {
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;
        // The mixer is already on stream 6; the listener still hears stream 5.
        e.stream_id = 6;
        e.heard_id = 5;
        e.handle(PlayerCommand::SeekTracked {
            ms: 900,
            id: 3,
            load: 5,
        });
        assert_eq!(e.pending_seek, None);
        e.handle(PlayerCommand::SeekTracked {
            ms: 900,
            id: 4,
            load: 9,
        });
        let evs: Vec<PlayerEvent> = ev_rx.try_iter().collect();
        assert_eq!(evs, [PlayerEvent::SeekDeferred { id: 3, load: 5 }]);
    }

    #[test]
    fn a_seek_aimed_at_an_earlier_load_is_dropped() {
        let _serial = LOCAL_OPENER.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one"), tiny_wav(1.5)).unwrap();
        std::fs::write(dir.path().join("two"), tiny_wav(1.5)).unwrap();
        crate::local::install(Arc::new(OneDir(dir.path().to_path_buf())));
        let local = |id: &str| crate::local::stream_for(id, 1, Some("wav"));
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;
        e.handle(PlayerCommand::Load {
            stream: local("one"),
            start_ms: 0,
            autoplay: true,
            id: 10,
        });
        // B replaced A before A opened; a seek for A arrives afterwards.
        e.handle(PlayerCommand::Load {
            stream: local("two"),
            start_ms: 0,
            autoplay: true,
            id: 11,
        });
        e.handle(PlayerCommand::SeekTracked {
            ms: 900,
            id: 77,
            load: 10,
        });
        assert_eq!(e.pending_seek, None, "a stale seek changes nothing");
        // A's own result is superseded (ignored); B's is the current one.
        for _ in 0..2 {
            if e.mixer.current().is_none() {
                wait_loaded(&mut e);
            }
        }
        assert_eq!(e.mixer.current().unwrap().source().position_ms(), 0);
        // A seek for the load that is current is applied and acknowledged with its own id.
        e.handle(PlayerCommand::SeekTracked {
            ms: 900,
            id: 78,
            load: 11,
        });
        assert_eq!(e.mixer.current().unwrap().source().position_ms(), 900);
        let evs: Vec<PlayerEvent> = ev_rx.try_iter().collect();
        assert!(evs.contains(&PlayerEvent::Loaded { id: 11 }), "{evs:?}");
        assert!(
            evs.iter().any(|ev| matches!(
                ev,
                PlayerEvent::PositionAfterSeek {
                    id: 78,
                    load: 11,
                    ..
                }
            )),
            "{evs:?}"
        );
        assert!(
            !evs.iter()
                .any(|ev| matches!(ev, PlayerEvent::PositionAfterSeek { id: 77, .. })),
            "{evs:?}"
        );
    }

    use crate::mixer::FrameSource;

    fn local_source(dir: &std::path::Path, id: &str, secs: f32) -> TrackSource {
        std::fs::write(dir.join(id), tiny_wav(secs)).unwrap();
        TrackSource::open_local(
            Arc::new(OneDir(dir.to_path_buf())),
            id,
            (48_000, 2),
            0,
            SourceOptions {
                normalize: false,
                skip_silence: false,
            },
        )
        .expect("open wav")
    }

    /// Reads to the end of the pass; returns the frames read.
    fn drain(s: &mut TrackSource) -> u64 {
        let mut buf = [0.0f32; 960];
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut samples = 0;
        while !s.finished() {
            let n = s.read(&mut buf);
            samples += n;
            if n == 0 {
                assert!(Instant::now() < deadline, "decoder stalled");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        samples as u64 / 2
    }

    #[test]
    fn a_trimmed_end_ends_the_song_unless_the_listener_went_past_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = local_source(dir.path(), "a", 3.0);
        s.set_trim_end_ms(Some(1_000));
        assert_eq!(s.end_ms(), Some(1_000));
        assert_eq!(s.remaining_frames(), Some(48_000));
        assert_eq!(
            s.eof_frames(),
            Some(48_000),
            "the end is known for the fade"
        );
        assert_eq!(drain(&mut s), 48_000);

        // Sought into the cut part: heard to the natural end.
        s.seek_ms(2_000);
        assert_eq!(s.end_ms(), Some(3_000));
        assert!(drain(&mut s) > 40_000);

        // Back inside: the cut applies again.
        s.seek_ms(500);
        assert_eq!(drain(&mut s), 24_000);

        // An A-B loop reaching beyond the cut wins over it.
        s.seek_ms(0);
        s.set_loop_b_ms(Some(2_000));
        assert_eq!(s.end_ms(), Some(3_000));
        s.set_loop_b_ms(None);
        assert_eq!(s.end_ms(), Some(1_000));

        // An end at or past the duration cuts nothing.
        s.set_trim_end_ms(Some(9_000));
        assert_eq!(s.end_ms(), Some(3_000));
    }

    #[test]
    fn a_trim_taken_off_while_the_next_song_opens_starts_it_at_zero_and_rearms_near_end() {
        let _serial = LOCAL_OPENER.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one"), tiny_wav(3.0)).unwrap();
        std::fs::write(dir.path().join("two"), tiny_wav(3.0)).unwrap();
        crate::local::install(Arc::new(OneDir(dir.path().to_path_buf())));
        let local = |id: &str| crate::local::stream_for(id, 1, Some("wav"));
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, _ev_rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;
        e.handle(PlayerCommand::Load {
            stream: local("one"),
            // Close enough to the end that the next song is opened at once.
            start_ms: 1_500,
            autoplay: true,
            id: 9,
        });
        wait_loaded(&mut e);

        // The same end again is not news; another one is.
        let trim = |end_ms| PlayerCommand::SetTrim { load: 9, end_ms };
        e.handle(trim(Some(2_000)));
        e.near_end_sent = true;
        e.handle(trim(Some(2_000)));
        assert!(e.near_end_sent);
        e.handle(trim(None));
        assert!(!e.near_end_sent);

        e.handle(PlayerCommand::Preload {
            stream: local("two"),
            id: 1,
        });
        let next_trim = |start_ms| PlayerCommand::SetNextTrim {
            id: 1,
            start_ms,
            end_ms: None,
        };
        e.handle(next_trim(1_500));
        let (token, reader) = e
            .prime_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("a local file is primed at once");
        let prime = e.primes[0].as_mut().expect("priming");
        assert_eq!(prime.token, token);
        prime.ready = true;
        prime.reader = reader;
        e.prepare_next();
        e.handle(next_trim(0));
        wait_loaded(&mut e);
        assert_eq!(
            e.mixer
                .next_mut()
                .expect("next opened")
                .source()
                .position_ms(),
            0
        );
    }

    #[test]
    fn a_beat_cue_starts_the_fade_on_the_beat_and_the_speed_eases_back() {
        let _serial = LOCAL_OPENER.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one"), tiny_wav(3.0)).unwrap();
        std::fs::write(dir.path().join("two"), tiny_wav(3.0)).unwrap();
        crate::local::install(Arc::new(OneDir(dir.path().to_path_buf())));
        let local = |id: &str| crate::local::stream_for(id, 1, Some("wav"));
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;
        e.handle(PlayerCommand::SetCrossfadeMs(1_000));
        e.handle(PlayerCommand::Load {
            stream: local("one"),
            start_ms: 0,
            autoplay: true,
            id: 9,
        });
        wait_loaded(&mut e);
        e.handle(PlayerCommand::Preload {
            stream: local("two"),
            id: 1,
        });
        let grid = |period_ms, anchor_ms| BeatGrid {
            period_ms,
            anchor_ms,
        };
        e.handle(PlayerCommand::SetBeatCue {
            id: 1,
            cue: Some((grid(500.0, 0.0), grid(510.0, 100.0))),
        });
        // Off: the cue changes nothing.
        assert_eq!(e.wanted_beat(48_000), None);
        e.handle(PlayerCommand::SetBeatMatch(true));
        let (frames, speed) = e.wanted_beat(48_000).expect("planned");
        assert!((speed - 1.02).abs() < 1e-9);
        assert!((frames as i64 - 52_706).abs() < 100, "{frames}");
        // The user's speed and silence skipping win.
        e.skip_silence = true;
        assert_eq!(e.wanted_beat(48_000), None);
        e.skip_silence = false;
        e.tune.speed = 1.25;
        assert_eq!(e.wanted_beat(48_000), None);
        e.tune.speed = 1.0;

        let (token, reader) = e
            .prime_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("a local file is primed at once");
        let prime = e.primes[0].as_mut().expect("priming");
        assert_eq!(prime.token, token);
        prime.ready = true;
        prime.reader = reader;
        let read = e.mixer.current().unwrap().source().position_ms();
        e.prepare_next();
        wait_loaded(&mut e);
        e.plan_beat(48_000);
        assert_eq!(e.mixer.next_mut().expect("next").exact_speed(), Some(speed));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !e.mixer.next_mut().expect("next").primed() {
            e.mixer.next_mut().expect("next").pump();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        let (_, fade_at) = mix_one(&mut e);
        let at_ms = read + fade_at.expect("crossfaded") / 48;
        assert!(at_ms.abs_diff(1_902) <= 5, "{at_ms}");

        // The song that took over eases back to its own speed, and says so.
        let told = |rx: &Receiver<PlayerEvent>| {
            rx.try_iter()
                .filter_map(|ev| match ev {
                    PlayerEvent::PlayingSpeed { id, milli } => Some((id, milli)),
                    _ => None,
                })
                .last()
        };
        e.emit_position();
        assert_eq!(told(&ev_rx), Some((9, 1_020)));
        // The mixer has switched but the listener still hears the old song: nothing is said
        // until the boundary, where the successor's speed is reported under its own id.
        e.stream_id = 1;
        e.emit_position();
        assert_eq!(told(&ev_rx), None);
        e.end_heard(1);
        assert_eq!(told(&ev_rx), Some((1, 1_020)));
        e.beat_ramp = Some((speed, 0));
        e.produced = 4 * 48_000;
        e.ramp_beat_speed(48_000);
        let half = e.mixer.current().unwrap().exact_speed().unwrap();
        assert!((half - 1.01).abs() < 1e-9, "{half}");
        e.produced = 8 * 48_000;
        e.ramp_beat_speed(48_000);
        assert_eq!(e.mixer.current().unwrap().exact_speed(), None);
        assert_eq!(e.beat_ramp, None);
        e.emit_position();
        assert_eq!(told(&ev_rx), Some((1, 1_000)));
        e.emit_position();
        assert_eq!(told(&ev_rx), None);
    }

    #[test]
    fn matching_switched_on_after_the_preload_leaves_that_transition_alone() {
        let _serial = LOCAL_OPENER.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one"), tiny_wav(3.0)).unwrap();
        std::fs::write(dir.path().join("two"), tiny_wav(3.0)).unwrap();
        crate::local::install(Arc::new(OneDir(dir.path().to_path_buf())));
        let local = |id: &str| crate::local::stream_for(id, 1, Some("wav"));
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, _ev_rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;
        e.handle(PlayerCommand::SetCrossfadeMs(1_000));
        e.handle(PlayerCommand::Load {
            stream: local("one"),
            start_ms: 0,
            autoplay: true,
            id: 9,
        });
        wait_loaded(&mut e);
        e.handle(PlayerCommand::Preload {
            stream: local("two"),
            id: 1,
        });
        let grid = |period_ms| BeatGrid {
            period_ms,
            anchor_ms: 0.0,
        };
        e.handle(PlayerCommand::SetBeatCue {
            id: 1,
            cue: Some((grid(500.0), grid(510.0))),
        });
        let (token, reader) = e
            .prime_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("a local file is primed at once");
        let prime = e.primes[0].as_mut().expect("priming");
        assert_eq!(prime.token, token);
        prime.ready = true;
        prime.reader = reader;
        e.prepare_next();
        wait_loaded(&mut e);
        e.handle(PlayerCommand::SetBeatMatch(true));
        assert!(e.wanted_beat(48_000).is_some());
        e.plan_beat(48_000);
        let next = e.mixer.next_mut().expect("next");
        assert_eq!((next.exact_speed(), next.is_stretching()), (None, false));
        assert_eq!(e.beat_planned, 0);
    }

    #[test]
    fn a_beat_start_that_is_already_past_is_not_planned() {
        let _serial = LOCAL_OPENER.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one"), tiny_wav(3.0)).unwrap();
        crate::local::install(Arc::new(OneDir(dir.path().to_path_buf())));
        let (_cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, _ev_rx) = unbounded();
        let mut e = Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
        e.headless = true;
        e.handle(PlayerCommand::SetCrossfadeMs(1_000));
        e.handle(PlayerCommand::Load {
            stream: crate::local::stream_for("one", 1, Some("wav")),
            start_ms: 0,
            autoplay: true,
            id: 9,
        });
        wait_loaded(&mut e);
        let grid = BeatGrid {
            period_ms: 500.0,
            anchor_ms: 0.0,
        };
        e.handle(PlayerCommand::SetBeatMatch(true));
        e.next_id = 1;
        e.handle(PlayerCommand::SetBeatCue {
            id: 1,
            cue: Some((grid, grid)),
        });
        assert!(e.wanted_beat(48_000).is_some());
        // Half a second of the song is left, less than the fade.
        let mut buf = vec![0.0; 960];
        let deadline = Instant::now() + Duration::from_secs(5);
        while e
            .mixer
            .current()
            .and_then(|c| c.remaining_frames())
            .is_none_or(|left| left > 24_000)
        {
            e.mixer.mix(&mut buf);
            assert!(Instant::now() < deadline);
        }
        assert_eq!(e.wanted_beat(48_000), None);
    }

    /// Mixes until the current song has ended; returns the frames it took and whether a
    /// crossfade started (and after how many frames).
    fn mix_one(e: &mut Engine) -> (u64, Option<u64>) {
        // 1 ms pieces: little of the successor is counted with the ending song.
        let mut buf = vec![0.0f32; 96];
        let deadline = Instant::now() + Duration::from_secs(10);
        let (mut frames, mut fade_at) = (0u64, None);
        loop {
            let res = e.mixer.mix(&mut buf);
            if e.mixer.take_crossfade_started() {
                fade_at = Some(frames);
            }
            frames += res.samples as u64 / 2;
            if res.ended > 0 {
                return (frames, fade_at);
            }
            assert!(!res.next_unprimed);
            assert!(Instant::now() < deadline, "mix stalled");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn the_engine_trims_both_songs_of_a_gapless_and_a_crossfaded_handover() {
        let _serial = LOCAL_OPENER.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("one"), tiny_wav(3.0)).unwrap();
        std::fs::write(dir.path().join("two"), tiny_wav(3.0)).unwrap();
        crate::local::install(Arc::new(OneDir(dir.path().to_path_buf())));
        let local = |id: &str| crate::local::stream_for(id, 1, Some("wav"));
        for crossfade_ms in [0, 500] {
            let (_cmd_tx, cmd_rx) = unbounded();
            let (ev_tx, _ev_rx) = unbounded();
            let mut e =
                Engine::with_output(EngineConfig::default(), cmd_rx, ev_tx, None, 48_000, 2);
            e.headless = true;
            e.handle(PlayerCommand::SetCrossfadeMs(crossfade_ms));
            e.handle(PlayerCommand::Load {
                stream: local("one"),
                start_ms: 1_000,
                autoplay: true,
                id: 9,
            });
            // Another stream's trim is ignored.
            e.handle(PlayerCommand::SetTrim {
                load: 8,
                end_ms: Some(1_100),
            });
            e.handle(PlayerCommand::SetTrim {
                load: 9,
                end_ms: Some(2_000),
            });
            wait_loaded(&mut e);
            e.handle(PlayerCommand::Preload {
                stream: local("two"),
                id: 1,
            });
            e.handle(PlayerCommand::SetNextTrim {
                id: 1,
                start_ms: 1_500,
                end_ms: Some(2_500),
            });
            let (token, reader) = e
                .prime_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("a local file is primed at once");
            let prime = e.primes[0].as_mut().expect("priming");
            assert_eq!(prime.token, token);
            prime.ready = true;
            prime.reader = reader;
            // Opened although the song's own end is still far: the trimmed one is near.
            e.prepare_next();
            wait_loaded(&mut e);
            let next = e.mixer.next_mut().expect("next opened").source();
            assert_eq!(next.position_ms(), 1_500);
            assert_eq!(next.end_ms(), Some(2_500));
            while !e.mixer.next_mut().expect("next").primed() {
                std::thread::sleep(Duration::from_millis(1));
            }

            let (frames, fade_at) = mix_one(&mut e);
            assert!(
                (47_900..=48_100).contains(&frames),
                "{crossfade_ms}: {frames}"
            );
            assert_eq!(fade_at.is_some(), crossfade_ms > 0);
            if let Some(at) = fade_at {
                assert!((23_900..=24_100).contains(&at), "{at}");
            }
            // The successor plays from its trimmed start to its trimmed end. In a crossfade
            // its first 500 ms were already mixed.
            let (frames, _) = mix_one(&mut e);
            let want = 48_000 - u64::from(crossfade_ms) * 48;
            assert!(
                (want - 100..=want + 100).contains(&frames),
                "{crossfade_ms}: {frames}"
            );
        }
    }
}
