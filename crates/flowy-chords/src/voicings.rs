//! Enstrüman diyagramları: gitar ve ukulele perde dizilimleri ile piyano tuşları (sabit tablo).
//!
//! Perde sayıları: -1 çalınmaz (susturulmuş), 0 boş tel, n = n. perde. Gitar telleri kalından
//! inceye E A D G B e; ukulele G C E A (re-entrant).

use crate::theory::{Chord, Quality};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Instrument {
    Guitar,
    Ukulele,
    Piano,
}

impl Instrument {
    pub fn from_index(i: i32) -> Instrument {
        match i {
            1 => Instrument::Ukulele,
            2 => Instrument::Piano,
            _ => Instrument::Guitar,
        }
    }

    pub fn index(self) -> i32 {
        match self {
            Instrument::Guitar => 0,
            Instrument::Ukulele => 1,
            Instrument::Piano => 2,
        }
    }

    pub fn name_tr(self) -> &'static str {
        match self {
            Instrument::Guitar => "Gitar",
            Instrument::Ukulele => "Ukulele",
            Instrument::Piano => "Piyano",
        }
    }
}

const X: i8 = -1;

/// Majör gitar akorları, kök C, C#, D, D#, E, F, F#, G, G#, A, A#, B sırasıyla.
pub const GUITAR_MAJ: [[i8; 6]; 12] = [
    [X, 3, 2, 0, 1, 0],
    [X, 4, 6, 6, 6, 4],
    [X, X, 0, 2, 3, 2],
    [X, 6, 8, 8, 8, 6],
    [0, 2, 2, 1, 0, 0],
    [1, 3, 3, 2, 1, 1],
    [2, 4, 4, 3, 2, 2],
    [3, 2, 0, 0, 0, 3],
    [4, 6, 6, 5, 4, 4],
    [X, 0, 2, 2, 2, 0],
    [X, 1, 3, 3, 3, 1],
    [X, 2, 4, 4, 4, 2],
];

/// Minör gitar akorları (aynı kök sırası).
pub const GUITAR_MIN: [[i8; 6]; 12] = [
    [X, 3, 5, 5, 4, 3],
    [X, 4, 6, 6, 5, 4],
    [X, X, 0, 2, 3, 1],
    [X, 6, 8, 8, 7, 6],
    [0, 2, 2, 0, 0, 0],
    [1, 3, 3, 1, 1, 1],
    [2, 4, 4, 2, 2, 2],
    [3, 5, 5, 3, 3, 3],
    [4, 6, 6, 4, 4, 4],
    [X, 0, 2, 2, 1, 0],
    [X, 1, 3, 3, 2, 1],
    [X, 2, 4, 4, 3, 2],
];

/// Ukulele (G C E A) majör.
pub const UKULELE_MAJ: [[i8; 4]; 12] = [
    [0, 0, 0, 3],
    [1, 1, 1, 4],
    [2, 2, 2, 0],
    [0, 3, 3, 1],
    [4, 4, 4, 2],
    [2, 0, 1, 0],
    [3, 1, 2, 1],
    [0, 2, 3, 2],
    [5, 3, 4, 3],
    [2, 1, 0, 0],
    [3, 2, 1, 1],
    [4, 3, 2, 2],
];

/// Ukulele (G C E A) minör.
pub const UKULELE_MIN: [[i8; 4]; 12] = [
    [0, 3, 3, 3],
    [1, 1, 0, 4],
    [2, 2, 1, 0],
    [3, 3, 2, 1],
    [0, 4, 3, 2],
    [1, 0, 1, 3],
    [2, 1, 2, 0],
    [0, 2, 3, 1],
    [1, 3, 4, 2],
    [2, 0, 0, 0],
    [3, 1, 1, 1],
    [4, 2, 2, 2],
];

pub fn guitar(chord: Chord) -> Option<[i8; 6]> {
    match chord.quality {
        Quality::Maj => Some(GUITAR_MAJ[chord.root.index()]),
        Quality::Min => Some(GUITAR_MIN[chord.root.index()]),
        Quality::None => None,
    }
}

pub fn ukulele(chord: Chord) -> Option<[i8; 4]> {
    match chord.quality {
        Quality::Maj => Some(UKULELE_MAJ[chord.root.index()]),
        Quality::Min => Some(UKULELE_MIN[chord.root.index()]),
        Quality::None => None,
    }
}

