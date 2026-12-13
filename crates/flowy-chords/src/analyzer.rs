//! Akışlı çözümleyici. PCM parça parça verilir, bellek ve iş kare sayısıyla sınırlıdır.

use crate::dsp::{
    ANALYSIS_RATE, FFT_SIZE, Frame, HOP, MAX_SAMPLE_RATE, MIN_SAMPLE_RATE, Onsets, Resampler,
    Spectrum, Stft, Tuning,
};
use crate::recognize::{detect_key, viterbi};
use crate::theory::{Analysis, Chord, ChordSegment, PitchClass, Quality};

const INPUT_CHUNK: usize = 4096;
/// En fazla çözümlenecek süre (saniye): uzun/güvensiz kayıtlarda bellek üst sınırı.
const MAX_ANALYSIS_SECS: u64 = 30 * 60;
const MAX_FRAMES: usize = ((MAX_ANALYSIS_SECS * ANALYSIS_RATE as u64) / HOP as u64) as usize;

pub struct ChordAnalyzer {
    input_rate: u32,
    valid_rate: bool,
    resampler: Resampler,
    stft: Stft,
    resampled: Vec<f32>,
    pending: Vec<f32>,
    spectra: Vec<Spectrum>,
    tuning: Tuning,
    onsets: Onsets,
    input_samples: u64,
    output_samples: u64,
}

