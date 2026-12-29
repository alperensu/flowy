use rusqlite::{OptionalExtension, TransactionBehavior, params};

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

    /// Writes a cached value only when `replace` accepts the current unexpired value.
    /// The check and write share one immediate transaction.
    pub fn cache_put_if(
        &self,
        key: &str,
        value: &str,
        ttl_secs: i64,
        replace: impl FnOnce(Option<&str>) -> bool,
    ) -> anyhow::Result<bool> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM response_cache WHERE expires_at <= ?1",
            params![now],
        )?;
        let current: Option<String> = tx
            .query_row(
                "SELECT value FROM response_cache WHERE key = ?1 AND expires_at > ?2",
                params![key, now],
                |r| r.get(0),
            )
            .optional()?;
        if !replace(current.as_deref()) {
            tx.commit()?;
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO response_cache (key, value, expires_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at",
            params![key, value, now.saturating_add(ttl_secs)],
        )?;
        tx.commit()?;
        Ok(true)
    }
}

impl Store {
    /// Deletes every cached response. The app must call this on logout and on
    /// account switch so one account's responses never reach another.
    pub fn cache_clear(&self) -> anyhow::Result<()> {
        self.conn().execute("DELETE FROM response_cache", [])?;
        Ok(())
    }

    /// Like [`Store::cache_get`], with the key namespaced by an account scope.
    pub fn cache_get_scoped(&self, scope: &str, key: &str) -> Option<String> {
        self.cache_get(&scoped_key(scope, key))
    }

    /// Like [`Store::cache_put`], with the key namespaced by an account scope.
    /// Keys and values must never contain tokens, cookies or auth headers.
    pub fn cache_put_scoped(
        &self,
        scope: &str,
        key: &str,
        value: &str,
        ttl_secs: i64,
    ) -> anyhow::Result<()> {
        self.cache_put(&scoped_key(scope, key), value, ttl_secs)
    }
}

/// The unit separator cannot be confused with normal key text.
fn scoped_key(scope: &str, key: &str) -> String {
    format!("{scope}\u{1f}{key}")
}
