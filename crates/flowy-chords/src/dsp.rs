//! Sinyal işleme: akışlı yeniden örnekleme ve STFT'den pitch-class profili.

use std::f32::consts::PI;
use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

/// Analiz örnekleme hızı.
pub const ANALYSIS_RATE: u32 = 11_025;
pub const FFT_SIZE: usize = 4096;
pub const HOP: usize = 2048;

const PHASES: usize = 128;
/// Süzgecin yarı genişliği (çıkış örneği cinsinden).
const HALF_WIDTH: usize = 8;

/// Pencereli sinc süzgeçle akışlı indirme (parça parça beslenir, bellek sınırlı).
pub struct Resampler {
    /// Girdi örneği / çıktı örneği.
    ratio: f64,
    half: usize,
    taps: usize,
    table: Vec<f32>,
    buf: Vec<f32>,
    /// Sıradaki çıktının `buf` içindeki konumu (girdi örneği biriminde).
    pos: f64,
}

impl Resampler {
    pub fn new(input_rate: u32) -> Resampler {
        let ratio = f64::from(input_rate.max(1)) / f64::from(ANALYSIS_RATE);
        let half = (HALF_WIDTH as f64 * ratio.max(1.0)).ceil() as usize;
        let taps = 2 * half;
        // Kesim: çıktının Nyquist'inin biraz altı (girdi örneği biriminde).
        let fc = (0.45 / ratio.max(1.0)) as f32;
        let mut table = vec![0.0f32; PHASES * taps];
        for p in 0..PHASES {
            let frac = p as f32 / PHASES as f32;
            let row = &mut table[p * taps..(p + 1) * taps];
            let mut sum = 0.0;
            for (t, w) in row.iter_mut().enumerate() {
                // Girdi indisi c + j, j = -half+1 ..= half; çekirdek konumu j - frac.
                let x = (t as f32 - half as f32 + 1.0) - frac;
                let s = if x.abs() < 1e-6 {
                    2.0 * fc
                } else {
                    (2.0 * PI * fc * x).sin() / (PI * x)
                };
                let u = x / half as f32;
                let win = if u.abs() >= 1.0 {
                    0.0
                } else {
                    0.42 + 0.5 * (PI * u).cos() + 0.08 * (2.0 * PI * u).cos()
                };
                *w = s * win;
                sum += *w;
            }
            if sum.abs() > 1e-9 {
                for w in row.iter_mut() {
                    *w /= sum;
                }
            }
        }
        Resampler {
            ratio,
            half,
            taps,
            table,
            buf: Vec::new(),
            pos: 0.0,
        }
    }

    /// `input`u ekler; hazır çıktı örneklerini `out`a yazar.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend_from_slice(input);
        loop {
            let c = self.pos.floor() as usize;
            // c + half dahil olmak üzere girdi gerekir; başta `half - 1` örnek geriye bakılır.
            if c + self.half >= self.buf.len() {
                break;
            }
            let frac = self.pos - c as f64;
            let phase = ((frac * PHASES as f64) as usize).min(PHASES - 1);
            let row = &self.table[phase * self.taps..(phase + 1) * self.taps];
            let mut acc = 0.0f32;
            for (t, w) in row.iter().enumerate() {
                // İndis c - half + 1 + t; başlangıçtan önceki örnekler sıfır sayılır.
                let idx = (c + t) as isize - self.half as isize + 1;
                if idx >= 0 {
                    acc += w * self.buf[idx as usize];
                }
            }
            out.push(acc);
            self.pos += self.ratio;
        }
        // Artık gerekmeyen girdiyi at.
        let keep_from = (self.pos.floor() as usize).saturating_sub(self.half);
        if keep_from > 0 && keep_from <= self.buf.len() {
            self.buf.drain(..keep_from);
            self.pos -= keep_from as f64;
        }
    }
}

/// Aynı pencerenin armoni ve düşük frekans profilleri.
pub struct Frame {
    pub chroma: [f32; 12],
    pub bass: [f32; 12],
    pub silent: bool,
}

impl Frame {
    pub const SILENT: Self = Self {
        chroma: [0.0; 12],
        bass: [0.0; 12],
        silent: true,
    };
}

