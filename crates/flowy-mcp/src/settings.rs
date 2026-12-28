//! `set_setting` için tek izin listesi. Hesap, çerez, Discord, birlikte dinleme, güncelleme
//! kanalı, veri klasörü, `integrations.*` ve MCP anahtarları burada YOKTUR; listede olmayan hiçbir
//! anahtar kabul edilmez. Burada yalnız değerin türü ve aralığı doğrulanır; Flowy aynı değeri
//! Ayarlar sayfasının kendi işleyicisinden geçirerek uygular.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Int {
        min: i64,
        max: i64,
    },
    OneOfInt(&'static [i64]),
    OneOf(&'static [&'static str]),
    /// Serbest metin kimliği (Flowy ayrıca kendi listesine karşı doğrular).
    Id {
        max: usize,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct SettingSpec {
    pub key: &'static str,
    pub kind: Kind,
    pub description: &'static str,
}

/// Vurgu rengi seçenekleri (`flowy_app::prefs::ACCENT_PALETTE` ile aynı olmalı; Flowy testi denetler).
pub const ACCENTS: &[&str] = &[
    "cover", "#ff8a72", "#e6b980", "#e89a8c", "#d79cc4", "#a8a6ee", "#86bfe0", "#8fcba6",
];

pub const SLEEP_OPTIONS: &[&str] = &["off", "15", "30", "45", "60", "end_of_track"];
pub const LANGUAGES: &[&str] = &["auto", "tr", "en", "es", "de", "pt-BR", "fr", "ru", "ja"];
pub const PRESETS: &[&str] = &["battery", "balanced", "smooth"];
pub const THEMES: &[&str] = &["dark", "light", "system"];

pub const ALLOWED: &[SettingSpec] = &[
    SettingSpec {
        key: "performance_preset",
        kind: Kind::OneOf(PRESETS),
        description: "Performance preset (battery saver, balanced, smooth).",
    },
    SettingSpec {
        key: "theme",
        kind: Kind::OneOf(THEMES),
        description: "Color theme: dark, light, or follow Windows.",
    },
    SettingSpec {
        key: "accent",
        kind: Kind::OneOf(ACCENTS),
        description: "Accent color: \"cover\" (from the album art) or one of the preset colors.",
    },
    SettingSpec {
        key: "text_scale",
        kind: Kind::OneOfInt(&[90, 100, 110, 120]),
        description: "Interface text size in percent.",
    },
    SettingSpec {
        key: "compact",
        kind: Kind::Bool,
        description: "Compact (tight) interface density.",
    },
    SettingSpec {
        key: "crossfade_seconds",
        kind: Kind::Int { min: 0, max: 12 },
        description: "Crossfade between tracks in seconds (0 = off).",
    },
    SettingSpec {
        key: "normalize",
        kind: Kind::Bool,
        description: "Volume normalization between tracks.",
    },
    SettingSpec {
        key: "eq_preset",
        kind: Kind::Id { max: 40 },
        description: "Equalizer preset id (see eq_presets in get_settings); also turns the equalizer on.",
    },
    SettingSpec {
        key: "sleep_timer",
        kind: Kind::OneOf(SLEEP_OPTIONS),
        description: "Sleep timer: off, minutes, or end_of_track.",
    },
    SettingSpec {
        key: "language",
        kind: Kind::OneOf(LANGUAGES),
        description: "Interface language (applies after Flowy restarts).",
    },
    SettingSpec {
        key: "show_smart_playlists",
        kind: Kind::Bool,
        description: "Show smart playlists in the library.",
    },
    SettingSpec {
        key: "lyrics_auto_open",
        kind: Kind::Bool,
        description: "Open the lyrics panel automatically when a track starts.",
    },
    SettingSpec {
        key: "lyrics_reading",
        kind: Kind::Bool,
        description: "Show Japanese, Korean and Chinese lyrics in Latin letters under each line.",
    },
];

#[derive(Debug, Clone, PartialEq)]
pub enum SettingValue {
    Bool(bool),
    Int(i64),
    Str(String),
}

impl SettingValue {
    pub fn to_json(&self) -> Value {
        match self {
            SettingValue::Bool(b) => Value::Bool(*b),
            SettingValue::Int(i) => Value::from(*i),
            SettingValue::Str(s) => Value::String(s.clone()),
        }
    }
}

pub fn spec(key: &str) -> Option<&'static SettingSpec> {
    ALLOWED.iter().find(|s| s.key == key)
}

fn as_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| {
            let f = n.as_f64()?;
            (f.fract() == 0.0 && f.abs() < 1e12).then_some(f as i64)
        }),
        // "30" gibi sayı olarak yazılmış dizgi (uyku zamanlayıcısı) kabul edilmez: tür sıkı.
        _ => None,
    }
}

