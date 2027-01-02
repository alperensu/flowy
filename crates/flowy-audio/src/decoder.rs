//! AAC/M4A decoding (symphonia) and conversion to the output device format (rubato resampling,
//! channel mapping, loudness normalization).

/// Upper bound of the raised decode-ahead queue (f32 samples, 16 MB).
const MAX_LOOKAHEAD_SAMPLES: usize = 4 * 1024 * 1024;

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use flowy_plugin_api::{AudioStream, UrlRewriter};
use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
use rubato::{Fft, FixedSync, Indexing, Resampler};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase, Timestamp};

use crate::cache::CacheEntry;
use crate::gain::normalization_gain;
use crate::mixer::{FrameSource, SourceFailure};
use crate::range_reader::{RangeReader, is_expired};
use crate::silence::{SilenceTrim, TrimFormat};

/// Start of an engine error message caused by reading (disk or network), not by the data:
/// such a failure says nothing about whether a cached file is corrupt.
pub const IO_ERROR_PREFIX: &str = "io:";

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// The stream URL expired (HTTP 403/410) while reading.
    #[error("stream URL expired")]
    Expired,
    /// Reading the source failed (I/O), the data itself may be fine.
    #[error("io: {0}")]
    Io(String),
    /// The data could not be demuxed or decoded (format error).
    #[error("{0}")]
    Other(String),
}

impl From<io::Error> for DecodeError {
    fn from(e: io::Error) -> Self {
        if is_expired(&e) {
            DecodeError::Expired
        } else {
            DecodeError::Io(e.to_string())
        }
    }
}

fn map_sym(e: SymError) -> DecodeError {
    match e {
        SymError::IoError(e) => e.into(),
        other => DecodeError::Other(other.to_string()),
    }
}

/// Decoders: everything symphonia ships with the enabled features, plus libopus for Opus.
fn codecs() -> &'static symphonia::core::codecs::registry::CodecRegistry {
    static REGISTRY: std::sync::OnceLock<symphonia::core::codecs::registry::CodecRegistry> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = symphonia::core::codecs::registry::CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut registry);
        registry.register_audio_decoder::<symphonia_adapter_libopus::OpusDecoder>();
        registry
    })
}

/// Extra duration sources for streams whose container does not report a usable duration
/// (fragmented MP4 reports only the first fragment).
#[derive(Debug, Default, Clone, Copy)]
pub struct DurationHints {
    /// Total from the `sidx` box.
    pub sidx_ms: Option<u64>,
    /// Estimate from content length and bitrate.
    pub estimate_ms: Option<u64>,
}

/// Untrusted durations above this (24 h) are ignored.
const MAX_DURATION_MS: u64 = 24 * 60 * 60 * 1000;
/// Accepted stream formats; anything else is unplayable (guards the resampler allocation).
const SAMPLE_RATE_RANGE: std::ops::RangeInclusive<u32> = 8_000..=192_000;
const CHANNEL_RANGE: std::ops::RangeInclusive<usize> = 1..=8;

fn check_format(rate: u32, channels: usize) -> Result<(), DecodeError> {
    if SAMPLE_RATE_RANGE.contains(&rate) && CHANNEL_RANGE.contains(&channels) {
        Ok(())
    } else {
        Err(DecodeError::Other(format!(
            "unsupported audio format: {rate} Hz, {channels} channels"
        )))
    }
}

impl DurationHints {
    fn resolve(&self, probed: Option<u64>) -> Option<u64> {
        let sane = |d: Option<u64>| d.filter(|&d| d <= MAX_DURATION_MS);
        let (sidx_ms, estimate_ms, probed) =
            (sane(self.sidx_ms), sane(self.estimate_ms), sane(probed));
        if let Some(s) = sidx_ms {
            return Some(s);
        }
        match (probed, estimate_ms) {
            (Some(p), Some(e)) if p.saturating_mul(10) < e.saturating_mul(7) => Some(e),
            (Some(p), _) => Some(p),
            (None, e) => e,
        }
    }
}

/// Total duration from the first `sidx` (or `mehd`) box found in the leading bytes of an MP4.
pub fn mp4_duration_ms(head: &[u8]) -> Option<u64> {
    fn be32(b: &[u8], o: usize) -> Option<u64> {
        Some(u32::from_be_bytes(b.get(o..o + 4)?.try_into().ok()?) as u64)
    }
    fn be64(b: &[u8], o: usize) -> Option<u64> {
        Some(u64::from_be_bytes(b.get(o..o + 8)?.try_into().ok()?))
    }
    let mut o = 0usize;
    let mut movie_timescale = None;
    while o <= head.len() && head.len() - o >= 8 {
        let mut size = be32(head, o)? as usize;
        let kind = head.get(o + 4..o + 8)?;
        let mut hdr = 8;
        if size == 1 {
            size = be64(head, o + 8)? as usize;
            hdr = 16;
        } else if size == 0 {
            size = head.len() - o;
        }
        if size < hdr {
            return None;
        }
        let end = o.saturating_add(size).min(head.len());
        let body = &head[(o + hdr).min(end)..end];
        match kind {
            b"moov" => {
                // mvhd gives the movie timescale; mvex/mehd the fragmented total.
                let mut p = 0;
                while p <= body.len() && body.len() - p >= 8 {
                    let sz = be32(body, p)? as usize;
                    let k = body.get(p + 4..p + 8)?;
                    if sz < 8 {
                        break;
                    }
                    let inner = &body[(p + 8).min(body.len())..(p + sz).min(body.len())];
                    if k == b"mvhd" {
                        let v = *inner.first()?;
                        movie_timescale = if v == 1 {
                            be32(inner, 20)
                        } else {
                            be32(inner, 12)
                        };
                    } else if k == b"mvex" {
                        let mut q = 0;
                        while q <= inner.len() && inner.len() - q >= 8 {
                            let s2 = be32(inner, q)? as usize;
                            if s2 < 8 {
                                break;
                            }
                            if inner.get(q + 4..q + 8)? == b"mehd" {
                                let m = &inner[q + 8..(q + s2).min(inner.len())];
                                let dur = if *m.first()? == 1 {
                                    be64(m, 4)?
                                } else {
                                    be32(m, 4)?
                                };
                                let ts = movie_timescale.filter(|t| *t > 0)?;
                                return dur.checked_mul(1000).map(|d| d / ts);
                            }
                            q = q.checked_add(s2)?;
                        }
                    }
                    p = p.checked_add(sz)?;
                }
            }
            b"sidx" if body.len() >= 12 => {
                let v = *body.first()?;
                let timescale = be32(body, 8)?;
                let mut p = if v == 0 { 12 + 8 } else { 12 + 16 };
                p += 2; // reserved
                let count = u16::from_be_bytes(body.get(p..p + 2)?.try_into().ok()?) as usize;
                p += 2;
                let mut total = 0u64;
                for i in 0..count {
                    total = total.checked_add(be32(body, p.checked_add(i * 12 + 4)?)?)?;
                }
                if timescale == 0 {
                    return None;
                }
                return total.checked_mul(1000).map(|t| t / timescale);
            }
            b"moof" | b"mdat" => return None,
            _ => {}
        }
        o = o.checked_add(size)?;
    }
    None
}

