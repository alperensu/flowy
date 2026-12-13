//! Non-circular realistic evaluation suite for `flowy-chords`.
//!
//! Unlike `eval.rs` and `progressions.rs` (whose additive harmonic spectra sit right below the
//! recognizer's `HARMONICS` suppression table and omit drums, vocal melody, strums, and reverb),
//! this suite uses an independent physical/mix synthesizer with:
//! - Per-instrument harmonic spectra with overtones stronger than the fundamental (ratios > 1.0
//!   for 2nd-4th harmonics) and a 7th harmonic
//! - Random stiff-string inharmonicity and per-partial pitch jitter
//! - Continuous time-varying detuning drift within +/-15 cents
//! - Kick drum (50-70 Hz decaying sine bursts every beat) and high-passed hi-hat noise
//! - Vocal-like melody line with vibrato using non-chord tones
//! - Continuous 4-comb feedback reverb tail smearing chord changes
//! - Strummed guitar/key attacks every 250 ms and overlapping bass/mid registers
//!
//! Run the default suite (~75 s of synthesized audio, fast in debug):
//!   `cargo test -p flowy-chords --test realistic -- --nocapture`
//!
//! Run the heavy multi-seed / multi-instrument / loudness stress matrix:
//!   `cargo test -p flowy-chords --test realistic --release -- --ignored --nocapture`

use std::f32::consts::TAU;

use flowy_chords::{Analysis, Chord, PitchClass, Quality, analyze};

const SAMPLE_RATE: u32 = 44_100;
const STRUM_INTERVAL_MS: u64 = 250;
const BEAT_MS: u64 = 500;
const SIN_LUT_LEN: usize = 2048;
const SIN_LUT_MASK: usize = SIN_LUT_LEN - 1;

// ---------------------------------------------------------------------------
// Deterministic seeded PRNG (SplitMix64, no external crates)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in [0.0, 1.0).
    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }

    /// Uniform float in [-1.0, 1.0).
    fn next_signed(&mut self) -> f32 {
        self.next_f32() * 2.0 - 1.0
    }

    /// Uniform float in [lo, hi].
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }
}

// ---------------------------------------------------------------------------
// Fast interpolated sine lookup table (keeps debug test runs well under 10 s)
// ---------------------------------------------------------------------------

struct SinLut([f32; SIN_LUT_LEN]);

impl SinLut {
    fn new() -> Self {
        let mut table = [0.0f32; SIN_LUT_LEN];
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = (TAU * i as f32 / SIN_LUT_LEN as f32).sin();
        }
        Self(table)
    }

    /// Evaluates `sin(2 * pi * phase_cycles)` with linear interpolation.
    #[inline]
    fn sample(&self, phase_cycles: f32) -> f32 {
        let pos = phase_cycles - phase_cycles.floor();
        let scaled = pos * SIN_LUT_LEN as f32;
        let idx = (scaled as usize) & SIN_LUT_MASK;
        let frac = scaled - scaled.floor();
        let a = self.0[idx];
        let b = self.0[(idx + 1) & SIN_LUT_MASK];
        a + (b - a) * frac
    }
}

fn midi_to_hz(midi: f32) -> f32 {
    440.0 * 2.0f32.powf((midi - 69.0) / 12.0)
}

// ---------------------------------------------------------------------------
// Independent per-instrument harmonic spectra & physical parameters
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Instrument {
    BrightGuitar,
    BrightPiano,
    WarmBrassSynth,
}

#[derive(Clone, Copy)]
struct InstrumentProfile {
    /// Relative amplitudes of harmonics 1..=7 (2nd-4th include ratios > 1.0; includes 7th).
    harmonics: [f32; 7],
    /// Stiff-string inharmonicity range B in f_h = f0 * h * sqrt(1 + B * h^2).
    inharm_lo: f32,
    inharm_hi: f32,
    /// Base exponential decay rate (1/s) and additional decay per harmonic index.
    decay_base: f32,
    decay_per_h: f32,
}

impl Instrument {
    fn profile(self) -> InstrumentProfile {
        match self {
            // Steel-string / crunch guitar: 2nd (1.34) and 4th (1.10) exceed fundamental, plus 7th.
            Instrument::BrightGuitar => InstrumentProfile {
                harmonics: [1.0, 1.34, 0.82, 1.10, 0.44, 0.26, 0.20],
                inharm_lo: 0.00018,
                inharm_hi: 0.00055,
                decay_base: 1.65,
                decay_per_h: 0.52,
            },
            // Bright upright/rock piano: 2nd (1.26) and 4th (1.12) exceed fundamental, plus 7th.
            Instrument::BrightPiano => InstrumentProfile {
                harmonics: [1.0, 1.26, 0.68, 1.12, 0.38, 0.22, 0.18],
                inharm_lo: 0.00028,
                inharm_hi: 0.00085,
                decay_base: 1.35,
                decay_per_h: 0.42,
            },
            // Brassy synth/keys: 2nd (1.38) and 4th (1.18) > 1.0, strong 3rd (0.92), strong 7th (0.24).
            Instrument::WarmBrassSynth => InstrumentProfile {
                harmonics: [1.0, 1.38, 0.92, 1.18, 0.48, 0.28, 0.24],
                inharm_lo: 0.00010,
                inharm_hi: 0.00035,
                decay_base: 1.05,
                decay_per_h: 0.36,
            },
        }
    }
}

/// Electric bass: 2nd (1.35) and 3rd (1.08) harmonics stronger than fundamental, plus 7th.
const ELECTRIC_BASS_PROFILE: InstrumentProfile = InstrumentProfile {
    harmonics: [1.0, 1.35, 1.08, 0.72, 0.36, 0.22, 0.16],
    inharm_lo: 0.00012,
    inharm_hi: 0.00042,
    decay_base: 1.50,
    decay_per_h: 0.45,
};

/// Vocal formant-rich melody: 2nd (1.30), 3rd (1.22), and 4th (1.05) all > 1.0, plus 7th.
const VOCAL_PROFILE: InstrumentProfile = InstrumentProfile {
    harmonics: [1.0, 1.30, 1.22, 1.05, 0.50, 0.28, 0.20],
    inharm_lo: 0.00005,
    inharm_hi: 0.00020,
    decay_base: 0.55,
    decay_per_h: 0.15,
};

// ---------------------------------------------------------------------------
// Time-varying detuning drift (+/-15 cents)
// ---------------------------------------------------------------------------

struct DriftCurve {
    base_cents: f32,
    amp1: f32,
    freq1: f32,
    phase1: f32,
    amp2: f32,
    freq2: f32,
    phase2: f32,
}

