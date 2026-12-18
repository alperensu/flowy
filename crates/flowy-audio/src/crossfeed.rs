//! Kulaklık crossfeed'i (Bauer / BS2B tarzı): her kulağa karşı kanalın alçak geçirilmiş,
//! kısılmış bir kopyası karışır; hoparlördeki doğal kanal sızıntısını taklit eder ve
//! kulaklıkta "kafa içi" stereo yorgunluğunu azaltır.
//!
//! Kapalıyken (`Off`) işlem yapılmaz ve tampona dokunulmaz. Güç değişimi ve açma kapama
//! 20 ms'de yumuşar. Tek kanallı çıkışta ve ikiden fazla kanalda yalnız ilk iki kanal işlenir.
//! Mono giriş (L = R) eşit kanallı çıkış verir ve alçak frekansta birim kazançla kalır.
//! Gerçek zamanlı yolda bellek ayrılmaz.

/// Crossfeed gücü.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CrossfeedLevel {
    #[default]
    Off,
    /// Hafif: 700 Hz, alçak frekansta 3 dB'lik karışım.
    Light,
    /// Orta (BS2B varsayılanı gibi): 700 Hz, 4,5 dB.
    Medium,
    /// Güçlü: 650 Hz, 6 dB; kanallar alçak frekansta eşit karışır.
    Strong,
}

impl CrossfeedLevel {
    pub const ALL: [CrossfeedLevel; 4] = [
        CrossfeedLevel::Off,
        CrossfeedLevel::Light,
        CrossfeedLevel::Medium,
        CrossfeedLevel::Strong,
    ];

    /// Kayıtlı sıra (0 kapalı … 3 güçlü); aralık dışı kapalı.
    pub fn from_index(i: i64) -> CrossfeedLevel {
        match i {
            1 => CrossfeedLevel::Light,
            2 => CrossfeedLevel::Medium,
            3 => CrossfeedLevel::Strong,
            _ => CrossfeedLevel::Off,
        }
    }

    pub fn index(self) -> u8 {
        match self {
            CrossfeedLevel::Off => 0,
            CrossfeedLevel::Light => 1,
            CrossfeedLevel::Medium => 2,
            CrossfeedLevel::Strong => 3,
        }
    }

    /// Karşı kanal kazancı `g` ve kesim frekansı (Hz). BS2B gibi "besleme düzeyi" alçak
    /// frekansta toplam kazancın yüksek frekansa göre artışıdır: `1 + g = 10^(dB/20)`.
    fn params(self) -> (f32, f32) {
        let (db, fc) = match self {
            CrossfeedLevel::Off => return (0.0, 700.0),
            CrossfeedLevel::Light => (3.0f32, 700.0f32),
            CrossfeedLevel::Medium => (4.5, 700.0),
            CrossfeedLevel::Strong => (6.0, 650.0),
        };
        (10f32.powf(db / 20.0) - 1.0, fc)
    }
}

/// Yumuşatma süresi.
const RAMP_SECS: f32 = 0.020;

pub struct Crossfeed {
    ch: usize,
    rate: u32,
    level: CrossfeedLevel,
    /// Anlık karışım kazancı (hedefe doğru ilerler).
    g_now: f32,
    g_target: f32,
    /// Kare başına karışım adımı (`set_level`'da bir kez hesaplanır: hedefe kesin varılır).
    step: f32,
    /// Tek kutuplu alçak geçiren katsayısı.
    lp_a: f32,
    lp_l: f32,
    lp_r: f32,
}

impl Crossfeed {
    pub fn new(rate: u32, channels: usize) -> Self {
        let mut c = Crossfeed {
            ch: channels.max(1),
            rate: rate.max(8_000),
            level: CrossfeedLevel::Off,
            g_now: 0.0,
            g_target: 0.0,
            step: 0.0,
            lp_a: 0.0,
            lp_l: 0.0,
            lp_r: 0.0,
        };
        c.set_level(CrossfeedLevel::Off);
        c
    }

    pub fn set_format(&mut self, rate: u32, channels: usize) {
        self.ch = channels.max(1);
        self.rate = rate.max(8_000);
        self.reset();
        self.set_level(self.level);
    }

    pub fn set_level(&mut self, level: CrossfeedLevel) {
        self.level = level;
        let (g, fc) = level.params();
        self.g_target = g;
        self.step = (g - self.g_now) / (self.rate as f32 * RAMP_SECS).max(1.0);
        self.lp_a = 1.0 - (-2.0 * std::f32::consts::PI * fc / self.rate as f32).exp();
    }

    pub fn level(&self) -> CrossfeedLevel {
        self.level
    }

    pub fn reset(&mut self) {
        self.lp_l = 0.0;
        self.lp_r = 0.0;
    }

    /// Kapalı ve yumuşatma bitti: tampona dokunulmaz.
    pub fn is_bypassed(&self) -> bool {
        self.level == CrossfeedLevel::Off && self.g_now == 0.0
    }

