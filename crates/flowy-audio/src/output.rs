//! cpal output stream fed from a pre-filled lock-free ring buffer (no allocation in the callback).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use cpal::ErrorKind;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// Ring buffer length in seconds of audio. Pause and volume act in the callback and a seek
/// flushes the ring, so the length only decides how long a stalled mixer thread (UI CPU
/// spikes) can go without an underrun.
const RING_SECONDS: f32 = 0.4;
/// The ring never holds less than this, whatever the sample rate or channel count.
const MIN_RING_MS: u32 = 200;

/// Ring length in samples (all channels): `RING_SECONDS`, at least `MIN_RING_MS`.
pub fn ring_capacity(rate: u32, channels: usize) -> usize {
    let frames = (rate as f32 * RING_SECONDS) as usize;
    let floor = rate as usize * MIN_RING_MS as usize / 1000;
    frames.max(floor).max(256) * channels.max(1)
}

pub struct OutputShared {
    pub playing: AtomicBool,
    /// Linear gain (f32 bits) the callback ramps towards.
    pub volume: AtomicU32,
    flush_gen: AtomicU32,
    flush_ack: AtomicU32,
    /// Set by the stream error callback when the stream must be rebuilt.
    pub failed: AtomicBool,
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

pub struct Output {
    _stream: cpal::Stream,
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

impl Output {
    /// Tries the preferred output first, falling back to the system default.
    pub fn open(
        preferred: Option<&str>,
        playing: bool,
        volume_linear: f32,
        level: Arc<AtomicU32>,
    ) -> anyhow::Result<Output> {
        let host = cpal::default_host();
        if let Some(id) = preferred
            && let Some(device) = id
                .parse()
                .ok()
                .and_then(|parsed| host.device_by_id(&parsed))
            && let Ok(mut output) = Self::open_device(device, playing, volume_linear, level.clone())
        {
            output.device_id = Some(id.to_owned());
            return Ok(output);
        }

        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no output device"))?;
        Self::open_device(device, playing, volume_linear, level)
    }

    fn open_device(
        device: cpal::Device,
        playing: bool,
        volume_linear: f32,
        level: Arc<AtomicU32>,
    ) -> anyhow::Result<Self> {
        let cfg = device
            .default_output_config()
            .context("default output config")?;
        let config = cfg.config();
        let channels = config.channels as usize;
        let rate = config.sample_rate;
        let capacity = ring_capacity(rate, channels);
        let (producer, mut consumer) = rtrb::RingBuffer::<f32>::new(capacity);
        let shared = Arc::new(OutputShared {
            playing: AtomicBool::new(playing),
            volume: AtomicU32::new(volume_linear.to_bits()),
            flush_gen: AtomicU32::new(0),
            flush_ack: AtomicU32::new(0),
            failed: AtomicBool::new(false),
        });
        let cb_shared = shared.clone();
        let err_shared = shared.clone();
        let mut last_gen = 0u32;
        let mut vol = volume_linear;
        let mut boosted = false;
        let mut meter = LevelMeter::new(level.clone());
        let stream = device
            .build_output_stream(
                config,
                move |data: &mut [f32], _| {
                    if !boosted {
                        // First callback runs on cpal's output thread: register it once.
                        boosted = true;
                        crate::realtime::boost_current_thread();
                    }
                    let gen_now = cb_shared.flush_gen.load(Ordering::Acquire);
                    if gen_now != last_gen {
                        while consumer.pop().is_ok() {}
                        last_gen = gen_now;
                        cb_shared.flush_ack.store(gen_now, Ordering::Release);
                    }
                    let frames = (data.len() / channels).max(1);
                    if !cb_shared.playing.load(Ordering::Relaxed) {
                        data.fill(0.0);
                        meter.silent(frames, rate);
                        return;
                    }
                    let target = f32::from_bits(cb_shared.volume.load(Ordering::Relaxed));
                    let step = (target - vol) / frames as f32;
                    // Level of the signal before the volume: the pulse must not vanish at low volume.
                    let mut sum_sq = 0.0f32;
                    for frame in data.chunks_mut(channels) {
                        vol += step;
                        for s in frame {
                            let x = consumer.pop().unwrap_or(0.0);
                            sum_sq += x * x;
                            *s = x * vol;
                        }
                    }
                    vol = target;
                    meter.push(sum_sq, data.len(), frames, rate);
                },
                move |e: cpal::Error| {
                    if !matches!(
                        e.kind(),
                        ErrorKind::Xrun | ErrorKind::RealtimeDenied | ErrorKind::DeviceBusy
                    ) {
                        err_shared.failed.store(true, Ordering::Release);
                    }
                },
                None,
            )
            .context("build output stream")?;
        stream.play().context("start output stream")?;
        Ok(Output {
            _stream: stream,
            producer,
            shared,
            rate,
            channels,
            capacity,
            gen_sent: 0,
            device_id: None,
            level,
        })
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
        self.gen_sent = self.gen_sent.wrapping_add(1);
        self.shared
            .flush_gen
            .store(self.gen_sent, Ordering::Release);
        let t = Instant::now();
        while self.shared.flush_ack.load(Ordering::Acquire) != self.gen_sent
            && t.elapsed() < Duration::from_millis(100)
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
}
