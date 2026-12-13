//! Akışlı çözümleyici. PCM parça parça verilir, bellek ve iş kare sayısıyla sınırlıdır.

use crate::dsp::{ANALYSIS_RATE, FFT_SIZE, Frame, HOP, Onsets, Resampler, Spectrum, Stft, Tuning};
use crate::recognize::{detect_key, viterbi};
use crate::theory::{Analysis, Chord, ChordSegment, PitchClass};

pub struct ChordAnalyzer {
    input_rate: u32,
    resampler: Resampler,
    stft: Stft,
    resampled: Vec<f32>,
    pending: Vec<f32>,
    spectra: Vec<Spectrum>,
    tuning: Tuning,
    onsets: Onsets,
    input_samples: u64,
    output_samples: usize,
}

impl ChordAnalyzer {
    /// `sample_rate` tek kanallı PCM'in örnekleme hızıdır.
    pub fn new(sample_rate: u32) -> ChordAnalyzer {
        ChordAnalyzer {
            input_rate: sample_rate.max(1),
            resampler: Resampler::new(sample_rate),
            stft: Stft::new(),
            resampled: Vec::new(),
            // İlk Hann penceresinin merkezi t=0. Pencere süresi zaman eksenine eklenmez.
            pending: vec![0.0; FFT_SIZE / 2],
            spectra: Vec::new(),
            tuning: Tuning::default(),
            onsets: Onsets::default(),
            input_samples: 0,
            output_samples: 0,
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
        self.output_samples += self.resampled.len();
        self.onsets.push(&self.resampled);
        self.pending.extend_from_slice(&self.resampled);
        let mut consumed = 0;
        while self.pending.len() - consumed >= FFT_SIZE {
            let window = &self.pending[consumed..consumed + FFT_SIZE];
            self.spectra
                .push(self.stft.spectrum(window, &mut self.tuning));
            consumed += HOP;
        }
        self.pending.drain(..consumed);
    }

    pub fn finish(mut self) -> Analysis {
        while self.spectra.len() * HOP < self.output_samples {
            self.pending.resize(FFT_SIZE, 0.0);
            self.spectra
                .push(self.stft.spectrum(&self.pending, &mut self.tuning));
            self.pending.drain(..HOP);
        }
        let duration_ms = self.processed_ms();
        let tuning = self.tuning.offset();
        let frames: Vec<_> = self.spectra.iter().map(|s| s.frame(tuning)).collect();
        let mut sum = [0.0f32; 12];
        for f in &frames {
            for (s, c) in sum.iter_mut().zip(&f.chroma) {
                *s += c;
            }
        }
        let key = detect_key(&sum);
        let anchors: Vec<_> = (0..frames.len())
            .map(|i| {
                let midpoint = (i * HOP).saturating_sub(HOP / 2) as u64;
                onset_near(midpoint, &self.onsets.samples)
            })
            .collect();
        let nearby_onsets: Vec<_> = anchors
            .iter()
            .enumerate()
            .map(|(i, anchor)| {
                let midpoint = (i * HOP).saturating_sub(HOP / 2) as u64;
                anchor.is_some_and(|s| s.abs_diff(midpoint) <= HOP as u64 / 2)
            })
            .collect();
        let path = viterbi(&frames, &nearby_onsets, key);
        let segments = segments(&path, &frames, &anchors, duration_ms);
        Analysis {
            segments,
            key,
            duration_ms,
        }
    }
}

fn onset_near(midpoint: u64, onsets: &[u64]) -> Option<u64> {
    let after = onsets.partition_point(|&s| s < midpoint);
    [
        after.checked_sub(1).and_then(|i| onsets.get(i)),
        onsets.get(after),
    ]
    .into_iter()
    .flatten()
    .copied()
    .min_by_key(|&s| s.abs_diff(midpoint))
    .filter(|&s| s.abs_diff(midpoint) <= HOP as u64)
}

fn samples_to_ms(samples: u64) -> u64 {
    let rate = u64::from(ANALYSIS_RATE);
    (samples * 1000 + rate / 2) / rate
}

fn segments(
    path: &[u8],
    frames: &[Frame],
    anchors: &[Option<u64>],
    duration_ms: u64,
) -> Vec<ChordSegment> {
    if path.is_empty() {
        return (duration_ms > 0)
            .then_some(ChordSegment {
                start_ms: 0,
                end_ms: duration_ms,
                chord: Chord::NONE,
            })
            .into_iter()
            .collect();
    }
    let mut labels = Vec::with_capacity(path.len());
    let mut i = 0;
    for run in path.chunk_by(|a, b| a == b) {
        let end = i + run.len();
        let chord = Chord::from_template_index(usize::from(run[0]));
        label_bass_run(chord, &frames[i..end], &mut labels);
        i = end;
    }
    let mut out: Vec<ChordSegment> = Vec::new();
    let mut start_ms = 0;
    let mut next = 0;
    for run in labels.chunk_by(|a, b| a == b) {
        next += run.len();
        let end_ms = if next == labels.len() {
            duration_ms
        } else {
            let midpoint = (next * HOP - HOP / 2) as u64;
            anchors[next]
                .map(samples_to_ms)
                .filter(|&ms| ms > start_ms)
                .unwrap_or_else(|| samples_to_ms(midpoint))
                .clamp(start_ms, duration_ms)
        };
        if end_ms > start_ms {
            let chord = run[0];
            // Kısa, aynı akora dönen sapmalar süzülür. Bir sonraki akora bağlanan geçişler kalır.
            let n = out.len();
            if n >= 2 && out[n - 2].chord == chord && out[n - 1].end_ms - out[n - 1].start_ms < 400
            {
                out.pop();
            }
            if let Some(last) = out.last_mut().filter(|s| s.chord == chord) {
                last.end_ms = end_ms;
            } else {
                out.push(ChordSegment {
                    start_ms,
                    end_ms,
                    chord,
                });
            }
        }
        start_ms = end_ms;
    }
    out
}

fn label_bass_run(chord: Chord, frames: &[Frame], labels: &mut Vec<Chord>) {
    if chord.is_none() {
        labels.resize(labels.len() + frames.len(), chord);
        return;
    }
    let mut bass = [0.0f32; 12];
    for frame in frames {
        for (total, observed) in bass.iter_mut().zip(frame.bass) {
            *total += observed;
        }
    }
    let preferred = |profile: &[f32; 12], n: usize| {
        chord
            .quality
            .intervals()
            .iter()
            .map(|&step| (chord.root.index() + step) % 12)
            .find(|&pc| profile[pc] >= 0.66 * n as f32)
    };
    let annotate = |pc: Option<usize>| Chord {
        bass: pc
            .filter(|&pc| pc != chord.root.index())
            .map(|pc| PitchClass::new(pc as i32)),
        ..chord
    };
    let whole = annotate(preferred(&bass, frames.len()));
    let from = labels.len();
    let mut current = None;
    let mut start = 0;
    for (i, pair) in frames.windows(2).enumerate() {
        let Some(pc) =
            preferred(&pair[0].bass, 1).filter(|p| Some(*p) == preferred(&pair[1].bass, 1))
        else {
            continue;
        };
        if let Some(old) = current.filter(|&old| old != pc) {
            labels.resize(from + i, annotate(Some(old)));
            start = i;
        }
        current = Some(pc);
    }
    let last = if start > 0 { annotate(current) } else { whole };
    labels.resize(from + frames.len(), last);
}

/// Tüm PCM bellekteyse tek çağrı.
pub fn analyze(mono: &[f32], sample_rate: u32) -> Analysis {
    let mut a = ChordAnalyzer::new(sample_rate);
    for chunk in mono.chunks(16_384) {
        a.push(chunk);
    }
    a.finish()
}