/// Demuxer + decoder for one track; yields interleaved f32 at the source rate.
pub struct TrackDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    pub sample_rate: u32,
    pub channels: usize,
    /// Short codec name, for the diagnostics line.
    codec: &'static str,
    pub duration_ms: Option<u64>,
    skip_frames: usize,
    /// Opus: the header's pre-skip (output frames), trimmed once at the stream start.
    opus_pre_skip: usize,
    /// Opus: frames to skip after a seek. The pre-skip where the container's timestamps count
    /// it (Ogg); 0 where the demuxer already moved the timeline by the codec delay (Matroska).
    opus_seek_skip: usize,
    expired: Arc<AtomicBool>,
    reached_end: bool,
}

impl TrackDecoder {
    pub fn open(reader: RangeReader, hints: DurationHints) -> Result<Self, DecodeError> {
        let expired = reader.expired_flag();
        let mut probe_hint = Hint::new();
        probe_hint.mime_type("audio/mp4");
        Self::open_media(Box::new(reader), expired, hints, probe_hint)
    }

    /// Opens a local media source (a complete, seekable file). The container is detected from
    /// the content; `ext` (file extension) only orders the probe candidates.
    pub fn open_local(
        media: Box<dyn symphonia::core::io::MediaSource>,
        ext: Option<&str>,
    ) -> Result<Self, DecodeError> {
        let mut probe_hint = Hint::new();
        if let Some(ext) = ext {
            probe_hint.with_extension(ext);
        }
        Self::open_media(
            media,
            Arc::new(AtomicBool::new(false)),
            DurationHints::default(),
            probe_hint,
        )
    }

    /// Opens a complete local audio file (no network, no cache entry).
    pub fn open_file(path: &std::path::Path) -> Result<Self, DecodeError> {
        let file = std::fs::File::open(path)?;
        let ext = path.extension().and_then(|e| e.to_str());
        catch_unwind(AssertUnwindSafe(|| Self::open_local(Box::new(file), ext)))
            .unwrap_or_else(|_| Err(panic_error()))
    }

    fn open_media(
        media: Box<dyn symphonia::core::io::MediaSource>,
        expired: Arc<AtomicBool>,
        hints: DurationHints,
        probe_hint: Hint,
    ) -> Result<Self, DecodeError> {
        let with_flag = |e: SymError| {
            if expired.load(Ordering::SeqCst) {
                DecodeError::Expired
            } else {
                map_sym(e)
            }
        };
        let mss = MediaSourceStream::new(media, Default::default());
        let format = symphonia::default::get_probe()
            .probe(
                &probe_hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(with_flag)?;
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| DecodeError::Other("no audio track".into()))?;
        let track_id = track.id;
        let time_base = track.time_base;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| DecodeError::Other("missing audio codec parameters".into()))?;
        let sample_rate = params.sample_rate.unwrap_or(44_100);
        let channels = params
            .channels
            .as_ref()
            .map(|c| c.count())
            .unwrap_or(2)
            .max(1);
        check_format(sample_rate, channels)?;
        let probed = track
            .duration
            .and_then(|d| time_base.and_then(|tb| tb.calc_duration(d)))
            .map(|t| t.as_millis().max(0) as u64)
            .or_else(|| {
                track
                    .num_frames
                    .map(|n| n.saturating_mul(1000) / sample_rate as u64)
            });
        let duration_ms = hints.resolve(probed);
        // Opus: the libopus adapter trims the header's pre-skip off its first decoded packet,
        // once, from hidden state that a seek or a failed first packet would leave in the wrong
        // place. The adapter gets a header with the pre-skip zeroed instead, and the pre-skip
        // is applied here, exactly once per decode start (stream start or seek).
        let opus_head_skip = params.extra_data.as_deref().and_then(opus_head_pre_skip);
        let neutral;
        let decoder_params = match opus_head_skip {
            Some(_) => {
                let mut p = params.clone();
                p.extra_data = p
                    .extra_data
                    .as_deref()
                    .map(|e| zero_opus_pre_skip(e).into());
                neutral = p;
                &neutral
            }
            None => params,
        };
        let decoder = codecs()
            .make_audio_decoder(decoder_params, &AudioDecoderOptions::default())
            .map_err(map_sym)?;
        let codec = decoder.codec_info().short_name;
        let mut dec = TrackDecoder {
            format,
            decoder,
            track_id,
            time_base,
            sample_rate,
            channels,
            codec,
            duration_ms,
            skip_frames: 0,
            opus_pre_skip: 0,
            opus_seek_skip: 0,
            expired,
            reached_end: false,
        };
        if let Some(pre_skip) = opus_head_skip {
            // The stream starts here: its first `pre_skip` frames are not audio.
            dec.opus_pre_skip = pre_skip * sample_rate as usize / 48_000;
            dec.skip_frames = dec.opus_pre_skip;
            dec.opus_seek_skip = if dec.format.format_info().short_name == "ogg" {
                dec.opus_pre_skip
            } else {
                0
            };
        }
        Ok(dec)
    }

    fn map_err(&self, e: SymError) -> DecodeError {
        if self.expired.load(Ordering::SeqCst) {
            DecodeError::Expired
        } else {
            map_sym(e)
        }
    }

    /// Decodes the next packet into `out` (cleared first). `Ok(None)` is the end of the stream.
    pub fn next_samples(
        &mut self,
        out: &mut Vec<f32>,
    ) -> Result<Option<(u32, usize)>, DecodeError> {
        self.next_samples_unless(out, &AtomicBool::new(false))
    }

    /// [`Self::next_samples`] that also gives up (`Ok(None)`) between packets once `cancel`
    /// is set, so a run of skipped packets cannot keep a dropped analysis busy.
    pub(crate) fn next_samples_unless(
        &mut self,
        out: &mut Vec<f32>,
        cancel: &AtomicBool,
    ) -> Result<Option<(u32, usize)>, DecodeError> {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => {
                    self.reached_end = true;
                    return Ok(None);
                }
                Err(SymError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    self.reached_end = true;
                    return Ok(None);
                }
                Err(e) => return Err(self.map_err(e)),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let buf = match self.decoder.decode(&packet) {
                Ok(b) => b,
                Err(SymError::DecodeError(_)) => continue, // corrupt packet: skip it
                Err(e) => return Err(self.map_err(e)),
            };
            let spec = buf.spec();
            let (rate, ch) = (spec.rate(), spec.channels().count().max(1));
            check_format(rate, ch)?;
            out.clear();
            buf.copy_to_vec_interleaved(out);
            if self.skip_frames > 0 {
                let frames = out.len() / ch;
                let drop = self.skip_frames.min(frames);
                out.drain(..drop * ch);
                self.skip_frames -= drop;
                if out.is_empty() {
                    continue;
                }
            }
            return Ok(Some((rate, ch)));
        }
    }

    /// Seeks to `ms` (sample accurate: leading frames of the landing packet are discarded).
    pub fn seek(&mut self, ms: u64) -> Result<(), DecodeError> {
        let ms = match self.duration_ms {
            Some(d) => ms.min(d.saturating_sub(1)),
            None => ms,
        };
        let to = SeekTo::Time {
            time: Time::from_millis_u64(ms),
            track_id: Some(self.track_id),
        };
        let seeked = self
            .format
            .seek(SeekMode::Accurate, to)
            .map_err(|e| self.map_err(e))?;
        self.decoder.reset();
        let diff = seeked
            .required_ts
            .get()
            .saturating_sub(seeked.actual_ts.get());
        self.skip_frames = match (self.time_base, diff > 0) {
            (Some(tb), true) => tb
                .calc_time(Timestamp::new(diff))
                .map(|t| (t.as_secs_f64() * self.sample_rate as f64).round() as usize)
                .unwrap_or(0),
            _ => 0,
        };
        // Opus timestamps count the pre-skip frames as part of the stream: the audio at `ms`
        // sits `pre_skip` frames after the landing point, wherever the seek lands. This is the
        // same single trim as at the stream start, not a second one (the adapter trims nothing).
        self.skip_frames += self.opus_seek_skip;
        Ok(())
    }
}

