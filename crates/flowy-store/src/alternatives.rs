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

/// Created idempotently by `schema::migrate` (new tables change no existing data and
/// claim no `user_version`). `gen` is the generation of the import run that wrote the row;
/// `import_draft_done` remembers the run that turned a draft into a playlist.
pub(crate) const IMPORT_DRAFTS_TABLE: &str = "CREATE TABLE IF NOT EXISTS import_drafts (
        draft_key TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        title TEXT NOT NULL,
        total INTEGER NOT NULL,
        done INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        state_json TEXT NOT NULL,
        gen INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS import_draft_done (
        draft_key TEXT PRIMARY KEY,
        gen INTEGER NOT NULL,
        playlist_id INTEGER NOT NULL,
        at INTEGER NOT NULL
    );";

/// Drafts kept; the oldest ones go when a new one is saved (a file with several lists
/// saves one draft per list).
pub const MAX_IMPORT_DRAFTS: usize = 30;
/// Sum of the saved states (bytes); the oldest drafts go beyond it.
pub const MAX_IMPORT_DRAFT_BYTES: i64 = 96 * 1024 * 1024;
/// Drafts not touched for this long (seconds) are dropped on pruning: 30 days.
pub const IMPORT_DRAFT_MAX_AGE_SECS: i64 = 30 * 24 * 3600;

