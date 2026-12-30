//! Parametric equalizer stage for headphone correction profiles (preamp plus up to 20 RBJ
//! biquad filters), placed ahead of the 10-band graphic equalizer.
//!
//! Supported filter types are peaking (`PK`), low shelf (`LSC`) and high shelf (`HSC`), all
//! parameterized by quality factor Q as in Robert Bristow-Johnson's Audio EQ Cookbook. Any
//! profile containing an unsupported filter type or out-of-range / non-finite value is
//! rejected as unusable rather than applied with an approximate curve.
//!
//! Profile switches and on/off toggles crossfade cleanly between two pre-allocated filter
//! banks (zero allocation and zero locks on the audio thread). When bypassed, `process`
//! returns without touching the buffer.

use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

/// Maximum number of parametric filter bands in one profile.
pub const MAX_PARAMETRIC_BANDS: usize = 20;
pub const PARAMETRIC_PREAMP_MIN_DB: f32 = -30.0;
pub const PARAMETRIC_PREAMP_MAX_DB: f32 = 12.0;
pub const PARAMETRIC_GAIN_MIN_DB: f32 = -30.0;
pub const PARAMETRIC_GAIN_MAX_DB: f32 = 30.0;
pub const PARAMETRIC_FREQ_MIN_HZ: f32 = 10.0;
pub const PARAMETRIC_FREQ_MAX_HZ: f32 = 24_000.0;
pub const PARAMETRIC_Q_MIN: f32 = 0.1;
pub const PARAMETRIC_Q_MAX: f32 = 30.0;

const MAX_RESPONSE_DB: f64 = 24.0;
/// Leave headroom for normal transients while keeping the downstream EQ input bounded.
const MAX_SAMPLE: f64 = 32.0;
/// Crossfade duration when switching profiles or toggling on/off.
const SWITCH_RAMP_MS: f64 = 40.0;
const DENORMAL: f64 = 1e-25;

/// Strict limits for `ParametricEQ.txt` imports.
pub const MAX_PARAMETRIC_TXT_BYTES: usize = 64 * 1024;
pub const MAX_PARAMETRIC_TXT_LINES: usize = 256;

/// Supported parametric biquad shapes (Q-parameterized RBJ cookbook).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterKind {
    Peaking,
    LowShelf,
    HighShelf,
}

/// One parametric filter band.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ParametricBand {
    pub kind: FilterKind,
    pub frequency_hz: f32,
    pub gain_db: f32,
    pub q: f32,
}

impl ParametricBand {
    /// True when every numeric field is finite and within the accepted DSP ranges.
    pub fn is_valid(&self) -> bool {
        self.frequency_hz.is_finite()
            && (PARAMETRIC_FREQ_MIN_HZ..=PARAMETRIC_FREQ_MAX_HZ).contains(&self.frequency_hz)
            && self.gain_db.is_finite()
            && (PARAMETRIC_GAIN_MIN_DB..=PARAMETRIC_GAIN_MAX_DB).contains(&self.gain_db)
            && self.q.is_finite()
            && (PARAMETRIC_Q_MIN..=PARAMETRIC_Q_MAX).contains(&self.q)
    }
}

/// DSP parameters for one headphone correction profile.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ParametricParams {
    pub preamp_db: f32,
    pub bands: Vec<ParametricBand>,
}

impl ParametricParams {
    /// Checks the individual limits and the combined response on the control side.
    pub fn is_valid(&self) -> bool {
        self.preamp_db.is_finite()
            && (PARAMETRIC_PREAMP_MIN_DB..=PARAMETRIC_PREAMP_MAX_DB).contains(&self.preamp_db)
            && self.bands.len() <= MAX_PARAMETRIC_BANDS
            && self.bands.iter().all(ParametricBand::is_valid)
            && self.response_within_limit()
    }