/// `OpusHead` with its pre-skip field set to zero (the rest untouched).
fn zero_opus_pre_skip(extra: &[u8]) -> Vec<u8> {
    let mut v = extra.to_vec();
    if v.starts_with(b"OpusHead")
        && let Some(b) = v.get_mut(10..12)
    {
        b.fill(0);
    }
    v
}

/// Pre-skip (48 kHz frames) from an `OpusHead` identification header.
fn opus_head_pre_skip(extra: &[u8]) -> Option<usize> {
    let head = extra.strip_prefix(b"OpusHead")?;
    let b = head.get(2..4)?;
    Some(u16::from_le_bytes([b[0], b[1]]) as usize)
}

/// Streaming FFT resampler with startup-delay trimming and end-of-stream flush.
struct StreamResampler {
    rs: Fft<f32>,
    channels: usize,
    pending: Vec<Vec<f32>>,
    out_buf: Vec<Vec<f32>>,
    delay_left: usize,
    total_in: u64,
    total_out: u64,
    ratio: f64,
}

impl StreamResampler {
    fn new(rate_in: u32, rate_out: u32, channels: usize) -> Result<Self, DecodeError> {
        let rs = Fft::<f32>::new(
            rate_in as usize,
            rate_out as usize,
            1024,
            channels,
            FixedSync::Input,
        )
        .map_err(|e| DecodeError::Other(format!("resampler: {e}")))?;
        let out_max = rs.output_frames_max();
        Ok(StreamResampler {
            delay_left: rs.output_delay(),
            ratio: rs.resample_ratio(),
            out_buf: vec![vec![0.0; out_max]; channels],
            pending: vec![Vec::new(); channels],
            channels,
            rs,
            total_in: 0,
            total_out: 0,
        })
    }

    /// Feeds interleaved samples; appends resampled interleaved samples to `out`.
    fn push(&mut self, interleaved: &[f32], out: &mut Vec<f32>) -> Result<(), DecodeError> {
        let ch = self.channels;
        for frame in interleaved.chunks_exact(ch) {
            for (c, s) in frame.iter().enumerate() {
                self.pending[c].push(*s);
            }
        }
        self.total_in += (interleaved.len() / ch) as u64;
        while self.pending[0].len() >= self.rs.input_frames_next() {
            let need = self.rs.input_frames_next();
            self.run(need, None, out)?;
        }
        Ok(())
    }

    fn run(
        &mut self,
        in_frames: usize,
        partial: Option<usize>,
        out: &mut Vec<f32>,
    ) -> Result<(), DecodeError> {
        let ch = self.channels;
        let input = SequentialSliceOfVecs::new(&self.pending, ch, in_frames)
            .map_err(|e| DecodeError::Other(e.to_string()))?;
        let out_frames_cap = self.out_buf[0].len();
        let mut output = SequentialSliceOfVecs::new_mut(&mut self.out_buf, ch, out_frames_cap)
            .map_err(|e| DecodeError::Other(e.to_string()))?;
        let mut idx = Indexing::new();
        if let Some(p) = partial {
            idx = idx.partial_len(p);
        }
        let (n_in, n_out) = self
            .rs
            .process_into_buffer(&input, &mut output, Some(&idx))
            .map_err(|e| DecodeError::Other(format!("resampler: {e}")))?;
        let skip = self.delay_left.min(n_out);
        self.delay_left -= skip;
        for i in skip..n_out {
            for chan in &self.out_buf {
                out.push(chan[i]);
            }
        }
        self.total_out += (n_out - skip) as u64;
        for p in &mut self.pending {
            p.drain(..n_in.min(p.len()));
        }
        Ok(())
    }

