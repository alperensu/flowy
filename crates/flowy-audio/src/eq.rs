//! 10-band graphic equalizer with preamp and a soft limiter.
//!
//! Bands sit at octave centres from 31 Hz to 16 kHz. The eight inner bands are RBJ peaking
//! filters (one octave wide); the outer two are RBJ shelves whose corner is moved inwards
//! (31 Hz × 2.5 and 16 kHz ÷ 2.5) so that the nominal frequency sits on the shelf plateau:
//! a +12 dB setting gives at least +11.5 dB at 31 Hz and at 16 kHz (44.1–96 kHz output).
//!
//! Parameter changes are smoothed in dB per 32-frame block (no zipper noise). When every
//! band and the preamp are at 0 dB (and the smoothers and the limiter have settled) the
//! equalizer is bypassed: `process` returns without touching the buffer.

use serde::{Deserialize, Serialize};

pub const EQ_BANDS: usize = 10;
/// Nominal band frequencies (Hz).
pub const EQ_FREQUENCIES_HZ: [f32; EQ_BANDS] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];
pub const BAND_GAIN_MIN_DB: f32 = -12.0;
pub const BAND_GAIN_MAX_DB: f32 = 12.0;
pub const PREAMP_MIN_DB: f32 = -12.0;
pub const PREAMP_MAX_DB: f32 = 6.0;
/// Preset id of the user's own curve.
pub const CUSTOM_PRESET_ID: &str = "ozel";
/// Display name of the user's own curve.
pub const CUSTOM_PRESET_NAME: &str = "Özel";
/// Preset id of the flat curve (the default).
pub const FLAT_PRESET_ID: &str = "duz";

/// Peaking band width in octaves (digital, RBJ bandwidth form).
const PEAK_BW_OCT: f64 = 1.0;
const LOW_SHELF_CORNER_MULT: f64 = 2.5;
const HIGH_SHELF_CORNER_DIV: f64 = 2.5;
/// Filters whose corner lands at or above this fraction of the sample rate are left out.
const MAX_CORNER_FRACTION: f64 = 0.45;
/// Frames per coefficient update while smoothing.
const SUB_BLOCK: usize = 32;
/// Smoothing speed: a full 24 dB sweep takes 60 ms.
const SLEW_DB_PER_MS: f64 = 0.4;
/// Soft limiter: unity below the knee, approaches the ceiling asymptotically above it.
const LIMIT_KNEE: f64 = 0.85;
const LIMIT_CEILING: f64 = 0.98;
const LIMIT_RELEASE_MS: f64 = 200.0;
const DENORMAL: f64 = 1e-25;
/// Filter memory below this (−140 dBFS) counts as decayed: the bypass may engage.
const STATE_QUIET: f64 = 1e-7;
/// Output never exceeds this, also when flat (crossfades can sum above full scale).
const FULL_SCALE: f64 = 1.0;

/// The DSP-relevant part of the settings (gains in dB).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqParams {
    pub preamp_db: f32,
    pub gains_db: [f32; EQ_BANDS],
}

impl Default for EqParams {
    fn default() -> Self {
        EqParams::FLAT
    }
}

impl EqParams {
    pub const FLAT: EqParams = EqParams {
        preamp_db: 0.0,
        gains_db: [0.0; EQ_BANDS],
    };

    /// Clamps to the allowed ranges; NaN becomes 0 dB.
    pub fn sanitized(mut self) -> EqParams {
        self.preamp_db = clamp_db(self.preamp_db, PREAMP_MIN_DB, PREAMP_MAX_DB);
        for g in &mut self.gains_db {
            *g = clamp_db(*g, BAND_GAIN_MIN_DB, BAND_GAIN_MAX_DB);
        }
        self
    }

    pub fn is_flat(&self) -> bool {
        self.preamp_db == 0.0 && self.gains_db.iter().all(|g| *g == 0.0)
    }
}

