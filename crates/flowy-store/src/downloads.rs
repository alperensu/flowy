//! Explicit downloads (offline tracks) and downloaded collections.
//!
//! The track metadata (title, artists, duration, thumbnails) is kept as JSON so the
//! "İndirilenler" list works offline. Every state change is one statement (atomic).

use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, params};

use crate::Store;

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
    Album,
    Liked,
}

impl CollectionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CollectionKind::Playlist => "playlist",
            CollectionKind::Album => "album",
            CollectionKind::Liked => "liked",
        }
    }

    pub fn parse(s: &str) -> Option<CollectionKind> {
        Some(match s {
            "playlist" => CollectionKind::Playlist,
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
}

#[derive(Debug, Clone, PartialEq)]
pub struct DownloadCollection {
    pub kind: CollectionKind,
    pub id: String,
    pub title: String,
    pub track_count: u32,
    pub done_count: u32,
}

fn dl_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Option<DownloadRow>> {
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
    }))
}

const DL_COLS: &str = "json, state, bytes_done, bytes_total, error, stem, added_at, automatic";

/// The next free queue position (`MAX(seq) + 1`).
fn next_download_seq(conn: &rusqlite::Connection) -> anyhow::Result<i64> {
    Ok(
        conn.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM downloads", [], |r| {
            r.get(0)
        })?,
    )
}

/// Queues `t` at queue position `seq` (an existing failed/paused row is re-queued).
fn enqueue_on(conn: &rusqlite::Connection, t: &Track, now: i64, seq: i64) -> anyhow::Result<bool> {
    let json = serde_json::to_string(t)?;
    let n = conn.execute(
        "INSERT INTO downloads (provider, track_id, json, state, added_at, seq)
         VALUES (?1, ?2, ?3, 'queued', ?4, ?5)
         ON CONFLICT(provider, track_id) DO UPDATE SET automatic = 0,
             state = CASE WHEN downloads.state IN ('failed', 'paused') THEN 'queued' ELSE downloads.state END,
             error = CASE WHEN downloads.state IN ('failed', 'paused') THEN NULL ELSE downloads.error END,
             json = excluded.json
         WHERE downloads.automatic = 1 OR downloads.state IN ('failed', 'paused')",
        params![t.provider, t.id, json, now, seq],
    )?;
    Ok(n > 0)
}

impl Store {
    /// Most tracks one downloaded collection may hold; a bigger list is refused as a whole.
    pub const MAX_COLLECTION_TRACKS: usize = 5_000;

    /// Queues a download. A finished or running one is left alone (returns false); a failed
    /// or paused one is queued again.
    pub fn download_enqueue(&self, t: &Track) -> anyhow::Result<bool> {
        let now = self.now();
        let conn = self.conn();
        let seq = next_download_seq(&conn)?;
        enqueue_on(&conn, t, now, seq)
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
        let json: String = self
            .conn()
            .query_row(
                "UPDATE downloads SET state = 'downloading', error = NULL
                 WHERE rowid = (SELECT rowid FROM downloads WHERE state = 'queued' AND (automatic = 0 OR ?1)
                                ORDER BY automatic, seq LIMIT 1)
                 RETURNING json",
                [allow_auto],
                |r| r.get(0),
            )
            .optional()
            .ok()??;
        serde_json::from_str(&json).ok()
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

    /// Moves `from` rows to `to` (e.g. all paused -> queued); returns the affected tracks.
    pub fn download_move_all(
        &self,
        from: DownloadState,
        to: DownloadState,
    ) -> anyhow::Result<Vec<Track>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "UPDATE downloads SET state = ?2, error = NULL WHERE state = ?1 RETURNING json",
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
            params![provider, track_id, done as i64, total.map(|t| t as i64)],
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
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let n = tx.execute(
            "UPDATE downloads SET state = 'done', error = NULL, stem = ?3, bytes_done = ?4,
                 bytes_total = ?4
             WHERE provider = ?1 AND track_id = ?2",
            params![provider, track_id, stem, bytes as i64],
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

    /// Deletes a download row and unpins its cache entry. Returns the removed row.
    pub fn download_remove(
        &self,
        provider: &str,
        track_id: &str,
    ) -> anyhow::Result<Option<DownloadRow>> {
        let row = self.download_get(provider, track_id);
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM downloads WHERE provider = ?1 AND track_id = ?2",
            params![provider, track_id],
        )?;
        tx.execute(
            "UPDATE audio_cache SET pinned = 0 WHERE provider = ?1 AND track_id = ?2",
            params![provider, track_id],
        )?;
        tx.commit()?;
        Ok(row)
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

    /// Restart: downloads that were running are queued again.
    pub fn downloads_requeue_running(&self) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE downloads SET state = 'queued' WHERE state = 'downloading'",
            [],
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
            tx.execute(
                "INSERT INTO download_collections (kind, id, title, added_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(kind, id) DO UPDATE SET title = excluded.title",
                params![kind.as_str(), id, title, now],
            )?;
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
                enqueue_on(&tx, t, now, seq)?;
            }
            tx.commit()?;
        }
        Ok(())
    }

    /// Removes a collection record; returns its tracks that belong to no other downloaded
    /// collection (the caller may remove their downloads).
    pub fn download_collection_remove(
        &self,
        kind: CollectionKind,
        id: &str,
    ) -> anyhow::Result<Vec<(String, String)>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let members: Vec<(String, String)> = {
            let mut st = tx.prepare(
                "SELECT provider, track_id FROM download_collection_tracks
                 WHERE kind = ?1 AND id = ?2",
            )?;
            st.query_map(params![kind.as_str(), id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        tx.execute(
            "DELETE FROM download_collections WHERE kind = ?1 AND id = ?2",
            params![kind.as_str(), id],
        )?;
        let mut orphans = Vec::new();
        for (p, t) in members {
            let other: i64 = tx.query_row(
                "SELECT COUNT(*) FROM download_collection_tracks WHERE provider = ?1 AND track_id = ?2",
                params![p, t],
                |r| r.get(0),
            )?;
            if other == 0 && !orphans.contains(&(p.clone(), t.clone())) {
                orphans.push((p, t));
            }
        }
        tx.commit()?;
        Ok(orphans)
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
