//! Gösterim matematiği: transpoze ve kapo.
//!
//! Transpoze, parçanın tonunu yarım ses kaydırır (duyulan akorlar). Kapo (yalnız gitar),
//! duyulan akoru kapo perdesi kadar aşağıdaki şekille çalmayı sağlar: şekil = duyulan − kapo.

use crate::theory::Chord;
use crate::voicings::Instrument;

pub const MAX_TRANSPOSE: i32 = 11;
pub const MAX_CAPO: u8 = 7;

pub fn clamp_transpose(t: i32) -> i32 {
    t.clamp(-MAX_TRANSPOSE, MAX_TRANSPOSE)
}

/// Kapo yalnız gitarda geçerlidir.
pub fn effective_capo(instrument: Instrument, capo: u8) -> u8 {
    if instrument == Instrument::Guitar {
        capo.min(MAX_CAPO)
    } else {
        0
    }
}

/// Duyulan akor (transpoze edilmiş).
pub fn sounding(chord: Chord, transpose: i32) -> Chord {
    chord.transpose(clamp_transpose(transpose))
}

/// Çalınacak şekil: transpoze edilmiş akorun kapo kadar aşağısı.
pub fn shape(chord: Chord, transpose: i32, instrument: Instrument, capo: u8) -> Chord {
    sounding(chord, transpose).transpose(-i32::from(effective_capo(instrument, capo)))
}

/// "+2", "−3", "0"
pub fn transpose_label(t: i32) -> String {
    match t.cmp(&0) {
        std::cmp::Ordering::Greater => format!("+{t}"),
        std::cmp::Ordering::Less => format!("−{}", -t),
        std::cmp::Ordering::Equal => "0".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theory::{PitchClass, Quality};

    fn am() -> Chord {
        Chord::new(PitchClass::new(9), Quality::Min)
    }

    #[test]
    fn transpose_shifts_names() {
        assert_eq!(sounding(am(), 2).name(), "Bm");
        assert_eq!(sounding(am(), -2).name(), "Gm");
        assert_eq!(sounding(am(), 99).name(), "G#m");
        assert_eq!(sounding(Chord::NONE, 5), Chord::NONE);
    }

    #[test]
    fn capo_lowers_the_shape() {
        // Duyulan Am, kapo 2: Gm şekli.
        assert_eq!(shape(am(), 0, Instrument::Guitar, 2).name(), "Gm");
        // Transpoze +2 (Bm) ve kapo 2: Am şekli.
        assert_eq!(shape(am(), 2, Instrument::Guitar, 2).name(), "Am");
        // Kapo 0: değişmez.
        assert_eq!(shape(am(), 0, Instrument::Guitar, 0), am());
        // Aşağı sarma: C, kapo 3 → A.
        let c = Chord::new(PitchClass::new(0), Quality::Maj);
        assert_eq!(shape(c, 0, Instrument::Guitar, 3).name(), "A");
    }

    #[test]
    fn capo_only_applies_to_guitar() {
        assert_eq!(shape(am(), 0, Instrument::Ukulele, 5), am());
        assert_eq!(shape(am(), 0, Instrument::Piano, 5), am());
        assert_eq!(effective_capo(Instrument::Guitar, 40), MAX_CAPO);
    }

    #[test]
    fn transpose_is_clamped() {
        assert_eq!(clamp_transpose(30), 11);
        assert_eq!(clamp_transpose(-30), -11);
        assert_eq!(transpose_label(3), "+3");
        assert_eq!(transpose_label(-3), "−3");
        assert_eq!(transpose_label(0), "0");
    }
}
