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
        let onset_strengths: Vec<f32> = (0..frame_count)
            .map(|i| {
                if i == 0 {
                    0.0
                } else {
                    onset_strength_at(boundary_sample(i), &self.onsets.events)
                }
            })
            .collect();
        // Kick geçici süzgeci: 10–15 ms atak/tırmık gecikmesi yüzünden karenin kendi atağı sonraki kareye kaymasın.
        let kick_onsets: Vec<f32> = (0..frame_count)
            .map(|i| {
                if i == 0 {
                    0.0
                } else {
                    onset_strength_at(
                        boundary_sample(i).saturating_add(HOP as u64 / 8),
                        &self.onsets.events,
                    )
                }
            })
            .collect();
        let events = std::mem::take(&mut self.onsets.events);
        let bass_events = std::mem::take(&mut self.onsets.bass_events);
        let releases = std::mem::take(&mut self.onsets.releases);
        let spectra = std::mem::take(&mut self.spectra);
        let frames: Vec<_> = (0..spectra.len())
            .map(|i| {
                let prev = i.checked_sub(1).and_then(|j| spectra.get(j));
                let next = spectra.get(i + 1);
                let cur_kick = kick_onsets.get(i).copied().unwrap_or(0.0);
                let next_kick = kick_onsets.get(i + 1).copied().unwrap_or(0.0);
                let is_onset = cur_kick >= KICK_ONSET_MIN && cur_kick >= next_kick * 0.65;
                let next_is_onset = next_kick >= KICK_ONSET_MIN && !is_onset;
                spectra[i].frame_with_context(tuning, prev, next, is_onset, next_is_onset)
            })
            .collect();
        drop(spectra);
        drop(kick_onsets);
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
        let segments = segments_with_events(
            &path,
            &frames,
            &events,
            &bass_events,
            &releases,
            &onset_strengths,
            duration_ms,
        );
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

fn anchor_near(
    target: u64,
    onsets: &[(u64, f32)],
    min_near_strength: f32,
    min_far_strength: f32,
    strength_scale: f32,
) -> Option<u64> {
    let lo = target.saturating_sub((HOP as u64 * 4) / 5);
    let hi = target.saturating_add((HOP as u64 * 9) / 10);
    let start = onsets.partition_point(|&(s, _)| s < lo);
    let mut best: Option<(u64, f32)> = None;
    for &(s, strength) in &onsets[start..] {
        if s > hi {
            break;
        }
        if !strength.is_finite() || strength < min_near_strength {
            continue;
        }
        let dist_frac = s.abs_diff(target) as f32 / HOP as f32;
        if dist_frac > 0.55 && strength < min_far_strength {
            continue;
        }
        let bonus = 0.22 * (strength * strength_scale).clamp(0.0, 2.0);
        let cost = dist_frac - bonus;
        if best.is_none_or(|(_, best_cost)| cost < best_cost) {
            best = Some((s, cost));
        }
    }
    best.map(|(s, _)| s)
}

fn vec12_dist(a: &[f32; 12], b: &[f32; 12]) -> f32 {
    let mut sum = 0.0f32;
    for (&x, &y) in a.iter().zip(b) {
        if x.is_finite() && y.is_finite() {
            let d = x - y;
            sum += d * d;
        }
    }
    sum.sqrt()
}

fn frame_change(a: &Frame, b: &Frame, bass_only: bool) -> f32 {
    if bass_only {
        vec12_dist(&a.bass, &b.bass)
    } else {
        vec12_dist(&a.chroma, &b.chroma)
    }
}

/// Geçiş karesindeki kroma/bas değişim ağırlık merkezine göre sınır hedefini inceltir.
/// Hann penceresi ön-yankısı (erken geçiş) veya gecikmeli geçişlerde atak penceresini doğru konuma çeker.
fn refined_boundary(next: usize, labels: &[Chord], frames: &[Frame], bass_only: bool) -> u64 {
    let midpoint = boundary_sample(next);
    if next == 0 || next >= labels.len() || frames.len() != labels.len() {
        return midpoint;
    }
    let prev_chord = labels[next - 1];
    let next_chord = labels[next];
    let has_prev = next >= 2 && labels[next - 2] == prev_chord;
    let has_next = next + 1 < labels.len() && labels[next + 1] == next_chord;
    if !has_prev || !has_next {
        return midpoint;
    }
    let d_prev = frame_change(&frames[next - 2], &frames[next - 1], bass_only);
    let d_curr = frame_change(&frames[next - 1], &frames[next], bass_only);
    let d_next = frame_change(&frames[next], &frames[next + 1], bass_only);
    let total = d_prev + d_curr + d_next;
    if !total.is_finite() || total < 0.15 {
        return midpoint;
    }
    let shift_frac = ((d_next - d_prev) / total).clamp(-0.65, 0.65);
    let shift_samples = (shift_frac * HOP as f32).round() as i64;
    if shift_samples >= 0 {
        midpoint.saturating_add(shift_samples as u64)
    } else {
        midpoint.saturating_sub(shift_samples.unsigned_abs())
    }
}

