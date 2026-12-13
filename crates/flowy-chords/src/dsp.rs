//! Sinyal işleme: akışlı yeniden örnekleme ve STFT'den pitch-class profili.

use std::f32::consts::PI;
use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

/// Analiz örnekleme hızı.
pub const ANALYSIS_RATE: u32 = 11_025;
pub const FFT_SIZE: usize = 4096;
/// 139.3 ms adım (%62.5 örtüşme): zamanlama çözünürlüğü ile çalışma süresi dengesi.
pub const HOP: usize = 1536;

pub(crate) const MIN_SAMPLE_RATE: u32 = 4_000;
pub(crate) const MAX_SAMPLE_RATE: u32 = 384_000;

const PHASES: usize = 128;
/// Süzgecin yarı genişliği (çıkış örneği cinsinden).
const HALF_WIDTH: usize = 8;
const MAX_HALF: usize = 512;
const MAX_SAMPLE_ABS: f32 = 1e4;
const MAX_ONSETS: usize = 100_000;
const MIN_FREQ_HZ: f32 = 65.0;
/// 65–87 Hz kick davulu geçici bileşenlerini bastırma tavanı (kesirli MIDI).
const KICK_CEIL_PITCH: f32 = 41.0;

/// Sonlu olmayan (`NaN`/`Inf`) veya aşırı büyük PCM örneklerini güvenli aralığa çeker.
#[inline]
fn sanitize_sample(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(-MAX_SAMPLE_ABS, MAX_SAMPLE_ABS)
    } else {
        0.0
    }
}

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
        let clamped_rate = input_rate.clamp(MIN_SAMPLE_RATE, MAX_SAMPLE_RATE);
        let ratio = f64::from(clamped_rate) / f64::from(ANALYSIS_RATE);
        let half = ((HALF_WIDTH as f64) * ratio.max(1.0))
            .ceil()
            .clamp(HALF_WIDTH as f64, MAX_HALF as f64) as usize;
        let taps = half.checked_mul(2).expect("resampler taps overflow");
        let table_len = PHASES.checked_mul(taps).expect("resampler table overflow");
        // Kesim: çıktının Nyquist'inin biraz altı (girdi örneği biriminde).
        let fc = (0.45 / ratio.max(1.0)) as f32;
        let mut table = vec![0.0f32; table_len];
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
            if sum.is_finite() && sum.abs() > 1e-9 {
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
        self.buf.extend(input.iter().map(|&x| sanitize_sample(x)));
        if !self.pos.is_finite() || self.pos < 0.0 {
            self.pos = 0.0;
        }
        loop {
            let c = self.pos.floor() as usize;
            // c + half dahil olmak üzere girdi gerekir; başta `half - 1` örnek geriye bakılır.
            if c.checked_add(self.half)
                .is_none_or(|end| end >= self.buf.len())
            {
                break;
            }
            let frac = self.pos - c as f64;
            let phase = ((frac * PHASES as f64) as usize).min(PHASES - 1);
            let row = &self.table[phase * self.taps..(phase + 1) * self.taps];
            let mut acc = 0.0f32;
            if let Some(start) = c.checked_add(1).and_then(|v| v.checked_sub(self.half)) {
                let slice = &self.buf[start..start + self.taps];
                for (&w, &sample) in row.iter().zip(slice) {
                    acc += w * sample;
                }
            } else {
                for (t, w) in row.iter().enumerate() {
                    // İndis c - half + 1 + t; başlangıçtan önceki örnekler sıfır sayılır.
                    if let Some(sample) = c
                        .checked_add(t)
                        .and_then(|v| v.checked_add(1))
                        .and_then(|v| v.checked_sub(self.half))
                        .and_then(|idx| self.buf.get(idx).copied())
                    {
                        acc += w * sample;
                    }
                }
            }
            out.push(if acc.is_finite() { acc } else { 0.0 });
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
    #[cfg(test)]
    pub fn frame(&self, tuning: f32) -> Frame {
        self.frame_with_context(tuning, None, None, false, false)
    }

    pub(crate) fn frame_with_context(
        &self,
        tuning: f32,
        prev: Option<&Spectrum>,
        next: Option<&Spectrum>,
        is_onset: bool,
        next_is_onset: bool,
    ) -> Frame {
        let strongest = self
            .0
            .iter()
            .map(|p| p.fundamental)
            .filter(|f| f.is_finite())
            .fold(0.0f32, f32::max);
        let is_valid_bass_peak = |p: &Peak| -> bool {
            if !p.pitch.is_finite() || !p.fundamental.is_finite() || p.fundamental <= 0.0 {
                return false;
            }
            if p.pitch >= KICK_CEIL_PITCH {
                return true;
            }
            Self::is_sustained_low(p, prev, next, is_onset, next_is_onset)
        };
        let lowest = self
            .0
            .iter()
            .find(|p| p.pitch < 58.0 && p.fundamental >= 0.18 * strongest && is_valid_bass_peak(p));
        self.fold(
            tuning,
            strongest,
            lowest.map(|p| p.pitch),
            is_valid_bass_peak,
        )
    }

    fn is_sustained_low(
        peak: &Peak,
        prev: Option<&Spectrum>,
        next: Option<&Spectrum>,
        is_onset: bool,
        next_is_onset: bool,
    ) -> bool {
        if prev.is_none() && next.is_none() {
            return true;
        }
        let matches = |spec: &Spectrum, min_ratio: f32| {
            let min_amp = peak.fundamental * min_ratio;
            spec.0.iter().any(|q| {
                q.pitch.is_finite()
                    && q.fundamental.is_finite()
                    && (q.pitch - peak.pitch).abs() <= 0.55
                    && q.fundamental >= min_amp
            })
        };
        if is_onset {
            if let Some(n) = next {
                matches(n, 0.25)
            } else {
                prev.is_some_and(|p| matches(p, 0.25))
            }
        } else if next_is_onset {
            if let Some(p) = prev {
                matches(p, 0.22)
            } else {
                next.is_some_and(|n| matches(n, 0.22))
            }
        } else {
            prev.is_some_and(|p| matches(p, 0.22)) || next.is_some_and(|n| matches(n, 0.22))
        }
    }

    fn fold<F>(
        &self,
        tuning: f32,
        strongest: f32,
        low_pitch: Option<f32>,
        is_valid_bass_peak: F,
    ) -> Frame
    where
        F: Fn(&Peak) -> bool,
    {
        let tuning = if tuning.is_finite() { tuning } else { 0.0 };
        let inv_strongest = if strongest.is_finite() && strongest > 1e-9 {
            1.0 / strongest
        } else {
            0.0
        };
        let mut frame = Frame::SILENT;
        let mut bass_peak_amp = 0.0f32;
        for peak in self.0.iter() {
            if !peak.pitch.is_finite() || !peak.fundamental.is_finite() || peak.fundamental <= 0.0 {
                continue;
            }
            let tuned = peak.pitch - tuning;
            if !tuned.is_finite() {
                continue;
            }
            let nearest = tuned.round();
            let pc = (nearest as i32).rem_euclid(12) as usize;
            // Ses düzeyinden bağımsız logaritmik sıkıştırma (Müller & Ewert 2010):
            // 7'li ve üst akor sesleri güçlü kök/beşli altında ezilmesin.
            let low = if peak.pitch < 45.0 { 0.78 } else { 1.0 };
            let high = if peak.pitch > 83.0 { 0.80 } else { 1.0 };
            let amp = peak.fundamental;
            let rel = (amp * inv_strongest).clamp(0.0, 1.0);
            let weight = (1.0 + 4.5 * rel).ln() * low * high;
            let distance = (tuned - nearest).abs();
            let contrib = weight * (1.0 - distance);
            if contrib.is_finite() && contrib > 0.0 {
                frame.chroma[pc] = frame.chroma[pc].max(contrib);
            }
            if let Some(lowest) = low_pitch {
                let relative = peak.pitch - lowest;
                if (0.0..12.0).contains(&relative) && peak.pitch < 58.0 && is_valid_bass_peak(peak)
                {
                    let bass_denom = 1.0 + relative * 0.75;
                    let bass_weight = amp / bass_denom;
                    if bass_weight.is_finite() && bass_weight > 0.0 {
                        frame.bass[pc] = frame.bass[pc].max(bass_weight);
                        bass_peak_amp = bass_peak_amp.max(amp);
                    }
                }
            }
        }
        let norm = frame.chroma.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm.is_finite() && norm > 1e-6 {
            for v in &mut frame.chroma {
                let scaled = *v / norm;
                *v = if scaled.is_finite() { scaled } else { 0.0 };
            }
            frame.silent = false;
        } else {
            frame.chroma = [0.0; 12];
        }
        let bass_sum = frame.bass.iter().sum::<f32>();
        if bass_sum.is_finite() && bass_sum > 1e-6 {
            // Zayıf veya orta frekanslı (vokal/üst tel) bas tepeleri 1.0'a şişirilmez.
            let bass_conf = if inv_strongest > 0.0 {
                (bass_peak_amp * inv_strongest / 0.30).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let register_weight = match low_pitch {
                Some(p) if p > 53.0 => (1.0 - (p - 53.0) * 0.11).clamp(0.45, 1.0),
                Some(_) => 1.0,
                None => 0.0,
            };
            let scale = (bass_conf * register_weight) / bass_sum;
            for v in &mut frame.bass {
                let scaled = *v * scale;
                *v = if scaled.is_finite() { scaled } else { 0.0 };
            }
        } else {
            frame.bass = [0.0; 12];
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
        if !pitch.is_finite() || !weight.is_finite() || weight <= 0.0 {
            return;
        }
        let (sin, cos) = ((pitch - pitch.round()) * std::f32::consts::TAU).sin_cos();
        let dx = weight * cos;
        let dy = weight * sin;
        if dx.is_finite() && dy.is_finite() {
            self.x += dx;
            self.y += dy;
            self.weight += weight;
        }
    }

    pub fn offset(&self) -> f32 {
        if self.weight.is_finite()
            && self.weight > 0.0
            && self.x.is_finite()
            && self.y.is_finite()
            && self.x.hypot(self.y) > 0.28 * self.weight
        {
            let offset = self.y.atan2(self.x) / std::f32::consts::TAU;
            if offset.is_finite() { offset } else { 0.0 }
        } else {
            0.0
        }
    }
}

/// Üç bantlı log-enerji yeniliği ile atak ve bırakış adayları (10 ms bloklar, yerel tepe seçimi).
/// Ataklar `(örnek_konumu, güç)` olarak `events`te, düşük bant bas atakları `bass_events`te,
/// sessizliğe bırakışlar ayrı olarak `releases`te tutulur.
#[derive(Default)]
pub struct Onsets {
    pub events: Vec<(u64, f32)>,
    pub bass_events: Vec<(u64, f32)>,
    pub releases: Vec<u64>,
    lp_lo: f32,
    lp_mid: f32,
    sum_lo: f32,
    sum_mid: f32,
    sum_hi: f32,
    level_sum: f32,
    prev_p_lo: f32,
    prev_log: [f32; 3],
    prev_level: f32,
    prev_nov: f32,
    prev_prev_nov: f32,
    baseline: f32,
    prev_lo_nov: f32,
    prev_prev_lo_nov: f32,
    lo_baseline: f32,
    samples_read: u64,
    in_block: usize,
    blocks_read: u64,
}

impl Onsets {
    fn record(&mut self, at: u64, strength: f32, refractory: u64) {
        if let Some(last) = self.events.last_mut()
            && at.saturating_sub(last.0) < refractory
        {
            if strength > last.1 {
                *last = (at, strength);
            }
            return;
        }
        if self.events.len() < MAX_ONSETS {
            self.events.push((at, strength));
        }
    }

    fn record_bass(&mut self, at: u64, strength: f32, refractory: u64) {
        if let Some(last) = self.bass_events.last_mut()
            && at.saturating_sub(last.0) < refractory
        {
            if strength > last.1 {
                *last = (at, strength);
            }
            return;
        }
        if self.bass_events.len() < MAX_ONSETS {
            self.bass_events.push((at, strength));
        }
    }

    fn record_release(&mut self, at: u64, refractory: u64) {
        if let Some(&last) = self.releases.last()
            && at.saturating_sub(last) < refractory
        {
            return;
        }
        if self.releases.len() < MAX_ONSETS {
            self.releases.push(at);
        }
    }

    pub fn push(&mut self, samples: &[f32]) {
        const BLOCK: usize = ANALYSIS_RATE as usize / 100;
        const REFRACTORY: u64 = ANALYSIS_RATE as u64 * 65 / 1000;
        // 11 025 Hz'de tek kutuplu alçak geçiren katsayıları: ~250 Hz ve ~1800 Hz.
        const ALPHA_LO: f32 = 0.133;
        const ALPHA_MID: f32 = 0.641;
        for &raw in samples {
            let x = sanitize_sample(raw);
            self.lp_lo += ALPHA_LO * (x - self.lp_lo);
            self.lp_mid += ALPHA_MID * (x - self.lp_mid);
            if !self.lp_lo.is_finite() {
                self.lp_lo = 0.0;
            }
            if !self.lp_mid.is_finite() {
                self.lp_mid = 0.0;
            }
            let lo = self.lp_lo;
            let mid = self.lp_mid - self.lp_lo;
            let hi = x - self.lp_mid;
            self.sum_lo += lo * lo;
            self.sum_mid += mid * mid;
            self.sum_hi += hi * hi;
            self.level_sum += x * x;
            self.in_block += 1;
            if self.in_block != BLOCK {
                continue;
            }
            self.samples_read = self.samples_read.saturating_add(BLOCK as u64);
            self.blocks_read = self.blocks_read.saturating_add(1);
            let inv = 1.0 / BLOCK as f32;
            let p_lo = if self.sum_lo.is_finite() {
                (self.sum_lo * inv).max(0.0)
            } else {
                0.0
            };
            // İki blokluk ortalama: 64–85 Hz bas notalarının 10 ms blokla vuruşma (aliasing) dalgalanmasını söndürür.
            let p_lo_smooth = if self.blocks_read >= 2 {
                0.5 * (p_lo + self.prev_p_lo)
            } else {
                p_lo
            };
            let p_mid = if self.sum_mid.is_finite() {
                (self.sum_mid * inv).max(0.0)
            } else {
                0.0
            };
            let p_hi = if self.sum_hi.is_finite() {
                (self.sum_hi * inv).max(0.0)
            } else {
                0.0
            };
            let level = if self.level_sum.is_finite() {
                (self.level_sum * inv).max(0.0)
            } else {
                0.0
            };
            let cur_log = [
                (1.0 + 100_000.0 * p_lo_smooth).ln(),
                (1.0 + 100_000.0 * p_mid).ln(),
                (1.0 + 100_000.0 * p_hi).ln(),
            ];
            let lo_nov = if self.blocks_read >= 2 {
                let raw_lo = (cur_log[0] - self.prev_log[0]).max(0.0);
                if raw_lo.is_finite() { raw_lo } else { 0.0 }
            } else {
                0.0
            };
            let novelty = if self.blocks_read >= 2 {
                // Orta (armoni) ve bas bantları ağır basar; tiz zil/trampet vuruşları baskın olmaz.
                let raw_nov = 0.35 * lo_nov
                    + 0.55 * (cur_log[1] - self.prev_log[1]).max(0.0)
                    + 0.10 * (cur_log[2] - self.prev_log[2]).max(0.0);
                if raw_nov.is_finite() { raw_nov } else { 0.0 }
            } else {
                0.0
            };
            // Bir blok gecikmeli yerel tepe seçimi: `prev_nov` önceki bloğun başlangıcına (samples_read - 2*BLOCK) aittir.
            if self.blocks_read >= 3 {
                let threshold = 1.8 * self.baseline + 0.14;
                if self.prev_nov >= self.prev_prev_nov
                    && self.prev_nov > novelty
                    && self.prev_nov > threshold
                {
                    let at = self.samples_read.saturating_sub(2 * BLOCK as u64);
                    self.record(at, self.prev_nov, REFRACTORY);
                }
                // Tekil sert davul vuruşları tabanı şişirip sonraki akor geçişlerini körleştirmesin.
                let capped = self.prev_nov.min(self.baseline * 2.5 + 0.25);
                let next_base = 0.90 * self.baseline + 0.10 * capped;
                self.baseline = if next_base.is_finite() {
                    next_base
                } else {
                    0.0
                };

                let lo_threshold = 1.8 * self.lo_baseline + 0.35;
                if self.prev_lo_nov >= self.prev_prev_lo_nov
                    && self.prev_lo_nov > lo_nov
                    && self.prev_lo_nov > lo_threshold
                {
                    let at = self.samples_read.saturating_sub(2 * BLOCK as u64);
                    self.record_bass(at, self.prev_lo_nov, REFRACTORY);
                }
                let lo_capped = self.prev_lo_nov.min(self.lo_baseline * 2.5 + 0.50);
                let next_lo_base = 0.90 * self.lo_baseline + 0.10 * lo_capped;
                self.lo_baseline = if next_lo_base.is_finite() {
                    next_lo_base
                } else {
                    0.0
                };
            }
            // Gerçek sessizliğe bırakış (SILENCE_RMS^2 = 1e-6 mertebesi); akor->N.C. sınırları için ayrı tutulur.
            if self.blocks_read >= 2
                && self.prev_level > 8e-6
                && level < 2e-6
                && level < 0.25 * self.prev_level
            {
                let at = self.samples_read.saturating_sub(BLOCK as u64);
                self.record_release(at, REFRACTORY);
            }
            self.prev_p_lo = p_lo;
            self.prev_log = cur_log;
            self.prev_level = level;
            self.prev_prev_nov = self.prev_nov;
            self.prev_nov = novelty;
            self.prev_prev_lo_nov = self.prev_lo_nov;
            self.prev_lo_nov = lo_nov;
            self.in_block = 0;
            self.sum_lo = 0.0;
            self.sum_mid = 0.0;
            self.sum_hi = 0.0;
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
        let min_bin = ((MIN_FREQ_HZ / HZ_PER_BIN).floor() as usize).max(1);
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
        if samples.len() < FFT_SIZE {
            return Spectrum(Box::new([]));
        }
        let samples = &samples[..FFT_SIZE];
        let center = (FFT_SIZE - HOP) / 2;
        let energy: f32 = samples[center..center + HOP]
            .iter()
            .map(|&raw| {
                let x = sanitize_sample(raw);
                x * x
            })
            .sum();
        if !energy.is_finite() || energy < SILENCE_RMS.powi(2) * HOP as f32 {
            return Spectrum(Box::new([]));
        }
        for ((c, &raw), &w) in self.spec.iter_mut().zip(samples).zip(&self.window) {
            *c = Complex::new(sanitize_sample(raw) * w, 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.spec, &mut self.scratch);
        for (p, c) in self.power.iter_mut().zip(&self.spec) {
            let sq = c.norm_sqr();
            *p = if sq.is_finite() { sq } else { 0.0 };
        }
        let peak = self.power[self.min_bin..=self.max_bin]
            .iter()
            .copied()
            .filter(|p| p.is_finite())
            .fold(0.0f32, f32::max);
        if !peak.is_finite() || peak <= 0.0 {
            return Spectrum(Box::new([]));
        }
        let floor = (peak * 0.025f32.powi(2)).max(0.01);
        self.peaks.clear();
        for k in self.min_bin..=self.max_bin {
            let (a, l, r) = (self.power[k], self.power[k - 1], self.power[k + 1]);
            if !a.is_finite() || !l.is_finite() || !r.is_finite() || a < floor || a <= l || a < r {
                continue;
            }
            let (ll, lc, lr) = ((l + 1e-9).ln(), a.ln(), (r + 1e-9).ln());
            let denom = ll - 2.0 * lc + lr;
            let delta = if denom.is_finite() && denom < -1e-9 {
                let d = 0.5 * (ll - lr) / denom;
                if d.is_finite() {
                    d.clamp(-0.5, 0.5)
                } else {
                    0.0
                }
            } else {
                0.0
            };
            let pitch = 69.0 + 12.0 * ((k as f32 + delta) * (HZ_PER_BIN / 440.0)).log2();
            let amp = a.sqrt() * (4.0 / FFT_SIZE as f32) * (-0.125 * (ll - lr) * delta).exp();
            if !pitch.is_finite() || !amp.is_finite() || amp <= 0.0 {
                continue;
            }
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
            let fundamental = if fundamental.is_finite() {
                fundamental
            } else {
                0.0
            };
            self.peaks[i].fundamental = fundamental;
            if (48.0..=83.0).contains(&p.pitch) && fundamental > 0.0 {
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

    #[test]
    fn non_finite_and_extreme_samples_produce_finite_output() {
        let mut st = Stft::new();
        let mut tuning = Tuning::default();
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30, -1e30] {
            let samples = vec![bad; FFT_SIZE];
            let frame = st.spectrum(&samples, &mut tuning).frame(0.0);
            assert!(frame.chroma.iter().all(|v| v.is_finite()));
            assert!(frame.bass.iter().all(|v| v.is_finite()));
        }
        assert!(tuning.offset().is_finite());

        let bad_buf: Vec<f32> = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30]
            .into_iter()
            .cycle()
            .take(512)
            .collect();
        let mut rs = Resampler::new(44_100);
        let mut out = Vec::new();
        rs.push(&bad_buf, &mut out);
        assert!(out.iter().all(|v| v.is_finite()));

        let mut onsets = Onsets::default();
        onsets.push(&bad_buf);
    }

    #[test]
    fn extreme_sample_rates_are_bounded() {
        for rate in [0u32, 1, 100, u32::MAX] {
            let mut rs = Resampler::new(rate);
            let mut out = Vec::new();
            rs.push(&[0.25; 256], &mut out);
            assert!(out.len() <= 2048);
            assert!(out.iter().all(|v| v.is_finite()));
        }
    }

    #[test]
    fn kick_transient_is_suppressed_while_sustained_bass_is_kept() {
        let mut st = Stft::new();
        let mut tuning = Tuning::default();
        // 50 Hz sub-kick (below 65 Hz cutoff) does not produce bass.
        let sub_kick = sine(ANALYSIS_RATE, 50.0, 0.5);
        let sub_spec = st.spectrum(&sub_kick[..FFT_SIZE], &mut tuning);
        assert!(sub_spec.frame(0.0).bass.iter().all(|&v| v == 0.0));

        // 73.4 Hz (D2) transient on a single onset frame with silent neighbors is suppressed.
        let silent = st.spectrum(&vec![0.0; FFT_SIZE], &mut tuning);
        let kick_73 = sine(ANALYSIS_RATE, 73.42, 0.5);
        let kick_spec = st.spectrum(&kick_73[..FFT_SIZE], &mut tuning);
        let suppressed =
            kick_spec.frame_with_context(0.0, Some(&silent), Some(&silent), true, false);
        assert!(suppressed.bass.iter().all(|&v| v == 0.0));

        // Sustained C2 (65.41 Hz) across adjacent frames is retained in bass.
        let c2 = sine(ANALYSIS_RATE, 65.41, 0.5);
        let c2_a = st.spectrum(&c2[..FFT_SIZE], &mut tuning);
        let c2_b = st.spectrum(&c2[..FFT_SIZE], &mut tuning);
        let kept = c2_a.frame_with_context(0.0, Some(&silent), Some(&c2_b), true, false);
        assert!(kept.bass[0] > 0.9);
    }
}
