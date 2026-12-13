//! Akor şablonları, tona duyarlı Viterbi ve Krumhansl-Schmuckler ton tahmini.

use crate::dsp::Frame;
use crate::theory::{Chord, Key, Mode, PitchClass, Quality};

const N_STATE: usize = 12 * Quality::DETECTABLE.len();
const STATES: usize = N_STATE + 1;
const BETA: f32 = 15.0;

struct Template {
    notes: [usize; 4],
    count: usize,
    norm: f32,
    essential: [usize; 4],
    essential_count: usize,
    complexity_prior: f32,
    key_prior: f32,
    resolves_here: [(usize, f32); 7],
}

impl Template {
    fn new(state: usize, key: Option<Key>) -> Self {
        let chord = Chord::from_template_index(state);
        let steps = chord.quality.intervals();
        let mut notes = [0; 4];
        let root = chord.root.index();
        for (note, &step) in notes.iter_mut().zip(steps) {
            *note = (root + step) % 12;
        }
        // 7'li akorlarda (m7b5 hariç) kök, üçlü ve yedili zorunludur; beşli atlanabilir.
        let (essential, essential_count) = match chord.quality {
            Quality::Dom7 | Quality::Maj7 | Quality::Min7 => ([notes[0], notes[1], notes[3], 0], 3),
            _ => (notes, steps.len()),
        };
        // Karmaşık ve 7'li akorlar üçlülere göre belirgin kanıt gerektirir.
        let complexity_prior = match chord.quality {
            Quality::Maj | Quality::Min | Quality::None => 0.0,
            Quality::Dom7 | Quality::Maj7 | Quality::Min7 => -0.30,
            Quality::Dim => -0.25,
            Quality::Sus2 | Quality::Sus4 => -0.30,
            Quality::HalfDim7 => -0.40,
            Quality::Aug => -0.50,
        };
        let dominant = (root + 7) % 12;
        let leading = (root + 11) % 12;
        let subdominant = (root + 5) % 12;
        let state_of = |root: usize, quality: Quality| -> usize {
            let index = Quality::DETECTABLE
                .iter()
                .position(|&q| q == quality)
                .expect("geçiş akoru sözlükte");
            index * 12 + root
        };
        Self {
            notes,
            count: steps.len(),
            norm: 1.0 / (steps.len() as f32).sqrt(),
            essential,
            essential_count,
            complexity_prior,
            key_prior: key.map_or(0.0, |k| key_prior(chord, k)),
            // Beşli aşağı (V/V7/ii), yarım ses yukarı (dim) ve plagal (IV/iv) çözülüşler.
            resolves_here: [
                (state_of(dominant, Quality::Maj), 0.95),
                (state_of(dominant, Quality::Dom7), 0.95),
                (state_of(leading, Quality::Dim), 0.80),
                (state_of(dominant, Quality::Min), 0.50),
                (state_of(dominant, Quality::Min7), 0.50),
                (state_of(subdominant, Quality::Maj), 0.35),
                (state_of(subdominant, Quality::Min), 0.35),
            ],
        }
    }