    /// `buf` aralıklı kareler (tam kare sayısı).
    pub fn process(&mut self, buf: &mut [f32]) {
        let ch = self.ch;
        if ch < 2 || self.is_bypassed() {
            return;
        }
        let frames = buf.len() / ch;
        if frames == 0 {
            return;
        }
        let step = self.step;
        for frame in buf.chunks_exact_mut(ch) {
            // Hedefe en çok bir adımda varılır (aşmaz).
            if self.g_now != self.g_target {
                let next = self.g_now + step;
                self.g_now = if (step > 0.0 && next >= self.g_target)
                    || (step < 0.0 && next <= self.g_target)
                {
                    self.g_target
                } else {
                    next
                };
            }
            // Sonlu olmayan giriş süzgeç belleğini zehirlemesin.
            let l = if frame[0].is_finite() { frame[0] } else { 0.0 };
            let r = if frame[1].is_finite() { frame[1] } else { 0.0 };
            self.lp_l += self.lp_a * (l - self.lp_l);
            self.lp_r += self.lp_a * (r - self.lp_r);
            let g = self.g_now;
            let k = 1.0 / (1.0 + g);
            frame[0] = k * (l + g * self.lp_r);
            frame[1] = k * (r + g * self.lp_l);
        }
        if self.is_bypassed() {
            // Kapanış bitti: sonraki açılış temiz süzgeçle başlar.
            self.reset();
        }
        // Süzgeç belleğindeki sıfıra yakın değerler (denormal) temizlenir.
        if self.lp_l.abs() < 1e-20 {
            self.lp_l = 0.0;
        }
        if self.lp_r.abs() < 1e-20 {
            self.lp_r = 0.0;
        }
    }
}

