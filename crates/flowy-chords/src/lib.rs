//! Yerel akor tanıma: ses kaydından akor dizisi ve ton çıkarır (ağ yok, telifli içerik yok).
//!
//! Hat: tek kanallı PCM → ~11 kHz'e indirme → STFT → pitch-class (chroma) profili → 24
//! majör/minör akor şablonuyla eşleştirme (+ "N", akor yok) → Viterbi yumuşatma → en az 0,5 sn
//! süre → Krumhansl profilleriyle ton. Sonuç [`Analysis`] olarak döner; [`display`] ve
//! [`voicings`] çıktıyı gösterime (transpoze, kapo, diyagram) çevirir.

mod analyzer;
mod dsp;
mod recognize;
mod theory;

pub mod display;
pub mod voicings;

pub use analyzer::{ChordAnalyzer, analyze};
pub use theory::{Analysis, Chord, ChordSegment, Key, Mode, PitchClass, Quality};

/// Kayıt biçimi değişince artar; eski kayıtlar yeniden hesaplanır.
pub const ANALYSIS_VERSION: u32 = 1;
