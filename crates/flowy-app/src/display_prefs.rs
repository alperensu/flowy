//! Renk teması, görünüm ayrıntıları ve yerel takvim.
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Timer, TimerMode};
use std::time::Duration;

use crate::{AppWindow, NowState, Settings, SettingsState};
use flowy_store::Store;

pub(crate) const KEY: &str = "ui.display_prefs";

#[derive(Debug, PartialEq, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, PartialEq, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Transition {
    #[default]
    Slide,
    Fade,
    None,
}

#[derive(Debug, PartialEq, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LyricSize {
    Small,
    #[default]
    Medium,
    Large,
}

#[derive(Debug, PartialEq, Clone, Copy, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct DisplayPrefs {
    pub theme: ThemeMode,
    pub transition: Transition,
    pub stagger: bool,
    pub ambient: bool,
    pub lyrics_open: bool,
    pub lyric_size: LyricSize,
    pub lyric_highlight: bool,
    pub seasonal: bool,
    /// Kapak ve zemin ışıması ile ses dalgaları gerçek ses düzeyiyle atar.
    pub pulse: bool,
}

impl Default for DisplayPrefs {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            transition: Transition::Slide,
            stagger: true,
            ambient: true,
            lyrics_open: true,
            lyric_size: LyricSize::Medium,
            lyric_highlight: true,
            seasonal: true,
            pulse: true,
        }
    }
}

impl DisplayPrefs {
    /// Depodaki kayıt; bozuk ya da bilinmeyen bir alan yalnız kendi değerini varsayılana
    /// döndürür (sürüm düşürme ya da elle düzenleme tüm görünüm tercihlerini silmez).
    pub fn load(store: &Store) -> Self {
        store
            .get::<serde_json::Value>(KEY)
            .map(|v| Self::lenient(&v))
            .unwrap_or_default()
    }

    fn lenient(v: &serde_json::Value) -> Self {
        fn field<T: serde::de::DeserializeOwned>(v: &serde_json::Value, key: &str, d: T) -> T {
            v.get(key)
                .and_then(|x| serde_json::from_value(x.clone()).ok())
                .unwrap_or(d)
        }
        let d = Self::default();
        Self {
            theme: field(v, "theme", d.theme),
            transition: field(v, "transition", d.transition),
            stagger: field(v, "stagger", d.stagger),
            ambient: field(v, "ambient", d.ambient),
            lyrics_open: field(v, "lyrics_open", d.lyrics_open),
            lyric_size: field(v, "lyric_size", d.lyric_size),
            lyric_highlight: field(v, "lyric_highlight", d.lyric_highlight),
            seasonal: field(v, "seasonal", d.seasonal),
            pulse: field(v, "pulse", d.pulse),
        }
    }

    /// Ayar dosyasında katı denetim: bilinmeyen alan ya da yanlış türde değer reddedilir.
    pub fn is_valid_export(v: &serde_json::Value) -> bool {
        let Some(map) = v.as_object() else {
            return false;
        };
        let known = serde_json::to_value(Self::default()).unwrap_or_default();
        map.keys().all(|k| known.get(k).is_some())
            && serde_json::from_value::<Self>(v.clone()).is_ok()
    }

    pub fn from_ui(ui: &AppWindow) -> Self {
        let s = ui.global::<SettingsState>();
        Self {
            theme: match s.get_theme_mode() {
                1 => ThemeMode::Light,
                2 => ThemeMode::System,
                _ => ThemeMode::Dark,
            },
            transition: match s.get_transition_style() {
                1 => Transition::Fade,
                2 => Transition::None,
                _ => Transition::Slide,
            },
            stagger: s.get_stagger_rows(),
            ambient: s.get_ambient_background(),
            lyrics_open: s.get_lyrics_default(),
            lyric_size: match s.get_lyric_size() {
                0 => LyricSize::Small,
                2 => LyricSize::Large,
                _ => LyricSize::Medium,
            },
            lyric_highlight: s.get_lyric_highlight(),
            seasonal: s.get_seasonal_effects(),
            pulse: s.get_rhythm_pulse(),
        }
    }

