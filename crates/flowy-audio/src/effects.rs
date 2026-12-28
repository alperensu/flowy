//! Ses efektleri: su altı, lo-fi, telefon, yankı, reverb ve koro; tek bir güç değeriyle.
//!
//! The effect list, the filter corners (underwater, lo-fi, telephone) and the echo and chorus
//! delays follow Rustify's `eq.rs` (https://github.com/Davidonchik/rustify), MIT License,
//! Copyright (c) 2026 Rustify contributors; the processor itself is written for Flowy. The
//! reverb is the public-domain Freeverb layout. See THIRD_PARTY_NOTICES.md.
//!
//! Karışımın sonunda, ekolayzerin sınırlayıcısından önce çalışır: çıkışın tavanını o korur.
//! Kapalıyken ve geçiş bitince tampona dokunulmaz. Efekt değişince eski efekt 30 ms'de söner,
//! bellekler temizlenir, yenisi 30 ms'de açılır. Gecikme hatları ilk efekt seçilince (komut
//! işlenirken) ayrılır; `process` bellek ayırmaz. İkiden fazla kanalda ilk iki kanal işlenir.

use serde::{Deserialize, Serialize};

/// Efekt türü. Sıra arayüzdeki sıradır; kayıtta adı yazılır.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    #[default]
    Off,
    Underwater,
    LoFi,
    Phone,
    Echo,
    Reverb,
    Chorus,
}

impl EffectKind {
    pub const ALL: [EffectKind; 7] = [
        EffectKind::Off,
        EffectKind::Underwater,
        EffectKind::LoFi,
        EffectKind::Phone,
        EffectKind::Echo,
        EffectKind::Reverb,
        EffectKind::Chorus,
    ];

    /// Aralık dışı: kapalı.
    pub fn from_index(i: i64) -> EffectKind {
        usize::try_from(i)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
            .unwrap_or_default()
    }

    pub fn index(self) -> u8 {
        self as u8
    }
}

/// Başlangıç gücü.
pub const EFFECT_AMOUNT_DEFAULT: f32 = 0.5;

/// Seçili efekt ve gücü (0..1; 0 işlenmemiş ses).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effect {
    pub kind: EffectKind,
    pub amount: f32,
}

impl Default for Effect {
    fn default() -> Self {
        Effect {
            kind: EffectKind::Off,
            amount: EFFECT_AMOUNT_DEFAULT,
        }
    }
}

impl Effect {
    pub fn is_off(&self) -> bool {
        self.kind == EffectKind::Off
    }

    pub fn sanitized(self) -> Effect {
        Effect {
            kind: self.kind,
            amount: if self.amount.is_finite() {
                self.amount.clamp(0.0, 1.0)
            } else {
                EFFECT_AMOUNT_DEFAULT
            },
        }
    }
}

/// Efekt değişiminde sönme ve açılma süresi.
const SWITCH_SECS: f32 = 0.030;
/// Güç kaydırıcısı 0'dan 1'e bu sürede varır.
const AMOUNT_SECS: f32 = 0.080;
/// Güç değişirken süzgeç katsayıları bu kadar karede bir yenilenir.
const COEF_FRAMES: u32 = 16;
/// Girişte kabul edilen en büyük genlik (bozuk dosya gecikme hattını şişirmesin).
const INPUT_LIMIT: f32 = 8.0;

const ECHO_SECS: f32 = 0.24;
const CHORUS_SECS: f32 = 0.014;
const CHORUS_DEPTH_SECS: f32 = 0.003;
const CHORUS_HZ: f32 = 0.55;
const LOFI_HZ: f32 = 11_025.0;
const LOFI_STEPS: f32 = 96.0;

/// Freeverb ayarları, 44,1 kHz'de kare.
const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
/// Sağ kanalın hatları bu kadar uzundur (stereo genişlik).
const SPREAD: usize = 23;