    fn emission(&self, frame: &Frame, bass_total: f32) -> f32 {
        let notes = &self.notes[..self.count];
        let sum: f32 = notes.iter().map(|&n| frame.chroma[n]).sum();
        let weakest = self.essential[..self.essential_count]
            .iter()
            .map(|&n| frame.chroma[n])
            .fold(1.0f32, f32::min);
        let bass_in_chord: f32 = notes.iter().map(|&n| frame.bass[n]).sum();
        BETA * (sum * self.norm - 0.65 * (0.24 - weakest).max(0.0)) + 0.92 * frame.bass[notes[0]]
            - 0.65 * (bass_total - bass_in_chord)
            + self.complexity_prior
            + 0.65 * self.key_prior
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
    // Minör tonda armonik minör beşinci derece (V / V7) diatonik kadar temeldir.
    if key.mode == Mode::Minor
        && degree == 7
        && matches!(chord.quality, Quality::Maj | Quality::Dom7)
    {
        return 0.50;
    }
    let tonicizable = match key.mode {
        Mode::Major => [0, 2, 4, 5, 7, 9],
        Mode::Minor => [0, 3, 5, 7, 8, 10],
    };
    let secondary_dom = matches!(chord.quality, Quality::Maj | Quality::Dom7)
        && tonicizable.contains(&((degree + 5) % 12));
    let borrowed_iv = key.mode == Mode::Major
        && degree == 5
        && matches!(chord.quality, Quality::Min | Quality::Min7);
    let borrowed_bvii =
        key.mode == Mode::Major && degree == 10 && chord.quality == Quality::Maj;
    let passing_dim = chord.quality == Quality::Dim && scale.contains(&((degree + 1) % 12));
    if secondary_dom || borrowed_iv || borrowed_bvii || passing_dim {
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

/// Ortak geçiş ve birkaç armonik çözülüş istisnası sayesinde O(kare × durum).
pub fn viterbi(frames: &[Frame], onset: &[f32], key: Option<Key>) -> Vec<u8> {
    let Some(first) = frames.first() else {
        return Vec::new();
    };
    let templates: [_; N_STATE] = std::array::from_fn(|s| Template::new(s, key));
    let mut back = vec![[0u8; STATES]; frames.len()];
    let mut delta = emissions(first, &templates);
    for (t, frame) in frames.iter().enumerate().skip(1) {
        let next_emissions = emissions(frame, &templates);
        let (best, best_score) = delta
            .iter()
            .copied()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .expect("en az bir durum");
        // Ataksız karelerde yüksek geçiş cezası (~>=0.5 s kararlılık); güçlü atakta hızlı senkron.
        let onset_strength = onset.get(t).copied().unwrap_or(0.0);
        let onset_factor = if onset_strength.is_finite() {
            (onset_strength / 0.85).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let penalty = 7.4 - 3.4 * onset_factor;
        let mut next = [0.0; STATES];
        for s in 0..STATES {
            let mut source = best;
            let mut score = best_score;
            let mut key_bonus = 0.0;
            if let Some(template) = templates.get(s) {
                key_bonus = 1.2 * template.key_prior;
                let res_scale = if key.is_none() || template.key_prior > 0.0 {
                    1.0
                } else {
                    0.35
                };
                for &(p, bonus) in &template.resolves_here {
                    let resolves = delta[p] + bonus * res_scale;
                    if resolves > score {
                        (source, score) = (p, resolves);
                    }
                }
            }
            score += key_bonus - penalty;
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
        assert!(viterbi(&frames, &[0.0; 10], None).iter().all(|&s| s == 0));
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
        let path = viterbi(&[weak], &[0.0], None);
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
        let path = viterbi(&[strong], &[0.0], None);
        assert_eq!(
            Chord::from_template_index(usize::from(path[0])),
            Chord::new(PitchClass::new(0), Quality::Maj7)
        );
    }

    #[test]
    fn shell_seventh_and_single_dropout_frame_are_recognized() {
        // Omitted-5th G7 voicing (G, B, F) with G bass.
        let mut shell = Frame {
            silent: false,
            ..Frame::SILENT
        };
        for pc in [7, 11, 5] {
            shell.chroma[pc] = 1.0 / 3.0f32.sqrt();
        }
        shell.bass[7] = 1.0;
        let path = viterbi(&[shell], &[0.0], None);
        assert_eq!(
            Chord::from_template_index(usize::from(path[0])),
            Chord::new(PitchClass::new(7), Quality::Dom7)
        );

        // Full Cmaj7 run with a single frame missing B stays Cmaj7 (no -inf cliff).
        let mut cmaj7 = Frame {
            silent: false,
            ..Frame::SILENT
        };
        for pc in [0, 4, 7, 11] {
            cmaj7.chroma[pc] = 0.5;
        }
        cmaj7.bass[0] = 1.0;
        let mut c_triad = Frame {
            silent: false,
            ..Frame::SILENT
        };
        for pc in [0, 4, 7] {
            c_triad.chroma[pc] = 1.0 / 3.0f32.sqrt();
        }
        c_triad.bass[0] = 1.0;
        let mut frames = Vec::new();
        for i in 0..8 {
            frames.push(if i == 4 {
                Frame {
                    chroma: c_triad.chroma,
                    bass: c_triad.bass,
                    silent: false,
                }
            } else {
                Frame {
                    chroma: cmaj7.chroma,
                    bass: cmaj7.bass,
                    silent: false,
                }
            });
        }
        let path = viterbi(&frames, &[0.0; 8], None);
        let want = Chord::new(PitchClass::new(0), Quality::Maj7);
        assert!(
            path.iter()
                .all(|&s| Chord::from_template_index(usize::from(s)) == want)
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
        let passing_dim = key_prior(Chord::new(PitchClass::new(1), Quality::Dim), c_major);
        let distant = key_prior(Chord::new(PitchClass::new(8), Quality::Maj), c_major);
        assert!(diatonic > sec_dom);
        assert!(sec_dom > distant);
        assert_eq!(sec_dom, borrowed);
        assert_eq!(sec_dom, passing_dim);
        assert_eq!(distant, 0.0);
    }
}
