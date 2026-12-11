//! cpal output stream fed from a pre-filled lock-free ring buffer (no allocation in the callback).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use cpal::ErrorKind;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// Ring buffer length in seconds of audio.
const RING_SECONDS: f32 = 0.3;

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

impl Output {
    /// Opens the default output device with its default config (f32 samples).
    pub fn open(playing: bool, volume_linear: f32) -> anyhow::Result<Output> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no output device"))?;
        let cfg = device
            .default_output_config()
            .context("default output config")?;
        let config = cfg.config();
        let channels = config.channels as usize;
        let rate = config.sample_rate;
        let capacity = ((rate as f32 * RING_SECONDS) as usize * channels).max(channels * 256);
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
        let stream = device
            .build_output_stream(
                config,
                move |data: &mut [f32], _| {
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
