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

pub struct Output {
    _stream: cpal::Stream,
    pub producer: rtrb::Producer<f32>,
    pub shared: Arc<OutputShared>,
    pub rate: u32,
    pub channels: usize,
    capacity: usize,
    gen_sent: u32,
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
    ) -> anyhow::Result<Output> {
        let host = cpal::default_host();
        if let Some(device) = preferred
            .and_then(|id| id.parse().ok())
            .and_then(|id| host.device_by_id(&id))
            && let Ok(output) = Self::open_device(device, playing, volume_linear)
        {
            return Ok(output);
        }

        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no output device"))?;
        Self::open_device(device, playing, volume_linear)
    }

    fn open_device(
        device: cpal::Device,
        playing: bool,
        volume_linear: f32,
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
                    if !cb_shared.playing.load(Ordering::Relaxed) {
                        data.fill(0.0);
                        return;
                    }
                    let target = f32::from_bits(cb_shared.volume.load(Ordering::Relaxed));
                    let frames = (data.len() / channels).max(1);
                    let step = (target - vol) / frames as f32;
                    for frame in data.chunks_mut(channels) {
                        vol += step;
                        for s in frame {
                            *s = consumer.pop().unwrap_or(0.0) * vol;
                        }
                    }
                    vol = target;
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
