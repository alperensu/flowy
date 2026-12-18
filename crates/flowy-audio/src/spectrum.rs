//! Spektrum görselleştirici: duyulan örneklerin kilitsiz bir kopyasından FFT çubukları.
//!
//! Çıkış geri çağrısı yalnızca görselleştirici açıkken (tek atomik bayrak okuması) tek kanallı
//! karışımı sabit boyutlu, kilitsiz bir halkaya yazar (`SpectrumWriter`, bellek ayırmaz).
//! Çözümleme ayrı bir iş parçacığında yapılır (en çok 30 kare/sn, 2048 noktalı Hann FFT);
//! bayrak kapanınca iş parçacığı sonlanır, kapalıyken hiçbir iş yapılmaz. Arayüz çubukları
//! `SpectrumShared::bars_into` ile atomik değerlerden okur.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use rustfft::FftPlanner;
use rustfft::num_complex::Complex;

/// Çubuk sayısı (32–48 arası).
pub const BARS: usize = 40;
pub const FFT_SIZE: usize = 2048;
const RING: usize = 8192;
const MASK: usize = RING - 1;
/// ≤ 30 kare/sn.
const FRAME: Duration = Duration::from_millis(34);
const MIN_HZ: f32 = 40.0;
const MAX_HZ: f32 = 16_000.0;
/// Bu dB altı 0, 0 dB 1 olur.
const FLOOR_DB: f32 = -70.0;
/// Her karede çubuğun düşme çarpanı (vuruş anında anında yükselir).
const FALL: f32 = 0.84;

pub struct SpectrumShared {
    enabled: AtomicBool,
    generation: AtomicU64,
    rate: AtomicU32,
    ring: Box<[AtomicU32]>,
    written: AtomicUsize,
    bars: [AtomicU32; BARS],
}

impl SpectrumShared {
    pub fn new() -> Arc<Self> {
        Arc::new(SpectrumShared {
            enabled: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            rate: AtomicU32::new(48_000),
            ring: (0..RING).map(|_| AtomicU32::new(0)).collect(),
            written: AtomicUsize::new(0),
            bars: std::array::from_fn(|_| AtomicU32::new(0)),
        })
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Çıkış aygıtının örnekleme hızı (çubukların frekans eşlemesi için).
    pub fn set_rate(&self, rate: u32) {
        self.rate.store(rate.max(8_000), Ordering::Relaxed);
    }

    /// Görselleştiriciyi açar (çözümleme iş parçacığını başlatır) ya da kapatır (iş parçacığı
    /// kendiliğinden biter, çubuklar sıfırlanır).
    pub fn set_enabled(self: &Arc<Self>, on: bool) {
        if on == self.enabled.swap(on, Ordering::Relaxed) {
            return;
        }
        if on {
            let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
            let weak = Arc::downgrade(self);
            if std::thread::Builder::new()
                .name("flowy-spectrum".into())
                .spawn(move || worker(weak, generation))
                .is_err()
            {
                self.enabled.store(false, Ordering::Relaxed);
            }
        } else {
            self.generation.fetch_add(1, Ordering::Relaxed);
            for b in &self.bars {
                b.store(0, Ordering::Relaxed);
            }
        }
    }

    /// Gerçek zamanlı yazıcı (her çıkış akışı kendi yazıcısını alır).
    pub fn writer(self: &Arc<Self>) -> SpectrumWriter {
        SpectrumWriter {
            shared: self.clone(),
            next: self.written.load(Ordering::Relaxed),
        }
    }

    /// Çubukları (0..1) okur.
    pub fn bars_into(&self, out: &mut [f32]) {
        for (o, b) in out.iter_mut().zip(&self.bars) {
            let v = f32::from_bits(b.load(Ordering::Relaxed));
            *o = if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            };
        }
    }

    /// Son `FFT_SIZE` örnek, eskiden yeniye; yeterince yazılmadıysa `false`.
    fn latest(&self, out: &mut [f32; FFT_SIZE]) -> Option<usize> {
        let end = self.written.load(Ordering::Acquire);
        if end < FFT_SIZE {
            return None;
        }
        let start = end - FFT_SIZE;
        for (i, o) in out.iter_mut().enumerate() {
            let v = f32::from_bits(self.ring[(start + i) & MASK].load(Ordering::Relaxed));
            *o = if v.is_finite() { v } else { 0.0 };
        }
        Some(end)
    }
}

/// Çıkış geri çağrısındaki yazıcı: `push` + geri çağrı sonunda `commit`.
pub struct SpectrumWriter {
    shared: Arc<SpectrumShared>,
    next: usize,
}