impl ChordAnalyzer {
    /// `sample_rate` tek kanallı PCM'in örnekleme hızıdır.
    pub fn new(sample_rate: u32) -> ChordAnalyzer {
        let valid_rate = (MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate);
        let effective_rate = sample_rate.clamp(MIN_SAMPLE_RATE, MAX_SAMPLE_RATE);
        ChordAnalyzer {
            input_rate: effective_rate,
            valid_rate,
            resampler: Resampler::new(effective_rate),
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
        if !self.valid_rate {
            return 0;
        }
        (u128::from(self.input_samples) * 1000 / u128::from(self.input_rate)) as u64
    }

    pub fn push(&mut self, mono: &[f32]) {
        if !self.valid_rate {
            return;
        }
        self.input_samples = self.input_samples.saturating_add(mono.len() as u64);
        if self.spectra.len() >= MAX_FRAMES {
            return;
        }
        for chunk in mono.chunks(INPUT_CHUNK) {
            if self.spectra.len() >= MAX_FRAMES {
                break;
            }
            self.resampled.clear();
            self.resampler.push(chunk, &mut self.resampled);
            self.output_samples = self
                .output_samples
                .saturating_add(self.resampled.len() as u64);
            self.onsets.push(&self.resampled);
            self.pending.extend_from_slice(&self.resampled);
            let mut consumed = 0;
            while self.pending.len().saturating_sub(consumed) >= FFT_SIZE {
                if self.spectra.len() >= MAX_FRAMES {
                    break;
                }
                let window = &self.pending[consumed..consumed + FFT_SIZE];
                self.spectra
                    .push(self.stft.spectrum(window, &mut self.tuning));
                consumed += HOP;
            }
            if self.spectra.len() >= MAX_FRAMES {
                self.pending.clear();
                self.resampled.clear();
                break;
            }
            self.pending.drain(..consumed);
        }
    }

    pub fn finish(mut self) -> Analysis {
        if !self.valid_rate {
            return Analysis {
                segments: Vec::new(),
                key: None,
                duration_ms: 0,
            };
        }
        while self.spectra.len() < MAX_FRAMES
            && (self.spectra.len() as u64).saturating_mul(HOP as u64) < self.output_samples
        {
            self.pending.resize(FFT_SIZE, 0.0);
            self.spectra
                .push(self.stft.spectrum(&self.pending, &mut self.tuning));
            self.pending.drain(..HOP);
        }
        self.pending = Vec::new();
        self.resampled = Vec::new();
        let duration_ms = self.processed_ms();
        let tuning = self.tuning.offset();
        let frame_count = self.spectra.len();
        let anchors: Vec<_> = (0..frame_count)
            .map(|i| anchor_near(boundary_sample(i), &self.onsets.events))
            .collect();
        let onset_strengths: Vec<f32> = (0..frame_count)
            .map(|i| {
                if i == 0 {
                    0.0
                } else {
                    onset_strength_at(boundary_sample(i), &self.onsets.events)
                }
            })
            .collect();
        self.onsets.events = Vec::new();
        let spectra = std::mem::take(&mut self.spectra);
        let frames: Vec<_> = (0..spectra.len())
            .map(|i| {
                let prev = i.checked_sub(1).and_then(|j| spectra.get(j));
                let next = spectra.get(i + 1);
                let is_onset = onset_strengths.get(i).copied().unwrap_or(0.0) > 0.0;
                let next_is_onset = onset_strengths.get(i + 1).copied().unwrap_or(0.0) > 0.0;
                spectra[i].frame_with_context(tuning, prev, next, is_onset, next_is_onset)
            })
            .collect();
        drop(spectra);
        let mut sum = [0.0f32; 12];
        for f in &frames {
            for (s, c) in sum.iter_mut().zip(&f.chroma) {
                if c.is_finite() {
                    *s += c;
                }
            }
        }
        let key = detect_key(&sum);
        let path = viterbi(&frames, &onset_strengths, key);
        let segments = segments(&path, &frames, &anchors, &onset_strengths, duration_ms);
        Analysis {
            segments,
            key,
            duration_ms,
        }
    }
}

/// Kare `i` pencere merkezi `i * HOP` örneğindedir; `i-1` ve `i` arası sınır orta noktadır.
fn boundary_sample(frame_index: usize) -> u64 {
    (frame_index as u64)
        .saturating_mul(HOP as u64)
        .saturating_sub(HOP as u64 / 2)
}

fn onset_strength_at(midpoint: u64, onsets: &[(u64, f32)]) -> f32 {
    let lo = midpoint.saturating_sub(HOP as u64 / 2);
    let hi = midpoint.saturating_add(HOP as u64 / 2);
    let start = onsets.partition_point(|&(s, _)| s < lo);
    let mut best = 0.0f32;
    for &(s, strength) in &onsets[start..] {
        if s > hi {
            break;
        }
        if strength.is_finite() {
            best = best.max(strength);
        }
    }
    best
}

fn anchor_near(midpoint: u64, onsets: &[(u64, f32)]) -> Option<u64> {
    let lo = midpoint.saturating_sub(HOP as u64);
    let hi = midpoint.saturating_add(HOP as u64);
    let start = onsets.partition_point(|&(s, _)| s < lo);
    let mut best: Option<(u64, f32)> = None;
    for &(s, strength) in &onsets[start..] {
        if s > hi {
            break;
        }
        let dist_frac = s.abs_diff(midpoint) as f32 / HOP as f32;
        let bonus = if strength.is_finite() {
            0.15 * strength.clamp(0.0, 2.0)
        } else {
            0.0
        };
        let cost = dist_frac - bonus;
        if best.is_none_or(|(_, best_cost)| cost < best_cost) {
            best = Some((s, cost));
        }
    }
    best.map(|(s, _)| s)
}

fn samples_to_ms(samples: u64) -> u64 {
    let rate = u128::from(ANALYSIS_RATE);
    ((u128::from(samples) * 1000 + rate / 2) / rate) as u64
}

const STRONG_ONSET: f32 = 0.65;

fn segments(
    path: &[u8],
    frames: &[Frame],
    anchors: &[Option<u64>],
    onset_strengths: &[f32],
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
    let mut out_strong: Vec<bool> = Vec::new();
    let mut start_ms = 0;
    let mut next = 0;
    for run in labels.chunk_by(|a, b| a == b) {
        let run_start = next;
        next += run.len();
        let end_ms = if next == labels.len() {
            duration_ms
        } else {
            let midpoint = boundary_sample(next);
            anchors[next]
                .map(samples_to_ms)
                .filter(|&ms| ms > start_ms)
                .unwrap_or_else(|| samples_to_ms(midpoint))
                .clamp(start_ms, duration_ms)
        };
        if end_ms > start_ms {
            let chord = run[0];
            let strong_start = run_start > 0
                && onset_strengths.get(run_start).copied().unwrap_or(0.0) >= STRONG_ONSET;
            // Kısa, aynı akora dönen sapmalar süzülür. Güçlü atak yoksa eşik ~0.5 s'dir.
            let n = out.len();
            if n >= 2 && out[n - 2].chord == chord {
                let limit_ms = if out_strong[n - 1] { 280 } else { 520 };
                if out[n - 1].end_ms - out[n - 1].start_ms < limit_ms {
                    out.pop();
                    out_strong.pop();
                }
            }
            if let Some(last) = out.last_mut().filter(|s| s.chord == chord) {
                last.end_ms = end_ms;
            } else {
                out.push(ChordSegment {
                    start_ms,
                    end_ms,
                    chord,
                });
                out_strong.push(strong_start);
            }
        }
        start_ms = end_ms;
    }
    out
}

/// Segment boyunca bas kararlıysa, kök değilse, akor sesi veya yaygın slash (3'lü/5'li/b7)
/// ise ve açık farkla öne çıkıyorsa slash ekler; aksi halde sade akoru korur.
fn label_bass_run(chord: Chord, frames: &[Frame], labels: &mut Vec<Chord>) {
    let plain = Chord {
        bass: None,
        ..chord
    };
    if chord.is_none() || frames.len() < 3 {
        labels.resize(labels.len() + frames.len(), plain);
        return;
    }
    let mut bass = [0.0f32; 12];
    let mut bass_frames = 0usize;
    for frame in frames {
        let frame_total: f32 = frame
            .bass
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .sum();
        if frame_total > 1e-6 {
            bass_frames += 1;
            for (total, observed) in bass.iter_mut().zip(frame.bass) {
                if observed.is_finite() && observed > 0.0 {
                    *total += observed;
                }
            }
        }
    }
    // Segmentin en az %55'inde ve en az 3 karede (~420 ms) bas bulunmalı.
    if bass_frames < 3 || bass_frames * 20 < frames.len() * 11 {
        labels.resize(labels.len() + frames.len(), plain);
        return;
    }
    let mut best_pc = 0usize;
    let mut best_val = 0.0f32;
    let mut second_val = 0.0f32;
    for (pc, &raw) in bass.iter().enumerate() {
        let v = if raw.is_finite() && raw > 0.0 {
            raw
        } else {
            0.0
        };
        if v > best_val {
            second_val = best_val;
            best_val = v;
            best_pc = pc;
        } else if v > second_val {
            second_val = v;
        }
    }
    let root = chord.root.index();
    if best_val <= 0.0 || best_pc == root {
        labels.resize(labels.len() + frames.len(), plain);
        return;
    }
    let rel = (best_pc + 12 - root) % 12;
    let is_chord_tone = chord.quality.intervals().contains(&rel);
    let is_b7_slash = rel == 10;
    let is_iv_over_v = rel == 2 && chord.quality == Quality::Maj;
    if !is_chord_tone && !is_b7_slash && !is_iv_over_v {
        labels.resize(labels.len() + frames.len(), plain);
        return;
    }
    // Kare bazında kararlılık: aynı bas sınıfı baslı karelerin çoğunda açık lider olmalı.
    let mut dominant_frames = 0usize;
    for frame in frames {
        let frame_total: f32 = frame
            .bass
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .sum();
        if frame_total <= 1e-6 {
            continue;
        }
        let best_here = frame.bass[best_pc];
        if !best_here.is_finite() || best_here < 0.45 {
            continue;
        }
        let other_max = frame
            .bass
            .iter()
            .enumerate()
            .filter(|&(pc, v)| pc != best_pc && v.is_finite() && *v > 0.0)
            .map(|(_, &v)| v)
            .fold(0.0f32, f32::max);
        if best_here >= 1.6 * other_max {
            dominant_frames += 1;
        }
    }
    let nf = bass_frames as f32;
    let root_val = if bass[root].is_finite() && bass[root] > 0.0 {
        bass[root]
    } else {
        0.0
    };
    let accepted = if is_chord_tone {
        dominant_frames >= 3
            && dominant_frames * 4 >= bass_frames * 3
            && best_val >= 0.70 * nf
            && best_val >= 2.5 * second_val
            && root_val <= 0.15 * nf
    } else if is_b7_slash {
        dominant_frames >= 3
            && dominant_frames * 5 >= bass_frames * 4
            && best_val >= 0.78 * nf
            && best_val >= 3.0 * second_val
            && root_val <= 0.12 * nf
    } else {
        bass_frames >= 4
            && dominant_frames * 5 >= bass_frames * 4
            && best_val >= 0.85 * nf
            && best_val >= 3.5 * second_val
            && root_val <= 0.10 * nf
    };
    let annotated = if accepted {
        Chord {
            bass: Some(PitchClass::new(best_pc as i32)),
            ..plain
        }
    } else {
        plain
    };
    labels.resize(labels.len() + frames.len(), annotated);
}

/// Tüm PCM bellekteyse tek çağrı.
pub fn analyze(mono: &[f32], sample_rate: u32) -> Analysis {
    let mut a = ChordAnalyzer::new(sample_rate);
    for chunk in mono.chunks(16_384) {
        a.push(chunk);
    }
    a.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_with_bass(pc: Option<usize>, strength: f32) -> Frame {
        let mut f = Frame {
            silent: false,
            ..Frame::SILENT
        };
        if let Some(p) = pc {
            f.bass[p] = strength;
        }
        f
    }

    #[test]
    fn invalid_sample_rates_return_empty_without_upsampling() {
        for rate in [0u32, 1, 500, u32::MAX] {
            let mut analyzer = ChordAnalyzer::new(rate);
            analyzer.push(&[0.5; 4096]);
            assert_eq!(analyzer.processed_ms(), 0);
            let analysis = analyzer.finish();
            assert!(analysis.segments.is_empty());
            assert_eq!(analysis.duration_ms, 0);
        }
    }

    #[test]
    fn nan_and_inf_pcm_do_not_panic_or_poison() {
        let bad: Vec<f32> = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30]
            .into_iter()
            .cycle()
            .take(44_100)
            .collect();
        let analysis = analyze(&bad, 44_100);
        assert_eq!(analysis.duration_ms, 1000);
        assert!(!analysis.segments.is_empty());
    }