    /// Flushes the remaining input and the filter delay; output length matches the input duration.
    fn finish(&mut self, out: &mut Vec<f32>) -> Result<(), DecodeError> {
        let ch = self.channels;
        let target = (self.total_in as f64 * self.ratio).round() as u64;
        let start_len = out.len();
        let mut partial = self.pending[0].len();
        for _ in 0..16 {
            if self.total_out >= target {
                break;
            }
            let need = self.rs.input_frames_next();
            for p in &mut self.pending {
                p.resize(need, 0.0);
            }
            self.run(need, Some(partial), out)?;
            partial = 0;
            self.pending.iter_mut().for_each(Vec::clear);
        }
        let excess = self.total_out.saturating_sub(target) as usize;
        out.truncate(out.len() - (excess * ch).min(out.len() - start_len));
        self.total_out = target;
        Ok(())
    }
}

/// Converts interleaved frames from `sc` to `dc` channels. Devices up to 8 channels keep the
/// regular mapping (mono fills every channel); wider devices get mono on front L/R, stereo
/// (or any source) on the first channels, and silence on the rest.
fn map_channels(src: &[f32], sc: usize, dc: usize, dst: &mut Vec<f32>) {
    if sc == dc {
        dst.extend_from_slice(src);
        return;
    }
    for frame in src.chunks_exact(sc) {
        match (sc, dc) {
            (1, 9..) => {
                dst.extend([frame[0], frame[0]]);
                dst.extend(std::iter::repeat_n(0.0, dc - 2));
            }
            (1, _) => dst.extend(std::iter::repeat_n(frame[0], dc)),
            (_, 1) => dst.push(frame.iter().sum::<f32>() / sc as f32),
            _ => {
                dst.extend(frame.iter().copied().chain(std::iter::repeat(0.0)).take(dc));
            }
        }
    }
}

/// Worker-side conversion of decoded packets to the output format.
struct Decoding {
    dec: TrackDecoder,
    dev_rate: u32,
    dev_ch: usize,
    rs: Option<(StreamResampler, u32, usize)>,
    tmp: Vec<f32>,
    tmp2: Vec<f32>,
    /// Rebuilds the demuxer (symphonia's fragmented-MP4 reader cannot seek after reaching the end).
    reopen: Box<dyn Fn() -> Result<TrackDecoder, DecodeError> + Send>,
}

impl Decoding {
    /// Decodes one packet and appends it (output format) to `out`. `Ok(false)` at the end of the stream.
    fn step(&mut self, out: &mut Vec<f32>) -> Result<bool, DecodeError> {
        let mut tmp = std::mem::take(&mut self.tmp);
        let r = self.dec.next_samples(&mut tmp);
        self.tmp = tmp;
        match r? {
            Some((rate, ch)) => {
                self.convert(rate, ch, out)?;
                Ok(true)
            }
            None => {
                self.flush(out)?;
                Ok(false)
            }
        }
    }

    fn seek(&mut self, ms: u64, fmt: Option<(u32, usize)>) -> Result<(), DecodeError> {
        if let Some((r, c)) = fmt {
            self.dev_rate = r;
            self.dev_ch = c.max(1);
        }
        self.rs = None;
        if self.dec.reached_end {
            self.dec = (self.reopen)()?;
        }
        match self.dec.seek(ms) {
            Err(DecodeError::Other(_) | DecodeError::Io(_)) => {
                self.dec = (self.reopen)()?;
                self.dec.seek(ms)
            }
            r => r,
        }
    }

    fn convert(&mut self, rate: u32, ch: usize, out: &mut Vec<f32>) -> Result<(), DecodeError> {
        if rate == self.dev_rate {
            map_channels(&self.tmp, ch, self.dev_ch, out);
            return Ok(());
        }
        if self
            .rs
            .as_ref()
            .is_none_or(|(_, r, c)| *r != rate || *c != ch)
        {
            self.flush(out)?;
            self.rs = Some((StreamResampler::new(rate, self.dev_rate, ch)?, rate, ch));
        }
        let mut tmp2 = std::mem::take(&mut self.tmp2);
        tmp2.clear();
        let (rs, _, _) = self.rs.as_mut().expect("resampler");
        let r = rs.push(&self.tmp, &mut tmp2);
        if r.is_ok() {
            map_channels(&tmp2, ch, self.dev_ch, out);
        }
        self.tmp2 = tmp2;
        r
    }

    fn flush(&mut self, out: &mut Vec<f32>) -> Result<(), DecodeError> {
        if let Some((mut rs, _, ch)) = self.rs.take() {
            let mut tmp2 = Vec::new();
            rs.finish(&mut tmp2)?;
            map_channels(&tmp2, ch, self.dev_ch, out);
        }
        Ok(())
    }
}

struct SeekReq {
    ms: u64,
    fmt: Option<(u32, usize)>,
}

struct Queue {
    q: VecDeque<f32>,
    seek: Option<SeekReq>,
    /// Decoding finished (end of stream or failure).
    eof: bool,
    failure: Option<DecodeError>,
    stop: bool,
    /// Leading silence trimming state (used while `Pipe::skip_silence` is set).
    trim: SilenceTrim,
    /// Leading frames dropped by the trimmer and not yet added to the read position.
    skipped_frames: u64,
}

struct Pipe {
    st: Mutex<Queue>,
    cv: Condvar,
    /// Back-pressure: the worker stops decoding while this many samples are queued
    /// (two seconds of audio, with or without silence trimming).
    cap: AtomicUsize,
    skip_silence: AtomicBool,
}

impl Pipe {
    fn new(base_ms: u64, cap: usize, skip_silence: bool) -> Pipe {
        Pipe {
            st: Mutex::new(Queue {
                q: VecDeque::new(),
                seek: None,
                eof: false,
                failure: None,
                stop: false,
                trim: {
                    let mut t = SilenceTrim::default();
                    t.restart(base_ms);
                    t
                },
                skipped_frames: 0,
            }),
            cv: Condvar::new(),
            cap: AtomicUsize::new(cap),
            skip_silence: AtomicBool::new(skip_silence),
        }
    }

    fn set_skip_silence(&self, on: bool) {
        let mut g = self.st.lock().unwrap();
        self.skip_silence.store(on, Ordering::Relaxed);
        if !on {
            // Release what the trimmer holds right away (in order, after the queue), so the
            // reader gets it even if the decoder is waiting.
            let mut out = Vec::new();
            g.trim.disable(&mut out);
            g.q.extend(out);
        }
        drop(g);
        self.cv.notify_all();
    }
}

