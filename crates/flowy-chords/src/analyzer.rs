//! Akışlı çözümleyici: PCM parça parça verilir, bellek ve iş kare sayısıyla sınırlıdır.

use crate::dsp::{ANALYSIS_RATE, FFT_SIZE, Frame, HOP, Resampler, Stft};
use crate::recognize::{
    MIN_CHORD_MS, detect_key, enforce_min_duration, hop_ms, state_chord, viterbi,
};
use crate::theory::{Analysis, Chord, ChordSegment};

pub struct ChordAnalyzer {
    input_rate: u32,
    resampler: Resampler,
    stft: Stft,
    resampled: Vec<f32>,
    pending: Vec<f32>,
    frames: Vec<Frame>,
    input_samples: u64,
}

impl ChordAnalyzer {
    /// `sample_rate`: verilecek tek kanallı PCM'in hızı (herhangi bir hız).
    pub fn new(sample_rate: u32) -> ChordAnalyzer {
        ChordAnalyzer {
            input_rate: sample_rate.max(1),
            resampler: Resampler::new(sample_rate),
            stft: Stft::new(),
            resampled: Vec::new(),
            pending: Vec::new(),
            frames: Vec::new(),
            input_samples: 0,
        }
    }

    /// Şimdiye dek çözülen süre (ms).
    pub fn processed_ms(&self) -> u64 {
        self.input_samples * 1000 / u64::from(self.input_rate)
    }

    pub fn push(&mut self, mono: &[f32]) {
        self.input_samples += mono.len() as u64;
        self.resampled.clear();
        self.resampler.push(mono, &mut self.resampled);
        self.pending.extend_from_slice(&self.resampled);
        while self.pending.len() >= FFT_SIZE {
            let f = self.stft.frame(&self.pending[..FFT_SIZE]);
            self.frames.push(f);
            self.pending.drain(..HOP);
        }
    }

    pub fn finish(mut self) -> Analysis {
        // Son kare: kalan, daha önce tam kapsanmamış örnekler sıfırla doldurulur.
        if self.pending.len() > FFT_SIZE - HOP {
            self.pending.resize(FFT_SIZE, 0.0);
            let f = self.stft.frame(&self.pending[..FFT_SIZE]);
            self.frames.push(f);
        }
        let duration_ms = self.processed_ms();
        let hop = hop_ms();
        let path = viterbi(&self.frames);
        let runs = enforce_min_duration(&path, hop, MIN_CHORD_MS);
        // Kare i (i·HOP .. i·HOP + FFT) merkezi i·HOP + FFT/2; bölgesi merkezin ± HOP/2'si.
        let offset = (FFT_SIZE - HOP) as f64 / 2.0 * 1000.0 / f64::from(ANALYSIS_RATE);
        let mut segments = Vec::with_capacity(runs.len());
        let mut frame = 0usize;
        for (state, n) in &runs {
            let start = if frame == 0 {
                0
            } else {
                (frame as f64 * hop + offset).round() as u64
            };
            frame += n;
            let end = if frame >= self.frames.len() {
                duration_ms
            } else {
                (frame as f64 * hop + offset).round() as u64
            };
            let (start, end) = (start.min(duration_ms), end.min(duration_ms));
            if end > start || segments.is_empty() {
                segments.push(ChordSegment {
                    start_ms: start,
                    end_ms: end.max(start),
                    chord: state_chord(*state),
                });
            }
        }
        let mut sum = [0.0f32; 12];
        for f in self.frames.iter().filter(|f| !f.silent) {
            for (s, c) in sum.iter_mut().zip(&f.chroma) {
                *s += c;
            }
        }
        // Hiç ses yoksa tek bir "akor yok" bölümü.
        if segments.is_empty() && duration_ms > 0 {
            segments.push(ChordSegment {
                start_ms: 0,
                end_ms: duration_ms,
                chord: Chord::NONE,
            });
        }
        Analysis {
            segments,
            key: detect_key(&sum),
            duration_ms,
        }
    }
}

/// Tüm PCM bellekteyse tek çağrı.
pub fn analyze(mono: &[f32], sample_rate: u32) -> Analysis {
    let mut a = ChordAnalyzer::new(sample_rate);
    for chunk in mono.chunks(16_384) {
        a.push(chunk);
    }
    a.finish()
}
