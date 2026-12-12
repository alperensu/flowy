//! Enstrüman bölümü: çözümlemenin gösterime çevrilmesi (saf mantık, arayüzden bağımsız).

use std::sync::Arc;

use flowy_chords::display::{self, MAX_CAPO};
use flowy_chords::voicings::{self, Instrument};
use flowy_chords::{Analysis, Chord, Key, PitchClass};
use flowy_core::ChordsState;

/// Şeritte en çok bu kadar akor etiketi gösterilir (çok uzun parçalarda bellek sınırı).
const MAX_STRIP: usize = 1500;

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// Çözümleme istenmedi (bölüm kapalı ya da şarkı yok).
    Idle,
    Analyzing(f32),
    Ready(Arc<Analysis>),
    NeedsCache,
    Failed,
    BatterySaver,
}

impl Phase {
    /// Arayüzdeki durum numarası.
    pub fn code(&self) -> i32 {
        match self {
            Phase::Idle => 0,
            Phase::Analyzing(_) => 1,
            Phase::Ready(_) => 2,
            Phase::NeedsCache => 3,
            Phase::Failed => 4,
            Phase::BatterySaver => 5,
        }
    }
}

/// Akor diyagramı: gitar/ukulele için perdeler, piyano için tuşlar.
#[derive(Debug, Clone, PartialEq)]
pub struct Diagram {
    pub name: String,
    pub frets: Vec<i32>,
    pub base_fret: i32,
    pub keys: Vec<bool>,
    pub root_pc: i32,
    pub has: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChordsPanel {
    pub track_key: String,
    pub phase: Phase,
    /// Bu oturumda seçilen enstrüman; yoksa ayardaki varsayılan.
    pub instrument: Option<Instrument>,
    pub transpose: i32,
    pub capo: u8,
}

impl Default for ChordsPanel {
    fn default() -> Self {
        ChordsPanel {
            track_key: String::new(),
            phase: Phase::Idle,
            instrument: None,
            transpose: 0,
            capo: 0,
        }
    }
}

impl ChordsPanel {
    /// Yeni şarkı: çözümleme, transpoze ve kapo sıfırlanır.
    pub fn track_changed(&mut self, key: &str) {
        self.track_key = key.to_string();
        self.phase = Phase::Idle;
        self.transpose = 0;
        self.capo = 0;
    }

    /// Çekirdekten gelen olay; başka şarkıya aitse yok sayılır. Değiştiyse `true`.
    pub fn apply_core(&mut self, key: &str, state: &ChordsState) -> bool {
        if key != self.track_key {
            return false;
        }
        self.phase = match state {
            ChordsState::Progress(p) => Phase::Analyzing(p.clamp(0.0, 1.0)),
            ChordsState::NeedsCache => Phase::NeedsCache,
            ChordsState::Ready(a) => Phase::Ready(a.clone()),
            ChordsState::Failed => Phase::Failed,
        };
        true
    }

    pub fn instrument_or(&self, default: Instrument) -> Instrument {
        self.instrument.unwrap_or(default)
    }

    pub fn step_transpose(&mut self, direction: i32) {
        self.transpose = display::clamp_transpose(self.transpose + direction.signum());
    }

    pub fn set_capo(&mut self, capo: i32) {
        self.capo = capo.clamp(0, i32::from(MAX_CAPO)) as u8;
    }

    fn analysis(&self) -> Option<&Arc<Analysis>> {
        match &self.phase {
            Phase::Ready(a) => Some(a),
            _ => None,
        }
    }

    fn shape(&self, chord: Chord, instrument: Instrument) -> Chord {
        display::shape(chord, self.transpose, instrument, self.capo)
    }

    /// Şeritteki etiketler (çalınacak şekil adları), bölüm sırasıyla.
    pub fn strip(&self, instrument: Instrument) -> Vec<String> {
        let Some(a) = self.analysis() else {
            return Vec::new();
        };
        a.segments
            .iter()
            .take(MAX_STRIP)
            .map(|s| self.shape(s.chord, instrument).name())
            .collect()
    }

    /// Çalma konumundaki bölümün şerit sırası (-1: yok).
    pub fn index_at(&self, pos_ms: u64) -> i32 {
        self.analysis()
            .and_then(|a| a.index_at(pos_ms))
            .map_or(-1, |i| i.min(MAX_STRIP - 1) as i32)
    }

    pub fn diagram(&self, pos_ms: u64, instrument: Instrument) -> Diagram {
        let none = Diagram {
            name: String::new(),
            frets: Vec::new(),
            base_fret: 1,
            keys: Vec::new(),
            root_pc: -1,
            has: false,
        };
        let Some(a) = self.analysis() else {
            return none;
        };
        let Some(seg) = a.index_at(pos_ms).map(|i| a.segments[i]) else {
            return none;
        };
        diagram_of(self.shape(seg.chord, instrument), instrument)
    }