fn panic_error() -> DecodeError {
    DecodeError::Other("decoder panic".into())
}

fn worker(pipe: Arc<Pipe>, mut d: Decoding) {
    let mut out: Vec<f32> = Vec::new();
    loop {
        let mut g = pipe.st.lock().unwrap();
        loop {
            if g.stop {
                return;
            }
            if let Some(req) = g.seek.take() {
                drop(g);
                let res = catch_unwind(AssertUnwindSafe(|| d.seek(req.ms, req.fmt)))
                    .unwrap_or_else(|_| Err(panic_error()));
                g = pipe.st.lock().unwrap();
                if g.seek.is_none()
                    && let Err(e) = res
                {
                    g.failure = Some(e);
                    g.eof = true;
                }
                pipe.cv.notify_all();
                continue;
            }
            // The leading silence the trimmer holds (at most 10 s, once per track) does not
            // count here, so a long silent intro cannot stall decoding.
            if !g.eof && g.q.len() < pipe.cap.load(Ordering::Relaxed) {
                break;
            }
            g = pipe.cv.wait(g).unwrap();
        }
        drop(g);
        out.clear();
        let res = catch_unwind(AssertUnwindSafe(|| d.step(&mut out)))
            .unwrap_or_else(|_| Err(panic_error()));
        let mut g = pipe.st.lock().unwrap();
        if g.seek.is_some() || g.stop {
            continue; // stale data from before a seek
        }
        match res {
            Ok(more) => {
                let fmt = TrimFormat {
                    rate: d.dev_rate,
                    channels: d.dev_ch,
                };
                if pipe.skip_silence.load(Ordering::Relaxed) {
                    let mut skipped = g.trim.process(&mut out, fmt);
                    if !more {
                        // A track that is silent from the start.
                        skipped += g.trim.finish(&mut out, fmt);
                    }
                    g.skipped_frames += skipped;
                } else {
                    g.trim.disable(&mut out);
                }
                g.q.extend(out.drain(..));
                if !more {
                    g.eof = true;
                }
            }
            Err(e) => {
                g.failure = Some(e);
                g.eof = true;
            }
        }
    }
}

/// Per-source options for [`TrackSource::open_with`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceOptions {
    pub normalize: bool,
    /// Trim silence (below −50 dBFS) at the start and the end of the track.
    pub skip_silence: bool,
}

/// A track decoded on its own thread into a bounded PCM queue (output format). Reading never blocks,
/// so the engine thread keeps serving commands while the network stalls.
pub struct TrackSource {
    pipe: Arc<Pipe>,
    dev_rate: u32,
    dev_ch: usize,
    duration_ms: Option<u64>,
    /// Per-song end cut (only below the duration).
    trim_end_ms: Option<u64>,
    /// The end cut applies: playback is before it and came there from inside.
    trim_end_armed: bool,
    /// An A-B loop that reaches beyond the end cut wins over it.
    loop_b_ms: Option<u64>,
    loudness_db: Option<f32>,
    gain: f32,
    base_ms: u64,
    frames_out: u64,
    /// Frames left after the last read, once a clean end is known.
    eof_frames: Option<usize>,
}

impl TrackSource {
    pub fn open(
        client: reqwest::blocking::Client,
        stream: AudioStream,
        rewriter: Arc<dyn UrlRewriter>,
        dev_rate: u32,
        dev_ch: usize,
        start_ms: u64,
        normalize: bool,
    ) -> Result<Self, DecodeError> {
        let opts = SourceOptions {
            normalize,
            skip_silence: false,
        };
        Self::open_with(client, stream, rewriter, dev_rate, dev_ch, start_ms, opts)
    }

    /// Like [`TrackSource::open`] with all per-source options.
    pub fn open_with(
        client: reqwest::blocking::Client,
        stream: AudioStream,
        rewriter: Arc<dyn UrlRewriter>,
        dev_rate: u32,
        dev_ch: usize,
        start_ms: u64,
        opts: SourceOptions,
    ) -> Result<Self, DecodeError> {
        Self::open_with_reader(
            client,
            stream,
            rewriter,
            (dev_rate, dev_ch),
            start_ms,
            opts,
            None,
            None,
        )
    }

    /// Like [`TrackSource::open`], reading through (and filling) a disk cache entry.
    #[allow(clippy::too_many_arguments)]
    pub fn open_cached(
        client: reqwest::blocking::Client,
        stream: AudioStream,
        rewriter: Arc<dyn UrlRewriter>,
        dev_rate: u32,
        dev_ch: usize,
        start_ms: u64,
        normalize: bool,
        cache: Option<Arc<CacheEntry>>,
    ) -> Result<Self, DecodeError> {
        let opts = SourceOptions {
            normalize,
            skip_silence: false,
        };
        Self::open_with_reader(
            client,
            stream,
            rewriter,
            (dev_rate, dev_ch),
            start_ms,
            opts,
            cache,
            None,
        )
    }