/// Akorun perde sınıfları (C = 0 … B = 11): kök, üçlü, beşli.
pub fn piano_keys(chord: Chord) -> Option<[bool; 12]> {
    let third = match chord.quality {
        Quality::Maj => 4,
        Quality::Min => 3,
        Quality::None => return None,
    };
    let mut keys = [false; 12];
    let r = chord.root.index();
    for step in [0, third, 7] {
        keys[(r + step) % 12] = true;
    }
    Some(keys)
}

/// Diyagramın görünür penceresi: ilk perde (1 ya da en alçak basılan) ve 4–5 perde.
pub fn base_fret(frets: &[i8]) -> i8 {
    let max = frets.iter().copied().max().unwrap_or(0);
    if max <= 4 {
        return 1;
    }
    frets.iter().copied().filter(|&f| f > 0).min().unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theory::PitchClass;

    /// Açık tel notaları (pitch class): gitar E A D G B e, ukulele G C E A.
    const GUITAR_OPEN: [usize; 6] = [4, 9, 2, 7, 11, 4];
    const UKULELE_OPEN: [usize; 4] = [7, 0, 4, 9];

    fn chord_set(root: usize, q: Quality) -> [bool; 12] {
        piano_keys(Chord::new(PitchClass::new(root as i32), q)).unwrap()
    }

    fn check(open: &[usize], frets: &[i8], root: usize, q: Quality) {
        let want = chord_set(root, q);
        let mut got = [false; 12];
        let mut lowest: Option<usize> = None;
        for (s, &f) in frets.iter().enumerate() {
            if f < 0 {
                continue;
            }
            let pc = (open[s] + f as usize) % 12;
            assert!(want[pc], "{frets:?} kök {root} {q:?}: {pc} akor sesi değil");
            got[pc] = true;
            lowest.get_or_insert(pc);
        }
        assert_eq!(got, want, "{frets:?} kök {root} {q:?}: eksik ses");
    }

    #[test]
    fn guitar_table_is_correct_for_all_24_chords() {
        for root in 0..12 {
            check(&GUITAR_OPEN, &GUITAR_MAJ[root], root, Quality::Maj);
            check(&GUITAR_OPEN, &GUITAR_MIN[root], root, Quality::Min);
            // Bas ses kök olmalı.
            for (t, q) in [(&GUITAR_MAJ, Quality::Maj), (&GUITAR_MIN, Quality::Min)] {
                let frets = &t[root];
                let s = frets.iter().position(|&f| f >= 0).unwrap();
                assert_eq!(
                    (GUITAR_OPEN[s] + frets[s] as usize) % 12,
                    root,
                    "{q:?} {root}"
                );
            }
        }
    }

    #[test]
    fn ukulele_table_is_correct_for_all_24_chords() {
        for root in 0..12 {
            check(&UKULELE_OPEN, &UKULELE_MAJ[root], root, Quality::Maj);
            check(&UKULELE_OPEN, &UKULELE_MIN[root], root, Quality::Min);
        }
    }

    #[test]
    fn piano_keys_triads() {
        let c = piano_keys(Chord::new(PitchClass::new(0), Quality::Maj)).unwrap();
        let on: Vec<usize> = (0..12).filter(|&i| c[i]).collect();
        assert_eq!(on, vec![0, 4, 7]);
        let am = piano_keys(Chord::new(PitchClass::new(9), Quality::Min)).unwrap();
        let on: Vec<usize> = (0..12).filter(|&i| am[i]).collect();
        assert_eq!(on, vec![0, 4, 9]);
        assert!(piano_keys(Chord::NONE).is_none());
        assert!(guitar(Chord::NONE).is_none());
        assert!(ukulele(Chord::NONE).is_none());
    }

    #[test]
    fn base_fret_window() {
        assert_eq!(base_fret(&[X, 3, 2, 0, 1, 0]), 1);
        assert_eq!(base_fret(&[X, 4, 6, 6, 6, 4]), 4);
        assert_eq!(base_fret(&[1, 3, 3, 2, 1, 1]), 1);
    }

    #[test]
    fn instrument_index_roundtrip() {
        for i in 0..3 {
            assert_eq!(Instrument::from_index(i).index(), i);
        }
        assert_eq!(Instrument::from_index(99), Instrument::Guitar);
    }
}
