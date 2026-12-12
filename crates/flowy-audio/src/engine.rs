//! The audio thread: owns the output device, the mixer and all decoding; controlled by commands.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use flowy_plugin_api::{AudioStream, NoRewrite, UrlRewriter};

use crate::cache::{AudioCache, CacheKey};
use crate::decoder::{DecodeError, TrackSource};
use crate::gain::volume_curve;
use crate::mixer::{MixResult, Mixer, SourceFailure};
use crate::output::Output;
use crate::range_reader::{RangeReader, shared_client};

const MIX_FRAMES: usize = 1024;
const MIN_MIX_FRAMES: usize = 128;
const IDLE_WAIT: Duration = Duration::from_millis(5);
const DEVICE_RETRY: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub enum PlayerCommand {
    Load {
        stream: AudioStream,
        start_ms: u64,
        autoplay: bool,
    },
    Preload {
        stream: AudioStream,
    },
    /// Like `Load`, read through the disk cache entry of `key` (needs `EngineConfig::cache`).
    /// A complete entry plays without any network request (`stream.url` is then unused).
    LoadCached {
        stream: AudioStream,
        key: CacheKey,
        start_ms: u64,
        autoplay: bool,
    },
    /// Like `Preload`, through the disk cache.
    PreloadCached {
        stream: AudioStream,
        key: CacheKey,
    },
    /// Fetches the start of an upcoming track into the cache (or just warms the connection
    /// to its host when `key` is `None` or caching is off). Never affects playback.
    Prefetch {
        stream: AudioStream,
        key: Option<CacheKey>,
    },
    /// Warm a second upcoming track without scheduling it in the mixer.
    Prime {
        stream: AudioStream,
    },
    /// Like `Prime`, through the disk cache.
    PrimeCached {
        stream: AudioStream,
        key: CacheKey,
    },
    ClearPreload,
    Play,
    Pause,
    Seek(u64),
    SeekTracked {
        ms: u64,
        id: u64,
    },
    SetVolume(f32),
    SetCrossfadeMs(u32),
    SetNormalize(bool),
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
}

/// Start of the [`PlayerEvent::Error`] message when the output device failed (the source
/// itself is fine).
pub const DEVICE_ERROR_PREFIX: &str = "audio device unavailable";

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    State(PlaybackState),
    Position {
        ms: u64,
        duration_ms: Option<u64>,
    },
    /// The first position after the engine applied a tracked seek.
    PositionAfterSeek {
        id: u64,
        ms: u64,
        duration_ms: Option<u64>,
    },
    NearEnd {
        remaining_ms: u64,
    },
    TrackEnded,
    Buffering(bool),
    /// A `Load` command was just accepted. Emitted unconditionally, before any other event of
    /// that load; events emitted earlier belong to the previously loaded track.
    LoadStarted,
    /// The stream URL expired at this position; resolve a fresh URL and `Load` it with `start_ms = at_ms`.
    StreamExpired {
        at_ms: u64,
    },
    DeviceChanged,
    /// Playback of the current track failed; the engine is stopped.
    Error(String),
    /// The preloaded (next) stream failed to open or decode; the current track is unaffected.
    PreloadFailed(String),
}

#[derive(Clone)]
pub struct EngineConfig {
    pub rewriter: Arc<dyn UrlRewriter>,
    /// Disk cache for `LoadCached` / `PreloadCached` / `Prefetch`.
    pub cache: Option<Arc<AudioCache>>,
    pub position_interval_ms: u32,
    pub near_end_ms: u32,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig {
            rewriter: Arc::new(NoRewrite),
            cache: None,
            position_interval_ms: 100,
            near_end_ms: 15_000,
        }
    }
}

#[derive(Clone)]
pub struct AudioHandle {
    tx: Sender<PlayerCommand>,
}

impl AudioHandle {
    pub fn send(&self, cmd: PlayerCommand) {
        let _ = self.tx.send(cmd);
    }
}

pub struct AudioEngine;