    /// Like [`TrackSource::open_with`], reading through (and filling) a disk cache entry and
    /// starting from an already primed reader (built on the same cache entry) when there is one.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_with_reader(
        client: reqwest::blocking::Client,
        stream: AudioStream,
        rewriter: Arc<dyn UrlRewriter>,
        device: (u32, usize),
        start_ms: u64,
        opts: SourceOptions,
        cache: Option<Arc<CacheEntry>>,
        reader: Option<RangeReader>,
    ) -> Result<Self, DecodeError> {
        if let Some(id) = crate::local::track_id_of(&stream.url) {
            let Some(files) = crate::local::installed() else {
                return Err(DecodeError::Other(
                    "yerel dosya kaynağı kurulu değil".into(),
                ));
            };
            return Self::open_local(files, id, device, start_ms, opts);
        }
        // A demuxer panic on hostile media becomes a load failure instead of a stalled track.
        catch_unwind(AssertUnwindSafe(|| {
            Self::open_inner(
                client, stream, rewriter, device, start_ms, opts, cache, reader,
            )
        }))
        .unwrap_or_else(|_| Err(panic_error()))
    }

    #[allow(clippy::too_many_arguments)]
    fn open_inner(
        client: reqwest::blocking::Client,
        stream: AudioStream,
        rewriter: Arc<dyn UrlRewriter>,
        (dev_rate, dev_ch): (u32, usize),
        start_ms: u64,
        opts: SourceOptions,
        cache: Option<Arc<CacheEntry>>,
        reader: Option<RangeReader>,
    ) -> Result<Self, DecodeError> {
        let loudness_db = stream.loudness_db;
        // Fragmented MP4 (YouTube DASH) reports only the first fragment: read the total from the
        // `sidx` box, or estimate it from size and bitrate.
        let estimate_ms = match (stream.content_length, stream.bitrate) {
            (Some(len), br) if br > 0 => Some(len.saturating_mul(8000) / br as u64),
            _ => None,
        };
        let mut reader = match reader {
            Some(reader) => {
                reader.adopt();
                reader
            }
            None => RangeReader::with_cache(
                client.clone(),
                stream.clone(),
                rewriter.clone(),
                cache.clone(),
            )?,
        };
        let mut head = Vec::new();
        reader.by_ref().take(256 * 1024).read_to_end(&mut head)?;
        reader.seek(SeekFrom::Start(0))?;
        let hints = DurationHints {
            sidx_ms: mp4_duration_ms(&head),
            estimate_ms,
        };
        let dec = TrackDecoder::open(reader, hints)?;
        let reopen = Box::new(move || {
            let r = RangeReader::with_cache(
                client.clone(),
                stream.clone(),
                rewriter.clone(),
                cache.clone(),
            )?;
            TrackDecoder::open(r, hints)
        });
        Self::start(dec, reopen, loudness_db, (dev_rate, dev_ch), start_ms, opts)
    }

    /// Opens a local file through the installed [`crate::local::LocalFiles`]: complete and
    /// seekable, no network and no cache.
    pub fn open_local(
        files: Arc<dyn crate::local::LocalFiles>,
        track_id: &str,
        device: (u32, usize),
        start_ms: u64,
        opts: SourceOptions,
    ) -> Result<Self, DecodeError> {
        // The file open, the probe and the initial seek all stay inside the panic boundary
        // (a hostile file must end in a load failure, never a lost load result).
        catch_unwind(AssertUnwindSafe(|| {
            Self::open_local_inner(files, track_id, device, start_ms, opts)
        }))
        .unwrap_or_else(|_| Err(panic_error()))
    }

    fn open_local_inner(
        files: Arc<dyn crate::local::LocalFiles>,
        track_id: &str,
        device: (u32, usize),
        start_ms: u64,
        opts: SourceOptions,
    ) -> Result<Self, DecodeError> {
        let open = {
            let (files, id) = (files, track_id.to_string());
            move || -> Result<TrackDecoder, DecodeError> {
                let f = files.open(&id).map_err(|e| match e {
                    crate::local::LocalOpenError::Missing(m) => DecodeError::Other(m),
                    crate::local::LocalOpenError::Failed(m) => DecodeError::Io(m),
                })?;
                let src = crate::local::FileSource::new(f.file, f.len);
                catch_unwind(AssertUnwindSafe(|| {
                    TrackDecoder::open_local(Box::new(src), f.ext.as_deref())
                }))
                .unwrap_or_else(|_| Err(panic_error()))
            }
        };
        let dec = open()?;
        Self::start(dec, Box::new(open), None, device, start_ms, opts)
    }

    /// Starts the decode thread on an opened decoder.
    fn start(
        dec: TrackDecoder,
        reopen: Box<dyn Fn() -> Result<TrackDecoder, DecodeError> + Send>,
        loudness_db: Option<f32>,
        (dev_rate, dev_ch): (u32, usize),
        start_ms: u64,
        opts: SourceOptions,
    ) -> Result<Self, DecodeError> {
        eprintln!(
            "[uyarı] flowy-audio: parça kaynağı codec={}, kaynak_hız={}, kaynak_kanal={}, çıkış_hız={dev_rate}, çıkış_kanal={}, yeniden_örnekleme={}",
            dec.codec,
            dec.sample_rate,
            dec.channels,
            dev_ch.max(1),
            if dec.sample_rate == dev_rate {
                "hayır"
            } else {
                "evet"
            },
        );
        let duration_ms = dec.duration_ms;
        let dev_ch = dev_ch.max(1);
        let mut d = Decoding {
            dec,
            dev_rate,
            dev_ch,
            rs: None,
            tmp: Vec::new(),
            tmp2: Vec::new(),
            reopen,
        };
        let base_ms = match duration_ms {
            Some(dur) => start_ms.min(dur.saturating_sub(1)),
            None => start_ms,
        };
        if base_ms > 0 {
            d.seek(base_ms, None)?;
        }
        let pipe = Arc::new(Pipe::new(
            base_ms,
            dev_rate as usize * dev_ch * 2,
            opts.skip_silence,
        ));
        let p2 = pipe.clone();
        std::thread::Builder::new()
            .name("flowy-decode".into())
            .spawn(move || {
                crate::realtime::raise_producer_thread();
                worker(p2, d)
            })
            .map_err(|e| DecodeError::Other(e.to_string()))?;
        let mut s = TrackSource {
            pipe,
            dev_rate,
            dev_ch,
            duration_ms,
            trim_end_ms: None,
            trim_end_armed: false,
            loop_b_ms: None,
            loudness_db,
            gain: 1.0,
            base_ms,
            frames_out: 0,
            eof_frames: None,
        };
        s.set_normalize(opts.normalize);
        Ok(s)
    }

    /// Turns leading/trailing silence trimming on or off. Leading silence is only trimmed when
    /// decoding (re)starts at 0 ms, so switching it on mid-track affects the end only.
    pub fn set_skip_silence(&self, on: bool) {
        self.pipe.set_skip_silence(on);
    }

    pub fn set_normalize(&mut self, on: bool) {
        self.gain = if on {
            normalization_gain(self.loudness_db)
        } else {
            1.0
        };
    }

    /// How far ahead of playback the decoder may run (default two seconds). Smart transitions
    /// raise it so the whole fade-out of the track is decoded before the hand-over.
    pub fn set_lookahead_ms(&self, ms: u32) {
        let ms = ms.clamp(2_000, 30_000) as usize;
        let base = self.dev_rate as usize * self.dev_ch * 2;
        // Memory bound (f32 samples, 16 MB per source); never below the old 2 s.
        let cap = (self.dev_rate as usize * self.dev_ch * ms / 1000)
            .min(MAX_LOOKAHEAD_SAMPLES)
            .max(base);
        self.pipe.cap.store(cap, Ordering::Relaxed);
        self.pipe.cv.notify_all();
    }

    /// Output format (rate, channels) this source was built for.
    pub fn format(&self) -> (u32, usize) {
        (self.dev_rate, self.dev_ch)
    }

    pub fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }

    /// Ends the track at `end_ms`. A position already past it keeps playing to the natural end;
    /// seeking back before it arms the cut again.
    pub fn set_trim_end_ms(&mut self, end_ms: Option<u64>) {
        self.trim_end_ms = end_ms.filter(|end| self.duration_ms.is_none_or(|d| *end < d));
        self.arm_trim(self.position_ms());
    }

    /// The B point of a running A-B loop (`None`: no loop).
    pub fn set_loop_b_ms(&mut self, b_ms: Option<u64>) {
        if self.loop_b_ms != b_ms {
            self.loop_b_ms = b_ms;
            self.arm_trim(self.position_ms());
        }
    }

    fn arm_trim(&mut self, pos_ms: u64) {
        self.trim_end_armed = self
            .trim_end_ms
            .is_some_and(|end| pos_ms < end && self.loop_b_ms.is_none_or(|b| b < end));
    }

    /// Where this pass ends: the armed end cut, else the duration.
    pub fn end_ms(&self) -> Option<u64> {
        self.trim_end_ms
            .filter(|_| self.trim_end_armed)
            .or(self.duration_ms)
    }

    /// Frames left until the armed end cut.
    fn trim_frames_left(&self) -> Option<u64> {
        let end = self.trim_end_ms.filter(|_| self.trim_end_armed)?;
        Some(frames_before(end, self.base_ms, self.dev_rate).saturating_sub(self.frames_out))
    }

    pub(crate) fn eof_frames(&self) -> Option<usize> {
        // The end cut is as known an end as the decoder's: the last frames get faded too.
        self.trim_frames_left()
            .map(|left| usize::try_from(left).unwrap_or(usize::MAX))
            .or(self.eof_frames)
    }

    /// Capacity of the PCM queue in samples (stays bounded: tests use this).
    pub fn queue_capacity(&self) -> usize {
        self.pipe.st.lock().unwrap().q.capacity()
    }

    /// Playback position of the next frame to be read.
    pub fn position_ms(&self) -> u64 {
        self.base_ms
            .saturating_add(self.frames_out.saturating_mul(1000) / self.dev_rate as u64)
    }

    /// Requests a seek; returns immediately. Failures surface later through `take_failure`.
    pub fn seek_ms(&mut self, ms: u64) {
        self.request(ms, None);
    }

    /// Adapts to a new output device (rate/channels), continuing from `pos_ms`.
    pub fn reconfigure(&mut self, dev_rate: u32, dev_ch: usize, pos_ms: u64) {
        let ch = dev_ch.max(1);
        self.dev_rate = dev_rate;
        self.dev_ch = ch;
        self.pipe
            .cap
            .store(dev_rate as usize * ch * 2, Ordering::Relaxed);
        self.request(pos_ms, Some((dev_rate, ch)));
    }

    fn request(&mut self, ms: u64, fmt: Option<(u32, usize)>) {
        let ms = match self.duration_ms {
            Some(d) => ms.min(d.saturating_sub(1)),
            None => ms,
        };
        self.base_ms = ms;
        self.frames_out = 0;
        self.arm_trim(ms);
        self.eof_frames = None;
        let mut g = self.pipe.st.lock().unwrap();
        g.q.clear();
        g.eof = false;
        g.failure = None;
        g.skipped_frames = 0;
        g.trim.restart(ms);
        let fmt = fmt.or_else(|| g.seek.as_ref().and_then(|seek| seek.fmt));
        g.seek = Some(SeekReq { ms, fmt });
        self.pipe.cv.notify_all();
    }
}

