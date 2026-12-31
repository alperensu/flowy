//! cpal output stream fed from a pre-filled lock-free ring buffer (no allocation in the callback).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::spectrum::{SpectrumShared, SpectrumWriter};
use anyhow::{Context, anyhow};
use cpal::ErrorKind;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// The ring holds 400 ms (`rate * 4 / 10` frames). Pause and volume act in the callback and a
/// seek flushes the ring, so the length only decides how long a stalled mixer thread (UI CPU
/// spikes) can go without an underrun. It never holds less than `MIN_RING_MS`, whatever the
/// sample rate or channel count.
const MIN_RING_MS: u32 = 200;
const PREFILL_MS: u32 = 120;
/// Margin added on top of two device periods when the ring is sized from the device buffer.
const RING_MARGIN_MS: u64 = 100;
/// Device formats outside these bounds are treated as unusable (broken or hostile drivers).
pub const MIN_RATE: u32 = 8_000;
pub const MAX_RATE: u32 = 384_000;
/// Widest device accepted. Up to `STANDARD_CHANNELS` the usual mapping applies; wider devices
/// (pro interfaces, virtual devices) get stereo on the first two channels and silence elsewhere.
pub const MAX_CHANNELS: usize = 64;
/// Channel count up to which the regular layouts are used (and preferred by the fallback).
pub const STANDARD_CHANNELS: usize = 8;
/// Hard cap of the ring in samples (32 MiB of `f32`), whatever the device reports.
const MAX_RING_SAMPLES: u64 = 8 * 1024 * 1024;
/// How long a paused output keeps its device stream running (Android).
const REST_AFTER: Duration = Duration::from_secs(3);
/// `Output::flush` waits this long for the callback to acknowledge.
const FLUSH_TIMEOUT: Duration = Duration::from_millis(250);
/// At most this many fallback configs are tried per open.
const MAX_FALLBACK_CANDIDATES: usize = 12;

/// Checks a device config; returns `(rate, channels)` or an error for an unusable one
/// (0 or out-of-range rate, 0 or more than `MAX_CHANNELS` channels).
pub fn validate_config(rate: u32, channels: u16) -> anyhow::Result<(u32, usize)> {
    if !(MIN_RATE..=MAX_RATE).contains(&rate) {
        return Err(anyhow!(
            "unsupported output sample rate: {rate} Hz (accepted {MIN_RATE}..={MAX_RATE})"
        ));
    }
    if channels == 0 || channels as usize > MAX_CHANNELS {
        return Err(anyhow!(
            "unsupported output channel count: {channels} (accepted 1..={MAX_CHANNELS})"
        ));
    }
    Ok((rate, channels as usize))
}

/// Ring length in samples (all channels): `RING_SECONDS`, at least `MIN_RING_MS`.
pub fn ring_capacity(rate: u32, channels: usize) -> usize {
    ring_capacity_with(rate, channels, None)
}

/// Like [`ring_capacity`], but when the device buffer period (frames) is known the ring holds
/// at least two periods plus `RING_MARGIN_MS` (period capped at one second). Arguments are
/// clamped and the arithmetic is 64-bit, so no input can overflow or exceed the hard cap.
pub fn ring_capacity_with(rate: u32, channels: usize, device_period_frames: Option<u32>) -> usize {
    let rate = rate.clamp(MIN_RATE, MAX_RATE) as u64;
    let channels = channels.clamp(1, MAX_CHANNELS) as u64;
    let mut frames = (rate * 4 / 10)
        .max(rate * MIN_RING_MS as u64 / 1000)
        .max(256);
    if let Some(period) = device_period_frames {
        let period = (period as u64).min(rate);
        frames = frames.max(period * 2 + rate * RING_MARGIN_MS / 1000);
    }
    (frames.min(MAX_RING_SAMPLES / channels) * channels) as usize
}

/// Frames the ring must hold before audio starts: at least `PREFILL_MS`, and one device
/// period when that is longer, but never more than the ring minus one period (so the
/// producer can always reach it). `device_period_frames` is clamped like in `ring_capacity_with`.
fn prefill_frames(rate: u32, channels: usize, device_period_frames: Option<u32>) -> usize {
    let rate64 = rate.clamp(MIN_RATE, MAX_RATE) as u64;
    let base = rate as u64 * PREFILL_MS as u64 / 1000;
    let Some(period) = device_period_frames else {
        return base as usize;
    };
    let period = (period as u64).min(rate64);
    let ring_frames = ring_capacity_with(rate, channels, Some(period as u32)) as u64
        / channels.clamp(1, MAX_CHANNELS) as u64;
    base.max(period)
        .min(ring_frames.saturating_sub(period).max(1)) as usize
}

pub struct OutputShared {
    pub playing: AtomicBool,
    /// Linear gain (f32 bits) the callback ramps towards.
    pub volume: AtomicU32,
    flush_gen: AtomicU32,
    flush_ack: AtomicU32,
    /// Set by the stream error callback when the stream must be rebuilt.
    pub failed: AtomicBool,
    pub underrun_frames: AtomicU64,
    pub xrun_count: AtomicU64,
    /// Callbacks served so far (see [`Heartbeat`]).
    beats: AtomicU32,
    pub(crate) track_ended: AtomicBool,
}

impl OutputShared {
    fn new(playing: bool, volume_linear: f32) -> Self {
        OutputShared {
            playing: AtomicBool::new(playing),
            volume: AtomicU32::new(volume_linear.to_bits()),
            flush_gen: AtomicU32::new(0),
            flush_ack: AtomicU32::new(0),
            failed: AtomicBool::new(false),
            underrun_frames: AtomicU64::new(0),
            xrun_count: AtomicU64::new(0),
            beats: AtomicU32::new(0),
            track_ended: AtomicBool::new(false),
        }
    }

