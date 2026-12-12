use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Store;

/// Settings keys owned by the audio core (`flowy-core` reads and writes them; values are JSON).
pub mod keys {
    /// `flowy_audio::EqSettings`: enabled flag, selected preset id, preamp and band gains.
    pub const AUDIO_EQ: &str = "audio.eq";
    /// `flowy_audio::EqParams`: the user's own ("Özel") curve, kept while a preset is selected.
    pub const AUDIO_EQ_CUSTOM: &str = "audio.eq_custom";
    /// `bool`: trim silence at the start and the end of tracks (default off).
    pub const AUDIO_SKIP_SILENCE: &str = "audio.skip_silence";
    /// `u32` seconds (10..=30): sleep-timer fade-out length (default 20).
    pub const SLEEP_FADE_SECS: &str = "sleep.fade_secs";
}

impl Store {
    /// `None` if the key is missing or the value cannot be decoded.
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let json: String = self
            .conn()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .ok()??;
        serde_json::from_str(&json).ok()
    }

    pub fn set<T: Serialize>(&self, key: &str, value: &T) -> anyhow::Result<()> {
        let json = serde_json::to_string(value)?;
        self.conn().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, json],
        )?;
        Ok(())
    }
}