impl DriftCurve {
    fn random(rng: &mut Rng) -> Self {
        Self {
            base_cents: rng.range(-4.0, 4.0),
            amp1: rng.range(5.5, 8.5),
            freq1: rng.range(0.07, 0.14),
            phase1: rng.range(0.0, TAU),
            amp2: rng.range(3.0, 5.5),
            freq2: rng.range(0.19, 0.31),
            phase2: rng.range(0.0, TAU),
        }
    }

    fn cents_at(&self, t_sec: f32) -> f32 {
        let raw = self.base_cents
            + self.amp1 * (TAU * self.freq1 * t_sec + self.phase1).sin()
            + self.amp2 * (TAU * self.freq2 * t_sec + self.phase2).sin();
        raw.clamp(-15.0, 15.0)
    }

    /// Precomputes frequency ratio every 128 samples (~2.9 ms @ 44.1 kHz).
    fn build_table(&self, total_samples: usize, rate: u32) -> Vec<f32> {
        let len = (total_samples >> 7) + 2;
        let rate_f = rate as f32;
        let mut out = Vec::with_capacity(len);
        for block in 0..len {
            let t_sec = ((block << 7) as f32) / rate_f;
            out.push(2.0f32.powf(self.cents_at(t_sec) / 1200.0));
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Chord progression & event model (independent of recognizer's Quality::intervals)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct EventFlags {
    is_triad: bool,
    is_seventh: bool,
    is_shell_seventh: bool,
    is_passing: bool,
    is_slash: bool,
    is_out_of_chord_slash: bool,
    is_borrowed: bool,
    is_post_modulation: bool,
    is_sus_resolution: bool,
    is_power: bool,
}

impl EventFlags {
    const EMPTY: Self = Self {
        is_triad: false,
        is_seventh: false,
        is_shell_seventh: false,
        is_passing: false,
        is_slash: false,
        is_out_of_chord_slash: false,
        is_borrowed: false,
        is_post_modulation: false,
        is_sus_resolution: false,
        is_power: false,
    };
}

#[derive(Clone, Copy)]
struct ChordEvent {
    /// Expected chord label (for power chords, `root` is evaluated; `Quality::Maj` is placeholder).
    chord: Chord,
    /// Actual intervals played by the accompaniment (semitones above root).
    /// Allows shell sevenths (omitting 5th) and power chords (omitting 3rd).
    voicing: &'static [i32],
    /// Duration in milliseconds.
    ms: u64,
    flags: EventFlags,
}

const MAJ: &[i32] = &[0, 4, 7];
const MIN: &[i32] = &[0, 3, 7];
const DOM7_FULL: &[i32] = &[0, 4, 7, 10];
const MAJ7_FULL: &[i32] = &[0, 4, 7, 11];
const MIN7_FULL: &[i32] = &[0, 3, 7, 10];
const DOM7_SHELL: &[i32] = &[0, 4, 10]; // No 5th
const MAJ7_SHELL: &[i32] = &[0, 4, 11]; // No 5th
const MIN7_SHELL: &[i32] = &[0, 3, 10]; // No 5th
const SUS4: &[i32] = &[0, 5, 7];
const POWER: &[i32] = &[0, 7, 12]; // Root + 5th + octave (no 3rd)

const fn triad(root: i32, quality: Quality, voicing: &'static [i32], ms: u64) -> ChordEvent {
    let mut flags = EventFlags::EMPTY;
    if ms <= 500 {
        flags.is_passing = true;
    } else {
        flags.is_triad = true;
    }
    ChordEvent {
        chord: Chord::new(PitchClass::new(root), quality),
        voicing,
        ms,
        flags,
    }
}

const fn borrowed_triad(root: i32, ms: u64) -> ChordEvent {
    let mut ev = triad(root, Quality::Maj, MAJ, ms);
    ev.flags.is_borrowed = true;
    ev
}

const fn mod_triad(root: i32, quality: Quality, voicing: &'static [i32], ms: u64) -> ChordEvent {
    let mut ev = triad(root, quality, voicing, ms);
    ev.flags.is_post_modulation = true;
    ev
}

const fn sus4_ev(root: i32, ms: u64) -> ChordEvent {
    let mut flags = EventFlags::EMPTY;
    flags.is_sus_resolution = true;
    if ms <= 500 {
        flags.is_passing = true;
    }
    ChordEvent {
        chord: Chord::new(PitchClass::new(root), Quality::Sus4),
        voicing: SUS4,
        ms,
        flags,
    }
}

const fn sus_resolved_maj(root: i32, ms: u64) -> ChordEvent {
    let mut ev = triad(root, Quality::Maj, MAJ, ms);
    ev.flags.is_sus_resolution = true;
    ev
}

const fn seventh_ev(
    root: i32,
    quality: Quality,
    voicing: &'static [i32],
    shell: bool,
    ms: u64,
) -> ChordEvent {
    let mut flags = EventFlags::EMPTY;
    flags.is_seventh = true;
    flags.is_shell_seventh = shell;
    if ms <= 500 {
        flags.is_passing = true;
    }
    ChordEvent {
        chord: Chord::new(PitchClass::new(root), quality),
        voicing,
        ms,
        flags,
    }
}

const fn slash_ev(
    root: i32,
    quality: Quality,
    voicing: &'static [i32],
    bass: i32,
    out_of_chord: bool,
    ms: u64,
) -> ChordEvent {
    let mut flags = EventFlags::EMPTY;
    flags.is_slash = true;
    flags.is_out_of_chord_slash = out_of_chord;
    if ms <= 500 {
        flags.is_passing = true;
    }
    ChordEvent {
        chord: Chord {
            root: PitchClass::new(root),
            quality,
            bass: Some(PitchClass::new(bass)),
        },
        voicing,
        ms,
        flags,
    }
}

const fn power_ev(root: i32, ms: u64) -> ChordEvent {
    let mut flags = EventFlags::EMPTY;
    flags.is_power = true;
    if ms <= 500 {
        flags.is_passing = true;
    }
    ChordEvent {
        chord: Chord::new(PitchClass::new(root), Quality::Maj),
        voicing: POWER,
        ms,
        flags,
    }
}

struct ClipSpec {
    name: &'static str,
    instrument: Instrument,
    events: &'static [ChordEvent],
    seed: u64,
}

// 1. Pop C major: sustained triads + short passing chords (300-400 ms) + sus4 -> maj resolutions
const PROG_PASSING_AND_SUS: &[ChordEvent] = &[
    triad(0, Quality::Maj, MAJ, 1500), // C
    sus4_ev(0, 750),                   // Csus4
    sus_resolved_maj(0, 1000),         // C (sus4 -> maj)
    triad(4, Quality::Min, MIN, 350),  // Em (short passing 350 ms)
    triad(9, Quality::Min, MIN, 1500), // Am
    triad(7, Quality::Maj, MAJ, 400),  // G (short passing 400 ms)
    triad(5, Quality::Maj, MAJ, 1500), // F
    sus4_ev(7, 650),                   // Gsus4
    sus_resolved_maj(7, 1000),         // G (sus4 -> maj)
    triad(5, Quality::Maj, MAJ, 300),  // F (short passing 300 ms)
    triad(0, Quality::Maj, MAJ, 1400), // C
    sus4_ev(0, 350),                   // Csus4 (short 350 ms ornament)
    sus_resolved_maj(0, 1200),         // C (sus4 -> maj)
];

// 2. Shell sevenths without the 5th + full sevenths + passing secondary dominants
const PROG_SHELL_SEVENTHS: &[ChordEvent] = &[
    seventh_ev(2, Quality::Min7, MIN7_SHELL, true, 1600), // Dm7 (no 5th)
    seventh_ev(7, Quality::Dom7, DOM7_SHELL, true, 1600), // G7 (no 5th)
    seventh_ev(0, Quality::Maj7, MAJ7_SHELL, true, 1600), // Cmaj7 (no 5th)
    seventh_ev(9, Quality::Min7, MIN7_SHELL, true, 1400), // Am7 (no 5th)
    seventh_ev(2, Quality::Dom7, DOM7_SHELL, true, 450),  // D7 (no 5th, passing 450 ms)
    seventh_ev(7, Quality::Dom7, DOM7_FULL, false, 1400), // G7 (full)
    seventh_ev(4, Quality::Min7, MIN7_SHELL, true, 1400), // Em7 (no 5th)
    seventh_ev(9, Quality::Dom7, DOM7_SHELL, true, 480),  // A7 (no 5th, passing 480 ms)
    seventh_ev(2, Quality::Min7, MIN7_FULL, false, 1200), // Dm7 (full)
    seventh_ev(0, Quality::Maj7, MAJ7_FULL, false, 1300), // Cmaj7 (full)
];

// 3. Borrowed modal mixture in C major: bVII (Bb), bVI (Ab), bIII (Eb) + passing bVII
const PROG_BORROWED: &[ChordEvent] = &[
    triad(0, Quality::Maj, MAJ, 1500), // C
    borrowed_triad(10, 1500),          // Bb (bVII)
    triad(5, Quality::Maj, MAJ, 1500), // F
    triad(0, Quality::Maj, MAJ, 1500), // C
    borrowed_triad(8, 1500),           // Ab (bVI)
    borrowed_triad(10, 1400),          // Bb (bVII)
    borrowed_triad(3, 1500),           // Eb (bIII)
    borrowed_triad(10, 420),           // Bb (bVII, short passing 420 ms)
    triad(5, Quality::Maj, MAJ, 1000), // F
    triad(0, Quality::Maj, MAJ, 1400), // C
];

// 4. Descending bassline with out-of-chord slash bass (D/C, Am/G) and standard inversions (G/B)
const PROG_SLASH_BASS: &[ChordEvent] = &[
    triad(7, Quality::Maj, MAJ, 1400),               // G
    slash_ev(7, Quality::Maj, MAJ, 11, false, 1400), // G/B (inversion)
    triad(0, Quality::Maj, MAJ, 1400),               // C
    slash_ev(2, Quality::Maj, MAJ, 0, true, 1600),   // D/C (out-of-chord bass)
    slash_ev(7, Quality::Maj, MAJ, 11, false, 1400), // G/B (inversion)
    triad(9, Quality::Min, MIN, 1400),               // Am
    slash_ev(9, Quality::Min, MIN, 7, true, 1600),   // Am/G (out-of-chord bass)
    triad(2, Quality::Maj, MAJ, 1400),               // D
    triad(7, Quality::Maj, MAJ, 1400),               // G
];

// 5. Key modulation mid-clip: C major -> Eb major (+3 semitones)
const PROG_MODULATION: &[ChordEvent] = &[
    triad(0, Quality::Maj, MAJ, 1400), // C  (C major)
    triad(7, Quality::Maj, MAJ, 1400), // G
    triad(9, Quality::Min, MIN, 1400), // Am
    triad(5, Quality::Maj, MAJ, 1400), // F
    triad(0, Quality::Maj, MAJ, 1200), // C
    seventh_ev(10, Quality::Dom7, DOM7_FULL, false, 500), // Bb7 (pivot, 500 ms)
    mod_triad(3, Quality::Maj, MAJ, 1500), // Eb (Eb major)
    mod_triad(0, Quality::Min, MIN, 1400), // Cm
    mod_triad(8, Quality::Maj, MAJ, 1400), // Ab
    mod_triad(10, Quality::Maj, MAJ, 1400), // Bb
    mod_triad(3, Quality::Maj, MAJ, 1400), // Eb
];

// 6. Rock progression: power chords (no 3rd) + short passing power chord + sus4 -> maj
const PROG_POWER_AND_SUS: &[ChordEvent] = &[
    power_ev(4, 1400),                 // E5
    power_ev(7, 1400),                 // G5
    power_ev(9, 1400),                 // A5
    power_ev(2, 450),                  // D5 (short passing 450 ms)
    power_ev(0, 1400),                 // C5
    sus4_ev(2, 750),                   // Dsus4
    sus_resolved_maj(2, 1200),         // D (sus4 -> maj)
    triad(4, Quality::Min, MIN, 1400), // Em
    triad(0, Quality::Maj, MAJ, 1200), // C
    triad(7, Quality::Maj, MAJ, 1000), // G
];

const CORE_CLIPS: &[ClipSpec] = &[
    ClipSpec {
        name: "passing_and_sus",
        instrument: Instrument::BrightGuitar,
        events: PROG_PASSING_AND_SUS,
        seed: 0xA101_0001,
    },
    ClipSpec {
        name: "shell_sevenths",
        instrument: Instrument::BrightPiano,
        events: PROG_SHELL_SEVENTHS,
        seed: 0xA101_0002,
    },
    ClipSpec {
        name: "borrowed_chords",
        instrument: Instrument::WarmBrassSynth,
        events: PROG_BORROWED,
        seed: 0xA101_0003,
    },
    ClipSpec {
        name: "out_of_chord_slash",
        instrument: Instrument::BrightPiano,
        events: PROG_SLASH_BASS,
        seed: 0xA101_0004,
    },
    ClipSpec {
        name: "mid_clip_modulation",
        instrument: Instrument::BrightGuitar,
        events: PROG_MODULATION,
        seed: 0xA101_0005,
    },
    ClipSpec {
        name: "power_and_sus",
        instrument: Instrument::BrightGuitar,
        events: PROG_POWER_AND_SUS,
        seed: 0xA101_0006,
    },
];

// ---------------------------------------------------------------------------
// Realistic full-mix synthesizer (completely independent of recognizer DSP)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn add_voice_note(
    buf: &mut [f32],
    lut: &SinLut,
    drift_ratios: &[f32],
    rng: &mut Rng,
    rate: u32,
    start_sample: usize,
    dur_samples: usize,
    midi: f32,
    gain: f32,
    profile: &InstrumentProfile,
    attack_secs: f32,
) {
    if start_sample >= buf.len() || dur_samples == 0 {
        return;
    }
    let end_sample = (start_sample + dur_samples).min(buf.len());
    let len = end_sample - start_sample;
    let rate_f = rate as f32;
    let nyquist_limit = 0.45 * rate_f;

    let voice_detune = 2.0f32.powf(rng.range(-4.0, 4.0) / 1200.0);
    let f0 = midi_to_hz(midi) * voice_detune;
    let b_inharm = rng.range(profile.inharm_lo, profile.inharm_hi);

    let attack_samples = (attack_secs * rate_f).max(1.0);
    let inv_attack = 1.0 / attack_samples;
    let release_samples = ((0.032 * rate_f) as usize).min(len / 2).max(1);
    let inv_release = 1.0 / release_samples as f32;

    let spec_norm: f32 = profile
        .harmonics
        .iter()
        .map(|a| a * a)
        .sum::<f32>()
        .sqrt()
        .max(1.0);
    let scaled_gain = gain / spec_norm;

    for (h_idx, &h_amp) in profile.harmonics.iter().enumerate() {
        let h = (h_idx + 1) as f32;
        let stretch = (1.0 + b_inharm * h * h).sqrt();
        let partial_jitter = if h_idx == 0 {
            1.0
        } else {
            2.0f32.powf(rng.range(-5.5, 5.5) / 1200.0)
        };
        let partial_hz = f0 * h * stretch * partial_jitter;
        if partial_hz >= nyquist_limit {
            break;
        }

        let base_inc = partial_hz / rate_f;
        let decay_rate = profile.decay_base + profile.decay_per_h * h;
        let decay_step = (-decay_rate / rate_f).exp();
        let mut phase = rng.next_f32();
        let mut decay_env = scaled_gain * h_amp;

        let slice = &mut buf[start_sample..end_sample];
        for (i, sample) in slice.iter_mut().enumerate() {
            let abs_idx = start_sample + i;
            let attack_env = if (i as f32) < attack_samples {
                i as f32 * inv_attack
            } else {
                1.0
            };
            let rem = len - i;
            let release_env = if rem < release_samples {
                rem as f32 * inv_release
            } else {
                1.0
            };
            *sample += decay_env * attack_env * release_env * lut.sample(phase);
            phase += base_inc * drift_ratios[abs_idx >> 7];
            decay_env *= decay_step;
        }
    }
}

/// Adds a short high-passed pick/attack noise transient on strum starts.
fn add_pick_transient(buf: &mut [f32], rng: &mut Rng, rate: u32, start: usize, amp: f32) {
    if start >= buf.len() {
        return;
    }
    let len = (rate as f32 * 0.004) as usize;
    let end = (start + len).min(buf.len());
    let mut prev = 0.0f32;
    for (i, sample) in buf[start..end].iter_mut().enumerate() {
        let x = rng.next_signed();
        let hp = x - 0.85 * prev;
        prev = x;
        let env = 1.0 - (i as f32 / len.max(1) as f32);
        *sample += amp * env * hp;
    }
}

/// Adds strummed chord accompaniment every 250 ms and rhythmic electric bass.
fn add_rhythm_section(
    buf: &mut [f32],
    lut: &SinLut,
    drift_ratios: &[f32],
    rng: &mut Rng,
    rate: u32,
    instrument: Instrument,
    events: &[ChordEvent],
) {
    let profile = instrument.profile();
    let rate_u64 = u64::from(rate);
    let mut cursor_ms = 0u64;
    let mut strum_counter = 0usize;

    for ev in events {
        let ev_start_ms = cursor_ms;
        let ev_end_ms = cursor_ms + ev.ms;
        cursor_ms = ev_end_ms;

        if ev.voicing.is_empty() {
            continue;
        }

        // Place chord root in MIDI 52..=63 (E3..D#4), overlapping the recognizer's < 58 bass band.
        let root_pc = ev.chord.root.index() as i32;
        let root_midi = 52 + (root_pc - 4).rem_euclid(12);
        let mut chord_pitches: Vec<(f32, f32)> = ev
            .voicing
            .iter()
            .map(|&iv| ((root_midi + iv) as f32, 1.0))
            .collect();
        // Add an octave doubling of the root so shell sevenths keep omitted 5th and power chords keep omitted 3rd.
        chord_pitches.push(((root_midi + 12) as f32, 0.72));
        let per_voice_gain = 0.34 / (chord_pitches.len() as f32).sqrt();

        // Strum every 250 ms throughout the chord event.
        let mut offset_ms = 0u64;
        while offset_ms < ev.ms {
            let remaining_ms = ev.ms - offset_ms;
            if offset_ms > 0 && remaining_ms < 70 {
                break;
            }
            let strum_start_ms = ev_start_ms + offset_ms;
            let strum_start_sample = (strum_start_ms * rate_u64 / 1000) as usize;
            // Ring slightly into next strum / chord edge for natural sustain.
            let ring_ms = (remaining_ms + 45).min(360);
            let ring_samples = (ring_ms * rate_u64 / 1000) as usize;

            let down_strum = strum_counter.is_multiple_of(2);
            let vel = if down_strum {
                rng.range(0.92, 1.06)
            } else {
                rng.range(0.76, 0.90)
            };
            let stagger_ms = rng.range(6.0, 12.0);
            add_pick_transient(buf, rng, rate, strum_start_sample, 0.028 * vel);

            let count = chord_pitches.len();
            for (v_idx, &(midi, weight)) in chord_pitches.iter().enumerate() {
                let order = if down_strum { v_idx } else { count - 1 - v_idx };
                let delay_samples = ((order as f32 * stagger_ms) * rate as f32 / 1000.0) as usize;
                add_voice_note(
                    buf,
                    lut,
                    drift_ratios,
                    rng,
                    rate,
                    strum_start_sample + delay_samples,
                    ring_samples,
                    midi,
                    per_voice_gain * weight * vel,
                    &profile,
                    0.007,
                );
            }

            strum_counter += 1;
            offset_ms += STRUM_INTERVAL_MS;
        }

        // Electric bass plays on beats within the chord (MIDI 36..=47, 65.4..123.5 Hz).
        let bass_pc = ev.chord.bass.unwrap_or(ev.chord.root).index() as i32;
        let bass_midi = (36 + bass_pc.rem_euclid(12)) as f32;
        let mut bass_off_ms = 0u64;
        while bass_off_ms < ev.ms {
            let rem_ms = ev.ms - bass_off_ms;
            if bass_off_ms > 0 && rem_ms < 120 {
                break;
            }
            let note_ms = rem_ms.min(BEAT_MS);
            let gate_ms = if ev.ms <= BEAT_MS {
                (note_ms * 95) / 100
            } else {
                (note_ms * 88) / 100
            };
            let start_sample = ((ev_start_ms + bass_off_ms) * rate_u64 / 1000) as usize;
            let dur_samples = (gate_ms * rate_u64 / 1000) as usize;
            let vel = rng.range(0.88, 1.05);
            add_voice_note(
                buf,
                lut,
                drift_ratios,
                rng,
                rate,
                start_sample,
                dur_samples,
                bass_midi,
                0.24 * vel,
                &ELECTRIC_BASS_PROFILE,
                0.006,
            );
            bass_off_ms += BEAT_MS;
        }
    }
}

/// Adds kick drum (50-70 Hz decaying sine bursts every beat) and hi-hat noise every 250 ms.
fn add_drums(buf: &mut [f32], lut: &SinLut, rng: &mut Rng, rate: u32) {
    let rate_f = rate as f32;
    let beat_samples = (u64::from(rate) * BEAT_MS / 1000) as usize;
    let hat_samples = (u64::from(rate) * STRUM_INTERVAL_MS / 1000) as usize;

    // Kick drum every beat: 50-70 Hz decaying sine sweep.
    let mut pos = 0usize;
    let kick_len = (0.145 * rate_f) as usize;
    let kick_attack = (0.0025 * rate_f).max(1.0);
    let pitch_decay_step = (-1.0 / (0.030 * rate_f)).exp();
    let amp_decay_step = (-1.0 / (0.048 * rate_f)).exp();
    while pos < buf.len() {
        let jitter = (rng.range(-0.003, 0.003) * rate_f) as isize;
        let start = (pos as isize + jitter).max(0) as usize;
        if start >= buf.len() {
            break;
        }
        let f_start = rng.range(64.0, 70.0);
        let f_end = rng.range(50.0, 56.0);
        let gain = rng.range(0.22, 0.29);

        let mut phase = 0.0f32;
        let mut pitch_env = 1.0f32;
        let mut amp_env = gain;
        let end = (start + kick_len).min(buf.len());
        for (i, sample) in buf[start..end].iter_mut().enumerate() {
            let atk = ((i as f32) / kick_attack).min(1.0);
            let freq = f_end + (f_start - f_end) * pitch_env;
            *sample += amp_env * atk * lut.sample(phase);
            phase += freq / rate_f;
            pitch_env *= pitch_decay_step;
            amp_env *= amp_decay_step;
        }
        pos += beat_samples;
    }

    // Hi-hat high-passed noise bursts every 250 ms (8th notes).
    let mut hat_pos = 0usize;
    let mut hat_idx = 0usize;
    let hat_len = (0.065 * rate_f) as usize;
    let hat_attack = (0.0015 * rate_f).max(1.0);
    while hat_pos < buf.len() {
        let jitter = (rng.range(-0.0025, 0.0025) * rate_f) as isize;
        let start = (hat_pos as isize + jitter).max(0) as usize;
        if start >= buf.len() {
            break;
        }
        let accented = hat_idx % 2 == 1;
        let gain = if accented {
            rng.range(0.095, 0.13)
        } else {
            rng.range(0.06, 0.09)
        };
        let tau = if accented {
            rng.range(0.028, 0.042)
        } else {
            rng.range(0.018, 0.028)
        };
        let decay_step = (-1.0 / (tau * rate_f)).exp();
        let mut env = gain;
        let mut prev1 = 0.0f32;
        let mut prev2 = 0.0f32;
        let end = (start + hat_len).min(buf.len());
        for (i, sample) in buf[start..end].iter_mut().enumerate() {
            let white = rng.next_signed();
            let hp1 = white - 0.88 * prev1;
            prev1 = white;
            let hp2 = hp1 - 0.88 * prev2;
            prev2 = hp1;
            let atk = ((i as f32) / hat_attack).min(1.0);
            *sample += env * atk * 0.5 * hp2;
            env *= decay_step;
        }
        hat_pos += hat_samples;
        hat_idx += 1;
    }
}

/// Adds a vocal-like melody line with vibrato (~5.5 Hz, +/-28 cents) using non-chord tones.
fn add_vocal_melody(
    buf: &mut [f32],
    lut: &SinLut,
    drift_ratios: &[f32],
    rng: &mut Rng,
    rate: u32,
    events: &[ChordEvent],
) {
    let rate_f = rate as f32;
    let rate_u64 = u64::from(rate);
    let nyquist_limit = 0.45 * rate_f;
    let spec_norm: f32 = VOCAL_PROFILE
        .harmonics
        .iter()
        .map(|a| a * a)
        .sum::<f32>()
        .sqrt()
        .max(1.0);

    let mut cursor_ms = 0u64;
    let mut prev_midi = 69i32; // A4 center

    // Musical tension / non-chord candidate intervals above chord root.
    const NON_CHORD_CANDIDATES: [i32; 7] = [2, 5, 9, 11, 1, 6, 8];

    for ev in events {
        let ev_start_ms = cursor_ms;
        let ev_end_ms = cursor_ms + ev.ms;
        cursor_ms = ev_end_ms;
        if ev.voicing.is_empty() {
            continue;
        }

        let root_pc = ev.chord.root.index() as i32;
        let mut chord_pc_mask = 0u16;
        for &iv in ev.voicing {
            let pc = (root_pc + iv).rem_euclid(12);
            chord_pc_mask |= 1u16 << pc;
        }
        let mut non_chord_pcs = Vec::new();
        for &iv in &NON_CHORD_CANDIDATES {
            let pc = (root_pc + iv).rem_euclid(12);
            if (chord_pc_mask & (1u16 << pc)) == 0 {
                non_chord_pcs.push(pc);
            }
        }

        // Partition the chord span into 1..=3 melodic notes (~350-550 ms each).
        let mut note_off_ms = 0u64;
        let mut note_idx = 0usize;
        while note_off_ms < ev.ms {
            let rem_ms = ev.ms - note_off_ms;
            let raw_dur_ms = if rem_ms <= 550 {
                rem_ms
            } else {
                rng.range(340.0, 540.0).round() as u64
            };
            let dur_ms = raw_dur_ms.min(rem_ms);
            // Leave a tiny 25 ms breath/articulation between notes.
            let sounding_ms = dur_ms.saturating_sub(25).max(80).min(dur_ms);

            // Ensure the first note of each chord and ~70% of all melody notes are non-chord tones.
            let use_non_chord =
                !non_chord_pcs.is_empty() && (note_idx == 0 || rng.next_f32() < 0.70);
            let target_pc = if use_non_chord {
                let pick = (rng.next_u64() as usize) % non_chord_pcs.len();
                non_chord_pcs[pick]
            } else {
                let pick = (rng.next_u64() as usize) % ev.voicing.len();
                (root_pc + ev.voicing[pick]).rem_euclid(12)
            };

            // Choose octave in vocal range MIDI 64..=78 closest to `prev_midi`.
            let mut best_midi = 64 + (target_pc - 4).rem_euclid(12);
            if (best_midi + 12) <= 78
                && (best_midi + 12 - prev_midi).abs() < (best_midi - prev_midi).abs()
            {
                best_midi += 12;
            }
            prev_midi = best_midi;

            let start_sample = ((ev_start_ms + note_off_ms) * rate_u64 / 1000) as usize;
            let dur_samples = (sounding_ms * rate_u64 / 1000) as usize;
            if start_sample < buf.len() && dur_samples > 0 {
                let end_sample = (start_sample + dur_samples).min(buf.len());
                let len = end_sample - start_sample;
                let f0 = midi_to_hz(best_midi as f32);
                let b_inharm = rng.range(VOCAL_PROFILE.inharm_lo, VOCAL_PROFILE.inharm_hi);
                let vib_hz = rng.range(5.0, 5.8);
                let vib_depth_cents = rng.range(24.0, 34.0);
                let vib_phase0 = rng.range(0.0, TAU);
                let gain = rng.range(0.085, 0.115) / spec_norm;

                // Precompute vibrato ratio every 64 samples (~1.45 ms).
                let vib_blocks = (len >> 6) + 2;
                let mut vib_ratios = Vec::with_capacity(vib_blocks);
                for b in 0..vib_blocks {
                    let t_note = ((b << 6) as f32) / rate_f;
                    let ramp = (t_note / 0.09).min(1.0);
                    let cents = ramp * vib_depth_cents * (TAU * vib_hz * t_note + vib_phase0).sin();
                    vib_ratios.push(2.0f32.powf(cents / 1200.0));
                }

                let attack_samples = (0.030 * rate_f).max(1.0);
                let inv_attack = 1.0 / attack_samples;
                let release_samples = ((0.035 * rate_f) as usize).min(len / 2).max(1);
                let inv_release = 1.0 / release_samples as f32;

                for (h_idx, &h_amp) in VOCAL_PROFILE.harmonics.iter().enumerate() {
                    let h = (h_idx + 1) as f32;
                    let stretch = (1.0 + b_inharm * h * h).sqrt();
                    let partial_hz = f0 * h * stretch;
                    if partial_hz >= nyquist_limit {
                        break;
                    }
                    let base_inc = partial_hz / rate_f;
                    let decay_step = (-(VOCAL_PROFILE.decay_base + VOCAL_PROFILE.decay_per_h * h)
                        / rate_f)
                        .exp();
                    let mut phase = rng.next_f32();
                    let mut env = gain * h_amp;
                    let slice = &mut buf[start_sample..end_sample];
                    for (i, sample) in slice.iter_mut().enumerate() {
                        let abs_idx = start_sample + i;
                        let atk = if (i as f32) < attack_samples {
                            i as f32 * inv_attack
                        } else {
                            1.0
                        };
                        let rem = len - i;
                        let rel = if rem < release_samples {
                            rem as f32 * inv_release
                        } else {
                            1.0
                        };
                        *sample += env * atk * rel * lut.sample(phase);
                        phase += base_inc * drift_ratios[abs_idx >> 7] * vib_ratios[i >> 6];
                        env *= decay_step;
                    }
                }
            }

            note_off_ms += dur_ms;
            note_idx += 1;
        }
    }
}

/// Simple 4-comb parallel feedback reverb with low-pass damping, smearing chord changes continuously.
fn apply_reverb(buf: &mut [f32], rate: u32, wet: f32) {
    struct Comb {
        delay: Vec<f32>,
        pos: usize,
        feedback: f32,
        lp: f32,
    }

    const SPECS: [(f32, f32); 4] = [(29.7, 0.67), (37.1, 0.64), (41.3, 0.62), (47.9, 0.59)];

    let mut combs: Vec<Comb> = SPECS
        .iter()
        .map(|&(ms, feedback)| {
            let len = ((ms * rate as f32 / 1000.0).round() as usize).max(16);
            Comb {
                delay: vec![0.0; len],
                pos: 0,
                feedback,
                lp: 0.0,
            }
        })
        .collect();

    let dry = 1.0 - wet;
    for sample in buf.iter_mut() {
        let x = *sample;
        let mut wet_sum = 0.0f32;
        for comb in &mut combs {
            let delayed = comb.delay[comb.pos];
            comb.lp = 0.72 * delayed + 0.28 * comb.lp;
            comb.delay[comb.pos] = x + comb.feedback * comb.lp;
            comb.pos += 1;
            if comb.pos == comb.delay.len() {
                comb.pos = 0;
            }
            wet_sum += delayed;
        }
        *sample = dry * x + wet * (wet_sum * 0.25);
    }
}

/// Renders a complete realistic mix clip with all non-circular acoustic degradations.
fn render_realistic_clip(
    lut: &SinLut,
    events: &[ChordEvent],
    instrument: Instrument,
    seed: u64,
    rate: u32,
    output_gain: f32,
) -> Vec<f32> {
    let total_ms: u64 = events.iter().map(|e| e.ms).sum();
    let total_samples = (total_ms * u64::from(rate) / 1000) as usize;
    let mut pcm = vec![0.0f32; total_samples];
    let mut rng = Rng::new(seed);

    let drift = DriftCurve::random(&mut rng);
    let drift_ratios = drift.build_table(total_samples, rate);

    add_rhythm_section(
        &mut pcm,
        lut,
        &drift_ratios,
        &mut rng,
        rate,
        instrument,
        events,
    );
    add_drums(&mut pcm, lut, &mut rng, rate);
    add_vocal_melody(&mut pcm, lut, &drift_ratios, &mut rng, rate, events);
    apply_reverb(&mut pcm, rate, 0.24);

    // Subtle analog/room noise floor.
    for s in &mut pcm {
        *s += 0.004 * rng.next_signed();
    }

    // Peak-limit gently so mixes stay in realistic headroom, then scale by `output_gain`.
    let peak = pcm.iter().fold(0.0f32, |acc, &x| acc.max(x.abs()));
    let norm = if peak > 0.90 { 0.90 / peak } else { 1.0 };
    let scale = norm * output_gain;
    for s in &mut pcm {
        *s *= scale;
    }

    pcm
}

// ---------------------------------------------------------------------------
// Evaluation & reporting
// ---------------------------------------------------------------------------

#[derive(Default, Clone, Copy)]
struct Tally {
    correct: usize,
    total: usize,
}

impl Tally {
    fn add(&mut self, ok: bool) {
        self.correct += usize::from(ok);
        self.total += 1;
    }

    fn ratio(self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.correct as f64 / self.total as f64
        }
    }

    fn percent(self) -> f64 {
        self.ratio() * 100.0
    }
}

#[derive(Default)]
struct EvalReport {
    triads: Tally,
    sevenths: Tally,
    sevenths_shell: Tally,
    passing: Tally,
    passing_hits: Tally,
    slash: Tally,
    slash_out_of_chord: Tally,
    slash_upper: Tally,
    borrowed: Tally,
    modulation: Tally,
    sus_resolution: Tally,
    power_root: Tally,
    overall_root: Tally,
    boundaries_any_150: Tally,
    boundaries_exact_150: Tally,
    boundary_err_sum_ms: u64,
    boundary_err_count: usize,
}

impl EvalReport {
    fn score_clip(&mut self, events: &[ChordEvent], analysis: &Analysis) {
        let mut windows: Vec<(u64, u64, ChordEvent)> = Vec::with_capacity(events.len());
        let mut cursor_ms = 0u64;
        for &ev in events {
            let end_ms = cursor_ms + ev.ms;
            windows.push((cursor_ms, end_ms, ev));
            cursor_ms = end_ms;
        }

        // 25 ms scoring grid including transition regions.
        for &(start_ms, end_ms, ev) in &windows {
            let first = start_ms + (12 + 25 - start_ms % 25) % 25;
            let mut passing_hit = false;
            for ms in (first..end_ms).step_by(25) {
                let got = analysis
                    .index_at(ms)
                    .map_or(Chord::NONE, |idx| analysis.segments[idx].chord);
                let rq_match = got.root == ev.chord.root && got.quality == ev.chord.quality;
                let exact_match = got == ev.chord;
                let root_match = !got.is_none() && got.root == ev.chord.root;

                if !ev.voicing.is_empty() {
                    self.overall_root.add(root_match);
                }
                if ev.flags.is_triad {
                    self.triads.add(rq_match);
                }
                if ev.flags.is_seventh {
                    self.sevenths.add(rq_match);
                    if ev.flags.is_shell_seventh {
                        self.sevenths_shell.add(rq_match);
                    }
                }
                if ev.flags.is_passing {
                    let pass_ok = if ev.flags.is_power {
                        root_match
                    } else {
                        rq_match
                    };
                    self.passing.add(pass_ok);
                    if pass_ok {
                        passing_hit = true;
                    }
                }
                if ev.flags.is_slash {
                    self.slash.add(exact_match);
                    self.slash_upper.add(rq_match);
                    if ev.flags.is_out_of_chord_slash {
                        self.slash_out_of_chord.add(exact_match);
                    }
                }
                if ev.flags.is_borrowed {
                    self.borrowed.add(rq_match);
                }
                if ev.flags.is_post_modulation {
                    self.modulation.add(rq_match);
                }
                if ev.flags.is_sus_resolution {
                    self.sus_resolution.add(rq_match);
                }
                if ev.flags.is_power {
                    self.power_root.add(root_match);
                }
            }

            if ev.flags.is_passing {
                // Also count a hit if the passing chord appears within +/-150 ms of its window.
                if !passing_hit {
                    let lo = start_ms.saturating_sub(150);
                    let hi = end_ms + 150;
                    passing_hit = analysis.segments.iter().any(|seg| {
                        let overlaps = seg.end_ms > lo && seg.start_ms < hi;
                        let matched = if ev.flags.is_power {
                            !seg.chord.is_none() && seg.chord.root == ev.chord.root
                        } else {
                            seg.chord.root == ev.chord.root && seg.chord.quality == ev.chord.quality
                        };
                        overlaps && matched
                    });
                }
                self.passing_hits.add(passing_hit);
            }
        }

        // Boundary accuracy within 150 ms.
        let got_starts: Vec<u64> = analysis
            .segments
            .iter()
            .skip(1)
            .map(|s| s.start_ms)
            .collect();

        for pair in windows.windows(2) {
            let prev_ev = pair[0].2;
            let next_ev = pair[1].2;
            if prev_ev.chord == next_ev.chord && prev_ev.voicing == next_ev.voicing {
                continue;
            }
            let want_ms = pair[1].0;
            let nearest_err = got_starts
                .iter()
                .map(|&ms| ms.abs_diff(want_ms))
                .min()
                .unwrap_or(cursor_ms);
            self.boundaries_any_150.add(nearest_err <= 150);
            self.boundary_err_sum_ms += nearest_err;
            self.boundary_err_count += 1;

            let matches_ev = |got: Chord, want: ChordEvent| {
                if want.flags.is_power {
                    !got.is_none() && got.root == want.chord.root
                } else if want.flags.is_slash {
                    got == want.chord
                } else {
                    got.root == want.chord.root && got.quality == want.chord.quality
                }
            };
            let exact_err = analysis
                .segments
                .windows(2)
                .filter(|seg_pair| {
                    matches_ev(seg_pair[0].chord, prev_ev) && matches_ev(seg_pair[1].chord, next_ev)
                })
                .map(|seg_pair| seg_pair[1].start_ms.abs_diff(want_ms))
                .min();
            self.boundaries_exact_150
                .add(exact_err.is_some_and(|ms| ms <= 150));
        }
    }