    pub fn apply(self, ui: &AppWindow) {
        let s = ui.global::<SettingsState>();
        let g = ui.global::<Settings>();
        s.set_theme_mode(self.theme as i32);
        s.set_transition_style(self.transition as i32);
        s.set_stagger_rows(self.stagger);
        s.set_ambient_background(self.ambient);
        s.set_lyrics_default(self.lyrics_open);
        s.set_lyric_size(self.lyric_size as i32);
        s.set_lyric_highlight(self.lyric_highlight);
        s.set_seasonal_effects(self.seasonal);
        s.set_rhythm_pulse(self.pulse);
        g.set_rhythm_pulse(self.pulse);
        g.set_transition_style(self.transition as i32);
        g.set_stagger_rows(self.stagger);
        g.set_ambient_background(self.ambient);
        g.set_lyric_highlight(self.lyric_highlight);
        g.set_lyric_scale(match self.lyric_size {
            LyricSize::Small => 0.83,
            LyricSize::Medium => 1.0,
            LyricSize::Large => 1.2,
        });
        ui.global::<NowState>().set_lyrics_visible(self.lyrics_open);
        refresh(ui);
    }
}

pub fn watch(ui: &AppWindow) -> Timer {
    let weak = ui.as_weak();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(ui) = weak.upgrade() {
            refresh(&ui);
            let s = ui.global::<SettingsState>();
            if s.get_system_animations() != crate::motion::system_animations() {
                crate::pages::settings::apply_motion(
                    &ui,
                    s.get_motion_level().clamp(0, 3) as u8,
                    s.get_motion_system(),
                );
            }
        }
    });
    timer
}

fn refresh(ui: &AppWindow) {
    let s = ui.global::<SettingsState>();
    let g = ui.global::<Settings>();
    let light = match s.get_theme_mode() {
        1 => true,
        2 => windows_light_theme(),
        _ => false,
    };
    if g.get_light_theme() != light {
        g.set_light_theme(light);
    }
    let effect = if s.get_seasonal_effects() {
        seasonal_effect(local_day)
    } else {
        0
    };
    if g.get_seasonal_effect() != effect {
        g.set_seasonal_effect(effect);
    }
}

fn seasonal_effect(clock: impl FnOnce() -> (u16, u16)) -> i32 {
    match clock() {
        (12, 20..=31) | (1, 1..=6) => 1,
        (4, 23) | (5, 19) | (8, 30) | (10, 29) => 2,
        _ => 0,
    }
}

#[cfg(windows)]
fn local_day() -> (u16, u16) {
    let mut t = windows_sys::Win32::Foundation::SYSTEMTIME::default();
    // SAFETY: API geçerli, yazılabilir SYSTEMTIME yapısını doldurur.
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    (t.wMonth, t.wDay)
}

#[cfg(not(windows))]
fn local_day() -> (u16, u16) {
    (0, 0)
}

#[cfg(windows)]
fn windows_light_theme() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut value = 0u32;
    let mut size = 4;
    // SAFETY: RegGetValueW writes at most four bytes into a writable DWORD.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok() && value != 0
}

#[cfg(not(windows))]
fn windows_light_theme() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::seasonal_effect;

    #[test]
    fn local_dates_include_both_snow_boundaries_and_national_days() {
        for (m, d, expected) in [
            (12, 19, 0),
            (12, 20, 1),
            (12, 31, 1),
            (1, 1, 1),
            (1, 6, 1),
            (1, 7, 0),
            (4, 23, 2),
            (5, 19, 2),
            (8, 30, 2),
            (10, 29, 2),
            (10, 30, 0),
        ] {
            assert_eq!(seasonal_effect(|| (m, d)), expected);
        }
    }
}
