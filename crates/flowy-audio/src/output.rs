//! cpal output stream fed from a pre-filled lock-free ring buffer (no allocation in the callback).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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
const PREFILL_MS: u32 = 120;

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
    pub underrun_frames: AtomicU64,
    pub xrun_count: AtomicU64,
    pub(crate) track_ended: AtomicBool,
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
) {
    let channels = channels.max(1);
    let total_frames = data.len() / channels;
    let silence = convert_sample(0.0);
    data.fill(silence);
    if total_frames == 0 {
        return;
    }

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
        for frame in data[..available_samples].chunks_exact_mut(channels) {
            *volume += step;
            for (output, sample) in frame.iter_mut().zip(samples.by_ref()) {
                let sample = *sample * *volume;
                *output = convert_sample(sample);
            }
        }
        chunk.commit_all();
        read_frames = available_frames;
    }
    if read_frames < total_frames {
        shared
            .underrun_frames
            .fetch_add((total_frames - read_frames) as u64, Ordering::Relaxed);
    }
    *volume = target;
}

fn build_stream<T: cpal::SizedSample + cpal::FromSample<f32>>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    rate: u32,
    consumer: rtrb::Consumer<f32>,
    shared: Arc<OutputShared>,
    volume_linear: f32,
) -> anyhow::Result<cpal::Stream> {
    let mut consumer = consumer;
    let cb_shared = shared.clone();
    let err_shared = shared;
    let mut last_gen = 0u32;
    let mut volume = volume_linear;
    let mut boosted = false;
    let mut prefill = Prefill::default();
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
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
                if !cb_shared.playing.load(Ordering::Relaxed) {
                    data.fill(convert_sample(0.0));
                    return;
                }
                let queued_frames = consumer.slots() / channels;
                let required_frames = rate as usize * PREFILL_MS as usize / 1000;
                let track_ended = cb_shared.track_ended.load(Ordering::Relaxed);
                if !prefill.allows_playback(queued_frames, required_frames, track_ended) {
                    data.fill(convert_sample(0.0));
                    return;
                }
                render_frames(data, channels, &mut consumer, &cb_shared, &mut volume);
                let frame_remainder = data.len() % channels;
                if frame_remainder > 0 {
                    let len = data.len();
                    data[len - frame_remainder..].fill(convert_sample(0.0));
                }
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

fn build_config(
    device: &cpal::Device,
    supported: cpal::SupportedStreamConfig,
    shared: Arc<OutputShared>,
    volume_linear: f32,
) -> anyhow::Result<(
    cpal::Stream,
    rtrb::Producer<f32>,
    usize,
    u32,
    usize,
    cpal::SampleFormat,
)> {
    let sample_format = supported.sample_format();
    let config = supported.config();
    let channels = (config.channels as usize).max(1);
    let rate = config.sample_rate;
    let capacity = ring_capacity(rate, channels);
    let (producer, consumer) = rtrb::RingBuffer::<f32>::new(capacity);
    macro_rules! typed {
        ($sample:ty) => {
            build_stream::<$sample>(
                device,
                config,
                channels,
                rate,
                consumer,
                shared,
                volume_linear,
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
    Ok((stream, producer, capacity, rate, channels, sample_format))
}

impl Output {
    /// Opens the default output device, using its native format or a supported PCM fallback.
    pub fn open(playing: bool, volume_linear: f32) -> anyhow::Result<Output> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no output device"))?;
        let shared = Arc::new(OutputShared {
            playing: AtomicBool::new(playing),
            volume: AtomicU32::new(volume_linear.to_bits()),
            flush_gen: AtomicU32::new(0),
            flush_ack: AtomicU32::new(0),
            failed: AtomicBool::new(false),
            underrun_frames: AtomicU64::new(0),
            xrun_count: AtomicU64::new(0),
            track_ended: AtomicBool::new(false),
        });

        let device_name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "bilinmiyor".to_string());
        let native_result = device
            .default_output_config()
            .context("default output config")
            .and_then(|native| {
                build_config(&device, native, shared.clone(), volume_linear)
                    .context("build native output config")
            });
        let (stream, producer, capacity, rate, channels, sample_format, selected) =
            match native_result {
                Ok((stream, producer, capacity, rate, channels, sample_format)) => (
                    stream,
                    producer,
                    capacity,
                    rate,
                    channels,
                    sample_format,
                    "native",
                ),
                Err(native_error) => {
                    let mut candidates = Vec::new();
                    let supported = device
                        .supported_output_configs()
                        .context("query supported output configs after native config failed")?;
                    for range in supported {
                        let format_rank = match range.sample_format() {
                            cpal::SampleFormat::F32 => 0u8,
                            cpal::SampleFormat::I16 => 1u8,
                            _ => continue,
                        };
                        let min_rate = range.min_sample_rate();
                        let max_rate = range.max_sample_rate();
                        let rate = [48_000u32, 44_100]
                            .into_iter()
                            .find(|rate| (*rate >= min_rate) && (*rate <= max_rate))
                            .unwrap_or(48_000u32.clamp(min_rate, max_rate));
                        let supported = range.with_sample_rate(rate);
                        let rate_distance = rate.abs_diff(48_000);
                        let channel_rank = if supported.channels() == 2 { 0 } else { 1 };
                        candidates.push((
                            format_rank,
                            channel_rank,
                            rate_distance,
                            supported.channels(),
                            supported,
                        ));
                    }
                    candidates.sort_by_key(|(format, stereo, distance, channels, _)| {
                        (*format, *stereo, *distance, *channels)
                    });
                    let mut fallback_error = None;
                    let mut success = None;
                    for (_, _, _, _, candidate) in candidates {
                        match build_config(&device, candidate, shared.clone(), volume_linear) {
                            Ok((stream, producer, capacity, rate, channels, sample_format)) => {
                                success = Some((
                                    stream,
                                    producer,
                                    capacity,
                                    rate,
                                    channels,
                                    sample_format,
                                ));
                                break;
                            }
                            Err(error) => fallback_error = Some(error),
                        }
                    }
                    let (stream, producer, capacity, rate, channels, sample_format) =
                        success.ok_or_else(|| {
                            anyhow!(
                                "native output config failed ({native_error:#}); no fallback stream succeeded{}",
                                fallback_error
                                    .map(|error| format!(": {error:#}"))
                                    .unwrap_or_default()
                            )
                        })?;
                    (
                        stream,
                        producer,
                        capacity,
                        rate,
                        channels,
                        sample_format,
                        "fallback",
                    )
                }
            };
        stream.play().context("start output stream")?;
        eprintln!(
            "[uyarı] flowy-audio: çıkış aygıtı={device_name}, biçim={sample_format:?}, hız={rate}, kanal={channels}, yapılandırma={selected}"
        );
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
        self.shared.track_ended.store(false, Ordering::Relaxed);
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
        let shared = OutputShared {
            playing: AtomicBool::new(true),
            volume: AtomicU32::new(1.0f32.to_bits()),
            flush_gen: AtomicU32::new(0),
            flush_ack: AtomicU32::new(0),
            failed: AtomicBool::new(false),
            underrun_frames: AtomicU64::new(0),
            xrun_count: AtomicU64::new(0),
            track_ended: AtomicBool::new(false),
        };
        let mut output = [1.0f32; 2];
        let mut volume = 1.0;
        render_frames(&mut output, 2, &mut consumer, &shared, &mut volume);
        assert_eq!(output, [0.0, 0.0]);
        assert_eq!(consumer.slots(), 1);
        assert_eq!(shared.underrun_frames.load(Ordering::Relaxed), 1);
    }
}