    /// Underrun frames since the last call (the log window). Frames missing at a normal
    /// track end are never counted.
    pub fn take_underruns(&self) -> u64 {
        self.underrun_frames.swap(0, Ordering::Relaxed)
    }

    /// Xrun events since the last call. cpal's WASAPI backend never reports an output xrun,
    /// so 0 here proves nothing about glitches.
    pub fn take_xruns(&self) -> u64 {
        self.xrun_count.swap(0, Ordering::Relaxed)
    }
}

/// Seconds the heard level takes to fall by a factor of e once the signal stops.
const LEVEL_RELEASE_SECS: f32 = 0.12;

/// Envelope follower behind the output level: instant attack, exponential release. One update
/// per audio callback; the result is published as `f32` bits in an atomic (no lock, no
/// allocation), so the UI thread can sample it at any rate.
pub struct LevelMeter {
    shared: Arc<AtomicU32>,
    env: f32,
}

impl LevelMeter {
    pub fn new(shared: Arc<AtomicU32>) -> Self {
        Self { shared, env: 0.0 }
    }

    /// `sum_sq` is the sum of squares of `samples` values spanning `frames` frames at `rate`.
    pub fn push(&mut self, sum_sq: f32, samples: usize, frames: usize, rate: u32) {
        let rms = if samples == 0 {
            0.0
        } else {
            (sum_sq / samples as f32).sqrt()
        };
        let decay = (-(frames as f32) / (rate.max(1) as f32 * LEVEL_RELEASE_SECS)).exp();
        self.env = if rms.is_finite() && rms > self.env * decay {
            rms
        } else {
            self.env * decay
        };
        if self.env < 1e-5 {
            self.env = 0.0;
        }
        self.shared.store(self.env.to_bits(), Ordering::Relaxed);
    }

    /// Silence (paused or stopped): the level falls like any quiet block.
    pub fn silent(&mut self, frames: usize, rate: u32) {
        self.push(0.0, 1, frames, rate);
    }
}

/// Reads a level published by [`LevelMeter`] (linear RMS, 0.0 = silence, 1.0 = full scale).
pub fn read_level(shared: &AtomicU32) -> f32 {
    let v = f32::from_bits(shared.load(Ordering::Relaxed));
    if v.is_finite() {
        v.clamp(0.0, 4.0)
    } else {
        0.0
    }
}

/// What the output callback publishes: the heard level and, when a visualizer is wired, the
/// spectrum ring (written only while the visualizer is on).
#[derive(Clone)]
pub struct Taps {
    pub level: Arc<AtomicU32>,
    pub spectrum: Option<Arc<SpectrumShared>>,
}

impl Taps {
    pub fn level_only(level: Arc<AtomicU32>) -> Self {
        Taps {
            level,
            spectrum: None,
        }
    }
}

/// Notices a device stream that silently stopped asking for data. Android can freeze a stream
/// (locked phone, lost Bluetooth route) without reporting any error.
struct Heartbeat {
    seen: u32,
    since: Instant,
    checked: Instant,
}

impl Heartbeat {
    /// A longer pause between two checks means the whole process slept: start counting anew.
    const MAX_GAP: Duration = Duration::from_secs(1);

    fn new(now: Instant) -> Self {
        Heartbeat {
            seen: 0,
            since: now,
            checked: now,
        }
    }

    /// `true` when a stream that should run has served no callback for `limit`.
    fn stalled(&mut self, now: Instant, beats: u32, running: bool, limit: Duration) -> bool {
        let slept = now.duration_since(self.checked) > Self::MAX_GAP;
        self.checked = now;
        if !running || slept || beats != self.seen {
            self.seen = beats;
            self.since = now;
            return false;
        }
        now.duration_since(self.since) >= limit
    }
}

pub struct Output {
    stream: cpal::Stream,
    heartbeat: Heartbeat,
    /// Since when nothing plays; `None` while playing.
    idle_since: Option<Instant>,
    /// The device stream is stopped (see [`Output::rest`]).
    asleep: bool,
    pub producer: rtrb::Producer<f32>,
    pub shared: Arc<OutputShared>,
    pub rate: u32,
    pub channels: usize,
    capacity: usize,
    gen_sent: u32,
    /// Host id of the device this stream really plays on; `None` for the system default
    /// (including a preferred device that could not be opened).
    pub device_id: Option<String>,
    /// Heard level published by the callback (see [`LevelMeter`]).
    pub level: Arc<AtomicU32>,
}

/// Stable host IDs and display names for output devices only.
pub fn output_devices() -> anyhow::Result<Vec<(String, String)>> {
    let host = cpal::default_host();
    let mut devices: Vec<_> = host
        .output_devices()?
        .filter_map(|device| {
            Some((
                device.id().ok()?.to_string(),
                device.description().ok()?.name().to_owned(),
            ))
        })
        .collect();
    devices.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
    devices.dedup();
    Ok(devices)
}

#[derive(Default)]
struct Prefill {
    ready: bool,
}

impl Prefill {
    fn allows_playback(
        &mut self,
        queued_frames: usize,
        required_frames: usize,
        track_ended: bool,
    ) -> bool {
        if self.ready && queued_frames == 0 && !track_ended {
            self.ready = false;
        }
        if !self.ready && (track_ended || queued_frames >= required_frames) {
            self.ready = true;
        }
        self.ready
    }

    /// Back to "waiting for 120 ms": after a flush (seek, track change).
    fn reset(&mut self) {
        self.ready = false;
    }
}

