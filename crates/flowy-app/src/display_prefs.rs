//! Renk teması, görünüm ayrıntıları ve yerel takvim.
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, Timer, TimerMode};
use std::time::Duration;

use crate::{Animations, AppWindow, NowState, Settings, SettingsState, Theme};
use flowy_store::Store;

pub(crate) const KEY: &str = "ui.display_prefs";
/// Simsiyah'ın kayıtlı numarası. Arayüzde yerleşimi Klasik'tir (`Theme.siyah`), tek görünümü koyudur.
const SIMSIYAH: i32 = 10;
/// Flowfy'nin kayıtlı numarası; tek görünümü koyudur.
const FLOWFY: i32 = 7;
/// Flowtube'un kayıtlı numarası; tek görünümü koyudur. Aradaki 8 başka temaya ayrılmıştır.
const FLOWTUBE: i32 = 9;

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
    /// Hi-Fi ekran ışığı: 0 yeşil, 1 kehribar, 2 buz mavisi, 3 kırmızı.
    screen_light: i32,
}

impl Default for ThemeChoices {
    fn default() -> Self {
        use ThemeMode::{Dark, Light};
        Self {
            kind: 0,
            modes: [Dark, Dark, Light, Light, Light],
            poster_from_cover: false,
            screen_light: 0,
        }
    }
}

fn field<T: serde::de::DeserializeOwned>(v: &serde_json::Value, key: &str, d: T) -> T {
    v.get(key)
        .and_then(|x| serde_json::from_value(x.clone()).ok())
        .unwrap_or(d)
}

impl ThemeChoices {
    fn lenient(v: &serde_json::Value) -> Self {
        let mut choices = Self::default();
        choices.kind = field(v, "kind", choices.kind);
        choices.poster_from_cover = field(v, "poster_from_cover", choices.poster_from_cover);
        choices.screen_light = field(v, "screen_light", choices.screen_light);
        if let Some(modes) = v.get("modes").and_then(|m| m.as_array()) {
            for (mode, value) in choices.modes.iter_mut().zip(modes) {
                if let Ok(saved) = ThemeMode::deserialize(value) {
                    *mode = saved;
                }
            }
        }
        choices.normalized()
    }

    fn normalized(mut self) -> Self {
        // Numaralar aralıklıdır ve kayıtlı ayarlarda durur: bilinmeyen Klasik'e döner.
        if !matches!(self.kind, 0..=5 | FLOWFY | FLOWTUBE | SIMSIYAH) {
            self.kind = 0;
        }
        if !(0..=3).contains(&self.screen_light) {
            self.screen_light = 0;
        }
        self.modes[1] = ThemeMode::Dark;
        self
    }

