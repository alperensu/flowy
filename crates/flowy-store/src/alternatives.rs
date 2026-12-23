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
//
// Rules the whole feature relies on:
//
// * Every import run and every batch of lists takes a number from `import_runs`, an
//   AUTOINCREMENT table: numbers only grow, across restarts and whatever the clock says.
// * A run first *claims* the row of its list (`claim_import_draft`), which writes its number
//   into `gen`. After that it may only *update* a row that still carries its number
//   (`save_import_draft`). An update never inserts, so a row that was deleted, consumed by
//   the finished playlist or claimed by a later run cannot be brought back or overwritten
//   by a late write.
// * Rows of one batch share `batch` and are ordered by `batch_pos`. Making room never
//   removes a row of the batch that is being written.

/// Created idempotently by `schema::migrate` (new tables change no existing data and
/// claim no `user_version`). The small columns come before the large state, so sums and
/// listings do not read it.
pub(crate) const IMPORT_DRAFTS_TABLE: &str = "CREATE TABLE IF NOT EXISTS import_drafts (
        draft_key TEXT PRIMARY KEY,
        kind TEXT NOT NULL,
        title TEXT NOT NULL,
        total INTEGER NOT NULL,
        done INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        gen INTEGER NOT NULL DEFAULT 0,
        batch INTEGER NOT NULL DEFAULT 0,
        batch_pos INTEGER NOT NULL DEFAULT 0,
        bytes INTEGER NOT NULL DEFAULT 0,
        state_json TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS import_runs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        playlist_uid TEXT
    );";

/// Drafts kept; room is made when another one is saved (a file with several lists saves one
/// draft per list).
pub const MAX_IMPORT_DRAFTS: usize = 60;
/// Sum of the saved states (bytes).
pub const MAX_IMPORT_DRAFT_BYTES: i64 = 96 * 1024 * 1024;
/// Drafts not touched for this long (seconds) are dropped on pruning: 30 days.
pub const IMPORT_DRAFT_MAX_AGE_SECS: i64 = 30 * 24 * 3600;
/// Rows kept in `import_runs`: only the latest runs can still repeat a creation.
const MAX_IMPORT_RUNS: i64 = 200;

/// Removes old drafts. Also run when the database is opened, so private list names and
/// results do not outlive the limit if the import page is never opened again.
pub(crate) fn prune_import_drafts_in(
    conn: &rusqlite::Connection,
    now: i64,
) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM import_drafts WHERE updated_at < ?1",
        params![now - IMPORT_DRAFT_MAX_AGE_SECS],
    )
}

/// Takes the next run number; old rows go, the sequence itself never does.
fn next_import_run(conn: &rusqlite::Connection) -> rusqlite::Result<i64> {
    conn.execute("INSERT INTO import_runs DEFAULT VALUES", [])?;
    let id = conn.last_insert_rowid();
    conn.execute(
        "DELETE FROM import_runs WHERE id <= ?1",
        params![id - MAX_IMPORT_RUNS],
    )?;
    Ok(id)
}

/// Brings the saved drafts under the limits by removing the oldest ones of OTHER imports
/// (untouched ones first). A draft without progress never pushes out one that has some.
/// `false`: there is not enough room (the caller rolls back).
fn make_room(
    tx: &rusqlite::Transaction,
    key: &str,
    batch: i64,
    has_progress: bool,
) -> rusqlite::Result<bool> {
    loop {
        let (rows, bytes): (i64, i64) = tx.query_row(
            "SELECT COUNT(*), COALESCE(SUM(bytes), 0) FROM import_drafts",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if rows <= MAX_IMPORT_DRAFTS as i64 && bytes <= MAX_IMPORT_DRAFT_BYTES {
            return Ok(true);
        }
        let n = tx.execute(
            "DELETE FROM import_drafts WHERE draft_key = (
                 SELECT draft_key FROM import_drafts
                 WHERE draft_key <> ?1 AND batch <> ?2 AND (?3 OR done = 0)
                 ORDER BY done > 0, updated_at, rowid LIMIT 1)",
            params![key, batch, has_progress],
        )?;
        if n == 0 {
            return Ok(false);
        }
    }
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
    /// Lists started together share this number; ordered by `batch_pos`.
    pub batch: i64,
    pub batch_pos: i64,
}