    fn response_within_limit(&self) -> bool {
        if self.bands.is_empty() {
            return true;
        }
        // A corner near Nyquist can change the combined response with the output format.
        for rate in [44_100, 48_000, 96_000, 192_000] {
            let mut coefs = [IDENTITY; MAX_PARAMETRIC_BANDS];
            for (coef, &band) in coefs.iter_mut().zip(&self.bands) {
                *coef = band_coefs(band, rate);
            }
            let limit = db_to_lin(MAX_RESPONSE_DB - f64::from(self.preamp_db)).powi(2);
            let within_limit = |w: f64| {
                let (sin, cos) = w.sin_cos();
                let mut power = 1.0;
                for c in &coefs[..self.bands.len()] {
                    // Rotate numerator and denominator by exp(i*w) before taking magnitudes.
                    let num = (c.b1 + (c.b0 + c.b2) * cos).powi(2) + ((c.b0 - c.b2) * sin).powi(2);
                    let den = (c.a1 + (1.0 + c.a2) * cos).powi(2) + ((1.0 - c.a2) * sin).powi(2);
                    power *= num / den;
                }
                power <= limit * (1.0 + 1e-8)
            };
            if !within_limit(0.0) || !within_limit(PI) {
                return false;
            }
            let radians_per_hz = 2.0 * PI / f64::from(rate);
            for step in 0.. {
                let w = radians_per_hz * 10.0 * 2f64.powf(f64::from(step) / 48.0);
                if w >= PI {
                    break;
                }
                if !within_limit(w) {
                    return false;
                }
            }
            // Sample each center and the shelf resonance more densely in the RBJ warped
            // frequency domain. High Q can make a peak narrower than the global grid.
            for band in &self.bands {
                let center = radians_per_hz * f64::from(band.frequency_hz);
                if center >= PI {
                    continue;
                }
                let corner = (center / 2.0).tan();
                let resonance = match band.kind {
                    FilterKind::Peaking => corner,
                    FilterKind::LowShelf => corner * 10f64.powf(-f64::from(band.gain_db) / 80.0),
                    FilterKind::HighShelf => corner * 10f64.powf(f64::from(band.gain_db) / 80.0),
                };
                if !within_limit(center) {
                    return false;
                }
                for step in -16..=16 {
                    let ratio = 2f64.powf(f64::from(step) / 384.0);
                    if !within_limit(2.0 * (resonance * ratio).atan()) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// True when applying this profile changes nothing (0 dB preamp and all bands at 0 dB).
    pub fn is_flat(&self) -> bool {
        self.preamp_db == 0.0 && self.bands.iter().all(|b| b.gain_db == 0.0)
    }

    /// Returns `Some(self)` when valid; `None` makes the profile unusable rather than wrong.
    pub fn validated(self) -> Option<ParametricParams> {
        self.is_valid().then_some(self)
    }
}

/// Errors returned by [`parse_parametric_eq_txt`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParametricParseError {
    #[error("ParametricEQ.txt exceeds the {MAX_PARAMETRIC_TXT_BYTES}-byte limit")]
    TooLarge,
    #[error("ParametricEQ.txt exceeds the {MAX_PARAMETRIC_TXT_LINES}-line limit")]
    TooManyLines,
    #[error("profile has more than {MAX_PARAMETRIC_BANDS} active bands")]
    TooManyBands,
    #[error("profile contains no active filter bands")]
    EmptyProfile,
    #[error("unsupported filter type: {0}")]
    UnsupportedFilter(String),
    #[error("malformed line {0}")]
    InvalidLine(usize),
    #[error("value out of range on line {0}")]
    OutOfRange(usize),
    #[error("combined profile response exceeds +24 dB")]
    ExcessiveResponse,
}

/// Parses an Equalizer APO `ParametricEQ.txt` file (e.g. AutoEq / oratory1990 exports).
///
/// Accepts `Preamp: <dB> dB` and `Filter <N>: ON <PK|LSC|HSC> Fc <Hz> Hz Gain <dB> dB Q <Q>`.
/// Blank lines, `#` comments and `OFF` filters are skipped. Any other active filter type or
/// unrecognized directive fails the whole profile rather than producing a wrong curve.
pub fn parse_parametric_eq_txt(text: &str) -> Result<ParametricParams, ParametricParseError> {
    if text.len() > MAX_PARAMETRIC_TXT_BYTES {
        return Err(ParametricParseError::TooLarge);
    }
    let mut preamp_db = 0.0f32;
    let mut bands = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if line_no > MAX_PARAMETRIC_TXT_LINES {
            return Err(ParametricParseError::TooManyLines);
        }
        let line = if idx == 0 {
            raw_line.trim_start_matches('\u{feff}').trim()
        } else {
            raw_line.trim()
        };
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((head, body)) = line.split_once(':') else {
            return Err(ParametricParseError::InvalidLine(line_no));
        };
        let head = head.trim();
        let tokens: Vec<&str> = body.split_ascii_whitespace().collect();
        if head.eq_ignore_ascii_case("preamp") {
            if tokens.len() != 2 || !tokens[1].eq_ignore_ascii_case("db") {
                return Err(ParametricParseError::InvalidLine(line_no));
            }
            let val: f32 = tokens[0]
                .parse()
                .map_err(|_| ParametricParseError::InvalidLine(line_no))?;
            if !val.is_finite()
                || !(PARAMETRIC_PREAMP_MIN_DB..=PARAMETRIC_PREAMP_MAX_DB).contains(&val)
            {
                return Err(ParametricParseError::OutOfRange(line_no));
            }
            preamp_db = val;
            continue;
        }
        let head_parts: Vec<&str> = head.split_ascii_whitespace().collect();
        if head_parts.len() != 2
            || !head_parts[0].eq_ignore_ascii_case("filter")
            || head_parts[1].is_empty()
            || head_parts[1].len() > 6
            || !head_parts[1].bytes().all(|b| b.is_ascii_digit())
        {
            return Err(ParametricParseError::InvalidLine(line_no));
        }
        let Some(&state) = tokens.first() else {
            return Err(ParametricParseError::InvalidLine(line_no));
        };
        if state.eq_ignore_ascii_case("off") {
            continue;
        }
        if !state.eq_ignore_ascii_case("on") {
            return Err(ParametricParseError::InvalidLine(line_no));
        }
        let Some(&kind_str) = tokens.get(1) else {
            return Err(ParametricParseError::InvalidLine(line_no));
        };
        let kind = if kind_str.eq_ignore_ascii_case("pk") {
            FilterKind::Peaking
        } else if kind_str.eq_ignore_ascii_case("lsc") {
            FilterKind::LowShelf
        } else if kind_str.eq_ignore_ascii_case("hsc") {
            FilterKind::HighShelf
        } else {
            return Err(ParametricParseError::UnsupportedFilter(
                kind_str.chars().take(32).collect(),
            ));
        };
        // Expected: ON <KIND> Fc <freq> Hz Gain <gain> dB Q <q>
        if tokens.len() != 10
            || !tokens[2].eq_ignore_ascii_case("fc")
            || !tokens[4].eq_ignore_ascii_case("hz")
            || !tokens[5].eq_ignore_ascii_case("gain")
            || !tokens[7].eq_ignore_ascii_case("db")
            || !tokens[8].eq_ignore_ascii_case("q")
        {
            return Err(ParametricParseError::InvalidLine(line_no));
        }
        let frequency_hz: f32 = tokens[3]
            .parse()
            .map_err(|_| ParametricParseError::InvalidLine(line_no))?;
        let gain_db: f32 = tokens[6]
            .parse()
            .map_err(|_| ParametricParseError::InvalidLine(line_no))?;
        let q: f32 = tokens[9]
            .parse()
            .map_err(|_| ParametricParseError::InvalidLine(line_no))?;
        let band = ParametricBand {
            kind,
            frequency_hz,
            gain_db,
            q,
        };
        if !band.is_valid() {
            return Err(ParametricParseError::OutOfRange(line_no));
        }
        if bands.len() >= MAX_PARAMETRIC_BANDS {
            return Err(ParametricParseError::TooManyBands);
        }
        bands.push(band);
    }
    if bands.is_empty() {
        return Err(ParametricParseError::EmptyProfile);
    }
    ParametricParams { preamp_db, bands }
        .validated()
        .ok_or(ParametricParseError::ExcessiveResponse)
}

/// Normalized biquad coefficients (`a0 = 1`).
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
    if !a0.is_finite() || a0.abs() < 1e-18 {
        return IDENTITY;
    }
    let c = Coefs {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    };
    if c.b0.is_finite()
        && c.b1.is_finite()
        && c.b2.is_finite()
        && c.a1.is_finite()
        && c.a2.is_finite()
    {
        c
    } else {
        IDENTITY
    }
}

/// RBJ Audio EQ Cookbook coefficients for one Q-parameterized filter band.
fn band_coefs(band: ParametricBand, rate: u32) -> Coefs {
    if !band.is_valid() || rate == 0 {
        return IDENTITY;
    }
    let fs = rate as f64;
    let fc = f64::from(band.frequency_hz);
    if fc >= 0.5 * fs {
        return IDENTITY;
    }
    let q = f64::from(band.q);
    let a = 10f64.powf(f64::from(band.gain_db) / 40.0);
    let w = 2.0 * PI * fc / fs;
    let (s, c) = w.sin_cos();
    let alpha = s / (2.0 * q);
    match band.kind {
        FilterKind::Peaking => normalize(
            1.0 + alpha * a,
            -2.0 * c,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * c,
            1.0 - alpha / a,
        ),
        FilterKind::LowShelf => {
            let sa = 2.0 * a.sqrt() * alpha;
            normalize(
                a * ((a + 1.0) - (a - 1.0) * c + sa),
                2.0 * a * ((a - 1.0) - (a + 1.0) * c),
                a * ((a + 1.0) - (a - 1.0) * c - sa),
                (a + 1.0) + (a - 1.0) * c + sa,
                -2.0 * ((a - 1.0) + (a + 1.0) * c),
                (a + 1.0) + (a - 1.0) * c - sa,
            )
        }
        FilterKind::HighShelf => {
            let sa = 2.0 * a.sqrt() * alpha;
            normalize(
                a * ((a + 1.0) + (a - 1.0) * c + sa),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
                a * ((a + 1.0) + (a - 1.0) * c - sa),
                (a + 1.0) - (a - 1.0) * c + sa,
                2.0 * ((a - 1.0) - (a + 1.0) * c),
                (a + 1.0) - (a - 1.0) * c - sa,
            )
        }
    }
}

fn db_to_lin(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

const EMPTY_BAND: ParametricBand = ParametricBand {
    kind: FilterKind::Peaking,
    frequency_hz: 1000.0,
    gain_db: 0.0,
    q: 1.0,
};

/// Validated, heap-free profile snapshot for transport to the audio thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FixedProfile {
    active: bool,
    preamp_db: f32,
    len: usize,
    bands: [ParametricBand; MAX_PARAMETRIC_BANDS],
}

impl FixedProfile {
    const OFF: FixedProfile = FixedProfile {
        active: false,
        preamp_db: 0.0,
        len: 0,
        bands: [EMPTY_BAND; MAX_PARAMETRIC_BANDS],
    };