#[derive(Clone, Copy)]
struct Peak {
    /// Kesirli MIDI notası. Oktav ve akort bilgisi katlamaya kadar korunur.
    pitch: f32,
    amp: f32,
    fundamental: f32,
}

pub struct Spectrum(Box<[Peak]>);

impl Spectrum {
    pub fn frame(&self, tuning: f32) -> Frame {
        let strongest = self.0.iter().map(|p| p.fundamental).fold(0.0, f32::max);
        let lowest = self
            .0
            .iter()
            .find(|p| p.pitch < 58.0 && p.fundamental >= 0.13 * strongest);
        self.fold(tuning, lowest.map(|p| p.pitch))
    }

    fn fold(&self, tuning: f32, low_pitch: Option<f32>) -> Frame {
        let mut frame = Frame::SILENT;
        for peak in self.0.iter() {
            let tuned = peak.pitch - tuning;
            let nearest = tuned.round();
            let pc = (nearest as i32).rem_euclid(12) as usize;
            // Yumuşak genlik sıkıştırması ve perde sınıfı başına baskın kanıt.
            // Bas güçlendiricileri ve aynı notanın oktavları kromayı tek başına belirlemesin.
            let low = if peak.pitch < 45.0 { 0.78 } else { 1.0 };
            let high = if peak.pitch > 83.0 { 0.80 } else { 1.0 };
            let amp = peak.fundamental;
            let weight = amp / (1.0 + 4.0 * amp) * low * high;
            let distance = (tuned - nearest).abs();
            frame.chroma[pc] = frame.chroma[pc].max(weight * (1.0 - distance));
            if let Some(lowest) = low_pitch {
                let relative = peak.pitch - lowest;
                if (0.0..12.0).contains(&relative) && peak.pitch < 58.0 {
                    let bass_weight = amp / (1.0 + relative * 0.42);
                    frame.bass[pc] = frame.bass[pc].max(bass_weight);
                }
            }
        }
        let norm = frame.chroma.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 1e-6 {
            for v in &mut frame.chroma {
                *v /= norm;
            }
            frame.silent = false;
        }
        let bass_sum = frame.bass.iter().sum::<f32>();
        if bass_sum > 1e-6 {
            for v in &mut frame.bass {
                *v /= bass_sum;
            }
        }
        frame
    }
}

/// Şarkı genelinde dairesel ortalama. +49 ve −49 sent aynı sınıra yakındır.
#[derive(Default)]
pub struct Tuning {
    x: f32,
    y: f32,
    weight: f32,
}

impl Tuning {
    fn add(&mut self, pitch: f32, weight: f32) {
        let (sin, cos) = ((pitch - pitch.round()) * std::f32::consts::TAU).sin_cos();
        self.x += weight * cos;
        self.y += weight * sin;
        self.weight += weight;
    }

    pub fn offset(&self) -> f32 {
        if self.x.hypot(self.y) > 0.28 * self.weight {
            self.y.atan2(self.x) / std::f32::consts::TAU
        } else {
            0.0
        }
    }
}

/// Atak ve bırakış adayları. 10 ms enerji blokları genlik zarfını izler.
#[derive(Default)]
pub struct Onsets {
    pub samples: Vec<u64>,
    history: [f32; 4],
    levels: [f32; 4],
    sum: f32,
    level_sum: f32,
    previous: f32,
    samples_read: u64,
    in_block: usize,
    block: usize,
}

impl Onsets {
    pub fn push(&mut self, samples: &[f32]) {
        const BLOCK: usize = ANALYSIS_RATE as usize / 100;
        const REFRACTORY: u64 = ANALYSIS_RATE as u64 * 55 / 1000;
        for &x in samples {
            // Birinci fark düşük bas döngülerini bastırır, geniş bantlı atağı öne çıkarır.
            let diff = x - self.previous;
            self.previous = x;
            self.sum += diff * diff;
            self.level_sum += x * x;
            self.in_block += 1;
            if self.in_block != BLOCK {
                continue;
            }
            self.samples_read += BLOCK as u64;
            let power = self.sum / BLOCK as f32;
            self.history[self.block] = power;
            self.levels[self.block] = self.level_sum / BLOCK as f32;
            let before =
                (self.history[(self.block + 1) % 4] + self.history[(self.block + 2) % 4]) * 0.5;
            let after = (power + self.history[(self.block + 3) % 4]) * 0.5;
            let level_before =
                (self.levels[(self.block + 1) % 4] + self.levels[(self.block + 2) % 4]) * 0.5;
            let level_after = (self.levels[self.block] + self.levels[(self.block + 3) % 4]) * 0.5;
            let at = self.samples_read.saturating_sub(2 * BLOCK as u64);
            let rise = after > 2.0 * before && after - before > 0.00006
                || level_after > 2.05 * level_before && level_after - level_before > 0.001;
            let release = level_after < 0.25 * level_before
                && level_before > 0.00006
                && level_after < 0.00006;
            if self.samples_read >= 4 * BLOCK as u64
                && (rise || release)
                && self
                    .samples
                    .last()
                    .is_none_or(|&last| at - last >= REFRACTORY)
            {
                self.samples.push(at);
            }
            self.block = (self.block + 1) % 4;
            self.in_block = 0;
            self.sum = 0.0;
            self.level_sum = 0.0;
        }
    }
}

