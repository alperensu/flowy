//! Renk teması, görünüm ayrıntıları ve yerel takvim.
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, Timer, TimerMode};
use std::time::Duration;

use crate::{Animations, AppWindow, NowState, Settings, SettingsState, Theme};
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

impl ThemeMode {
    fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Light,
            2 => Self::System,
            _ => Self::Dark,
        }
    }
}

#[derive(Debug, PartialEq, Clone, Copy, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct ThemeChoices {
    kind: i32,
    modes: [ThemeMode; 5],
    poster_from_cover: bool,
}

impl Default for ThemeChoices {
    fn default() -> Self {
        use ThemeMode::{Dark, Light};
        Self {
            kind: 0,
            modes: [Dark, Dark, Light, Light, Light],
            poster_from_cover: false,
        }
    }
}

impl ThemeChoices {
    fn normalized(mut self) -> Self {
        if !(0..=5).contains(&self.kind) {
            self.kind = 0;
        }
        self.modes[1] = ThemeMode::Dark;
        self
    }

    fn active_kind(self) -> i32 {
        if cfg!(feature = "theme-preview") {
            self.kind
        } else {
            0
        }
    }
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
    // Eski kayıtlardaki tema daima Klasik’in kipidir.
    pub theme: ThemeMode,
    pub(crate) choices: ThemeChoices,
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
            choices: ThemeChoices::default(),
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
            choices: field(v, "choices", d.choices).normalized(),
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
        if let Some(choices) = map.get("choices") {
            if !choices.as_object().is_some_and(|m| {
                m.keys()
                    .all(|k| matches!(k.as_str(), "kind" | "modes" | "poster_from_cover"))
            }) {
                return false;
            }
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
        serde_json::from_value::<Self>(v.clone()).is_ok_and(|d| {
            d.animations.normalized() == d.animations && d.choices.normalized() == d.choices
        })
    }

