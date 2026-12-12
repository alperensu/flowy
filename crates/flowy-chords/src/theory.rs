//! Müzik kuramı türleri.

use serde::{Deserialize, Serialize};

const NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// Perde sınıfı: 0 = Do (C) … 11 = Si (B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PitchClass(u8);

impl PitchClass {
    pub const fn new(v: i32) -> PitchClass {
        PitchClass(v.rem_euclid(12) as u8)
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }

    pub const fn transpose(self, semitones: i32) -> PitchClass {
        PitchClass::new(self.0 as i32 + semitones)
    }

    pub fn name(self) -> &'static str {
        NAMES[self.index()]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Quality {
    Maj,
    Min,
    /// Akor yok (sessizlik ya da belirsiz).
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Chord {
    pub root: PitchClass,
    pub quality: Quality,
}

impl Chord {
    /// "N": akor yok.
    pub const NONE: Chord = Chord {
        root: PitchClass::new(0),
        quality: Quality::None,
    };

    pub const fn new(root: PitchClass, quality: Quality) -> Chord {
        Chord { root, quality }
    }

    pub fn is_none(self) -> bool {
        self.quality == Quality::None
    }

    /// Yarım ses cinsinden kaydırır; "akor yok" değişmez.
    pub fn transpose(self, semitones: i32) -> Chord {
        if self.is_none() {
            self
        } else {
            Chord::new(self.root.transpose(semitones), self.quality)
        }
    }

    /// "C", "Am", "F#", "N.C."
    pub fn name(self) -> String {
        match self.quality {
            Quality::Maj => self.root.name().to_string(),
            Quality::Min => format!("{}m", self.root.name()),
            Quality::None => "N.C.".to_string(),
        }
    }

    /// 0..12 (majör) ve 12..24 (minör) şablon sırası; akor yoksa `None`.
    #[cfg(test)]
    pub(crate) fn template_index(self) -> Option<usize> {
        match self.quality {
            Quality::Maj => Some(self.root.index()),
            Quality::Min => Some(12 + self.root.index()),
            Quality::None => None,
        }
    }

    pub(crate) fn from_template_index(i: usize) -> Chord {
        match i {
            0..12 => Chord::new(PitchClass::new(i as i32), Quality::Maj),
            12..24 => Chord::new(PitchClass::new(i as i32 - 12), Quality::Min),
            _ => Chord::NONE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChordSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub chord: Chord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Major,
    Minor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    pub tonic: PitchClass,
    pub mode: Mode,
}

impl Key {
    /// "A minör", "C majör"
    pub fn name_tr(self) -> String {
        let mode = match self.mode {
            Mode::Major => "majör",
            Mode::Minor => "minör",
        };
        format!("{} {mode}", self.tonic.name())
    }
}

/// Bir parçanın akor çözümlemesi.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Analysis {
    pub segments: Vec<ChordSegment>,
    pub key: Option<Key>,
    pub duration_ms: u64,
}

impl Analysis {
    /// `ms` anını kapsayan bölümün sırası (başlangıçtan önce ilk, sondan sonra son bölüm).
    pub fn index_at(&self, ms: u64) -> Option<usize> {
        if self.segments.is_empty() {
            return None;
        }
        let after = self.segments.partition_point(|s| s.start_ms <= ms);
        Some(after.saturating_sub(1))
    }

    /// `index`ten sonraki `n` farklı bölüm (akor yok olanlar dahil).
    pub fn upcoming(&self, index: usize, n: usize) -> &[ChordSegment] {
        let from = (index + 1).min(self.segments.len());
        let to = (from + n).min(self.segments.len());
        &self.segments[from..to]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_transpose() {
        let am = Chord::new(PitchClass::new(9), Quality::Min);
        assert_eq!(am.name(), "Am");
        assert_eq!(am.transpose(3).name(), "Cm");
        assert_eq!(am.transpose(-10).name(), "Bm");
        assert_eq!(Chord::NONE.transpose(5), Chord::NONE);
        assert_eq!(Chord::NONE.name(), "N.C.");
        assert_eq!(PitchClass::new(-1).name(), "B");
    }

    #[test]
    fn template_index_roundtrip() {
        for i in 0..24 {
            assert_eq!(Chord::from_template_index(i).template_index(), Some(i));
        }
        assert_eq!(Chord::NONE.template_index(), None);
    }

    #[test]
    fn key_name() {
        let k = Key {
            tonic: PitchClass::new(9),
            mode: Mode::Minor,
        };
        assert_eq!(k.name_tr(), "A minör");
    }

    #[test]
    fn index_at_boundaries() {
        let c = Chord::new(PitchClass::new(0), Quality::Maj);
        let seg = |a, b| ChordSegment {
            start_ms: a,
            end_ms: b,
            chord: c,
        };
        let a = Analysis {
            segments: vec![seg(0, 1000), seg(1000, 2000)],
            key: None,
            duration_ms: 2000,
        };
        assert_eq!(a.index_at(0), Some(0));
        assert_eq!(a.index_at(999), Some(0));
        assert_eq!(a.index_at(1000), Some(1));
        assert_eq!(a.index_at(99_999), Some(1));
        assert_eq!(a.upcoming(0, 3).len(), 1);
        assert!(a.upcoming(1, 3).is_empty());
        let empty = Analysis {
            segments: vec![],
            key: None,
            duration_ms: 0,
        };
        assert_eq!(empty.index_at(5), None);
    }
}
