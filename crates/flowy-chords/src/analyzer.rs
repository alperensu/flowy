//! Akışlı çözümleyici. PCM parça parça verilir, bellek ve iş kare sayısıyla sınırlıdır.

use crate::dsp::{
    ANALYSIS_RATE, FFT_SIZE, Frame, HOP, MAX_SAMPLE_RATE, MIN_SAMPLE_RATE, Onsets, Resampler,
    Spectrum, Stft, Tuning,
};
use crate::recognize::{detect_key, viterbi};
use crate::theory::{Analysis, Chord, ChordSegment, PitchClass};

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
            .map(|i| {
                let midpoint = (i as u64)
                    .saturating_mul(HOP as u64)
                    .saturating_sub(HOP as u64 / 2);
                onset_near(midpoint, &self.onsets.samples)
            })
            .collect();
        let nearby_onsets: Vec<_> = anchors
            .iter()
            .enumerate()
            .map(|(i, anchor)| {
                let midpoint = (i as u64)
                    .saturating_mul(HOP as u64)
                    .saturating_sub(HOP as u64 / 2);
                anchor.is_some_and(|s| s.abs_diff(midpoint) <= HOP as u64 / 2)
            })
            .collect();
        self.onsets.samples = Vec::new();
        let spectra = std::mem::take(&mut self.spectra);
        let frames: Vec<_> = (0..spectra.len())
            .map(|i| {
                let prev = i.checked_sub(1).and_then(|j| spectra.get(j));
                let next = spectra.get(i + 1);
                let is_onset = nearby_onsets.get(i).copied().unwrap_or(false);
                let next_is_onset = nearby_onsets.get(i + 1).copied().unwrap_or(false);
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
    let rate = u128::from(ANALYSIS_RATE);
    ((u128::from(samples) * 1000 + rate / 2) / rate) as u64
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
    let mut out: Vec<(ChordSegment, usize, usize)> = Vec::new();
    let mut start_ms = 0;
    let mut run_start = 0;
    for run in labels.chunk_by(|a, b| a == b) {
        let next = run_start + run.len();
        let end_ms = if next == labels.len() {
            duration_ms
        } else {
            let midpoint = (next as u64)
                .saturating_mul(HOP as u64)
                .saturating_sub(HOP as u64 / 2);
            anchors[next]
                .map(samples_to_ms)
                .filter(|&ms| ms > start_ms)
                .unwrap_or_else(|| samples_to_ms(midpoint))
                .clamp(start_ms, duration_ms)
        };
        if end_ms > start_ms {
            let chord = run[0];
            // Kısa, aynı akora dönen sapmalar süzülür; ancak orta akorun belirgin kanıtı varsa korunur.
            let n = out.len();
            if n >= 2 && out[n - 2].0.chord == chord {
                let (mid_seg, mid_from, mid_to) = out[n - 1];
                let mid_dur = mid_seg.end_ms - mid_seg.start_ms;
                let mid_frames = &frames[mid_from..mid_to];
                if mid_dur < 400
                    && !(mid_frames.len() >= 2
                        && has_strong_distinct_evidence(mid_seg.chord, chord, mid_frames))
                {
                    out.pop();
                }
            }
            if let Some(last) = out.last_mut().filter(|(s, _, _)| s.chord == chord) {
                last.0.end_ms = end_ms;
                last.2 = next;
            } else {
                out.push((
                    ChordSegment {
                        start_ms,
                        end_ms,
                        chord,
                    },
                    run_start,
                    next,
                ));
            }
        }
        start_ms = end_ms;
        run_start = next;
    }
    out.into_iter().map(|(s, _, _)| s).collect()
}

fn has_strong_distinct_evidence(mid: Chord, outer: Chord, mid_frames: &[Frame]) -> bool {
    if mid.is_none() || outer.is_none() {
        return false;
    }
    if mid.root == outer.root && mid.quality == outer.quality {
        return false;
    }
    let mid_intervals = mid.quality.intervals();
    let outer_intervals = outer.quality.intervals();
    if mid_intervals.is_empty() || outer_intervals.is_empty() {
        return false;
    }
    let mut mid_mask = 0u16;
    for &step in mid_intervals {
        mid_mask |= 1u16 << ((mid.root.index() + step) % 12);
    }
    let mut outer_mask = 0u16;
    for &step in outer_intervals {
        outer_mask |= 1u16 << ((outer.root.index() + step) % 12);
    }
    let distinct_mid_mask = mid_mask & !outer_mask;
    let distinct_outer_mask = outer_mask & !mid_mask;
    let distinct_mid_count = distinct_mid_mask.count_ones() as usize;
    if distinct_mid_count == 0 {
        return false;
    }
    let distinct_outer_count = distinct_outer_mask.count_ones() as usize;
    let mid_norm = 1.0 / (mid_intervals.len() as f32).sqrt();
    let outer_norm = 1.0 / (outer_intervals.len() as f32).sqrt();

    let mut valid_frames = 0usize;
    let mut score_mid_sum = 0.0f32;
    let mut score_outer_sum = 0.0f32;
    let mut distinct_mid_sum = 0.0f32;
    let mut distinct_outer_sum = 0.0f32;

    for frame in mid_frames {
        if frame.silent {
            continue;
        }
        valid_frames += 1;
        let mut m_sum = 0.0f32;
        let mut o_sum = 0.0f32;
        let mut dm_sum = 0.0f32;
        let mut do_sum = 0.0f32;
        for (pc, &raw) in frame.chroma.iter().enumerate() {
            let v = if raw.is_finite() && raw > 0.0 {
                raw
            } else {
                0.0
            };
            let bit = 1u16 << pc;
            if (mid_mask & bit) != 0 {
                m_sum += v;
            }
            if (outer_mask & bit) != 0 {
                o_sum += v;
            }
            if (distinct_mid_mask & bit) != 0 {
                dm_sum += v;
            }
            if (distinct_outer_mask & bit) != 0 {
                do_sum += v;
            }
        }
        score_mid_sum += m_sum * mid_norm;
        score_outer_sum += o_sum * outer_norm;
        distinct_mid_sum += dm_sum / distinct_mid_count as f32;
        if distinct_outer_count > 0 {
            distinct_outer_sum += do_sum / distinct_outer_count as f32;
        }
    }
    if valid_frames < 2 {
        return false;
    }
    let vf = valid_frames as f32;
    let score_mid = score_mid_sum / vf;
    let score_outer = score_outer_sum / vf;
    let distinct_mid = distinct_mid_sum / vf;
    let distinct_outer = distinct_outer_sum / vf;

    score_mid >= score_outer + 0.10
        && distinct_mid >= 0.30
        && (distinct_outer_count == 0 || distinct_mid >= distinct_outer + 0.12)
}

fn label_bass_run(chord: Chord, frames: &[Frame], labels: &mut Vec<Chord>) {
    if chord.is_none() {
        labels.resize(labels.len() + frames.len(), chord);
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
    let is_chord_tone = |pc: usize| {
        chord
            .quality
            .intervals()
            .iter()
            .any(|&step| (chord.root.index() + step) % 12 == pc)
    };
    let preferred = |profile: &[f32; 12], n: usize, allow_out_of_chord: bool| {
        if n == 0 {
            return None;
        }
        let nf = n as f32;
        let mut best_pc = 0usize;
        let mut best_val = 0.0f32;
        let mut second_val = 0.0f32;
        for (pc, &raw) in profile.iter().enumerate() {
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
        if best_val <= 0.0 {
            return None;
        }
        if is_chord_tone(best_pc) {
            if best_val >= 0.66 * nf || (best_val >= 0.50 * nf && best_val >= 2.0 * second_val) {
                return Some(best_pc);
            }
            return None;
        }
        if allow_out_of_chord
            && ((best_val >= 0.62 * nf && best_val >= 2.2 * second_val)
                || (best_val >= 0.55 * nf && best_val >= 2.5 * second_val))
        {
            return Some(best_pc);
        }
        None
    };
    let annotate = |pc: Option<usize>| Chord {
        bass: pc
            .filter(|&pc| pc != chord.root.index())
            .map(|pc| PitchClass::new(pc as i32)),
        ..chord
    };
    let whole = annotate(preferred(&bass, bass_frames, bass_frames >= 2));
    let from = labels.len();
    let mut current = None;
    let mut start = 0;
    for (i, pair) in frames.windows(2).enumerate() {
        let Some(pc) = preferred(&pair[0].bass, 1, true)
            .filter(|p| Some(*p) == preferred(&pair[1].bass, 1, true))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theory::Quality;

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
    fn same_chord_run_switches_to_out_of_chord_slash_bass() {
        let mut frames = Vec::new();
        for _ in 0..4 {
            frames.push(frame_with_bass(Some(9), 0.92));
        }
        // Slight reverb bleed on first frames of Am/G (G = 0.65, A = 0.25).
        for _ in 0..4 {
            let mut f = frame_with_bass(Some(7), 0.65);
            f.bass[9] = 0.25;
            frames.push(f);
        }
        let mut labels = Vec::new();
        label_bass_run(
            Chord::new(PitchClass::new(9), Quality::Min),
            &frames,
            &mut labels,
        );
        assert_eq!(labels.len(), 8);
        assert!(labels[..4].iter().all(|c| c.name() == "Am"), "{labels:?}");
        assert!(labels[4..].iter().all(|c| c.name() == "Am/G"), "{labels:?}");
    }

    #[test]
    fn aba_filter_keeps_strong_short_ornament_and_absorbs_single_frame_blip() {
        let make_chroma = |pcs: &[usize]| {
            let mut f = Frame {
                silent: false,
                ..Frame::SILENT
            };
            let v = 1.0 / (pcs.len() as f32).sqrt();
            for &pc in pcs {
                f.chroma[pc] = v;
            }
            f
        };
        let c_idx = Chord::new(PitchClass::new(0), Quality::Maj)
            .template_index()
            .unwrap() as u8;
        let csus4_idx = Chord::new(PitchClass::new(0), Quality::Sus4)
            .template_index()
            .unwrap() as u8;
        let dm_idx = Chord::new(PitchClass::new(2), Quality::Min)
            .template_index()
            .unwrap() as u8;

        // 2-frame Csus4 (< 400 ms) between C segments has strong distinct F vs E -> kept.
        let path = [c_idx, c_idx, csus4_idx, csus4_idx, c_idx, c_idx];
        let frames = [
            make_chroma(&[0, 4, 7]),
            make_chroma(&[0, 4, 7]),
            make_chroma(&[0, 5, 7]),
            make_chroma(&[0, 5, 7]),
            make_chroma(&[0, 4, 7]),
            make_chroma(&[0, 4, 7]),
        ];
        let anchors = [None; 6];
        let segs = segments(&path, &frames, &anchors, 1115);
        let names: Vec<_> = segs.iter().map(|s| s.chord.name()).collect();
        assert_eq!(names, ["C", "Csus4", "C"]);

        // 1-frame Dm blip (< 400 ms) between C segments -> absorbed.
        let path_blip = [c_idx, c_idx, dm_idx, c_idx, c_idx];
        let frames_blip = [
            make_chroma(&[0, 4, 7]),
            make_chroma(&[0, 4, 7]),
            make_chroma(&[2, 5, 9]),
            make_chroma(&[0, 4, 7]),
            make_chroma(&[0, 4, 7]),
        ];
        let anchors_blip = [None; 5];
        let segs_blip = segments(&path_blip, &frames_blip, &anchors_blip, 929);
        let names_blip: Vec<_> = segs_blip.iter().map(|s| s.chord.name()).collect();
        assert_eq!(names_blip, ["C"]);
    }
}