#[inline]
fn flush(x: f32) -> f32 {
    // Denormal sayılar yavaş işlenir; duyulmayan kuyruk kesin sıfır olur.
    if x.abs() < 1e-15 { 0.0 } else { x }
}

/// Dairesel gecikme hattı.
#[derive(Default)]
struct Line {
    buf: Vec<f32>,
    at: usize,
}

impl Line {
    fn new(len: usize) -> Line {
        Line {
            buf: vec![0.0; len.max(2)],
            at: 0,
        }
    }

    fn clear(&mut self) {
        self.buf.fill(0.0);
    }

    /// En eski örnek (tam hat boyu gecikme).
    #[inline]
    fn oldest(&self) -> f32 {
        self.buf[self.at]
    }

    #[inline]
    fn push(&mut self, x: f32) {
        self.buf[self.at] = flush(x);
        self.at += 1;
        if self.at == self.buf.len() {
            self.at = 0;
        }
    }

    /// `delay` kare önceki değer, doğrusal ara değerle (1 <= delay <= boy - 1).
    #[inline]
    fn read(&self, delay: f32) -> f32 {
        let len = self.buf.len();
        let delay = delay.clamp(1.0, (len - 1) as f32);
        let whole = delay as usize;
        let frac = delay - whole as f32;
        let i = (self.at + len - whole) % len;
        let j = (i + len - 1) % len;
        self.buf[i] * (1.0 - frac) + self.buf[j] * frac
    }
}

