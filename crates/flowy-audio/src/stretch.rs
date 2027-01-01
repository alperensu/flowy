//! Çalma hızı ve ton: WSOLA zaman uzatma + kübik yeniden örnekleme.
//!
//! Hız `speed` (0,5–2,0) ve bağımsız ton kaydırma (±6 yarım ton) tek bir hatta birleşir:
//! istenen ton oranı `r` için önce WSOLA ile süre `r / speed` kez uzatılır (ton değişmez),
//! sonra sonuç `r` hızıyla yeniden örneklenir (ton `r` kez, süre `1 / r` kez değişir).
//! Toplam: süre `1 / speed`, ton `r`. "Ton korunsun" kapalıyken `r = speed · 2^(ton/12)`
//! olur (plak hızı gibi).
//!
//! Gerçek zamanlı yol kuralları: ses motoru iş parçacığında çalışır, `process` içinde bellek
//! ayrılmaz (tüm arabellekler `new` içinde, sabit boyutla ayrılır), kilit yoktur.
//! Hız 1,0 ve ton 0 iken hiç kullanılmaz (motor atlar); açıkken `speed = 1` bile çıktıyı
//! bit bit aynı verir (benzerlik araması önce adayı `p0`'a tercih eder).

use std::f64::consts::PI;

pub const SPEED_MIN: f32 = 0.5;
pub const SPEED_MAX: f32 = 2.0;
pub const SPEED_STEP: f32 = 0.05;
pub const PITCH_MIN: f32 = -6.0;
pub const PITCH_MAX: f32 = 6.0;

/// Hızı 0,05 adımına yuvarlar ve 0,5..=2,0 aralığına kırpar; NaN 1,0 olur.
pub fn snap_speed(v: f32) -> f32 {
    if !v.is_finite() {
        return 1.0;
    }
    // 0,05 adımı: 20 ile çarpıp bölmek 1,05 gibi değerleri tam verir.
    ((v * 20.0).round() / 20.0).clamp(SPEED_MIN, SPEED_MAX)
}

/// Ton kaydırmayı tam yarım tona yuvarlar ve ±6 aralığına kırpar; NaN 0 olur.
pub fn snap_pitch(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    v.round().clamp(PITCH_MIN, PITCH_MAX)
}

/// Kullanıcının hız ve ton seçimi.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Tune {
    pub speed: f32,
    /// Yarım ton, ±6.
    pub pitch_semitones: f32,
    /// Açıkken hız tonu değiştirmez.
    pub preserve_pitch: bool,
}

impl Default for Tune {
    fn default() -> Self {
        Tune {
            speed: 1.0,
            pitch_semitones: 0.0,
            preserve_pitch: true,
        }
    }
}

impl Tune {
    pub fn sanitized(self) -> Tune {
        Tune {
            speed: snap_speed(self.speed),
            pitch_semitones: snap_pitch(self.pitch_semitones),
            preserve_pitch: self.preserve_pitch,
        }
    }

    /// Hız 1,0 ve ton oranı 1,0: işlem gerekmez.
    pub fn is_identity(&self) -> bool {
        let t = self.sanitized();
        t.speed == 1.0 && t.pitch_ratio() == 1.0
    }

    /// Toplam ton oranı `r`.
    pub fn pitch_ratio(&self) -> f64 {
        let semis = f64::from(snap_pitch(self.pitch_semitones));
        let base = if self.preserve_pitch {
            1.0
        } else {
            f64::from(snap_speed(self.speed))
        };
        base * (semis / 12.0).exp2()
    }
}

/// Benzerlik aramasında her `STRIDE` örnekten biri kullanılır.
const STRIDE: usize = 4;
/// Pencere ≈ 40 ms, arama payı ≈ 8 ms.
const WINDOW_SECS: f64 = 0.040;
const TOLERANCE_SECS: f64 = 0.008;
/// Bir `push` çağrısının alabileceği en çok kare (tek karışım dilimi için pay).
const PUSH_HEADROOM: usize = 4096;