    #[test]
    fn out_of_chord_slash_bass_is_detected_when_stable() {
        let cases = [
            (Chord::new(PitchClass::new(2), Quality::Maj), 0, "D/C"),
            (Chord::new(PitchClass::new(9), Quality::Min), 7, "Am/G"),
            (Chord::new(PitchClass::new(0), Quality::Maj), 10, "C/A#"),
            (Chord::new(PitchClass::new(5), Quality::Maj), 7, "F/G"),
        ];
        for (chord, bass_pc, want) in cases {
            let frames: Vec<Frame> = (0..4)
                .map(|_| frame_with_bass(Some(bass_pc), 0.95))
                .collect();
            let mut labels = Vec::new();
            label_bass_run(chord, &frames, &mut labels);
            assert_eq!(labels.len(), 4);
            assert!(
                labels.iter().all(|c| c.name() == want),
                "{want}: {labels:?}"
            );
        }

        // Single-frame out-of-chord bass with no other bass frames must not trigger slash.
        let single_bleed = vec![
            frame_with_bass(None, 0.0),
            frame_with_bass(Some(7), 0.95),
            frame_with_bass(None, 0.0),
            frame_with_bass(None, 0.0),
        ];
        let mut labels = Vec::new();
        label_bass_run(
            Chord::new(PitchClass::new(5), Quality::Maj),
            &single_bleed,
            &mut labels,
        );
        assert!(labels.iter().all(|c| c.name() == "F"));
    }