fn convert_sample<T: cpal::SizedSample + cpal::FromSample<f32>>(sample: f32) -> T {
    let sample = if sample.is_nan() { 0.0 } else { sample };
    // cpal maps +1.0 to 2^23 for the 24-bit types, one past their range; stay below it.
    let max = match T::FORMAT {
        cpal::SampleFormat::I24 | cpal::SampleFormat::U24 => 1.0 - 1.0 / 8_388_608.0,
        _ => 1.0,
    };
    T::from_sample(sample.clamp(-1.0, max))
}

fn render_frames<T: cpal::SizedSample + cpal::FromSample<f32>>(
    data: &mut [T],
    channels: usize,
    consumer: &mut rtrb::Consumer<f32>,
    shared: &OutputShared,
    volume: &mut f32,
    track_ended: bool,
    mut tap: Option<&mut SpectrumWriter>,
) -> f32 {
    let channels = channels.max(1);
    let total_frames = data.len() / channels;
    let silence = convert_sample(0.0);
    data.fill(silence);
    if total_frames == 0 {
        return 0.0;
    }
    // Sum of squares of the samples read, before the volume: the level meter follows the
    // signal, so the pulse does not vanish at low volume.
    let mut sum_sq = 0.0f32;

    let target = f32::from_bits(shared.volume.load(Ordering::Relaxed));
    let step = (target - *volume) / total_frames as f32;
    let available_frames = (consumer.slots() / channels).min(total_frames);
    let available_samples = available_frames * channels;
    let mut read_frames = 0;
    if available_samples > 0
        && let Ok(chunk) = consumer.read_chunk(available_samples)
    {
        let (first, second) = chunk.as_slices();
        let mut samples = first.iter().chain(second.iter());
        let mono_scale = if channels >= 2 { 0.5 } else { 1.0 };
        for frame in data[..available_samples].chunks_exact_mut(channels) {
            *volume += step;
            let mut mono = 0.0f32;
            for (i, (output, sample)) in frame.iter_mut().zip(samples.by_ref()).enumerate() {
                sum_sq += *sample * *sample;
                if i < 2 {
                    mono += *sample;
                }
                let sample = *sample * *volume;
                let sample = if cfg!(target_os = "android") {
                    crate::gain::soft_limit(sample)
                } else {
                    sample
                };
                *output = convert_sample(sample);
            }
            if let Some(writer) = tap.as_deref_mut() {
                writer.push(mono * mono_scale);
            }
        }
        chunk.commit_all();
        read_frames = available_frames;
    }
    // Running dry after the last track ended is normal, not an underrun.
    if read_frames < total_frames && !track_ended {
        shared
            .underrun_frames
            .fetch_add((total_frames - read_frames) as u64, Ordering::Relaxed);
    }
    *volume = target;
    sum_sq
}

#[allow(clippy::too_many_arguments)]
fn build_stream<T: cpal::SizedSample + cpal::FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    required_frames: usize,
    consumer: rtrb::Consumer<f32>,
    shared: Arc<OutputShared>,
    volume_linear: f32,
    rate: u32,
    taps: Taps,
) -> anyhow::Result<cpal::Stream> {
    // Never divide by zero inside the real-time callback.
    let channels = channels.max(1);
    let mut consumer = consumer;
    let cb_shared = shared.clone();
    let err_shared = shared;
    let mut last_gen = 0u32;
    let mut volume = volume_linear;
    let mut boosted = false;
    let mut prefill = Prefill::default();
    let mut meter = LevelMeter::new(taps.level);
    let mut spectrum = taps.spectrum.as_ref().map(|s| {
        s.set_rate(rate);
        s.writer()
    });
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                cb_shared.beats.fetch_add(1, Ordering::Relaxed);
                // The MMCSS registration is a one-off blocking system call, made exactly once
                // per stream thread on the very first callback, whatever the prefill state
                // (a stream opened with a full ring never sees a "not ready" callback).
                if !boosted {
                    boosted = true;
                    crate::realtime::boost_current_thread();
                }
                let gen_now = cb_shared.flush_gen.load(Ordering::Acquire);
                if gen_now != last_gen {
                    if let Ok(chunk) = consumer.read_chunk(consumer.slots()) {
                        chunk.commit_all();
                    }
                    last_gen = gen_now;
                    prefill.reset();
                    cb_shared.flush_ack.store(gen_now, Ordering::Release);
                }
                // `track_ended` is read (Acquire) before the ring fill level: seeing `true`
                // guarantees the ring commit that preceded the store is visible too.
                let track_ended = cb_shared.track_ended.load(Ordering::Acquire);
                let ready = cb_shared.playing.load(Ordering::Relaxed) && {
                    let queued_frames = consumer.slots() / channels;
                    prefill.allows_playback(queued_frames, required_frames, track_ended)
                };
                let samples = data.len();
                let frames = (samples / channels).max(1);
                if !ready {
                    data.fill(convert_sample(0.0));
                    meter.silent(frames, rate);
                    return;
                }
                // The visualizer costs nothing while off: one relaxed load per callback.
                let tap = spectrum.as_mut().filter(|w| w.active());
                let sum_sq = render_frames(
                    data,
                    channels,
                    &mut consumer,
                    &cb_shared,
                    &mut volume,
                    track_ended,
                    tap,
                );
                if let Some(w) = spectrum.as_ref().filter(|w| w.active()) {
                    w.commit();
                }
                meter.push(sum_sq, samples, frames, rate);
            },
            move |error: cpal::Error| match error.kind() {
                ErrorKind::Xrun => {
                    err_shared.xrun_count.fetch_add(1, Ordering::Relaxed);
                }
                ErrorKind::RealtimeDenied | ErrorKind::DeviceBusy => {}
                _ => err_shared.failed.store(true, Ordering::Release),
            },
            None,
        )
        .context("build typed output stream")
}