impl SpectrumWriter {
    #[inline]
    pub fn active(&self) -> bool {
        self.shared.enabled.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn push(&mut self, mono: f32) {
        self.shared.ring[self.next & MASK].store(mono.to_bits(), Ordering::Relaxed);
        self.next = self.next.wrapping_add(1);
    }

    #[inline]
    pub fn commit(&self) {
        self.shared.written.store(self.next, Ordering::Release);
    }
}

/// Çubuk sınırları (Hz), `BARS + 1` değer, logaritmik aralıklı.
pub fn bar_edges(rate: u32) -> [f32; BARS + 1] {
    let top = MAX_HZ.min(rate as f32 * 0.45).max(MIN_HZ * 2.0);
    let mut e = [0.0f32; BARS + 1];
    for (i, v) in e.iter_mut().enumerate() {
        *v = MIN_HZ * (top / MIN_HZ).powf(i as f32 / BARS as f32);
    }
    e
}

/// Genlik tayfından (`FFT_SIZE / 2` bin, sinüs genliği cinsinden) çubuk değerleri 0..1.
pub fn bars_from_mags(mags: &[f32], rate: u32, out: &mut [f32; BARS]) {
    let edges = bar_edges(rate);
    let bin_hz = rate as f32 / FFT_SIZE as f32;
    let last = mags.len().saturating_sub(1);
    let at = |pos: f32| -> f32 {
        // İki bin arasında doğrusal ara değer.
        let p = pos.clamp(0.0, last as f32);
        let i = p.floor() as usize;
        let t = p - i as f32;
        let a = mags[i.min(last)];
        let b = mags[(i + 1).min(last)];
        a + (b - a) * t
    };
    for (b, o) in out.iter_mut().enumerate() {
        let (lo, hi) = (edges[b] / bin_hz, edges[b + 1] / bin_hz);
        let amp = if hi - lo < 1.0 {
            at((lo + hi) * 0.5)
        } else {
            let mut peak = 0.0f32;
            let mut k = lo.ceil() as usize;
            let end = (hi.floor() as usize).min(last);
            while k <= end {
                peak = peak.max(mags[k]);
                k += 1;
            }
            peak
        };
        let db = 20.0 * amp.max(1e-9).log10();
        *o = ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0);
    }
}

/// Bir pencereyi (ham örnekler) çubuklara çevirir; test ve iş parçacığı ortak kullanır.
pub struct Analyzer {
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    buf: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    mags: Vec<f32>,
}

impl Analyzer {
    pub fn new() -> Self {
        let fft = FftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
        let scratch = vec![Complex::new(0.0, 0.0); fft.get_inplace_scratch_len()];
        let window = (0..FFT_SIZE)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / FFT_SIZE as f32).cos())
            .collect();
        Analyzer {
            fft,
            window,
            buf: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            scratch,
            mags: vec![0.0; FFT_SIZE / 2],
        }
    }

    pub fn analyze(&mut self, samples: &[f32; FFT_SIZE], rate: u32, out: &mut [f32; BARS]) {
        for ((c, s), w) in self.buf.iter_mut().zip(samples).zip(&self.window) {
            *c = Complex::new(s * w, 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.buf, &mut self.scratch);
        // Hann penceresinin ortalama kazancı 0,5: sinüs genliği A için |X| = A · N / 4.
        let norm = 4.0 / FFT_SIZE as f32;
        for (m, c) in self.mags.iter_mut().zip(&self.buf) {
            *m = c.norm() * norm;
        }
        bars_from_mags(&self.mags, rate, out);
    }
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new()
    }
}

