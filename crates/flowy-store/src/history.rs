use std::collections::HashSet;

use flowy_plugin_api::Track;
use rusqlite::params;

use crate::Store;
use crate::library::track_from_json;

const MAX_SEARCHES: i64 = 20;
/// Retention: only the most recent plays are kept.
const MAX_PLAYS: i64 = 10_000;
/// Upper bound for `recent_plays`.
const MAX_RECENT_LIMIT: usize = 10_000;

impl Store {
    pub fn record_play(&self, track: &Track, at_unix: i64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO plays (provider, id, json, at) VALUES (?1, ?2, ?3, ?4)",
            params![
                track.provider,
                track.id,
                serde_json::to_string(track)?,
                at_unix
            ],
        )?;
        // Retention: trim the oldest rows beyond the cap.
        tx.execute(
            "DELETE FROM plays WHERE seq <= (SELECT MAX(seq) FROM plays) - ?1",
            params![MAX_PLAYS],
        )?;
        tx.commit()?;
        drop(conn);
        self.invalidate_taste();
        Ok(())
    }

    /// Deletes the whole play history. The moment is recorded so the home page taste
    /// profile ignores older listens too (statistics are cleared separately).
    pub fn clear_history(&self) -> anyhow::Result<()> {
        {
            let conn = self.conn();
            let tx = conn.unchecked_transaction()?;
            tx.execute("DELETE FROM plays", [])?;
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![
                    crate::home::HISTORY_CLEARED_AT_KEY,
                    (self.now().saturating_mul(1000)).to_string()
                ],
            )?;
            tx.commit()?;
        }
        self.invalidate_taste();
        Ok(())
    }

    pub fn recent_plays(&self, limit: usize) -> anyhow::Result<Vec<(Track, i64)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT json, at FROM plays ORDER BY at DESC, seq DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit.min(MAX_RECENT_LIMIT) as i64], |r| {
            Ok((track_from_json(r.get(0)?)?, r.get::<_, i64>(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Set of `provider:id` keys played at or after `since_unix`.
    pub fn played_since(&self, since_unix: i64) -> anyhow::Result<HashSet<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT DISTINCT provider, id FROM plays WHERE at >= ?1")?;
        let rows = stmt.query_map(params![since_unix], |r| {
            Ok(format!(
                "{}:{}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn add_search(&self, q: &str) -> anyhow::Result<()> {
        let q = q.trim();
        if q.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM searches WHERE q = ?1", params![q])?;
        tx.execute("INSERT INTO searches (q) VALUES (?1)", params![q])?;
        tx.execute(
            "DELETE FROM searches WHERE seq NOT IN
             (SELECT seq FROM searches ORDER BY seq DESC LIMIT ?1)",
            params![MAX_SEARCHES],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn recent_searches(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT q FROM searches ORDER BY seq DESC")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn clear_searches(&self) -> anyhow::Result<()> {
        self.conn().execute("DELETE FROM searches", [])?;
        Ok(())
    }
}