    fn active_kind(self) -> i32 {
        if matches!(self.kind, 1..=3 | FLOWFY | FLOWTUBE | SIMSIYAH)
            || cfg!(feature = "theme-preview")
        {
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
        let d = Self::default();
        Self {
            theme: field(v, "theme", d.theme),
            choices: ThemeChoices::lenient(&v["choices"]),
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
        if let Some(choices) = map.get("choices")
            && !choices.as_object().is_some_and(|m| {
                m.keys().all(|k| {
                    matches!(
                        k.as_str(),
                        "kind" | "modes" | "poster_from_cover" | "screen_light"
                    )
                })
            })
        {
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
        serde_json::from_value::<Self>(v.clone()).is_ok_and(|d| {
            d.animations.normalized() == d.animations && d.choices.normalized() == d.choices
        })
    }

    pub fn from_ui(ui: &AppWindow) -> Self {
        let s = ui.global::<SettingsState>();
        let mut choices = ThemeChoices {
            kind: s.get_saved_theme_kind(),
            poster_from_cover: ui.global::<Theme>().get_poster_from_cover(),
            screen_light: ui.global::<Theme>().get_screen_light(),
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
            2 | FLOWFY | FLOWTUBE | SIMSIYAH => (),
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
        match self.choices.active_kind() {
            0 => self.theme,
            // Yalnız koyudurlar, `modes` içinde yerleri yoktur; kayıtlı açık/koyu seçimleri durur.
            FLOWFY | FLOWTUBE | SIMSIYAH => ThemeMode::Dark,
            kind => self.choices.modes[kind as usize - 1],
        }
    }

    fn apply_theme(self, ui: &AppWindow) {
        let s = ui.global::<SettingsState>();
        let kind = self.choices.active_kind();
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
        ui.global::<Theme>()
            .set_screen_light(self.choices.screen_light);
        let siyah = kind == SIMSIYAH;
        ui.global::<Theme>().set_siyah(siyah);
        ui.global::<Theme>().set_kind(if siyah { 0 } else { kind });
        refresh_light(ui);
    }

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

#[cfg(target_os = "linux")]
fn local_day() -> (u16, u16) {
    let (day, month, _) = crate::pages::controller::today();
    (month as u16, day as u16)
}

#[cfg(not(any(windows, target_os = "linux")))]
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

#[cfg(target_os = "linux")]
fn windows_light_theme() -> bool {
    crate::linux_desktop::light_theme()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn windows_light_theme() -> bool {
    false
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{AnimationPrefs, DisplayPrefs, KEY, seasonal_effect};

    #[test]
    fn damaged_or_newer_choices_preserve_valid_fields() {
        use super::ThemeMode::{Dark, Light, System};
        for (modes, expected) in [
            (
                serde_json::json!(["system"]),
                [System, Dark, Light, Light, Light],
            ),
            (
                serde_json::json!(["light", "light", "future", "dark", "system", "dark"]),
                [Light, Dark, Light, Dark, System],
            ),
        ] {
            let data = serde_json::json!({"choices": {"kind": 3, "poster_from_cover": true, "modes": modes}});
            let choices = DisplayPrefs::lenient(&data).choices;
            assert_eq!(choices.kind, 3);
            assert!(choices.poster_from_cover);
            assert_eq!(choices.modes, expected);
            assert!(!DisplayPrefs::is_valid_export(&data));
        }
        let data = serde_json::json!({"choices": {"kind": "bad", "poster_from_cover": true, "modes": ["light"]}});
        let choices = DisplayPrefs::lenient(&data).choices;
        assert_eq!(choices.kind, 0);
        assert!(choices.poster_from_cover);
        assert_eq!(choices.modes[0], Light);
    }

    #[test]
    fn ekran_isigi_saklanir_ve_bozuk_deger_yesile_doner() {
        use crate::{SettingsState, Theme};
        use slint::ComponentHandle;
        let ui = test_window();
        let data = serde_json::json!({"choices": {"kind": 3, "screen_light": 2}});
        assert!(DisplayPrefs::is_valid_export(&data));
        DisplayPrefs::lenient(&data).apply(&ui);
        assert_eq!(ui.global::<Theme>().get_screen_light(), 2);
        assert_eq!(DisplayPrefs::from_ui(&ui).choices.screen_light, 2);
        // Tema değişince seçim durur.
        assert_eq!(DisplayPrefs::switch(&ui, 0).choices.screen_light, 2);
        assert_eq!(ui.global::<SettingsState>().get_saved_theme_kind(), 0);
        for bad in [serde_json::json!(9), serde_json::json!("mavi")] {
            let data = serde_json::json!({"choices": {"kind": 3, "screen_light": bad}});
            assert_eq!(DisplayPrefs::lenient(&data).choices.screen_light, 0);
            assert!(!DisplayPrefs::is_valid_export(&data));
        }
    }

    #[test]
    fn simsiyah_koyu_baslar_ve_klasikin_acik_secimi_durur() {
        use super::ThemeMode;
        use crate::{Settings, SettingsState, Theme};
        use slint::ComponentHandle;
        let ui = test_window();
        DisplayPrefs::lenient(&serde_json::json!({"theme": "light"})).apply(&ui);
        assert!(ui.global::<Settings>().get_light_theme());
        let prefs = DisplayPrefs::switch(&ui, 10);
        let theme = ui.global::<Theme>();
        assert_eq!(theme.get_kind(), 0, "yerleşim Klasik");
        assert!(theme.get_siyah() && !theme.get_light());
        assert_eq!(theme.get_chosen(), 10);
        assert!(!ui.global::<Settings>().get_light_theme());
        assert_eq!(ui.global::<SettingsState>().get_saved_theme_kind(), 10);
        assert_eq!(prefs.mode(), ThemeMode::Dark);
        assert_eq!(prefs.theme, ThemeMode::Light);
        let value = serde_json::to_value(prefs).unwrap();
        assert!(DisplayPrefs::is_valid_export(&value));
        assert_eq!(DisplayPrefs::lenient(&value), prefs);
        for id in [
            "theme-mode",
            "cover-bg",
            "cover-round",
            "transparency",
            "backdrop",
            "animations-background",
        ] {
            assert!(!theme.invoke_setting_visible(id.into()), "{id}");
        }
        assert!(theme.invoke_setting_visible("accent".into()));
        DisplayPrefs::switch(&ui, 0);
        assert!(!ui.global::<Theme>().get_siyah());
        assert!(ui.global::<Settings>().get_light_theme());
        // Flowfy ile Simsiyah arasında gidip gelmek birinin izini ötekinde bırakmaz.
        for (kind, layout, siyah) in [
            (7, 7, false),
            (10, 0, true),
            (9, 9, false),
            (7, 7, false),
            (0, 0, false),
        ] {
            let prefs = DisplayPrefs::switch(&ui, kind);
            let theme = ui.global::<Theme>();
            assert_eq!(theme.get_kind(), layout);
            assert_eq!(theme.get_siyah(), siyah);
            assert_eq!(theme.get_chosen(), kind);
            assert_eq!(theme.get_light(), kind == 0);
            assert_eq!(prefs.theme, ThemeMode::Light);
            let value = serde_json::to_value(prefs).unwrap();
            assert!(DisplayPrefs::is_valid_export(&value));
            assert_eq!(DisplayPrefs::lenient(&value), prefs);
        }
    }

    #[test]
    fn simsiyah_yazilari_siyah_yuzeylerde_okunur() {
        use crate::Theme;
        use slint::{Color, ComponentHandle};
        fn luminance(c: Color) -> f64 {
            let linear = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(c.red()) + 0.7152 * linear(c.green()) + 0.0722 * linear(c.blue())
        }
        let ui = test_window();
        DisplayPrefs::switch(&ui, 10);
        let t = ui.global::<Theme>();
        let black = Color::from_rgb_u8(0, 0, 0);
        assert_eq!(t.get_bg(), black);
        assert_eq!(t.get_surface(), black);
        assert_eq!(t.get_bar_bg().color(), black);
        assert_eq!(t.get_shadow().alpha(), 0);
        assert_eq!(t.get_accent(), Color::from_rgb_u8(0xff, 0x8a, 0x72));
        // Kapaktan gelen renk vurguyu değiştirmez.
        t.set_classic_dark_accent(Color::from_rgb_u8(0, 0, 255));
        assert_eq!(t.get_accent(), Color::from_rgb_u8(0xff, 0x8a, 0x72));
        for (name, fg) in [
            ("text", t.get_text()),
            ("text-2", t.get_text_2()),
            ("text-3", t.get_text_3()),
            ("accent", t.get_accent()),
            ("danger", t.get_danger()),
        ] {
            for bg in [t.get_bg(), t.get_popup(), t.get_hover()] {
                let ratio = (luminance(fg) + 0.05) / (luminance(bg) + 0.05);
                assert!(ratio >= 4.5, "{name} {ratio:.2}");
            }
        }
    }

    #[test]
    fn legacy_and_unknown_theme_keep_classic_mode() {
        use super::ThemeMode;
        for kind in [None, Some(-1), Some(6), Some(8), Some(11), Some(i32::MAX)] {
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

    #[test]
    fn dark_only_themes_survive_the_gaps_in_theme_numbers() {
        use super::ThemeMode;
        for kind in [7, 9] {
            let prefs = DisplayPrefs::lenient(&serde_json::json!({
                "theme": "light",
                "choices": {"kind": kind, "modes": ["light", "dark", "light", "light", "light"]},
            }));
            assert_eq!(prefs.choices.kind, kind);
            assert_eq!(prefs.choices.active_kind(), kind);
            assert_eq!(prefs.mode(), ThemeMode::Dark);
            assert_eq!(prefs.theme, ThemeMode::Light);
        }
    }

    #[cfg(not(feature = "theme-preview"))]
    #[test]
    fn stored_unfinished_theme_stays_hidden() {
        use super::ThemeMode;
        let prefs = DisplayPrefs::lenient(&serde_json::json!({
            "theme": "light",
            "choices": {"kind": 4, "modes": ["dark", "dark", "dark", "dark", "dark"]},
        }));
        assert_eq!(prefs.choices.kind, 4);
        assert_eq!(prefs.choices.active_kind(), 0);
        assert_eq!(prefs.mode(), ThemeMode::Light);
    }

    pub(crate) fn test_window() -> crate::AppWindow {
        use crate::AppWindow;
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
        ui
    }

    #[test]
    fn slint_mix_weights_first_color() {
        use slint::Color;
        let white = Color::from_rgb_u8(255, 255, 255);
        let black = Color::from_rgb_u8(0, 0, 0);
        assert_eq!(white.mix(&black, 0.8).red(), 204);
        assert_eq!(black.mix(&white, 0.8).red(), 51);

        // Derlenmiş Afiş jetonları: kâğıt beyaza, mürekkep siyaha yakın kalmalı.
        use crate::{Settings, Theme};
        use slint::ComponentHandle;
        let ui = test_window();
        let theme = ui.global::<Theme>();
        theme.set_kind(4);
        theme.set_poster_from_cover(true);
        theme.set_cover_color(black);
        ui.global::<Settings>().set_light_theme(true);
        assert_eq!(theme.get_bg().red(), 184);
        theme.set_cover_color(white);
        ui.global::<Settings>().set_light_theme(false);
        assert_eq!(theme.get_bg().red(), 66);
    }

    #[test]
    fn accent_and_poster_switch_use_separate_paths() {
        let page = include_str!("../ui/pages/settings.slint").replace("\r\n", "\n");
        let choose = page.split("function choose-accent").nth(1).unwrap();
        let choose = &choose[..choose.find("\n    }").unwrap()];
        assert!(choose.contains("set-poster-from-cover(index == 0)"));
        assert!(choose.contains("set-accent(index)"));
        // Vurgu ayarı (MCP `set_setting` de buradan geçer) kapak seçimine dokunmaz.
        let controller = include_str!("pages/controller.rs").replace("\r\n", "\n");
        let accent = controller.split("st.on_set_accent(").nth(1).unwrap();
        let accent = &accent[..accent.find("st.on_set_text_scale(").unwrap()];
        assert!(!accent.contains("poster"));
    }

    #[test]
    fn theme_switch_keeps_settings_search_in_sync() {
        use crate::{SettingsState, Theme};
        use slint::ComponentHandle;
        let ui = test_window();
        let theme = ui.global::<Theme>();
        let settings = ui.global::<SettingsState>();
        for kind in [0, 1, 2, 3, 4, 5, 7, 9] {
            theme.set_kind(kind);
            for (id, visible) in [
                ("theme-mode", !matches!(kind, 2 | 7 | 9)),
                ("screen-light", kind == 3),
                ("sinema-background", kind == 2),
                ("accent", matches!(kind, 0 | 2 | 4)),
                ("cover-bg", matches!(kind, 0 | 2)),
                ("cover-round", matches!(kind, 0 | 2)),
                ("transparency", kind == 0),
                ("backdrop", kind == 0),
                ("animations-background", kind == 0),
            ] {
                assert_eq!(theme.invoke_setting_visible(id.into()), visible);
                assert_eq!(settings.invoke_shown(id.into(), 0), visible);
            }
        }
    }

    // İnce kaydırıcı izleri tasarımdaki saydamlıkla çizilir, tutamak ve dolgu ayrı sınanır.
    const KLASIK_KNOWN: &str = "
        açık bar/track
        açık control-track/bg
        açık control-track/bg-2
        açık control-track/bg-3
        açık control-track/popup
        açık control-track/surface
        koyu bar/track
        koyu control-track/bg
        koyu control-track/bg-2
        koyu control-track/bg-3
        koyu control-track/popup
        koyu control-track/surface
    ";

    #[test]
    fn shared_component_contrast() {
        use crate::{Phone, Settings, Theme};
        use slint::{Brush, Color, ComponentHandle, Model};

        fn blend(fg: Color, bg: Color) -> Color {
            let a = f64::from(fg.alpha()) / 255.;
            let channel = |f: u8, b: u8| (f64::from(f) * a + f64::from(b) * (1. - a)).round() as u8;
            Color::from_rgb_u8(
                channel(fg.red(), bg.red()),
                channel(fg.green(), bg.green()),
                channel(fg.blue(), bg.blue()),
            )
        }
        fn luminance(c: Color) -> f64 {
            let linear = |v: u8| {
                let v = f64::from(v) / 255.;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(c.red()) + 0.7152 * linear(c.green()) + 0.0722 * linear(c.blue())
        }
        fn stops(brush: Brush) -> Vec<Color> {
            match brush {
                Brush::LinearGradient(g) => g.stops().map(|s| s.color).collect(),
                _ => vec![brush.color()],
            }
        }

        let ui = test_window();
        let t = ui.global::<Theme>();
        let white = Color::from_rgb_u8(255, 255, 255);
        let black = Color::from_rgb_u8(0, 0, 0);
        let mut failures = Vec::new();
        let mut klasik = std::collections::BTreeSet::new();
        // Kapaktan ya da kullanıcının paletinden gelebilecek vurgu renkleri.
        let mut accents: Vec<Color> = [
            [255, 0, 0],
            [255, 255, 0],
            [0, 255, 0],
            [0, 255, 255],
            [0, 0, 255],
            [255, 0, 255],
            [128, 40, 40],
            [128, 128, 128],
        ]
        .iter()
        .flat_map(|&[r, g, b]| {
            let (r, g, b) = crate::images::accent_from_rgba(&[r, g, b, 255]);
            [Color::from_rgb_u8(r, g, b)]
        })
        .collect();
        accents.extend(
            ui.global::<crate::SettingsState>()
                .get_accent_palette()
                .iter(),
        );
        for (kind, screen) in [
            (0, 0),
            (1, 0),
            (2, 0),
            (3, 0),
            (3, 1),
            (3, 2),
            (3, 3),
            (4, 0),
            (5, 0),
            (7, 0),
            (9, 0),
        ] {
            t.set_kind(kind);
            t.set_screen_light(screen);
            for light in [false, true] {
                ui.global::<Settings>().set_light_theme(light);
                for phone in [false, true] {
                    ui.global::<Phone>().set_active(phone);
                    // Sinema vurguyu, Afiş kâğıt ve mürekkebi kapaktan alır.
                    let sweep = if kind == 2 || kind == 4 {
                        accents.as_slice()
                    } else {
                        &[]
                    };
                    for cover in std::iter::once(None).chain(sweep.iter().copied().map(Some)) {
                        t.set_poster_from_cover(kind == 4 && cover.is_some());
                        t.set_accent_fallback(cover.is_none());
                        if let Some(color) = cover {
                            t.set_cover_color(color);
                            t.set_source_accent(color);
                        }
                        let mut check = |pair: &str, fg: Color, bg: Color, min: f64| {
                            let a = luminance(blend(fg, bg)) + 0.05;
                            let b = luminance(bg) + 0.05;
                            let ratio = a.max(b) / a.min(b);
                            if ratio < min {
                                let msg = format!(
                                    "kind={kind} ışık={screen} light={light} phone={phone} cover={cover:?} {pair} {ratio:.2} < {min}"
                                );
                                if kind == 0 {
                                    let mode = if light { "açık" } else { "koyu" };
                                    klasik.insert(format!("{mode} {pair}"));
                                    println!("Klasik: {msg}");
                                } else {
                                    failures.push(msg);
                                }
                            }
                        };
                        // Flowfy: kapak tonlarının üstünde beyaz ve ikinci derece yazı.
                        if kind == 7 {
                            let f = ui.global::<crate::Flowfy>();
                            for (r, g, b) in [
                                (0xff, 0xf3, 0xde),
                                (0xff, 0xff, 0xff),
                                (0xff, 0xe6, 0x00),
                                (0x00, 0xff, 0xff),
                                (0xa6, 0xff, 0x00),
                                (0xcb, 0x4a, 0x22),
                                (0x5f, 0x72, 0xc4),
                                (0x80, 0x80, 0x80),
                            ] {
                                let color = Color::from_rgb_u8(r, g, b);
                                for v in [0.80, 0.71, 0.48, 0.45, 0.35, 0.30] {
                                    let tone = t.invoke_cover_tone(color, v);
                                    check(&format!("kapak tonu {v}/yazı"), white, tone, 4.5);
                                    for a in [0.78, 0.70] {
                                        let ink = f.invoke_soluk(tone, a);
                                        check(&format!("kapak tonu {v}/soluk {a}"), ink, tone, 4.5);
                                    }
                                }
                            }
                        }
                        let bg = t.get_bg();
                        let text = t.get_text();
                        let sub = t.get_text_2();
                        let muted = t.get_text_3();
                        let accent = t.get_accent_label();
                        for (name, base) in [
                            ("bg", bg),
                            ("bg-2", t.get_bg_2()),
                            ("bg-3", t.get_bg_3()),
                            ("surface", t.get_surface()),
                            ("popup", t.get_popup()),
                            ("glass", blend(t.get_glass_fill(), bg)),
                            ("hover", blend(t.get_hover(), bg)),
                            ("pressed", blend(t.get_pressed(), bg)),
                            ("selected", blend(t.get_row_selected_bg(), bg)),
                        ] {
                            check(&format!("text/{name}"), text, base, 4.5);
                            check(&format!("text-2/{name}"), sub, base, 4.5);
                            check(&format!("text-3/{name}"), muted, base, 4.5);
                            check(&format!("accent-label/{name}"), accent, base, 4.5);
                            check(&format!("danger/{name}"), t.get_danger(), base, 4.5);
                            let active = blend(t.get_row_active_bg(), base);
                            check("row-active/title", t.get_row_active_text(), active, 4.5);
                            check(
                                "row-active/artist",
                                t.get_active_controls().secondary,
                                active,
                                4.5,
                            );
                            check(
                                "row-active/icon",
                                t.get_active_controls().active,
                                active,
                                3.,
                            );
                        }
                        for brush in [
                            t.get_button_idle(),
                            t.get_button_hover(),
                            t.get_button_pressed(),
                        ] {
                            for color in stops(brush) {
                                check(
                                    "secondary button",
                                    t.get_button_text(),
                                    blend(color, bg),
                                    4.5,
                                );
                            }
                        }
                        check("primary button", bg, text, 4.5);
                        check("danger button", t.get_on_danger(), t.get_danger(), 4.5);
                        check(
                            "swipe",
                            t.get_on_danger(),
                            blend(t.get_danger().with_alpha(0.85), bg),
                            3.,
                        );
                        check(
                            "badge",
                            t.get_accent_foreground(),
                            t.get_control_fill(),
                            4.5,
                        );
                        for (name, base) in [
                            ("bg", bg),
                            ("bg-2", t.get_bg_2()),
                            ("bg-3", t.get_bg_3()),
                            ("surface", t.get_surface()),
                            ("popup", t.get_popup()),
                        ] {
                            // Anahtar ve onay kutusu dolgusu, kaydırıcı izi ve dolgusu.
                            check(
                                &format!("control-fill/{name}"),
                                t.get_control_fill(),
                                base,
                                3.,
                            );
                            check(
                                &format!("control-track/{name}"),
                                t.get_control_track(),
                                base,
                                3.,
                            );
                            let off = blend(text.with_alpha(0.141), base);
                            check(&format!("toggle-knob/{name}"), text, off, 3.);
                            check(&format!("focus/{name}"), t.get_focus_border(), base, 3.);
                        }
                        check("QR", black, t.get_cover_plate(), 4.5);
                        assert_eq!(t.get_cover_plate(), white);
                        for c in stops(t.get_play_bg()) {
                            check("play", t.get_play_text(), c, 3.);
                        }
                        let bar = t.get_bar_controls();
                        for color in stops(t.get_bar_bg()) {
                            let base = blend(color, bg);
                            check("bar/title", bar.normal, base, 4.5);
                            check("bar/artist", bar.secondary, base, 4.5);
                            check("bar/time", t.get_bar_time(), base, 4.5);
                            check("bar/volume", t.get_bar_volume(), base, 3.);
                            check("bar/icon", bar.active, base, 3.);
                            check("bar/progress", t.get_bar_progress(), base, 3.);
                            check("bar/track", t.get_bar_track(), base, 3.);
                            check("bar/hover", bar.secondary, blend(bar.hover, base), 3.);
                            check("bar/pressed", bar.active, blend(bar.pressed, base), 3.);
                            check("bar/thumb", bar.normal, base, 3.);
                        }
                        if phone && kind == 0 {
                            let base = t.get_surface();
                            check("mini/title", bar.normal, base, 4.5);
                            check("mini/artist", bar.secondary, base, 4.5);
                        }
                        let overlay = t.get_lyrics_overlay();
                        // Klasik düz zeminde söz perdesi çizilmez.
                        let underlay = if kind == 0 {
                            [bg, bg]
                        } else {
                            [blend(overlay, white), blend(overlay, black)]
                        };
                        for base in [t.get_screen_bg(), underlay[0], underlay[1]] {
                            let past = t.get_screen_muted();
                            let past = past.with_alpha(
                                f32::from(past.alpha()) / 255. * t.get_lyric_past_opacity(),
                            );
                            check("lyrics/current", t.get_screen_text(), base, 4.5);
                            check("lyrics/live", t.get_lyric_hi(), base, 4.5);
                            check("lyrics/secondary", t.get_screen_text_2(), base, 4.5);
                            check("lyrics/past", past, base, 4.5);
                            check("lyrics/caption", t.get_screen_muted(), base, 4.5);
                        }
                        if kind == 3 {
                            let s = t.get_tones();
                            for base in [s.bg, s.row_alt, s.row_hover, s.row_pressed] {
                                check("ekran/yazı", s.text, base, 4.5);
                                check("ekran/ikinci yazı", s.text_2, base, 4.5);
                            }
                            check("ekran/lamba", s.lamp, s.bg, 4.5);
                            check("ekran/sönük lamba", s.lamp_off, s.bg, 4.5);
                        }
                        assert!(t.get_common_bar_h() >= 72.);
                        assert!(t.get_cover_overlay().alpha() < 255);
                        assert!(t.get_cover_shade_cc().alpha() < 255);
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        // İnce izler dışındaki metin ve denetimlerin karşıtlığı korunur.
        let known: std::collections::BTreeSet<String> = KLASIK_KNOWN
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();
        assert_eq!(klasik, known);
    }

    #[cfg(feature = "theme-preview")]
    #[test]
    fn theme_switch_keeps_page_playback_and_independent_modes() {
        use crate::{AppState, NowState, Page, Settings, SettingsState, Theme};
        use slint::ComponentHandle;
        let ui = test_window();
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
            (7, false),
            (9, false),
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
                "Wix Madefor",
                "Roboto",
            ] {
                assert!(state.get_font_notices().contains(owner), "{owner}");
            }
            let slots = ui.global::<crate::LayoutSlots>();
            for slot in [slots.get_bos_durum(), slots.get_altin_gorsel()] {
                assert_eq!(slot, 0);
            }
            assert_eq!(
                slots.get_ana_govde(),
                if matches!(kind, 1..=3 | 7 | 9) {
                    kind
                } else {
                    0
                }
            );
            assert_eq!(
                slots.get_zemin(),
                if matches!(kind, 2 | 3 | 7 | 9) {
                    kind
                } else {
                    0
                }
            );
            for slot in [
                slots.get_tel_ana(),
                slots.get_tel_calan(),
                slots.get_tel_liste_basligi(),
            ] {
                assert_eq!(
                    slot,
                    if matches!(kind, 1..=3 | 7 | 9) {
                        kind
                    } else {
                        0
                    }
                );
            }
            // Satırı bütün temalarda ortak bileşen çizer; başka değer satırları gizler.
            assert_eq!(slots.get_satir(), 0);
            for slot in [
                slots.get_gezinme(),
                slots.get_oynatici(),
                slots.get_kitaplik_sutunu(),
            ] {
                assert_eq!(
                    slot,
                    if matches!(kind, 1..=3 | 7 | 9) {
                        kind
                    } else {
                        0
                    }
                );
            }
            assert_eq!(
                slots.get_liste_basligi(),
                if matches!(kind, 1..=3 | 7 | 9) {
                    kind
                } else {
                    0
                }
            );
            assert_eq!(
                slots.get_calan_govde(),
                if matches!(kind, 1..=3 | 7 | 9) {
                    kind
                } else {
                    0
                }
            );
            for slot in [slots.get_tel_gezinme(), slots.get_tel_mini()] {
                assert_eq!(
                    slot,
                    if matches!(kind, 1 | 3 | 7 | 9) {
                        kind
                    } else {
                        0
                    }
                );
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
