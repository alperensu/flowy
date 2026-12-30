//! Etkin hareket seviyesi ve sürükleme yönünü yumuşatan sönümlü yay.

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// 0 Kapalı, 1 Sade, 2 Dengeli, 3 Gösterişli.
pub const LEVEL_OFF: u8 = 0;
pub const LEVEL_CALM: u8 = 1;
pub const LEVEL_BALANCED: u8 = 2;
pub const LEVEL_RICH: u8 = 3;

/// Kayıtlı seviye, Windows animasyonları kapalıyken ve izleniyorsa en çok "Sade" olur.
/// Yazılım çiziminde hareket en çok "Sade" olur.
pub fn effective_level(
    stored: u8,
    follow_system: bool,
    system_animations: bool,
    light: bool,
) -> u8 {
    if follow_system && !system_animations {
        return LEVEL_OFF;
    }
    if light {
        return stored.min(LEVEL_CALM);
    }
    stored.min(LEVEL_RICH)
}

/// İşaretçinin hızından beslenen, sönümlü harmonik yay. Kapalı çözüm, geciken
/// karelerde de kararlıdır. Küçük değerler sıfıra oturur ve görseli uyandırmaz.
#[derive(Debug, Default)]
pub(crate) struct Spring {
    value: f32,
    velocity: f32,
}

impl Spring {
    pub(crate) fn advance(&mut self, target: f32, dt: Duration) -> f32 {
        let t = dt.as_secs_f32();
        let (decay, frequency) = (19.0, 29.0);
        let displacement = self.value - target;
        let b = (self.velocity + decay * displacement) / frequency;
        let (sin, cos) = (frequency * t).sin_cos();
        let envelope = (-decay * t).exp();
        let wave = displacement * cos + b * sin;
        self.value = target + envelope * wave;
        self.velocity = envelope * (frequency * (b * cos - displacement * sin) - decay * wave);
        if (self.value - target).abs() < 0.006 && self.velocity.abs() < 0.12 {
            self.value = target;
            self.velocity = 0.0;
        }
        self.value
    }
}

/// Windows "Animasyonları göster" (Erişilebilirlik → Görsel efektler) açık mı.
#[cfg(target_os = "windows")]
pub fn system_animations() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };
    let mut on: i32 = 1;
    // SAFETY: SPI_GETCLIENTAREAANIMATION bir BOOL yazar; işaretçi yerel değişkene.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            &mut on as *mut i32 as *mut _,
            0,
        )
    };
    ok == 0 || on != 0
}

#[cfg(not(target_os = "windows"))]
pub fn system_animations() -> bool {
    SYSTEM_ANIMATIONS.load(Ordering::Relaxed)
}

/// Telefonda "animasyonları kaldır" ayarı (`ValueAnimator.areAnimatorsEnabled`): platform köprüsü
/// açılışta, geri dönüşte ve odak gelince yazar. Windows kendi ayarını her okumada sorar.
static SYSTEM_ANIMATIONS: AtomicBool = AtomicBool::new(true);

pub fn set_system_animations(on: bool) {
    SYSTEM_ANIMATIONS.store(on, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_overshoots_within_limits_then_settles() {
        let mut spring = Spring::default();
        let frame = Duration::from_millis(8);
        let peak = (0..60)
            .map(|_| spring.advance(1.0, frame))
            .fold(0.0_f32, f32::max);
        assert!((1.05..1.18).contains(&peak), "{peak}");
        assert_eq!(spring.advance(1.0, frame), 1.0);
        for _ in 0..60 {
            assert!(spring.advance(0.0, frame).abs() <= 1.0);
        }
        assert_eq!(spring.advance(0.0, frame), 0.0);
        assert_eq!(spring.advance(-1.0, Duration::from_secs(1)), -1.0);
    }

    #[test]
    fn system_setting_disables_motion() {
        assert_eq!(effective_level(3, true, false, false), 0);
        assert_eq!(effective_level(0, true, false, false), 0);
        assert_eq!(effective_level(3, false, false, false), 3);
        assert_eq!(effective_level(2, true, true, false), 2);
        assert_eq!(effective_level(7, false, true, false), 3);
    }

    #[test]
    fn light_render_caps_at_calm() {
        for stored in 0..=3 {
            assert_eq!(
                effective_level(stored, false, true, true),
                stored.min(LEVEL_CALM)
            );
        }
    }
}