/// İkinci derece süzgeç (RBJ, Q = 0,707).
#[derive(Clone, Copy, Default)]
struct Coefs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Coefs {
    fn new(rate: f32, hz: f32, high: bool) -> Coefs {
        let w = std::f64::consts::TAU * f64::from(hz.min(rate * 0.45)) / f64::from(rate);
        let (sin, cos) = w.sin_cos();
        let alpha = sin * std::f64::consts::FRAC_1_SQRT_2;
        let a0 = 1.0 + alpha;
        let b1 = if high { -(1.0 + cos) } else { 1.0 - cos };
        Coefs {
            b0: b1.abs() / 2.0 / a0,
            b1: b1 / a0,
            b2: b1.abs() / 2.0 / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    z1: f64,
    z2: f64,
}

impl Biquad {
    #[inline]
    fn run(&mut self, c: &Coefs, x: f64) -> f64 {
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2;
        self.z2 = c.b2 * x - c.a2 * y;
        y
    }

    fn flush(&mut self) {
        if self.z1.abs() < 1e-15 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-15 {
            self.z2 = 0.0;
        }
    }
}

/// Bir kanalın belleği.
#[derive(Default)]
struct Side {
    filters: [Biquad; 2],
    hold: f32,
    delay: Line,
    combs: [Line; 8],
    damp: [f32; 8],
    allpasses: [Line; 4],
}

impl Side {
    fn new(rate: f32, spread: usize) -> Side {
        let scaled = |n: usize| ((n + spread) as f32 * rate / 44_100.0).round() as usize;
        Side {
            delay: Line::new((rate * ECHO_SECS).ceil() as usize + 4),
            combs: COMBS.map(|n| Line::new(scaled(n))),
            allpasses: ALLPASSES.map(|n| Line::new(scaled(n))),
            ..Side::default()
        }
    }

    fn clear(&mut self) {
        self.filters = Default::default();
        self.hold = 0.0;
        self.damp = [0.0; 8];
        self.delay.clear();
        self.combs.iter_mut().for_each(Line::clear);
        self.allpasses.iter_mut().for_each(Line::clear);
    }

    #[inline]
    fn reverb(&mut self, x: f32, feedback: f32) -> f32 {
        const DAMP: f32 = 0.3;
        let mut out = 0.0;
        for (line, damp) in self.combs.iter_mut().zip(&mut self.damp) {
            let y = line.oldest();
            *damp = flush(y * (1.0 - DAMP) + *damp * DAMP);
            line.push(x + *damp * feedback);
            out += y;
        }
        for line in &mut self.allpasses {
            let y = line.oldest();
            line.push(out + y * 0.5);
            out = y - out;
        }
        out
    }
}

pub struct Effects {
    ch: usize,
    rate: f32,
    want: Effect,
    /// Şu an duyulan efekt; `want` ile farklıysa önce söner.
    active: EffectKind,
    /// Efekt değişim kazancı 0..1.
    gain: f32,
    amount: f32,
    coefs: [Coefs; 2],
    coef_wait: u32,
    /// Koro salınımı (dik iki bileşen: sol ve sağ kanalın fazı).
    lfo: (f32, f32),
    lfo_step: (f32, f32),
    /// Lo-fi örnek tutma sayacı.
    hold_phase: f32,
    /// Boşsa efekt hiç seçilmedi.
    sides: Vec<Side>,
}

impl Effects {
    pub fn new(rate: u32, channels: usize) -> Self {
        let mut e = Effects {
            ch: channels.max(1),
            rate: 48_000.0,
            want: Effect::default(),
            active: EffectKind::Off,
            gain: 0.0,
            amount: EFFECT_AMOUNT_DEFAULT,
            coefs: Default::default(),
            coef_wait: 0,
            lfo: (0.0, 1.0),
            lfo_step: (0.0, 1.0),
            hold_phase: 1.0,
            sides: Vec::new(),
        };
        e.set_format(rate, channels);
        e
    }

    pub fn set_format(&mut self, rate: u32, channels: usize) {
        self.ch = channels.max(1);
        self.rate = rate.max(8_000) as f32;
        self.lfo_step = (std::f32::consts::TAU * CHORUS_HZ / self.rate).sin_cos();
        self.sides.clear();
        self.allocate();
        self.reset();
    }

    /// Komut işlenirken çağrılır (ses yolunda değil): gecikme hatları gerekiyorsa ayrılır.
    pub fn set(&mut self, effect: Effect) {
        self.want = effect.sanitized();
        self.allocate();
        if self.gain == 0.0 {
            self.amount = self.want.amount;
        }
        self.coef_wait = 0;
    }

    pub fn effect(&self) -> Effect {
        self.want
    }

    fn allocate(&mut self) {
        if self.sides.is_empty() && !self.want.is_off() {
            self.sides
                .extend((0..self.ch.min(2)).map(|i| Side::new(self.rate, i * SPREAD)));
        }
    }

    /// Kuyruk boşaltıldı (atlama, elle şarkı değiştirme, durdurma): eski sesin kuyruğu yeni
    /// yere sızmaz. Çıkış zaten kesildiği için efekt tam güçle sürer.
    pub fn reset(&mut self) {
        let used = self.active != EffectKind::Off || self.gain != 0.0;
        self.active = self.want.kind;
        self.gain = if self.want.is_off() { 0.0 } else { 1.0 };
        self.amount = self.want.amount;
        self.coef_wait = 0;
        if used {
            self.clear();
        }
    }

    fn clear(&mut self) {
        self.sides.iter_mut().for_each(Side::clear);
        self.hold_phase = 1.0;
    }

    /// Kapalı ve geçiş bitti: tampona dokunulmaz.
    pub fn is_bypassed(&self) -> bool {
        self.active == EffectKind::Off && self.want.is_off()
    }

    fn update_coefs(&mut self) {
        let (first, second) = match self.active {
            // Güç arttıkça su derinleşir: 2400 Hz'den 320 Hz'e.
            EffectKind::Underwater => {
                let c = Coefs::new(
                    self.rate,
                    2_400.0 * (320.0f32 / 2_400.0).powf(self.amount),
                    false,
                );
                (c, c)
            }
            EffectKind::Phone => (
                Coefs::new(self.rate, 320.0, true),
                Coefs::new(self.rate, 3_200.0, false),
            ),
            EffectKind::LoFi => (Coefs::new(self.rate, 3_400.0, false), Coefs::default()),
            _ => return,
        };
        self.coefs = [first, second];
    }

    /// Efekt değişim kazancını bir kare ilerletir; sönme bitince yeni efekte geçer.
    #[inline]
    fn advance(&mut self, gain_step: f32, amount_step: f32) {
        if self.active != self.want.kind {
            self.gain = (self.gain - gain_step).max(0.0);
            if self.gain == 0.0 {
                self.active = self.want.kind;
                self.amount = self.want.amount;
                self.coef_wait = 0;
                self.clear();
            }
        } else if self.gain < 1.0 && self.active != EffectKind::Off {
            self.gain = (self.gain + gain_step).min(1.0);
        }
        if self.amount != self.want.amount && self.active == self.want.kind {
            let d = self.want.amount - self.amount;
            self.amount = if d.abs() <= amount_step {
                self.coef_wait = 0;
                self.want.amount
            } else {
                self.amount + amount_step.copysign(d)
            };
        }
        if self.coef_wait == 0 {
            self.update_coefs();
            self.coef_wait = if self.amount == self.want.amount {
                u32::MAX
            } else {
                COEF_FRAMES
            };
        } else if self.coef_wait != u32::MAX {
            self.coef_wait -= 1;
        }
    }

    /// Sonraki şarkı motor dışında yüklenebilir. Bitişi geciktirmeden yankıyı söndür.
    pub(crate) fn fade_end(&self, buf: &mut [f32], remaining: usize) {
        if !matches!(self.active, EffectKind::Echo | EffectKind::Reverb) || self.amount == 0.0 {
            return;
        }
        let fade = (self.rate * 0.03).round().max(1.0) as usize;
        for (i, frame) in buf.chunks_exact_mut(self.ch).rev().enumerate() {
            let left = remaining + i;
            if left >= fade {
                break;
            }
            let gain = left as f32 / fade as f32;
            for sample in frame {
                *sample *= gain;
            }
        }
    }

    /// `buf` aralıklı kareler (tam kare sayısı).
    pub fn process(&mut self, buf: &mut [f32]) {
        if self.is_bypassed() || self.sides.is_empty() {
            return;
        }
        let gain_step = 1.0 / (self.rate * SWITCH_SECS);
        let amount_step = 1.0 / (self.rate * AMOUNT_SECS);
        let hold_step = (LOFI_HZ / self.rate).min(1.0);
        let n = self.sides.len();
        for frame in buf.chunks_exact_mut(self.ch) {
            self.advance(gain_step, amount_step);
            if self.active == EffectKind::Off {
                // Sönme bu dilimin içinde bitti; kalan kareler olduğu gibi geçer.
                break;
            }
            let mut dry = [0.0f32; 2];
            for (d, x) in dry.iter_mut().zip(frame.iter()).take(n) {
                *d = if x.is_finite() {
                    x.clamp(-INPUT_LIMIT, INPUT_LIMIT)
                } else {
                    0.0
                };
            }
            let a = self.amount;
            // Tamamen değişen efektlerde orta güç de belirgin olsun.
            let blend = 1.0 - (1.0 - a) * (1.0 - a);
            let mid = if n == 2 {
                (dry[0] + dry[1]) * 0.5
            } else {
                dry[0]
            };
            let sample_now = if self.active == EffectKind::LoFi {
                self.hold_phase += hold_step;
                let now = self.hold_phase >= 1.0;
                if now {
                    self.hold_phase -= 1.0;
                }
                now
            } else {
                false
            };
            if self.active == EffectKind::Chorus {
                let (s, c) = self.lfo;
                let (ds, dc) = self.lfo_step;
                self.lfo = (s * dc + c * ds, c * dc - s * ds);
            }
            for (i, side) in self.sides.iter_mut().enumerate() {
                let x = dry[i];
                // Etkin efektin tam çıkışı; değişim kazancı kuru sesle arasında gezinir.
                let y = match self.active {
                    EffectKind::Off => x,
                    EffectKind::Underwater => {
                        let y = side.filters[0].run(&self.coefs[0], f64::from(x));
                        let y = side.filters[1].run(&self.coefs[1], y) as f32;
                        x + (y - x) * (a * 5.0).min(1.0)
                    }
                    EffectKind::LoFi => {
                        let y = side.filters[0].run(&self.coefs[0], f64::from(x)) as f32;
                        if sample_now {
                            side.hold = (y * LOFI_STEPS).round() / LOFI_STEPS;
                        }
                        x + (side.hold - x) * blend
                    }
                    EffectKind::Phone => {
                        let y = side.filters[0].run(&self.coefs[0], f64::from(mid));
                        let y = side.filters[1].run(&self.coefs[1], y) as f32;
                        let y = (y * (1.2 + a)).tanh() * 0.78;
                        x + (y - x) * blend
                    }
                    EffectKind::Echo => {
                        let d = side.delay.read(self.rate * ECHO_SECS);
                        side.delay.push(x + d * (0.15 + 0.4 * a));
                        x + d * (0.75 * a)
                    }
                    EffectKind::Reverb => {
                        let wet = side.reverb(mid * 0.03, 0.80 + 0.14 * a);
                        x * (1.0 - 0.3 * a) + wet * (1.5 * a)
                    }
                    EffectKind::Chorus => {
                        let lfo = if i == 0 { self.lfo.0 } else { self.lfo.1 };
                        let d = side
                            .delay
                            .read(self.rate * (CHORUS_SECS + CHORUS_DEPTH_SECS * lfo));
                        side.delay.push(x);
                        x * (1.0 - 0.4 * a) + d * (0.7 * a)
                    }
                };
                frame[i] = x + (y - x) * self.gain;
            }
        }
        for side in &mut self.sides {
            side.filters.iter_mut().for_each(Biquad::flush);
        }
        // Salınımın boyu yuvarlama hatasıyla kaymasın.
        let len = (self.lfo.0 * self.lfo.0 + self.lfo.1 * self.lfo.1).sqrt();
        self.lfo = (self.lfo.0 / len, self.lfo.1 / len);
    }
}

#[cfg(test)]
#[allow(clippy::chunks_exact_to_as_chunks)]
mod tests {
    use super::*;

    fn tone(rate: u32, ch: usize, hz: f32, amp: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let x = amp * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin();
                std::iter::repeat_n(x, ch)
            })
            .collect()
    }

