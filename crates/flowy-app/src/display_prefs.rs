//! Renk teması, görünüm ayrıntıları ve yerel takvim.
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Timer, TimerMode};
use std::time::Duration;

use crate::{Animations, AppWindow, NowState, Settings, SettingsState};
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
pub(crate) struct AnimationPrefs {
    enabled: bool,
    style: u8,
    speed: u8,
    drag: bool,
    song: bool,
    buttons: bool,
    likes: bool,
    controls: bool,
    cards: bool,
    menus: bool,
    toasts: bool,
    panels: bool,
    pages: bool,
    sidebar: bool,
    snow: bool,
    holiday: bool,
}

impl Default for AnimationPrefs {
    fn default() -> Self {
        Self {
            enabled: true,
            style: 0,
            speed: 100,
            drag: true,
            song: true,
            buttons: true,
            likes: true,
            controls: true,
            cards: true,
            menus: true,
            toasts: true,
            panels: true,
            pages: true,
            sidebar: true,
            snow: true,
            holiday: true,
        }
    }
}

impl AnimationPrefs {
    fn normalized(mut self) -> Self {
        self.style = self.style.min(2);
        self.speed = self.speed.clamp(75, 150);
        self
    }

    fn lenient(v: &serde_json::Value) -> Self {
        fn field<T: serde::de::DeserializeOwned>(v: &serde_json::Value, key: &str, d: T) -> T {
            v.get(key)
                .and_then(|x| serde_json::from_value(x.clone()).ok())
                .unwrap_or(d)
        }
        let d = Self::default();
        Self {
            enabled: field(v, "enabled", d.enabled),
            style: field(v, "style", d.style),
            speed: field(v, "speed", d.speed),
            drag: field(v, "drag", d.drag),
            song: field(v, "song", d.song),
            buttons: field(v, "buttons", d.buttons),
            likes: field(v, "likes", d.likes),
            controls: field(v, "controls", d.controls),
            cards: field(v, "cards", d.cards),
            menus: field(v, "menus", d.menus),
            toasts: field(v, "toasts", d.toasts),
            panels: field(v, "panels", d.panels),
            pages: field(v, "pages", d.pages),
            sidebar: field(v, "sidebar", d.sidebar),
            snow: field(v, "snow", d.snow),
            holiday: field(v, "holiday", d.holiday),
        }
        .normalized()
    }

    fn from_ui(ui: &AppWindow) -> Self {
        let a = ui.global::<Animations>();
        Self {
            enabled: a.get_enabled(),
            style: a.get_style().clamp(0, 2) as u8,
            speed: a.get_speed().clamp(75, 150) as u8,
            drag: a.get_drag(),
            song: a.get_song(),
            buttons: a.get_buttons(),
            likes: a.get_likes(),
            controls: a.get_controls(),
            cards: a.get_cards(),
            menus: a.get_menus(),
            toasts: a.get_toasts(),
            panels: a.get_panels(),
            pages: a.get_pages(),
            sidebar: a.get_sidebar(),
            snow: a.get_snow(),
            holiday: a.get_holiday(),
        }
    }

    fn apply(self, ui: &AppWindow) {
        let a = ui.global::<Animations>();
        a.set_enabled(self.enabled);
        a.set_style(i32::from(self.style.min(2)));
        a.set_speed(i32::from(self.speed.clamp(75, 150)));
        a.set_drag(self.drag);
        a.set_song(self.song);
        a.set_buttons(self.buttons);
        a.set_likes(self.likes);
        a.set_controls(self.controls);
        a.set_cards(self.cards);
        a.set_menus(self.menus);
        a.set_toasts(self.toasts);
        a.set_panels(self.panels);
        a.set_pages(self.pages);
        a.set_sidebar(self.sidebar);
        a.set_snow(self.snow);
        a.set_holiday(self.holiday);
    }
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
    pub(crate) animations: AnimationPrefs,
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
            animations: AnimationPrefs::default(),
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
            animations: v
                .get("animations")
                .map(AnimationPrefs::lenient)
                .unwrap_or_default(),
        }
    }

    /// Ayar dosyasında katı denetim: bilinmeyen alan ya da yanlış türde değer reddedilir.
    pub fn is_valid_export(v: &serde_json::Value) -> bool {
        let Some(map) = v.as_object() else {
            return false;
        };
        let known = serde_json::to_value(Self::default()).unwrap_or_default();
        if !map.keys().all(|k| known.get(k).is_some()) {
            return false;
        }
        if let Some(anim) = map.get("animations") {
            let Some(anim_map) = anim.as_object() else {
                return false;
            };
            if !anim_map
                .keys()
                .all(|k| known.get("animations").and_then(|a| a.get(k)).is_some())
            {
                return false;
            }
        }
        serde_json::from_value::<Self>(v.clone())
            .is_ok_and(|d| d.animations.normalized() == d.animations)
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
            animations: AnimationPrefs::from_ui(ui),
        }
    }

    pub fn apply(self, ui: &AppWindow) {
        let s = ui.global::<SettingsState>();
        let g = ui.global::<Settings>();
        self.animations.apply(ui);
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
    use super::{AnimationPrefs, DisplayPrefs, KEY, seasonal_effect};

    #[test]
    fn animation_options_survive_existing_settings_storage() {
        let db = tempfile::tempdir().unwrap();
        let store = flowy_store::Store::open(&db.path().join("library.sqlite")).unwrap();
        store
            .set(KEY, &serde_json::json!({ "stagger": false }))
            .unwrap();
        let mut legacy = DisplayPrefs::load(&store);
        assert_eq!(legacy.animations, AnimationPrefs::default());
        assert!(!legacy.stagger);
        legacy.animations.drag = false;
        legacy.animations.enabled = false;
        legacy.animations.speed = 140;
        legacy.animations.style = 1;
        store.set(KEY, &legacy).unwrap();
        assert_eq!(DisplayPrefs::load(&store), legacy);
    }

    #[test]
    fn animation_prefs_load_ignores_unknown_fields_and_clamps_ranges() {
        let db = tempfile::tempdir().unwrap();
        let store = flowy_store::Store::open(&db.path().join("library.sqlite")).unwrap();
        store
            .set(
                KEY,
                &serde_json::json!({
                    "animations": {
                        "drag": false,
                        "speed": 255,
                        "style": 255,
                        "future_field": true
                    }
                }),
            )
            .unwrap();
        let loaded = DisplayPrefs::load(&store);
        assert!(!loaded.animations.drag);
        assert_eq!(loaded.animations.speed, 150);
        assert_eq!(loaded.animations.style, 2);

        store
            .set(
                KEY,
                &serde_json::json!({
                    "animations": {
                        "song": false,
                        "speed": 0,
                        "style": "bad"
                    }
                }),
            )
            .unwrap();
        let loaded = DisplayPrefs::load(&store);
        assert!(!loaded.animations.song);
        assert_eq!(loaded.animations.speed, 75);
        assert_eq!(loaded.animations.style, 0);

        assert!(!DisplayPrefs::is_valid_export(&serde_json::json!({
            "animations": { "future_field": true }
        })));
        assert!(!DisplayPrefs::is_valid_export(&serde_json::json!({
            "animations": { "speed": 0 }
        })));
        assert!(DisplayPrefs::is_valid_export(&serde_json::json!({
            "animations": { "drag": false, "speed": 125, "style": 1 }
        })));
    }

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