fn clamp_db(v: f32, lo: f32, hi: f32) -> f32 {
    if v.is_finite() { v.clamp(lo, hi) } else { 0.0 }
}

/// Persisted equalizer state (what the UI shows).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqSettings {
    pub enabled: bool,
    /// A preset id from [`EQ_PRESETS`] or [`CUSTOM_PRESET_ID`].
    pub preset: String,
    pub preamp_db: f32,
    pub gains_db: [f32; EQ_BANDS],
    /// The user's own ("Özel") curve, kept while a built-in preset is selected; saved in the
    /// same record so the two can never disagree.
    pub custom: EqParams,
}

impl Default for EqSettings {
    fn default() -> Self {
        EqSettings {
            enabled: false,
            preset: FLAT_PRESET_ID.to_string(),
            preamp_db: 0.0,
            gains_db: [0.0; EQ_BANDS],
            custom: EqParams::FLAT,
        }
    }
}

impl EqSettings {
    /// Enabled settings holding a built-in preset's curve (custom curve: flat); `None` for
    /// an unknown id.
    pub fn from_preset(id: &str) -> Option<EqSettings> {
        let p = find_preset(id)?;
        Some(EqSettings {
            enabled: true,
            preset: p.id.to_string(),
            preamp_db: p.preamp_db,
            gains_db: p.gains_db,
            custom: EqParams::FLAT,
        })
    }

    /// Enabled custom settings with this curve (also stored as the custom curve).
    pub fn custom(curve: EqParams) -> EqSettings {
        let c = curve.sanitized();
        EqSettings {
            enabled: true,
            preset: CUSTOM_PRESET_ID.to_string(),
            preamp_db: c.preamp_db,
            gains_db: c.gains_db,
            custom: c,
        }
    }

    /// Selects a preset id (or [`CUSTOM_PRESET_ID`]) keeping the custom curve; enables the
    /// equalizer. `None` for an unknown id.
    pub fn select(&self, id: &str) -> Option<EqSettings> {
        if id == CUSTOM_PRESET_ID {
            return Some(EqSettings::custom(self.custom));
        }
        let mut next = EqSettings::from_preset(id)?;
        next.custom = self.custom;
        Some(next)
    }

    /// Values clamped, NaN zeroed, unknown preset ids turned into the custom preset.
    pub fn sanitized(mut self) -> EqSettings {
        let c = self.curve().sanitized();
        self.preamp_db = c.preamp_db;
        self.gains_db = c.gains_db;
        self.custom = self.custom.sanitized();
        let user_id = self.preset.starts_with(crate::eq_book::USER_PRESET_PREFIX)
            && self.preset.len() <= 24
            && self.preset.is_ascii();
        if self.preset != CUSTOM_PRESET_ID && find_preset(&self.preset).is_none() && !user_id {
            self.preset = CUSTOM_PRESET_ID.to_string();
        }
        self
    }

    /// The stored curve, regardless of `enabled`.
    pub fn curve(&self) -> EqParams {
        EqParams {
            preamp_db: self.preamp_db,
            gains_db: self.gains_db,
        }
    }

    /// What the engine should apply: flat when disabled.
    pub fn params(&self) -> EqParams {
        if self.enabled {
            self.curve().sanitized()
        } else {
            EqParams::FLAT
        }
    }

    /// Display name of the selected preset.
    pub fn preset_name(&self) -> &'static str {
        find_preset(&self.preset)
            .map(|p| p.name)
            .unwrap_or(CUSTOM_PRESET_NAME)
    }
}

/// A built-in curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqPreset {
    pub id: &'static str,
    /// Turkish display name.
    pub name: &'static str,
    pub preamp_db: f32,
    pub gains_db: [f32; EQ_BANDS],
}