/// Frames from `base_ms` to `end_ms`; a stored end far past anything real saturates.
fn frames_before(end_ms: u64, base_ms: u64, rate: u32) -> u64 {
    end_ms
        .saturating_sub(base_ms)
        .saturating_mul(u64::from(rate))
        / 1000
}

/// Samples in `frames`, capped at what a buffer length can say.
fn samples(frames: u64, channels: usize) -> usize {
    usize::try_from(frames)
        .unwrap_or(usize::MAX)
        .saturating_mul(channels)
}

impl Drop for TrackSource {
    fn drop(&mut self) {
        self.pipe.st.lock().unwrap().stop = true;
        self.pipe.cv.notify_all();
    }
}

impl FrameSource for TrackSource {
    fn read(&mut self, out: &mut [f32]) -> usize {
        let mut g = self.pipe.st.lock().unwrap();
        let mut n = out.len().min(g.q.len());
        if let Some(left) = self.trim_frames_left() {
            n = n.min(samples(left, self.dev_ch));
        }
        n -= n % self.dev_ch;
        for (d, s) in out[..n].iter_mut().zip(g.q.drain(..n)) {
            *d = s * self.gain;
        }
        self.eof_frames = (g.eof && g.failure.is_none()).then_some(g.q.len() / self.dev_ch);
        let skipped = std::mem::take(&mut g.skipped_frames);
        drop(g);
        self.frames_out += skipped;
        if n > 0 {
            self.pipe.cv.notify_all();
        }
        self.frames_out += (n / self.dev_ch) as u64;
        n
    }

    fn available(&self) -> usize {
        let available = self.pipe.st.lock().unwrap().q.len();
        self.trim_frames_left()
            .map_or(available, |left| available.min(samples(left, self.dev_ch)))
    }

    fn finished(&self) -> bool {
        let g = self.pipe.st.lock().unwrap();
        (g.eof && g.q.is_empty() && g.seek.is_none()) || self.trim_frames_left() == Some(0)
    }

    fn remaining_frames(&self) -> Option<u64> {
        if let Some(left) = self.trim_frames_left() {
            return Some(left);
        }
        self.duration_ms.map(|d| {
            d.saturating_sub(self.position_ms())
                .saturating_mul(self.dev_rate as u64)
                / 1000
        })
    }

