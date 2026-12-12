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

/// Bir kare: pitch-class profili (L2 normalize) ve sessizlik bayrağı.
pub struct Frame {
    pub chroma: [f32; 12],
    pub silent: bool,
}

/// STFT → chroma. Kare başına bellek ayırmaz.
pub struct Stft {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    spec: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    mag: Vec<f32>,
    min_bin: usize,
    max_bin: usize,
}

const MIN_HZ: f32 = 65.0;
const MAX_HZ: f32 = 2000.0;
/// Bunun altındaki RMS sessizlik sayılır (~ -60 dBFS).
const SILENCE_RMS: f32 = 1e-3;
const GAMMA: f32 = 100.0;

impl Stft {
    pub fn new() -> Stft {
        let fft = FftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
        let window = (0..FFT_SIZE)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / FFT_SIZE as f32).cos())
            .collect();
        let scratch = vec![Complex::new(0.0, 0.0); fft.get_inplace_scratch_len()];
        let hz = ANALYSIS_RATE as f32 / FFT_SIZE as f32;
        Stft {
            fft,
            window,
            spec: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            scratch,
            mag: vec![0.0; FFT_SIZE / 2 + 1],
            min_bin: (MIN_HZ / hz).ceil() as usize,
            max_bin: (MAX_HZ / hz).floor() as usize,
        }
    }

    /// `samples` tam `FFT_SIZE` uzunluğunda olmalıdır.
    pub fn frame(&mut self, samples: &[f32]) -> Frame {
        debug_assert_eq!(samples.len(), FFT_SIZE);
        let energy: f32 = samples.iter().map(|x| x * x).sum();
        let rms = (energy / FFT_SIZE as f32).sqrt();
        if rms < SILENCE_RMS {
            return Frame {
                chroma: [0.0; 12],
                silent: true,
            };
        }
        for (i, (&x, &w)) in samples.iter().zip(&self.window).enumerate() {
            self.spec[i] = Complex::new(x * w, 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.spec, &mut self.scratch);
        // Genlik: tam ölçekli sinüs ≈ 1 (Hann: tepe = A·N/4).
        let norm = 4.0 / FFT_SIZE as f32;
        for (m, c) in self.mag.iter_mut().zip(&self.spec) {
            *m = c.norm() * norm;
        }
        let peak = self.mag[self.min_bin..=self.max_bin]
            .iter()
            .fold(0.0f32, |a, &b| a.max(b));
        let floor = (peak * 0.02).max(1e-4);
        let hz = ANALYSIS_RATE as f32 / FFT_SIZE as f32;
        let mut chroma = [0.0f32; 12];
        for k in self.min_bin.max(1)..=self.max_bin {
            let (a, l, r) = (self.mag[k], self.mag[k - 1], self.mag[k + 1]);
            // Yerel tepe: gürültü eteklerini ve Hann yan loblarını saymaz.
            if a < floor || a <= l || a < r {
                continue;
            }
            // Parabolik ara değerleme (log genlikte) ile bin altı frekans.
            let (ll, lc, lr) = ((l + 1e-9).ln(), (a + 1e-9).ln(), (r + 1e-9).ln());
            let denom = ll - 2.0 * lc + lr;
            let delta = if denom.abs() > 1e-9 {
                (0.5 * (ll - lr) / denom).clamp(-0.5, 0.5)
            } else {
                0.0
            };
            let f = (k as f32 + delta) * hz;
            if !(MIN_HZ..=MAX_HZ).contains(&f) {
                continue;
            }
            let midi = 12.0 * (f / 440.0).log2() + 69.0;
            let lo = midi.floor();
            let w_hi = midi - lo;
            let w = (1.0 + GAMMA * a).ln();
            let pc = (lo as i32).rem_euclid(12) as usize;
            chroma[pc] += w * (1.0 - w_hi);
            chroma[(pc + 1) % 12] += w * w_hi;
        }
        let n = chroma.iter().map(|x| x * x).sum::<f32>().sqrt();
        if n < 1e-6 {
            return Frame {
                chroma: [0.0; 12],
                silent: true,
            };
        }
        for c in &mut chroma {
            *c /= n;
        }
        Frame {
            chroma,
            silent: false,
        }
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
        let f = st.frame(&x[..FFT_SIZE]);
        assert!(!f.silent);
        let best = (0..12)
            .max_by(|&a, &b| f.chroma[a].total_cmp(&f.chroma[b]))
            .unwrap();
        assert_eq!(best, 9);
        assert!(f.chroma[9] > 0.9);
    }

    #[test]
    fn silence_is_flagged() {
        let mut st = Stft::new();
        assert!(st.frame(&vec![0.0; FFT_SIZE]).silent);
    }
}
