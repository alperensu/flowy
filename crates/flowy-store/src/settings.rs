use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Store;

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

    /// Deletes the given keys (missing keys are ignored), in one transaction.
    pub fn remove_settings(&self, keys: &[&str]) -> anyhow::Result<()> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        for k in keys {
            tx.execute("DELETE FROM settings WHERE key = ?1", params![k])?;
        }
        tx.commit()?;
        Ok(())
    }
}