    /// Build on the controller side. Invalid profiles are rejected and flat profiles bypass.
    pub fn from_params(p: &ParametricParams) -> Option<Self> {
        if !p.is_valid() {
            return None;
        }
        if p.is_flat() {
            return Some(Self::OFF);
        }
        let mut bands = [EMPTY_BAND; MAX_PARAMETRIC_BANDS];
        let mut len = 0;
        for &b in &p.bands {
            if b.gain_db != 0.0 {
                bands[len] = b;
                len += 1;
            }
        }
        Some(FixedProfile {
            active: true,
            preamp_db: p.preamp_db,
            len,
            bands,
        })
    }
}

struct Bank {
    profile: FixedProfile,
    preamp_lin: f64,
    coefs: [Coefs; MAX_PARAMETRIC_BANDS],
    /// Transposed direct form II state per channel and band: `channels * MAX_PARAMETRIC_BANDS`.
    state: Vec<[f64; 2]>,
}

impl Bank {
    fn new() -> Bank {
        Bank {
            profile: FixedProfile::OFF,
            preamp_lin: 1.0,
            coefs: [IDENTITY; MAX_PARAMETRIC_BANDS],
            state: Vec::new(),
        }
    }

    fn resize_state(&mut self, channels: usize) {
        self.state = vec![[0.0; 2]; channels * MAX_PARAMETRIC_BANDS];
    }