    fn on(kind: EffectKind, amount: f32) -> Effect {
        Effect { kind, amount }
    }

    fn peak(b: &[f32]) -> f32 {
        b.iter().fold(0.0, |m, x| m.max(x.abs()))
    }

    fn effects() -> impl Iterator<Item = EffectKind> {
        EffectKind::ALL.into_iter().skip(1)
    }

    #[test]
    fn off_never_touches_the_buffer_and_holds_no_memory() {
        let mut e = Effects::new(48_000, 2);
        let mut input = tone(48_000, 2, 440.0, 1.4, 4_800);
        input[7] = f32::NAN;
        let mut buf = input.clone();
        e.process(&mut buf);
        assert!(
            buf.iter()
                .zip(&input)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        assert!(e.is_bypassed() && e.sides.is_empty());
    }

    #[test]
    fn every_effect_is_heard_and_turning_it_off_is_exact_again() {
        for kind in effects() {
            let mut e = Effects::new(48_000, 2);
            e.set(on(kind, 0.6));
            let input = tone(48_000, 2, 5_000.0, 0.5, 24_000);
            let mut buf = input.clone();
            for part in buf.chunks_mut(2 * 256) {
                e.process(part);
            }
            let diff = buf
                .iter()
                .zip(&input)
                .fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
            assert!(diff > 0.05, "{kind:?} {diff}");
            e.set(Effect::default());
            // 30 ms = 1440 kare.
            let mut fade = tone(48_000, 2, 5_000.0, 0.5, 1_500);
            for part in fade.chunks_mut(2 * 64) {
                e.process(part);
            }
            assert!(e.is_bypassed(), "{kind:?}");
            let mut buf = input.clone();
            e.process(&mut buf);
            assert_eq!(buf, input, "{kind:?}");
        }
    }

    #[test]
    fn zero_strength_is_the_dry_sound() {
        for kind in effects() {
            let mut e = Effects::new(44_100, 2);
            e.set(on(kind, 0.0));
            let input = tone(44_100, 2, 700.0, 0.5, 8_000);
            let mut buf = input.clone();
            e.process(&mut buf);
            for (a, b) in buf.iter().zip(&input) {
                assert!((a - b).abs() < 1e-6, "{kind:?}");
            }
        }
    }

    #[test]
    fn output_is_finite_bounded_and_dies_out_in_silence_at_every_format() {
        for rate in [44_100, 48_000, 96_000] {
            for ch in [1usize, 2] {
                for kind in effects() {
                    for amount in [0.3, 1.0] {
                        let mut e = Effects::new(rate, ch);
                        e.set(on(kind, amount));
                        let mut buf = tone(rate, ch, 220.0, 1.0, rate as usize * 2);
                        buf[10] = f32::NAN;
                        buf[501] = f32::INFINITY;
                        buf[1_003] = f32::MAX;
                        e.process(&mut buf);
                        let p = peak(&buf);
                        assert!(buf.iter().all(|x| x.is_finite()));
                        assert!(p < 8.5 && p > 0.05, "{kind:?} {rate} {ch} {p}");
                        let later = peak(&buf[buf.len() / 2..]);
                        assert!(later < 3.0, "{kind:?} {rate} {ch} {later}");
                        // En uzun kuyruk (reverb, tam güç) 12 saniyede duyulmaz olur ve
                        // sonunda bellekte denormal kalmaz.
                        let mut quiet = vec![0.0f32; rate as usize * ch * 12];
                        e.process(&mut quiet);
                        let tail = peak(&quiet[quiet.len() - rate as usize / 10..]);
                        assert!(tail < 1e-4, "{kind:?} {rate} {ch} {tail}");
                        let bad = |l: &Line| l.buf.iter().any(|x| *x != 0.0 && !x.is_normal());
                        assert!(e.sides.iter().all(|s| {
                            !bad(&s.delay)
                                && !s.combs.iter().any(bad)
                                && !s.allpasses.iter().any(bad)
                        }));
                    }
                }
            }
        }
    }

    #[test]
    fn the_limiter_after_the_effects_works_with_the_equalizer_off() {
        for rate in [44_100, 96_000] {
            for kind in effects() {
                let mut e = Effects::new(rate, 2);
                let mut eq = crate::eq::Equalizer::new(rate, 2);
                assert!(eq.is_bypassed());
                e.set(on(kind, 1.0));
                let mut buf = tone(rate, 2, 220.0, 1.0, rate as usize * 2);
                for part in buf.chunks_mut(2 * 1_024) {
                    e.process(part);
                    eq.process(part);
                }
                assert!(peak(&buf) <= 1.0, "{kind:?} {rate} {}", peak(&buf));
            }
        }
    }

    #[test]
    fn switching_and_moving_the_slider_do_not_click() {
        // 100 Hz, 0,4: ardışık iki örnek arası en çok ~0,0052.
        let rate = 48_000;
        let smooth = [
            EffectKind::Underwater,
            EffectKind::Echo,
            EffectKind::Reverb,
            EffectKind::Chorus,
            EffectKind::Phone,
        ];
        for from in smooth {
            for to in smooth.into_iter().chain([EffectKind::Off]) {
                let mut e = Effects::new(rate, 1);
                e.set(on(from, 0.8));
                let mut buf = tone(rate, 1, 100.0, 0.4, 72_000);
                let mut last = 0.0f32;
                for (i, part) in buf.chunks_mut(256).enumerate() {
                    if i == 150 {
                        e.set(on(to, 0.4));
                    }
                    if i == 200 {
                        e.set(on(to, 1.0));
                    }
                    e.process(part);
                    for x in part.iter() {
                        assert!((x - last).abs() < 0.03, "{from:?} -> {to:?} dilim {i}");
                        last = *x;
                    }
                }
            }
        }
    }

    #[test]
    fn the_last_30_ms_fade_without_adding_frames_or_touching_bypassed_audio() {
        for kind in [EffectKind::Echo, EffectKind::Reverb, EffectKind::Off] {
            let mut e = Effects::new(48_000, 2);
            e.set(on(kind, 1.0));
            e.reset();
            let mut buf = vec![1.0; 2 * 1_920];
            let (first, last) = buf.split_at_mut(2 * 960);
            e.fade_end(first, 960);
            e.fade_end(last, 0);
            if kind == EffectKind::Off {
                assert!(buf.iter().all(|&x| x == 1.0));
            } else {
                assert_eq!(buf[2 * 479], 1.0);
                assert_eq!(buf[2 * 1_199], 0.5);
                assert_eq!(&buf[buf.len() - 2..], &[0.0, 0.0]);
            }
        }
    }

    #[test]
    fn a_reset_leaves_no_tail_of_the_previous_sound() {
        for kind in effects() {
            let mut e = Effects::new(48_000, 2);
            e.set(on(kind, 1.0));
            let mut buf = tone(48_000, 2, 300.0, 0.8, 48_000);
            e.process(&mut buf);
            e.reset();
            let mut quiet = vec![0.0f32; 48_000];
            e.process(&mut quiet);
            assert_eq!(peak(&quiet), 0.0, "{kind:?}");
            assert_eq!(e.gain, 1.0, "efekt sürer");
        }
    }

    #[test]
    fn processing_never_reallocates_the_lines() {
        let mut e = Effects::new(48_000, 2);
        e.set(on(EffectKind::Echo, 0.5));
        let at = |e: &Effects| -> Vec<(usize, usize)> {
            e.sides
                .iter()
                .flat_map(|s| {
                    s.combs
                        .iter()
                        .chain(&s.allpasses)
                        .chain([&s.delay])
                        .map(|l| (l.buf.as_ptr() as usize, l.buf.capacity()))
                })
                .collect()
        };
        let before = at(&e);
        assert_eq!(before.len(), 26);
        for kind in EffectKind::ALL {
            e.set(on(kind, 0.7));
            e.process(&mut tone(48_000, 2, 300.0, 0.5, 9_600));
        }
        assert_eq!(at(&e), before);
    }

    #[test]
    fn surround_devices_keep_their_other_channels() {
        let mut e = Effects::new(48_000, 6);
        e.set(on(EffectKind::Reverb, 1.0));
        let mut buf = tone(48_000, 6, 300.0, 0.5, 4_800);
        let input = buf.clone();
        e.process(&mut buf);
        for (a, b) in buf.chunks_exact(6).zip(input.chunks_exact(6)) {
            assert_eq!(a[2..], b[2..]);
        }
    }

    #[test]
    fn stored_values_are_checked() {
        for k in EffectKind::ALL {
            assert_eq!(EffectKind::from_index(i64::from(k.index())), k);
        }
        assert_eq!(EffectKind::from_index(-1), EffectKind::Off);
        assert_eq!(EffectKind::from_index(99), EffectKind::Off);
        let bad = on(EffectKind::Echo, f32::NAN).sanitized();
        assert_eq!(bad.amount, EFFECT_AMOUNT_DEFAULT);
        assert_eq!(on(EffectKind::Echo, 7.0).sanitized().amount, 1.0);
        let text = serde_json::to_string(&on(EffectKind::LoFi, 0.5)).unwrap();
        assert_eq!(text, r#"{"kind":"lo_fi","amount":0.5}"#);
    }
}