    pub fn from_ui(ui: &AppWindow) -> Self {
        let s = ui.global::<SettingsState>();
        let mut choices = ThemeChoices {
            kind: s.get_saved_theme_kind(),
            poster_from_cover: ui.global::<Theme>().get_poster_from_cover(),
            modes: s
                .get_theme_modes()
                .iter()
                .map(ThemeMode::from_index)
                .collect::<Vec<_>>()
                .try_into()
                .unwrap_or_else(|_| ThemeChoices::default().modes),
        }
        .normalized();
        let mode = ThemeMode::from_index(s.get_theme_mode());
        let mut theme = ThemeMode::from_index(s.get_classic_mode());
        match choices.active_kind() {
            0 => theme = mode,
            2 => (),
            kind => choices.modes[kind as usize - 1] = mode,
        }
        Self {
            theme,
            choices,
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

    pub(crate) fn mode(self) -> ThemeMode {
        let kind = self.choices.active_kind();
        if kind == 0 {
            self.theme
        } else {
            self.choices.modes[kind as usize - 1]
        }
    }

    fn apply_theme(self, ui: &AppWindow) {
        let s = ui.global::<SettingsState>();
        let kind = self.choices.active_kind();
        #[cfg(feature = "theme-preview")]
        crate::theme_fonts::prepare(ui, kind);
        s.set_saved_theme_kind(self.choices.kind);
        s.set_classic_mode(self.theme as i32);
        let modes = self.choices.modes.map(|m| m as i32);
        if !s.get_theme_modes().iter().eq(modes) {
            s.set_theme_modes(slint::ModelRc::new(slint::VecModel::from(modes.to_vec())));
        }
        let mode = self.mode();
        s.set_theme_mode(mode as i32);
        ui.global::<Theme>()
            .set_poster_from_cover(self.choices.poster_from_cover);
        ui.global::<Theme>().set_kind(kind);
        refresh_light(ui);
    }

    #[cfg(feature = "theme-preview")]
    pub(crate) fn switch(ui: &AppWindow, kind: i32) -> Self {
        let mut prefs = Self::from_ui(ui);
        prefs.choices.kind = kind;
        prefs.choices = prefs.choices.normalized();
        prefs.apply_theme(ui);
        prefs
    }

    pub fn apply(self, ui: &AppWindow) {
        let s = ui.global::<SettingsState>();
        let g = ui.global::<Settings>();
        self.animations.apply(ui);
        self.apply_theme(ui);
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

fn refresh_light(ui: &AppWindow) {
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
}

fn refresh(ui: &AppWindow) {
    refresh_light(ui);
    let s = ui.global::<SettingsState>();
    let g = ui.global::<Settings>();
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
    fn legacy_and_unknown_theme_keep_classic_mode() {
        use super::ThemeMode;
        for kind in [None, Some(-1), Some(6), Some(i32::MAX)] {
            let mut data = serde_json::json!({"theme": "system", "stagger": false});
            if let Some(kind) = kind {
                data["choices"] = serde_json::json!({"kind": kind});
            }
            let prefs = DisplayPrefs::lenient(&data);
            assert_eq!(prefs.choices.kind, 0);
            assert_eq!(prefs.theme, ThemeMode::System);
            assert_eq!(prefs.mode(), ThemeMode::System);
            assert!(!prefs.stagger);
        }
    }

    #[cfg(not(feature = "theme-preview"))]
    #[test]
    fn stored_unfinished_theme_stays_hidden() {
        use super::ThemeMode;
        let prefs = DisplayPrefs::lenient(&serde_json::json!({
            "theme": "light",
            "choices": {"kind": 3, "modes": ["dark", "dark", "dark", "dark", "dark"]},
        }));
        assert_eq!(prefs.choices.kind, 3);
        assert_eq!(prefs.choices.active_kind(), 0);
        assert_eq!(prefs.mode(), ThemeMode::Light);
    }

    #[cfg(feature = "theme-preview")]
    #[test]
    fn theme_switch_keeps_page_playback_and_independent_modes() {
        use crate::{AppState, AppWindow, NowState, Page, Settings, SettingsState, Theme};
        use slint::ComponentHandle;
        let window = slint::platform::software_renderer::MinimalSoftwareWindow::new(
            slint::platform::software_renderer::RepaintBufferType::NewBuffer,
        );
        struct Platform(std::rc::Rc<slint::platform::software_renderer::MinimalSoftwareWindow>);
        impl slint::platform::Platform for Platform {
            fn create_window_adapter(
                &self,
            ) -> Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError>
            {
                Ok(self.0.clone())
            }
        }
        slint::platform::set_platform(Box::new(Platform(window))).unwrap();
        let ui = AppWindow::new().unwrap();
        slint::select_bundled_translation("tr").unwrap();
        let prefs = DisplayPrefs::lenient(&serde_json::json!({"theme": "light"}));
        prefs.apply(&ui);
        let app = ui.global::<AppState>();
        app.set_page(Page::Playlist);
        app.set_route_id("örnek".into());
        let mut now = app.get_now();
        now.playing = true;
        app.set_now(now);
        app.set_position_ms(42_000);
        ui.global::<NowState>().set_lyrics_visible(false);
        let state = ui.global::<SettingsState>();
        let settings = ui.global::<Settings>();
        for (kind, light) in [
            (1, false),
            (2, false),
            (3, true),
            (4, true),
            (5, true),
            (0, true),
        ] {
            DisplayPrefs::switch(&ui, kind);
            assert_eq!(ui.global::<Theme>().get_kind(), kind);
            for owner in [
                "Commissioner",
                "Onest",
                "Exo 2",
                "Handjet",
                "Alumni",
                "Nunito",
            ] {
                assert!(state.get_font_notices().contains(owner), "{owner}");
            }
            let slots = ui.global::<crate::LayoutSlots>();
            for slot in [
                slots.get_zemin(),
                slots.get_gezinme(),
                slots.get_kitaplik_sutunu(),
                slots.get_oynatici(),
                slots.get_ana_govde(),
                slots.get_calan_govde(),
                slots.get_liste_basligi(),
                slots.get_satir(),
                slots.get_tel_gezinme(),
                slots.get_tel_mini(),
                slots.get_tel_ana(),
                slots.get_tel_calan(),
                slots.get_tel_liste_basligi(),
                slots.get_bos_durum(),
                slots.get_altin_gorsel(),
            ] {
                assert_eq!(slot, 0);
            }
            assert_eq!(settings.get_light_theme(), light);
            if kind == 1 || kind == 2 {
                state.set_theme_mode(1);
            }
            if kind == 3 {
                state.set_theme_mode(0);
            }
            assert!(app.get_now().playing);
            assert!(app.get_page() == Page::Playlist);
            assert_eq!(app.get_route_id(), "örnek");
            assert_eq!(app.get_position_ms(), 42_000);
            assert!(!ui.global::<NowState>().get_lyrics_visible());
        }
        let prefs = DisplayPrefs::switch(&ui, 1);
        let store = flowy_store::Store::open_in_memory().unwrap();
        store.set(KEY, &prefs).unwrap();
        let restored = DisplayPrefs::load(&store);
        assert_eq!(restored, prefs);
        restored.apply(&ui);
        assert!(settings.get_light_theme());
        DisplayPrefs::switch(&ui, 3);
        assert!(!settings.get_light_theme());
        DisplayPrefs::switch(&ui, 2);
        assert!(!settings.get_light_theme());
        DisplayPrefs::switch(&ui, 99);
        assert_eq!(ui.global::<Theme>().get_kind(), 0);
        assert!(settings.get_light_theme());
    }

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