/// STFT ile log-frekans tepeleri. Akort düzeltmesi şarkı bittikten sonra uygulanır.
pub struct Stft {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    spec: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    power: Vec<f32>,
    peaks: Vec<Peak>,
    min_bin: usize,
    max_bin: usize,
}

const HZ_PER_BIN: f32 = ANALYSIS_RATE as f32 / FFT_SIZE as f32;
const SILENCE_RMS: f32 = 1e-3;
const MAX_PEAKS: usize = 64;

/// Üst armoniğin genliğini açıklayabilen alt tepenin yaklaşık rezonans payı.
const HARMONICS: [(f32, f32); 5] = [
    (12.0, 0.78),
    (19.02, 0.48),
    (24.0, 0.31),
    (27.86, 0.22),
    (31.02, 0.15),
];

impl Stft {
    pub fn new() -> Stft {
        let fft = FftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
        let window = (0..FFT_SIZE)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / FFT_SIZE as f32).cos())
            .collect();
        let scratch = vec![Complex::new(0.0, 0.0); fft.get_inplace_scratch_len()];
        let min_bin = (36.0 / HZ_PER_BIN).floor() as usize;
        let max_bin = (2350.0 / HZ_PER_BIN).floor() as usize;
        Stft {
            fft,
            window,
            spec: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            scratch,
            power: vec![0.0; max_bin + 2],
            peaks: Vec::new(),
            min_bin,
            max_bin,
        }
    }

    pub fn spectrum(&mut self, samples: &[f32], tuning: &mut Tuning) -> Spectrum {
        debug_assert_eq!(samples.len(), FFT_SIZE);
        let center = (FFT_SIZE - HOP) / 2;
        let energy: f32 = samples[center..center + HOP].iter().map(|x| x * x).sum();
        if energy < SILENCE_RMS.powi(2) * HOP as f32 {
            return Spectrum(Box::new([]));
        }
        for ((c, &x), &w) in self.spec.iter_mut().zip(samples).zip(&self.window) {
            *c = Complex::new(x * w, 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.spec, &mut self.scratch);
        for (p, c) in self.power.iter_mut().zip(&self.spec) {
            *p = c.norm_sqr();
        }
        let peak = self.power[self.min_bin..=self.max_bin]
            .iter()
            .copied()
            .fold(0.0, f32::max);
        let floor = (peak * 0.025f32.powi(2)).max(0.01);
        self.peaks.clear();
        for k in self.min_bin..=self.max_bin {
            let (a, l, r) = (self.power[k], self.power[k - 1], self.power[k + 1]);
            if a < floor || a <= l || a < r {
                continue;
            }
            let (ll, lc, lr) = ((l + 1e-9).ln(), a.ln(), (r + 1e-9).ln());
            let denom = ll - 2.0 * lc + lr;
            let delta = if denom < -1e-9 {
                (0.5 * (ll - lr) / denom).clamp(-0.5, 0.5)
            } else {
                0.0
            };
            let pitch = 69.0 + 12.0 * ((k as f32 + delta) * (HZ_PER_BIN / 440.0)).log2();
            let amp = a.sqrt() * (4.0 / FFT_SIZE as f32) * (-0.125 * (ll - lr) * delta).exp();
            self.peaks.push(Peak {
                pitch,
                amp,
                fundamental: amp,
            });
        }
        if self.peaks.len() > MAX_PEAKS {
            self.peaks
                .select_nth_unstable_by(MAX_PEAKS, |a, b| b.amp.total_cmp(&a.amp));
            self.peaks.truncate(MAX_PEAKS);
            self.peaks
                .sort_unstable_by(|a, b| a.pitch.total_cmp(&b.pitch));
        }
        for i in 0..self.peaks.len() {
            let p = self.peaks[i];
            let mut explained = 0.0f32;
            for (interval, ratio) in HARMONICS {
                let sub = p.pitch - interval - 0.35;
                let below = &self.peaks[..i];
                let j = below.partition_point(|p| p.pitch < sub);
                for parent in &below[j..] {
                    if parent.pitch >= sub + 0.7 {
                        break;
                    }
                    explained = explained.max(parent.amp * ratio);
                }
            }
            let fundamental = (p.amp - explained).max(0.045 * p.amp);
            self.peaks[i].fundamental = fundamental;
            if (48.0..=83.0).contains(&p.pitch) {
                tuning.add(p.pitch, fundamental.min(0.20));
            }
        }
        Spectrum(self.peaks.as_slice().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, hz: f32, secs: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize)
            .map(|i| 0.5 * (2.0 * PI * hz * i as f32 / rate as f32).sin())
            .collect()
    }

    #[test]
    fn resampler_output_length_and_tone() {
        for rate in [44_100u32, 48_000, 22_050, 8_000] {
            let mut rs = Resampler::new(rate);
            let x = sine(rate, 440.0, 2.0);
            let mut out = Vec::new();
            for chunk in x.chunks(1000) {
                rs.push(chunk, &mut out);
            }
            let want = (2.0 * ANALYSIS_RATE as f32) as usize;
            assert!(
                out.len().abs_diff(want) < 40,
                "{rate}: {} vs {want}",
                out.len()
            );
            // Genlik korunur (kenarlar hariç).
            let mid = &out[2000..out.len() - 2000];
            let peak = mid.iter().fold(0.0f32, |a, &b| a.max(b.abs()));
            assert!((peak - 0.5).abs() < 0.05, "{rate}: peak {peak}");
        }
    }

    #[test]
    fn chunking_does_not_change_output() {
        let x = sine(44_100, 330.0, 1.0);
        let mut whole = Vec::new();
        Resampler::new(44_100).push(&x, &mut whole);
        let mut rs = Resampler::new(44_100);
        let mut parts = Vec::new();
        for c in x.chunks(777) {
            rs.push(c, &mut parts);
        }
        assert_eq!(whole.len(), parts.len());
        for (a, b) in whole.iter().zip(&parts) {
            assert!((a - b).abs() < 1e-5);
        }
    }

    #[test]
    fn chroma_of_a440_is_pitch_class_a() {
        let x = sine(ANALYSIS_RATE, 440.0, 1.0);
        let mut st = Stft::new();
        let mut tuning = Tuning::default();
        let spectrum = st.spectrum(&x[..FFT_SIZE], &mut tuning);
        let f = spectrum.frame(tuning.offset());
        assert!(!f.silent);
        let best = (0..12)
            .max_by(|&a, &b| f.chroma[a].total_cmp(&f.chroma[b]))
            .unwrap();
        assert_eq!(best, 9);
        assert!(f.chroma[9] > 0.9);
    }

    #[test]
    fn global_tuning_recovers_detuned_fundamentals() {
        for shift in [-0.30f32, 0.30] {
            let mut tuning = Tuning::default();
            let mut stft = Stft::new();
            for midi in [53.0, 57.0, 60.0, 64.0, 69.0, 72.0] {
                let hz = 440.0 * 2.0f32.powf((midi - 69.0 + shift) / 12.0);
                let x = sine(ANALYSIS_RATE, hz, 0.5);
                stft.spectrum(&x[..FFT_SIZE], &mut tuning);
            }
            assert!(
                (tuning.offset() - shift).abs() < 0.035,
                "{}",
                tuning.offset()
            );
        }
    }

    #[test]
    fn silence_is_flagged() {
        let mut st = Stft::new();
        assert!(
            st.spectrum(&vec![0.0; FFT_SIZE], &mut Tuning::default())
                .frame(0.0)
                .silent
        );
    }
}
