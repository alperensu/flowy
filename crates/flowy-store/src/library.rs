use anyhow::{Context, bail};
use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, params};

use crate::Store;
use crate::list_tools::{SnapshotReason, auto_snapshot_in};

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistEntry {
    pub position: i64,
    pub track: Track,
    /// When the track was added (store clock); `None` for rows from before the column existed.
    pub added_at: Option<i64>,
    /// Stable id of this entry (survives reorder, removal undo and snapshot restore). `None`
    /// only for values built by hand; every stored row has one.
    pub entry_uid: Option<String>,
}

fn playlist_next_position_key(id: i64) -> String {
    format!("playlist.next_position.{id}")
}

pub(crate) fn preserve_next_position(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO settings (key, value)
         SELECT ?1, CAST(COALESCE(MAX(position) + 1, 0) AS TEXT)
         FROM playlist_tracks WHERE playlist_id = ?2
         ON CONFLICT(key) DO NOTHING",
        params![playlist_next_position_key(id), id],
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct LocalPlaylist {
    pub id: i64,
    pub name: String,
    pub folder: Option<i64>,
    pub track_count: u32,
    pub pinned: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Folder {
    pub id: i64,
    pub name: String,
    pub parent: Option<i64>,
}

/// Folders nest at most this deep (a top-level folder is level 1).
pub const MAX_FOLDER_DEPTH: usize = 3;

/// Level of folder `id` (top level = 1); 0 if it does not exist. A broken parent chain (a
/// cycle in a damaged database) stops at the nesting limit instead of looping.
pub fn folder_depth(folders: &[Folder], id: i64) -> usize {
    folder_chain(folders, id).len()
}

/// Names from the top-level folder down to `id` (empty if it does not exist).
pub fn folder_path(folders: &[Folder], id: i64) -> Vec<String> {
    folder_chain(folders, id)
        .into_iter()
        .map(|f| f.name.clone())
        .collect()
}

/// Folders from the top level down to `id`.
fn folder_chain(folders: &[Folder], id: i64) -> Vec<&Folder> {
    let mut chain = Vec::new();
    let mut at = Some(id);
    while let Some(i) = at {
        let Some(f) = folders.iter().find(|f| f.id == i) else {
            return Vec::new();
        };
        chain.push(f);
        if chain.len() > MAX_FOLDER_DEPTH + 1 {
            break;
        }
        at = f.parent;
    }
    chain.reverse();
    chain
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibrarySort {
    Recent,
    Alphabetical,
    Created,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinKind {
    Playlist,
    Automatic,
    Liked,
    Album,
    Artist,
}

impl PinKind {
    fn as_str(self) -> &'static str {
        match self {
            PinKind::Playlist => "playlist",
            PinKind::Automatic => "automatic",
            PinKind::Liked => "liked",
            PinKind::Album => "album",
            PinKind::Artist => "artist",
        }
    }

    fn parse(s: &str) -> Option<PinKind> {
        Some(match s {
            "playlist" => PinKind::Playlist,
            "automatic" => PinKind::Automatic,
            "liked" => PinKind::Liked,
            "album" => PinKind::Album,
            "artist" => PinKind::Artist,
            _ => return None,
        })
    }
}

pub const MAX_PINS: i64 = 4;
/// Rows kept in `played_sources` (the oldest are pruned).
pub const MAX_PLAYED_SOURCES: i64 = 200;
/// Rows kept besides the newest ones because they were listened to the most.
const KEPT_MOST_PLAYED: i64 = 50;
/// Byte limits of a played source: a longer key is not a source, a longer text is not kept and
/// never read (a damaged or bloated database must not fill the memory).
const SOURCE_KIND_MAX: usize = 16;
const SOURCE_KEY_MAX: usize = 256;
const SOURCE_TEXT_MAX: usize = 1024;
const SOURCE_ART_MAX: usize = 4096;
/// `plays` as the program counts it (a `u32`), whatever the file holds.
const PLAYS_SQL: &str = "max(0, min(CAST(plays AS INTEGER), 4294967295))";

/// Listens counted and last play time of each source, by `(kind, key)`.
pub type SourceStats = std::collections::HashMap<(String, String), (u32, i64)>;

/// Counts read for a new order, not in use until [`Store::adopt_source_stats`].
#[derive(Debug, Clone)]
pub struct SourceOrder {
    generation: i64,
    stats: SourceStats,
}

/// A source (album, playlist, artist) the user started playback from.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayedSource {
    /// "local" (local playlist, `key` its number), "playlist" (remote), "album" or "artist".
    pub kind: String,
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub art_url: String,
    pub played_at: i64,
    /// Tracks counted as listened to while playing from this source.
    pub plays: u32,
}

pub(crate) fn track_from_json(json: String) -> rusqlite::Result<Track> {
    serde_json::from_str(&json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

/// The entries of a playlist in list order, read on `conn` (inside a caller's transaction when
/// it is one).
pub(crate) fn entries_in(
    conn: &rusqlite::Connection,
    id: i64,
) -> anyhow::Result<Vec<PlaylistEntry>> {
    let mut stmt = conn.prepare(
        "SELECT position, json, added_at, entry_uid FROM playlist_tracks
         WHERE playlist_id = ?1 ORDER BY position",
    )?;
    let rows = stmt.query_map([id], |r| {
        Ok(PlaylistEntry {
            position: r.get(0)?,
            track: track_from_json(r.get(1)?)?,
            added_at: r.get(2)?,
            entry_uid: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub(crate) fn reorder_playlist_in(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    order: &[i64],
    now: i64,
) -> anyhow::Result<()> {
    let current = {
        let mut stmt = tx.prepare(
            "SELECT position FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position",
        )?;
        stmt.query_map([id], |r| r.get::<_, i64>(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut wanted = order.to_vec();
    wanted.sort_unstable();
    if wanted != current {
        bail!("liste sıralamadan önce değişti: {id}");
    }
    auto_snapshot_in(tx, id, now, None)?;
    // Two passes so no intermediate state collides with the (playlist, position) key:
    // first every row moves to a negative slot, then each takes its final position.
    tx.execute(
        "UPDATE playlist_tracks SET position = -position - 1 WHERE playlist_id = ?1",
        params![id],
    )?;
    {
        let mut stmt = tx.prepare(
            "UPDATE playlist_tracks SET position = ?1 WHERE playlist_id = ?2 AND position = ?3",
        )?;
        for (&old, &new) in order.iter().zip(&current) {
            stmt.execute(params![new, id, -old - 1])?;
        }
    }
    tx.execute(
        "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    Ok(())
}

pub(crate) fn remove_from_playlist_in(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    position: usize,
    now: i64,
) -> anyhow::Result<()> {
    auto_snapshot_in(tx, id, now, None)?;
    preserve_next_position(tx, id)?;
    let gone: Option<(String, String)> = tx
        .query_row(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND position = (
                    SELECT position FROM playlist_tracks WHERE playlist_id = ?1
                    ORDER BY position LIMIT 1 OFFSET ?2
                 ) RETURNING provider, id",
            params![id, i64::try_from(position)?],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some(gone) = gone else {
        bail!("pozisyon bulunamadı: {position}");
    };
    record_yt_removed(tx, id, &[gone])?;
    tx.execute(
        "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    Ok(())
}

pub(crate) fn rename_playlist_in(
    conn: &rusqlite::Connection,
    id: i64,
    name: &str,
    now: i64,
) -> anyhow::Result<()> {
    let n = conn.execute(
        "UPDATE playlists SET name = ?1, updated_at = ?2 WHERE id = ?3",
        params![name, now, id],
    )?;
    if n == 0 {
        bail!("liste bulunamadı: {id}");
    }
    Ok(())
}

impl Store {
    // --- Liked ---

    pub fn like(&self, track: &Track) -> anyhow::Result<()> {
        let json = serde_json::to_string(track)?;
        let now = self.now();
        let conn = self.conn();
        // Already liked: leave in place so the order does not change.
        let n = conn.execute(
            "INSERT OR IGNORE INTO liked (provider, id, json, liked_at) VALUES (?1, ?2, ?3, ?4)",
            params![track.provider, track.id, json, now],
        )?;
        if n == 1 {
            conn.execute(
                "DELETE FROM auto_download_skipped WHERE provider = ?1 AND track_id = ?2",
                params![track.provider, track.id],
            )?;
        }
        drop(conn);
        self.invalidate_taste();
        Ok(())
    }

    /// Likes several tracks in one transaction and returns only those this call actually
    /// added (not already liked, each once), in `tracks` order. An undo built from the result
    /// removes nothing that was liked before or by a concurrent call.
    pub fn like_new(&self, tracks: &[Track]) -> anyhow::Result<Vec<Track>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut added = Vec::new();
        for track in tracks {
            let json = serde_json::to_string(track)?;
            let n = tx.execute(
                "INSERT OR IGNORE INTO liked (provider, id, json, liked_at) VALUES (?1, ?2, ?3, ?4)",
                params![track.provider, track.id, json, now],
            )?;
            if n == 1 {
                tx.execute(
                    "DELETE FROM auto_download_skipped WHERE provider = ?1 AND track_id = ?2",
                    params![track.provider, track.id],
                )?;
                added.push(track.clone());
            }
        }
        tx.commit()?;
        drop(conn);
        if !added.is_empty() {
            self.invalidate_taste();
        }
        Ok(added)
    }

    /// Removes the given tracks from the liked list in one transaction: all or none.
    pub fn unlike_many(&self, tracks: &[Track]) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for t in tracks {
            tx.execute(
                "DELETE FROM liked WHERE provider = ?1 AND id = ?2",
                params![t.provider, t.id],
            )?;
        }
        tx.commit()?;
        drop(conn);
        self.invalidate_taste();
        Ok(())
    }

    pub fn unlike(&self, provider: &str, id: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM liked WHERE provider = ?1 AND id = ?2",
            params![provider, id],
        )?;
        self.invalidate_taste();
        Ok(())
    }

    pub fn is_liked(&self, provider: &str, id: &str) -> anyhow::Result<bool> {
        let found: Option<i64> = self
            .conn()
            .query_row(
                "SELECT 1 FROM liked WHERE provider = ?1 AND id = ?2",
                params![provider, id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    pub fn liked_count(&self) -> anyhow::Result<usize> {
        let n: i64 = self
            .conn()
            .query_row("SELECT COUNT(*) FROM liked", [], |r| r.get(0))?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// Newest like first. By time, not by row: a like that came from another device sits where it
    /// was made, so every synced device shows the same order.
    pub fn liked(&self) -> anyhow::Result<Vec<Track>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT json FROM liked ORDER BY liked_at DESC, seq DESC")?;
        let rows = stmt.query_map([], |r| track_from_json(r.get(0)?))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    // --- Playlists ---

    pub fn create_playlist(&self, name: &str, folder: Option<i64>) -> anyhow::Result<i64> {
        let now = self.now();
        create_playlist_in(&self.conn(), name, folder, now)
    }

    /// Creates a playlist and appends `tracks` in ONE transaction: either the whole list
    /// exists afterwards or nothing was written.
    pub fn create_playlist_with_tracks(
        &self,
        name: &str,
        folder: Option<i64>,
        tracks: &[Track],
    ) -> anyhow::Result<i64> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id = create_playlist_in(&tx, name, folder, now)?;
        add_to_playlist_in(&tx, id, tracks, now)?;
        tx.commit()?;
        Ok(id)
    }

    /// [`Store::create_playlist_with_tracks`] for songs taken from a generated list:
    /// `None`, and nothing written, if since `generation` the history was cleared or if
    /// listening statistics are off.
    pub fn create_playlist_from_lists(
        &self,
        name: &str,
        tracks: &[Track],
        generation: i64,
    ) -> anyhow::Result<Option<i64>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !crate::auto_lists::allowed(&tx, generation)? {
            return Ok(None);
        }
        let id = create_playlist_in(&tx, name, None, now)?;
        add_to_playlist_in(&tx, id, tracks, now)?;
        tx.commit()?;
        Ok(Some(id))
    }

    pub fn rename_playlist(&self, id: i64, name: &str) -> anyhow::Result<()> {
        rename_playlist_in(&self.conn(), id, name, self.now())
    }

    pub fn delete_playlist(&self, id: i64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        delete_playlist_in(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    pub fn add_to_playlist(&self, id: i64, tracks: &[Track]) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        add_to_playlist_in(&tx, id, tracks, now)?;
        tx.commit()?;
        Ok(())
    }

    /// Like [`Store::add_to_playlist`], and returns the new rows (entry id and track, in
    /// `tracks` order), read in the same transaction. The addition is undone with
    /// [`Store::remove_added_entries`]: a phone that moves rows meanwhile hands the positions
    /// to other rows, the ids stay with the added ones.
    pub fn append_to_playlist(
        &self,
        id: i64,
        tracks: &[Track],
    ) -> anyhow::Result<Vec<crate::AddedEntry>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let positions = add_to_playlist_in(&tx, id, tracks, now)?;
        let mut added = Vec::with_capacity(tracks.len());
        {
            let mut stmt = tx.prepare(
                "SELECT entry_uid FROM playlist_tracks WHERE playlist_id = ?1 AND position = ?2",
            )?;
            for (position, track) in positions.zip(tracks) {
                let entry_uid: String = stmt.query_row(params![id, position], |r| r.get(0))?;
                added.push(crate::AddedEntry {
                    entry_uid,
                    provider: track.provider.clone(),
                    track_id: track.id.clone(),
                });
            }
        }
        tx.commit()?;
        Ok(added)
    }

    /// [`Store::append_to_playlist`] that puts the new rows in front of the row `before`, in
    /// one transaction. A `before` that is gone (or `None`) leaves them at the end.
    pub fn insert_into_playlist(
        &self,
        id: i64,
        tracks: &[Track],
        before: Option<&crate::EntryRef>,
    ) -> anyhow::Result<Vec<crate::AddedEntry>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let positions = add_to_playlist_in(&tx, id, tracks, now)?;
        let mut added = Vec::with_capacity(tracks.len());
        {
            let mut stmt = tx.prepare(
                "SELECT entry_uid FROM playlist_tracks WHERE playlist_id = ?1 AND position = ?2",
            )?;
            for (position, track) in positions.clone().zip(tracks) {
                let entry_uid: String = stmt.query_row(params![id, position], |r| r.get(0))?;
                added.push(crate::AddedEntry {
                    entry_uid,
                    provider: track.provider.clone(),
                    track_id: track.id.clone(),
                });
            }
        }
        if let Some(before) = before {
            let old: Vec<(i64, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT position, entry_uid FROM playlist_tracks
                     WHERE playlist_id = ?1 AND position < ?2 ORDER BY position",
                )?;
                stmt.query_map(params![id, positions.start], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?
            };
            if let Some(at) = old.iter().position(|(_, uid)| *uid == before.entry_uid) {
                let order: Vec<i64> = old[..at]
                    .iter()
                    .map(|(p, _)| *p)
                    .chain(positions)
                    .chain(old[at..].iter().map(|(p, _)| *p))
                    .collect();
                reorder_playlist_in(&tx, id, &order, now)?;
            }
        }
        tx.commit()?;
        Ok(added)
    }

    /// Reorders a playlist by handing its existing position keys out again: `order` lists the
    /// current positions in the wanted display order, and the entry named by `order[k]` gets the
    /// k-th smallest position. The set of positions stays the same, so the next insertion key and
    /// pending undo restores keep working. Fails without change when `order` is not a permutation
    /// of the playlist's current positions (the list changed since the caller read it).
    pub fn reorder_playlist(&self, id: i64, order: &[i64]) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        reorder_playlist_in(&tx, id, order, now)?;
        tx.commit()?;
        Ok(())
    }

    pub fn remove_from_playlist(&self, id: i64, position: usize) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        remove_from_playlist_in(&tx, id, position, now)?;
        tx.commit()?;
        Ok(())
    }

    pub fn playlist_tracks(&self, id: i64) -> anyhow::Result<Vec<Track>> {
        Ok(self
            .playlist_entries(id)?
            .into_iter()
            .map(|e| e.track)
            .collect())
    }

    pub fn playlist_entries(&self, id: i64) -> anyhow::Result<Vec<PlaylistEntry>> {
        entries_in(&self.conn(), id)
    }

    /// The first `limit` tracks of a playlist in list order (cover mosaic).
    pub fn playlist_head(&self, id: i64, limit: usize) -> anyhow::Result<Vec<Track>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT json FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![id, i64::try_from(limit)?], |r| {
            track_from_json(r.get(0)?)
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Positions are insertion keys, not row ids: a phone move hands them to other rows, so
    /// positions read before (in another transaction) can name other tracks. Edits of rows a
    /// user saw use [`Store::remove_playlist_rows`] (by entry id) instead. Removal and undo
    /// each commit as one transaction. Removing several tracks first saves a snapshot.
    pub fn remove_playlist_entries(
        &self,
        id: i64,
        positions: &[i64],
        expected_positions: Option<&[i64]>,
    ) -> anyhow::Result<Vec<PlaylistEntry>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(expected) = expected_positions {
            let mut stmt = tx.prepare(
                "SELECT position FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position",
            )?;
            let actual = stmt
                .query_map([id], |r| r.get::<_, i64>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            if actual != expected {
                bail!("liste onaydan önce değişti: {id}");
            }
        }
        let bulk = (positions.len() > 1).then_some(SnapshotReason::MultiRemove);
        auto_snapshot_in(&tx, id, now, bulk)?;
        preserve_next_position(&tx, id)?;
        let mut removed = Vec::with_capacity(positions.len());
        {
            let mut delete = tx.prepare(
                "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND position = ?2 RETURNING json, added_at, entry_uid",
            )?;
            for &position in positions {
                let (track, added_at, entry_uid) = delete
                    .query_row(params![id, position], |r| {
                        Ok((track_from_json(r.get(0)?)?, r.get(1)?, r.get(2)?))
                    })?;
                removed.push(PlaylistEntry {
                    position,
                    track,
                    added_at,
                    entry_uid,
                });
            }
        }
        let keys: Vec<(String, String)> = removed
            .iter()
            .map(|e| (e.track.provider.clone(), e.track.id.clone()))
            .collect();
        record_yt_removed(&tx, id, &keys)?;
        tx.execute(
            "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
            params![now, id],
        )?;
        tx.commit()?;
        Ok(removed)
    }

    pub fn restore_playlist_entries(
        &self,
        id: i64,
        entries: &[PlaylistEntry],
    ) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for PlaylistEntry {
            position,
            track,
            added_at,
            entry_uid,
        } in entries
        {
            // The removed row's id comes back with it unless another row took it meanwhile
            // (then the insert trigger gives the row a fresh one).
            tx.execute(
                "INSERT INTO playlist_tracks
                     (playlist_id, position, provider, id, json, added_at, entry_uid)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6,
                     CASE WHEN EXISTS (SELECT 1 FROM playlist_tracks
                                       WHERE playlist_id = ?1 AND entry_uid = ?7)
                          THEN NULL ELSE ?7 END)",
                params![
                    id,
                    position,
                    track.provider,
                    track.id,
                    serde_json::to_string(track)?,
                    added_at,
                    entry_uid
                ],
            )?;
            clear_yt_removed(&tx, id, &track.provider, &track.id)?;
        }
        tx.execute(
            "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
            params![now, id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Replace a playlist only if the exact observed entries still match.
    pub fn replace_playlist_entries_checked(
        &self,
        id: i64,
        expected: &[PlaylistEntry],
        wanted: &[PlaylistEntry],
    ) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM playlists WHERE id=?1)",
            [id],
            |r| r.get(0),
        )?;
        let actual = entries_in(&tx, id)?;
        if !exists {
            bail!("liste bulunamadı: {id}");
        }
        if actual != expected {
            return Err(crate::ListChanged.into());
        }
        auto_snapshot_in(&tx, id, now, None)?;
        preserve_next_position(&tx, id)?;
        let kept: std::collections::HashSet<(&str, &str)> = wanted
            .iter()
            .map(|w| (w.track.provider.as_str(), w.track.id.as_str()))
            .collect();
        let gone: Vec<_> = actual
            .iter()
            .filter(|e| !kept.contains(&(e.track.provider.as_str(), e.track.id.as_str())))
            .map(|e| (e.track.provider.clone(), e.track.id.clone()))
            .collect();
        tx.execute("DELETE FROM playlist_tracks WHERE playlist_id=?1", [id])?;
        record_yt_removed(&tx, id, &gone)?;
        let mut insert = tx.prepare(
            "INSERT INTO playlist_tracks
                 (playlist_id, position, provider, id, json, added_at, entry_uid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6,
                 CASE WHEN EXISTS (SELECT 1 FROM playlist_tracks
                                   WHERE playlist_id = ?1 AND entry_uid = ?7)
                      THEN NULL ELSE ?7 END)",
        )?;
        for e in wanted {
            // Keep each row's shared-account id; a duplicate id gets a fresh one from the trigger.
            insert.execute(params![
                id,
                e.position,
                e.track.provider,
                e.track.id,
                serde_json::to_string(&e.track)?,
                e.added_at,
                e.entry_uid
            ])?;
            clear_yt_removed(&tx, id, &e.track.provider, &e.track.id)?;
        }
        drop(insert);
        tx.execute(
            "UPDATE playlists SET updated_at=?1 WHERE id=?2",
            params![now, id],
        )?;
        preserve_next_position(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    pub fn playlists(&self) -> anyhow::Result<Vec<LocalPlaylist>> {
        self.playlists_sorted(LibrarySort::Recent)
    }

    /// Playlists in sidebar order. Until the user drags them into an order they follow
    /// [`LibrarySort::Recent`]; after that the saved order holds, and playlists created later
    /// (no saved place yet) come first, newest on top.
    pub fn sidebar_playlists(&self) -> anyhow::Result<Vec<LocalPlaylist>> {
        self.playlists_ordered(
            "p.sidebar_order IS NOT NULL, p.sidebar_order ASC, p.updated_at DESC, p.id DESC",
        )
    }

    /// Saves the sidebar order: `ids` top to bottom. Playlists missing from `ids` keep no
    /// saved place (they show first). Unknown ids are ignored.
    pub fn set_sidebar_order(&self, ids: &[i64]) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("UPDATE playlists SET sidebar_order = NULL", [])?;
        {
            let mut stmt = tx.prepare("UPDATE playlists SET sidebar_order = ?1 WHERE id = ?2")?;
            for (k, id) in ids.iter().enumerate() {
                stmt.execute(params![i64::try_from(k)?, id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Puts the playlists in `section` (unpinned ones, top to bottom) into the new order while
    /// every other playlist (pinned ones) keeps its place in the saved sidebar order, so
    /// unpinning later returns it to where it was. Returns the full order before the change
    /// (for undo with [`Store::set_sidebar_order`]). Ids that are not playlists are ignored.
    pub fn reorder_sidebar_section(&self, section: &[i64]) -> anyhow::Result<Vec<i64>> {
        let before: Vec<i64> = self.sidebar_playlists()?.iter().map(|p| p.id).collect();
        self.set_sidebar_order(&merge_sidebar_section(&before, section))?;
        Ok(before)
    }

    pub fn playlists_sorted(&self, sort: LibrarySort) -> anyhow::Result<Vec<LocalPlaylist>> {
        let order = match sort {
            LibrarySort::Recent => "p.updated_at DESC, p.id DESC",
            LibrarySort::Alphabetical => "p.name COLLATE NOCASE ASC, p.id ASC",
            LibrarySort::Created => "p.created_at DESC, p.id DESC",
        };
        self.playlists_ordered(order)
    }

    fn playlists_ordered(&self, order: &str) -> anyhow::Result<Vec<LocalPlaylist>> {
        let sql = format!(
            "SELECT p.id, p.name, p.folder,
                    (SELECT COUNT(*) FROM playlist_tracks t WHERE t.playlist_id = p.id),
                    EXISTS(SELECT 1 FROM pins WHERE kind = 'playlist' AND key = CAST(p.id AS TEXT)),
                    p.updated_at
             FROM playlists p
             WHERE p.id NOT IN (
                 SELECT value FROM json_each(COALESCE(
                     (SELECT value FROM settings WHERE key = 'lan.migrated_lists'), '[]')))
             ORDER BY {order}"
        );
        let conn = self.conn();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| {
            Ok(LocalPlaylist {
                id: r.get(0)?,
                name: r.get(1)?,
                folder: r.get(2)?,
                track_count: r.get(3)?,
                pinned: r.get(4)?,
                updated_at: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    // --- Folders ---

    /// Creates a folder; with a `parent` it becomes a subfolder (at most [`MAX_FOLDER_DEPTH`]
    /// levels deep, the parent must exist).
    pub fn create_folder(&self, name: &str, parent: Option<i64>) -> anyhow::Result<i64> {
        if let Some(p) = parent {
            let depth = folder_depth(&self.folders()?, p);
            if depth == 0 {
                bail!("klasör bulunamadı: {p}");
            }
            if depth >= MAX_FOLDER_DEPTH {
                bail!("klasörler en fazla {MAX_FOLDER_DEPTH} düzey olabilir");
            }
        }
        let conn = self.conn();
        conn.execute(
            "INSERT INTO folders (name, parent) VALUES (?1, ?2)",
            params![name, parent],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn folders(&self) -> anyhow::Result<Vec<Folder>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT id, name, parent FROM folders ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok(Folder {
                id: r.get(0)?,
                name: r.get(1)?,
                parent: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn move_playlist(&self, id: i64, folder: Option<i64>) -> anyhow::Result<()> {
        let n = self
            .conn()
            .execute(
                "UPDATE playlists SET folder = ?1 WHERE id = ?2",
                params![folder, id],
            )
            .context("liste taşınamadı")?;
        if n == 0 {
            bail!("liste bulunamadı: {id}");
        }
        Ok(())
    }

    // --- Pins ---

    pub fn set_pinned(&self, kind: PinKind, key: &str, pinned: bool) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if pinned {
            let count: i64 = tx.query_row("SELECT COUNT(*) FROM pins", [], |r| r.get(0))?;
            let already: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM pins WHERE kind = ?1 AND key = ?2",
                    params![kind.as_str(), key],
                    |r| r.get(0),
                )
                .optional()?;
            if already.is_none() {
                if count >= MAX_PINS {
                    bail!("en fazla {MAX_PINS} öğe sabitlenebilir");
                }
                tx.execute(
                    "INSERT INTO pins (kind, key) VALUES (?1, ?2)",
                    params![kind.as_str(), key],
                )?;
            }
        } else {
            tx.execute(
                "DELETE FROM pins WHERE kind = ?1 AND key = ?2",
                params![kind.as_str(), key],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Pins in the order the user dragged them into; pins without a saved place (pinned
    /// since) come after, oldest first.
    pub fn pinned(&self) -> anyhow::Result<Vec<(PinKind, String)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT kind, key FROM pins ORDER BY pin_order IS NULL, pin_order, seq")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (kind, key) = row?;
            if let Some(kind) = PinKind::parse(&kind) {
                out.push((kind, key));
            }
        }
        Ok(out)
    }
}

impl Store {
    /// Saves the pin order: `order` top to bottom. Pins missing from `order` lose their saved
    /// place (they follow the others in `seq` order); unknown entries are ignored.
    pub fn set_pin_order(&self, order: &[(PinKind, String)]) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("UPDATE pins SET pin_order = NULL", [])?;
        {
            let mut stmt =
                tx.prepare("UPDATE pins SET pin_order = ?1 WHERE kind = ?2 AND key = ?3")?;
            for (k, (kind, key)) in order.iter().enumerate() {
                stmt.execute(params![i64::try_from(k)?, kind.as_str(), key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    // --- Played sources ---

    /// Records that playback started from a source ("local" playlist, remote "playlist",
    /// "album" or "artist"; `key` is its route id). The play time is strictly later than every
    /// earlier one, so two plays within one clock tick keep their order. Empty `title`,
    /// `subtitle` or `art_url` keep what is stored. The table keeps the newest
    /// [`MAX_PLAYED_SOURCES`] rows and the most listened ones besides.
    pub fn touch_played_source(
        &self,
        kind: &str,
        key: &str,
        title: &str,
        subtitle: &str,
        art_url: &str,
    ) -> anyhow::Result<()> {
        if kind.len() > SOURCE_KIND_MAX || key.len() > SOURCE_KEY_MAX {
            return Ok(());
        }
        let fits = |text: &str, max: usize| if text.len() <= max { text } else { "" }.to_string();
        let (title, subtitle, art_url) = (
            fits(title, SOURCE_TEXT_MAX),
            fits(subtitle, SOURCE_TEXT_MAX),
            fits(art_url, SOURCE_ART_MAX),
        );
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let newest: Option<i64> =
            tx.query_row("SELECT MAX(played_at) FROM played_sources", [], |r| {
                r.get(0)
            })?;
        let holds_newest = tx
            .query_row(
                "SELECT played_at FROM played_sources WHERE kind = ?1 AND key = ?2",
                params![kind, key],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .is_some_and(|at| Some(at) == newest);
        let at = match newest {
            // Already the latest: it stays on top without moving the clock forward.
            Some(n) if holds_newest => n.max(now),
            Some(n) => now.max(n + 1),
            None => now,
        };
        tx.execute(
            "INSERT INTO played_sources
                 (kind, key, title, subtitle, art_url, played_at, played_real)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(kind, key) DO UPDATE SET
                 title = COALESCE(NULLIF(excluded.title, ''), title),
                 subtitle = COALESCE(NULLIF(excluded.subtitle, ''), subtitle),
                 art_url = COALESCE(NULLIF(excluded.art_url, ''), art_url),
                 played_at = excluded.played_at,
                 played_real = excluded.played_real",
            params![kind, key, title, subtitle, art_url, at, now],
        )?;
        tx.execute(
            &format!(
                "DELETE FROM played_sources WHERE (kind, key) NOT IN
                     (SELECT kind, key FROM played_sources
                      ORDER BY played_at DESC, kind, key LIMIT ?1)
                 AND (kind, key) NOT IN
                     (SELECT kind, key FROM played_sources WHERE {PLAYS_SQL} > 0
                      ORDER BY {PLAYS_SQL} DESC, played_at DESC, kind, key LIMIT ?2)"
            ),
            params![MAX_PLAYED_SOURCES, KEPT_MOST_PLAYED],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Played sources, most recent first.
    pub fn played_sources(&self) -> anyhow::Result<Vec<PlayedSource>> {
        let conn = self.conn();
        let text = |column: &str, max: usize| {
            format!("CASE WHEN length(CAST({column} AS BLOB)) <= {max} THEN {column} ELSE '' END")
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT kind, key, COALESCE({}, ''), COALESCE({}, ''), COALESCE({}, ''),
                    played_at, {PLAYS_SQL}
             FROM played_sources
             WHERE length(CAST(kind AS BLOB)) <= {SOURCE_KIND_MAX}
               AND length(CAST(key AS BLOB)) <= {SOURCE_KEY_MAX}
             ORDER BY played_at DESC, kind, key",
            text("title", SOURCE_TEXT_MAX),
            text("subtitle", SOURCE_TEXT_MAX),
            text("art_url", SOURCE_ART_MAX),
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok(PlayedSource {
                kind: r.get(0)?,
                key: r.get(1)?,
                title: r.get(2)?,
                subtitle: r.get(3)?,
                art_url: r.get(4)?,
                played_at: r.get(5)?,
                plays: u32::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// A track played from this source counted as listened to. A source that was never
    /// recorded by [`Store::touch_played_source`] gets no row.
    pub fn count_source_play(&self, kind: &str, key: &str) -> anyhow::Result<()> {
        self.conn().execute(
            &format!(
                "UPDATE played_sources SET plays = min({PLAYS_SQL} + 1, 4294967295)
                 WHERE kind = ?1 AND key = ?2"
            ),
            params![kind, key],
        )?;
        Ok(())
    }

    /// The counts the lists are ordered by: read once, then the same until
    /// [`Store::adopt_source_stats`], so a list never moves while it is looked at. Clearing the
    /// history or the statistics (also from another device) drops them at once.
    pub fn source_stats(&self) -> anyhow::Result<SourceStats> {
        let generation = self.history_generation()?;
        let kept = self.source_order.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((of, stats)) = &*kept
            && *of == generation
        {
            return Ok(stats.clone());
        }
        drop(kept);
        let stats = self.read_source_stats()?;
        self.adopt_source_stats(SourceOrder {
            generation,
            stats: stats.clone(),
        });
        Ok(stats)
    }

    /// The current counts, when they differ from the ones in use; the order changes only once
    /// they are adopted.
    pub fn pending_source_stats(&self) -> anyhow::Result<Option<SourceOrder>> {
        let generation = self.history_generation()?;
        let stats = self.read_source_stats()?;
        let kept = self.source_order.lock().unwrap_or_else(|e| e.into_inner());
        let same = kept
            .as_ref()
            .is_some_and(|(of, old)| *of == generation && *old == stats);
        Ok((!same).then_some(SourceOrder { generation, stats }))
    }

    pub fn adopt_source_stats(&self, order: SourceOrder) {
        *self.source_order.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((order.generation, order.stats));
    }

    /// Takes the current counts for the order. True when they differ from the ones in use.
    pub fn refresh_source_stats(&self) -> anyhow::Result<bool> {
        let pending = self.pending_source_stats()?;
        let changed = pending.is_some();
        if let Some(order) = pending {
            self.adopt_source_stats(order);
        }
        Ok(changed)
    }

    /// Only what the order needs is read.
    fn read_source_stats(&self) -> anyhow::Result<SourceStats> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT kind, key, {PLAYS_SQL}, played_at FROM played_sources
             WHERE length(CAST(kind AS BLOB)) <= {SOURCE_KIND_MAX}
               AND length(CAST(key AS BLOB)) <= {SOURCE_KEY_MAX}"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok((
                (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                (
                    u32::try_from(r.get::<_, i64>(2)?).unwrap_or(0),
                    r.get::<_, i64>(3)?,
                ),
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

/// `full` with the slots of the ids in `section` refilled in `section` order; ids of `section`
/// missing from `full` are dropped and every id of `full` outside `section` stays in its slot.
fn merge_sidebar_section(full: &[i64], section: &[i64]) -> Vec<i64> {
    let mut refill = section
        .iter()
        .copied()
        .filter(|id| full.contains(id))
        .collect::<Vec<_>>()
        .into_iter();
    let mut out = full.to_vec();
    for slot in out.iter_mut().filter(|id| section.contains(id)) {
        if let Some(id) = refill.next() {
            *slot = id;
        }
    }
    out
}

/// Inserts a playlist row on `conn` (a plain connection or an open transaction).
pub(crate) fn create_playlist_in(
    conn: &rusqlite::Connection,
    name: &str,
    folder: Option<i64>,
    now: i64,
) -> anyhow::Result<i64> {
    conn.execute(
        "INSERT INTO playlists (name, folder, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
        params![name, folder, now],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Appends `tracks` to playlist `id` inside the caller's transaction.
pub(crate) fn add_to_playlist_in(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    tracks: &[Track],
    now: i64,
) -> anyhow::Result<std::ops::Range<i64>> {
    add_entries_with_uids_in(tx, id, tracks, None, now)
}

/// [`add_to_playlist_in`] that keeps the given entry ids (`uids[k]` for `tracks[k]`; `None` or a
/// missing id lets the insert trigger make a fresh one). Used when a snapshot is restored.
pub(crate) fn add_entries_with_uids_in(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    tracks: &[Track],
    uids: Option<&[Option<String>]>,
    now: i64,
) -> anyhow::Result<std::ops::Range<i64>> {
    let exists: Option<i64> = tx
        .query_row("SELECT 1 FROM playlists WHERE id = ?1", params![id], |r| {
            r.get(0)
        })
        .optional()?;
    if exists.is_none() {
        bail!("liste bulunamadı: {id}");
    }
    // List history: several tracks at once (import, sync, drag and drop) always save a
    // snapshot first, a single one only the first edit of the day.
    auto_snapshot_in(
        tx,
        id,
        now,
        (tracks.len() > 1).then_some(SnapshotReason::BulkAdd),
    )?;
    let min_start: i64 = tx.query_row(
        "SELECT COALESCE(MAX(position) + 1, 0) FROM playlist_tracks WHERE playlist_id = ?1",
        params![id],
        |r| r.get(0),
    )?;
    let key = playlist_next_position_key(id);
    let start = tx
        .query_row("SELECT value FROM settings WHERE key = ?1", [&key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0)
        .max(min_start);
    let next = start
        .checked_add(i64::try_from(tracks.len())?)
        .context("liste konumu sınırı aşıldı")?;
    for (offset, t) in tracks.iter().enumerate() {
        let pos = start + offset as i64;
        let uid = uids.and_then(|u| u.get(offset)).and_then(|u| u.as_deref());
        tx.execute(
            "INSERT INTO playlist_tracks
                 (playlist_id, position, provider, id, json, added_at, entry_uid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6,
                 CASE WHEN EXISTS (SELECT 1 FROM playlist_tracks
                                   WHERE playlist_id = ?1 AND entry_uid = ?7)
                      THEN NULL ELSE ?7 END)",
            params![
                id,
                pos,
                t.provider,
                t.id,
                serde_json::to_string(t)?,
                now,
                uid
            ],
        )?;
        clear_yt_removed(tx, id, &t.provider, &t.id)?;
    }
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, next.to_string()],
    )?;
    tx.execute(
        "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    Ok(start..next)
}

// ---- helpers of the shared-account host (`library_ops.rs`) ------------------------------------
//
// Everything below takes the caller's open transaction and never calls a `Store` method: the
// host's write store may share its connection (and mutex) with the main store, so a nested
// `Store` call inside a transaction would deadlock.

/// Likes `track` (kept in place when already liked). True when a row was added.
pub(crate) fn like_in(
    tx: &rusqlite::Transaction<'_>,
    track: &Track,
    now: i64,
) -> anyhow::Result<bool> {
    let n = tx
        .prepare_cached(
            "INSERT OR IGNORE INTO liked (provider, id, json, liked_at) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![
            track.provider,
            track.id,
            serde_json::to_string(track)?,
            now
        ])?;
    Ok(n == 1)
}

/// Removes a like. True when a row was removed.
pub(crate) fn unlike_in(
    tx: &rusqlite::Transaction<'_>,
    provider: &str,
    id: &str,
) -> anyhow::Result<bool> {
    let n = tx
        .prepare_cached("DELETE FROM liked WHERE provider = ?1 AND id = ?2")?
        .execute(params![provider, id])?;
    Ok(n > 0)
}

/// The local row id of the playlist a receiver knows as `public_id`.
pub(crate) fn playlist_by_public_in(
    tx: &rusqlite::Transaction<'_>,
    public_id: &str,
) -> anyhow::Result<Option<i64>> {
    Ok(tx
        .query_row(
            "SELECT id FROM playlists WHERE public_id = ?1",
            [public_id],
            |r| r.get(0),
        )
        .optional()?)
}

/// Whether the playlist holds a row of this track.
pub(crate) fn playlist_has_track_in(
    tx: &rusqlite::Transaction<'_>,
    playlist_id: i64,
    provider: &str,
    id: &str,
) -> anyhow::Result<bool> {
    Ok(tx
        .query_row(
            "SELECT 1 FROM playlist_tracks WHERE playlist_id = ?1 AND provider = ?2 AND id = ?3",
            params![playlist_id, provider, id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Appends `items` (`entry_uid`, track) to the end of the playlist. The entry id is unique per
/// playlist: an item whose id is already there is skipped (the narrow conflict target means a
/// clash on the position key is never swallowed). Returns `(added, skipped)`. `bulk` is the
/// snapshot reason the caller wants taken first (`None`: only the once-a-day one).
pub(crate) fn insert_entries_at_end_in(
    tx: &rusqlite::Transaction<'_>,
    playlist_id: i64,
    items: &[(String, Track)],
    bulk: Option<SnapshotReason>,
    now: i64,
) -> anyhow::Result<(u32, u32)> {
    auto_snapshot_in(tx, playlist_id, now, bulk)?;
    let min_start: i64 = tx.query_row(
        "SELECT COALESCE(MAX(position) + 1, 0) FROM playlist_tracks WHERE playlist_id = ?1",
        params![playlist_id],
        |r| r.get(0),
    )?;
    let key = playlist_next_position_key(playlist_id);
    let start = tx
        .query_row("SELECT value FROM settings WHERE key = ?1", [&key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0)
        .max(min_start);
    let mut next = start;
    let (mut added, mut skipped) = (0u32, 0u32);
    for (uid, t) in items {
        let n = tx.execute(
            "INSERT INTO playlist_tracks
                 (playlist_id, position, provider, id, json, added_at, entry_uid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(playlist_id, entry_uid) WHERE entry_uid IS NOT NULL DO NOTHING",
            params![
                playlist_id,
                next,
                t.provider,
                t.id,
                serde_json::to_string(t)?,
                now,
                uid
            ],
        )?;
        if n == 1 {
            next += 1;
            added += 1;
            clear_yt_removed(tx, playlist_id, &t.provider, &t.id)?;
        } else {
            skipped += 1;
        }
    }
    if added > 0 {
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, next.to_string()],
        )?;
        tx.execute(
            "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
            params![now, playlist_id],
        )?;
    }
    Ok((added, skipped))
}

/// Deletes a playlist and what hangs on it (pins, settings, smart shuffle) inside the caller's
/// transaction. Never calls a `Store` method.
pub(crate) fn delete_playlist_in(tx: &rusqlite::Transaction<'_>, id: i64) -> anyhow::Result<()> {
    tx.execute("DELETE FROM playlists WHERE id = ?1", params![id])?;
    tx.execute(
        "DELETE FROM pins WHERE kind = 'playlist' AND key = ?1",
        params![id.to_string()],
    )?;
    tx.execute(
        "DELETE FROM settings WHERE key IN (?1, ?2, ?3)",
        params![
            playlist_next_position_key(id),
            format!("playlist.sort.{id}"),
            crate::list_tools::resume_key_of(id)
        ],
    )?;
    tx.execute(
        "DELETE FROM smart_shuffle WHERE playlist_key = ?1",
        params![format!("local:{id}")],
    )?;
    Ok(())
}

/// Inserts a playlist row whose `public_id` is given (a phone's `client_uid`, or the id a
/// restored playlist had).
pub(crate) fn create_playlist_with_id_in(
    conn: &rusqlite::Connection,
    name: &str,
    public_id: &str,
    now: i64,
) -> anyhow::Result<i64> {
    conn.execute(
        "INSERT INTO playlists (name, folder, created_at, updated_at, public_id)
         VALUES (?1, NULL, ?2, ?2, ?3)",
        params![name, now, public_id],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Next free position of a playlist (monotonic: never reuses the slot of a removed row).
fn next_position_in(tx: &rusqlite::Transaction<'_>, playlist_id: i64) -> anyhow::Result<i64> {
    let min_start: i64 = tx.query_row(
        "SELECT COALESCE(MAX(position) + 1, 0) FROM playlist_tracks WHERE playlist_id = ?1",
        params![playlist_id],
        |r| r.get(0),
    )?;
    let key = playlist_next_position_key(playlist_id);
    Ok(tx
        .query_row("SELECT value FROM settings WHERE key = ?1", [&key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0)
        .max(min_start))
}

fn set_next_position_in(
    tx: &rusqlite::Transaction<'_>,
    playlist_id: i64,
    next: i64,
) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![playlist_next_position_key(playlist_id), next.to_string()],
    )?;
    Ok(())
}

/// Inserts `items` (`entry_uid`, track) at `anchor`. `End` appends; `Start` and `After` open a
/// gap (rows behind it move by the item count, in two passes so no step collides with the
/// `(playlist, position)` key). An `After` whose entry is gone falls back to the end, the
/// deterministic answer for an anchor that was deleted meanwhile. Items whose entry id is
/// already in the list are skipped (the narrow conflict target never swallows a position
/// clash). Returns `(added, skipped)`.
pub(crate) fn insert_entries_at_in(
    tx: &rusqlite::Transaction<'_>,
    playlist_id: i64,
    items: &[(String, Track)],
    anchor: &crate::library_ops::Anchor,
    bulk: Option<SnapshotReason>,
    now: i64,
) -> anyhow::Result<(u32, u32)> {
    use crate::library_ops::Anchor;
    // Where the gap opens: rows with a position above `after` move.
    let after: Option<i64> = match anchor {
        Anchor::End => None,
        Anchor::Start => Some(-1),
        Anchor::After { entry_uid } => tx
            .query_row(
                "SELECT position FROM playlist_tracks WHERE playlist_id = ?1 AND entry_uid = ?2",
                params![playlist_id, entry_uid],
                |r| r.get(0),
            )
            .optional()?,
    };
    let Some(after) = after else {
        return insert_entries_at_end_in(tx, playlist_id, items, bulk, now);
    };
    auto_snapshot_in(tx, playlist_id, now, bulk)?;
    let mut fresh: Vec<&(String, Track)> = Vec::new();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut skipped = 0u32;
    for it in items {
        let exists = tx
            .query_row(
                "SELECT 1 FROM playlist_tracks WHERE playlist_id = ?1 AND entry_uid = ?2",
                params![playlist_id, it.0],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        // The same id twice in one op counts once (the second is skipped like an existing one).
        if exists || !seen.insert(it.0.as_str()) {
            skipped += 1;
        } else {
            fresh.push(it);
        }
    }
    if fresh.is_empty() {
        return Ok((0, skipped));
    }
    let k = i64::try_from(fresh.len())?;
    tx.execute(
        "UPDATE playlist_tracks SET position = -position - 1
         WHERE playlist_id = ?1 AND position > ?2",
        params![playlist_id, after],
    )?;
    tx.execute(
        "UPDATE playlist_tracks SET position = -position - 1 + ?2
         WHERE playlist_id = ?1 AND position < 0",
        params![playlist_id, k],
    )?;
    for (i, (uid, t)) in fresh.iter().enumerate() {
        tx.execute(
            "INSERT INTO playlist_tracks
                 (playlist_id, position, provider, id, json, added_at, entry_uid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                playlist_id,
                after + 1 + i as i64,
                t.provider,
                t.id,
                serde_json::to_string(t)?,
                now,
                uid
            ],
        )?;
        clear_yt_removed(tx, playlist_id, &t.provider, &t.id)?;
    }
    let top: i64 = tx.query_row(
        "SELECT COALESCE(MAX(position) + 1, 0) FROM playlist_tracks WHERE playlist_id = ?1",
        params![playlist_id],
        |r| r.get(0),
    )?;
    let next = next_position_in(tx, playlist_id)?.max(top);
    set_next_position_in(tx, playlist_id, next)?;
    tx.execute(
        "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
        params![now, playlist_id],
    )?;
    Ok((fresh.len() as u32, skipped))
}

/// What [`move_entry_in`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryMove {
    Moved,
    /// The entry already is where the anchor puts it.
    InPlace,
    /// No entry has this id in this playlist.
    Missing,
}

/// Moves one entry (by id) to the anchor. Only the rows between the old and the new place get
/// new positions (negative intermediate step, like [`reorder_playlist_in`]). An `After` whose
/// entry is gone means the end of the list.
pub(crate) fn move_entry_in(
    tx: &rusqlite::Transaction<'_>,
    playlist_id: i64,
    entry_uid: &str,
    anchor: &crate::library_ops::Anchor,
    now: i64,
) -> anyhow::Result<EntryMove> {
    use crate::library_ops::Anchor;
    let rows: Vec<(i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT position, entry_uid FROM playlist_tracks
             WHERE playlist_id = ?1 AND entry_uid IS NOT NULL ORDER BY position",
        )?;
        stmt.query_map([playlist_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?
    };
    let Some(from) = rows.iter().position(|(_, u)| u == entry_uid) else {
        return Ok(EntryMove::Missing);
    };
    // uid -> old position: the changed rows below look their old slot up in O(1) (a nested
    // scan made one end-to-end move of a long list quadratic under the write lock).
    let old_pos: std::collections::HashMap<&str, i64> =
        rows.iter().map(|(p, u)| (u.as_str(), *p)).collect();
    let mut order: Vec<&str> = rows.iter().map(|(_, u)| u.as_str()).collect();
    let moving = order.remove(from);
    let to = match anchor {
        Anchor::Start => 0,
        Anchor::End => order.len(),
        Anchor::After { entry_uid: a } => {
            if a == entry_uid {
                return Ok(EntryMove::InPlace);
            }
            order
                .iter()
                .position(|u| u == a)
                .map_or(order.len(), |i| i + 1)
        }
    };
    order.insert(to, moving);
    // Row k of the new order takes the k-th old position; only the rows that differ change.
    let changed: Vec<(&str, i64, i64)> = order
        .iter()
        .zip(&rows)
        .filter(|(new_uid, (_, old_uid))| *new_uid != old_uid)
        .map(|(new_uid, (pos, _))| (*new_uid, old_pos.get(new_uid).copied().unwrap_or(0), *pos))
        .collect();
    if changed.is_empty() {
        return Ok(EntryMove::InPlace);
    }
    auto_snapshot_in(tx, playlist_id, now, None)?;
    {
        let mut update = tx.prepare(
            "UPDATE playlist_tracks SET position = ?3
             WHERE playlist_id = ?1 AND entry_uid = ?2",
        )?;
        for (uid, old_pos, _) in &changed {
            update.execute(params![playlist_id, uid, -old_pos - 1])?;
        }
        for (uid, _, new_pos) in &changed {
            update.execute(params![playlist_id, uid, new_pos])?;
        }
    }
    tx.execute(
        "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
        params![now, playlist_id],
    )?;
    Ok(EntryMove::Moved)
}

/// What [`remove_entry_by_uid_in`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EntryRemoval {
    /// The entry was removed (it held this track).
    Removed { provider: String, id: String },
    /// No entry has this id in this playlist.
    Missing,
}

/// Removes exactly the entry with this id (never "another copy of the same track"). `snapshot`
/// asks for a snapshot first, taken only when a row is really about to go.
pub(crate) fn remove_entry_by_uid_in(
    tx: &rusqlite::Transaction<'_>,
    playlist_id: i64,
    entry_uid: &str,
    snapshot: Option<SnapshotReason>,
    now: i64,
) -> anyhow::Result<EntryRemoval> {
    let found: Option<(i64, String, String)> = tx
        .query_row(
            "SELECT position, provider, id FROM playlist_tracks
             WHERE playlist_id = ?1 AND entry_uid = ?2",
            params![playlist_id, entry_uid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((position, provider, id)) = found else {
        return Ok(EntryRemoval::Missing);
    };
    if let Some(reason) = snapshot {
        crate::list_tools::snapshot_in(tx, playlist_id, now, reason)?;
    }
    preserve_next_position(tx, playlist_id)?;
    tx.execute(
        "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND position = ?2",
        params![playlist_id, position],
    )?;
    record_yt_removed(tx, playlist_id, &[(provider.clone(), id.clone())])?;
    tx.execute(
        "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
        params![now, playlist_id],
    )?;
    Ok(EntryRemoval::Removed { provider, id })
}

/// Remembers tracks the user took out of `playlist_id` when it is a local copy of an
/// imported YouTube playlist, so the next transfer does not add them again. A track that
/// is still in the list (a duplicate) is not recorded.
pub(crate) fn record_yt_removed(
    tx: &rusqlite::Transaction<'_>,
    playlist_id: i64,
    keys: &[(String, String)],
) -> anyhow::Result<()> {
    for (provider, video_id) in keys {
        tx.execute(
            "INSERT OR IGNORE INTO yt_playlist_removed (playlist_id, provider, video_id)
             SELECT ?1, ?2, ?3
             WHERE EXISTS (SELECT 1 FROM yt_playlist_map WHERE playlist_id = ?1)
               AND NOT EXISTS (SELECT 1 FROM playlist_tracks
                               WHERE playlist_id = ?1 AND provider = ?2 AND id = ?3)",
            params![playlist_id, provider, video_id],
        )?;
    }
    Ok(())
}

/// The user put the track back: a later transfer may treat it as any other.
fn clear_yt_removed(
    tx: &rusqlite::Transaction<'_>,
    playlist_id: i64,
    provider: &str,
    video_id: &str,
) -> anyhow::Result<()> {
    tx.execute(
        "DELETE FROM yt_playlist_removed
         WHERE playlist_id = ?1 AND provider = ?2 AND video_id = ?3",
        params![playlist_id, provider, video_id],
    )?;
    Ok(())
}

#[cfg(test)]
mod played_source_limits {
    use crate::Store;

    #[test]
    fn a_damaged_row_reads_within_limits_and_never_wraps() {
        let s = Store::open_in_memory().unwrap();
        s.touch_played_source("album", "a", "Ad", "", "").unwrap();
        let put = |sql: &str| {
            s.conn().execute(sql, []).unwrap();
        };
        put("UPDATE played_sources SET plays = 4294967295");
        s.count_source_play("album", "a").unwrap();
        assert_eq!(s.played_sources().unwrap()[0].plays, u32::MAX);
        put("UPDATE played_sources SET plays = 9223372036854775807");
        s.count_source_play("album", "a").unwrap();
        assert_eq!(s.played_sources().unwrap()[0].plays, u32::MAX);
        put("UPDATE played_sources SET plays = -5, art_url = hex(zeroblob(100000))");
        let row = &s.played_sources().unwrap()[0];
        assert_eq!((row.plays, row.art_url.as_str()), (0, ""));
    }
}
