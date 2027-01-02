use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Store;

/// Settings keys owned by the audio core (`flowy-core` reads and writes them; values are JSON).
pub mod keys {
    /// `flowy_audio::EqSettings`: enabled flag, selected preset id, preamp, band gains and
    /// the user's own ("Özel") curve, in one record.
    pub const AUDIO_EQ: &str = "audio.eq";
    /// `bool`: trim silence at the start and the end of tracks (default off).
    pub const AUDIO_SKIP_SILENCE: &str = "audio.skip_silence";
    /// `bool`, default off: the equalizer curve is kept per output device and switches with it.
    pub const AUDIO_EQ_PER_DEVICE: &str = "audio.eq_per_device";
    pub const AUDIO_OUTPUT_DEVICE: &str = "audio.output_device";
    /// `flowy_audio::DeviceEqs`: per-device 10-band curves, which device owns the live one,
    /// and per-device headphone correction profiles (`DeviceEqs::headphones`, ignored by older
    /// app versions).
    pub const AUDIO_EQ_DEVICES: &str = "audio.eq_devices";
    /// `Vec<flowy_audio::UserEqPreset>`: the user's named equalizer presets (at most 30).
    pub const AUDIO_EQ_PRESETS: &str = "audio.eq_saved_presets";
    /// `u8` 0..=3: headphone crossfeed (off, light, medium, strong); default off.
    pub const AUDIO_CROSSFEED: &str = "audio.crossfeed";
    /// `bool`, default off: no crossfade within an album, crossfade follows a natural fade-out.
    pub const AUDIO_SMART_TRANSITIONS: &str = "audio.smart_transitions";
    pub const AUDIO_BEAT_MATCH: &str = "audio.beat_match";
    /// `bool`, default off: playback speed and pitch survive a restart ("Hızı hatırla").
    pub const AUDIO_REMEMBER_TUNE: &str = "audio.remember_tune";
    /// `flowy_audio::Tune`: the remembered speed / pitch (only read when remembering).
    pub const AUDIO_TUNE: &str = "audio.tune";
    /// `flowy_audio::Effect` (JSON); only stored while [`AUDIO_REMEMBER_TUNE`] is on.
    pub const AUDIO_EFFECT: &str = "audio.effect";
    /// `u32` seconds (10..=30): sleep-timer fade-out length (default 20).
    pub const SLEEP_FADE_SECS: &str = "sleep.fade_secs";
    /// `u8` 0..=2: the shuffle button's mode (off, shuffle, smart shuffle); restored at launch.
    pub const SHUFFLE_MODE: &str = "player.shuffle_mode";
    /// `bool`, default on: the shuffle button includes the smart shuffle step. Written by the
    /// settings page; the core only reads it to fall back from a saved smart mode.
    pub const SMART_SHUFFLE: &str = "player.smart_shuffle";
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
        if key == crate::STATS_ENABLED_KEY {
            return self.set_settings(&[(key, serde_json::to_value(value)?)]);
        }
        let json = serde_json::to_string(value)?;
        self.conn().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, json],
        )?;
        Ok(())
    }

    /// Writes several keys in one transaction (a reader never sees half of them).
    pub fn set_settings(&self, entries: &[(&str, serde_json::Value)]) -> anyhow::Result<()> {
        self.change_settings(|tx| {
            for (k, v) in entries {
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![k, serde_json::to_string(v)?],
                )?;
            }
            Ok(())
        })
    }

    /// One transaction over the settings. Statistics that come back on with it are announced to the
    /// paired devices: what they kept back meanwhile is fetched without waiting for a new event.
    fn change_settings(
        &self,
        change: impl FnOnce(&rusqlite::Transaction<'_>) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let conn = self.conn();
        // Okuyarak başlar: yazma hakkı baştan alınmazsa araya giren bir yazma bunu beklemeden düşürür.
        let tx =
            rusqlite::Transaction::new_unchecked(&conn, rusqlite::TransactionBehavior::Immediate)?;
        let was_off = crate::sync::stats_off_in(&tx)?;
        change(&tx)?;
        if was_off && !crate::sync::stats_off_in(&tx)? {
            crate::sync::note_stats_on_in(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Replaces a whole group of settings atomically: every key of `scope` is deleted, then
    /// `entries` are written. A key in `scope` without an entry ends up unset (its default).
    pub fn replace_settings(
        &self,
        scope: &[&str],
        entries: &[(&str, serde_json::Value)],
    ) -> anyhow::Result<()> {
        self.change_settings(|tx| {
            for k in scope {
                tx.execute("DELETE FROM settings WHERE key = ?1", params![k])?;
            }
            for (k, v) in entries {
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![k, serde_json::to_string(v)?],
                )?;
            }
            Ok(())
        })
    }

    /// Stored value size in bytes (checked before decoding large values), `None` if missing.
    pub fn setting_len(&self, key: &str) -> Option<usize> {
        self.conn()
            .query_row(
                "SELECT length(CAST(value AS BLOB)) FROM settings WHERE key = ?1",
                params![key],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .ok()?
            .map(|n| n.max(0) as usize)
    }

    /// Deletes the given keys (missing keys are ignored), in one transaction.
    pub fn remove_settings(&self, keys: &[&str]) -> anyhow::Result<()> {
        self.change_settings(|tx| {
            for k in keys {
                tx.execute("DELETE FROM settings WHERE key = ?1", params![k])?;
            }
            Ok(())
        })
    }
}
