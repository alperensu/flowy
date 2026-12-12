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

/// Kayıt için JSON.
pub fn to_json(a: &Analysis) -> Option<String> {
    serde_json::to_string(a).ok()
}

/// Kayıttan geri okuma; bozuk ya da tutarsız (sıralı değil) kayıt `None`.
pub fn from_json(s: &str) -> Option<Analysis> {
    let a: Analysis = serde_json::from_str(s).ok()?;
    let ordered = a
        .segments
        .windows(2)
        .all(|w| w[0].start_ms <= w[1].start_ms)
        && a.segments.iter().all(|s| s.start_ms <= s.end_ms);
    ordered.then_some(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_roundtrip_and_rejects_garbage() {
        let a = analyze(&vec![0.0; 44_100], 44_100);
        let j = to_json(&a).unwrap();
        assert_eq!(from_json(&j), Some(a));
        assert_eq!(from_json("{"), None);
        assert_eq!(
            from_json(
                "{\"segments\":[{\"start_ms\":9,\"end_ms\":1,\"chord\":{\"root\":0,\"quality\":\"None\"}}],\"key\":null,\"duration_ms\":9}"
            ),
            None
        );
    }
}