/// An opened output stream with everything the engine and the diagnostics line need.
struct Built {
    stream: cpal::Stream,
    producer: rtrb::Producer<f32>,
    shared: Arc<OutputShared>,
    capacity: usize,
    rate: u32,
    channels: usize,
    sample_format: cpal::SampleFormat,
    /// Device buffer size range as reported by cpal, for the log line.
    buffer: String,
}

fn describe_buffer(size: &cpal::SupportedBufferSize) -> String {
    match size {
        cpal::SupportedBufferSize::Range { min, max } => format!("{min}..{max} kare"),
        cpal::SupportedBufferSize::Unknown => "bilinmiyor".to_string(),
    }
}

/// Device buffer period in frames when cpal reports one: the larger of the known bounds
/// (offload endpoints report a small minimum but buffer at the maximum); `None` when unknown
/// or zero.
fn device_period(size: &cpal::SupportedBufferSize) -> Option<u32> {
    match size {
        cpal::SupportedBufferSize::Range { min, max } => {
            Some((*min).max(*max)).filter(|period| *period > 0)
        }
        _ => None,
    }
}

/// Opens a stream for one candidate config with its own fresh shared state, so a failed
/// attempt can never leak a `failed` flag or counters into the one that succeeds.
fn build_config(
    device: &cpal::Device,
    supported: cpal::SupportedStreamConfig,
    playing: bool,
    volume_linear: f32,
    taps: Taps,
) -> anyhow::Result<Built> {
    let sample_format = supported.sample_format();
    let buffer_size = *supported.buffer_size();
    let config = supported.config();
    let (rate, channels) = validate_config(config.sample_rate, config.channels)?;
    let capacity = ring_capacity_with(rate, channels, device_period(&buffer_size));
    let shared = Arc::new(OutputShared::new(playing, volume_linear));
    let (producer, consumer) = rtrb::RingBuffer::<f32>::new(capacity);
    macro_rules! typed {
        ($sample:ty) => {
            build_stream::<$sample>(
                device,
                config,
                channels,
                prefill_frames(rate, channels, device_period(&buffer_size)),
                consumer,
                shared.clone(),
                volume_linear,
                rate,
                taps.clone(),
            )?
        };
    }
    let stream = match sample_format {
        cpal::SampleFormat::F32 => typed!(f32),
        cpal::SampleFormat::F64 => typed!(f64),
        cpal::SampleFormat::I8 => typed!(i8),
        cpal::SampleFormat::I16 => typed!(i16),
        cpal::SampleFormat::I24 => typed!(cpal::I24),
        cpal::SampleFormat::I32 => typed!(i32),
        cpal::SampleFormat::I64 => typed!(i64),
        cpal::SampleFormat::U8 => typed!(u8),
        cpal::SampleFormat::U16 => typed!(u16),
        cpal::SampleFormat::U24 => typed!(cpal::U24),
        cpal::SampleFormat::U32 => typed!(u32),
        cpal::SampleFormat::U64 => typed!(u64),
        other => return Err(anyhow!("unsupported output sample format: {other:?}")),
    };
    // Started here so a stream that builds but cannot start falls through to the next
    // candidate (stereo -> native -> fallback) instead of failing the whole open.
    stream.play().context("start output stream")?;
    Ok(Built {
        stream,
        producer,
        shared,
        capacity,
        rate,
        channels,
        sample_format,
        buffer: describe_buffer(&buffer_size),
    })
}

/// A rate inside `[min, max]` (and the accepted range), preferring 48 kHz then 44.1 kHz.
/// `None` for an empty, inverted or unusable range; never panics.
fn pick_fallback_rate(min: u32, max: u32) -> Option<u32> {
    let lo = min.max(MIN_RATE);
    let hi = max.min(MAX_RATE);
    if min > max || lo > hi {
        return None;
    }
    Some(
        [48_000u32, 44_100]
            .into_iter()
            .find(|rate| (lo..=hi).contains(rate))
            .unwrap_or_else(|| 48_000u32.clamp(lo, hi)),
    )
}

/// Picks up to `cap` indexes of the sorted `(wide, format_rank)` list: the head of the list,
/// except that the first `I16` config and the first wide config are always included when
/// they exist, so a run of failing `F32` configs cannot starve them. Ascending order.
fn select_candidates(keys: &[(bool, u8)], cap: usize) -> Vec<usize> {
    let mut chosen: Vec<usize> = [
        keys.iter().position(|k| k.1 == 1),
        keys.iter().position(|k| k.0),
    ]
    .into_iter()
    .flatten()
    .collect();
    chosen.dedup();
    chosen.truncate(cap);
    for index in 0..keys.len() {
        if chosen.len() >= cap {
            break;
        }
        if !chosen.contains(&index) {
            chosen.push(index);
        }
    }
    chosen.sort_unstable();
    chosen
}

