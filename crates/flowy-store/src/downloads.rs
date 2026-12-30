//! Explicit downloads (offline tracks) and downloaded collections.
//!
//! The track metadata (title, artists, duration, thumbnails) is kept as JSON so the
//! "İndirilenler" list works offline. Every state change is one statement (atomic).

use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, params};

use crate::Store;
use crate::auto_download::ALL_LIKED;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadState {
    Queued,
    Downloading,
    Paused,
    Done,
    Failed,
}

impl DownloadState {
    pub fn as_str(self) -> &'static str {
        match self {
            DownloadState::Queued => "queued",
            DownloadState::Downloading => "downloading",
            DownloadState::Paused => "paused",
            DownloadState::Done => "done",
            DownloadState::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<DownloadState> {
        Some(match s {
            "queued" => DownloadState::Queued,
            "downloading" => DownloadState::Downloading,
            "paused" => DownloadState::Paused,
            "done" => DownloadState::Done,
            "failed" => DownloadState::Failed,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CollectionKind {
    Playlist,
    Automatic,
    Album,
    Liked,
}

impl CollectionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CollectionKind::Playlist => "playlist",
            CollectionKind::Automatic => "automatic",
            CollectionKind::Album => "album",
            CollectionKind::Liked => "liked",
        }
    }

    pub fn parse(s: &str) -> Option<CollectionKind> {
        Some(match s {
            "playlist" => CollectionKind::Playlist,
            "automatic" => CollectionKind::Automatic,
            "album" => CollectionKind::Album,
            "liked" => CollectionKind::Liked,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DownloadRow {
    pub track: Track,
    pub state: DownloadState,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
    /// User-visible (Turkish) reason of the last failure.
    pub error: Option<String>,
    /// Cache file of a finished download.
    pub stem: Option<String>,
    pub added_at: i64,
    pub automatic: bool,
    /// Queued by a downloaded list that follows its list (not by the user's click). An
    /// ordinary download all the same: outside the automatic quota and never evicted.
    pub followed: bool,
}

/// A download a worker took: the track and the run that owns the row from now on.
#[derive(Debug, Clone, PartialEq)]
pub struct Claimed {
    pub track: Track,
    pub run: i64,
    pub automatic: bool,
    pub followed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DownloadCollection {
    pub kind: CollectionKind,
    pub id: String,
    pub title: String,
    pub track_count: u32,
    pub done_count: u32,
}

pub(crate) fn dl_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Option<DownloadRow>> {
    let json: String = r.get(0)?;
    let state: String = r.get(1)?;
    let (Ok(track), Some(state)) = (
        serde_json::from_str::<Track>(&json),
        DownloadState::parse(&state),
    ) else {
        return Ok(None);
    };
    Ok(Some(DownloadRow {
        track,
        state,
        bytes_done: r.get::<_, i64>(2)?.max(0) as u64,
        bytes_total: r.get::<_, Option<i64>>(3)?.map(|v| v.max(0) as u64),
        error: r.get(4)?,
        stem: r.get(5)?,
        added_at: r.get(6)?,
        automatic: r.get(7)?,
        followed: r.get(8)?,
    }))
}

pub(crate) const DL_COLS: &str =
    "json, state, bytes_done, bytes_total, error, stem, added_at, automatic, followed";
/// Number of columns in [`DL_COLS`] (a query reading more columns starts after them).
pub(crate) const DL_COL_COUNT: usize = 9;

/// Collection id of a local playlist (`local:<playlist id>`), as the download button uses it.
pub const LOCAL_COLLECTION_PREFIX: &str = "local:";

/// `bytes` as a database integer (a count above `i64::MAX` is clamped, never wrapped).
fn db_bytes(bytes: u64) -> i64 {
    bytes.min(i64::MAX as u64) as i64
}

/// Songs a collection that keeps itself up to date has gained since it was recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionSync {
    pub kind: CollectionKind,
    pub id: String,
    pub title: String,
    /// Not yet a member of the collection, in list order.
    pub tracks: Vec<Track>,
}

/// The local playlist a collection id (`local:<n>`) names.
fn local_playlist_id(kind: CollectionKind, id: &str) -> Option<i64> {
    if kind != CollectionKind::Playlist {
        return None;
    }
    id.strip_prefix(LOCAL_COLLECTION_PREFIX)?.parse().ok()
}

/// The next free queue position (`MAX(seq) + 1`).
fn next_download_seq(conn: &rusqlite::Connection) -> anyhow::Result<i64> {
    Ok(
        conn.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM downloads", [], |r| {
            r.get(0)
        })?,
    )
}

/// Queues `t` at queue position `seq` (an existing failed/paused row is re-queued by the
/// user's own request only: a followed list never resumes what the user paused, nor retries
/// what failed for him). An automatic row becomes an ordinary one; `followed` marks a row queued by a followed list (a
/// row the user queued himself stays his).
fn enqueue_on(
    conn: &rusqlite::Connection,
    t: &Track,
    now: i64,
    seq: i64,
    followed: bool,
) -> anyhow::Result<bool> {
    let json = serde_json::to_string(t)?;
    let n = conn.execute(
        "INSERT INTO downloads (provider, track_id, json, state, added_at, seq, followed)
         VALUES (?1, ?2, ?3, 'queued', ?4, ?5, ?6)
         ON CONFLICT(provider, track_id) DO UPDATE SET
             followed = CASE WHEN downloads.automatic = 1 THEN excluded.followed
                             ELSE downloads.followed AND excluded.followed END,
             automatic = 0,
             state = CASE WHEN excluded.followed = 0 AND downloads.state IN ('failed', 'paused')
                          THEN 'queued' ELSE downloads.state END,
             error = CASE WHEN excluded.followed = 0 AND downloads.state IN ('failed', 'paused')
                          THEN NULL ELSE downloads.error END,
             json = excluded.json
         WHERE downloads.automatic = 1
            OR (excluded.followed = 0 AND downloads.state IN ('failed', 'paused'))
            OR (downloads.followed = 1 AND excluded.followed = 0)",
        params![t.provider, t.id, json, now, seq, followed],
    )?;
    Ok(n > 0)
}

/// An explicit download (the user's click) forgets that the user once removed the song.
fn forget_removed(conn: &rusqlite::Connection, t: &Track) -> anyhow::Result<()> {
    conn.execute(
        "DELETE FROM download_removed WHERE provider = ?1 AND track_id = ?2",
        params![t.provider, t.id],
    )?;
    Ok(())
}

/// Deletes one download row (any kind) inside `tx` and unpins its cache entry. `by_user`: the
/// user removed it on purpose, so no automatic source queues it again.
fn remove_row(
    tx: &rusqlite::Transaction,
    provider: &str,
    track_id: &str,
    now: i64,
    by_user: bool,
) -> anyhow::Result<Option<DownloadRow>> {
    let row = tx
        .query_row(
            &format!("SELECT {DL_COLS} FROM downloads WHERE provider = ?1 AND track_id = ?2"),
            params![provider, track_id],
            dl_row,
        )
        .optional()?
        .flatten();
    tx.execute(
        "DELETE FROM downloads WHERE provider = ?1 AND track_id = ?2",
        params![provider, track_id],
    )?;
    tx.execute(
        "UPDATE audio_cache SET pinned = 0 WHERE provider = ?1 AND track_id = ?2",
        params![provider, track_id],
    )?;
    if by_user {
        tx.execute(
            "INSERT INTO download_removed (provider, track_id, removed_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(provider, track_id) DO UPDATE SET removed_at = excluded.removed_at",
            params![provider, track_id, now],
        )?;
    }
    Ok(row)
}

/// Keeps only the newest [`Store::MAX_REMOVED_MARKS`] "removed on purpose" marks: the table
/// cannot grow without bound; a song whose mark aged out may come back from an automatic
/// source like any other.
fn cap_removed(tx: &rusqlite::Transaction) -> anyhow::Result<()> {
    tx.execute(
        "DELETE FROM download_removed WHERE (provider, track_id) IN (
             SELECT provider, track_id FROM download_removed
             ORDER BY removed_at DESC, provider, track_id LIMIT -1 OFFSET ?1)",
        params![Store::MAX_REMOVED_MARKS as i64],
    )?;
    Ok(())
}

/// Most songs of the liked collection that wait for their download at a time.
pub const LIKED_PORTION: i64 = 50;

/// Set by "pause all" ([`Store::download_pause_all`]).
const ALL_PAUSED_KEY: &str = "downloads.all_paused";

/// Whether "pause all" still holds: something it paused waits (or is just stopping). Until then
/// nothing is queued by itself. The mark goes when nothing is left to resume (else there would be
/// no button to end it with).
pub(crate) fn all_paused_in(conn: &rusqlite::Connection) -> anyhow::Result<bool> {
    let marked: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE key = ?1)",
        [ALL_PAUSED_KEY],
        |r| r.get(0),
    )?;
    if !marked {
        return Ok(false);
    }
    let waits: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM downloads
                       WHERE state IN ('paused', 'downloading'))",
        [],
        |r| r.get(0),
    )?;
    if !waits {
        conn.execute("DELETE FROM settings WHERE key = ?1", [ALL_PAUSED_KEY])?;
    }
    Ok(waits)
}