/// What is written for one list. `state_json` is opaque to the store.
#[derive(Debug, Clone, Copy)]
pub struct ImportDraftState<'a> {
    pub key: &'a str,
    pub kind: &'a str,
    pub title: &'a str,
    pub total: u32,
    pub done: u32,
    pub state_json: &'a str,
}

/// Outcome of a draft write that did not fail as such.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftSave {
    Saved,
    /// Not this run's row (any more): deleted, turned into a playlist, claimed by a later
    /// run, or it holds more progress. Nothing was written.
    Refused,
    /// No room under the limits. Nothing was written; the last stored state stays.
    Full,
}

impl Store {
    /// A new number for an import run or a batch of lists: larger than every earlier one,
    /// also after a restart (no clock involved).
    pub fn begin_import_run(&self) -> anyhow::Result<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id = next_import_run(&tx)?;
        tx.commit()?;
        Ok(id)
    }

    /// Puts a list that waits for its turn into `batch`. A draft that is already stored for
    /// the same list keeps its progress and only joins the batch.
    pub fn queue_import_draft(
        &self,
        batch: i64,
        pos: i64,
        d: ImportDraftState,
    ) -> anyhow::Result<DraftSave> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "INSERT INTO import_drafts (draft_key, kind, title, total, done, created_at,
                 updated_at, gen, batch, batch_pos, bytes, state_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, 0, ?7, ?8, ?9, ?10)
             ON CONFLICT(draft_key) DO UPDATE SET
                 batch = excluded.batch, batch_pos = excluded.batch_pos,
                 updated_at = excluded.updated_at",
            params![
                d.key,
                d.kind,
                d.title,
                d.total,
                d.done,
                now,
                batch,
                pos,
                d.state_json.len() as i64,
                d.state_json
            ],
        )?;
        debug_assert_eq!(n, 1);
        if !make_room(&tx, d.key, batch, d.done > 0)? {
            return Ok(DraftSave::Full);
        }
        tx.commit()?;
        Ok(DraftSave::Saved)
    }

    /// Moves a stored draft into `batch` (continuing an interrupted batch).
    pub fn attach_import_draft(&self, batch: i64, pos: i64, key: &str) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "UPDATE import_drafts SET batch = ?1, batch_pos = ?2, updated_at = ?3
             WHERE draft_key = ?4",
            params![batch, pos, self.now(), key],
        )?;
        Ok(n > 0)
    }

    /// A run takes over the draft of its list and writes its starting state. Refused when a
    /// later run holds the row or the stored state has more finished songs than `d` (the
    /// caller continues from the stored one instead).
    pub fn claim_import_draft(
        &self,
        run: i64,
        batch: i64,
        pos: i64,
        d: ImportDraftState,
    ) -> anyhow::Result<DraftSave> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "INSERT INTO import_drafts (draft_key, kind, title, total, done, created_at,
                 updated_at, gen, batch, batch_pos, bytes, state_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(draft_key) DO UPDATE SET
                 kind = excluded.kind, title = excluded.title, total = excluded.total,
                 done = excluded.done, updated_at = excluded.updated_at, gen = excluded.gen,
                 batch = excluded.batch, batch_pos = excluded.batch_pos,
                 bytes = excluded.bytes, state_json = excluded.state_json
             WHERE import_drafts.gen <= excluded.gen AND import_drafts.done <= excluded.done",
            params![
                d.key,
                d.kind,
                d.title,
                d.total,
                d.done,
                now,
                run,
                batch,
                pos,
                d.state_json.len() as i64,
                d.state_json
            ],
        )?;
        if n == 0 {
            return Ok(DraftSave::Refused);
        }
        if !make_room(&tx, d.key, batch, d.done > 0)? {
            return Ok(DraftSave::Full);
        }
        tx.commit()?;
        Ok(DraftSave::Saved)
    }

    /// Writes the progress of the run that claimed the draft. Never creates the row.
    pub fn save_import_draft(&self, run: i64, d: ImportDraftState) -> anyhow::Result<DraftSave> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "UPDATE import_drafts SET done = ?1, updated_at = ?2, bytes = ?3, state_json = ?4
             WHERE draft_key = ?5 AND gen = ?6",
            params![
                d.done,
                now,
                d.state_json.len() as i64,
                d.state_json,
                d.key,
                run
            ],
        )?;
        if n == 0 {
            return Ok(DraftSave::Refused);
        }
        let batch: i64 = tx.query_row(
            "SELECT batch FROM import_drafts WHERE draft_key = ?1",
            params![d.key],
            |r| r.get(0),
        )?;
        if !make_room(&tx, d.key, batch, d.done > 0)? {
            return Ok(DraftSave::Full);
        }
        tx.commit()?;
        Ok(DraftSave::Saved)
    }

    /// Saved imports (state not loaded): the batch worked on last comes first, the lists of
    /// a batch in their own order.
    pub fn import_drafts(&self) -> Vec<ImportDraftInfo> {
        let conn = self.conn();
        let Ok(mut stmt) = conn.prepare(
            "SELECT draft_key, kind, title, total, done, updated_at, batch, batch_pos
             FROM import_drafts d
             ORDER BY (SELECT MAX(updated_at) FROM import_drafts g WHERE g.batch = d.batch) DESC,
                      batch DESC, batch_pos, rowid",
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
                batch: r.get(6)?,
                batch_pos: r.get(7)?,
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

    /// Deletes a draft. Whoever wrote it cannot bring it back (see the rules above).
    pub fn delete_import_draft(&self, key: &str) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "DELETE FROM import_drafts WHERE draft_key = ?1",
            params![key],
        )?;
        Ok(n > 0)
    }

    /// Deletes the lists of a batch that no song was matched for (the batch was cancelled).
    pub fn delete_untouched_import_drafts(&self, batch: i64) -> anyhow::Result<usize> {
        Ok(self.conn().execute(
            "DELETE FROM import_drafts WHERE batch = ?1 AND done = 0",
            params![batch],
        )?)
    }

    /// Deletes a draft unless songs were matched for it.
    pub fn delete_untouched_import_draft(&self, key: &str) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "DELETE FROM import_drafts WHERE draft_key = ?1 AND done = 0",
            params![key],
        )?;
        Ok(n > 0)
    }

    /// Drops drafts older than [`IMPORT_DRAFT_MAX_AGE_SECS`]; returns how many.
    pub fn prune_import_drafts(&self) -> anyhow::Result<usize> {
        Ok(prune_import_drafts_in(&self.conn(), self.now())?)
    }

    /// Creates the playlist, adds its songs and removes the import's draft in ONE
    /// transaction: after a crash either the list exists and the draft is gone, or neither
    /// happened. `draft` is the draft key with the number of the run that made the list; a
    /// second call for the same run (a double click, a retry after a lost answer) returns
    /// the playlist made by the first, as long as that playlist still exists.
    pub fn create_import_playlist(
        &self,
        name: &str,
        tracks: &[flowy_plugin_api::Track],
        draft: Option<(&str, i64)>,
    ) -> anyhow::Result<i64> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some((_, run)) = draft {
            // By public id: a plain row id can belong to another list after a deletion.
            let made: Option<i64> = tx
                .query_row(
                    "SELECT p.id FROM import_runs r JOIN playlists p ON p.public_id = r.playlist_uid
                     WHERE r.id = ?1",
                    params![run],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = made {
                return Ok(id);
            }
        }
        let id = crate::library::create_playlist_in(&tx, name, None, now)?;
        crate::library::add_to_playlist_in(&tx, id, tracks, now)?;
        if let Some((key, run)) = draft {
            tx.execute(
                "DELETE FROM import_drafts WHERE draft_key = ?1 AND gen <= ?2",
                params![key, run],
            )?;
            tx.execute(
                "INSERT INTO import_runs (id, playlist_uid)
                 SELECT ?1, public_id FROM playlists WHERE id = ?2
                 ON CONFLICT(id) DO UPDATE SET playlist_uid = excluded.playlist_uid",
                params![run, id],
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

    fn state<'a>(key: &'a str, total: u32, done: u32, json: &'a str) -> ImportDraftState<'a> {
        ImportDraftState {
            key,
            kind: "M3u",
            title: "Liste",
            total,
            done,
            state_json: json,
        }
    }

    fn keys(st: &Store) -> Vec<String> {
        st.import_drafts().into_iter().map(|d| d.key).collect()
    }

    #[test]
    fn a_run_claims_updates_and_deletes_its_draft() {
        let st = Store::open_in_memory().unwrap();
        assert!(st.import_drafts().is_empty());
        let run = st.begin_import_run().unwrap();
        let claim = st.claim_import_draft(run, run, 0, state("k", 10, 2, "{\"a\":1}"));
        assert_eq!(claim.unwrap(), DraftSave::Saved);
        let save = st.save_import_draft(run, state("k", 10, 7, "{\"a\":2}"));
        assert_eq!(save.unwrap(), DraftSave::Saved);
        let d = st.import_drafts();
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].total, d[0].done, d[0].batch), (10, 7, run));
        assert_eq!(st.import_draft_state("k").as_deref(), Some("{\"a\":2}"));
        assert_eq!(st.import_draft_state("none"), None);
        assert_eq!(st.prune_import_drafts().unwrap(), 0);
        assert!(st.delete_import_draft("k").unwrap());
        assert!(!st.delete_import_draft("k").unwrap());
    }

    #[test]
    fn run_numbers_only_grow_across_restarts_and_clock_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        let mut last = 0;
        for _ in 0..3 {
            let st = Store::open(&path).unwrap();
            for _ in 0..(MAX_IMPORT_RUNS + 5) {
                let id = st.begin_import_run().unwrap();
                assert!(id > last);
                last = id;
            }
            // The table that remembers finished runs stays small (G3).
            let rows: i64 = st
                .conn()
                .query_row("SELECT COUNT(*) FROM import_runs", [], |r| r.get(0))
                .unwrap();
            assert!(rows <= MAX_IMPORT_RUNS, "{rows}");
            // Even an emptied table does not restart the numbers.
            st.conn().execute("DELETE FROM import_runs", []).unwrap();
        }
    }

    #[test]
    fn creating_the_list_removes_the_draft_atomically() {
        let st = Store::open_in_memory().unwrap();
        st.claim_import_draft(5, 5, 0, state("k", 2, 2, "{}"))
            .unwrap();
        let id = st
            .create_import_playlist("Liste", &[track("a"), track("b")], Some(("k", 5)))
            .unwrap();
        assert!(st.import_drafts().is_empty());
        assert_eq!(st.playlist_tracks(id).unwrap().len(), 2);
        // An unrelated creation without a draft leaves other drafts alone.
        st.claim_import_draft(6, 6, 0, state("other", 1, 1, "{}"))
            .unwrap();
        st.create_import_playlist("Başka", &[track("c")], None)
            .unwrap();
        assert_eq!(keys(&st), ["other"]);
    }

    #[test]
    fn one_run_makes_one_playlist_and_a_new_run_makes_another() {
        let st = Store::open_in_memory().unwrap();
        let run = st.begin_import_run().unwrap();
        let make = |run| {
            st.create_import_playlist("Liste", &[track("a")], Some(("k", run)))
                .unwrap()
        };
        let a = make(run);
        // Double click / retry after a lost answer: same run.
        assert_eq!(make(run), a);
        assert_eq!(st.playlists().unwrap().len(), 1);
        // The same file imported again on purpose is a new run: a new list.
        let again = st.begin_import_run().unwrap();
        let b = make(again);
        assert_ne!(a, b);
        assert_eq!(st.playlists().unwrap().len(), 2);
    }

    #[test]
    fn the_returned_playlist_always_exists() {
        let st = Store::open_in_memory().unwrap();
        let run = st.begin_import_run().unwrap();
        let a = st
            .create_import_playlist("Liste", &[track("a")], Some(("k", run)))
            .unwrap();
        st.delete_playlist(a).unwrap();
        // Another list may even get the freed row id; it is not the import's list.
        let other = st.create_playlist("Başka", None).unwrap();
        let b = st
            .create_import_playlist("Liste", &[track("a")], Some(("k", run)))
            .unwrap();
        assert_ne!(b, other);
        assert_eq!(st.playlist_tracks(b).unwrap().len(), 1);
    }

    #[test]
    fn late_writes_cannot_override_or_resurrect() {
        let st = Store::open_in_memory().unwrap();
        let old = st.begin_import_run().unwrap();
        st.claim_import_draft(old, old, 0, state("k", 5, 1, "{\"old\":1}"))
            .unwrap();
        let new = st.begin_import_run().unwrap();
        st.claim_import_draft(new, new, 0, state("k", 5, 3, "{\"new\":1}"))
            .unwrap();
        // The cancelled run writes late: refused, by update and by claim.
        let late = state("k", 5, 4, "{\"old\":2}");
        assert_eq!(st.save_import_draft(old, late).unwrap(), DraftSave::Refused);
        assert_eq!(
            st.claim_import_draft(old, old, 0, late).unwrap(),
            DraftSave::Refused
        );
        assert_eq!(st.import_draft_state("k").as_deref(), Some("{\"new\":1}"));
        // The user deletes the draft: the run that owns it cannot bring it back.
        assert!(st.delete_import_draft("k").unwrap());
        assert_eq!(st.save_import_draft(new, late).unwrap(), DraftSave::Refused);
        assert!(st.import_drafts().is_empty());
        // Neither after the list was created.
        let run = st.begin_import_run().unwrap();
        st.claim_import_draft(run, run, 0, state("k", 5, 5, "{}"))
            .unwrap();
        st.create_import_playlist("L", &[track("a")], Some(("k", run)))
            .unwrap();
        assert_eq!(st.save_import_draft(run, late).unwrap(), DraftSave::Refused);
        assert!(st.import_drafts().is_empty());
    }

    #[test]
    fn a_state_with_less_progress_never_replaces_a_stored_one() {
        let st = Store::open_in_memory().unwrap();
        st.claim_import_draft(1, 1, 0, state("k", 500, 400, "{\"work\":1}"))
            .unwrap();
        // Queued in a new batch: joins it, keeps the 400 songs.
        assert_eq!(
            st.queue_import_draft(2, 3, state("k", 500, 0, "{}"))
                .unwrap(),
            DraftSave::Saved
        );
        let d = &st.import_drafts()[0];
        assert_eq!((d.done, d.batch, d.batch_pos), (400, 2, 3));
        assert_eq!(st.import_draft_state("k").as_deref(), Some("{\"work\":1}"));
        // Claimed with a fresh state: refused.
        assert_eq!(
            st.claim_import_draft(3, 2, 3, state("k", 500, 0, "{}"))
                .unwrap(),
            DraftSave::Refused
        );
        assert_eq!(st.import_drafts()[0].done, 400);
    }

    #[test]
    fn making_room_never_touches_the_running_batch_or_the_written_row() {
        let st = Store::open_in_memory().unwrap();
        // Older drafts of another import: one untouched, one with progress.
        st.queue_import_draft(1, 0, state("old-empty", 9, 0, "{}"))
            .unwrap();
        st.claim_import_draft(1, 1, 1, state("old-work", 9, 5, "{}"))
            .unwrap();
        // 10 lists of 11 MiB: they do not fit together.
        let big = "x".repeat(11 * 1024 * 1024);
        let mut saved = 0;
        for i in 0..10 {
            let key = format!("b{i}");
            match st
                .queue_import_draft(2, i, state(&key, 9, 0, &big))
                .unwrap()
            {
                DraftSave::Saved => saved += 1,
                other => assert_eq!(other, DraftSave::Full),
            }
            assert_eq!(st.import_draft_state(&key).is_some(), i < saved);
        }
        assert_eq!(saved, 8);
        // Every list reported as saved is there, in order. A refused write removes nothing.
        let all = [
            "b0",
            "b1",
            "b2",
            "b3",
            "b4",
            "b5",
            "b6",
            "b7",
            "old-empty",
            "old-work",
        ];
        assert_eq!(keys(&st), all);
        // The running list grows: its own batch stays, the write is refused visibly and the
        // last good state is kept.
        st.claim_import_draft(3, 2, 0, state("b0", 9, 0, &big))
            .unwrap();
        let grown = "x".repeat(20 * 1024 * 1024);
        assert_eq!(
            st.save_import_draft(3, state("b0", 9, 4, &grown)).unwrap(),
            DraftSave::Full
        );
        assert_eq!(keys(&st), all);
        assert_eq!(st.import_draft_state("b0").unwrap().len(), big.len());
        // Another import that has progress takes the room of older drafts, untouched first.
        let half = "x".repeat(3 * 1024 * 1024);
        st.claim_import_draft(4, 4, 0, state("next", 9, 1, &half))
            .unwrap();
        assert!(st.import_draft_state("next").is_some());
    }

    #[test]
    fn the_row_limit_keeps_the_row_just_written_when_all_have_the_same_time() {
        let st = Store::open_in_memory().unwrap();
        st.claim_import_draft(1, 1, 0, state("first", 1, 1, "{}"))
            .unwrap();
        for i in 0..(MAX_IMPORT_DRAFTS as i64 - 1) {
            st.claim_import_draft(i + 2, i + 2, 0, state(&format!("n{i}"), 1, 1, "{}"))
                .unwrap();
        }
        st.conn()
            .execute("UPDATE import_drafts SET updated_at = updated_at + 100", [])
            .unwrap();
        st.claim_import_draft(100, 100, 0, state("last", 1, 1, "{}"))
            .unwrap();
        // "last" is the oldest by the clock (it went back), yet it is the one just written.
        assert!(keys(&st).contains(&"last".to_owned()));
        assert_eq!(st.import_drafts().len(), MAX_IMPORT_DRAFTS);
        assert_eq!(
            st.save_import_draft(100, state("last", 1, 1, "{\"b\":1}"))
                .unwrap(),
            DraftSave::Saved
        );
        assert_eq!(st.import_draft_state("last").as_deref(), Some("{\"b\":1}"));
    }

    #[test]
    fn cancelling_a_batch_drops_only_its_untouched_lists() {
        let st = Store::open_in_memory().unwrap();
        for i in 0..5 {
            st.queue_import_draft(7, i, state(&format!("k{i}"), 9, 0, "{}"))
                .unwrap();
        }
        st.queue_import_draft(6, 0, state("other", 9, 0, "{}"))
            .unwrap();
        st.claim_import_draft(8, 7, 0, state("k0", 9, 3, "{}"))
            .unwrap();
        assert_eq!(st.delete_untouched_import_drafts(7).unwrap(), 4);
        let mut left = keys(&st);
        left.sort();
        assert_eq!(left, ["k0", "other"]);
        assert!(st.attach_import_draft(9, 0, "k0").unwrap());
        assert!(!st.attach_import_draft(9, 0, "gone").unwrap());
    }

    #[test]
    fn old_drafts_are_pruned_when_the_database_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        {
            let st = Store::open(&path).unwrap();
            st.claim_import_draft(1, 1, 0, state("k", 1, 0, "{}"))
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