    #[test]
    fn whole_fallback_counts_only_frames_with_bass() {
        // 60% bass frames (E in C major), 40% bassless rest frames -> still C/E.
        let frames = vec![
            frame_with_bass(Some(4), 0.9),
            frame_with_bass(None, 0.0),
            frame_with_bass(Some(4), 0.9),
            frame_with_bass(None, 0.0),
            frame_with_bass(Some(4), 0.9),
        ];
        let mut labels = Vec::new();
        label_bass_run(
            Chord::new(PitchClass::new(0), Quality::Maj),
            &frames,
            &mut labels,
        );
        assert!(labels.iter().all(|c| c.name() == "C/E"), "{labels:?}");
    }

    #[test]
    fn unstable_or_non_common_slash_is_dropped() {
        let c_maj = Chord::new(PitchClass::new(0), Quality::Maj);
        // Alternating root/fifth bass should stay plain C.
        let alternating = vec![
            frame_with_bass(Some(7), 0.9),
            frame_with_bass(Some(0), 0.9),
            frame_with_bass(Some(7), 0.9),
            frame_with_bass(Some(0), 0.9),
            frame_with_bass(Some(7), 0.9),
        ];
        let mut labels = Vec::new();
        label_bass_run(c_maj, &alternating, &mut labels);
        assert!(labels.iter().all(|c| c.name() == "C"), "{labels:?}");

        // Non-chord / non-common interval (C# = semitone above C) is dropped even if strong.
        let weird: Vec<Frame> = (0..5)
            .map(|_| frame_with_bass(Some(1), 0.95))
            .collect();
        labels.clear();
        label_bass_run(c_maj, &weird, &mut labels);
        assert!(labels.iter().all(|c| c.name() == "C"), "{labels:?}");

        // Root competing in bass alongside 5th drops the slash.
        let mut mixed = Vec::new();
        for _ in 0..5 {
            let mut f = frame_with_bass(Some(7), 0.72);
            f.bass[0] = 0.28;
            mixed.push(f);
        }
        labels.clear();
        label_bass_run(c_maj, &mixed, &mut labels);
        assert!(labels.iter().all(|c| c.name() == "C"), "{labels:?}");
    }
}
