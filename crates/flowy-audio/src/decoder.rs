//! AAC/M4A decoding (symphonia) and conversion to the output device format (rubato resampling,
//! channel mapping, loudness normalization).

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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

use crate::gain::normalization_gain;
use crate::mixer::{FrameSource, SourceFailure};
use crate::range_reader::{RangeReader, is_expired};

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// The stream URL expired (HTTP 403/410) while reading.
    #[error("stream URL expired")]
    Expired,
    #[error("{0}")]
    Other(String),
}

impl From<io::Error> for DecodeError {
    fn from(e: io::Error) -> Self {
        if is_expired(&e) {
            DecodeError::Expired
        } else {
            DecodeError::Other(e.to_string())
        }
    }
}

fn map_sym(e: SymError) -> DecodeError {
    match e {
        SymError::IoError(e) => e.into(),
        other => DecodeError::Other(other.to_string()),
    }
}

/// Demuxer + decoder for one track; yields interleaved f32 at the source rate.
pub struct TrackDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    pub sample_rate: u32,
    pub channels: usize,
    pub duration_ms: Option<u64>,
    skip_frames: usize,
    expired: Arc<AtomicBool>,
}

impl TrackDecoder {
    pub fn open(reader: RangeReader) -> Result<Self, DecodeError> {
        let expired = reader.expired_flag();
        let with_flag = |e: SymError| {
            if expired.load(Ordering::SeqCst) {
                DecodeError::Expired
            } else {
                map_sym(e)
            }
        };
        let mss = MediaSourceStream::new(Box::new(reader), Default::default());
        let mut hint = Hint::new();
        hint.mime_type("audio/mp4");
        let format = symphonia::default::get_probe()
            .probe(
                &hint,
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
        let duration_ms = track
            .duration
            .and_then(|d| time_base.and_then(|tb| tb.calc_duration(d)))
            .map(|t| t.as_millis().max(0) as u64)
            .or_else(|| track.num_frames.map(|n| n * 1000 / sample_rate as u64));
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(map_sym)?;
        Ok(TrackDecoder {
            format,
            decoder,
            track_id,
            time_base,
            sample_rate,
            channels,
            duration_ms,
            skip_frames: 0,
            expired,
        })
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
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(None),
                Err(SymError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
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
        let diff = seeked.required_ts.get() - seeked.actual_ts.get();
        self.skip_frames = match (self.time_base, diff > 0) {
            (Some(tb), true) => tb
                .calc_time(Timestamp::new(diff))
                .map(|t| (t.as_secs_f64() * self.sample_rate as f64).round() as usize)
                .unwrap_or(0),
            _ => 0,
        };
        Ok(())
    }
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

fn map_channels(src: &[f32], sc: usize, dc: usize, dst: &mut Vec<f32>) {
    if sc == dc {
        dst.extend_from_slice(src);
        return;
    }
    for frame in src.chunks_exact(sc) {
        match (sc, dc) {
            (1, _) => dst.extend(std::iter::repeat_n(frame[0], dc)),
            (_, 1) => dst.push(frame.iter().sum::<f32>() / sc as f32),
            _ => {
                dst.extend(frame.iter().copied().chain(std::iter::repeat(0.0)).take(dc));
            }
        }
    }
}

/// A decoded track converted to the output format; the mixer's unit of playback.
pub struct TrackSource {
    dec: TrackDecoder,
    dev_rate: u32,
    dev_ch: usize,
    rs: Option<(StreamResampler, u32, usize)>,
    pending: Vec<f32>,
    cursor: usize,
    tmp: Vec<f32>,
    tmp2: Vec<f32>,
    eof: bool,
    failure: Option<SourceFailure>,
    base_ms: u64,
    frames_out: u64,
    loudness_db: Option<f32>,
    gain: f32,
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
        let loudness_db = stream.loudness_db;
        let reader = RangeReader::new(client, stream, rewriter)?;
        let dec = TrackDecoder::open(reader)?;
        let mut s = TrackSource {
            dec,
            dev_rate,
            dev_ch: dev_ch.max(1),
            rs: None,
            pending: Vec::new(),
            cursor: 0,
            tmp: Vec::new(),
            tmp2: Vec::new(),
            eof: false,
            failure: None,
            base_ms: 0,
            frames_out: 0,
            loudness_db,
            gain: 1.0,
        };
        s.set_normalize(normalize);
        if start_ms > 0 {
            s.seek_ms(start_ms)?;
        }
        Ok(s)
    }

    pub fn set_normalize(&mut self, on: bool) {
        self.gain = if on {
            normalization_gain(self.loudness_db)
        } else {
            1.0
        };
    }

    /// Output format (rate, channels) this source was built for.
    pub fn format(&self) -> (u32, usize) {
        (self.dev_rate, self.dev_ch)
    }

    pub fn duration_ms(&self) -> Option<u64> {
        self.dec.duration_ms
    }

    /// Playback position of the next frame to be read.
    pub fn position_ms(&self) -> u64 {
        self.base_ms + self.frames_out * 1000 / self.dev_rate as u64
    }

    pub fn seek_ms(&mut self, ms: u64) -> Result<(), DecodeError> {
        self.dec.seek(ms)?;
        self.rs = None;
        self.pending.clear();
        self.cursor = 0;
        self.eof = false;
        self.failure = None;
        self.base_ms = ms;
        self.frames_out = 0;
        Ok(())
    }

    /// Adapts to a new output device (rate/channels), keeping the playback position.
    pub fn reconfigure(
        &mut self,
        dev_rate: u32,
        dev_ch: usize,
        pos_ms: u64,
    ) -> Result<(), DecodeError> {
        let pos = pos_ms;
        self.dev_rate = dev_rate;
        self.dev_ch = dev_ch.max(1);
        self.seek_ms(pos)
    }

    fn pump(&mut self) {
        let mut tmp = std::mem::take(&mut self.tmp);
        let r = self.dec.next_samples(&mut tmp);
        self.tmp = tmp;
        match r {
            Ok(Some((rate, ch))) => {
                if let Err(e) = self.convert(rate, ch) {
                    self.fail(e);
                }
            }
            Ok(None) => {
                if let Err(e) = self.flush() {
                    self.fail(e);
                }
                self.eof = true;
            }
            Err(e) => self.fail(e),
        }
    }

    fn fail(&mut self, e: DecodeError) {
        self.failure = Some(match e {
            DecodeError::Expired => SourceFailure::Expired {
                at_ms: self.position_ms(),
            },
            DecodeError::Other(m) => SourceFailure::Other(m),
        });
        self.eof = true;
    }

    fn convert(&mut self, rate: u32, ch: usize) -> Result<(), DecodeError> {
        if self.cursor > 0 && self.cursor == self.pending.len() {
            self.pending.clear();
            self.cursor = 0;
        }
        if rate == self.dev_rate {
            map_channels(&self.tmp, ch, self.dev_ch, &mut self.pending);
            return Ok(());
        }
        if self
            .rs
            .as_ref()
            .is_none_or(|(_, r, c)| *r != rate || *c != ch)
        {
            self.flush()?;
            self.rs = Some((StreamResampler::new(rate, self.dev_rate, ch)?, rate, ch));
        }
        let mut tmp2 = std::mem::take(&mut self.tmp2);
        tmp2.clear();
        let (rs, _, _) = self.rs.as_mut().expect("resampler");
        let r = rs.push(&self.tmp, &mut tmp2);
        if r.is_ok() {
            let ch = self.rs.as_ref().map(|x| x.2).unwrap_or(ch);
            map_channels(&tmp2, ch, self.dev_ch, &mut self.pending);
        }
        self.tmp2 = tmp2;
        r
    }

    fn flush(&mut self) -> Result<(), DecodeError> {
        if let Some((mut rs, _, ch)) = self.rs.take() {
            let mut tmp2 = Vec::new();
            rs.finish(&mut tmp2)?;
            map_channels(&tmp2, ch, self.dev_ch, &mut self.pending);
        }
        Ok(())
    }
}

impl FrameSource for TrackSource {
    fn read(&mut self, out: &mut [f32]) -> usize {
        while self.pending.len() - self.cursor < out.len() && !self.eof {
            self.pump();
        }
        let n = out.len().min(self.pending.len() - self.cursor);
        for (d, s) in out[..n]
            .iter_mut()
            .zip(&self.pending[self.cursor..self.cursor + n])
        {
            *d = *s * self.gain;
        }
        self.cursor += n;
        self.frames_out += (n / self.dev_ch) as u64;
        n
    }

    fn remaining_frames(&self) -> Option<u64> {
        self.dec
            .duration_ms
            .map(|d| d.saturating_sub(self.position_ms()) * self.dev_rate as u64 / 1000)
    }

    fn take_failure(&mut self) -> Option<SourceFailure> {
        self.failure.take()
    }
}