/// Anahtarı ve değeri doğrular. Hata iletisi ajana gösterilir.
pub fn validate(key: &str, value: &Value) -> Result<(&'static SettingSpec, SettingValue), String> {
    let spec = spec(key).ok_or_else(|| {
        let names: Vec<&str> = ALLOWED.iter().map(|s| s.key).collect();
        format!(
            "setting '{key}' is not allowed; allowed: {}",
            names.join(", ")
        )
    })?;
    let bad = |what: &str| format!("invalid value for '{key}': expected {what}");
    let v = match spec.kind {
        Kind::Bool => SettingValue::Bool(value.as_bool().ok_or_else(|| bad("true or false"))?),
        Kind::Int { min, max } => {
            let n = as_int(value).ok_or_else(|| bad("an integer"))?;
            if !(min..=max).contains(&n) {
                return Err(bad(&format!("an integer from {min} to {max}")));
            }
            SettingValue::Int(n)
        }
        Kind::OneOfInt(allowed) => {
            let n = as_int(value).ok_or_else(|| bad("an integer"))?;
            if !allowed.contains(&n) {
                return Err(bad(&format!("one of {allowed:?}")));
            }
            SettingValue::Int(n)
        }
        Kind::OneOf(allowed) => {
            let s = value.as_str().ok_or_else(|| bad("a string"))?;
            if !allowed.contains(&s) {
                return Err(bad(&format!("one of {}", allowed.join(", "))));
            }
            SettingValue::Str(s.to_string())
        }
        Kind::Id { max } => {
            let s = value.as_str().ok_or_else(|| bad("a string"))?.trim();
            let ok = !s.is_empty()
                && s.chars().count() <= max
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if !ok {
                return Err(bad("an id of letters, digits, '-' and '_'"));
            }
            SettingValue::Str(s.to_string())
        }
    };
    Ok((spec, v))
}

/// JSON Schema `value` alanı: izinli türlerin birleşimi.
pub fn value_schema() -> Value {
    serde_json::json!({
        "description": "New value. Type depends on the key; see the setting list in this tool's description.",
        "type": ["boolean", "integer", "string"]
    })
}

/// Araç açıklamasına konan okunur liste.
pub fn describe_allowed() -> String {
    let mut out = String::new();
    for s in ALLOWED {
        let ty = match s.kind {
            Kind::Bool => "boolean".to_string(),
            Kind::Int { min, max } => format!("integer {min}-{max}"),
            Kind::OneOfInt(v) => format!("one of {v:?}"),
            Kind::OneOf(v) => format!("one of {}", v.join("|")),
            Kind::Id { .. } => "id string".to_string(),
        };
        out.push_str(&format!("\n- {}: {} ({})", s.key, s.description, ty));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn allowed_keys_are_accepted_with_valid_values() {
        for (k, v) in [
            ("performance_preset", json!("battery")),
            ("theme", json!("system")),
            ("accent", json!("#ff8a72")),
            ("accent", json!("#e6b980")),
            ("accent", json!("cover")),
            ("text_scale", json!(110)),
            ("compact", json!(true)),
            ("crossfade_seconds", json!(6)),
            ("crossfade_seconds", json!(6.0)),
            ("normalize", json!(false)),
            ("eq_preset", json!("rock")),
            ("sleep_timer", json!("end_of_track")),
            ("language", json!("pt-BR")),
            ("show_smart_playlists", json!(true)),
            ("lyrics_auto_open", json!(false)),
            ("lyrics_reading", json!(true)),
        ] {
            assert!(validate(k, &v).is_ok(), "{k} {v}");
        }
    }

    #[test]
    fn forbidden_keys_are_rejected() {
        for k in [
            "integrations.mcp",
            "discord.enabled",
            "discord.app_id",
            "listenbrainz.enabled",
            "account",
            "cookies",
            "update.channel",
            "data_dir",
            "listen_together",
            "player.volume",
            "",
            "performance_preset ",
            "Accent",
        ] {
            assert!(validate(k, &json!(true)).is_err(), "{k}");
            assert!(spec(k).is_none(), "{k}");
        }
    }

    #[test]
    fn no_allowed_key_names_a_forbidden_area() {
        for s in ALLOWED {
            for bad in [
                "mcp",
                "integrations",
                "discord",
                "account",
                "cookie",
                "token",
                "update",
                "path",
                "dir",
                "together",
                "lastfm",
                "listenbrainz",
                "password",
            ] {
                assert!(!s.key.contains(bad), "{}", s.key);
            }
        }
    }

    #[test]
    fn bad_values_are_rejected() {
        for (k, v) in [
            ("performance_preset", json!("custom")),
            ("performance_preset", json!(1)),
            ("theme", json!("blue")),
            ("accent", json!("#000000")),
            ("accent", json!("red")),
            ("text_scale", json!(95)),
            ("text_scale", json!("100")),
            ("compact", json!("yes")),
            ("compact", json!(1)),
            ("crossfade_seconds", json!(13)),
            ("crossfade_seconds", json!(-1)),
            ("crossfade_seconds", json!(1.5)),
            ("crossfade_seconds", json!("3")),
            ("eq_preset", json!("")),
            ("eq_preset", json!("a b")),
            ("eq_preset", json!("x".repeat(41))),
            ("eq_preset", json!(3)),
            ("sleep_timer", json!(15)),
            ("sleep_timer", json!("20")),
            ("language", json!("xx")),
            ("lyrics_auto_open", json!(null)),
        ] {
            assert!(validate(k, &v).is_err(), "{k} {v}");
        }
    }

    #[test]
    fn keys_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for s in ALLOWED {
            assert!(seen.insert(s.key), "{}", s.key);
        }
    }
}