impl Store {
    /// Most tracks one downloaded collection may hold; a bigger list is refused as a whole.
    pub const MAX_COLLECTION_TRACKS: usize = 5_000;
    /// Most "removed on purpose" marks kept (the newest ones).
    pub const MAX_REMOVED_MARKS: usize = 20_000;

    /// Queues a download. A finished or running one is left alone (returns false); a failed
    /// or paused one is queued again.
    pub fn download_enqueue(&self, t: &Track) -> anyhow::Result<bool> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        forget_removed(&tx, t)?;
        let seq = next_download_seq(&tx)?;
        let queued = enqueue_on(&tx, t, now, seq, false)?;
        tx.commit()?;
        Ok(queued)
    }

    /// Whether the user removed this song from the downloads on purpose (no automatic source
    /// may queue it again).
    pub fn download_removed_by_user(&self, provider: &str, track_id: &str) -> bool {
        self.conn()
            .query_row(
                "SELECT 1 FROM download_removed WHERE provider = ?1 AND track_id = ?2",
                params![provider, track_id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    pub fn download_get(&self, provider: &str, track_id: &str) -> Option<DownloadRow> {
        self.conn()
            .query_row(
                &format!("SELECT {DL_COLS} FROM downloads WHERE provider = ?1 AND track_id = ?2"),
                params![provider, track_id],
                dl_row,
            )
            .optional()
            .ok()??
    }

    /// Takes the oldest queued download and marks it `downloading` (one statement, so two
    /// workers never take the same one).
    pub fn download_claim_next(&self) -> Option<Track> {
        self.download_claim_network(true)
    }

    pub fn download_claim_network(&self, allow_auto: bool) -> Option<Track> {
        self.download_claim(allow_auto, true).map(|c| c.track)
    }

    /// Takes the next queued download the caller may run: the user's own first, then the
    /// songs followed lists queued (`allow_followed`), then automatic ones (`allow_auto`).
    /// The row's run is bumped: from now on only this claim may report on it.
    pub fn download_claim(&self, allow_auto: bool, allow_followed: bool) -> Option<Claimed> {
        let claim = || -> anyhow::Result<Option<(String, i64, bool, bool)>> {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            let any: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM downloads WHERE state = 'queued'
                       AND CASE WHEN automatic = 1 THEN ?1
                                WHEN followed = 1 THEN ?2 ELSE 1 END
                     LIMIT 1",
                    params![allow_auto, allow_followed],
                    |r| r.get(0),
                )
                .optional()?;
            if any.is_none() {
                return Ok(None); // nothing it may take: no write at all
            }
            // A run number never handed out before (a removed and re-queued row starts over
            // at 0, so the row's own counter would repeat).
            tx.execute("INSERT INTO download_runs DEFAULT VALUES", [])?;
            let run = tx.last_insert_rowid();
            tx.execute("DELETE FROM download_runs WHERE id < ?1", [run])?;
            let row = tx
                .query_row(
                    "UPDATE downloads SET state = 'downloading', error = NULL, run = ?3
                     WHERE rowid = (SELECT rowid FROM downloads WHERE state = 'queued'
                                      AND CASE WHEN automatic = 1 THEN ?1
                                               WHEN followed = 1 THEN ?2 ELSE 1 END
                                    ORDER BY automatic, followed, seq LIMIT 1)
                     RETURNING json, run, automatic, followed",
                    params![allow_auto, allow_followed, run],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            tx.commit()?;
            Ok(row)
        };
        let (json, run, automatic, followed) = claim().ok()??;
        Some(Claimed {
            track: serde_json::from_str(&json).ok()?,
            run,
            automatic,
            followed,
        })
    }

    /// The run that owns the row now (`None`: the row is gone).
    pub fn download_run(&self, provider: &str, track_id: &str) -> Option<i64> {
        self.conn()
            .query_row(
                "SELECT run FROM downloads WHERE provider = ?1 AND track_id = ?2",
                params![provider, track_id],
                |r| r.get(0),
            )
            .optional()
            .ok()?
    }

    /// Like [`Self::download_set_state`], for the row a worker claimed: nothing changes when
    /// the row was removed or claimed again since (`run` is not the row's run any more).
    pub fn download_set_state_run(
        &self,
        provider: &str,
        track_id: &str,
        run: i64,
        state: DownloadState,
        error: Option<&str>,
    ) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "UPDATE downloads SET state = ?4, error = ?5
             WHERE provider = ?1 AND track_id = ?2 AND run = ?3 AND state = 'downloading'",
            params![provider, track_id, run, state.as_str(), error],
        )?;
        Ok(n > 0)
    }

    /// Sets the state (and the failure text for `Failed`). False if the row is gone.
    pub fn download_set_state(
        &self,
        provider: &str,
        track_id: &str,
        state: DownloadState,
        error: Option<&str>,
    ) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "UPDATE downloads SET state = ?3, error = ?4 WHERE provider = ?1 AND track_id = ?2",
            params![provider, track_id, state.as_str(), error],
        )?;
        Ok(n > 0)
    }

    /// Moves all `from` rows to `to` (e.g. all paused -> queued), automatic ones too; returns the
    /// affected tracks.
    pub fn download_move_all(
        &self,
        from: DownloadState,
        to: DownloadState,
    ) -> anyhow::Result<Vec<Track>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "UPDATE downloads SET state = ?2, error = NULL WHERE state = ?1
             RETURNING json",
        )?;
        let rows = st
            .query_map(params![from.as_str(), to.as_str()], |r| {
                r.get::<_, String>(0)
            })?
            .flatten()
            .filter_map(|j| serde_json::from_str(&j).ok())
            .collect();
        Ok(rows)
    }

    /// "Pause all": every waiting download is paused, automatic ones too, and neither lists that
    /// follow themselves nor the automatic sources queue anything more until they are resumed
    /// ([`Self::download_resume_lists`]). Returns the paused tracks; the running ones are stopped
    /// by the caller.
    pub fn download_pause_all(&self) -> anyhow::Result<Vec<Track>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let paused: Vec<String> = tx
            .prepare(
                "UPDATE downloads SET state = 'paused', error = NULL
                 WHERE state = 'queued' RETURNING json",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, 'true')",
            [ALL_PAUSED_KEY],
        )?;
        all_paused_in(&tx)?; // nothing was there to pause: no mark
        tx.commit()?;
        Ok(paused
            .iter()
            .filter_map(|j| serde_json::from_str(j).ok())
            .collect())
    }

    /// The end of "pause all" for what is queued by itself.
    pub fn download_resume_lists(&self) -> anyhow::Result<()> {
        self.conn()
            .execute("DELETE FROM settings WHERE key = ?1", [ALL_PAUSED_KEY])?;
        Ok(())
    }

    pub fn download_progress(
        &self,
        provider: &str,
        track_id: &str,
        done: u64,
        total: Option<u64>,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE downloads SET bytes_done = ?3, bytes_total = ?4
             WHERE provider = ?1 AND track_id = ?2",
            params![provider, track_id, db_bytes(done), total.map(db_bytes)],
        )?;
        Ok(())
    }

    /// Progress of the worker that owns run `run` (a stale worker writes nothing).
    pub fn download_progress_run(
        &self,
        provider: &str,
        track_id: &str,
        run: i64,
        done: u64,
        total: Option<u64>,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE downloads SET bytes_done = ?4, bytes_total = ?5
             WHERE provider = ?1 AND track_id = ?2 AND run = ?3 AND state = 'downloading'",
            params![provider, track_id, run, db_bytes(done), total.map(db_bytes)],
        )?;
        Ok(())
    }

    /// Finishes a download: row `done` and its cache entry pinned, in one transaction.
    pub fn download_finish(
        &self,
        provider: &str,
        track_id: &str,
        stem: &str,
        bytes: u64,
    ) -> anyhow::Result<bool> {
        self.finish_row(provider, track_id, None, stem, bytes)
    }

    /// Finishes the download a worker claimed as run `run` (false: removed or claimed again).
    pub fn download_finish_run(
        &self,
        provider: &str,
        track_id: &str,
        run: i64,
        stem: &str,
        bytes: u64,
    ) -> anyhow::Result<bool> {
        self.finish_row(provider, track_id, Some(run), stem, bytes)
    }

    fn finish_row(
        &self,
        provider: &str,
        track_id: &str,
        run: Option<i64>,
        stem: &str,
        bytes: u64,
    ) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let n = tx.execute(
            "UPDATE downloads SET state = 'done', error = NULL, stem = ?3, bytes_done = ?4,
                 bytes_total = ?4
             WHERE provider = ?1 AND track_id = ?2 AND (?5 IS NULL OR run = ?5)",
            params![provider, track_id, stem, db_bytes(bytes), run],
        )?;
        if n > 0 {
            let pinned = tx.execute(
                "UPDATE audio_cache SET pinned = 1 WHERE stem = ?1",
                params![stem],
            )?;
            if pinned == 0 {
                // No index row to pin: rolls back, the download keeps its previous file.
                anyhow::bail!("cache row of {stem} is missing");
            }
        }
        tx.commit()?;
        Ok(n > 0)
    }

    /// The user removes a download: the row goes, its cache entry is unpinned and the song
    /// is marked so that no automatic source queues it again. Returns the removed row.
    pub fn download_remove(
        &self,
        provider: &str,
        track_id: &str,
    ) -> anyhow::Result<Option<DownloadRow>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row = remove_row(&tx, provider, track_id, now, true)?;
        cap_removed(&tx)?;
        tx.commit()?;
        Ok(row)
    }

    /// Removes several downloads in one transaction. `by_user`: the user removed these very
    /// songs (each is marked as in [`Self::download_remove`]); the songs of a removed
    /// collection are not marked, since the user did not remove them one by one.
    pub fn downloads_remove(
        &self,
        tracks: &[Track],
        by_user: bool,
    ) -> anyhow::Result<Vec<DownloadRow>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut rows = Vec::new();
        for t in tracks {
            rows.extend(remove_row(&tx, &t.provider, &t.id, now, by_user)?);
        }
        if by_user {
            cap_removed(&tx)?;
        }
        tx.commit()?;
        Ok(rows)
    }

    /// Every download, newest first.
    pub fn downloads_list(&self) -> anyhow::Result<Vec<DownloadRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {DL_COLS} FROM downloads ORDER BY seq DESC"
        ))?;
        let rows = st.query_map([], dl_row)?.flatten().flatten().collect();
        Ok(rows)
    }

    /// The "İndirilenler" collection: finished downloads, newest first.
    pub fn downloaded_tracks(&self) -> anyhow::Result<Vec<Track>> {
        Ok(self
            .downloads_list()?
            .into_iter()
            .filter(|d| d.state == DownloadState::Done)
            .map(|d| d.track)
            .collect())
    }

    /// Restart: downloads that were running are queued again, or paused if the app ended while
    /// "pause all" was stopping them.
    pub fn downloads_requeue_running(&self) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE downloads SET state = CASE
                 WHEN EXISTS(SELECT 1 FROM settings WHERE key = ?1) THEN 'paused' ELSE 'queued' END
             WHERE state = 'downloading'",
            [ALL_PAUSED_KEY],
        )?;
        Ok(())
    }

    /// Records a downloaded collection (replacing its track list) and queues its tracks.
    pub fn download_collection_add(
        &self,
        kind: CollectionKind,
        id: &str,
        title: &str,
        tracks: &[Track],
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            tracks.len() <= Self::MAX_COLLECTION_TRACKS,
            "koleksiyon çok büyük"
        );
        let now = self.now();
        {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            // A downloaded collection keeps itself up to date: songs added later are downloaded
            // too (a local playlist's flag is its own `auto_download`).
            tx.execute(
                "INSERT INTO download_collections (kind, id, title, added_at, auto_download)
                 VALUES (?1, ?2, ?3, ?4, 1)
                 ON CONFLICT(kind, id) DO UPDATE SET title = excluded.title, auto_download = 1",
                params![kind.as_str(), id, title, now],
            )?;
            if let Some(n) = local_playlist_id(kind, id) {
                tx.execute(
                    "UPDATE playlists SET auto_download = 1 WHERE id = ?1",
                    params![n],
                )?;
            }
            tx.execute(
                "DELETE FROM download_collection_tracks WHERE kind = ?1 AND id = ?2",
                params![kind.as_str(), id],
            )?;
            for (i, t) in tracks.iter().enumerate() {
                tx.execute(
                    "INSERT INTO download_collection_tracks
                         (kind, id, position, provider, track_id)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![kind.as_str(), id, i as i64, t.provider, t.id],
                )?;
            }
            // Same transaction, one `MAX(seq)`: a large collection is queued atomically and
            // without one autocommit per track.
            let first = next_download_seq(&tx)?;
            for (seq, t) in (first..).zip(tracks) {
                // The user asked for the whole list: songs he once removed come back too.
                forget_removed(&tx, t)?;
                enqueue_on(&tx, t, now, seq, false)?;
            }
            tx.commit()?;
        }
        Ok(())
    }

    /// Removes a collection record; returns its tracks that belong to no other downloaded
    /// collection (the caller may remove their downloads). One query finds them, whatever the
    /// size of the collection.
    pub fn download_collection_remove(
        &self,
        kind: CollectionKind,
        id: &str,
    ) -> anyhow::Result<Vec<(String, String)>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let orphans: Vec<(String, String)> = {
            let mut st = tx.prepare(
                "SELECT m.provider, m.track_id FROM download_collection_tracks m
                 WHERE m.kind = ?1 AND m.id = ?2
                   AND NOT EXISTS (SELECT 1 FROM download_collection_tracks o
                                   WHERE o.provider = m.provider AND o.track_id = m.track_id
                                     AND NOT (o.kind = m.kind AND o.id = m.id))
                 GROUP BY m.provider, m.track_id ORDER BY MIN(m.position)",
            )?;
            st.query_map(params![kind.as_str(), id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        tx.execute(
            "DELETE FROM download_collections WHERE kind = ?1 AND id = ?2",
            params![kind.as_str(), id],
        )?;
        // Removing the download ends the automatic follow-up of the list.
        if let Some(n) = local_playlist_id(kind, id) {
            tx.execute(
                "UPDATE playlists SET auto_download = 0 WHERE id = ?1",
                params![n],
            )?;
        }
        tx.commit()?;
        Ok(orphans)
    }

    /// Whether a downloaded collection follows its list (new songs are downloaded too).
    pub fn download_collection_auto(&self, kind: CollectionKind, id: &str) -> bool {
        follows(&self.conn(), kind, id).unwrap_or(false)
    }

    /// Switches the follow-up of a recorded (non-local) collection on or off. A collection that
    /// was never downloaded is not created.
    pub fn set_download_collection_auto(
        &self,
        kind: CollectionKind,
        id: &str,
        enabled: bool,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE download_collections SET auto_download = ?3 WHERE kind = ?1 AND id = ?2",
            params![kind.as_str(), id, enabled],
        )?;
        Ok(())
    }

    /// Downloaded collections that follow a list this device cannot read from its own library
    /// (YouTube Music lists and albums, a connected computer's lists): `(kind, id, title)`.
    /// The app fetches their current songs and hands them to [`Self::download_collection_sync`].
    pub fn download_collections_followed_elsewhere(
        &self,
    ) -> anyhow::Result<Vec<(CollectionKind, String, String)>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT kind, id, title FROM download_collections
             WHERE auto_download = 1 AND kind IN ('playlist', 'album') AND id NOT LIKE 'local:%'
             ORDER BY added_at",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .flatten()
            .filter_map(|(k, id, title)| Some((CollectionKind::parse(&k)?, id, title)))
            .collect();
        Ok(rows)
    }

    /// Flagged collections whose list gained songs: a local playlist (its own flag) and the
    /// liked songs (the collection's flag), restricted to downloadable `provider` tracks and to
    /// songs the user did not remove. A list that is gone or whose members are all known is
    /// not reported. Lists of other devices are read by the app
    /// ([`Self::download_collections_followed_elsewhere`]). Nothing while "pause all" holds.
    ///
    /// On a phone the liked collection gains the phone's own likes here; songs only a computer
    /// likes come as automatic downloads, within their quota (`auto_download.rs`).
    pub fn auto_collections_pending(&self, provider: &str) -> anyhow::Result<Vec<CollectionSync>> {
        let follows_liked: bool = self.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM download_collections
                           WHERE kind = 'liked' AND auto_download = 1)",
            [],
            |r| r.get(0),
        )?;
        let conn = self.conn_with_computer_likes(follows_liked)?;
        let mut out = Vec::new();
        if all_paused_in(&conn)? {
            return Ok(out);
        }
        let lists: Vec<(i64, String)> = conn
            .prepare(
                "SELECT p.id, p.name FROM playlists p
                 WHERE p.auto_download = 1
                   AND EXISTS (SELECT 1 FROM download_collections c
                               WHERE c.kind = 'playlist' AND c.id = 'local:' || p.id)",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let limit = Self::MAX_COLLECTION_TRACKS as i64;
        for (n, name) in lists {
            let id = format!("{LOCAL_COLLECTION_PREFIX}{n}");
            let tracks = new_members(
                &conn,
                "SELECT t.json FROM playlist_tracks t
                 WHERE t.playlist_id = ?1 AND t.provider = ?2
                   AND NOT EXISTS (SELECT 1 FROM download_collection_tracks m
                       WHERE m.kind = 'playlist' AND m.id = ?3
                         AND m.provider = t.provider AND m.track_id = t.id)
                   AND NOT EXISTS (SELECT 1 FROM download_removed r
                       WHERE r.provider = t.provider AND r.track_id = t.id)
                 ORDER BY t.position LIMIT ?4",
                params![n, provider, id, limit],
            )?;
            if !tracks.is_empty() {
                out.push(CollectionSync {
                    kind: CollectionKind::Playlist,
                    id,
                    title: name,
                    tracks,
                });
            }
        }
        // Songs the liked collection gained go in portions: a whole library that turns up at once
        // must not become thousands of waiting downloads. More follow as these finish. One the
        // user paused keeps its place: pausing is not finishing.
        let waiting: i64 = conn.query_row(
            "SELECT COUNT(*) FROM downloads WHERE automatic = 0
               AND (state IN ('queued', 'downloading') OR state = 'paused' AND followed = 1)",
            [],
            |r| r.get(0),
        )?;
        let room = LIKED_PORTION - waiting;
        let liked: Vec<(String, String)> = conn
            .prepare("SELECT id, title FROM download_collections WHERE kind = 'liked' AND auto_download = 1")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        if !follows_liked {
            return Ok(out); // (switched on this very moment: the next scan)
        }
        for (id, title) in liked.into_iter().filter(|_| room > 0) {
            let tracks = new_members(
                &conn,
                &format!(
                    "WITH {ALL_LIKED} SELECT l.json FROM all_liked l
                 WHERE l.provider = ?1 AND l.own
                   AND NOT EXISTS (SELECT 1 FROM download_collection_tracks m
                       WHERE m.kind = 'liked' AND m.id = ?2
                         AND m.provider = l.provider AND m.track_id = l.id)
                   AND NOT EXISTS (SELECT 1 FROM download_removed r
                       WHERE r.provider = l.provider AND r.track_id = l.id)
                 ORDER BY l.liked_at, l.seq LIMIT ?3"
                ),
                params![provider, id, room.min(limit)],
            )?;
            if !tracks.is_empty() {
                out.push(CollectionSync {
                    kind: CollectionKind::Liked,
                    id,
                    title,
                    tracks,
                });
            }
        }
        Ok(out)
    }

    /// Adds songs to a collection that follows its list and queues them (a failed or paused
    /// row is queued again, a finished one is left alone). Everything is checked inside one
    /// transaction, so a follow-up that was switched off or a collection that was removed
    /// meanwhile never comes back: the collection must still be recorded and follow its list,
    /// a local playlist must still hold the song (and the liked songs must still contain it),
    /// and a song the user removed from the downloads stays out. Members that left a local
    /// playlist are dropped from the collection first (their downloads stay), so old members
    /// never use up the collection's room. Returns the queued tracks.
    pub fn download_collection_extend(
        &self,
        kind: CollectionKind,
        id: &str,
        title: &str,
        tracks: &[Track],
    ) -> anyhow::Result<Vec<Track>> {
        self.follow_extend(kind, id, Some(title), tracks, false)
    }

    /// A list read from its source (`tracks`, in list order: a YouTube Music list, a connected
    /// computer's list): when the collection follows its list, the songs it gained are added
    /// and queued. `complete`: `tracks` is the whole list, so members that left it are dropped
    /// from the collection (their downloads stay). Returns the queued tracks.
    pub fn download_collection_sync(
        &self,
        kind: CollectionKind,
        id: &str,
        tracks: &[Track],
        complete: bool,
    ) -> anyhow::Result<Vec<Track>> {
        self.follow_extend(kind, id, None, tracks, complete)
    }

    fn follow_extend(
        &self,
        kind: CollectionKind,
        id: &str,
        title: Option<&str>,
        tracks: &[Track],
        complete: bool,
    ) -> anyhow::Result<Vec<Track>> {
        let now = self.now();
        let mut conn = self.conn_with_computer_likes(kind == CollectionKind::Liked)?;
        let tx = conn.transaction()?;
        // (what a list gained meanwhile is found again by the next scan or read)
        if !follows(&tx, kind, id)? || all_paused_in(&tx)? {
            return Ok(Vec::new());
        }
        if let Some(title) = title {
            tx.execute(
                "UPDATE download_collections SET title = ?3 WHERE kind = ?1 AND id = ?2",
                params![kind.as_str(), id, title],
            )?;
        }
        let local = local_playlist_id(kind, id);
        // Members that left the list do not hold the collection's room.
        if let Some(n) = local {
            tx.execute(
                "DELETE FROM download_collection_tracks
                 WHERE kind = 'playlist' AND id = ?1
                   AND NOT EXISTS (SELECT 1 FROM playlist_tracks t WHERE t.playlist_id = ?2
                       AND t.provider = download_collection_tracks.provider
                       AND t.id = download_collection_tracks.track_id)",
                params![id, n],
            )?;
        } else if kind == CollectionKind::Liked {
            // Unliked songs whose download is gone; one still downloaded keeps its place.
            tx.execute(
                "DELETE FROM download_collection_tracks
                 WHERE kind = 'liked' AND id = ?1
                   AND NOT EXISTS (SELECT 1 FROM liked l
                       WHERE l.provider = download_collection_tracks.provider
                         AND l.id = download_collection_tracks.track_id)
                   AND NOT EXISTS (SELECT 1 FROM temp.computer_likes l
                       WHERE l.provider = download_collection_tracks.provider
                         AND l.id = download_collection_tracks.track_id)
                   AND NOT EXISTS (SELECT 1 FROM downloads d
                       WHERE d.provider = download_collection_tracks.provider
                         AND d.track_id = download_collection_tracks.track_id)",
                params![id],
            )?;
        } else if complete && !tracks.is_empty() {
            // An empty "whole list" is far more likely a read that came back empty (an album
            // page without tracks, a catalog being refreshed) than a list emptied on purpose:
            // it drops no member.
            let keep: std::collections::HashSet<(&str, &str)> = tracks
                .iter()
                .map(|t| (t.provider.as_str(), t.id.as_str()))
                .collect();
            let gone: Vec<(String, String)> = member_set(&tx, kind, id)?
                .into_iter()
                .filter(|(p, t)| !keep.contains(&(p.as_str(), t.as_str())))
                .collect();
            for (p, t) in gone {
                tx.execute(
                    "DELETE FROM download_collection_tracks
                     WHERE kind = ?1 AND id = ?2 AND provider = ?3 AND track_id = ?4",
                    params![kind.as_str(), id, p, t],
                )?;
            }
        }
        let mut known = member_set(&tx, kind, id)?;
        let next: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM download_collection_tracks
             WHERE kind = ?1 AND id = ?2",
            params![kind.as_str(), id],
            |r| r.get(0),
        )?;
        let room = Self::MAX_COLLECTION_TRACKS.saturating_sub(known.len());
        let mut added = Vec::new();
        let mut seq = next_download_seq(&tx)?;
        {
            let mut removed =
                tx.prepare("SELECT 1 FROM download_removed WHERE provider = ?1 AND track_id = ?2")?;
            let mut in_playlist = tx.prepare(
                "SELECT 1 FROM playlist_tracks WHERE playlist_id = ?1 AND provider = ?2 AND id = ?3",
            )?;
            // (the second table exists only once it was asked for)
            let mut in_liked = tx.prepare(&if kind == CollectionKind::Liked {
                format!(
                    "SELECT 1 FROM liked l WHERE provider = ?1 AND id = ?2 AND NOT {}
                     UNION ALL
                     SELECT 1 FROM temp.computer_likes WHERE provider = ?1 AND id = ?2 AND own",
                    crate::auto_download::FROM_COMPUTER
                )
            } else {
                "SELECT 1 FROM liked WHERE provider = ?1 AND id = ?2".to_string()
            })?;
            for t in tracks {
                if added.len() >= room {
                    break;
                }
                if known.contains(&(t.provider.clone(), t.id.clone()))
                    || removed.exists(params![t.provider, t.id])?
                {
                    continue;
                }
                let in_source = match (local, kind) {
                    (Some(n), _) => in_playlist.exists(params![n, t.provider, t.id])?,
                    (None, CollectionKind::Liked) => in_liked.exists(params![t.provider, t.id])?,
                    _ => true,
                };
                if !in_source {
                    continue;
                }
                tx.execute(
                    "INSERT INTO download_collection_tracks (kind, id, position, provider, track_id)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        kind.as_str(),
                        id,
                        next + added.len() as i64,
                        t.provider,
                        t.id
                    ],
                )?;
                known.insert((t.provider.clone(), t.id.clone()));
                enqueue_on(&tx, t, now, seq, true)?;
                seq += 1;
                added.push(t.clone());
            }
        }
        tx.commit()?;
        Ok(added)
    }

    pub fn download_collections(&self) -> anyhow::Result<Vec<DownloadCollection>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT c.kind, c.id, c.title,
                    (SELECT COUNT(*) FROM download_collection_tracks m
                     WHERE m.kind = c.kind AND m.id = c.id),
                    (SELECT COUNT(*) FROM download_collection_tracks m JOIN downloads d
                         ON d.provider = m.provider AND d.track_id = m.track_id
                     WHERE m.kind = c.kind AND m.id = c.id AND d.state = 'done')
             FROM download_collections c ORDER BY c.added_at DESC",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?
            .flatten()
            .filter_map(|(k, id, title, n, done)| {
                Some(DownloadCollection {
                    kind: CollectionKind::parse(&k)?,
                    id,
                    title,
                    track_count: n.max(0) as u32,
                    done_count: done.max(0) as u32,
                })
            })
            .collect();
        Ok(rows)
    }

    /// Which tracks belong to which downloaded collection: `(kind, id, provider, track_id)`,
    /// in collection order. Read-only; the "İndirilenler" list uses it to tell a collection's
    /// tracks from songs downloaded on their own.
    pub fn download_memberships(
        &self,
    ) -> anyhow::Result<Vec<(CollectionKind, String, String, String)>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT kind, id, provider, track_id FROM download_collection_tracks
             ORDER BY kind, id, position",
        )?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .flatten()
            .filter_map(|(k, id, p, t)| Some((CollectionKind::parse(&k)?, id, p, t)))
            .collect();
        Ok(rows)
    }

    /// A downloaded collection read from the local store alone: its title and its tracks in
    /// collection order (those with a download row), so it opens offline. `None` when the
    /// collection was not recorded as downloaded.
    pub fn download_collection_detail(
        &self,
        kind: CollectionKind,
        id: &str,
    ) -> Option<(String, Vec<Track>)> {
        let conn = self.conn();
        let title: String = conn
            .query_row(
                "SELECT title FROM download_collections WHERE kind = ?1 AND id = ?2",
                params![kind.as_str(), id],
                |r| r.get(0),
            )
            .optional()
            .ok()??;
        let mut st = conn
            .prepare(
                "SELECT d.json FROM download_collection_tracks m JOIN downloads d
                     ON d.provider = m.provider AND d.track_id = m.track_id
                 WHERE m.kind = ?1 AND m.id = ?2 ORDER BY m.position",
            )
            .ok()?;
        let tracks = st
            .query_map(params![kind.as_str(), id], |r| r.get::<_, String>(0))
            .ok()?
            .flatten()
            .filter_map(|j| serde_json::from_str::<Track>(&j).ok())
            .collect();
        Some((title, tracks))
    }

    /// The member tracks (provider, id) of a collection recorded as downloaded, in collection
    /// order; `None` when it was not recorded. The download state of each comes from the
    /// download rows (a recorded collection may still be queued, paused or failed).
    pub fn download_collection_members(
        &self,
        kind: CollectionKind,
        id: &str,
    ) -> Option<Vec<(String, String)>> {
        if !self.download_collection_exists(kind, id) {
            return None;
        }
        let conn = self.conn();
        let mut st = conn
            .prepare(
                "SELECT provider, track_id FROM download_collection_tracks
                 WHERE kind = ?1 AND id = ?2 ORDER BY position",
            )
            .ok()?;
        st.query_map(params![kind.as_str(), id], |r| Ok((r.get(0)?, r.get(1)?)))
            .ok()?
            .collect::<Result<Vec<_>, _>>()
            .ok()
    }

    /// True if the collection was recorded as downloaded.
    pub fn download_collection_exists(&self, kind: CollectionKind, id: &str) -> bool {
        self.conn()
            .query_row(
                "SELECT 1 FROM download_collections WHERE kind = ?1 AND id = ?2",
                params![kind.as_str(), id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }
}

/// Whether the collection is recorded and follows its list (a local playlist by its own flag).
fn follows(conn: &rusqlite::Connection, kind: CollectionKind, id: &str) -> anyhow::Result<bool> {
    let recorded: Option<bool> = conn
        .query_row(
            "SELECT auto_download FROM download_collections WHERE kind = ?1 AND id = ?2",
            params![kind.as_str(), id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(flag) = recorded else {
        return Ok(false);
    };
    if let Some(n) = local_playlist_id(kind, id) {
        return Ok(conn
            .query_row(
                "SELECT auto_download FROM playlists WHERE id = ?1",
                params![n],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false));
    }
    Ok(flag)
}

/// The members of a collection, as `(provider, track_id)`.
fn member_set(
    conn: &rusqlite::Connection,
    kind: CollectionKind,
    id: &str,
) -> anyhow::Result<std::collections::HashSet<(String, String)>> {
    let mut st = conn.prepare(
        "SELECT provider, track_id FROM download_collection_tracks WHERE kind = ?1 AND id = ?2",
    )?;
    let rows = st
        .query_map(params![kind.as_str(), id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

/// The `json` column of `sql`'s rows as tracks (rows that do not parse are skipped).
fn new_members(
    conn: &rusqlite::Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> anyhow::Result<Vec<Track>> {
    let mut st = conn.prepare(sql)?;
    let rows = st
        .query_map(params, |r| r.get::<_, String>(0))?
        .flatten()
        .filter_map(|j| serde_json::from_str(&j).ok())
        .collect();
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: id.into(),
            artists: Vec::new(),
            album: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn collection_is_queued_in_order_in_one_transaction() {
        let s = Store::open_in_memory().unwrap();
        // An earlier download keeps its place at the front.
        s.download_enqueue(&track("first")).unwrap();
        let tracks: Vec<Track> = (0..50).map(|i| track(&format!("t{i:02}"))).collect();
        s.download_collection_add(CollectionKind::Playlist, "P", "Liste", &tracks)
            .unwrap();
        let mut order = Vec::new();
        while let Some(t) = s.download_claim_next() {
            order.push(t.id);
        }
        assert_eq!(order.len(), 51);
        assert_eq!(order[0], "first");
        assert_eq!(order[1], "t00");
        assert_eq!(order[50], "t49");
        assert!(s.download_collection_exists(CollectionKind::Playlist, "P"));
    }

    #[test]
    fn oversized_collection_is_refused_without_a_trace() {
        let s = Store::open_in_memory().unwrap();
        let tracks: Vec<Track> = (0..Store::MAX_COLLECTION_TRACKS + 1)
            .map(|i| track(&format!("t{i}")))
            .collect();
        assert!(
            s.download_collection_add(CollectionKind::Playlist, "BIG", "Büyük", &tracks)
                .is_err()
        );
        assert!(!s.download_collection_exists(CollectionKind::Playlist, "BIG"));
        assert!(s.download_claim_next().is_none());
        // The limit itself is fine.
        let ok: Vec<Track> = tracks[..Store::MAX_COLLECTION_TRACKS].to_vec();
        s.download_collection_add(CollectionKind::Playlist, "OK", "Tam", &ok)
            .unwrap();
        assert!(s.download_collection_exists(CollectionKind::Playlist, "OK"));
    }
}