/// Akışlı zaman uzatıcı + yeniden örnekleyici (aralıklı `f32`).
pub struct TimeStretch {
    ch: usize,
    speed: f64,
    ratio: f64,
    n: usize,
    hs: usize,
    tol: usize,
    win: Vec<f32>,
    inb: Vec<f32>,
    inm: Vec<f32>,
    in_cap: usize,
    in_len: usize,
    in_abs0: i64,
    /// Bir sonraki pencerenin ideal çözümleme konumu (mutlak kare).
    pos: f64,
    /// Önceki pencerenin doğal devamı (mutlak kare).
    nat: i64,
    primed: bool,
    ola: Vec<f32>,
    s1: Vec<f32>,
    s1_cap: usize,
    s1_len: usize,
    rpos: f64,
    /// Girilmiş ama henüz çıkmamış kaynak kareleri (konum hesabı için).
    lag: f64,
}

impl TimeStretch {
    pub fn new(rate: u32, channels: usize) -> Self {
        let ch = channels.max(1);
        let rate = f64::from(rate.max(8_000));
        let n = (((rate * WINDOW_SECS) as usize).max(256)) & !1;
        let hs = n / 2;
        let tol = ((rate * TOLERANCE_SECS) as usize).max(16);
        let in_cap = n + 3 * tol + 3 * hs + 64 + PUSH_HEADROOM;
        let s1_cap = hs * 4 + 8;
        let win = (0..n)
            .map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos()) as f32)
            .collect();
        let mut s = TimeStretch {
            ch,
            speed: 1.0,
            ratio: 1.0,
            n,
            hs,
            tol,
            win,
            inb: vec![0.0; in_cap * ch],
            inm: vec![0.0; in_cap],
            in_cap,
            in_len: 0,
            in_abs0: 0,
            pos: 0.0,
            nat: 0,
            primed: false,
            ola: vec![0.0; hs * ch],
            s1: vec![0.0; s1_cap * ch],
            s1_cap,
            s1_len: 0,
            rpos: 1.0,
            lag: 0.0,
        };
        s.reset();
        s
    }

    pub fn set_tune(&mut self, tune: Tune) {
        let t = tune.sanitized();
        self.speed = f64::from(t.speed);
        self.ratio = t.pitch_ratio();
    }

    #[cfg(test)]
    pub(crate) fn speed(&self) -> f64 {
        self.speed
    }

    /// 0,05 adımı dışında bir hız (vuruş eşleme); sonraki `set_tune` adımlı hıza döner.
    pub fn set_exact_speed(&mut self, speed: f64) {
        if speed.is_finite() {
            self.speed = speed.clamp(f64::from(SPEED_MIN), f64::from(SPEED_MAX));
        }
    }

    /// Her şeyi boşaltır (arama, kanal değişimi): yeni akış gibi başlar.
    pub fn reset(&mut self) {
        self.in_len = 0;
        self.in_abs0 = 0;
        self.pos = 0.0;
        self.nat = 0;
        self.primed = false;
        self.ola.fill(0.0);
        // Kübik yeniden örnekleme için bir geçmiş kare (sıfır) tutulur.
        self.s1[..self.ch].fill(0.0);
        self.s1_len = 1;
        self.rpos = 1.0;
        self.lag = 0.0;
    }

    /// Kaynaktan en çok bu kadar kare daha girilebilir.
    pub fn input_space(&self) -> usize {
        self.in_cap - self.in_len
    }

    /// Girilmiş ama henüz duyulmamış kaynak kareleri (konum düzeltmesi için).
    pub fn lag_source_frames(&self) -> f64 {
        self.lag.max(0.0)
    }

    /// Kaynak kareleri ekler; kabul edilen kare sayısını döndürür (boşluk yetmezse azdır).
    pub fn push(&mut self, input: &[f32]) -> usize {
        let ch = self.ch;
        let frames = (input.len() / ch).min(self.input_space());
        let inv = 1.0 / ch as f32;
        for f in 0..frames {
            let dst = (self.in_len + f) * ch;
            let src = &input[f * ch..(f + 1) * ch];
            for (d, v) in self.inb[dst..dst + ch].iter_mut().zip(src) {
                // Sonlu olmayan örnek benzerlik aramasını zehirlemesin.
                *d = if v.is_finite() { *v } else { 0.0 };
            }
            self.inm[self.in_len + f] = self.inb[dst..dst + ch].iter().sum::<f32>() * inv;
        }
        self.in_len += frames;
        self.lag += frames as f64;
        frames
    }

    /// Kaynak bitti: son pencereler dolsun diye girdi, eldeki sesin aynadaki yansımasıyla
    /// uzatılır. Sıfırla doldurmak yavaş çalmada parçanın sonunu kısardı. Girilen kare sayısı
    /// döner; yansıma yalnız dolgudur, ne kadarının çıkacağını çağıran sınırlar.
    pub fn push_mirrored_end(&mut self) -> usize {
        let (ch, have) = (self.ch, self.in_len);
        let frames = self.input_space();
        for f in 0..frames {
            let dst = have + f;
            // Yansıtılacak ses bir arama payından kısaysa vızıltı olur: sessizlik.
            if have < self.tol {
                self.inb[dst * ch..(dst + 1) * ch].fill(0.0);
                self.inm[dst] = 0.0;
                continue;
            }
            let k = f % (2 * have);
            let src = if k < have { have - 1 - k } else { k - have };
            self.inb.copy_within(src * ch..(src + 1) * ch, dst * ch);
            self.inm[dst] = self.inm[src];
        }
        self.in_len += frames;
        self.lag += frames as f64;
        frames
    }

    /// Hazır çıktıyı `out` içine yazar; yazılan kare sayısı döner.
    pub fn pull(&mut self, out: &mut [f32]) -> usize {
        let ch = self.ch;
        let want = out.len() / ch;
        let mut done = 0;
        while done < want {
            let i = self.rpos as usize;
            let identity = self.ratio == 1.0 && self.rpos.fract() == 0.0;
            let need = if identity { i + 1 } else { i + 3 };
            if self.s1_len < need {
                if !self.hop() {
                    break;
                }
                continue;
            }
            let dst = &mut out[done * ch..(done + 1) * ch];
            if identity {
                dst.copy_from_slice(&self.s1[i * ch..(i + 1) * ch]);
            } else {
                let t = (self.rpos - i as f64) as f32;
                for (c, d) in dst.iter_mut().enumerate() {
                    let p0 = self.s1[(i - 1) * ch + c];
                    let p1 = self.s1[i * ch + c];
                    let p2 = self.s1[(i + 1) * ch + c];
                    let p3 = self.s1[(i + 2) * ch + c];
                    // Catmull-Rom.
                    *d = p1
                        + 0.5
                            * t
                            * (p2 - p0
                                + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3
                                    + t * (3.0 * (p1 - p2) + p3 - p0)));
                }
            }
            self.rpos += self.ratio;
            done += 1;
        }
        // Tüketilen kareleri at (bir geçmiş kare kalır).
        let drop = (self.rpos as usize).saturating_sub(1).min(self.s1_len);
        if drop > 0 {
            self.s1.copy_within(drop * ch..self.s1_len * ch, 0);
            self.s1_len -= drop;
            self.rpos -= drop as f64;
        }
        self.lag -= done as f64 * self.speed;
        done
    }

    /// Bir WSOLA penceresi işler; girdi ya da çıktı alanı yetmezse `false`.
    fn hop(&mut self) -> bool {
        let (n, hs, tol, ch) = (self.n, self.hs, self.tol as i64, self.ch);
        if self.s1_len + hs > self.s1_cap {
            return false;
        }
        let p0 = self.pos.round() as i64;
        let lo = (p0 - tol).max(self.in_abs0).max(0);
        let hi = (p0 + tol).max(lo);
        let end = self.in_abs0 + self.in_len as i64;
        if end < hi + n as i64 || self.nat < self.in_abs0 || self.nat + hs as i64 > end {
            return false;
        }
        if !self.primed {
            // İlk pencere: önceki pencerenin sönen yarısı yerine girdinin başı (akış başı kısılmasın).
            let s = (self.nat - self.in_abs0) as usize;
            for f in 0..hs {
                let w = self.win[hs + f];
                for c in 0..ch {
                    self.ola[f * ch + c] = w * self.inb[(s + f) * ch + c];
                }
            }
            self.primed = true;
        }
        let t0 = (self.nat - self.in_abs0) as usize;
        let tmpl = &self.inm[t0..t0 + hs];
        let mut best = p0.clamp(lo, hi);
        let mut best_score = f32::NEG_INFINITY;
        let mut consider = |p: i64| {
            let c0 = (p - self.in_abs0) as usize;
            let cand = &self.inm[c0..c0 + hs];
            let (mut dot, mut en) = (0.0f32, 0.0f32);
            let mut k = 0;
            while k < hs {
                dot += cand[k] * tmpl[k];
                en += cand[k] * cand[k];
                k += STRIDE;
            }
            let score = dot / (en + 1e-9).sqrt();
            if score > best_score * (1.0 + 1e-6) + 1e-12 || best_score == f32::NEG_INFINITY {
                best_score = score;
                best = p;
            }
        };
        let centre = p0.clamp(lo, hi);
        consider(centre);
        for d in 1..=(hi - lo) {
            if centre + d <= hi {
                consider(centre + d);
            }
            if centre - d >= lo {
                consider(centre - d);
            }
        }
        let s = (best - self.in_abs0) as usize;
        for f in 0..hs {
            let w = self.win[f];
            for c in 0..ch {
                self.s1[(self.s1_len + f) * ch + c] =
                    self.ola[f * ch + c] + w * self.inb[(s + f) * ch + c];
            }
        }
        self.s1_len += hs;
        for f in 0..hs {
            let w = self.win[hs + f];
            for c in 0..ch {
                self.ola[f * ch + c] = w * self.inb[(s + hs + f) * ch + c];
            }
        }
        self.nat = best + hs as i64;
        self.pos += hs as f64 * self.speed / self.ratio;
        // Artık gerekmeyen girdiyi at.
        let keep = self.nat.min((self.pos.round() as i64 - tol).max(0));
        let drop = (keep - self.in_abs0).max(0) as usize;
        if drop > 0 {
            let drop = drop.min(self.in_len);
            self.inb.copy_within(drop * ch..self.in_len * ch, 0);
            self.inm.copy_within(drop..self.in_len, 0);
            self.in_len -= drop;
            self.in_abs0 += drop as i64;
        }
        true
    }
}