/// Built-in presets in display order. Boosting presets carry a negative preamp for headroom.
pub const EQ_PRESETS: [EqPreset; 10] = [
    EqPreset {
        id: FLAT_PRESET_ID,
        name: "Düz",
        preamp_db: 0.0,
        gains_db: [0.0; EQ_BANDS],
    },
    EqPreset {
        id: "bas",
        name: "Bas güçlendirme",
        preamp_db: -4.0,
        gains_db: [6.0, 5.0, 4.0, 2.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    EqPreset {
        id: "tiz",
        name: "Tiz güçlendirme",
        preamp_db: -4.0,
        gains_db: [0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 2.0, 4.0, 5.0, 6.0],
    },
    EqPreset {
        id: "vokal",
        name: "Vokal",
        preamp_db: -3.0,
        gains_db: [-2.0, -2.0, -1.0, 0.0, 2.0, 4.0, 4.0, 3.0, 1.0, 0.0],
    },
    EqPreset {
        id: "akustik",
        name: "Akustik",
        preamp_db: -3.0,
        gains_db: [3.0, 3.0, 2.0, 1.0, 1.0, 1.0, 2.0, 3.0, 3.0, 2.0],
    },
    EqPreset {
        id: "elektronik",
        name: "Elektronik",
        preamp_db: -4.0,
        gains_db: [5.0, 4.0, 1.0, 0.0, -2.0, 1.0, 0.0, 1.0, 4.0, 5.0],
    },
    EqPreset {
        id: "rock",
        name: "Rock",
        preamp_db: -3.0,
        gains_db: [4.0, 3.0, 2.0, 0.0, -1.0, -1.0, 1.0, 2.0, 3.0, 4.0],
    },
    EqPreset {
        id: "pop",
        name: "Pop",
        preamp_db: -3.0,
        gains_db: [-1.0, 0.0, 2.0, 3.0, 4.0, 3.0, 1.0, 0.0, -1.0, -1.0],
    },
    EqPreset {
        id: "klasik",
        name: "Klasik",
        preamp_db: -2.0,
        gains_db: [3.0, 2.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.0, 3.0],
    },
    EqPreset {
        id: "gece",
        name: "Gece / Kulaklık",
        preamp_db: 0.0,
        gains_db: [-4.0, -3.0, -1.0, 0.0, 0.0, 1.0, 1.0, -1.0, -2.0, -3.0],
    },
];

pub fn find_preset(id: &str) -> Option<&'static EqPreset> {
    EQ_PRESETS.iter().find(|p| p.id == id)
}

/// Normalized biquad coefficients (a0 = 1).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Coefs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

const IDENTITY: Coefs = Coefs {
    b0: 1.0,
    b1: 0.0,
    b2: 0.0,
    a1: 0.0,
    a2: 0.0,
};

fn normalize(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Coefs {
    Coefs {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    }
}

/// RBJ cookbook coefficients for one band at `gain_db`. At 0 dB these are a pass-through
/// with the band's own poles (b = a), not [`IDENTITY`]: a band gliding to 0 dB keeps its
/// filter memory decaying smoothly instead of dumping it into the next two samples.
fn band_coefs(band: usize, gain_db: f64, rate: u32) -> Coefs {
    let fs = rate as f64;
    let f = EQ_FREQUENCIES_HZ[band] as f64;
    let fc = match band {
        0 => f * LOW_SHELF_CORNER_MULT,
        b if b == EQ_BANDS - 1 => f / HIGH_SHELF_CORNER_DIV,
        _ => f,
    };
    if fc >= MAX_CORNER_FRACTION * fs {
        return IDENTITY;
    }
    let a = 10f64.powf(gain_db / 40.0);
    let w = 2.0 * std::f64::consts::PI * fc / fs;
    let (s, c) = w.sin_cos();
    if band == 0 || band == EQ_BANDS - 1 {
        // Shelf slope S = 1 (steepest without overshoot).
        let alpha = s / 2.0 * std::f64::consts::SQRT_2;
        let sa = 2.0 * a.sqrt() * alpha;
        if band == 0 {
            normalize(
                a * ((a + 1.0) - (a - 1.0) * c + sa),
                2.0 * a * ((a - 1.0) - (a + 1.0) * c),
                a * ((a + 1.0) - (a - 1.0) * c - sa),
                (a + 1.0) + (a - 1.0) * c + sa,
                -2.0 * ((a - 1.0) + (a + 1.0) * c),
                (a + 1.0) + (a - 1.0) * c - sa,
            )
        } else {
            normalize(
                a * ((a + 1.0) + (a - 1.0) * c + sa),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
                a * ((a + 1.0) + (a - 1.0) * c - sa),
                (a + 1.0) - (a - 1.0) * c + sa,
                2.0 * ((a - 1.0) - (a + 1.0) * c),
                (a + 1.0) - (a - 1.0) * c - sa,
            )
        }
    } else {
        // Bandwidth form with the bilinear-warp correction: one octave also near Nyquist.
        let alpha = s * (std::f64::consts::LN_2 / 2.0 * PEAK_BW_OCT * w / s).sinh();
        normalize(
            1.0 + alpha * a,
            -2.0 * c,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * c,
            1.0 - alpha / a,
        )
    }
}

/// Magnitude response (dB) of one band at `freq` Hz.
#[cfg(test)]
fn band_response_db(band: usize, gain_db: f64, rate: u32, freq: f64) -> f64 {
    let k = band_coefs(band, gain_db, rate);
    let w = 2.0 * std::f64::consts::PI * freq / rate as f64;
    let (s1, c1) = w.sin_cos();
    let (s2, c2) = (2.0 * w).sin_cos();
    let num = ((k.b0 + k.b1 * c1 + k.b2 * c2).powi(2) + (k.b1 * s1 + k.b2 * s2).powi(2)).sqrt();
    let den = ((1.0 + k.a1 * c1 + k.a2 * c2).powi(2) + (k.a1 * s1 + k.a2 * s2).powi(2)).sqrt();
    20.0 * (num / den).log10()
}

fn db_to_lin(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// Moves `cur` towards `target` by at most `step`; lands exactly on the target.
fn approach(cur: f64, target: f64, step: f64) -> f64 {
    if (target - cur).abs() <= step {
        target
    } else if target > cur {
        cur + step
    } else {
        cur - step
    }
}

/// The real-time equalizer: interleaved f32 in place, any channel count.
pub struct Equalizer {
    rate: u32,
    channels: usize,
    target: EqParams,
    cur_db: [f64; EQ_BANDS],
    cur_pre_db: f64,
    coefs: [Coefs; EQ_BANDS],
    /// Transposed direct form II state per channel and band: `[z1, z2]`.
    state: Vec<[f64; 2]>,
    /// One frame of filtered samples (before the limiter).
    scratch: Vec<f64>,
    limiter_gain: f64,
    release: f64,
    step_db: f64,
    /// Largest filter state magnitude after the last block.
    state_peak: f64,
}

impl Equalizer {
    pub fn new(rate: u32, channels: usize) -> Equalizer {
        let mut eq = Equalizer {
            rate: rate.max(1),
            channels: channels.max(1),
            target: EqParams::FLAT,
            cur_db: [0.0; EQ_BANDS],
            cur_pre_db: 0.0,
            coefs: [IDENTITY; EQ_BANDS],
            state: Vec::new(),
            scratch: Vec::new(),
            limiter_gain: 1.0,
            release: 0.0,
            step_db: 0.0,
            state_peak: 0.0,
        };
        eq.set_format(rate, channels);
        eq
    }

    /// Adapts to a new output format: coefficients are recomputed and the state cleared.
    pub fn set_format(&mut self, rate: u32, channels: usize) {
        self.rate = rate.max(1);
        self.channels = channels.max(1);
        let fs = self.rate as f64;
        self.step_db = SLEW_DB_PER_MS * SUB_BLOCK as f64 * 1000.0 / fs;
        self.release = (-1.0 / (LIMIT_RELEASE_MS / 1000.0 * fs)).exp();
        for b in 0..EQ_BANDS {
            self.coefs[b] = band_coefs(b, self.cur_db[b], self.rate);
        }
        self.state = vec![[0.0; 2]; self.channels * EQ_BANDS];
        self.state_peak = 0.0;
        self.scratch = vec![0.0; self.channels];
        self.limiter_gain = 1.0;
    }

    /// New target curve (sanitized); reached smoothly.
    pub fn set_params(&mut self, p: EqParams) {
        self.target = p.sanitized();
    }

    pub fn params(&self) -> EqParams {
        self.target
    }

    /// Clears the filter memory and the limiter (after a flush or seek); the curve is kept.
    pub fn reset(&mut self) {
        self.state.iter_mut().for_each(|s| *s = [0.0; 2]);
        self.state_peak = 0.0;
        self.limiter_gain = 1.0;
    }

    fn curve_settled_flat(&self) -> bool {
        self.target.is_flat() && self.cur_pre_db == 0.0 && self.cur_db.iter().all(|g| *g == 0.0)
    }

    /// True when `process` leaves in-range audio untouched (only samples beyond full scale,
    /// e.g. from a crossfade, wake the limiter).
    pub fn is_bypassed(&self) -> bool {
        self.curve_settled_flat() && self.limiter_gain == 1.0 && self.state_peak < STATE_QUIET
    }

    fn smooth_step(&mut self) {
        self.cur_pre_db = approach(self.cur_pre_db, self.target.preamp_db as f64, self.step_db);
        for b in 0..EQ_BANDS {
            let t = self.target.gains_db[b] as f64;
            if self.cur_db[b] != t {
                self.cur_db[b] = approach(self.cur_db[b], t, self.step_db);
                self.coefs[b] = band_coefs(b, self.cur_db[b], self.rate);
            }
        }
    }

    /// Processes interleaved samples in place (whole frames).
    pub fn process(&mut self, buf: &mut [f32]) {
        if self.is_bypassed() && buf.iter().all(|s| s.abs() <= FULL_SCALE as f32) {
            return;
        }
        let ch = self.channels;
        for block in buf.chunks_mut(SUB_BLOCK * ch) {
            self.smooth_step();
            let pre = db_to_lin(self.cur_pre_db);
            // Back at flat: only full scale is enforced (so a 0 dB curve stays transparent
            // and the bypass can engage); otherwise the soft knee applies.
            let flat = self.curve_settled_flat();
            let (knee, ceiling) = if flat {
                (FULL_SCALE, FULL_SCALE)
            } else {
                (LIMIT_KNEE, LIMIT_CEILING)
            };
            let Equalizer {
                coefs,
                state,
                scratch,
                limiter_gain,
                release,
                ..
            } = self;
            for frame in block.chunks_exact_mut(ch) {
                let mut peak = 0.0f64;
                for (c, s) in frame.iter().enumerate() {
                    let mut x = *s as f64 * pre;
                    let st = &mut state[c * EQ_BANDS..(c + 1) * EQ_BANDS];
                    for (k, z) in coefs.iter().zip(st.iter_mut()) {
                        let y = k.b0 * x + z[0];
                        z[0] = k.b1 * x - k.a1 * y + z[1];
                        z[1] = k.b2 * x - k.a2 * y;
                        x = y;
                    }
                    scratch[c] = x;
                    peak = peak.max(x.abs());
                }
                // Channel-linked soft limiter: instant attack, exponential release.
                *limiter_gain = 1.0 - (1.0 - *limiter_gain) * *release;
                if peak > knee {
                    let shaped = if ceiling > knee {
                        let range = ceiling - knee;
                        knee + range * ((peak - knee) / range).tanh()
                    } else {
                        ceiling
                    };
                    *limiter_gain = limiter_gain.min(shaped / peak);
                }
                let g = *limiter_gain;
                for (s, y) in frame.iter_mut().zip(scratch.iter()) {
                    // Hard clamp as a backstop (the limiter already stays below it).
                    *s = (y * g).clamp(-ceiling, ceiling) as f32;
                }
            }
            let mut state_peak = 0.0f64;
            for z in state.iter_mut() {
                for v in z.iter_mut() {
                    if v.abs() < DENORMAL {
                        *v = 0.0;
                    }
                    state_peak = state_peak.max(v.abs());
                }
            }
            self.state_peak = state_peak;
        }
        if self.limiter_gain > 1.0 - 1e-4 {
            self.limiter_gain = 1.0;
        }
        if self.is_bypassed() {
            // Settled back to flat: start clean next time.
            self.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, amp: f64, rate: u32, ch: usize, frames: usize) -> Vec<f32> {
        let mut v = Vec::with_capacity(frames * ch);
        for i in 0..frames {
            let s =
                (amp * (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin()) as f32;
            for _ in 0..ch {
                v.push(s);
            }
        }
        v
    }

    fn rms(buf: &[f32]) -> f64 {
        (buf.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / buf.len() as f64).sqrt()
    }

    /// Measured gain (dB) of the equalizer on a −20 dBFS sine at `freq`, after settling.
    fn measured_gain_db(p: EqParams, freq: f64, rate: u32) -> f64 {
        let ch = 2;
        let mut eq = Equalizer::new(rate, ch);
        eq.set_params(p);
        let settle = rate as usize * 3 / 2;
        let measure = rate as usize;
        let input = sine(freq, 0.1, rate, ch, settle + measure);
        let mut out = input.clone();
        for chunk in out.chunks_mut(1024 * ch) {
            eq.process(chunk);
        }
        let a = rms(&input[settle * ch..]);
        let b = rms(&out[settle * ch..]);
        20.0 * (b / a).log10()
    }

    #[test]
    fn each_band_hits_its_gain_at_the_nominal_frequency() {
        for rate in [44_100u32, 48_000, 96_000] {
            for band in 0..EQ_BANDS {
                for g in [12.0f32, -12.0, 6.0] {
                    let mut p = EqParams::FLAT;
                    p.gains_db[band] = g;
                    let f = EQ_FREQUENCIES_HZ[band] as f64;
                    let got = measured_gain_db(p, f, rate);
                    assert!(
                        (got - g as f64).abs() <= 0.5,
                        "rate {rate} band {band} ({f} Hz) gain {g}: measured {got:.2} dB"
                    );
                }
            }
        }
    }

    #[test]
    fn analytic_response_matches_and_far_bands_are_untouched() {
        // Peaking band at its centre is exact.
        let r = band_response_db(5, 12.0, 48_000, 1000.0);
        assert!((r - 12.0).abs() < 1e-6, "{r}");
        // A 1 kHz boost barely reaches 31 Hz or 16 kHz.
        assert!(band_response_db(5, 12.0, 48_000, 31.0).abs() < 0.1);
        assert!(band_response_db(5, 12.0, 48_000, 16_000.0).abs() < 0.2);
        // Shelves: plateau at the nominal frequency, gone two octaves inwards.
        assert!((band_response_db(0, 12.0, 48_000, 31.0) - 12.0).abs() < 0.5);
        assert!(band_response_db(0, 12.0, 48_000, 500.0).abs() < 0.2);
        assert!((band_response_db(9, 12.0, 44_100, 16_000.0) - 12.0).abs() < 0.5);
        assert!(band_response_db(9, 12.0, 44_100, 1_000.0).abs() < 0.1);
    }

    #[test]
    fn flat_settings_are_a_bit_exact_bypass() {
        let mut eq = Equalizer::new(48_000, 2);
        let input = sine(440.0, 0.9, 48_000, 2, 4800);
        let mut out = input.clone();
        eq.process(&mut out);
        assert!(eq.is_bypassed());
        assert!(
            input
                .iter()
                .zip(&out)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );

        // Back to flat after a boost: once settled the output is bit-exact again.
        let mut p = EqParams::FLAT;
        p.gains_db[3] = 9.0;
        p.preamp_db = -3.0;
        eq.set_params(p);
        let mut tmp = input.clone();
        eq.process(&mut tmp);
        assert!(!eq.is_bypassed());
        eq.set_params(EqParams::FLAT);
        let mut tail = sine(440.0, 0.9, 48_000, 2, 48_000 * 3);
        eq.process(&mut tail);
        assert!(eq.is_bypassed());
        let mut out = input.clone();
        eq.process(&mut out);
        assert!(
            input
                .iter()
                .zip(&out)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }

    #[test]
    fn limiter_keeps_a_boosted_full_scale_sine_below_0_dbfs() {
        for (freq, band) in [(1000.0, 5usize), (62.0, 1), (16_000.0, 9)] {
            let mut eq = Equalizer::new(48_000, 2);
            let mut p = EqParams::FLAT;
            p.gains_db[band] = 12.0;
            // Neighbours boosted too, and the preamp at its maximum: worst case.
            if band > 0 {
                p.gains_db[band - 1] = 12.0;
            }
            if band + 1 < EQ_BANDS {
                p.gains_db[band + 1] = 12.0;
            }
            p.preamp_db = PREAMP_MAX_DB;
            eq.set_params(p);
            let mut buf = sine(freq, 1.0, 48_000, 2, 48_000 * 2);
            for chunk in buf.chunks_mut(512) {
                eq.process(chunk);
            }
            let peak = buf.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(peak <= 1.0, "{freq} Hz: peak {peak}");
            assert!(peak <= LIMIT_CEILING as f32, "{freq} Hz: peak {peak}");
            // The limiter holds the level near the ceiling rather than crushing it.
            let tail = &buf[buf.len() / 2..];
            let tail_peak = tail.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(tail_peak > 0.8, "{freq} Hz: tail peak {tail_peak}");
        }
    }

    #[test]
    fn changes_are_smoothed() {
        let mut eq = Equalizer::new(48_000, 1);
        let mut p = EqParams::FLAT;
        p.gains_db[5] = 12.0;
        eq.set_params(p);
        let mut buf = vec![0.0f32; SUB_BLOCK];
        eq.process(&mut buf);
        // One block moves the gain by a fraction of a dB, not the full 12 dB.
        assert!(eq.cur_db[5] > 0.0 && eq.cur_db[5] < 0.5, "{}", eq.cur_db[5]);
        let mut buf = vec![0.0f32; 48_000 / 10];
        eq.process(&mut buf);
        assert_eq!(eq.cur_db[5], 12.0);
    }

    #[test]
    fn sample_rate_change_recomputes_coefficients() {
        let mut eq = Equalizer::new(44_100, 2);
        let mut p = EqParams::FLAT;
        p.gains_db[6] = 10.0;
        eq.set_params(p);
        let mut buf = vec![0.0f32; 44_100];
        eq.process(&mut buf);
        let at_44k = eq.coefs[6];
        eq.set_format(96_000, 2);
        assert_ne!(eq.coefs[6], at_44k);
        assert_eq!(eq.coefs[6], band_coefs(6, 10.0, 96_000));
        assert_eq!(eq.state.len(), 2 * EQ_BANDS);
    }

    #[test]
    fn bands_above_nyquist_are_left_out() {
        assert_eq!(band_coefs(9, 12.0, 8_000), IDENTITY);
        assert_eq!(band_coefs(8, 12.0, 16_000), IDENTITY);
        assert_ne!(band_coefs(9, 12.0, 44_100), IDENTITY);
    }

    #[test]
    fn settings_are_sanitized() {
        let s = EqSettings {
            enabled: true,
            preset: "yok".into(),
            preamp_db: 40.0,
            gains_db: [f32::NAN, -99.0, 99.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            custom: EqParams {
                preamp_db: f32::INFINITY,
                gains_db: [0.0; EQ_BANDS],
            },
        }
        .sanitized();
        assert_eq!(s.preset, CUSTOM_PRESET_ID);
        assert_eq!(s.preamp_db, PREAMP_MAX_DB);
        assert_eq!(&s.gains_db[..4], &[0.0, -12.0, 12.0, 1.0]);
        assert_eq!(s.custom.preamp_db, 0.0);
        let off = EqSettings {
            enabled: false,
            ..s.clone()
        };
        assert!(off.params().is_flat());
    }

    #[test]
    fn presets_are_valid_and_named_in_turkish() {
        assert_eq!(EQ_PRESETS.len(), 10);
        assert!(EQ_PRESETS[0].gains_db.iter().all(|g| *g == 0.0));
        for p in &EQ_PRESETS {
            let s = EqSettings::from_preset(p.id).unwrap();
            assert_eq!(s.clone().sanitized(), s, "{}", p.id);
            assert_eq!(s.preset_name(), p.name);
        }
        let names: Vec<_> = EQ_PRESETS.iter().map(|p| p.name).collect();
        assert!(names.contains(&"Bas güçlendirme"));
        assert!(names.contains(&"Gece / Kulaklık"));
        assert!(EqSettings::from_preset(CUSTOM_PRESET_ID).is_none());
    }

    #[test]
    fn a_band_gliding_to_0_db_has_no_discontinuity() {
        // 40 Hz at −6 dBFS through a +12 dB low shelf, then back to flat.
        let rate = 48_000;
        let mut eq = Equalizer::new(rate, 1);
        let mut p = EqParams::FLAT;
        p.gains_db[0] = 12.0;
        eq.set_params(p);
        let mut warm = sine(40.0, 0.25, rate, 1, rate as usize);
        eq.process(&mut warm);
        eq.set_params(EqParams::FLAT);
        // Continue the same sine (phase-continuous) through the transition.
        let n = rate as usize;
        let mut buf: Vec<f32> = (n..2 * n)
            .map(|i| {
                (0.25 * (2.0 * std::f64::consts::PI * 40.0 * i as f64 / rate as f64).sin()) as f32
            })
            .collect();
        let mut prev = *warm.last().unwrap();
        for chunk in buf.chunks_mut(256) {
            eq.process(chunk);
        }
        // A 40 Hz sine at amplitude ≤ 1 moves at most 2π·40/48000 ≈ 0.0052 per sample.
        let mut max_step = 0.0f32;
        for s in &buf {
            max_step = max_step.max((s - prev).abs());
            prev = *s;
        }
        assert!(max_step < 0.01, "step {max_step}");
        assert!(eq.is_bypassed());
    }

    #[test]
    fn output_never_exceeds_full_scale_even_when_flat() {
        // A crossfade can sum to more than full scale; the flat EQ enforces 0 dBFS.
        let mut eq = Equalizer::new(48_000, 2);
        let mut buf = sine(100.0, 1.13, 48_000, 2, 4800);
        eq.process(&mut buf);
        let peak = buf.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak <= 1.0, "{peak}");
        // In-range audio afterwards is bit-exact again once the limiter released.
        let mut quiet = sine(440.0, 0.5, 48_000, 2, 48_000 * 3);
        eq.process(&mut quiet);
        assert!(eq.is_bypassed());
        let input = sine(440.0, 0.5, 48_000, 2, 4800);
        let mut out = input.clone();
        eq.process(&mut out);
        assert!(
            input
                .iter()
                .zip(&out)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }

    #[test]
    fn peaking_bands_keep_one_octave_near_nyquist() {
        // Half-gain points of an 8 kHz band at 44.1 kHz lie about half an octave each side.
        let half = |f: f64| band_response_db(8, 12.0, 44_100, f);
        assert!((half(8000.0) - 12.0).abs() < 1e-6);
        let lo = half(8000.0 / 2f64.sqrt());
        let hi = half(8000.0 * 2f64.sqrt());
        assert!(lo > 4.0 && hi > 4.0, "{lo} {hi}");
    }
}