fn worker(weak: Weak<SpectrumShared>, generation: u64) {
    let mut analyzer = Analyzer::new();
    let mut samples = Box::new([0.0f32; FFT_SIZE]);
    let mut fresh = [0.0f32; BARS];
    let mut shown = [0.0f32; BARS];
    let mut last_end = usize::MAX;
    loop {
        std::thread::sleep(FRAME);
        let Some(shared) = weak.upgrade() else {
            return;
        };
        if !shared.enabled() || shared.generation.load(Ordering::Relaxed) != generation {
            return;
        }
        let rate = shared.rate.load(Ordering::Relaxed);
        match shared.latest(&mut samples) {
            // Yeni örnek geldi: çözümle. Gelmediyse (duraklatıldı) çubuklar sessizliğe iner.
            Some(end) if end != last_end => {
                last_end = end;
                analyzer.analyze(&samples, rate, &mut fresh);
            }
            _ => fresh = [0.0; BARS],
        }
        for (s, f) in shown.iter_mut().zip(&fresh) {
            *s = if *f >= *s { *f } else { *s * FALL };
            if *s < 0.004 {
                *s = 0.0;
            }
        }
        for (a, s) in shared.bars.iter().zip(&shown) {
            a.store(s.to_bits(), Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f32, rate: u32, amp: f32) -> Box<[f32; FFT_SIZE]> {
        let mut v = Box::new([0.0f32; FFT_SIZE]);
        for (i, s) in v.iter_mut().enumerate() {
            *s = amp * (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin();
        }
        v
    }

    fn bar_of(freq: f32, rate: u32) -> usize {
        let e = bar_edges(rate);
        (0..BARS)
            .find(|&i| e[i] <= freq && freq < e[i + 1])
            .expect("inside the range")
    }

    #[test]
    fn edges_are_log_spaced_and_respect_the_nyquist_limit() {
        let e = bar_edges(48_000);
        assert_eq!(e.len(), BARS + 1);
        assert!((e[0] - MIN_HZ).abs() < 0.01);
        assert!((e[BARS] - MAX_HZ).abs() < 1.0);
        for w in e.windows(2) {
            assert!(w[1] > w[0]);
        }
        // Eşit oran: komşu çubuk genişlikleri sabit çarpan.
        let r0 = e[1] / e[0];
        let r1 = e[BARS] / e[BARS - 1];
        assert!((r0 - r1).abs() < 1e-3);
        let low = bar_edges(22_050);
        assert!(low[BARS] <= 22_050.0 * 0.45 + 0.5);
        assert!((32..=48).contains(&BARS));
    }

    #[test]
    fn a_tone_lights_its_own_bar() {
        let mut a = Analyzer::new();
        for (freq, amp) in [
            (300.0f32, 0.5f32),
            (1000.0, 0.5),
            (5000.0, 0.25),
            (12_000.0, 0.5),
        ] {
            let mut bars = [0.0f32; BARS];
            a.analyze(&tone(freq, 48_000, amp), 48_000, &mut bars);
            let want = bar_of(freq, 48_000);
            let (peak, value) = bars
                .iter()
                .copied()
                .enumerate()
                .fold((0, 0.0f32), |m, (i, v)| if v > m.1 { (i, v) } else { m });
            assert!(
                peak.abs_diff(want) <= 1,
                "{freq}: bar {peak}, expected {want}"
            );
            let expected = ((20.0 * amp.log10()) - FLOOR_DB) / -FLOOR_DB;
            assert!(
                (value - expected).abs() < 0.08,
                "{freq}: {value} vs {expected}"
            );
            // Uzak çubuklar sönük.
            let far = bars[(want + 12) % BARS];
            assert!(far < value - 0.3 || want + 12 >= BARS, "{freq}: far {far}");
        }
    }

    #[test]
    fn silence_is_zero_and_values_stay_in_range() {
        let mut a = Analyzer::new();
        let mut bars = [1.0f32; BARS];
        a.analyze(&Box::new([0.0f32; FFT_SIZE]), 44_100, &mut bars);
        assert!(bars.iter().all(|b| *b == 0.0));
        // Taşan sinyal 1'de kalır.
        a.analyze(&tone(1000.0, 44_100, 50.0), 44_100, &mut bars);
        assert!(bars.iter().all(|b| (0.0..=1.0).contains(b)));
        assert!(bars.contains(&1.0));
    }

    #[test]
    fn writer_ring_keeps_the_latest_samples_in_order() {
        let shared = SpectrumShared::new();
        let mut w = shared.writer();
        for i in 0..(FFT_SIZE + 100) {
            w.push(i as f32);
        }
        let mut out = Box::new([0.0f32; FFT_SIZE]);
        assert!(
            shared.latest(&mut out).is_none(),
            "commit gelmeden görünmez"
        );
        w.commit();
        assert_eq!(shared.latest(&mut out), Some(FFT_SIZE + 100));
        assert_eq!(out[0], 100.0);
        assert_eq!(out[FFT_SIZE - 1], (FFT_SIZE + 99) as f32);
        // Halka dönse bile sıra korunur.
        for i in 0..RING {
            w.push(-(i as f32));
        }
        w.commit();
        shared.latest(&mut out).unwrap();
        assert_eq!(out[FFT_SIZE - 1], -((RING - 1) as f32));
        assert_eq!(out[0], -((RING - FFT_SIZE) as f32));
    }

    #[test]
    fn disabled_writer_reports_inactive_and_worker_follows_the_flag() {
        let shared = SpectrumShared::new();
        shared.set_rate(48_000);
        let mut w = shared.writer();
        assert!(!w.active());
        shared.set_enabled(true);
        assert!(w.active());
        for i in 0..(FFT_SIZE * 2) {
            w.push(0.5 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin());
        }
        w.commit();
        let want = bar_of(1000.0, 48_000);
        let mut bars = [0.0f32; BARS];
        let mut lit = false;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(50));
            shared.bars_into(&mut bars);
            if bars[want] > 0.5 {
                lit = true;
                break;
            }
        }
        assert!(lit, "{bars:?}");
        shared.set_enabled(false);
        assert!(!w.active());
        shared.bars_into(&mut bars);
        assert!(bars.iter().all(|b| *b == 0.0));
    }
}
