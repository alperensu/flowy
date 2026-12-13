//! Akor şablonları, tona duyarlı Viterbi ve Krumhansl-Schmuckler ton tahmini.

use crate::dsp::Frame;
use crate::theory::{Chord, Key, Mode, PitchClass, Quality};

const N_STATE: usize = 12 * Quality::DETECTABLE.len();
const STATES: usize = N_STATE + 1;
const BETA: f32 = 15.0;
const OUT_OF_CHORD_BASS_PENALTY: f32 = 0.25;
const SEVENTH_IN_BASS_PENALTY: f32 = 2.0;
const SEVENTH_COMPLEXITY_PENALTY: f32 = 0.75;
const DIM_AUG_COMPLEXITY_PENALTY: f32 = 0.30;
const SUS_COMPLEXITY_PENALTY: f32 = 0.25;
const TRANSITION_PENALTY_ONSET: f32 = 3.80;
const TRANSITION_PENALTY: f32 = 4.60;

struct Template {
    state: usize,
    root: usize,
    notes: [usize; 4],
    count: usize,
    mask: u16,
    norm: f32,
    key_prior: f32,
    complexity_penalty: f32,
    optional_fifth: bool,
    resolves_here: [usize; 6],
    resolves_len: usize,
}

impl Template {
    fn new(state: usize, key: Option<Key>) -> Self {
        let chord = Chord::from_template_index(state);
        let steps = chord.quality.intervals();
        let mut notes = [0; 4];
        let mut mask = 0u16;
        let root = chord.root.index();
        for (note, &step) in notes.iter_mut().zip(steps) {
            let pc = (root + step) % 12;
            *note = pc;
            mask |= 1u16 << pc;
        }
        let dominant = (root + 7) % 12;
        let subdominant = (root + 5) % 12;
        let flat_seven = (root + 10) % 12;
        let leading = (root + 11) % 12;
        let state_of = |root, quality| {
            let index = Quality::DETECTABLE
                .iter()
                .position(|&q| q == quality)
                .expect("geçiş akoru sözlükte");
            index * 12 + root
        };
        let mut resolves_here = [0usize; 6];
        let resolves_len = match chord.quality {
            // V/V7 -> I, vii° -> I, sus4 -> maj, bVII -> I, iv -> I.
            Quality::Maj | Quality::Maj7 => {
                resolves_here = [
                    state_of(dominant, Quality::Maj),
                    state_of(dominant, Quality::Dom7),
                    state_of(leading, Quality::Dim),
                    state_of(root, Quality::Sus4),
                    state_of(flat_seven, Quality::Maj),
                    state_of(subdominant, Quality::Min),
                ];
                6
            }
            // V/V7 -> i, vii° -> i, bVII -> i, iv -> i.
            Quality::Min | Quality::Min7 => {
                resolves_here[..5].copy_from_slice(&[
                    state_of(dominant, Quality::Maj),
                    state_of(dominant, Quality::Dom7),
                    state_of(leading, Quality::Dim),
                    state_of(flat_seven, Quality::Maj),
                    state_of(subdominant, Quality::Min),
                ]);
                5
            }
            // V/V7 -> V7, vii° -> V7, sus4 -> 7, iiø7 -> V7.
            Quality::Dom7 => {
                resolves_here[..5].copy_from_slice(&[
                    state_of(dominant, Quality::Maj),
                    state_of(dominant, Quality::Dom7),
                    state_of(leading, Quality::Dim),
                    state_of(root, Quality::Sus4),
                    state_of(dominant, Quality::HalfDim7),
                ]);
                5
            }
            _ => 0,
        };
        let complexity_penalty = match chord.quality {
            Quality::Maj | Quality::Min | Quality::None => 0.0,
            Quality::Dom7 | Quality::Maj7 | Quality::Min7 | Quality::HalfDim7 => {
                SEVENTH_COMPLEXITY_PENALTY
            }
            Quality::Dim | Quality::Aug => DIM_AUG_COMPLEXITY_PENALTY,
            Quality::Sus2 | Quality::Sus4 => SUS_COMPLEXITY_PENALTY,
        };
        let optional_fifth = matches!(chord.quality, Quality::Dom7 | Quality::Maj7 | Quality::Min7);
        Self {
            state,
            root,
            notes,
            count: steps.len(),
            mask,
            norm: 1.0 / (steps.len() as f32).sqrt(),
            key_prior: key.map_or(0.0, |k| key_prior(chord, k)),
            complexity_penalty,
            optional_fifth,
            resolves_here,
            resolves_len,
        }
    }

