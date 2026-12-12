//! Hareket seviyesi: Slint `Motion` global'iyle aynı süre tablosu. Rust tarafındaki
//! zamanlayıcılar (zemin çapraz geçişi, sayfa kapağı bırakma) animasyonla aynı süreyi bekler.

use std::cell::Cell;
use std::time::Duration;

/// 0 Kapalı, 1 Sade, 2 Dengeli, 3 Gösterişli.
pub const LEVEL_OFF: u8 = 0;
pub const LEVEL_CALM: u8 = 1;
pub const LEVEL_BALANCED: u8 = 2;
pub const LEVEL_RICH: u8 = 3;

/// Kayıtlı seviye, Windows animasyonları kapalıyken ve izleniyorsa en çok "Sade" olur.
/// Yazılım çiziminde (hafif mod) seçilen hazır ayar ne olursa olsun "Kapalı"dır.
pub fn effective_level(
    stored: u8,
    follow_system: bool,
    system_animations: bool,
    light: bool,
) -> u8 {
    if light {
        return LEVEL_OFF;
    }
    let l = stored.min(LEVEL_RICH);
    if follow_system && !system_animations {
        l.min(LEVEL_CALM)
    } else {
        l
    }
}

/// Üzerine gelme, basma (Slint `Motion.fast`).
pub fn fast(level: u8) -> Duration {
    ms(level, [0, 90, 120, 140])
}

/// Sayfa, panel (Slint `Motion.base`).
pub fn base(level: u8) -> Duration {
    ms(level, [0, 160, 220, 280])
}

/// Zemin, kapak geçişi (Slint `Motion.slow`).
pub fn slow(level: u8) -> Duration {
    ms(level, [0, 240, 420, 600])
}

fn ms(level: u8, table: [u64; 4]) -> Duration {
    Duration::from_millis(table[usize::from(level.min(LEVEL_RICH))])
}

thread_local! {
    /// UI iş parçacığındaki etkin seviye (zamanlayıcılar okur).
    static LEVEL: Cell<u8> = const { Cell::new(LEVEL_BALANCED) };
}

/// Etkin seviyeyi kaydeder (UI iş parçacığı). Slint tarafına ayrıca `Settings.motion-level` yazılır.
pub fn set_current(level: u8) {
    LEVEL.with(|l| l.set(level.min(LEVEL_RICH)));
}

pub fn current() -> u8 {
    LEVEL.with(|l| l.get())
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
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_zero_has_no_duration() {
        assert_eq!(fast(0), Duration::ZERO);
        assert_eq!(base(0), Duration::ZERO);
        assert_eq!(slow(0), Duration::ZERO);
    }

    #[test]
    fn tables_match_slint() {
        assert_eq!(fast(1).as_millis(), 90);
        assert_eq!(base(2).as_millis(), 220);
        assert_eq!(slow(3).as_millis(), 600);
        // Aralık dışı seviye en üst seviyeye kırpılır.
        assert_eq!(slow(9).as_millis(), 600);
    }

    #[test]
    fn system_setting_caps_at_calm() {
        assert_eq!(effective_level(3, true, false, false), 1);
        assert_eq!(effective_level(0, true, false, false), 0);
        assert_eq!(effective_level(3, false, false, false), 3);
        assert_eq!(effective_level(2, true, true, false), 2);
        assert_eq!(effective_level(7, false, true, false), 3);
    }

    #[test]
    fn light_render_forces_motion_off() {
        for stored in 0..=3 {
            assert_eq!(effective_level(stored, false, true, true), LEVEL_OFF);
        }
    }
}