impl AudioEngine {
    /// Starts the audio thread. Fails if no output device can be opened.
    pub fn start(config: EngineConfig) -> anyhow::Result<(AudioHandle, Receiver<PlayerEvent>)> {
        let (cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let (ready_tx, ready_rx) = crossbeam_channel::bounded::<anyhow::Result<()>>(1);
        std::thread::Builder::new()
            .name("flowy-audio".into())
            .spawn(move || {
                // The cpal stream is created on, and never leaves, this thread.
                let out = match Output::open(false, 1.0) {
                    Ok(o) => {
                        let _ = ready_tx.send(Ok(()));
                        o
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                Engine::new(config, cmd_rx, ev_tx, out).run();
            })?;
        ready_rx
            .recv()
            .map_err(|_| anyhow::anyhow!("audio thread died during start"))??;
        Ok((AudioHandle { tx: cmd_tx }, ev_rx))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Slot {
    Current,
    Next,
}

struct Loaded {
    token: u64,
    slot: Slot,
    result: Result<TrackSource, DecodeError>,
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
    prime_rx: Receiver<(u64, Option<RangeReader>)>,
    primes: [Option<Priming>; 2],
    out: Option<Output>,
    device_retry_at: Option<Instant>,
    mixer: Mixer<TrackSource>,
    buf: Vec<f32>,
    state: PlaybackState,
    volume: f32,
    normalize: bool,
    token_counter: u64,
    current_token: u64,
    next_token: u64,
    loading_current: bool,
    load_autoplay: bool,
    load_start_ms: u64,
    pending_seek: Option<u64>,
    crossfade_ms: u32,
    /// Frames written to the ring since the last flush; with `ends` it dates TrackEnded events.
    produced: u64,
    ends: VecDeque<u64>,
    last_position: Instant,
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
        let (load_tx, load_rx) = unbounded();
        let (prime_tx, prime_rx) = unbounded();
        let mixer = Mixer::new(out.rate, out.channels);
        Engine {
            cfg,
            client: shared_client(),
            cmd_rx,
            ev_tx,
            load_tx,
            load_rx,
            prime_tx,
            prime_rx,
            primes: Default::default(),
            out: Some(out),
            device_retry_at: None,
            mixer,
            buf: Vec::new(),
            state: PlaybackState::Stopped,
            volume: 1.0,
            normalize: false,
            token_counter: 0,
            current_token: 0,
            next_token: 0,
            loading_current: false,
            load_autoplay: false,
            load_start_ms: 0,
            pending_seek: None,
            crossfade_ms: 0,
            produced: 0,
            ends: VecDeque::new(),
            last_position: Instant::now(),
            near_end_sent: false,
            buffering: false,
        }
    }

    fn emit(&self, e: PlayerEvent) {
        let _ = self.ev_tx.send(e);
    }

    fn run(mut self) {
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
            self.prepare_next();
            if self.produce() > 0 {
                idle = false;
            }
            self.emit_ended();
            self.emit_periodic();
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
        if let Some(o) = &self.out {
            o.shared
                .playing
                .store(s == PlaybackState::Playing, Ordering::Relaxed);
        }
        if self.state != s {
            self.state = s;
            self.emit(PlayerEvent::State(s));
        }
    }

    fn flush_output(&mut self) {
        if let Some(o) = &mut self.out {
            o.flush();
        }
        self.produced = 0;
        self.ends.clear();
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
    ) -> u64 {
        self.token_counter += 1;
        let token = self.token_counter;
        let device = self.dev_format();
        let (client, rewriter, normalize, tx) = (
            self.client.clone(),
            self.cfg.rewriter.clone(),
            self.normalize,
            self.load_tx.clone(),
        );
        let entry = key.and_then(|k| self.cfg.cache.as_ref().map(|c| c.entry(&k)));
        if let Some(e) = &entry {
            e.set_loudness(stream.loudness_db);
        }
        std::thread::spawn(move || {
            let result = TrackSource::open_with_reader(
                client, stream, rewriter, device, start_ms, normalize, entry, reader,
            );
            let _ = tx.send(Loaded {
                token,
                slot,
                result,
            });
        });
        token
    }

    fn load(&mut self, stream: AudioStream, key: Option<CacheKey>, start_ms: u64, autoplay: bool) {
        self.emit(PlayerEvent::LoadStarted);
        let reader = self.take_prime(&stream, &key).and_then(|p| p.reader);
        self.mixer.set_current(None);
        self.mixer.set_next(None);
        self.next_token = 0;
        self.primes[0] = None;
        self.pending_seek = None;
        self.flush_output();
        self.near_end_sent = false;
        self.loading_current = true;
        self.load_autoplay = autoplay;
        self.load_start_ms = start_ms;
        self.set_buffering(true);
        self.current_token = self.spawn_load(stream, key, start_ms, Slot::Current, reader);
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
        std::thread::spawn(move || {
            let reader = RangeReader::prime(client, request, rewriter, entry).ok();
            let _ = tx.send((token, reader));
        });
        self.primes[slot] = Some(Priming {
            token,
            stream,
            key,
            ready: false,
            reader: None,
        });
    }

    fn prepare_next(&mut self) {
        let Some(current) = self.mixer.current() else {
            return;
        };
        // Keep exactly the first chunk warm until audio is needed for the handover.
        let transition_ms = u64::from(self.crossfade_ms) + 2000;
        if self.state == PlaybackState::Playing
            && self.primes[0].as_ref().is_some_and(|p| p.ready)
            && current
                .duration_ms()
                .is_none_or(|d| d.saturating_sub(current.position_ms()) <= transition_ms)
            && let Some(prime) = self.primes[0].take()
        {
            self.next_token = self.spawn_load(prime.stream, prime.key, 0, Slot::Next, prime.reader);
        }
    }

    fn clear_preload(&mut self) {
        self.mixer.set_next(None);
        self.next_token = 0;
        self.primes = Default::default();
    }

    /// Schedules `stream` as the next track: primed first, opened near the handover.
    fn preload(&mut self, stream: AudioStream, key: Option<CacheKey>) {
        self.mixer.set_next(None);
        self.next_token = 0;
        if self.mixer.current().is_some() || self.loading_current {
            self.prime(stream, key, 0);
        } else {
            self.emit(PlayerEvent::PreloadFailed(
                "current track already ended".into(),
            ));
        }
    }

    fn handle(&mut self, cmd: PlayerCommand) {
        match cmd {
            PlayerCommand::Load {
                stream,
                start_ms,
                autoplay,
            } => self.load(stream, None, start_ms, autoplay),
            PlayerCommand::LoadCached {
                stream,
                key,
                start_ms,
                autoplay,
            } => self.load(stream, Some(key), start_ms, autoplay),
            PlayerCommand::Preload { stream } => self.preload(stream, None),
            PlayerCommand::PreloadCached { stream, key } => self.preload(stream, Some(key)),
            PlayerCommand::Prefetch { stream, key } => {
                let entry = key.and_then(|k| self.cfg.cache.as_ref().map(|c| c.entry(&k)));
                let (client, rewriter) = (self.client.clone(), self.cfg.rewriter.clone());
                let _ = std::thread::Builder::new()
                    .name("flowy-prefetch".into())
                    .spawn(move || {
                        let _ = crate::cache::prefetch(client, &stream, rewriter, entry.as_deref());
                    });
            }
            PlayerCommand::Prime { stream } => self.prime(stream, None, 1),
            PlayerCommand::PrimeCached { stream, key } => self.prime(stream, Some(key), 1),
            PlayerCommand::ClearPreload => self.clear_preload(),
            PlayerCommand::Play => {
                if self.mixer.current().is_some() || self.loading_current {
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
            PlayerCommand::SeekTracked { ms, id } => self.seek(ms, Some(id)),
            PlayerCommand::SetVolume(v) => {
                self.volume = v;
                if let Some(o) = &self.out {
                    o.shared
                        .volume
                        .store(volume_curve(v).to_bits(), Ordering::Relaxed);
                }
            }
            PlayerCommand::SetCrossfadeMs(ms) => {
                self.crossfade_ms = ms;
                self.mixer.set_crossfade_ms(ms);
            }
            PlayerCommand::SetNormalize(on) => {
                self.normalize = on;
                if let Some(s) = self.mixer.current_mut() {
                    s.set_normalize(on);
                }
                if let Some(s) = self.mixer.next_mut() {
                    s.set_normalize(on);
                }
            }
            PlayerCommand::Stop => {
                self.mixer.set_current(None);
                self.clear_preload();
                self.current_token = 0;
                self.pending_seek = None;
                self.loading_current = false;
                self.flush_output();
                self.set_state(PlaybackState::Stopped);
            }
        }
    }

    fn seek(&mut self, ms: u64, id: Option<u64>) {
        if self.loading_current {
            self.load_start_ms = ms;
            self.pending_seek = id;
            return;
        }
        if self.mixer.current().is_none() {
            return;
        }
        self.mixer.cancel_crossfade();
        self.pending_seek = id;
        if let Some(s) = self.mixer.current_mut() {
            s.seek_ms(ms); // asynchronous: failures arrive through the source's failure path
        }
        self.flush_output();
        self.near_end_sent = false;
        self.set_buffering(true);
        self.emit_position();
    }

    fn set_buffering(&mut self, on: bool) {
        if self.buffering != on {
            self.buffering = on;
            self.emit(PlayerEvent::Buffering(on));
        }
    }

    fn on_loaded(&mut self, l: Loaded) {
        let is_current = l.slot == Slot::Current;
        if (is_current && l.token != self.current_token)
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
                let (rate, ch) = self.dev_format();
                if src.format() != (rate, ch) {
                    let p = src.position_ms();
                    src.reconfigure(rate, ch, p);
                }
                if is_current {
                    if self.load_start_ms != src.position_ms() {
                        src.seek_ms(self.load_start_ms);
                    }
                    self.mixer.set_current(Some(src));
                    self.near_end_sent = false;
                    self.set_state(if self.load_autoplay {
                        PlaybackState::Playing
                    } else {
                        PlaybackState::Paused
                    });
                    self.emit_position();
                } else {
                    self.mixer.set_next(Some(src));
                }
            }
            Err(DecodeError::Expired) if is_current => self.expired(self.load_start_ms),
            Err(e) if is_current => {
                self.emit(PlayerEvent::Error(e.to_string()));
                self.set_state(PlaybackState::Stopped);
            }
            Err(e) => self.emit(PlayerEvent::PreloadFailed(e.to_string())),
        }
    }

    fn expired(&mut self, at_ms: u64) {
        self.mixer.set_current(None);
        self.clear_preload();
        self.emit(PlayerEvent::StreamExpired { at_ms });
        self.set_state(PlaybackState::Stopped);
    }

    /// Rebuilds the output after a device error, keeping the playback position.
    fn check_device(&mut self) {
        let failed = self
            .out
            .as_ref()
            .is_some_and(|o| o.shared.failed.load(Ordering::Acquire));
        let due = self.out.is_none() && self.device_retry_at.is_some_and(|t| Instant::now() >= t);
        if !failed && !due {
            return;
        }
        let heard = self.heard_position();
        if failed {
            self.emit(PlayerEvent::DeviceChanged);
            self.out = None;
        }
        match Output::open(
            self.state == PlaybackState::Playing,
            volume_curve(self.volume),
        ) {
            Ok(out) => {
                let (rate, ch) = (out.rate, out.channels);
                self.out = Some(out);
                self.device_retry_at = None;
                self.produced = 0;
                self.ends.clear();
                self.mixer.cancel_crossfade();
                self.mixer.set_format(rate, ch);
                if let Some(s) = self.mixer.current_mut() {
                    let p = heard.map(|h| h.0).unwrap_or_else(|| s.position_ms());
                    s.reconfigure(rate, ch, p);
                }
                if let Some(s) = self.mixer.next_mut() {
                    let p = s.position_ms();
                    s.reconfigure(rate, ch, p);
                }
            }
            Err(e) => {
                self.emit(PlayerEvent::Error(format!("{DEVICE_ERROR_PREFIX}: {e}")));
                self.device_retry_at = Some(Instant::now() + DEVICE_RETRY);
            }
        }
    }

    /// Position the listener actually hears: source read position minus what is still queued.
    fn heard_position(&self) -> Option<(u64, Option<u64>)> {
        let cur = self.mixer.current()?;
        let out = self.out.as_ref()?;
        let queued_ms = out.queued_frames() * 1000 / out.rate as u64;
        Some((
            cur.position_ms().saturating_sub(queued_ms),
            cur.duration_ms(),
        ))
    }

    /// Mixes into the ring buffer; returns frames written.
    fn produce(&mut self) -> usize {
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
        self.buf.resize(frames * ch, 0.0);
        let res = self.mixer.mix(&mut self.buf);
        let written = res.samples / ch;
        out.write(&self.buf[..res.samples]);
        self.produced += written as u64;
        let queued_ms = out.queued_frames() * 1000 / out.rate as u64;
        if res.starved && self.state == PlaybackState::Playing && queued_ms < 100 {
            self.set_buffering(true);
        } else if self.buffering && written > 0 && !res.starved {
            self.set_buffering(false);
        }
        for _ in 0..res.ended {
            self.ends.push_back(self.produced);
        }
        if preload_missed(
            &res,
            self.mixer.current().is_some(),
            self.next_token != 0 || self.primes[0].is_some(),
        ) {
            self.next_token = 0;
            // Keep a completed chunk available for an ordinary Load after TrackEnded.
            self.emit(PlayerEvent::PreloadFailed(
                "next track was not ready at handover".into(),
            ));
        }
        match res.failure {
            Some(SourceFailure::Expired { at_ms }) => {
                let queued_ms = self
                    .out
                    .as_ref()
                    .map(|o| o.queued_frames() * 1000 / o.rate as u64)
                    .unwrap_or(0);
                self.expired(at_ms.saturating_sub(queued_ms));
            }
            Some(SourceFailure::Other(m)) => {
                self.emit(PlayerEvent::Error(m));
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
        while let Some(&boundary) = self.ends.front() {
            if consumed < boundary || self.state != PlaybackState::Playing {
                break;
            }
            self.ends.pop_front();
            self.emit(PlayerEvent::TrackEnded);
            self.near_end_sent = false;
            if self.mixer.current().is_none() && self.ends.is_empty() && !self.loading_current {
                self.set_state(PlaybackState::Stopped);
            }
        }
    }

    fn emit_position(&mut self) {
        if let Some((ms, duration_ms)) = self.heard_position() {
            let event = match self.pending_seek.take() {
                Some(id) => PlayerEvent::PositionAfterSeek {
                    id,
                    ms,
                    duration_ms,
                },
                None => PlayerEvent::Position { ms, duration_ms },
            };
            self.emit(event);
            self.last_position = Instant::now();
            if !self.near_end_sent
                && let Some(d) = duration_ms
                && d.saturating_sub(ms) <= self.cfg.near_end_ms as u64
                && self.state == PlaybackState::Playing
            {
                self.near_end_sent = true;
                self.emit(PlayerEvent::NearEnd {
                    remaining_ms: d.saturating_sub(ms),
                });
            }
        }
    }

    fn emit_periodic(&mut self) {
        if self.state == PlaybackState::Playing
            && self.last_position.elapsed()
                >= Duration::from_millis(self.cfg.position_interval_ms as u64)
        {
            self.emit_position();
        }
    }
}

/// The handover found no playable next track: it was still opening (`next_pending`) or it was
/// open but had no PCM yet (dropped by the mixer). The core then loads the next track normally.
fn preload_missed(res: &MixResult, has_current: bool, next_pending: bool) -> bool {
    res.next_unprimed || (res.ended > 0 && !has_current && next_pending)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