    fn clear_state(&mut self) {
        self.state.fill([0.0; 2]);
    }

    fn recompute(&mut self, rate: u32) {
        if !self.profile.active {
            self.preamp_lin = 1.0;
            self.coefs = [IDENTITY; MAX_PARAMETRIC_BANDS];
            return;
        }
        self.preamp_lin = db_to_lin(f64::from(self.profile.preamp_db));
        for (coef, &band) in self.coefs[..self.profile.len]
            .iter_mut()
            .zip(&self.profile.bands[..self.profile.len])
        {
            *coef = band_coefs(band, rate);
        }
        for c in &mut self.coefs[self.profile.len..] {
            *c = IDENTITY;
        }
    }

    fn load(&mut self, profile: FixedProfile, rate: u32) {
        self.profile = profile;
        self.recompute(rate);
        self.clear_state();
    }

    #[inline]
    fn run_sample(&mut self, ch: usize, x: f64) -> f64 {
        let len = self.profile.len;
        let mut v = x * self.preamp_lin;
        let base = ch * MAX_PARAMETRIC_BANDS;
        let st = &mut self.state[base..base + len];
        for (k, z) in self.coefs[..len].iter().zip(st.iter_mut()) {
            let y = k.b0 * v + z[0];
            z[0] = k.b1 * v - k.a1 * y + z[1];
            z[1] = k.b2 * v - k.a2 * y;
            v = y;
        }
        if v.abs() <= MAX_SAMPLE {
            v
        } else {
            self.clear_state();
            0.0
        }
    }

    fn flush_denormals(&mut self) {
        for z in &mut self.state {
            for v in z.iter_mut() {
                if v.abs() < DENORMAL {
                    *v = 0.0;
                }
            }
        }
    }
}

/// Real-time parametric equalizer: interleaved `f32` in place, any channel count.
///
/// Switches between profiles (or on/off) with a 40 ms raised-cosine crossfade between two
/// pre-allocated filter banks, so neither `set_params` nor `process` allocates or locks,
/// filter state is never dumped into the output, and the convex blend `(1 - w) * y_a + w * y_b`
/// never introduces gain overshoot beyond the profiles' own preamps.
pub struct ParametricEq {
    rate: u32,
    channels: usize,
    cur: Bank,
    next: Bank,
    pending: Option<FixedProfile>,
    fading: bool,
    fade_pos: usize,
    fade_total: usize,
}

impl ParametricEq {
    pub fn new(rate: u32, channels: usize) -> ParametricEq {
        let mut eq = ParametricEq {
            rate: rate.max(1),
            channels: channels.max(1),
            cur: Bank::new(),
            next: Bank::new(),
            pending: None,
            fading: false,
            fade_pos: 0,
            fade_total: 1,
        };
        eq.set_format(rate, channels);
        eq
    }

    /// Adapts to a new output format: settles to the latest target, recomputes coefficients
    /// and clears filter state.
    pub fn set_format(&mut self, rate: u32, channels: usize) {
        self.rate = rate.max(1);
        self.channels = channels.max(1);
        self.fade_total =
            ((f64::from(self.rate) * SWITCH_RAMP_MS / 1000.0).round() as usize).max(1);
        if self.fading {
            let target = self.pending.take().unwrap_or(self.next.profile);
            self.cur.profile = target;
            self.fading = false;
            self.fade_pos = 0;
        }
        self.cur.resize_state(self.channels);
        self.next.resize_state(self.channels);
        self.cur.recompute(self.rate);
        self.next.profile = FixedProfile::OFF;
        self.next.recompute(self.rate);
    }

    /// Convenience setter for control-side use. Invalid profiles bypass the stage.
    pub fn set_params(&mut self, params: Option<&ParametricParams>) {
        self.set_profile(params.and_then(FixedProfile::from_params));
    }

    /// Crossfade to a prevalidated target without allocation, locks or response analysis.
    pub fn set_profile(&mut self, profile: Option<FixedProfile>) {
        let target = profile.unwrap_or(FixedProfile::OFF);
        if self.fading {
            let current_goal = self.pending.unwrap_or(self.next.profile);
            if current_goal != target {
                self.pending = Some(target);
            }
            return;
        }
        if self.cur.profile == target {
            return;
        }
        self.start_fade(target);
    }

    fn start_fade(&mut self, target: FixedProfile) {
        self.next.load(target, self.rate);
        self.fading = true;
        self.fade_pos = 0;
    }

    fn finish_fade(&mut self) {
        std::mem::swap(&mut self.cur, &mut self.next);
        self.next.load(FixedProfile::OFF, self.rate);
        self.fading = false;
        self.fade_pos = 0;
        if let Some(pending) = self.pending.take()
            && pending != self.cur.profile
        {
            self.start_fade(pending);
        }
    }

    /// Clears filter memory (after a flush or seek); settles immediately to the latest target.
    pub fn reset(&mut self) {
        if self.fading {
            let target = self.pending.take().unwrap_or(self.next.profile);
            self.cur.load(target, self.rate);
            self.next.load(FixedProfile::OFF, self.rate);
            self.fading = false;
            self.fade_pos = 0;
        } else {
            self.cur.clear_state();
            self.next.clear_state();
        }
    }

    /// True when `process` leaves the audio buffer completely untouched (bit-exact bypass).
    pub fn is_bypassed(&self) -> bool {
        !self.fading && !self.cur.profile.active
    }

