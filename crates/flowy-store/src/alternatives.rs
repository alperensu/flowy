//! Small side tables kept outside the numbered migrations (see `ENSURED_TABLES`):
//! the user's "play another recording" choice per track, how an imported track was matched,
//! and unfinished list imports (`import_drafts`, created by [`IMPORT_DRAFTS_TABLE`]).

use rusqlite::{OptionalExtension, params};

use crate::Store;

/// Import match records kept; older ones are dropped when new ones are recorded.
pub const MAX_IMPORT_MATCHES: usize = 20_000;

/// The recording the user chose to play in place of a track's default one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alternative {
    pub provider: String,
    pub id: String,
    pub title: String,
    /// "song", "video" or "live" (as shown in the picker).
    pub kind: String,
    pub duration_ms: Option<u64>,
}

/// Why an imported track is the one it is.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportMatch {
    pub source_title: String,
    pub source_artists: String,
    /// Matching score in `0.0..=1.0`.
    pub score: f32,
    pub duration_gap_ms: Option<u64>,
}

impl Store {
    /// Remembers that `provider:track_id` plays `alt` from now on.
    pub fn set_alternative(
        &self,
        provider: &str,
        track_id: &str,
        alt: &Alternative,
    ) -> anyhow::Result<()> {
        let now = self.now();
        self.conn().execute(
            "INSERT INTO track_alternatives
                 (provider, track_id, alt_provider, alt_id, alt_title, alt_kind, alt_duration_ms, chosen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(provider, track_id) DO UPDATE SET
                 alt_provider = excluded.alt_provider, alt_id = excluded.alt_id,
                 alt_title = excluded.alt_title, alt_kind = excluded.alt_kind,
                 alt_duration_ms = excluded.alt_duration_ms, chosen_at = excluded.chosen_at",
            params![
                provider,
                track_id,
                alt.provider,
                alt.id,
                alt.title,
                alt.kind,
                alt.duration_ms.map(|d| d as i64),
                now
            ],
        )?;
        Ok(())
    }

    /// The chosen recording of a track, if any.
    pub fn alternative(&self, provider: &str, track_id: &str) -> Option<Alternative> {
        self.conn()
            .query_row(
                "SELECT alt_provider, alt_id, alt_title, alt_kind, alt_duration_ms
                 FROM track_alternatives WHERE provider = ?1 AND track_id = ?2",
                params![provider, track_id],
                |r| {
                    Ok(Alternative {
                        provider: r.get(0)?,
                        id: r.get(1)?,
                        title: r.get(2)?,
                        kind: r.get(3)?,
                        duration_ms: r.get::<_, Option<i64>>(4)?.map(|d| d.max(0) as u64),
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }

    /// "Varsayılana dön": forgets the choice. True if there was one.
    pub fn clear_alternative(&self, provider: &str, track_id: &str) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "DELETE FROM track_alternatives WHERE provider = ?1 AND track_id = ?2",
            params![provider, track_id],
        )?;
        Ok(n > 0)
    }

    /// Records (latest import wins) how `provider:track_id` was matched to its source row.
    pub fn record_import_matches(
        &self,
        rows: &[(String, String, ImportMatch)],
    ) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO import_matches
                     (provider, track_id, source_title, source_artists, score, duration_gap_ms, imported_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(provider, track_id) DO UPDATE SET
                     source_title = excluded.source_title, source_artists = excluded.source_artists,
                     score = excluded.score, duration_gap_ms = excluded.duration_gap_ms,
                     imported_at = excluded.imported_at",
            )?;
            for (provider, id, m) in rows {
                stmt.execute(params![
                    provider,
                    id,
                    m.source_title,
                    m.source_artists,
                    f64::from(m.score),
                    m.duration_gap_ms.map(|d| d as i64),
                    now
                ])?;
            }
        }
        // Old records (of deleted tracks too) must not pile up for ever: keep the newest ones.
        tx.execute(
            "DELETE FROM import_matches WHERE rowid IN (
                 SELECT rowid FROM import_matches
                 ORDER BY imported_at DESC, rowid DESC LIMIT -1 OFFSET ?1)",
            params![MAX_IMPORT_MATCHES as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn import_match(&self, provider: &str, track_id: &str) -> Option<ImportMatch> {
        self.conn()
            .query_row(
                "SELECT source_title, source_artists, score, duration_gap_ms
                 FROM import_matches WHERE provider = ?1 AND track_id = ?2",
                params![provider, track_id],
                |r| {
                    Ok(ImportMatch {
                        source_title: r.get(0)?,
                        source_artists: r.get(1)?,
                        score: r.get::<_, f64>(2)? as f32,
                        duration_gap_ms: r.get::<_, Option<i64>>(3)?.map(|d| d.max(0) as u64),
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }
}

// ---------------------------------------------------------------------------
// Unfinished imports ("sürdür"): one row per source list, state kept as opaque JSON
// ---------------------------------------------------------------------------

/// Created idempotently by `schema::migrate` (a new table changes no existing data and
/// claims no `user_version`).
pub(crate) const IMPORT_DRAFTS_TABLE: &str = "CREATE TABLE IF NOT EXISTS import_drafts (
        draft_key TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        title TEXT NOT NULL,
        total INTEGER NOT NULL,
        done INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        state_json TEXT NOT NULL
    );";

/// Drafts kept; the oldest ones go when a new one is saved.
pub const MAX_IMPORT_DRAFTS: usize = 5;
/// Drafts not touched for this long (seconds) are dropped on pruning: 30 days.
pub const IMPORT_DRAFT_MAX_AGE_SECS: i64 = 30 * 24 * 3600;

/// Header of a saved import (without its state).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDraftInfo {
    pub key: String,
    pub kind: String,
    pub title: String,
    pub total: u32,
    pub done: u32,
    pub updated_at: i64,
}

impl Store {
    /// Saves (replaces) the draft of one import. `state_json` is opaque to the store.
    pub fn save_import_draft(
        &self,
        key: &str,
        kind: &str,
        title: &str,
        total: u32,
        done: u32,
        state_json: &str,
    ) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO import_drafts
                 (draft_key, kind, title, total, done, created_at, updated_at, state_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7)
             ON CONFLICT(draft_key) DO UPDATE SET
                 kind = excluded.kind, title = excluded.title, total = excluded.total,
                 done = excluded.done, updated_at = excluded.updated_at,
                 state_json = excluded.state_json",
            params![key, kind, title, total, done, now, state_json],
        )?;
        tx.execute(
            "DELETE FROM import_drafts WHERE draft_key IN (
                 SELECT draft_key FROM import_drafts
                 ORDER BY updated_at DESC, rowid DESC LIMIT -1 OFFSET ?1)",
            params![MAX_IMPORT_DRAFTS as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Saved imports, newest first (state not loaded).
    pub fn import_drafts(&self) -> Vec<ImportDraftInfo> {
        let conn = self.conn();
        let Ok(mut stmt) = conn.prepare(
            "SELECT draft_key, kind, title, total, done, updated_at FROM import_drafts
             ORDER BY updated_at DESC, rowid DESC",
        ) else {
            return Vec::new();
        };
        stmt.query_map([], |r| {
            Ok(ImportDraftInfo {
                key: r.get(0)?,
                kind: r.get(1)?,
                title: r.get(2)?,
                total: r.get::<_, i64>(3)?.clamp(0, i64::from(u32::MAX)) as u32,
                done: r.get::<_, i64>(4)?.clamp(0, i64::from(u32::MAX)) as u32,
                updated_at: r.get(5)?,
            })
        })
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    pub fn import_draft_state(&self, key: &str) -> Option<String> {
        self.conn()
            .query_row(
                "SELECT state_json FROM import_drafts WHERE draft_key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn delete_import_draft(&self, key: &str) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "DELETE FROM import_drafts WHERE draft_key = ?1",
            params![key],
        )?;
        Ok(n > 0)
    }

    /// Drops drafts older than [`IMPORT_DRAFT_MAX_AGE_SECS`]; returns how many.
    pub fn prune_import_drafts(&self) -> anyhow::Result<usize> {
        let cutoff = self.now() - IMPORT_DRAFT_MAX_AGE_SECS;
        Ok(self.conn().execute(
            "DELETE FROM import_drafts WHERE updated_at < ?1",
            params![cutoff],
        )?)
    }

    /// Creates the playlist, adds its songs and removes the import's draft in ONE
    /// transaction: after a crash either the list exists and the draft is gone, or neither
    /// happened (so a resumed import can never create the list twice).
    pub fn create_import_playlist(
        &self,
        name: &str,
        tracks: &[flowy_plugin_api::Track],
        draft_key: Option<&str>,
    ) -> anyhow::Result<i64> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id = crate::library::create_playlist_in(&tx, name, None, now)?;
        crate::library::add_to_playlist_in(&tx, id, tracks, now)?;
        if let Some(key) = draft_key {
            tx.execute(
                "DELETE FROM import_drafts WHERE draft_key = ?1",
                params![key],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }
}

#[cfg(test)]
mod draft_tests {
    use super::*;

    fn track(id: &str) -> flowy_plugin_api::Track {
        flowy_plugin_api::Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: id.into(),
            artists: vec![],
            album: None,
            duration_ms: Some(200_000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn drafts_are_upserted_listed_pruned_and_deleted() {
        let st = Store::open_in_memory().unwrap();
        assert!(st.import_drafts().is_empty());
        st.save_import_draft("k1", "M3u", "Liste", 10, 2, "{\"a\":1}")
            .unwrap();
        st.save_import_draft("k1", "M3u", "Liste", 10, 7, "{\"a\":2}")
            .unwrap();
        let d = st.import_drafts();
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].total, d[0].done), (10, 7));
        assert_eq!(st.import_draft_state("k1").as_deref(), Some("{\"a\":2}"));
        assert_eq!(st.import_draft_state("none"), None);
        for i in 0..8 {
            st.save_import_draft(&format!("n{i}"), "M3u", "x", 1, 0, "{}")
                .unwrap();
        }
        assert_eq!(st.import_drafts().len(), MAX_IMPORT_DRAFTS);
        assert_eq!(st.prune_import_drafts().unwrap(), 0);
        assert!(st.delete_import_draft("n7").unwrap());
        assert!(!st.delete_import_draft("n7").unwrap());
    }

    #[test]
    fn creating_the_list_removes_the_draft_atomically_and_only_once() {
        let st = Store::open_in_memory().unwrap();
        st.save_import_draft("k", "M3u", "L", 2, 2, "{}").unwrap();
        let id = st
            .create_import_playlist("Liste", &[track("a"), track("b")], Some("k"))
            .unwrap();
        assert!(st.import_drafts().is_empty());
        assert_eq!(st.playlist_tracks(id).unwrap().len(), 2);
        // A later, unrelated creation without a draft leaves other drafts alone.
        st.save_import_draft("other", "M3u", "L", 1, 1, "{}")
            .unwrap();
        st.create_import_playlist("Başka", &[track("c")], None)
            .unwrap();
        assert_eq!(st.import_drafts().len(), 1);
    }
}
