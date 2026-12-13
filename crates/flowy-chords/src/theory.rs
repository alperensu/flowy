//! Müzik kuramı türleri.

use serde::{Deserialize, Serialize};

const NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// Perde sınıfı: 0 = Do (C) … 11 = Si (B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8")]
pub struct PitchClass(u8);

impl TryFrom<u8> for PitchClass {
    type Error = &'static str;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if value < 12 {
            Ok(Self(value))
        } else {
            Err("perde sınıfı 0..12 aralığında olmalı")
        }
    }
}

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
    Dom7,
    Maj7,
    Min7,
    Dim,
    Aug,
    Sus2,
    Sus4,
    HalfDim7,
    /// Akor yok (sessizlik ya da belirsiz).
    None,
}

impl Quality {
    pub(crate) const DETECTABLE: [Self; 10] = [
        Self::Maj,
        Self::Min,
        Self::Dom7,
        Self::Maj7,
        Self::Min7,
        Self::Dim,
        Self::Aug,
        Self::Sus2,
        Self::Sus4,
        Self::HalfDim7,
    ];

    pub(crate) const fn intervals(self) -> &'static [usize] {
        match self {
            Self::Maj => &[0, 4, 7],
            Self::Min => &[0, 3, 7],
            Self::Dom7 => &[0, 4, 7, 10],
            Self::Maj7 => &[0, 4, 7, 11],
            Self::Min7 => &[0, 3, 7, 10],
            Self::Dim => &[0, 3, 6],
            Self::Aug => &[0, 4, 8],
            Self::Sus2 => &[0, 2, 7],
            Self::Sus4 => &[0, 5, 7],
            Self::HalfDim7 => &[0, 3, 6, 10],
            Self::None => &[],
        }
    }

    const fn suffix(self) -> &'static str {
        match self {
            Self::Maj | Self::None => "",
            Self::Min => "m",
            Self::Dom7 => "7",
            Self::Maj7 => "maj7",
            Self::Min7 => "m7",
            Self::Dim => "dim",
            Self::Aug => "aug",
            Self::Sus2 => "sus2",
            Self::Sus4 => "sus4",
            Self::HalfDim7 => "m7b5",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Chord {
    pub root: PitchClass,
    pub quality: Quality,
    /// Kökten farklı bir bas notası (çevrim).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bass: Option<PitchClass>,
}

impl Chord {
    /// "N": akor yok.
    pub const NONE: Chord = Chord {
        root: PitchClass::new(0),
        quality: Quality::None,
        bass: None,
    };

    pub const fn new(root: PitchClass, quality: Quality) -> Chord {
        Chord {
            root,
            quality,
            bass: None,
        }
    }

    pub fn is_none(self) -> bool {
        self.quality == Quality::None
    }

    /// Yarım ses cinsinden kaydırır; "akor yok" değişmez.
    pub fn transpose(self, semitones: i32) -> Chord {
        if self.is_none() {
            self
        } else {
            Chord {
                root: self.root.transpose(semitones),
                quality: self.quality,
                bass: self.bass.map(|bass| bass.transpose(semitones)),
            }
        }
    }

    /// "C", "Am", "F#", "N.C."
    pub fn name(self) -> String {
        if self.is_none() {
            return "N.C.".to_string();
        }
        let mut name = format!("{}{}", self.root.name(), self.quality.suffix());
        if let Some(bass) = self.bass.filter(|&bass| bass != self.root) {
            name.push('/');
            name.push_str(bass.name());
        }
        name
    }

    #[cfg(test)]
    pub(crate) fn template_index(self) -> Option<usize> {
        Quality::DETECTABLE
            .iter()
            .position(|&q| q == self.quality)
            .map(|index| index * 12 + self.root.index())
    }

    pub(crate) fn from_template_index(i: usize) -> Chord {
        Quality::DETECTABLE
            .get(i / 12)
            .map_or(Chord::NONE, |&quality| {
                Chord::new(PitchClass::new((i % 12) as i32), quality)
            })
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
        let inversion = Chord {
            bass: Some(PitchClass::new(4)),
            ..Chord::new(PitchClass::new(0), Quality::Maj7)
        };
        assert_eq!(inversion.name(), "Cmaj7/E");
        assert_eq!(inversion.transpose(2).name(), "Dmaj7/F#");
        let json = serde_json::to_string(&inversion).unwrap();
        assert_eq!(serde_json::from_str::<Chord>(&json).unwrap(), inversion);
        let old = serde_json::from_str::<Chord>(r#"{"root":0,"quality":"Maj"}"#).unwrap();
        assert_eq!(old.name(), "C");
        assert!(serde_json::from_str::<Chord>(r#"{"root":0,"quality":"Maj","bass":12}"#).is_err());
    }

    #[test]
    fn template_index_roundtrip() {
        for i in 0..Quality::DETECTABLE.len() * 12 {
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