    fn emission(&self, frame: &Frame, bass_total: f32) -> f32 {
        let notes = &self.notes[..self.count];
        let core = &notes[..3];
        let core_sum: f32 = core.iter().map(|&n| frame.chroma[n]).sum();
        let mut sum = core_sum;
        let mut seventh_in_bass_penalty = 0.0;
        let weakest = if let Some(&seventh) = notes.get(3) {
            let energy = frame.chroma[seventh];
            let root_third_avg = 0.5 * (frame.chroma[notes[0]] + frame.chroma[notes[1]]);
            // Üçlüdeki zayıf bir üst armonik tek başına yedili kanıtı değildir.
            if energy < 0.30 * root_third_avg || energy < 0.15 {
                return f32::NEG_INFINITY;
            }
            if bass_total > 0.5
                && frame.bass[seventh] >= 0.50 * bass_total
                && frame.bass[seventh] > frame.bass[notes[0]]
            {
                seventh_in_bass_penalty = SEVENTH_IN_BASS_PENALTY;
            }
            sum += energy;
            if self.optional_fifth {
                frame.chroma[notes[0]]
                    .min(frame.chroma[notes[1]])
                    .min(energy)
            } else {
                notes.iter().map(|&n| frame.chroma[n]).fold(1.0, f32::min)
            }
        } else {
            core.iter().map(|&n| frame.chroma[n]).fold(1.0, f32::min)
        };
        let bass_in_chord: f32 = core.iter().map(|&n| frame.bass[n]).sum();
        BETA * (sum * self.norm - 0.65 * (0.24 - weakest).max(0.0)) + 0.92 * frame.bass[notes[0]]
            - OUT_OF_CHORD_BASS_PENALTY * (bass_total - bass_in_chord)
            - seventh_in_bass_penalty
            - self.complexity_penalty
            + 0.25 * self.key_prior
    }
}

fn key_prior(chord: Chord, key: Key) -> f32 {
    let degree = (chord.root.index() + 12 - key.tonic.index()) % 12;
    let scale = match key.mode {
        Mode::Major => [0, 2, 4, 5, 7, 9, 11],
        Mode::Minor => [0, 2, 3, 5, 7, 8, 10],
    };
    if chord
        .quality
        .intervals()
        .iter()
        .all(|&i| scale.contains(&((degree + i) % 12)))
    {
        return 0.50;
    }
    let target = (degree + 5) % 12;
    let dim_degree = match key.mode {
        Mode::Major => 11,
        Mode::Minor => 2,
    };
    let secondary_dom = matches!(chord.quality, Quality::Maj | Quality::Dom7)
        && target != dim_degree
        && scale.contains(&target);
    let borrowed = key.mode == Mode::Major
        && ((degree == 5 && matches!(chord.quality, Quality::Min | Quality::Min7))
            || (degree == 10 && matches!(chord.quality, Quality::Maj | Quality::Dom7))
            || (matches!(degree, 3 | 8) && chord.quality == Quality::Maj));
    let passing_dim = chord.quality == Quality::Dim && scale.contains(&((degree + 1) % 12));
    if secondary_dom || borrowed || passing_dim {
        return 0.30;
    }
    0.0
}

