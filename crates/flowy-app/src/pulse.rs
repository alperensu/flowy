//! Ritim nabzı: çıkış düzeyinin arayüze düşük hızda ve kilitsiz taşınması.
//!
//! Ses motoru, çıkış geri çağrısında duyulan düzeyi (RMS, kısa bırakmalı zarf) bir
//! `AtomicU32` içine yazar; ses ayrılması ve kilit yoktur. Arayüz bu değeri yalnız pencere
//! görünürken, müzik çalarken ve hareket Dengeli ya da üstündeyken ~30 Hz örnekler
//! (`app.slint` zamanlayıcısı); başka zaman hiç okunmaz.
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, OnceLock};

use slint::ComponentHandle;

use crate::{AppState, AppWindow};

static SOURCE: OnceLock<Arc<AtomicU32>> = OnceLock::new();

/// Ses motoru açılınca düzey kaynağını bağlar (bir kez).
pub fn set_source(source: Arc<AtomicU32>) {
    let _ = SOURCE.set(source);
}

/// Ham RMS (müzikte tipik 0,05-0,3) → arayüz nabzı 0..1. Sessizlik 0; 0,29 ve üstü 1.
/// Karekök yakın bir eğri, düşük düzeyleri de görünür kılar.
pub fn pulse_from_rms(rms: f32) -> f32 {
    if !rms.is_finite() {
        return 0.0;
    }
    (rms * 3.5).clamp(0.0, 1.0).powf(0.7)
}

/// Şu anki nabız (kaynak bağlı değilse 0).
pub fn sample() -> f32 {
    SOURCE
        .get()
        .map_or(0.0, |s| pulse_from_rms(flowy_audio::read_level(s)))
}

pub fn install(ui: &AppWindow) {
    ui.global::<AppState>().on_sample_level(sample);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rms_maps_monotonically_into_the_unit_range() {
        assert_eq!(pulse_from_rms(0.0), 0.0);
        assert_eq!(pulse_from_rms(f32::NAN), 0.0);
        assert_eq!(pulse_from_rms(-1.0), 0.0);
        assert_eq!(pulse_from_rms(10.0), 1.0);
        let mut last = 0.0;
        for i in 1..=40 {
            let p = pulse_from_rms(i as f32 * 0.01);
            assert!(p >= last && p <= 1.0, "{i}: {p}");
            last = p;
        }
        // Sessiz bir pasaj (RMS 0,03) hâlâ görünür bir nabız verir.
        assert!(pulse_from_rms(0.03) > 0.2);
    }

    #[test]
    fn unbound_source_is_silent() {
        assert_eq!(sample(), pulse_from_rms(0.0));
    }
}