/// Removes old drafts and finished-run markers. Also run when the database is opened, so
/// private list names and results do not outlive the limit if the import page is never
/// opened again.
pub(crate) fn prune_import_drafts_in(
    conn: &rusqlite::Connection,
    now: i64,
) -> rusqlite::Result<usize> {
    let cutoff = now - IMPORT_DRAFT_MAX_AGE_SECS;
    let n = conn.execute(
        "DELETE FROM import_drafts WHERE updated_at < ?1",
        params![cutoff],
    )?;
    conn.execute(
        "DELETE FROM import_draft_done WHERE at < ?1",
        params![cutoff],
    )?;
    Ok(n)
}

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
    /// Saves (replaces) the draft of one import run. `run_gen` is the run's generation (any
    /// number that grows with every new run of the same list, e.g. a clock reading):
    ///
    /// * a write from an older run than the stored row is refused;
    /// * a write for a draft that already became a playlist (same or older run) is refused,
    ///   so a late write of a cancelled or finished run can neither overwrite newer
    ///   progress nor bring a consumed draft back.
    ///
    /// Returns whether the state was stored. `state_json` is opaque to the store.
    #[allow(clippy::too_many_arguments)]
    pub fn save_import_draft(
        &self,
        key: &str,
        run_gen: i64,
        kind: &str,
        title: &str,
        total: u32,
        done: u32,
        state_json: &str,
    ) -> anyhow::Result<bool> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let consumed: Option<i64> = tx
            .query_row(
                "SELECT gen FROM import_draft_done WHERE draft_key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        if consumed.is_some_and(|g| g >= run_gen) {
            return Ok(false);
        }
        let stored: Option<i64> = tx
            .query_row(
                "SELECT gen FROM import_drafts WHERE draft_key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        if stored.is_some_and(|g| g > run_gen) {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO import_drafts
                 (draft_key, kind, title, total, done, created_at, updated_at, state_json, gen)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8)
             ON CONFLICT(draft_key) DO UPDATE SET
                 kind = excluded.kind, title = excluded.title, total = excluded.total,
                 done = excluded.done, updated_at = excluded.updated_at,
                 state_json = excluded.state_json, gen = excluded.gen",
            params![key, kind, title, total, done, now, state_json, run_gen],
        )?;
        tx.execute(
            "DELETE FROM import_drafts WHERE draft_key IN (
                 SELECT draft_key FROM import_drafts
                 ORDER BY updated_at DESC, rowid DESC LIMIT -1 OFFSET ?1)",
            params![MAX_IMPORT_DRAFTS as i64],
        )?;
        // Total size: drop the oldest others (never the row just written).
        loop {
            let total_bytes: i64 = tx.query_row(
                "SELECT COALESCE(SUM(length(state_json)), 0) FROM import_drafts",
                [],
                |r| r.get(0),
            )?;
            if total_bytes <= MAX_IMPORT_DRAFT_BYTES {
                break;
            }
            let n = tx.execute(
                "DELETE FROM import_drafts WHERE draft_key = (
                     SELECT draft_key FROM import_drafts WHERE draft_key != ?1
                     ORDER BY updated_at ASC, rowid ASC LIMIT 1)",
                params![key],
            )?;
            if n == 0 {
                break;
            }
        }
        tx.commit()?;
        Ok(true)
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

    /// Deletes a draft the user discarded. The run that wrote it (and any older one) may
    /// not bring it back: a late save of that run is refused.
    pub fn delete_import_draft(&self, key: &str) -> anyhow::Result<bool> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let run_gen: Option<i64> = tx
            .query_row(
                "SELECT gen FROM import_drafts WHERE draft_key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        let n = tx.execute(
            "DELETE FROM import_drafts WHERE draft_key = ?1",
            params![key],
        )?;
        if let Some(g) = run_gen {
            // playlist_id 0: discarded, not created.
            tx.execute(
                "INSERT INTO import_draft_done (draft_key, gen, playlist_id, at)
                 VALUES (?1, ?2, 0, ?3)
                 ON CONFLICT(draft_key) DO UPDATE SET gen = MAX(gen, excluded.gen), at = excluded.at",
                params![key, g, now],
            )?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    /// Drops drafts older than [`IMPORT_DRAFT_MAX_AGE_SECS`]; returns how many.
    pub fn prune_import_drafts(&self) -> anyhow::Result<usize> {
        Ok(prune_import_drafts_in(&self.conn(), self.now())?)
    }

    /// Creates the playlist, adds its songs and removes the import's draft in ONE
    /// transaction: after a crash either the list exists and the draft is gone, or neither
    /// happened. `draft` is the draft key with the generation of the run that made the
    /// list; a second call for the same key and generation (a double click, a retry after
    /// a lost answer) returns the playlist made by the first instead of creating another.
    pub fn create_import_playlist(
        &self,
        name: &str,
        tracks: &[flowy_plugin_api::Track],
        draft: Option<(&str, i64)>,
    ) -> anyhow::Result<i64> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some((key, run_gen)) = draft {
            let done: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT gen, playlist_id FROM import_draft_done WHERE draft_key = ?1",
                    params![key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((g, id)) = done
                && g >= run_gen
                && id > 0
            {
                return Ok(id);
            }
        }
        let id = crate::library::create_playlist_in(&tx, name, None, now)?;
        crate::library::add_to_playlist_in(&tx, id, tracks, now)?;
        if let Some((key, run_gen)) = draft {
            tx.execute(
                "DELETE FROM import_drafts WHERE draft_key = ?1",
                params![key],
            )?;
            tx.execute(
                "INSERT INTO import_draft_done (draft_key, gen, playlist_id, at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(draft_key) DO UPDATE SET
                     gen = excluded.gen, playlist_id = excluded.playlist_id, at = excluded.at",
                params![key, run_gen, id, now],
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
        assert!(
            st.save_import_draft("k1", 1, "M3u", "Liste", 10, 2, "{\"a\":1}")
                .unwrap()
        );
        assert!(
            st.save_import_draft("k1", 1, "M3u", "Liste", 10, 7, "{\"a\":2}")
                .unwrap()
        );
        let d = st.import_drafts();
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].total, d[0].done), (10, 7));
        assert_eq!(st.import_draft_state("k1").as_deref(), Some("{\"a\":2}"));
        assert_eq!(st.import_draft_state("none"), None);
        for i in 0..(MAX_IMPORT_DRAFTS + 4) {
            st.save_import_draft(&format!("n{i}"), 1, "M3u", "x", 1, 0, "{}")
                .unwrap();
        }
        assert_eq!(st.import_drafts().len(), MAX_IMPORT_DRAFTS);
        assert_eq!(st.prune_import_drafts().unwrap(), 0);
        let last = format!("n{}", MAX_IMPORT_DRAFTS + 3);
        assert!(st.delete_import_draft(&last).unwrap());
        assert!(!st.delete_import_draft(&last).unwrap());
    }

    #[test]
    fn creating_the_list_removes_the_draft_atomically() {
        let st = Store::open_in_memory().unwrap();
        st.save_import_draft("k", 5, "M3u", "L", 2, 2, "{}")
            .unwrap();
        let id = st
            .create_import_playlist("Liste", &[track("a"), track("b")], Some(("k", 5)))
            .unwrap();
        assert!(st.import_drafts().is_empty());
        assert_eq!(st.playlist_tracks(id).unwrap().len(), 2);
        // An unrelated creation without a draft leaves other drafts alone.
        st.save_import_draft("other", 1, "M3u", "L", 1, 1, "{}")
            .unwrap();
        st.create_import_playlist("Başka", &[track("c")], None)
            .unwrap();
        assert_eq!(st.import_drafts().len(), 1);
    }

    #[test]
    fn creating_twice_with_the_same_draft_key_makes_one_playlist() {
        let st = Store::open_in_memory().unwrap();
        st.save_import_draft("k", 7, "M3u", "L", 1, 1, "{}")
            .unwrap();
        let a = st
            .create_import_playlist("Liste", &[track("a")], Some(("k", 7)))
            .unwrap();
        // Double click / retry after a lost answer: same key, same run.
        let b = st
            .create_import_playlist("Liste", &[track("a")], Some(("k", 7)))
            .unwrap();
        assert_eq!(a, b);
        let lists: Vec<_> = st
            .playlists()
            .unwrap()
            .into_iter()
            .filter(|p| p.name == "Liste")
            .collect();
        assert_eq!(lists.len(), 1);
        // A NEW run of the same file (later generation) is a new import: a new list.
        let c = st
            .create_import_playlist("Liste", &[track("a")], Some(("k", 8)))
            .unwrap();
        assert_ne!(a, c);
    }

    #[test]
    fn late_writes_of_an_old_run_cannot_override_or_resurrect() {
        let st = Store::open_in_memory().unwrap();
        // Newer run progress is not overwritten by the late save of a cancelled run.
        assert!(
            st.save_import_draft("k", 10, "M3u", "L", 5, 3, "{\"new\":1}")
                .unwrap()
        );
        assert!(
            !st.save_import_draft("k", 9, "M3u", "L", 5, 1, "{\"old\":1}")
                .unwrap()
        );
        assert_eq!(st.import_draft_state("k").as_deref(), Some("{\"new\":1}"));
        // After the list was created the draft stays gone, whoever writes late.
        st.create_import_playlist("L", &[track("a")], Some(("k", 10)))
            .unwrap();
        assert!(
            !st.save_import_draft("k", 10, "M3u", "L", 5, 5, "{}")
                .unwrap()
        );
        assert!(
            !st.save_import_draft("k", 4, "M3u", "L", 5, 5, "{}")
                .unwrap()
        );
        assert!(st.import_drafts().is_empty());
        // A later run of the same list works again.
        assert!(
            st.save_import_draft("k", 11, "M3u", "L", 5, 0, "{}")
                .unwrap()
        );
        // Discarding also refuses the run's late writes.
        assert!(st.delete_import_draft("k").unwrap());
        assert!(
            !st.save_import_draft("k", 11, "M3u", "L", 5, 2, "{}")
                .unwrap()
        );
    }

    #[test]
    fn old_drafts_are_pruned_when_the_database_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        {
            let st = Store::open(&path).unwrap();
            st.save_import_draft("k", 1, "M3u", "Gizli liste", 1, 0, "{}")
                .unwrap();
            let old = st.now() - IMPORT_DRAFT_MAX_AGE_SECS - 10;
            st.conn()
                .execute("UPDATE import_drafts SET updated_at = ?1", params![old])
                .unwrap();
        }
        let st = Store::open(&path).unwrap();
        assert!(
            st.import_drafts().is_empty(),
            "stale draft survived the open"
        );
    }
}