fn anchor_release_near(midpoint: u64, releases: &[u64]) -> Option<u64> {
    let lo = midpoint.saturating_sub((HOP as u64 * 3) / 4);
    let hi = midpoint.saturating_add((HOP as u64 * 3) / 4);
    let start = releases.partition_point(|&s| s < lo);
    releases[start..]
        .iter()
        .copied()
        .take_while(|&s| s <= hi)
        .min_by_key(|&s| s.abs_diff(midpoint))
}

fn samples_to_ms(samples: u64) -> u64 {
    let rate = u128::from(ANALYSIS_RATE);
    ((u128::from(samples) * 1000 + rate / 2) / rate) as u64
}

const STRONG_ONSET: f32 = 0.65;
const KICK_ONSET_MIN: f32 = 0.35;
const MIN_BASS_FRAME_ENERGY: f32 = 0.25;
const BASS_SWITCH_PENALTY: f32 = 1.05;
const BASS_ROOT_BONUS: f32 = 0.04;

#[cfg(test)]
fn segments(
    path: &[u8],
    frames: &[Frame],
    anchors: &[Option<u64>],
    releases: &[u64],
    onset_strengths: &[f32],
    duration_ms: u64,
) -> Vec<ChordSegment> {
    let mut events: Vec<(u64, f32)> = anchors
        .iter()
        .filter_map(|&a| a.map(|s| (s, 1.0)))
        .collect();
    events.sort_by_key(|&(s, _)| s);
    segments_with_events(
        path,
        frames,
        &events,
        &[],
        releases,
        onset_strengths,
        duration_ms,
    )
}