fn emissions(frame: &Frame, templates: &[Template]) -> [f32; STATES] {
    if frame.silent {
        let mut scores = [f32::NEG_INFINITY; STATES];
        scores[N_STATE] = BETA;
        return scores;
    }
    let mut scores = [0.0; STATES];
    let bass_total = frame.bass.iter().sum();
    for (score, template) in scores.iter_mut().zip(templates) {
        *score = template.emission(frame, bass_total);
    }
    scores[N_STATE] = 0.63 * BETA;
    scores
}

fn transition_bonus(from: &Template, to: &Template) -> f32 {
    let shared = (from.mask & to.mask).count_ones();
    let mut bonus = if shared >= 2 {
        0.35
    } else if shared == 1 {
        0.20
    } else {
        let diff = (to.root + 12 - from.root) % 12;
        if diff == 2 || diff == 10 { 0.25 } else { 0.0 }
    };
    if to.resolves_here[..to.resolves_len].contains(&from.state) {
        bonus += 0.65;
    }
    bonus
}

/// Ortak geçiş ve birkaç armonik çözülüş istisnası sayesinde O(kare × durum).
pub fn viterbi(frames: &[Frame], onset: &[bool], key: Option<Key>) -> Vec<u8> {
    let Some(first) = frames.first() else {
        return Vec::new();
    };
    let templates: [_; N_STATE] = std::array::from_fn(|s| Template::new(s, key));
    let mut back = vec![[0u8; STATES]; frames.len()];
    let mut delta = emissions(first, &templates);
    for (t, frame) in frames.iter().enumerate().skip(1) {
        let next_emissions = emissions(frame, &templates);
        let mut top = [(0usize, f32::NEG_INFINITY); 4];
        for (idx, &val) in delta.iter().enumerate() {
            if val > top[3].1 {
                top[3] = (idx, val);
                let mut k = 3;
                while k > 0 && top[k].1 > top[k - 1].1 {
                    top.swap(k, k - 1);
                    k -= 1;
                }
            }
        }
        let (best, best_score) = top[0];
        let penalty = if onset[t] {
            TRANSITION_PENALTY_ONSET
        } else {
            TRANSITION_PENALTY
        };
        let mut next = [0.0; STATES];
        for s in 0..STATES {
            let mut source = best;
            let mut score = if let Some(to_tmpl) = templates.get(s) {
                let mut best_in = f32::NEG_INFINITY;
                for &(p, d) in &top {
                    if p == s || !d.is_finite() {
                        continue;
                    }
                    let bonus = templates
                        .get(p)
                        .map_or(0.0, |from_tmpl| transition_bonus(from_tmpl, to_tmpl));
                    let cand = d + bonus;
                    if cand > best_in {
                        source = p;
                        best_in = cand;
                    }
                }
                for &p in &to_tmpl.resolves_here[..to_tmpl.resolves_len] {
                    let d = delta[p];
                    if p == s || !d.is_finite() {
                        continue;
                    }
                    let cand = d + transition_bonus(&templates[p], to_tmpl);
                    if cand > best_in {
                        source = p;
                        best_in = cand;
                    }
                }
                best_in
            } else {
                best_score
            };
            score -= penalty;
            if delta[s] >= score {
                (source, score) = (s, delta[s]);
            }
            back[t][s] = source as u8;
            next[s] = score - best_score + next_emissions[s];
        }
        delta = next;
    }
    let mut state = delta
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map_or(N_STATE, |(s, _)| s);
    let mut path = vec![0u8; frames.len()];
    for t in (0..frames.len()).rev() {
        path[t] = state as u8;
        state = back[t][state] as usize;
    }
    path
}

const MAJOR_PROFILE: [f32; 12] = [
    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
];
const MINOR_PROFILE: [f32; 12] = [
    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
];

fn pearson(a: &[f32; 12], b: &[f32; 12]) -> f32 {
    let ma = a.iter().sum::<f32>() / 12.0;
    let mb = b.iter().sum::<f32>() / 12.0;
    let (mut num, mut da, mut db) = (0.0, 0.0, 0.0);
    for i in 0..12 {
        let (x, y) = (a[i] - ma, b[i] - mb);
        num += x * y;
        da += x * x;
        db += y * y;
    }
    if da <= 1e-12 || db <= 1e-12 {
        0.0
    } else {
        num / (da * db).sqrt()
    }
}