    /// Processes interleaved samples in place (whole frames).
    pub fn process(&mut self, buf: &mut [f32]) {
        if self.is_bypassed() {
            return;
        }
        let ch = self.channels;
        for frame in buf.chunks_exact_mut(ch) {
            if !self.fading {
                if !self.cur.profile.active {
                    break;
                }
                for (c, s) in frame.iter_mut().enumerate() {
                    let x = if s.is_finite() { f64::from(*s) } else { 0.0 };
                    *s = self.cur.run_sample(c, x) as f32;
                }
            } else {
                let t = (self.fade_pos + 1) as f64 / self.fade_total as f64;
                let w = 0.5 * (1.0 - (PI * t).cos());
                let inv_w = 1.0 - w;
                for (c, s) in frame.iter_mut().enumerate() {
                    let x = if s.is_finite() { f64::from(*s) } else { 0.0 };
                    // The bypass bank has unity gain and zero bands. Apply the same sample
                    // bound on both sides of the blend before converting back to f32.
                    let ya = self.cur.run_sample(c, x);
                    let yb = self.next.run_sample(c, x);
                    *s = (ya * inv_w + yb * w) as f32;
                }
                self.fade_pos += 1;
                if self.fade_pos >= self.fade_total {
                    self.finish_fade();
                }
            }
        }
        if self.cur.profile.active {
            self.cur.flush_denormals();
        }
        if self.fading && self.next.profile.active {
            self.next.flush_denormals();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eq::{EqParams, Equalizer};

    fn sine(freq: f64, amp: f64, rate: u32, ch: usize, frames: usize) -> Vec<f32> {
        let mut v = Vec::with_capacity(frames * ch);
        for i in 0..frames {
            let s = (amp * (2.0 * PI * freq * i as f64 / rate as f64).sin()) as f32;
            for _ in 0..ch {
                v.push(s);
            }
        }
        v
    }

    fn rms(buf: &[f32]) -> f64 {
        (buf.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / buf.len() as f64).sqrt()
    }

    /// Independent evaluation of the published RBJ cookbook magnitude response (dB) at `freq`.
    fn rbj_expected_db(band: ParametricBand, rate: u32, freq: f64) -> f64 {
        let fs = rate as f64;
        let f0 = f64::from(band.frequency_hz);
        let a = 10f64.powf(f64::from(band.gain_db) / 40.0);
        let w0 = 2.0 * PI * f0 / fs;
        let (sin_w0, cos_w0) = w0.sin_cos();
        let alpha = sin_w0 / (2.0 * f64::from(band.q));
        let (b0, b1, b2, a0, a1, a2) = match band.kind {
            FilterKind::Peaking => (
                1.0 + alpha * a,
                -2.0 * cos_w0,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos_w0,
                1.0 - alpha / a,
            ),
            FilterKind::LowShelf => {
                let s = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 + s),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 - s),
                    (a + 1.0) + (a - 1.0) * cos_w0 + s,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    (a + 1.0) + (a - 1.0) * cos_w0 - s,
                )
            }
            FilterKind::HighShelf => {
                let s = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 + s),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 - s),
                    (a + 1.0) - (a - 1.0) * cos_w0 + s,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    (a + 1.0) - (a - 1.0) * cos_w0 - s,
                )
            }
        };
        let w = 2.0 * PI * freq / fs;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let num = ((b0 + b1 * c1 + b2 * c2).powi(2) + (b1 * s1 + b2 * s2).powi(2)).sqrt();
        let den = ((a0 + a1 * c1 + a2 * c2).powi(2) + (a1 * s1 + a2 * s2).powi(2)).sqrt();
        20.0 * (num / den).log10()
    }

    /// Measured steady-state gain (dB) of `ParametricEq` on a −20 dBFS sine at `freq`.
    fn measured_gain_db(params: &ParametricParams, freq: f64, rate: u32, ch: usize) -> f64 {
        let mut eq = ParametricEq::new(rate, ch);
        eq.set_params(Some(params));
        let settle = rate as usize;
        let measure = rate as usize / 2;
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
    fn each_filter_type_matches_rbj_formula_at_several_rates() {
        let cases = [
            (
                ParametricBand {
                    kind: FilterKind::Peaking,
                    frequency_hz: 1000.0,
                    gain_db: 6.0,
                    q: 1.4,
                },
                [200.0, 700.0, 1000.0, 1500.0, 6000.0],
            ),
            (
                ParametricBand {
                    kind: FilterKind::Peaking,
                    frequency_hz: 3200.0,
                    gain_db: -4.5,
                    q: 2.5,
                },
                [500.0, 2400.0, 3200.0, 4200.0, 10_000.0],
            ),
            (
                ParametricBand {
                    kind: FilterKind::LowShelf,
                    frequency_hz: 105.0,
                    gain_db: 5.5,
                    q: 0.71,
                },
                [30.0, 70.0, 105.0, 250.0, 2000.0],
            ),
            (
                ParametricBand {
                    kind: FilterKind::LowShelf,
                    frequency_hz: 120.0,
                    gain_db: -6.0,
                    q: 0.9,
                },
                [35.0, 80.0, 120.0, 300.0, 3000.0],
            ),
            (
                ParametricBand {
                    kind: FilterKind::HighShelf,
                    frequency_hz: 6000.0,
                    gain_db: 4.0,
                    q: 0.71,
                },
                [400.0, 2500.0, 6000.0, 10_000.0, 14_000.0],
            ),
            (
                ParametricBand {
                    kind: FilterKind::HighShelf,
                    frequency_hz: 8000.0,
                    gain_db: -5.0,
                    q: 0.71,
                },
                [500.0, 4000.0, 8000.0, 12_000.0, 16_000.0],
            ),
        ];

        for rate in [44_100u32, 48_000, 96_000] {
            for (band, freqs) in cases {
                let params = ParametricParams {
                    preamp_db: 0.0,
                    bands: vec![band],
                };
                for ch in [1usize, 2] {
                    for freq in freqs {
                        let expected = rbj_expected_db(band, rate, freq);
                        let measured = measured_gain_db(&params, freq, rate, ch);
                        assert!(
                            (measured - expected).abs() < 0.08,
                            "rate={rate} ch={ch} {band:?} @{freq}Hz: measured={measured:.3} expected={expected:.3}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn peaking_band_at_22khz_survives_below_nyquist() {
        let band = ParametricBand {
            kind: FilterKind::Peaking,
            frequency_hz: 22_000.0,
            gain_db: 6.0,
            q: 1.0,
        };
        let params = ParametricParams {
            preamp_db: 0.0,
            bands: vec![band],
        };
        for rate in [44_100, 192_000] {
            let measured = measured_gain_db(&params, 22_000.0, rate, 1);
            assert!((measured - 6.0).abs() < 0.08, "rate={rate}: {measured} dB");
        }
        assert_eq!(band_coefs(band, 44_000), IDENTITY);
    }

    #[test]
    fn combined_peak_includes_preamp_and_rejects_resonant_shelf_stack() {
        let shelf = ParametricBand {
            kind: FilterKind::HighShelf,
            frequency_hz: 1000.0,
            gain_db: 30.0,
            q: 30.0,
        };
        let stack = ParametricParams {
            preamp_db: -30.0,
            bands: vec![shelf; MAX_PARAMETRIC_BANDS],
        };
        assert!(shelf.is_valid());
        assert!(!stack.is_valid());
        assert!(FixedProfile::from_params(&stack).is_none());
        let mut text = String::from("Preamp: -30 dB\n");
        for n in 1..=MAX_PARAMETRIC_BANDS {
            text.push_str(&format!("Filter {n}: ON HSC Fc 1000 Hz Gain 30 dB Q 30\n"));
        }
        assert_eq!(
            parse_parametric_eq_txt(&text),
            Err(ParametricParseError::ExcessiveResponse)
        );

        // The shelf's plateau is 0 dB after preamp, but its resonance exceeds +24 dB.
        let mut single = stack;
        single.bands.truncate(1);
        assert!(!single.is_valid());
        single.bands[0].kind = FilterKind::Peaking;
        single.preamp_db = -6.0;
        assert!(single.is_valid());
        single.preamp_db = -5.9;
        assert!(!single.is_valid());
    }

    #[test]
    fn bad_output_clears_the_bank_and_never_reaches_the_next_stage() {
        let mut eq = ParametricEq::new(48_000, 2);
        let params = ParametricParams {
            preamp_db: 6.0,
            bands: vec![ParametricBand {
                gain_db: 3.0,
                ..EMPTY_BAND
            }],
        };
        eq.set_params(Some(&params));
        let mut fading = [f32::MAX, -f32::MAX];
        eq.process(&mut fading);
        assert_eq!(fading, [0.0; 2]);
        eq.reset();
        for invalid in [
            f64::NAN,
            f64::INFINITY,
            -MAX_SAMPLE * 2.0,
            f64::from(f32::MAX),
        ] {
            eq.cur.state[0][0] = invalid;
            eq.cur.state[MAX_PARAMETRIC_BANDS][1] = 1.0;
            let mut samples = [0.0; 2];
            eq.process(&mut samples);
            assert_eq!(samples, [0.0; 2]);
            assert!(eq.cur.state.iter().all(|state| *state == [0.0; 2]));
        }
        let mut next = [0.1; 2];
        eq.process(&mut next);
        assert!(next.iter().all(|v| v.is_finite() && *v > 0.0));
    }

    #[test]
    fn bypass_is_bit_exact_initially_and_after_disabling() {
        let mut eq = ParametricEq::new(48_000, 2);
        let mut input = sine(440.0, 0.85, 48_000, 2, 4800);
        input[0] = -0.0;
        input[17] = f32::from_bits(0x0000_0001); // subnormal
        let mut out = input.clone();
        eq.process(&mut out);
        assert!(eq.is_bypassed());
        assert!(
            input
                .iter()
                .zip(&out)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );

        let profile = ParametricParams {
            preamp_db: -5.5,
            bands: vec![
                ParametricBand {
                    kind: FilterKind::LowShelf,
                    frequency_hz: 105.0,
                    gain_db: 5.5,
                    q: 0.71,
                },
                ParametricBand {
                    kind: FilterKind::Peaking,
                    frequency_hz: 1800.0,
                    gain_db: -3.0,
                    q: 1.5,
                },
            ],
        };
        eq.set_params(Some(&profile));
        let mut warm = sine(440.0, 0.5, 48_000, 2, 4800);
        eq.process(&mut warm);
        assert!(!eq.is_bypassed());

        // Turn off: after the 40 ms crossfade, bypass is bit-exact again.
        eq.set_params(None);
        let mut tail = sine(440.0, 0.5, 48_000, 2, 4800);
        eq.process(&mut tail);
        assert!(eq.is_bypassed());

        let mut out2 = input.clone();
        eq.process(&mut out2);
        assert!(
            input
                .iter()
                .zip(&out2)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
    }

    #[test]
    fn switching_between_profiles_and_off_has_no_jump() {
        let rate = 48_000u32;
        let prof_a = ParametricParams {
            preamp_db: -6.0,
            bands: vec![
                ParametricBand {
                    kind: FilterKind::LowShelf,
                    frequency_hz: 105.0,
                    gain_db: 6.0,
                    q: 0.71,
                },
                ParametricBand {
                    kind: FilterKind::Peaking,
                    frequency_hz: 180.0,
                    gain_db: -3.5,
                    q: 1.1,
                },
            ],
        };
        let prof_b = ParametricParams {
            preamp_db: -8.0,
            bands: vec![
                ParametricBand {
                    kind: FilterKind::LowShelf,
                    frequency_hz: 80.0,
                    gain_db: 8.0,
                    q: 0.71,
                },
                ParametricBand {
                    kind: FilterKind::HighShelf,
                    frequency_hz: 9000.0,
                    gain_db: -4.0,
                    q: 0.71,
                },
            ],
        };

        let mut eq = ParametricEq::new(rate, 1);
        // Continuous 50 Hz sine at amplitude 0.5 (max natural sample step ≈ 0.0033).
        let total_frames = rate as usize * 2;
        let mut buf: Vec<f32> = (0..total_frames)
            .map(|i| (0.5 * (2.0 * PI * 50.0 * i as f64 / rate as f64).sin()) as f32)
            .collect();
        let mut prev = 0.0f32;
        let mut max_step = 0.0f32;
        for (idx, chunk) in buf.chunks_mut(256).enumerate() {
            match idx {
                20 => eq.set_params(Some(&prof_a)),
                100 => eq.set_params(Some(&prof_b)),
                // Mid-fade switch to test queued pending target.
                102 => eq.set_params(Some(&prof_a)),
                200 => eq.set_params(None),
                _ => {}
            }
            eq.process(chunk);
            for &s in chunk.iter() {
                max_step = max_step.max((s - prev).abs());
                prev = s;
            }
        }
        assert!(max_step < 0.015, "click detected: max step {max_step}");
        assert!(eq.is_bypassed());
    }

    #[test]
    fn preamp_prevents_clipping_even_during_switch_and_10_band_eq_stacks_on_top() {
        let rate = 48_000u32;
        let headphone = ParametricParams {
            preamp_db: -6.0,
            bands: vec![
                ParametricBand {
                    kind: FilterKind::Peaking,
                    frequency_hz: 200.0,
                    gain_db: 3.0,
                    q: 1.0,
                },
                ParametricBand {
                    kind: FilterKind::Peaking,
                    frequency_hz: 200.0,
                    gain_db: 3.0,
                    q: 1.0,
                },
            ],
        };
        let mut hp = ParametricEq::new(rate, 2);
        let mut eq10 = Equalizer::new(rate, 2);

        // Full-scale 200 Hz sine through off -> headphone -> 10-band bypass: never clips.
        let mut buf = sine(200.0, 0.99, rate, 2, rate as usize);
        hp.set_params(Some(&headphone));
        for chunk in buf.chunks_mut(512) {
            hp.process(chunk);
            eq10.process(chunk);
        }
        let peak = buf.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak <= 1.0, "unexpected clipping: peak={peak}");

        // Now add +6 dB at 1 kHz on the 10-band EQ on top of the headphone profile:
        // both curves apply cleanly (headphone −6 dB preamp + 10-band +6 dB ≈ 0 dB at 1 kHz).
        let mut p10 = EqParams::FLAT;
        p10.gains_db[5] = 6.0; // 1000 Hz
        eq10.set_params(p10);
        let settle = rate as usize;
        let measure = rate as usize / 2;
        let input = sine(1000.0, 0.1, rate, 2, settle + measure);
        let mut out = input.clone();
        for chunk in out.chunks_mut(1024) {
            hp.process(chunk);
            eq10.process(chunk);
        }
        let gain = 20.0 * (rms(&out[settle * 2..]) / rms(&input[settle * 2..])).log10();
        let expected_hp_at_1k = headphone.preamp_db as f64
            + rbj_expected_db(headphone.bands[0], rate, 1000.0)
            + rbj_expected_db(headphone.bands[1], rate, 1000.0);
        let expected_total = expected_hp_at_1k + 6.0;
        assert!(
            (gain - expected_total).abs() < 0.3,
            "stacked gain={gain:.2} expected={expected_total:.2}"
        );
    }

    #[test]
    fn sample_rate_and_channel_changes_and_zero_reallocation_during_process() {
        let mut eq = ParametricEq::new(44_100, 2);
        let profile = ParametricParams {
            preamp_db: -3.0,
            bands: vec![ParametricBand {
                kind: FilterKind::Peaking,
                frequency_hz: 2000.0,
                gain_db: 3.0,
                q: 1.2,
            }],
        };
        let ptr_cur = eq.cur.state.as_ptr();
        let cap_cur = eq.cur.state.capacity();
        let ptr_next = eq.next.state.as_ptr();
        let cap_next = eq.next.state.capacity();

        eq.set_params(Some(&profile));
        let mut buf = sine(2000.0, 0.2, 44_100, 2, 4410);
        eq.process(&mut buf);
        // Banks swap pointers between `cur` and `next`, never reallocate.
        let ptrs_now = [eq.cur.state.as_ptr(), eq.next.state.as_ptr()];
        assert!(ptrs_now.contains(&ptr_cur) && ptrs_now.contains(&ptr_next));
        assert_eq!(eq.cur.state.capacity(), cap_cur);
        assert_eq!(eq.next.state.capacity(), cap_next);

        let coef_44k = eq.cur.coefs[0];
        eq.set_format(96_000, 1);
        assert_ne!(eq.cur.coefs[0], coef_44k);
        assert_eq!(eq.cur.coefs[0], band_coefs(profile.bands[0], 96_000));
        assert_eq!(eq.cur.state.len(), MAX_PARAMETRIC_BANDS);
        assert_eq!(eq.next.state.len(), MAX_PARAMETRIC_BANDS);

        // Band above Nyquist at 8 kHz becomes identity.
        assert_eq!(
            band_coefs(
                ParametricBand {
                    kind: FilterKind::HighShelf,
                    frequency_hz: 10_000.0,
                    gain_db: 6.0,
                    q: 0.71,
                },
                8_000,
            ),
            IDENTITY
        );
    }

    #[test]
    fn parametric_eq_txt_parses_valid_and_rejects_broken_or_oversized_input() {
        let sample = "\u{feff}# oratory1990 HD 650\r\n\
            Preamp: -6.1 dB\r\n\
            Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.71\r\n\
            Filter 2: ON PK Fc 180 Hz Gain -2.5 dB Q 0.70\r\n\
            Filter 3: OFF PK Fc 500 Hz Gain 99 dB Q 0.0\r\n\
            Filter 4: OFF None\r\n\
            Filter 5: ON HSC Fc 10000 Hz Gain -1.2 dB Q 0.71\r\n";
        let parsed = parse_parametric_eq_txt(sample).unwrap();
        assert_eq!(parsed.preamp_db, -6.1);
        assert_eq!(parsed.bands.len(), 3);
        assert_eq!(parsed.bands[0].kind, FilterKind::LowShelf);
        assert_eq!(parsed.bands[1].kind, FilterKind::Peaking);
        assert_eq!(parsed.bands[2].kind, FilterKind::HighShelf);

        // Unsupported active filter type makes the whole profile unusable.
        let bad_type = "Preamp: -2.0 dB\n\
            Filter 1: ON PK Fc 100 Hz Gain 2.0 dB Q 1.0\n\
            Filter 2: ON LP Fc 8000 Hz Gain 0.0 dB Q 0.7\n";
        assert!(matches!(
            parse_parametric_eq_txt(bad_type),
            Err(ParametricParseError::UnsupportedFilter(_))
        ));

        // LS/HS without C are slope-based, not Q-parameterized RBJ shelves.
        let slope_shelf = "Filter 1: ON LS Fc 105 Hz Gain 5.5 dB Q 0.71\n";
        assert!(matches!(
            parse_parametric_eq_txt(slope_shelf),
            Err(ParametricParseError::UnsupportedFilter(_))
        ));

        // Non-finite and out-of-range values rejected.
        assert!(matches!(
            parse_parametric_eq_txt("Preamp: NaN dB\nFilter 1: ON PK Fc 100 Hz Gain 1 dB Q 1\n"),
            Err(ParametricParseError::OutOfRange(1))
        ));
        assert!(matches!(
            parse_parametric_eq_txt("Filter 1: ON PK Fc 100 Hz Gain inf dB Q 1.0\n"),
            Err(ParametricParseError::OutOfRange(1))
        ));
        assert!(matches!(
            parse_parametric_eq_txt("Filter 1: ON PK Fc 5 Hz Gain 1.0 dB Q 1.0\n"),
            Err(ParametricParseError::OutOfRange(1))
        ));
        assert!(matches!(
            parse_parametric_eq_txt("Filter 1: ON PK Fc 1000 Hz Gain 1.0 dB Q 0.0\n"),
            Err(ParametricParseError::OutOfRange(1))
        ));
        assert!(matches!(
            parse_parametric_eq_txt("Filter 1: ON PK Fc 1000 Hz Gain 50.0 dB Q 1.0\n"),
            Err(ParametricParseError::OutOfRange(1))
        ));

        // More than 20 active bands rejected.
        let mut too_many = String::from("Preamp: -1.0 dB\n");
        for i in 1..=21 {
            too_many.push_str(&format!(
                "Filter {i}: ON PK Fc {} Hz Gain 1.0 dB Q 1.0\n",
                100 * i
            ));
        }
        assert_eq!(
            parse_parametric_eq_txt(&too_many),
            Err(ParametricParseError::TooManyBands)
        );

        // Empty or all-OFF rejected.
        assert_eq!(
            parse_parametric_eq_txt("# comment only\nFilter 1: OFF None\n"),
            Err(ParametricParseError::EmptyProfile)
        );

        // Byte and line caps enforced.
        let huge = "a".repeat(MAX_PARAMETRIC_TXT_BYTES + 1);
        assert_eq!(
            parse_parametric_eq_txt(&huge),
            Err(ParametricParseError::TooLarge)
        );
        let many_lines = "\n".repeat(MAX_PARAMETRIC_TXT_LINES + 1);
        assert_eq!(
            parse_parametric_eq_txt(&many_lines),
            Err(ParametricParseError::TooManyLines)
        );

        // Unknown directives fail rather than being silently ignored.
        assert!(matches!(
            parse_parametric_eq_txt(
                "Include: other.txt\nFilter 1: ON PK Fc 100 Hz Gain 1 dB Q 1\n"
            ),
            Err(ParametricParseError::InvalidLine(1))
        ));
    }
}