#[cfg(test)]
#[allow(clippy::chunks_exact_to_as_chunks)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn sine(freq: f32, secs: f32, ch: usize) -> Vec<f32> {
        let frames = (RATE as f32 * secs) as usize;
        let mut v = Vec::with_capacity(frames * ch);
        for i in 0..frames {
            let x = 0.5 * (2.0 * std::f32::consts::PI * freq * i as f32 / RATE as f32).sin();
            for _ in 0..ch {
                v.push(x);
            }
        }
        v
    }

    /// Motorun yaptığı gibi: dilim dilim girer, hazır olan çıkar.
    fn run(s: &mut TimeStretch, input: &[f32], ch: usize) -> Vec<f32> {
        let mut out = Vec::new();
        let mut buf = vec![0.0f32; 1024 * ch];
        for chunk in input.chunks(1024 * ch) {
            let mut rest = chunk;
            while !rest.is_empty() {
                let took = s.push(rest);
                rest = &rest[took * ch..];
                loop {
                    let n = s.pull(&mut buf);
                    out.extend_from_slice(&buf[..n * ch]);
                    if n == 0 {
                        break;
                    }
                }
                if took == 0 {
                    break;
                }
            }
        }
        out
    }

    /// Sıfır geçiş sayısından frekans (Hz).
    fn freq_of(mono: &[f32]) -> f32 {
        let mut crossings = 0usize;
        for w in mono.windows(2) {
            if w[0] <= 0.0 && w[1] > 0.0 {
                crossings += 1;
            }
        }
        crossings as f32 * RATE as f32 / mono.len() as f32
    }

    fn mid_third(v: &[f32]) -> &[f32] {
        &v[v.len() / 3..v.len() * 2 / 3]
    }

    #[test]
    fn tune_snaps_and_clamps() {
        assert_eq!(snap_speed(0.1), 0.5);
        assert_eq!(snap_speed(9.0), 2.0);
        assert_eq!(snap_speed(1.02), 1.0);
        assert_eq!(snap_speed(1.03), 1.05);
        assert_eq!(snap_speed(f32::NAN), 1.0);
        assert_eq!(snap_pitch(-9.0), -6.0);
        assert_eq!(snap_pitch(2.4), 2.0);
        assert!(Tune::default().is_identity());
        assert!(
            !Tune {
                speed: 1.05,
                ..Tune::default()
            }
            .is_identity()
        );
        assert!(
            !Tune {
                pitch_semitones: 1.0,
                ..Tune::default()
            }
            .is_identity()
        );
        // Ton korunmuyorsa hız tonu da taşır.
        let t = Tune {
            speed: 2.0,
            pitch_semitones: 0.0,
            preserve_pitch: false,
        };
        assert!((t.pitch_ratio() - 2.0).abs() < 1e-9);
    }

    #[test]
    fn speed_one_is_bit_exact_after_warm_up() {
        let mut s = TimeStretch::new(RATE, 2);
        s.set_tune(Tune::default());
        let input = sine(440.0, 1.0, 2);
        let out = run(&mut s, &input, 2);
        assert!(out.len() > input.len() / 2);
        let max_err = out
            .iter()
            .zip(&input)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(max_err < 1e-4, "{max_err}");
    }

    #[test]
    fn faster_speed_shortens_the_track_but_keeps_the_pitch() {
        let mut s = TimeStretch::new(RATE, 1);
        s.set_tune(Tune {
            speed: 1.5,
            ..Tune::default()
        });
        let input = sine(440.0, 3.0, 1);
        let out = run(&mut s, &input, 1);
        let ratio = out.len() as f32 / input.len() as f32;
        assert!((ratio - 1.0 / 1.5).abs() < 0.04, "{ratio}");
        let f = freq_of(mid_third(&out));
        assert!((f - 440.0).abs() < 440.0 * 0.03, "{f}");
    }

    #[test]
    fn slower_speed_lengthens_the_track_but_keeps_the_pitch() {
        let mut s = TimeStretch::new(RATE, 1);
        s.set_tune(Tune {
            speed: 0.5,
            ..Tune::default()
        });
        let input = sine(440.0, 2.0, 1);
        let out = run(&mut s, &input, 1);
        let ratio = out.len() as f32 / input.len() as f32;
        assert!((ratio - 2.0).abs() < 0.12, "{ratio}");
        let f = freq_of(mid_third(&out));
        assert!((f - 440.0).abs() < 440.0 * 0.03, "{f}");
    }

    #[test]
    fn pitch_shift_changes_the_pitch_but_not_the_length() {
        let mut s = TimeStretch::new(RATE, 1);
        s.set_tune(Tune {
            speed: 1.0,
            pitch_semitones: 6.0,
            preserve_pitch: true,
        });
        let input = sine(440.0, 3.0, 1);
        let out = run(&mut s, &input, 1);
        let ratio = out.len() as f32 / input.len() as f32;
        assert!((ratio - 1.0).abs() < 0.04, "{ratio}");
        let expected = 440.0 * 2f32.powf(6.0 / 12.0);
        let f = freq_of(mid_third(&out));
        assert!((f - expected).abs() < expected * 0.03, "{f} vs {expected}");

        s.reset();
        s.set_tune(Tune {
            speed: 1.0,
            pitch_semitones: -6.0,
            preserve_pitch: true,
        });
        let out = run(&mut s, &input, 1);
        let expected = 440.0 * 2f32.powf(-6.0 / 12.0);
        let f = freq_of(mid_third(&out));
        assert!((f - expected).abs() < expected * 0.03, "{f} vs {expected}");
    }

    #[test]
    fn without_pitch_preservation_speed_moves_the_pitch() {
        let mut s = TimeStretch::new(RATE, 1);
        s.set_tune(Tune {
            speed: 2.0,
            pitch_semitones: 0.0,
            preserve_pitch: false,
        });
        let input = sine(300.0, 3.0, 1);
        let out = run(&mut s, &input, 1);
        let ratio = out.len() as f32 / input.len() as f32;
        assert!((ratio - 0.5).abs() < 0.04, "{ratio}");
        let f = freq_of(mid_third(&out));
        assert!((f - 600.0).abs() < 600.0 * 0.03, "{f}");
    }

    #[test]
    fn channels_stay_separate_and_output_is_bounded() {
        let mut s = TimeStretch::new(RATE, 2);
        s.set_tune(Tune {
            speed: 1.3,
            pitch_semitones: 2.0,
            preserve_pitch: true,
        });
        let left = sine(330.0, 2.0, 1);
        let mut input = Vec::new();
        for x in &left {
            input.push(*x);
            input.push(0.0);
        }
        let out = run(&mut s, &input, 2);
        assert!(out.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
        let right_peak = out
            .chunks_exact(2)
            .map(|f| f[1].abs())
            .fold(0.0f32, f32::max);
        assert_eq!(right_peak, 0.0);
        let left_peak = out
            .chunks_exact(2)
            .map(|f| f[0].abs())
            .fold(0.0f32, f32::max);
        assert!(left_peak > 0.3);
    }

    #[test]
    fn lag_tracks_the_unheard_source_frames() {
        let mut s = TimeStretch::new(RATE, 2);
        s.set_tune(Tune {
            speed: 1.5,
            ..Tune::default()
        });
        assert_eq!(s.lag_source_frames(), 0.0);
        let input = sine(440.0, 1.0, 2);
        let out = run(&mut s, &input, 2);
        let heard_source = out.len() as f64 / 2.0 * 1.5;
        let lag = s.lag_source_frames();
        assert!(
            (heard_source + lag - (input.len() / 2) as f64).abs() < 8.0,
            "{heard_source} {lag}"
        );
        assert!(lag < 6_000.0, "latency stays small: {lag}");
    }

    #[test]
    fn reset_starts_a_fresh_stream() {
        let mut s = TimeStretch::new(RATE, 2);
        s.set_tune(Tune {
            speed: 1.2,
            ..Tune::default()
        });
        let input = sine(440.0, 0.5, 2);
        let a = run(&mut s, &input, 2);
        s.reset();
        let b = run(&mut s, &input, 2);
        assert_eq!(a, b);
    }

    #[test]
    fn non_finite_input_is_silenced_not_propagated() {
        let mut t = TimeStretch::new(48_000, 2);
        t.set_tune(Tune {
            speed: 1.5,
            pitch_semitones: 0.0,
            preserve_pitch: true,
        });
        let mut input = vec![0.2f32; 2 * 4096];
        input[100] = f32::NAN;
        input[2000] = f32::INFINITY;
        let mut out = vec![0.0f32; 2 * 4096];
        let mut total = 0;
        let n = t.push(&input);
        assert!(n > 0);
        for _ in 0..4 {
            total += t.pull(&mut out);
            assert!(out.iter().all(|x| x.is_finite()));
        }
        assert!(total > 0);
    }
}