/// Tries the supported PCM configs (F32 before I16, stereo and 48 kHz first) until one opens.
fn open_fallback(
    device: &cpal::Device,
    playing: bool,
    volume_linear: f32,
    taps: Taps,
) -> anyhow::Result<Built> {
    let supported = device
        .supported_output_configs()
        .context("query supported output configs")?;
    let mut candidates = Vec::new();
    for range in supported {
        let format_rank = match range.sample_format() {
            cpal::SampleFormat::F32 => 0u8,
            cpal::SampleFormat::I16 => 1u8,
            _ => continue,
        };
        let channels = range.channels();
        if channels == 0 || channels as usize > MAX_CHANNELS {
            continue;
        }
        let Some(rate) = pick_fallback_rate(range.min_sample_rate(), range.max_sample_rate())
        else {
            continue;
        };
        let channel_rank = if channels == 2 { 0 } else { 1 };
        // Configs with at most STANDARD_CHANNELS channels always come before wider ones.
        let wide = channels as usize > STANDARD_CHANNELS;
        candidates.push((
            wide,
            format_rank,
            channel_rank,
            rate.abs_diff(48_000),
            channels,
            range.with_sample_rate(rate),
        ));
    }
    candidates.sort_by_key(|(wide, format, stereo, distance, channels, _)| {
        (*wide, *format, *stereo, *distance, *channels)
    });
    if candidates.is_empty() {
        return Err(anyhow!("no usable fallback output config"));
    }
    let keys: Vec<(bool, u8)> = candidates.iter().map(|c| (c.0, c.1)).collect();
    let chosen = select_candidates(&keys, MAX_FALLBACK_CANDIDATES);
    let mut last_error = None;
    for (index, (_, _, _, _, _, candidate)) in candidates.into_iter().enumerate() {
        if !chosen.contains(&index) {
            continue;
        }
        match build_config(device, candidate, playing, volume_linear, taps.clone()) {
            Ok(built) => return Ok(built),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error
        .map(|error| error.context("no fallback stream succeeded"))
        .unwrap_or_else(|| anyhow!("no fallback stream succeeded")))
}

/// Device name made safe for the log: control characters (line breaks, escape sequences)
/// become `?`, the length is capped, and it is quoted.
pub fn sanitize_device_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .take(64)
        .map(|c| {
            if c.is_control()
                || c == '"'
                || matches!(
                    c,
                    '\u{2028}' | '\u{2029}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
                )
            {
                '?'
            } else {
                c
            }
        })
        .collect();
    format!("\"{cleaned}\"")
}

impl Output {
    /// Tries the preferred output first, falling back to the system default.
    pub fn open(
        preferred: Option<&str>,
        playing: bool,
        volume_linear: f32,
        taps: Taps,
    ) -> anyhow::Result<Output> {
        let host = cpal::default_host();
        if let Some(id) = preferred
            && let Some(device) = id
                .parse()
                .ok()
                .and_then(|parsed| host.device_by_id(&parsed))
            && let Ok(mut output) = Self::open_device(device, playing, volume_linear, taps.clone())
        {
            output.device_id = Some(id.to_owned());
            return Ok(output);
        }

        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no output device"))?;
        Self::open_device(device, playing, volume_linear, taps)
    }

    fn open_device(
        device: cpal::Device,
        playing: bool,
        volume_linear: f32,
        taps: Taps,
    ) -> anyhow::Result<Self> {
        let device_name = sanitize_device_name(
            &device
                .description()
                .map(|d| d.name().to_string())
                .unwrap_or_else(|_| "bilinmiyor".to_string()),
        );
        let native = device
            .default_output_config()
            .context("default output config");
        // Surround endpoints (often a headset's "7.1 virtual surround" driver) crackle when
        // fed our multichannel stream, whose layout cpal marks as DIRECTOUT. Open such a
        // device in stereo, as other players do, and let the Windows mixer upmix; the
        // native layout stays the fallback.
        let stereo_result = match &native {
            Ok(native) if native.channels() > 2 => {
                let stereo = cpal::SupportedStreamConfig::new(
                    2,
                    native.sample_rate(),
                    *native.buffer_size(),
                    native.sample_format(),
                );
                Some(build_config(
                    &device,
                    stereo,
                    playing,
                    volume_linear,
                    taps.clone(),
                ))
            }
            _ => None,
        };
        let native_result = match stereo_result {
            Some(Ok(built)) => Ok((built, "stereo")),
            Some(Err(stereo_error)) => {
                eprintln!(
                    "[uyarı] flowy-audio: stereo çıkış açılamadı, aygıt düzeni deneniyor: {stereo_error:#}"
                );
                native.and_then(|native| {
                    build_config(&device, native, playing, volume_linear, taps.clone())
                        .context("build native output config")
                        .map(|built| (built, "native"))
                })
            }
            None => native.and_then(|native| {
                build_config(&device, native, playing, volume_linear, taps.clone())
                    .context("build native output config")
                    .map(|built| (built, "native"))
            }),
        };
        let (built, selected) = match native_result {
            Ok(pair) => pair,
            Err(native_error) => {
                // The first error's detail stays in the message even when the fallback
                // cannot even enumerate configs (an unmappable device format fails both).
                let built =
                    open_fallback(&device, playing, volume_linear, taps.clone()).map_err(|fallback_error| {
                        anyhow!(
                            "native output config failed ({native_error:#}); fallback failed ({fallback_error:#})"
                        )
                    })?;
                (built, "fallback")
            }
        };
        let ring_ms = built.capacity as u64 / built.channels as u64 * 1000 / built.rate as u64;
        // `xrun` is deliberately not reported here: cpal's WASAPI backend never reports an
        // output Xrun, so "xrun=0" would prove nothing. `underrun_kare` (counted in our own
        // callback) is the usable signal.
        eprintln!(
            "[uyarı] flowy-audio: çıkış aygıtı={device_name}, biçim={:?}, hız={}, kanal={}, aygıt_arabellek={}, halka={ring_ms} ms, yapılandırma={selected}",
            built.sample_format, built.rate, built.channels, built.buffer
        );
        Ok(Output {
            stream: built.stream,
            heartbeat: Heartbeat::new(Instant::now()),
            idle_since: None,
            asleep: false,
            producer: built.producer,
            shared: built.shared,
            rate: built.rate,
            channels: built.channels,
            capacity: built.capacity,
            gen_sent: 0,
            device_id: None,
            level: taps.level,
        })
    }

