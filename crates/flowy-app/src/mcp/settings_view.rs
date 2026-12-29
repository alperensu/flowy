//! `get_settings`: yalnız `set_setting` ile değiştirilebilen ayarların güncel değerleri.

use flowy_store::Store;
use serde_json::{Value, json};

use super::state::Snapshot;
use crate::display_prefs::{DisplayPrefs, ThemeMode};
use crate::pages::settings::{CROSSFADE_KEY, NORMALIZE_KEY, load_ui_prefs};
use crate::prefs::Preset;

pub fn read(store: &Store, snap: &Snapshot) -> Value {
    let prefs = load_ui_prefs(store);
    let display = DisplayPrefs::load(store);
    let eq = store
        .get::<flowy_core::EqSettings>(flowy_store::keys::AUDIO_EQ)
        .unwrap_or_default();
    let accent = crate::prefs::accent_setting(crate::prefs::accent_index(&prefs.accent));
    let language = store
        .get::<String>(crate::keys::LANGUAGE)
        .filter(|l| flowy_mcp::settings::LANGUAGES.contains(&l.as_str()))
        .unwrap_or_else(|| "auto".into());
    let crossfade_ms: u32 = store.get(CROSSFADE_KEY).unwrap_or(0);
    json!({
        "performance_preset": match Preset::detect(&prefs.perf) {
            Preset::Battery => "battery",
            Preset::Balanced => "balanced",
            Preset::Smooth => "smooth",
            Preset::Custom => "custom",
        },
        "theme": match display.mode() {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
            ThemeMode::System => "system",
        },
        "accent": accent,
        "text_scale": prefs.text_scale,
        "compact": prefs.compact,
        "crossfade_seconds": crossfade_ms / 1000,
        "normalize": store.get::<bool>(NORMALIZE_KEY).unwrap_or(false),
        "eq_preset": if eq.enabled { eq.preset.as_str() } else { "off" },
        "eq_presets": flowy_core::EQ_PRESETS.iter().map(|p| p.id).collect::<Vec<_>>(),
        "sleep_timer_remaining_seconds": snap.sleep_remaining_ms.map(|ms| ms / 1000),
        "language": language,
        "show_smart_playlists": prefs.show_smart_playlists,
        "lyrics_auto_open": display.lyrics_open,
        "lyrics_reading": prefs.lyric_reading,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_store_reports_defaults_for_every_allowed_key() {
        let st = Store::open_in_memory().unwrap();
        let v = read(&st, &Snapshot::default());
        assert_eq!(v["performance_preset"], "balanced");
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["accent"], "cover");
        assert_eq!(v["text_scale"], 100);
        assert_eq!(v["crossfade_seconds"], 0);
        assert_eq!(v["language"], "auto");
        assert_eq!(v["eq_preset"], "off");
        // `set_setting` ile yazılabilen her anahtar burada da okunabilir (sleep_timer hariç:
        // kalıcı değildir, kalan süre olarak gösterilir).
        for s in flowy_mcp::settings::ALLOWED {
            if s.key == "sleep_timer" {
                assert!(v.get("sleep_timer_remaining_seconds").is_some());
            } else {
                assert!(v.get(s.key).is_some(), "{}", s.key);
            }
        }
    }

    #[test]
    fn stored_values_are_reflected() {
        let st = Store::open_in_memory().unwrap();
        st.set(CROSSFADE_KEY, &6000u32).unwrap();
        st.set(NORMALIZE_KEY, &true).unwrap();
        st.set(crate::keys::LANGUAGE, &"ja").unwrap();
        let v = read(
            &st,
            &Snapshot {
                sleep_remaining_ms: Some(90_000),
                ..Default::default()
            },
        );
        assert_eq!(v["crossfade_seconds"], 6);
        assert_eq!(v["normalize"], true);
        assert_eq!(v["language"], "ja");
        assert_eq!(v["sleep_timer_remaining_seconds"], 90);
    }
}
