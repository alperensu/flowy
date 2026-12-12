//! Şablon eşleştirme, Viterbi yumuşatma, en kısa süre ve ton.

use crate::dsp::{Frame, HOP};
use crate::theory::{Chord, Key, Mode, PitchClass};

const STATES: usize = 25;
const N_STATE: usize = 24;
/// Eşleşme puanının (kosinüs benzerliği) log-olasılığa çarpanı.
const BETA: f32 = 12.0;
/// Akor değiştirmenin bedeli (kendinde kalma yanlılığı).
const SWITCH_PENALTY: f32 = 6.5;
/// "Akor yok" için sabit puan: düz bir profilin üçlü şablonla benzerliği 0,5'tir.
const N_SCORE: f32 = 0.55;
/// En kısa akor süresi.
pub const MIN_CHORD_MS: u64 = 500;

fn templates() -> [[f32; 12]; 24] {
    let mut t = [[0.0f32; 12]; 24];
    let norm = 1.0 / 3.0f32.sqrt();
    for root in 0..12 {
        for (q, third) in [(0, 4), (12, 3)] {
            let row = &mut t[q + root];
            row[root] = norm;
            row[(root + third) % 12] = norm;
            row[(root + 7) % 12] = norm;
        }
    }
    t
}

/// Karelerin en olası akor yolu (kare başına bir durum 0..=24; 24 = akor yok).
pub fn viterbi(frames: &[Frame]) -> Vec<u8> {
    if frames.is_empty() {
        return Vec::new();
    }
    let tpl = templates();
    let emit = |f: &Frame| -> [f32; STATES] {
        let mut e = [0.0f32; STATES];
        if f.silent {
            e[N_STATE] = BETA;
            return e;
        }
        for (s, row) in tpl.iter().enumerate() {
            let dot: f32 = row.iter().zip(&f.chroma).map(|(a, b)| a * b).sum();
            e[s] = BETA * dot;
        }
        e[N_STATE] = BETA * N_SCORE;
        e
    };
    let mut back = vec![[0u8; STATES]; frames.len()];
    let mut delta = emit(&frames[0]);
    for (t, f) in frames.iter().enumerate().skip(1) {
        let e = emit(f);
        let (best_s, best_v) =
            delta.iter().enumerate().fold(
                (0usize, f32::MIN),
                |acc, (s, &v)| {
                    if v > acc.1 { (s, v) } else { acc }
                },
            );
        let mut next = [0.0f32; STATES];
        for s in 0..STATES {
            let jump = best_v - SWITCH_PENALTY;
            if delta[s] >= jump {
                next[s] = delta[s] + e[s];
                back[t][s] = s as u8;
            } else {
                next[s] = jump + e[s];
                back[t][s] = best_s as u8;
            }
        }
        delta = next;
    }
    let mut state = delta
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(s, _)| s)
        .unwrap_or(N_STATE);
    let mut path = vec![0u8; frames.len()];
    for t in (0..frames.len()).rev() {
        path[t] = state as u8;
        state = back[t][state] as usize;
    }
    path
}

/// Ardışık aynı durumları birleştirir: `(durum, kare sayısı)`.
fn runs(path: &[u8]) -> Vec<(u8, usize)> {
    let mut out: Vec<(u8, usize)> = Vec::new();
    for &s in path {
        match out.last_mut() {
            Some((p, n)) if *p == s => *n += 1,
            _ => out.push((s, 1)),
        }
    }
    out
}

/// En kısa süreden kısa koşuları komşularına katar (önce en kısa, eşitte önceki komşu).
pub fn enforce_min_duration(path: &[u8], hop_ms: f64, min_ms: u64) -> Vec<(u8, usize)> {
    let mut r = runs(path);
    loop {
        if r.len() < 2 {
            return r;
        }
        let short = r
            .iter()
            .enumerate()
            .filter(|(_, (_, n))| (*n as f64 * hop_ms) < min_ms as f64)
            .min_by_key(|(_, (_, n))| *n)
            .map(|(i, _)| i);
        let Some(i) = short else { return r };
        let (_, n) = r[i];
        let target = match (i.checked_sub(1), (i + 1 < r.len()).then_some(i + 1)) {
            (Some(p), Some(q)) => {
                if r[q].1 > r[p].1 {
                    q
                } else {
                    p
                }
            }
            (Some(p), None) => p,
            (None, Some(q)) => q,
            (None, None) => return r,
        };
        r[target].1 += n;
        r.remove(i);
        // Komşular aynı akorsa birleşir.
        let mut merged: Vec<(u8, usize)> = Vec::with_capacity(r.len());
        for (s, n) in r.drain(..) {
            match merged.last_mut() {
                Some((p, m)) if *p == s => *m += n,
                _ => merged.push((s, n)),
            }
        }
        r = merged;
    }
}

pub fn state_chord(s: u8) -> Chord {
    Chord::from_template_index(s as usize)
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

pub fn hop_ms() -> f64 {
    HOP as f64 * 1000.0 / f64::from(crate::dsp::ANALYSIS_RATE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(chords: &[usize]) -> Frame {
        let mut c = [0.0f32; 12];
        for &i in chords {
            c[i] = 1.0;
        }
        let n = c.iter().map(|x| x * x).sum::<f32>().sqrt();
        for x in &mut c {
            *x /= n;
        }
        Frame {
            chroma: c,
            silent: false,
        }
    }

    #[test]
    fn single_noisy_frame_does_not_flip() {
        let c = frame(&[0, 4, 7]);
        let mut fs: Vec<Frame> = (0..10).map(|_| frame(&[0, 4, 7])).collect();
        fs[5] = frame(&[2, 5, 9]);
        let _ = c;
        let path = viterbi(&fs);
        assert!(path.iter().all(|&s| s == 0));
    }

    #[test]
    fn min_duration_merges_short_runs() {
        // 5 kare × 186 ms; 2 karelik (372 ms) koşu atılır.
        let path = [0u8, 0, 0, 0, 5, 5, 0, 0, 0];
        let r = enforce_min_duration(&path, 185.76, 500);
        assert_eq!(r, vec![(0, 9)]);
        let path = [0u8, 0, 0, 7, 7, 7, 7];
        let r = enforce_min_duration(&path, 185.76, 500);
        assert_eq!(r, vec![(0, 3), (7, 4)]);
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
}