    /// "Ton: A minör" (transpoze edilmiş); ton bulunamadıysa boş.
    pub fn key_text(&self) -> String {
        match self.analysis().and_then(|a| a.key) {
            Some(k) => format!("Ton: {}", transposed_key(k, self.transpose).name_tr()),
            None => String::new(),
        }
    }
}

pub fn transposed_key(k: Key, transpose: i32) -> Key {
    Key {
        tonic: PitchClass::transpose(k.tonic, display::clamp_transpose(transpose)),
        mode: k.mode,
    }
}

pub fn diagram_of(shape: Chord, instrument: Instrument) -> Diagram {
    let name = shape.name();
    let none = |name: String| Diagram {
        name,
        frets: Vec::new(),
        base_fret: 1,
        keys: Vec::new(),
        root_pc: -1,
        has: false,
    };
    if shape.is_none() {
        return none(name);
    }
    match instrument {
        Instrument::Guitar => voicings::guitar(shape).map_or(none(name.clone()), |f| Diagram {
            name,
            base_fret: i32::from(voicings::base_fret(&f)),
            frets: f.iter().map(|&x| i32::from(x)).collect(),
            keys: Vec::new(),
            root_pc: -1,
            has: true,
        }),
        Instrument::Ukulele => voicings::ukulele(shape).map_or(none(name.clone()), |f| Diagram {
            name,
            base_fret: i32::from(voicings::base_fret(&f)),
            frets: f.iter().map(|&x| i32::from(x)).collect(),
            keys: Vec::new(),
            root_pc: -1,
            has: true,
        }),
        Instrument::Piano => voicings::piano_keys(shape).map_or(none(name.clone()), |k| Diagram {
            name,
            frets: Vec::new(),
            base_fret: 1,
            keys: k.to_vec(),
            root_pc: shape.root.index() as i32,
            has: true,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_chords::{ChordSegment, Mode, Quality};

    fn analysis() -> Arc<Analysis> {
        let seg = |a, b, root, q| ChordSegment {
            start_ms: a,
            end_ms: b,
            chord: Chord::new(PitchClass::new(root), q),
        };
        Arc::new(Analysis {
            segments: vec![
                seg(0, 2000, 9, Quality::Min),
                seg(2000, 4000, 5, Quality::Maj),
                seg(4000, 6000, 0, Quality::Maj),
                seg(6000, 8000, 7, Quality::Maj),
            ],
            key: Some(Key {
                tonic: PitchClass::new(9),
                mode: Mode::Minor,
            }),
            duration_ms: 8000,
        })
    }

    fn ready() -> ChordsPanel {
        let mut p = ChordsPanel::default();
        p.track_changed("yt:1");
        assert!(p.apply_core("yt:1", &ChordsState::Ready(analysis())));
        p
    }

    #[test]
    fn events_for_other_tracks_are_ignored() {
        let mut p = ChordsPanel::default();
        p.track_changed("a");
        assert!(!p.apply_core("b", &ChordsState::NeedsCache));
        assert_eq!(p.phase, Phase::Idle);
        assert!(p.apply_core("a", &ChordsState::Progress(0.4)));
        assert_eq!(p.phase.code(), 1);
        assert!(p.apply_core("a", &ChordsState::NeedsCache));
        assert_eq!(p.phase.code(), 3);
    }

    #[test]
    fn strip_follows_position_and_transpose() {
        let mut p = ready();
        let g = Instrument::Guitar;
        assert_eq!(p.strip(g), ["Am", "F", "C", "G"]);
        assert_eq!(p.index_at(0), 0);
        assert_eq!(p.index_at(2500), 1);
        assert_eq!(p.index_at(99_999), 3);
        p.step_transpose(1);
        p.step_transpose(1);
        assert_eq!(p.strip(g), ["Bm", "G", "D", "A"]);
        assert_eq!(p.key_text(), "Ton: B minör");
        p.set_capo(2);
        assert_eq!(p.strip(g), ["Am", "F", "C", "G"]);
        // Kapo yalnız gitarda.
        assert_eq!(p.strip(Instrument::Piano), ["Bm", "G", "D", "A"]);
        assert_eq!(p.strip(Instrument::Ukulele), ["Bm", "G", "D", "A"]);
    }

    #[test]
    fn transpose_and_capo_are_clamped_and_reset_per_track() {
        let mut p = ready();
        for _ in 0..30 {
            p.step_transpose(1);
        }
        assert_eq!(p.transpose, 11);
        for _ in 0..30 {
            p.step_transpose(-1);
        }
        assert_eq!(p.transpose, -11);
        p.set_capo(99);
        assert_eq!(p.capo, 7);
        p.set_capo(-3);
        assert_eq!(p.capo, 0);
        p.track_changed("yt:2");
        assert_eq!((p.transpose, p.capo, p.phase.code()), (0, 0, 0));
        assert!(p.strip(Instrument::Guitar).is_empty());
    }

    #[test]
    fn diagrams_per_instrument() {
        let p = ready();
        let d = p.diagram(0, Instrument::Guitar);
        assert!(d.has);
        assert_eq!(d.name, "Am");
        assert_eq!(d.frets, [-1, 0, 2, 2, 1, 0]);
        let d = p.diagram(0, Instrument::Ukulele);
        assert_eq!(d.frets, [2, 0, 0, 0]);
        let d = p.diagram(0, Instrument::Piano);
        let on: Vec<usize> = (0..12).filter(|&i| d.keys[i]).collect();
        assert_eq!(on, [0, 4, 9]);
        assert_eq!(d.root_pc, 9);
        // G#m barre: perde penceresi 4. perdeden başlar.
        let mut p = ready();
        p.step_transpose(-1);
        let d = p.diagram(0, Instrument::Guitar);
        assert_eq!(d.name, "G#m");
        assert_eq!(d.base_fret, 4);
        // Açık şekiller 1. perdeden.
        let d = p.diagram(4500, Instrument::Guitar);
        assert_eq!((d.name.as_str(), d.base_fret), ("B", 1));
    }

    #[test]
    fn no_chord_has_no_diagram() {
        let mut p = ChordsPanel::default();
        p.track_changed("k");
        let a = Arc::new(Analysis {
            segments: vec![ChordSegment {
                start_ms: 0,
                end_ms: 1000,
                chord: Chord::NONE,
            }],
            key: None,
            duration_ms: 1000,
        });
        p.apply_core("k", &ChordsState::Ready(a));
        assert!(!p.diagram(0, Instrument::Guitar).has);
        assert_eq!(p.key_text(), "");
        assert_eq!(p.strip(Instrument::Guitar), ["N.C."]);
    }
}
