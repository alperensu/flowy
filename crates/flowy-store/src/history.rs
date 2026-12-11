use std::collections::HashSet;

use flowy_plugin_api::Track;
use rusqlite::params;

use crate::Store;
use crate::library::track_from_json;

const MAX_SEARCHES: i64 = 20;

impl Store {
    pub fn record_play(&self, track: &Track, at_unix: i64) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO plays (provider, id, json, at) VALUES (?1, ?2, ?3, ?4)",
            params![
                track.provider,
                track.id,
                serde_json::to_string(track)?,
                at_unix
            ],
        )?;
        Ok(())
    }

    pub fn recent_plays(&self, limit: usize) -> anyhow::Result<Vec<(Track, i64)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT json, at FROM plays ORDER BY at DESC, seq DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok((track_from_json(r.get(0)?)?, r.get::<_, i64>(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// `since_unix` ve sonrasında çalınanların `provider:id` kümesi.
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
        let tx = conn.transaction()?;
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