    fn print_table(&self, title: &str) {
        let mean_boundary_ms = if self.boundary_err_count > 0 {
            self.boundary_err_sum_ms as f64 / self.boundary_err_count as f64
        } else {
            0.0
        };
        println!("\n=== {title} ===");
        println!(
            "{:<34} {:>15} {:>10}  Notes",
            "Category", "Matched / Total", "Accuracy"
        );
        println!("{}", "-".repeat(78));
        let row = |label: &str, t: Tally, note: &str| {
            println!(
                "{:<34} {:>6} / {:<6} {:>9.1}%  {}",
                label,
                t.correct,
                t.total,
                t.percent(),
                note
            );
        };
        row("triads", self.triads, "sustained maj/min root+quality");
        row("sevenths", self.sevenths, "all 7ths (shell + full)");
        row(
            "  sevenths (shell, no 5th)",
            self.sevenths_shell,
            "omitted 5th voicing",
        );
        row(
            "passing (250-500 ms)",
            self.passing,
            &format!(
                "event hits: {}/{} ({:.1}%)",
                self.passing_hits.correct,
                self.passing_hits.total,
                self.passing_hits.percent()
            ),
        );
        row(
            "slash (exact incl. bass)",
            self.slash,
            "inversions + out-of-chord",
        );
        row(
            "  slash (out-of-chord D/C, Am/G)",
            self.slash_out_of_chord,
            "non-chord-tone bass",
        );
        row(
            "  slash (upper triad only)",
            self.slash_upper,
            "root+quality ignoring bass",
        );
        row(
            "boundaries <= 150 ms (any)",
            self.boundaries_any_150,
            &format!("mean err: {mean_boundary_ms:.1} ms"),
        );
        row(
            "boundaries <= 150 ms (exact)",
            self.boundaries_exact_150,
            "exact prev->next pair",
        );
        println!("{}", "-".repeat(78));
        row(
            "borrowed (bVII/bVI/bIII)",
            self.borrowed,
            "modal mixture in C major",
        );
        row(
            "modulation (post-shift)",
            self.modulation,
            "Eb major after C major",
        );
        row(
            "sus4 -> maj resolution",
            self.sus_resolution,
            "sus4 + resolved triad",
        );
        row(
            "power chords (root match)",
            self.power_root,
            "no-3rd [0,7,12] voicing",
        );
        row(
            "overall root accuracy",
            self.overall_root,
            "all chords, root only",
        );
        println!();
    }
}

fn verify_analysis_invariants(name: &str, analysis: &Analysis, expected_ms: u64) {
    assert!(
        !analysis.segments.is_empty(),
        "{name}: expected non-empty segments"
    );
    assert!(
        analysis.duration_ms.abs_diff(expected_ms) <= 5,
        "{name}: duration {} ms != expected {} ms",
        analysis.duration_ms,
        expected_ms
    );
    for seg in &analysis.segments {
        assert!(
            seg.start_ms <= seg.end_ms,
            "{name}: inverted segment {seg:?}"
        );
    }
    for pair in analysis.segments.windows(2) {
        assert!(
            pair[0].end_ms <= pair[1].start_ms,
            "{name}: overlapping segments {:?} -> {:?}",
            pair[0],
            pair[1]
        );
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn realistic_non_circular_evaluation() {
    let lut = SinLut::new();
    let mut report = EvalReport::default();

    for clip in CORE_CLIPS {
        let expected_ms: u64 = clip.events.iter().map(|e| e.ms).sum();
        let pcm = render_realistic_clip(
            &lut,
            clip.events,
            clip.instrument,
            clip.seed,
            SAMPLE_RATE,
            1.0,
        );
        let analysis = analyze(&pcm, SAMPLE_RATE);
        verify_analysis_invariants(clip.name, &analysis, expected_ms);

        let key_str = analysis
            .key
            .map_or_else(|| "None".to_string(), |k| k.name_tr());
        let names: Vec<String> = analysis.segments.iter().map(|s| s.chord.name()).collect();
        println!(
            "[{}] key={key_str}, segs={}: {names:?}",
            clip.name,
            analysis.segments.len()
        );

        report.score_clip(clip.events, &analysis);
    }

    report.print_table("Realistic Non-Circular Evaluation (Core Suite @ 44.1 kHz)");

    // Ensure every tracked category was genuinely exercised.
    assert!(report.triads.total > 0);
    assert!(report.sevenths.total > 0);
    assert!(report.sevenths_shell.total > 0);
    assert!(report.passing.total > 0);
    assert!(report.slash.total > 0);
    assert!(report.slash_out_of_chord.total > 0);
    assert!(report.borrowed.total > 0);
    assert!(report.modulation.total > 0);
    assert!(report.sus_resolution.total > 0);
    assert!(report.power_root.total > 0);
    assert!(report.boundaries_any_150.total > 0);

    // Loose reality-documenting floors (avoid overfitting to synthetic quirks;
    // passing/out-of-chord slash/shell-7th limitations are documented in the table above).
    assert!(
        report.triads.ratio() >= 0.55,
        "triads accuracy {:.1}% fell below loose floor 55.0%",
        report.triads.percent()
    );
    assert!(
        report.sevenths.ratio() >= 0.20,
        "sevenths accuracy {:.1}% fell below loose floor 20.0%",
        report.sevenths.percent()
    );
    assert!(
        report.boundaries_any_150.ratio() >= 0.35,
        "boundaries <= 150 ms {:.1}% fell below loose floor 35.0%",
        report.boundaries_any_150.percent()
    );
    assert!(
        report.overall_root.ratio() >= 0.55,
        "overall root accuracy {:.1}% fell below loose floor 55.0%",
        report.overall_root.percent()
    );
}

/// Heavy stress matrix across all 3 instruments, 2 seeds, and 2 loudness levels (0 dB and -16.5 dB).
/// Takes > 10 s in debug; run with:
///   `cargo test -p flowy-chords --test realistic --release -- --ignored --nocapture`
#[test]
#[ignore]
fn realistic_heavy_multi_seed_matrix() {
    let lut = SinLut::new();
    let instruments = [
        Instrument::BrightGuitar,
        Instrument::BrightPiano,
        Instrument::WarmBrassSynth,
    ];
    let seeds = [0xBEEF_1001u64, 0xBEEF_2002u64];

    let mut standard_report = EvalReport::default();
    let mut quiet_report = EvalReport::default();

    for (gain_label, output_gain, report) in [
        ("standard (0 dB)", 1.0f32, &mut standard_report),
        ("quiet (-16.5 dB)", 0.15f32, &mut quiet_report),
    ] {
        for clip in CORE_CLIPS {
            let expected_ms: u64 = clip.events.iter().map(|e| e.ms).sum();
            for (inst_idx, &instrument) in instruments.iter().enumerate() {
                for &seed_base in &seeds {
                    let seed = seed_base ^ clip.seed ^ ((inst_idx as u64) << 16);
                    let pcm = render_realistic_clip(
                        &lut,
                        clip.events,
                        instrument,
                        seed,
                        SAMPLE_RATE,
                        output_gain,
                    );
                    let analysis = analyze(&pcm, SAMPLE_RATE);
                    verify_analysis_invariants(clip.name, &analysis, expected_ms);
                    report.score_clip(clip.events, &analysis);
                }
            }
        }
        report.print_table(&format!("Realistic Heavy Matrix — {gain_label}"));
    }

    assert!(
        standard_report.triads.ratio() >= 0.50,
        "heavy matrix triads {:.1}% < 50.0%",
        standard_report.triads.percent()
    );
    assert!(
        standard_report.overall_root.ratio() >= 0.50,
        "heavy matrix overall root {:.1}% < 50.0%",
        standard_report.overall_root.percent()
    );
}