#[cfg(test)]
#[allow(clippy::chunks_exact_to_as_chunks)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn stereo_tone(freq_l: f32, freq_r: f32, frames: usize) -> Vec<f32> {
        let mut v = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / RATE as f32;
            v.push(0.4 * (2.0 * std::f32::consts::PI * freq_l * t).sin());
            v.push(0.4 * (2.0 * std::f32::consts::PI * freq_r * t).sin());
        }
        v
    }

    #[test]
    fn off_is_the_identity() {
        let mut c = Crossfeed::new(RATE, 2);
        let input = stereo_tone(200.0, 5_000.0, 4_800);
        let mut buf = input.clone();
        c.process(&mut buf);
        assert_eq!(buf, input);
        assert!(c.is_bypassed());
    }

    #[test]
    fn strength_zero_after_a_ramp_is_the_identity_again() {
        let mut c = Crossfeed::new(RATE, 2);
        c.set_level(CrossfeedLevel::Strong);
        let mut warm = stereo_tone(200.0, 5_000.0, 9_600);
        c.process(&mut warm);
        assert!(!c.is_bypassed());
        c.set_level(CrossfeedLevel::Off);
        let mut ramp = stereo_tone(200.0, 5_000.0, 9_600);
        c.process(&mut ramp);
        assert!(c.is_bypassed());
        let input = stereo_tone(200.0, 5_000.0, 480);
        let mut buf = input.clone();
        c.process(&mut buf);
        assert_eq!(buf, input);
    }

    #[test]
    fn mono_input_stays_mono_with_unity_low_frequency_gain() {
        for level in [
            CrossfeedLevel::Light,
            CrossfeedLevel::Medium,
            CrossfeedLevel::Strong,
        ] {
            let mut c = Crossfeed::new(RATE, 2);
            c.set_level(level);
            // 100 Hz mono: alçak geçirenin içinde, kazanç ~1.
            let frames = 24_000;
            let mut buf = Vec::new();
            for i in 0..frames {
                let x = 0.5 * (2.0 * std::f32::consts::PI * 100.0 * i as f32 / RATE as f32).sin();
                buf.push(x);
                buf.push(x);
            }
            let reference = buf.clone();
            c.process(&mut buf);
            for f in buf.chunks_exact(2) {
                assert!((f[0] - f[1]).abs() < 1e-6, "{level:?}");
            }
            let tail = frames - 4_800;
            let peak = buf[tail * 2..]
                .chunks_exact(2)
                .map(|f| f[0].abs())
                .fold(0.0f32, f32::max);
            let ref_peak = reference[tail * 2..]
                .chunks_exact(2)
                .map(|f| f[0].abs())
                .fold(0.0f32, f32::max);
            assert!((peak / ref_peak - 1.0).abs() < 0.05, "{level:?} {peak}");
        }
    }

    #[test]
    fn a_hard_left_low_tone_leaks_into_the_right_channel() {
        let mut c = Crossfeed::new(RATE, 2);
        c.set_level(CrossfeedLevel::Strong);
        let frames = 24_000;
        let mut buf = stereo_tone(150.0, 0.0, frames);
        // Sağ kanalı sustur.
        for f in buf.chunks_exact_mut(2) {
            f[1] = 0.0;
        }
        c.process(&mut buf);
        let right_peak = buf[(frames - 4_800) * 2..]
            .chunks_exact(2)
            .map(|f| f[1].abs())
            .fold(0.0f32, f32::max);
        assert!(right_peak > 0.05, "{right_peak}");
        // Yüksek frekans sızmaz (alçak geçiren).
        let mut c = Crossfeed::new(RATE, 2);
        c.set_level(CrossfeedLevel::Strong);
        let mut hi = stereo_tone(8_000.0, 0.0, frames);
        for f in hi.chunks_exact_mut(2) {
            f[1] = 0.0;
        }
        c.process(&mut hi);
        let leak = hi[(frames - 4_800) * 2..]
            .chunks_exact(2)
            .map(|f| f[1].abs())
            .fold(0.0f32, f32::max);
        assert!(leak < 0.02, "{leak}");
    }

    #[test]
    fn stronger_levels_leak_more_and_never_clip() {
        let leak = |level: CrossfeedLevel| {
            let mut c = Crossfeed::new(RATE, 2);
            c.set_level(level);
            let frames = 24_000;
            let mut buf = stereo_tone(150.0, 0.0, frames);
            for f in buf.chunks_exact_mut(2) {
                f[1] = 0.0;
            }
            c.process(&mut buf);
            assert!(buf.iter().all(|x| x.abs() <= 0.4 + 1e-4));
            buf[(frames - 4_800) * 2..]
                .chunks_exact(2)
                .map(|f| f[1].abs())
                .fold(0.0f32, f32::max)
        };
        let (l, m, s) = (
            leak(CrossfeedLevel::Light),
            leak(CrossfeedLevel::Medium),
            leak(CrossfeedLevel::Strong),
        );
        assert!(l < m && m < s, "{l} {m} {s}");
    }

    #[test]
    fn mono_and_wide_devices_are_left_alone() {
        let mut c = Crossfeed::new(RATE, 1);
        c.set_level(CrossfeedLevel::Strong);
        let input = vec![0.3f32; 480];
        let mut buf = input.clone();
        c.process(&mut buf);
        assert_eq!(buf, input);
        // Altı kanalda yalnız ilk ikisi işlenir.
        let mut c = Crossfeed::new(RATE, 6);
        c.set_level(CrossfeedLevel::Strong);
        let mut buf = vec![0.0f32; 6 * 2_400];
        for f in buf.chunks_exact_mut(6) {
            f[0] = 0.5;
            f[2] = 0.25;
        }
        c.process(&mut buf);
        assert!(buf.chunks_exact(6).all(|f| f[2] == 0.25 && f[3] == 0.0));
    }

    #[test]
    fn level_indices_round_trip() {
        for l in CrossfeedLevel::ALL {
            assert_eq!(CrossfeedLevel::from_index(i64::from(l.index())), l);
        }
        assert_eq!(CrossfeedLevel::from_index(9), CrossfeedLevel::Off);
        assert_eq!(CrossfeedLevel::from_index(-1), CrossfeedLevel::Off);
    }

    #[test]
    fn small_slices_still_reach_true_bypass_and_back() {
        let mut c = Crossfeed::new(48_000, 2);
        let mut block = vec![0.0f32; 2 * 128];
        for (i, f) in block.chunks_exact_mut(2).enumerate() {
            f[0] = (i as f32 * 0.05).sin() * 0.5;
            f[1] = -f[0];
        }
        c.set_level(CrossfeedLevel::Strong);
        for _ in 0..40 {
            let mut b = block.clone();
            c.process(&mut b);
        }
        assert!(!c.is_bypassed());
        c.set_level(CrossfeedLevel::Off);
        // 20 ms = 960 kare; 128'lik dilimlerle birkaç turda kesin bypass olmalı.
        for _ in 0..12 {
            let mut b = block.clone();
            c.process(&mut b);
        }
        assert!(c.is_bypassed(), "g_now = {}", c.g_now);
        let mut b = block.clone();
        c.process(&mut b);
        assert_eq!(b, block, "bypass tampona dokunmaz");
        // Açarken hedefe tam varılır.
        c.set_level(CrossfeedLevel::Light);
        for _ in 0..12 {
            let mut b = block.clone();
            c.process(&mut b);
        }
        assert_eq!(c.g_now, c.g_target);
    }

    #[test]
    fn non_finite_input_does_not_poison_the_filter() {
        let mut c = Crossfeed::new(48_000, 2);
        c.set_level(CrossfeedLevel::Medium);
        let mut b = vec![f32::NAN, f32::INFINITY, 0.1, 0.2];
        c.process(&mut b);
        let mut clean = vec![0.3f32; 64];
        c.process(&mut clean);
        assert!(clean.iter().all(|v| v.is_finite()));
    }
}