fn segments_with_events(
    path: &[u8],
    frames: &[Frame],
    events: &[(u64, f32)],
    bass_events: &[(u64, f32)],
    releases: &[u64],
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
            if labels[next].is_none() {
                anchor_release_near(midpoint, releases)
                    .map(samples_to_ms)
                    .filter(|&ms| ms > start_ms)
                    .unwrap_or_else(|| samples_to_ms(midpoint))
                    .clamp(start_ms, duration_ms)
            } else {
                let prev_chord = labels[next - 1];
                let next_chord = labels[next];
                let bass_only = !prev_chord.is_none()
                    && prev_chord.root == next_chord.root
                    && prev_chord.quality == next_chord.quality;
                let target = refined_boundary(next, &labels, frames, bass_only);
                let anchor = if bass_only {
                    anchor_near(target, bass_events, 0.45, 0.75, 0.5)
                        .or_else(|| anchor_near(target, events, 0.45, 0.70, 1.0))
                } else {
                    anchor_near(target, events, 0.25, 0.45, 1.0)
                };
                anchor
                    .map(samples_to_ms)
                    .filter(|&ms| ms > start_ms)
                    .or_else(|| Some(samples_to_ms(target)).filter(|&ms| ms > start_ms))
                    .unwrap_or_else(|| samples_to_ms(midpoint))
                    .clamp(start_ms, duration_ms)
            }
        };
        if end_ms > start_ms {
            let chord = run[0];
            let strong_start = run_start > 0
                && onset_strengths.get(run_start).copied().unwrap_or(0.0) >= STRONG_ONSET;
            // Kısa (1-2 karelik), aynı akora dönen sapmalar süzülür; kararlı bas bölünmeleri korunur.
            let n = out.len();
            if n >= 2 && out[n - 2].chord == chord {
                let bass_only_split = out[n - 1].chord.root == chord.root
                    && out[n - 1].chord.quality == chord.quality;
                let limit_ms = if out_strong[n - 1] { 240 } else { 420 };
                if !bass_only_split && out[n - 1].end_ms - out[n - 1].start_ms < limit_ms {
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

fn frame_bass_total(frame: &Frame) -> f32 {
    frame
        .bass
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .sum()
}

fn bass_emissions(frame: &Frame, root: usize) -> [f32; 12] {
    let total = frame_bass_total(frame);
    let mut scores = [0.0f32; 12];
    if total < MIN_BASS_FRAME_ENERGY {
        return scores;
    }
    let inv = 1.0 / total;
    for (pc, score) in scores.iter_mut().enumerate() {
        let v = frame.bass[pc];
        if v.is_finite() && v > 0.0 {
            *score = v * inv;
        }
    }
    scores[root] += BASS_ROOT_BONUS;
    scores
}

fn segment_bass(frames: &[Frame], root: usize) -> Vec<u8> {
    let n = frames.len();
    if n == 0 {
        return Vec::new();
    }
    let mut back = vec![[0u8; 12]; n];
    let mut delta = bass_emissions(&frames[0], root);
    for (t, frame) in frames.iter().enumerate().skip(1) {
        let emit = bass_emissions(frame, root);
        let (best, best_score) = delta
            .iter()
            .copied()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .expect("12 bas durumu");
        let switch_score = best_score - BASS_SWITCH_PENALTY;
        let mut next = [0.0f32; 12];
        for s in 0..12 {
            let (source, score) = if delta[s] >= switch_score {
                (s, delta[s])
            } else {
                (best, switch_score)
            };
            back[t][s] = source as u8;
            next[s] = score - best_score + emit[s];
        }
        delta = next;
    }
    let mut state = delta
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map_or(root, |(s, _)| s);
    let mut path = vec![0u8; n];
    for t in (0..n).rev() {
        path[t] = state as u8;
        state = usize::from(back[t][state]);
    }
    path
}

fn evaluate_bass_subrun(plain: Chord, cand_pc: usize, frames: &[Frame]) -> Chord {
    let root = plain.root.index();
    if frames.len() < 3 || cand_pc == root {
        return plain;
    }
    let rel = (cand_pc + 12 - root) % 12;
    let is_chord_tone = plain.quality.intervals().contains(&rel);
    let is_b7_slash = rel == 10;
    let is_maj7_slash = rel == 11 && matches!(plain.quality, Quality::Maj | Quality::Min);
    let is_iv_over_v = rel == 2 && matches!(plain.quality, Quality::Maj | Quality::Min);
    let is_pedal_slash = rel == 5 && matches!(plain.quality, Quality::Maj | Quality::Min);
    if !is_chord_tone && !is_b7_slash && !is_maj7_slash && !is_iv_over_v && !is_pedal_slash {
        return plain;
    }
    let mut bass = [0.0f32; 12];
    let mut total_energy = 0.0f32;
    let mut bass_frames = 0usize;
    let mut winner_frames = 0usize;
    for frame in frames {
        let frame_total = frame_bass_total(frame);
        if frame_total < MIN_BASS_FRAME_ENERGY {
            continue;
        }
        bass_frames += 1;
        total_energy += frame_total;
        let mut other_max = 0.0f32;
        for (pc, &raw) in frame.bass.iter().enumerate() {
            if raw.is_finite() && raw > 0.0 {
                bass[pc] += raw;
                if pc != cand_pc {
                    other_max = other_max.max(raw);
                }
            }
        }
        let cand_here = frame.bass[cand_pc];
        if cand_here.is_finite() && cand_here >= 1.25 * other_max && cand_here >= 0.38 * frame_total
        {
            winner_frames += 1;
        }
    }
    // Alt bölümün en az yarısında ve en az 3 karede (~420 ms) güvenilir bas bulunmalı.
    if bass_frames < 3 || bass_frames * 2 < frames.len() || total_energy <= 1e-6 {
        return plain;
    }
    let mean_conf = total_energy / bass_frames as f32;
    if mean_conf < 0.40 {
        return plain;
    }
    let mut best_pc = 0usize;
    let mut best_val = 0.0f32;
    let mut second_val = 0.0f32;
    for (pc, &v) in bass.iter().enumerate() {
        if v > best_val {
            second_val = best_val;
            best_val = v;
            best_pc = pc;
        } else if v > second_val {
            second_val = v;
        }
    }
    if best_pc != cand_pc || best_val <= 0.0 {
        return plain;
    }
    let best_share = best_val / total_energy;
    let root_share = bass[root] / total_energy;
    let accepted = if is_chord_tone {
        let (min_margin, max_root) = if rel == 7 {
            // 5'li (örn. C/G) düz akorlarda armonik/pozisyon kaynaklı yanlış slasha daha yatkındır.
            (2.0, 0.22)
        } else {
            (1.70, 0.24)
        };
        winner_frames * 3 >= bass_frames * 2
            && best_share >= 0.48
            && best_val >= min_margin * second_val
            && root_share <= max_root
    } else if is_pedal_slash {
        winner_frames * 4 >= bass_frames * 3
            && best_share >= 0.62
            && best_val >= 2.5 * second_val
            && root_share <= 0.20
    } else {
        // Akor dışı yaygın slash basları: b7 (D/C, Am/G), maj7 (C/B, G/F#), IV/V (F/G).
        winner_frames * 4 >= bass_frames * 3
            && best_share >= 0.52
            && best_val >= 2.0 * second_val
            && root_share <= 0.28
    };
    if accepted {
        Chord {
            bass: Some(PitchClass::new(best_pc as i32)),
            ..plain
        }
    } else {
        plain
    }
}

/// Segment boyunca bas kararlıysa ve açık farkla baskınsa slash ekler;
/// aynı armoni altında uzun süreli bas değişimlerini (örn. C -> C/E -> C) ayırır.
fn label_bass_run(chord: Chord, frames: &[Frame], labels: &mut Vec<Chord>) {
    let plain = Chord {
        bass: None,
        ..chord
    };
    if chord.is_none() || frames.len() < 3 {
        labels.resize(labels.len() + frames.len(), plain);
        return;
    }
    let root = chord.root.index();
    let bass_path = segment_bass(frames, root);
    let mut i = 0;
    for run in bass_path.chunk_by(|a, b| a == b) {
        let end = i + run.len();
        let cand_pc = usize::from(run[0]);
        let annotated = evaluate_bass_subrun(plain, cand_pc, &frames[i..end]);
        labels.resize(labels.len() + run.len(), annotated);
        i = end;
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
        let weird: Vec<Frame> = (0..5).map(|_| frame_with_bass(Some(1), 0.95)).collect();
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

    #[test]
    fn sustained_bass_change_splits_while_short_blip_stays_plain() {
        let c_maj = Chord::new(PitchClass::new(0), Quality::Maj);
        // Sustained C -> E -> C bass under C triad splits into C -> C/E -> C.
        let mut frames = Vec::new();
        for _ in 0..5 {
            frames.push(frame_with_bass(Some(0), 0.85));
        }
        for _ in 0..5 {
            let mut f = frame_with_bass(Some(4), 0.70);
            f.bass[0] = 0.12;
            frames.push(f);
        }
        for _ in 0..5 {
            frames.push(frame_with_bass(Some(0), 0.85));
        }
        let path = vec![0u8; frames.len()];
        let anchors = vec![None; frames.len()];
        let onsets = vec![0.0; frames.len()];
        let segs = segments(&path, &frames, &anchors, &[], &onsets, 2100);
        let names: Vec<String> = segs.iter().map(|s| s.chord.name()).collect();
        assert_eq!(names, vec!["C", "C/E", "C"]);

        // 2-frame walking-bass blip under C triad must stay plain C.
        let mut blip = Vec::new();
        for _ in 0..4 {
            blip.push(frame_with_bass(Some(0), 0.90));
        }
        for _ in 0..2 {
            blip.push(frame_with_bass(Some(4), 0.95));
        }
        for _ in 0..4 {
            blip.push(frame_with_bass(Some(0), 0.90));
        }
        let mut labels = Vec::new();
        label_bass_run(c_maj, &blip, &mut labels);
        assert!(labels.iter().all(|c| c.name() == "C"), "{labels:?}");
    }

    #[test]
    fn realistic_voicing_slash_chords_with_upper_bleed_are_accepted() {
        // D/C with C3 bass and D3 root 2 semitones above (normalized share ~0.58 vs 0.23).
        let d_maj = Chord::new(PitchClass::new(2), Quality::Maj);
        let mut d_over_c = Vec::new();
        for _ in 0..4 {
            let mut f = frame_with_bass(Some(0), 0.48);
            f.bass[2] = 0.19;
            f.bass[6] = 0.09;
            f.bass[9] = 0.06;
            d_over_c.push(f);
        }
        let mut labels = Vec::new();
        label_bass_run(d_maj, &d_over_c, &mut labels);
        assert!(labels.iter().all(|c| c.name() == "D/C"), "{labels:?}");

        // C/B (maj7 descending bass) is accepted when stable.
        let c_maj = Chord::new(PitchClass::new(0), Quality::Maj);
        let c_over_b: Vec<Frame> = (0..4).map(|_| frame_with_bass(Some(11), 0.75)).collect();
        labels.clear();
        label_bass_run(c_maj, &c_over_b, &mut labels);
        assert!(labels.iter().all(|c| c.name() == "C/B"), "{labels:?}");
    }
}
