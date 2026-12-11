use rusqlite::{OptionalExtension, params};

use crate::Store;

impl Store {
    /// Returns `None` once the TTL has expired.
    pub fn cache_get(&self, key: &str) -> Option<String> {
        let now = self.now();
        self.conn()
            .query_row(
                "SELECT value FROM response_cache WHERE key = ?1 AND expires_at > ?2",
                params![key, now],
                |r| r.get(0),
            )
            .optional()
            .ok()?
    }

    pub fn cache_put(&self, key: &str, value: &str, ttl_secs: i64) -> anyhow::Result<()> {
        let now = self.now();
        let conn = self.conn();
        // Opportunistically purge expired entries.
        conn.execute(
            "DELETE FROM response_cache WHERE expires_at <= ?1",
            params![now],
        )?;
        conn.execute(
            "INSERT INTO response_cache (key, value, expires_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at",
            params![key, value, now.saturating_add(ttl_secs)],
        )?;
        Ok(())
    }
}