    /// Android: stops the device stream once nothing has played for [`REST_AFTER`]. A stream
    /// that keeps sending silence holds the audio hardware awake and drains the battery.
    pub fn rest(&mut self, playing: bool) {
        if playing {
            self.idle_since = None;
            return;
        }
        let idle = self.idle_since.get_or_insert_with(Instant::now).elapsed();
        if cfg!(target_os = "android") && !self.asleep && idle >= REST_AFTER {
            // Asked once per pause: a stream that cannot stop simply keeps running.
            self.asleep = true;
            if let Err(error) = self.stream.pause() {
                eprintln!("[uyarı] flowy-audio: çıkış uykuya alınamadı: {error:#}");
            }
        }
    }

    /// `true` when the stream should be playing but has asked for no data for `limit`.
    pub fn stalled(&mut self, playing: bool, limit: Duration) -> bool {
        let beats = self.shared.beats.load(Ordering::Relaxed);
        let running = playing && !self.asleep;
        self.heartbeat
            .stalled(Instant::now(), beats, running, limit)
    }

    /// The stream has kept asking for data since it was opened (several seconds of audio), so
    /// a stream that freezes again right after every reopen does not count.
    pub fn runs_well(&self) -> bool {
        self.shared.beats.load(Ordering::Relaxed) > 300
    }

    /// Starts a stopped stream again; one that cannot start is reopened by the engine.
    pub fn wake(&mut self) {
        self.idle_since = None;
        if std::mem::take(&mut self.asleep)
            && let Err(error) = self.stream.play()
        {
            eprintln!("[uyarı] flowy-audio: çıkış uyandırılamadı, yeniden açılıyor: {error:#}");
            self.shared.failed.store(true, Ordering::Release);
        }
    }

    /// Samples currently queued (written but not yet played).
    pub fn queued_samples(&self) -> usize {
        self.capacity - self.producer.slots()
    }

    pub fn queued_frames(&self) -> u64 {
        (self.queued_samples() / self.channels) as u64
    }

    pub fn free_samples(&self) -> usize {
        self.producer.slots()
    }

    /// Writes `samples` (must fit `free_samples`).
    pub fn write(&mut self, samples: &[f32]) {
        if let Ok(mut chunk) = self.producer.write_chunk(samples.len()) {
            let (a, b) = chunk.as_mut_slices();
            let (first, second) = samples.split_at(a.len());
            a.copy_from_slice(first);
            b.copy_from_slice(second);
            chunk.commit_all();
        }
    }

