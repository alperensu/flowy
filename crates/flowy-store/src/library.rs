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
    Liked,
    Album,
    Artist,
}

impl PinKind {
    fn as_str(self) -> &'static str {
        match self {
            PinKind::Playlist => "playlist",
            PinKind::Liked => "liked",
            PinKind::Album => "album",
            PinKind::Artist => "artist",
        }
    }

    fn parse(s: &str) -> Option<PinKind> {
        Some(match s {
            "playlist" => PinKind::Playlist,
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
}

pub(crate) fn track_from_json(json: String) -> rusqlite::Result<Track> {
    serde_json::from_str(&json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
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

    pub fn liked(&self) -> anyhow::Result<Vec<Track>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT json FROM liked ORDER BY seq DESC")?;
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

    pub fn rename_playlist(&self, id: i64, name: &str) -> anyhow::Result<()> {
        let now = self.now();
        let n = self.conn().execute(
            "UPDATE playlists SET name = ?1, updated_at = ?2 WHERE id = ?3",
            params![name, now, id],
        )?;
        if n == 0 {
            bail!("liste bulunamadı: {id}");
        }
        Ok(())
    }

    pub fn delete_playlist(&self, id: i64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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

    /// Like [`Store::add_to_playlist`], and returns the positions given to the new rows (in
    /// `tracks` order), so the addition can be undone with [`Store::remove_playlist_entries`].
    pub fn append_to_playlist(&self, id: i64, tracks: &[Track]) -> anyhow::Result<Vec<i64>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let positions = add_to_playlist_in(&tx, id, tracks, now)?;
        tx.commit()?;
        Ok(positions.collect())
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
        auto_snapshot_in(&tx, id, now, None)?;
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
        tx.commit()?;
        Ok(())
    }

    pub fn remove_from_playlist(&self, id: i64, position: usize) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        auto_snapshot_in(&tx, id, now, None)?;
        preserve_next_position(&tx, id)?;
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
        record_yt_removed(&tx, id, &[gone])?;
        tx.execute(
            "UPDATE playlists SET updated_at = ?1 WHERE id = ?2",
            params![now, id],
        )?;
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
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT position, json, added_at FROM playlist_tracks
             WHERE playlist_id = ?1 ORDER BY position",
        )?;
        let rows = stmt.query_map([id], |r| {
            Ok(PlaylistEntry {
                position: r.get(0)?,
                track: track_from_json(r.get(1)?)?,
                added_at: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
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

    /// Positions are stable insertion keys. Removal and undo each commit as one transaction.
    /// Removing several tracks first saves a snapshot (list history).
    pub fn remove_playlist_entries(
        &self,
        id: i64,
        positions: &[i64],
        expected_positions: Option<&[i64]>,
    ) -> anyhow::Result<Vec<PlaylistEntry>> {
        self.remove_entries_as(id, positions, expected_positions, None)
    }

    /// [`Store::remove_playlist_entries`] with the snapshot reason fixed by the caller
    /// (`None`: several tracks save a snapshot, one track the once-a-day one).
    pub(crate) fn remove_entries_as(
        &self,
        id: i64,
        positions: &[i64],
        expected_positions: Option<&[i64]>,
        reason: Option<SnapshotReason>,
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
        let bulk = reason.or((positions.len() > 1).then_some(SnapshotReason::MultiRemove));
        auto_snapshot_in(&tx, id, now, bulk)?;
        preserve_next_position(&tx, id)?;
        let mut removed = Vec::with_capacity(positions.len());
        {
            let mut delete = tx.prepare(
                "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND position = ?2 RETURNING json, added_at",
            )?;
            for &position in positions {
                let (track, added_at) = delete.query_row(params![id, position], |r| {
                    Ok((track_from_json(r.get(0)?)?, r.get(1)?))
                })?;
                removed.push(PlaylistEntry {
                    position,
                    track,
                    added_at,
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
        } in entries
        {
            tx.execute(
                "INSERT INTO playlist_tracks (playlist_id, position, provider, id, json, added_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id,
                    position,
                    track.provider,
                    track.id,
                    serde_json::to_string(track)?,
                    added_at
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
        let actual = {
            let mut stmt = tx.prepare("SELECT position, json, added_at FROM playlist_tracks WHERE playlist_id=?1 ORDER BY position")?;
            stmt.query_map([id], |r| {
                Ok(PlaylistEntry {
                    position: r.get(0)?,
                    track: track_from_json(r.get(1)?)?,
                    added_at: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        if !exists || actual != expected {
            bail!("liste değişti: {id}");
        }
        auto_snapshot_in(&tx, id, now, None)?;
        preserve_next_position(&tx, id)?;
        let gone: Vec<_> = actual
            .iter()
            .filter(|e| {
                !wanted
                    .iter()
                    .any(|w| w.track.provider == e.track.provider && w.track.id == e.track.id)
            })
            .map(|e| (e.track.provider.clone(), e.track.id.clone()))
            .collect();
        tx.execute("DELETE FROM playlist_tracks WHERE playlist_id=?1", [id])?;
        record_yt_removed(&tx, id, &gone)?;
        for e in wanted {
            tx.execute("INSERT INTO playlist_tracks (playlist_id, position, provider, id, json, added_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, e.position, e.track.provider, e.track.id, serde_json::to_string(&e.track)?, e.added_at])?;
            clear_yt_removed(&tx, id, &e.track.provider, &e.track.id)?;
        }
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
             FROM playlists p ORDER BY {order}"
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
    /// [`MAX_PLAYED_SOURCES`] rows.
    pub fn touch_played_source(
        &self,
        kind: &str,
        key: &str,
        title: &str,
        subtitle: &str,
        art_url: &str,
    ) -> anyhow::Result<()> {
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
            "INSERT INTO played_sources (kind, key, title, subtitle, art_url, played_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(kind, key) DO UPDATE SET
                 title = COALESCE(NULLIF(excluded.title, ''), title),
                 subtitle = COALESCE(NULLIF(excluded.subtitle, ''), subtitle),
                 art_url = COALESCE(NULLIF(excluded.art_url, ''), art_url),
                 played_at = excluded.played_at",
            params![kind, key, title, subtitle, art_url, at],
        )?;
        tx.execute(
            "DELETE FROM played_sources WHERE (kind, key) NOT IN
                 (SELECT kind, key FROM played_sources
                  ORDER BY played_at DESC, kind, key LIMIT ?1)",
            params![MAX_PLAYED_SOURCES],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Played sources, most recent first.
    pub fn played_sources(&self) -> anyhow::Result<Vec<PlayedSource>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT kind, key, COALESCE(title, ''), COALESCE(subtitle, ''),
                    COALESCE(art_url, ''), played_at
             FROM played_sources ORDER BY played_at DESC, kind, key",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(PlayedSource {
                kind: r.get(0)?,
                key: r.get(1)?,
                title: r.get(2)?,
                subtitle: r.get(3)?,
                art_url: r.get(4)?,
                played_at: r.get(5)?,
            })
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
        tx.execute(
            "INSERT INTO playlist_tracks (playlist_id, position, provider, id, json, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, pos, t.provider, t.id, serde_json::to_string(t)?, now],
        )?;
        clear_yt_removed(tx, id, &t.provider, &t.id)?;
        tx.execute("DELETE FROM auto_download_skipped WHERE provider = ?1 AND track_id = ?2 AND EXISTS (SELECT 1 FROM playlists WHERE id = ?3 AND auto_download = 1)", params![t.provider, t.id, id])?;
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