/// Krumhansl-Schmuckler: toplam profile en çok uyan 24 tondan biri.
pub fn detect_key(chroma_sum: &[f32; 12]) -> Option<Key> {
    if chroma_sum.iter().all(|&x| x <= 1e-6) {
        return None;
    }
    let mut best: Option<(f32, Key)> = None;
    for tonic in 0..12 {
        for (mode, profile) in [(Mode::Major, &MAJOR_PROFILE), (Mode::Minor, &MINOR_PROFILE)] {
            let mut rotated = [0.0f32; 12];
            for (i, r) in rotated.iter_mut().enumerate() {
                *r = profile[(i + 12 - tonic) % 12];
            }
            let score = pearson(chroma_sum, &rotated);
            if best.as_ref().is_none_or(|(b, _)| score > *b) {
                best = Some((
                    score,
                    Key {
                        tonic: PitchClass::new(tonic as i32),
                        mode,
                    },
                ));
            }
        }
    }
    best.map(|(_, k)| k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_noisy_frame_does_not_flip() {
        let frame = |notes: [usize; 3]| {
            let mut f = Frame {
                silent: false,
                ..Frame::SILENT
            };
            for note in notes {
                f.chroma[note] = 1.0 / 3.0f32.sqrt();
            }
            f
        };
        let mut frames: Vec<_> = (0..10).map(|_| frame([0, 4, 7])).collect();
        frames[5] = frame([0, 4, 9]);
        assert!(viterbi(&frames, &[false; 10], None).iter().all(|&s| s == 0));
    }

    #[test]
    fn key_of_c_major_scale_chroma() {
        let mut c = [0.0f32; 12];
        for (i, v) in [3.0, 0.1, 1.5, 0.1, 2.0, 1.5, 0.1, 2.5, 0.1, 1.5, 0.1, 1.0]
            .iter()
            .enumerate()
        {
            c[i] = *v;
        }
        let k = detect_key(&c).unwrap();
        assert_eq!(k.tonic.index(), 0);
        assert_eq!(k.mode, Mode::Major);
        assert!(detect_key(&[0.0; 12]).is_none());
    }

    #[test]
    fn weak_seventh_does_not_swallow_triad() {
        let mut weak = Frame {
            silent: false,
            ..Frame::SILENT
        };
        weak.chroma[0] = 0.57;
        weak.chroma[4] = 0.57;
        weak.chroma[7] = 0.57;
        weak.chroma[11] = 0.14;
        weak.bass[0] = 1.0;
        let path = viterbi(&[weak], &[false], None);
        assert_eq!(
            Chord::from_template_index(usize::from(path[0])),
            Chord::new(PitchClass::new(0), Quality::Maj)
        );

        let mut strong = Frame {
            silent: false,
            ..Frame::SILENT
        };
        for pc in [0, 4, 7, 11] {
            strong.chroma[pc] = 0.5;
        }
        strong.bass[0] = 1.0;
        let path = viterbi(&[strong], &[false], None);
        assert_eq!(
            Chord::from_template_index(usize::from(path[0])),
            Chord::new(PitchClass::new(0), Quality::Maj7)
        );
    }

    #[test]
    fn key_prior_ranks_diatonic_above_passing_above_chromatic() {
        let c_major = Key {
            tonic: PitchClass::new(0),
            mode: Mode::Major,
        };
        let diatonic = key_prior(Chord::new(PitchClass::new(7), Quality::Dom7), c_major);
        let sec_dom = key_prior(Chord::new(PitchClass::new(2), Quality::Dom7), c_major);
        let borrowed = key_prior(Chord::new(PitchClass::new(5), Quality::Min), c_major);
        let borrowed_bvii = key_prior(Chord::new(PitchClass::new(10), Quality::Maj), c_major);
        let passing_dim = key_prior(Chord::new(PitchClass::new(1), Quality::Dim), c_major);
        let distant = key_prior(Chord::new(PitchClass::new(6), Quality::Maj), c_major);
        assert!(diatonic > sec_dom);
        assert!(sec_dom > distant);
        assert_eq!(sec_dom, borrowed);
        assert_eq!(sec_dom, borrowed_bvii);
        assert_eq!(sec_dom, passing_dim);
        assert_eq!(distant, 0.0);
    }

    #[test]
    fn moderate_vocal_seventh_bleed_keeps_triad_while_shell_seventh_is_detected() {
        // -12 dB vocal/reverb bleed on the major 7th should not turn C into Cmaj7.
        let mut bleed = Frame {
            silent: false,
            ..Frame::SILENT
        };
        bleed.chroma[0] = 0.558;
        bleed.chroma[4] = 0.558;
        bleed.chroma[7] = 0.558;
        bleed.chroma[11] = 0.27;
        bleed.bass[0] = 1.0;
        let path = viterbi(&[bleed], &[false], None);
        assert_eq!(
            Chord::from_template_index(usize::from(path[0])),
            Chord::new(PitchClass::new(0), Quality::Maj)
        );

        // Shell Dm7 (D, F, C without 5th A) should still be recognized as Dm7.
        let mut shell = Frame {
            silent: false,
            ..Frame::SILENT
        };
        let v = 1.0 / 3.0f32.sqrt();
        shell.chroma[2] = v;
        shell.chroma[5] = v;
        shell.chroma[0] = v;
        shell.bass[2] = 1.0;
        let path = viterbi(&[shell], &[false], None);
        assert_eq!(
            Chord::from_template_index(usize::from(path[0])),
            Chord::new(PitchClass::new(2), Quality::Min7)
        );
    }

    #[test]
    fn out_of_chord_slash_bass_keeps_upper_triad() {
        let g_major = Some(Key {
            tonic: PitchClass::new(7),
            mode: Mode::Major,
        });
        // D/C: upper triad D-F#-A over bass C must stay D (not D7 or F#dim).
        let mut d_over_c = Frame {
            silent: false,
            ..Frame::SILENT
        };
        d_over_c.chroma[2] = 0.50;
        d_over_c.chroma[6] = 0.48;
        d_over_c.chroma[9] = 0.48;
        d_over_c.chroma[0] = 0.44;
        d_over_c.bass[0] = 0.95;
        let path = viterbi(&[d_over_c], &[false], g_major);
        assert_eq!(
            Chord::from_template_index(usize::from(path[0])),
            Chord::new(PitchClass::new(2), Quality::Maj)
        );

        // Am/G: upper triad A-C-E over bass G must stay Am (not Am7 or C).
        let mut am_over_g = Frame {
            silent: false,
            ..Frame::SILENT
        };
        am_over_g.chroma[9] = 0.50;
        am_over_g.chroma[0] = 0.48;
        am_over_g.chroma[4] = 0.48;
        am_over_g.chroma[7] = 0.44;
        am_over_g.bass[7] = 0.95;
        let path = viterbi(&[am_over_g], &[false], g_major);
        assert_eq!(
            Chord::from_template_index(usize::from(path[0])),
            Chord::new(PitchClass::new(9), Quality::Min)
        );
    }

    #[test]
    fn templates_recognize_sus4_bvii_iv_and_v7_resolutions() {
        let c_maj = Template::new(
            Chord::new(PitchClass::new(0), Quality::Maj)
                .template_index()
                .unwrap(),
            None,
        );
        let expected = [
            Chord::new(PitchClass::new(0), Quality::Sus4),
            Chord::new(PitchClass::new(10), Quality::Maj),
            Chord::new(PitchClass::new(5), Quality::Min),
            Chord::new(PitchClass::new(7), Quality::Dom7),
        ];
        let resolves = &c_maj.resolves_here[..c_maj.resolves_len];
        for chord in expected {
            let idx = chord.template_index().unwrap();
            assert!(resolves.contains(&idx), "missing resolution from {chord:?}");
        }
    }
}