    /// Discards everything queued; returns once the audio callback has acknowledged (or after 250 ms).
    pub fn flush(&mut self) {
        // Only a running callback can acknowledge.
        self.wake();
        self.gen_sent = self.gen_sent.wrapping_add(1);
        self.shared.track_ended.store(false, Ordering::Release);
        self.shared
            .flush_gen
            .store(self.gen_sent, Ordering::Release);
        let t = Instant::now();
        while self.shared.flush_ack.load(Ordering::Acquire) != self.gen_sent
            && t.elapsed() < FLUSH_TIMEOUT
        {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_meter_attacks_instantly_and_releases_smoothly() {
        let shared = Arc::new(AtomicU32::new(0));
        let mut m = LevelMeter::new(shared.clone());
        // A block of constant 0.5 samples: RMS 0.5.
        m.push(0.25 * 480.0, 480, 240, 48_000);
        assert!((read_level(&shared) - 0.5).abs() < 1e-6);
        // Silence decays, never jumps to zero at once.
        m.silent(480, 48_000);
        let after = read_level(&shared);
        assert!(after > 0.1 && after < 0.5, "{after}");
        for _ in 0..400 {
            m.silent(480, 48_000);
        }
        assert_eq!(read_level(&shared), 0.0);
        // A quieter block never lowers the envelope faster than the release.
        m.push(0.25 * 480.0, 480, 240, 48_000);
        m.push(0.0001, 480, 240, 48_000);
        assert!(read_level(&shared) > 0.3);
    }

    #[test]
    fn heartbeat_reports_only_a_running_stream_that_went_quiet() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let limit = Duration::from_secs(2);
        let mut h = Heartbeat::new(t0);
        // Callbacks arrive: healthy.
        for i in 1..10u32 {
            assert!(!h.stalled(at(u64::from(i) * 500), i, true, limit));
        }
        // They stop at 4.5 s: noticed after the limit, not before.
        assert!(!h.stalled(at(5_400), 9, true, limit));
        assert!(!h.stalled(at(6_300), 9, true, limit));
        assert!(h.stalled(at(6_500), 9, true, limit));
        // Paused: never.
        assert!(!h.stalled(at(7_000), 9, false, limit));
        assert!(!h.stalled(at(7_900), 9, false, limit));
        // The process slept for a minute: the count starts again.
        assert!(!h.stalled(at(70_000), 9, true, limit));
        assert!(!h.stalled(at(70_900), 9, true, limit));
    }

    #[test]
    fn level_reader_rejects_garbage() {
        let shared = AtomicU32::new(f32::NAN.to_bits());
        assert_eq!(read_level(&shared), 0.0);
        shared.store(1000f32.to_bits(), Ordering::Relaxed);
        assert_eq!(read_level(&shared), 4.0);
    }

    #[test]
    fn ring_holds_at_least_200_ms_for_any_format() {
        for (rate, ch) in [(8_000u32, 1usize), (44_100, 2), (48_000, 2), (96_000, 8)] {
            let ms = ring_capacity(rate, ch) as u64 * 1000 / (rate as u64 * ch as u64);
            assert!(ms >= 200, "{rate} Hz x {ch}: {ms} ms");
        }
    }

    #[test]
    fn ring_is_whole_frames() {
        assert_eq!(ring_capacity(48_000, 2) % 2, 0);
        assert_eq!(ring_capacity(44_100, 6) % 6, 0);
        assert_eq!(ring_capacity(48_000, 2), 48_000 * 2 * 4 / 10);
    }

    #[test]
    fn integer_conversions_saturate_at_the_sample_range() {
        macro_rules! check_conversion {
            ($type:ty) => {{
                assert_eq!(convert_sample::<$type>(-1.0), <$type>::MIN);
                assert_eq!(convert_sample::<$type>(0.0), 0);
                assert_eq!(convert_sample::<$type>(1.0), <$type>::MAX);
                assert_eq!(convert_sample::<$type>(-2.0), <$type>::MIN);
                assert_eq!(convert_sample::<$type>(2.0), <$type>::MAX);
            }};
        }
        check_conversion!(i8);
        check_conversion!(i16);
        check_conversion!(i32);
        check_conversion!(i64);
        macro_rules! check_unsigned_conversion {
            ($type:ty) => {{
                assert_eq!(convert_sample::<$type>(-1.0), <$type>::MIN);
                assert_eq!(convert_sample::<$type>(0.0), <$type>::MAX / 2 + 1);
                assert_eq!(convert_sample::<$type>(1.0), <$type>::MAX);
                assert_eq!(convert_sample::<$type>(-2.0), <$type>::MIN);
                assert_eq!(convert_sample::<$type>(2.0), <$type>::MAX);
            }};
        }
        check_unsigned_conversion!(u8);
        check_unsigned_conversion!(u16);
        check_unsigned_conversion!(u32);
        check_unsigned_conversion!(u64);
    }

    #[test]
    fn prefill_waits_at_start_and_after_an_underrun() {
        let mut prefill = Prefill::default();
        assert!(!prefill.allows_playback(0, 120, false));
        assert!(!prefill.allows_playback(119, 120, false));
        assert!(prefill.allows_playback(120, 120, false));
        assert!(!prefill.allows_playback(0, 120, false));
        assert!(!prefill.allows_playback(119, 120, false));
        assert!(prefill.allows_playback(120, 120, false));
    }

    #[test]
    fn prefill_waits_again_after_a_flush() {
        let mut prefill = Prefill::default();
        assert!(prefill.allows_playback(200, 120, false));
        prefill.reset();
        assert!(!prefill.allows_playback(50, 120, false));
        assert!(prefill.allows_playback(120, 120, false));
    }

    #[test]
    fn i24_and_nan_conversions_stay_in_range() {
        assert_eq!(convert_sample::<f32>(f32::NAN), 0.0);
        assert_eq!(convert_sample::<i16>(f32::NAN), 0);
        let lo: i32 = convert_sample::<cpal::I24>(-2.0).inner();
        let hi: i32 = convert_sample::<cpal::I24>(2.0).inner();
        assert_eq!(lo, -(1 << 23));
        assert_eq!(hi, (1 << 23) - 1);
        assert_eq!(convert_sample::<cpal::I24>(0.0).inner(), 0);
    }

    #[test]
    fn prefill_allows_short_tracks_to_play_when_they_end() {
        assert!(Prefill::default().allows_playback(0, 120, true));
    }

    #[test]
    fn partial_frame_is_left_in_the_ring_and_output_is_silent() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<f32>::new(4);
        producer.push(0.75).unwrap();
        let shared = OutputShared::new(true, 1.0);
        let mut output = [1.0f32; 2];
        let mut volume = 1.0;
        render_frames(
            &mut output,
            2,
            &mut consumer,
            &shared,
            &mut volume,
            false,
            None,
        );
        assert_eq!(output, [0.0, 0.0]);
        assert_eq!(consumer.slots(), 1);
        assert_eq!(shared.underrun_frames.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn config_validation_rejects_unusable_devices() {
        assert_eq!(validate_config(48_000, 2).unwrap(), (48_000, 2));
        assert_eq!(validate_config(MIN_RATE, 1).unwrap(), (MIN_RATE, 1));
        assert_eq!(validate_config(MAX_RATE, 8).unwrap(), (MAX_RATE, 8));
        assert!(validate_config(0, 2).is_err());
        assert!(validate_config(7_999, 2).is_err());
        assert!(validate_config(384_001, 2).is_err());
        assert!(validate_config(u32::MAX, 2).is_err());
        assert!(validate_config(48_000, 0).is_err());
        assert!(validate_config(48_000, 9).is_ok());
        assert_eq!(validate_config(48_000, 10).unwrap(), (48_000, 10));
        assert_eq!(validate_config(48_000, 32).unwrap(), (48_000, 32));
        assert_eq!(validate_config(48_000, 64).unwrap(), (48_000, 64));
        assert!(validate_config(48_000, 65).is_err());
        assert!(validate_config(48_000, u16::MAX).is_err());
    }

    #[test]
    fn fallback_rate_survives_inverted_and_odd_ranges() {
        assert_eq!(pick_fallback_rate(8_000, 192_000), Some(48_000));
        assert_eq!(pick_fallback_rate(44_100, 44_100), Some(44_100));
        assert_eq!(pick_fallback_rate(96_000, 192_000), Some(96_000));
        assert_eq!(pick_fallback_rate(8_000, 16_000), Some(16_000));
        // Inverted, zero and out-of-range ranges never panic and are skipped.
        assert_eq!(pick_fallback_rate(192_000, 8_000), None);
        assert_eq!(pick_fallback_rate(u32::MAX, 0), None);
        assert_eq!(pick_fallback_rate(0, 0), None);
        assert_eq!(pick_fallback_rate(1_000, 4_000), None);
        assert_eq!(pick_fallback_rate(500_000, u32::MAX), None);
        // A range reaching 0 is clamped up to the accepted minimum.
        assert_eq!(pick_fallback_rate(0, 10_000), Some(10_000));
    }

    #[test]
    fn ring_capacity_never_overflows_or_exceeds_the_cap() {
        for rate in [0u32, 1, 8_000, 48_000, 384_000, u32::MAX] {
            for ch in [0usize, 1, 2, 8, 65_535, usize::MAX] {
                for period in [None, Some(0), Some(480), Some(u32::MAX)] {
                    let cap = ring_capacity_with(rate, ch, period);
                    assert!(cap >= 256, "{rate}/{ch}/{period:?}: {cap}");
                    assert!(cap as u64 <= MAX_RING_SAMPLES, "{rate}/{ch}/{period:?}");
                    assert_eq!(cap % ch.clamp(1, MAX_CHANNELS), 0);
                }
            }
        }
        assert_eq!(ring_capacity(0, 0), 8_000 * 4 / 10);
    }

    #[test]
    fn ring_follows_the_device_period_when_known() {
        // 10 ms period: the default 400 ms stays.
        assert_eq!(
            ring_capacity_with(48_000, 2, Some(480)),
            ring_capacity(48_000, 2)
        );
        // 500 ms period (Bluetooth-like): two periods plus 100 ms margin = 1.1 s.
        let frames = ring_capacity_with(48_000, 2, Some(24_000)) / 2;
        assert_eq!(frames, 24_000 * 2 + 4_800);
        // An absurd period is capped at one second per period.
        let frames = ring_capacity_with(48_000, 2, Some(u32::MAX)) / 2;
        assert_eq!(frames, 48_000 * 2 + 4_800);
    }

    #[test]
    fn underruns_count_only_real_starvation_and_reset_per_window() {
        let shared = OutputShared::new(true, 1.0);
        let (mut producer, mut consumer) = rtrb::RingBuffer::<f32>::new(16);
        let mut volume = 1.0;
        // Starving mid-track: counted.
        let mut out = [0.0f32; 8];
        render_frames(
            &mut out,
            2,
            &mut consumer,
            &shared,
            &mut volume,
            false,
            None,
        );
        assert_eq!(shared.underrun_frames.load(Ordering::Relaxed), 4);
        // The same shortage after the last track ended: not counted.
        render_frames(&mut out, 2, &mut consumer, &shared, &mut volume, true, None);
        assert_eq!(shared.underrun_frames.load(Ordering::Relaxed), 4);
        // A partly filled callback counts only its missing frames.
        for _ in 0..4 {
            producer.push(0.5).unwrap();
        }
        render_frames(
            &mut out,
            2,
            &mut consumer,
            &shared,
            &mut volume,
            false,
            None,
        );
        assert_eq!(shared.underrun_frames.load(Ordering::Relaxed), 6);
        // The window read resets the counter, so the warning cannot repeat unchanged.
        assert_eq!(shared.take_underruns(), 6);
        assert_eq!(shared.take_underruns(), 0);
    }

    #[test]
    fn prefill_follows_the_device_period() {
        // Unknown or short period: 120 ms.
        assert_eq!(prefill_frames(48_000, 2, None), 5_760);
        assert_eq!(prefill_frames(48_000, 2, Some(480)), 5_760);
        // 500 ms period: one period (ring is 1.1 s, so 24 000 fits under ring - period).
        assert_eq!(prefill_frames(48_000, 2, Some(24_000)), 24_000);
        // Never above ring minus one period, even for absurd periods.
        for period in [1u32, 480, 24_000, 48_000, u32::MAX] {
            let required = prefill_frames(48_000, 2, Some(period));
            let p = (period as usize).min(48_000);
            let ring = ring_capacity_with(48_000, 2, Some(period)) / 2;
            assert!(
                required >= 1 && required <= ring - p,
                "{period}: {required}"
            );
        }
    }

    #[test]
    fn fallback_selection_keeps_i16_and_wide_candidates() {
        // 14 failing F32 configs, then an I16, then wide F32 and wide I16 ones.
        let mut keys = vec![(false, 0u8); 14];
        keys.push((false, 1));
        keys.push((true, 0));
        keys.push((true, 1));
        let chosen = select_candidates(&keys, 12);
        assert_eq!(chosen.len(), 12);
        assert!(chosen.contains(&14), "{chosen:?}");
        assert!(chosen.contains(&15), "{chosen:?}");
        assert_eq!(&chosen[..10], &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        // Short lists are taken whole; no duplicates.
        assert_eq!(select_candidates(&keys[..3], 12), vec![0, 1, 2]);
        assert_eq!(select_candidates(&[(true, 1)], 12), vec![0]);
        assert!(select_candidates(&[], 12).is_empty());
    }

    #[test]
    fn device_name_is_sanitized_for_the_log() {
        let s = sanitize_device_name("a\u{2028}b\u{2029}c\u{202E}d\u{2066}e\u{200B}f\u{FEFF}g");
        assert_eq!(s, "\"a?b?c?d?e?f?g\"");
        assert_eq!(
            sanitize_device_name("Hoparlör (Realtek)"),
            "\"Hoparlör (Realtek)\""
        );
        let s = sanitize_device_name("a\r\nFAKE\x1b[31m\"b");
        assert!(
            !s.contains('\n') && !s.contains('\r') && !s.contains('\x1b'),
            "{s:?}"
        );
        assert!(sanitize_device_name(&"x".repeat(500)).chars().count() <= 66);
    }
}