    fn tail_envelope(&self, tail_frames: usize, block_frames: usize, out: &mut Vec<f32>) -> bool {
        let g = self.pipe.st.lock().unwrap();
        // Only when the decoder has reached the end and nothing is pending: the queue then
        // holds exactly the rest of the track.
        // With an end cut the queue's tail is not what will be heard.
        if self.trim_end_armed || !g.eof || g.seek.is_some() || g.failure.is_some() {
            return false;
        }
        let ch = self.dev_ch;
        let frames = g.q.len() / ch;
        if frames == 0 {
            return false;
        }
        let skip = frames.saturating_sub(tail_frames.max(1)) * ch;
        // Output gain applies equally to every block: the ratios the planner uses are unchanged.
        crate::transition::envelope(g.q.iter().copied().skip(skip), ch, block_frames, out);
        !out.is_empty()
    }

    fn take_failure(&mut self) -> Option<SourceFailure> {
        let f = self.pipe.st.lock().unwrap().failure.take()?;
        // A failure behind the end cut is not heard.
        if self.trim_frames_left() == Some(0) {
            return None;
        }
        Some(match f {
            DecodeError::Expired => SourceFailure::Expired {
                at_ms: self.position_ms(),
            },
            e @ (DecodeError::Other(_) | DecodeError::Io(_)) => {
                SourceFailure::Other(format!("{e} (at {} ms)", self.position_ms()))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_head_pre_skip_is_read_and_zeroed_without_touching_the_rest() {
        let mut head = b"OpusHead".to_vec();
        head.extend([1, 2]); // version, channels
        head.extend(312u16.to_le_bytes());
        head.extend(48_000u32.to_le_bytes());
        head.extend([0, 0, 0]); // gain, mapping family
        assert_eq!(opus_head_pre_skip(&head), Some(312));
        let neutral = zero_opus_pre_skip(&head);
        assert_eq!(opus_head_pre_skip(&neutral), Some(0));
        assert_eq!(neutral.len(), head.len());
        assert_eq!(neutral[..10], head[..10]);
        assert_eq!(neutral[12..], head[12..]);
        // Not an OpusHead: untouched.
        assert_eq!(zero_opus_pre_skip(b"other-bytes!"), b"other-bytes!");
    }

    #[test]
    fn wide_devices_get_stereo_on_front_and_silence_elsewhere() {
        for dc in [10usize, 16, 32] {
            let mut out = Vec::new();
            map_channels(&[0.5, -0.5, 0.25, 0.75], 2, dc, &mut out);
            assert_eq!(out.len(), 2 * dc);
            for (frame, (l, r)) in out.chunks_exact(dc).zip([(0.5, -0.5), (0.25, 0.75)]) {
                assert_eq!((frame[0], frame[1]), (l, r));
                assert!(frame[2..].iter().all(|s| *s == 0.0), "{dc}: {frame:?}");
            }
            // Mono goes to both front channels, nothing else.
            let mut out = Vec::new();
            map_channels(&[0.5], 1, dc, &mut out);
            assert_eq!(out.len(), dc);
            assert_eq!((out[0], out[1]), (0.5, 0.5));
            assert!(out[2..].iter().all(|s| *s == 0.0));
            // A 6-channel source keeps its channels in place.
            let mut out = Vec::new();
            map_channels(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 6, dc, &mut out);
            assert_eq!(&out[..6], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
            assert!(out[6..].iter().all(|s| *s == 0.0));
        }
    }

    #[test]
    fn standard_layouts_keep_their_mapping() {
        let mut out = Vec::new();
        map_channels(&[0.5], 1, 8, &mut out);
        assert_eq!(out, vec![0.5; 8]);
        let mut out = Vec::new();
        map_channels(&[0.5, 0.25], 2, 6, &mut out);
        assert_eq!(out, vec![0.5, 0.25, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn format_bounds() {
        assert!(check_format(44_100, 2).is_ok());
        assert!(check_format(8_000, 1).is_ok());
        assert!(check_format(192_000, 8).is_ok());
        assert!(check_format(7_999, 2).is_err());
        assert!(check_format(16_777_213, 2).is_err());
        assert!(check_format(48_000, 0).is_err());
        assert!(check_format(48_000, 9).is_err());
    }

    #[test]
    fn a_huge_trim_end_saturates_instead_of_overflowing() {
        assert_eq!(frames_before(u64::MAX, 0, 48_000), u64::MAX / 1000);
        assert_eq!(frames_before(2_000, 500, 48_000), 72_000);
        assert_eq!(samples(u64::MAX, 2), usize::MAX);
        assert_eq!(samples(3, 2), 6);
    }

    #[test]
    fn absurd_durations_are_ignored_and_never_overflow() {
        let h = DurationHints {
            sidx_ms: Some(u64::MAX),
            estimate_ms: Some(u64::MAX),
        };
        assert_eq!(h.resolve(Some(180_000)), Some(180_000));
        assert_eq!(h.resolve(None), None);
        let h = DurationHints {
            sidx_ms: None,
            estimate_ms: Some(MAX_DURATION_MS),
        };
        assert_eq!(h.resolve(Some(u64::MAX)), Some(MAX_DURATION_MS));
    }

    #[test]
    fn switching_skip_silence_off_releases_held_samples_at_once() {
        let pipe = Pipe::new(0, 48_000 * 2 * 2, true);
        let fmt = TrimFormat {
            rate: 48_000,
            channels: 2,
        };
        {
            let mut g = pipe.st.lock().unwrap();
            g.q.extend([0.5f32; 960]);
            // One second of leading silence: held by the trimmer, not queued.
            let mut chunk = vec![0.0f32; 96_000];
            g.trim.process(&mut chunk, fmt);
            assert!(chunk.is_empty());
            assert_eq!(g.trim.held_len(), 96_000);
        }
        pipe.set_skip_silence(false);
        let g = pipe.st.lock().unwrap();
        assert_eq!(g.trim.held_len(), 0);
        assert_eq!(g.q.len(), 960 + 96_000);
        assert_eq!(g.q[0], 0.5);
    }

    #[test]
    fn a_panic_is_turned_into_a_decode_error() {
        let r: Result<(), DecodeError> = catch_unwind(AssertUnwindSafe(|| panic!("boom")))
            .unwrap_or_else(|_| Err(panic_error()));
        assert!(matches!(r, Err(DecodeError::Other(m)) if m == "decoder panic"));
    }
}
