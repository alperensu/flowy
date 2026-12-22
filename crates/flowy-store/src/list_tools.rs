//! Playlist power tools. Nothing here runs until the user asks for it, except the automatic
//! snapshots (a safety net that costs one row per bulk change):
//!
//! * duplicate groups (`find_duplicate_groups`),
//! * list history: snapshots before bulk changes and at most once a day on edits,
//! * set operations over two playlists (the sources are never modified),
//! * a playlist built from what was listened to in a range,
//! * the "continue where you left off" point of long playlists.

use std::collections::{HashMap, HashSet};

use anyhow::bail;
use flowy_plugin_api::{AlbumRef, ArtistRef, Track};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::Store;
use crate::library::{
    PlaylistEntry, add_entries_with_uids_in, add_to_playlist_in, create_playlist_in,
    preserve_next_position, record_yt_removed, track_from_json,
};
use crate::stats::{StatsPreset, StatsRange};
use crate::taste::normalize_name;

/// Snapshots kept per playlist.
pub const SNAPSHOTS_PER_PLAYLIST: usize = 20;
/// Snapshot rows kept in the whole database (oldest go first).
pub const SNAPSHOTS_TOTAL: usize = 400;
/// Snapshot payload kept in the whole database, in bytes (oldest go first).
pub const SNAPSHOTS_MAX_BYTES: i64 = 64 * 1024 * 1024;
/// Snapshots taken before a remote (phone) edit have their own budget: they are exempt from the
/// normal FIFO caps above so a burst of ordinary edits can never push them out.
pub const REMOTE_SNAPSHOTS_PER_PLAYLIST: usize = 20;
pub const REMOTE_SNAPSHOTS_TOTAL: usize = 100;
/// Hard byte cap of the remote budget.
pub const REMOTE_SNAPSHOTS_MAX_BYTES: i64 = 32 * 1024 * 1024;
/// A remote snapshot younger than this is never evicted by the row caps (seconds).
pub const REMOTE_SNAPSHOT_MIN_KEEP_SECS: i64 = 14 * 86_400;
/// An edit takes a snapshot only when the newest one is at least this old (seconds).
pub const SNAPSHOT_EDIT_INTERVAL_SECS: i64 = 86_400;
/// Two tracks with the same title and main artist are one track when their lengths are this
/// close (milliseconds). A length missing on either side does not tell them apart.
pub const DUPLICATE_DURATION_TOLERANCE_MS: u64 = 3_000;
/// Playlists shorter than this do not remember where playback stopped.
pub const RESUME_MIN_TRACKS: usize = 30;
/// Most tracks a playlist built from the listening history gets.
pub const HISTORY_PLAYLIST_MAX: usize = 1_000;

// ---- duplicates ---------------------------------------------------------------------------

/// Tracks of a playlist that are the same song; `entries` is in list order and its first
/// element is the one kept by default.
#[derive(Debug, Clone, PartialEq)]
pub struct DuplicateGroup {
    pub entries: Vec<PlaylistEntry>,
}

/// What the duplicate rules compare about one track.
struct TrackKey {
    id: Option<(String, String)>,
    meta: Option<(String, String)>,
    duration_ms: Option<u64>,
}

impl TrackKey {
    fn new(track: &Track) -> TrackKey {
        let title = normalize_name(&track.title);
        let artist = track
            .artists
            .first()
            .map(|a| normalize_name(&a.name))
            .unwrap_or_default();
        TrackKey {
            id: (!track.id.is_empty()).then(|| (track.provider.clone(), track.id.clone())),
            meta: (!title.is_empty() && !artist.is_empty()).then_some((title, artist)),
            duration_ms: track.duration_ms.filter(|&d| d > 0),
        }
    }
}

fn durations_close(a: Option<u64>, b: Option<u64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.abs_diff(b) <= DUPLICATE_DURATION_TOLERANCE_MS,
        _ => true,
    }
}

/// Finds out whether a track equals one already seen: same `(provider, id)`, or same
/// normalized title and main artist with lengths within the tolerance.
#[derive(Default)]
struct SeenIndex {
    ids: HashSet<(String, String)>,
    meta: HashMap<(String, String), Vec<Option<u64>>>,
}

impl SeenIndex {
    fn contains(&self, key: &TrackKey) -> bool {
        key.id.as_ref().is_some_and(|k| self.ids.contains(k))
            || key.meta.as_ref().is_some_and(|k| {
                self.meta
                    .get(k)
                    .is_some_and(|d| d.iter().any(|&d| durations_close(d, key.duration_ms)))
            })
    }

    fn insert(&mut self, key: TrackKey) {
        self.ids.extend(key.id);
        if let Some(k) = key.meta {
            self.meta.entry(k).or_default().push(key.duration_ms);
        }
    }
}

/// Groups of tracks that are the same song, in list order, each with at least two members.
/// A track joins a group only through a direct match with one of its members.
pub fn find_duplicate_groups(entries: &[PlaylistEntry]) -> Vec<DuplicateGroup> {
    struct Group {
        idx: SeenIndex,
        entries: Vec<PlaylistEntry>,
    }
    let mut ordered: Vec<&PlaylistEntry> = entries.iter().collect();
    ordered.sort_by_key(|e| e.position);
    let mut groups: Vec<Group> = Vec::new();
    let mut by_id: HashMap<(String, String), usize> = HashMap::new();
    let mut by_meta: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for entry in ordered {
        let key = TrackKey::new(&entry.track);
        let found = key
            .id
            .as_ref()
            .and_then(|k| by_id.get(k).copied())
            .or_else(|| {
                key.meta.as_ref().and_then(|k| {
                    by_meta
                        .get(k)
                        .into_iter()
                        .flatten()
                        .copied()
                        .find(|&g| groups[g].idx.contains(&key))
                })
            });
        let g = found.unwrap_or_else(|| {
            groups.push(Group {
                idx: SeenIndex::default(),
                entries: Vec::new(),
            });
            groups.len() - 1
        });
        if let Some(k) = &key.id {
            by_id.entry(k.clone()).or_insert(g);
        }
        if let Some(k) = &key.meta {
            let list = by_meta.entry(k.clone()).or_default();
            if !list.contains(&g) {
                list.push(g);
            }
        }
        groups[g].idx.insert(key);
        groups[g].entries.push(entry.clone());
    }
    groups
        .into_iter()
        .filter(|g| g.entries.len() > 1)
        .map(|g| DuplicateGroup { entries: g.entries })
        .collect()
}

/// A scan of one playlist: the groups and every position the playlist held when it ran
/// (passed back to the removal so a changed list is noticed).
#[derive(Debug, Clone, PartialEq)]
pub struct DuplicateScan {
    pub groups: Vec<DuplicateGroup>,
    pub positions: Vec<i64>,
}

// ---- set operations -----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOp {
    /// Everything in either list, each song once.
    Union,
    /// Songs in both lists.
    Intersection,
    /// Songs of the first list that the second does not have.
    Difference,
}

/// `a` combined with `b` per `op`, in `a` then `b` order, each song once. Songs are compared
/// like duplicates are (same id, or same title and main artist with close lengths).
pub fn set_operation(a: &[Track], b: &[Track], op: SetOp) -> Vec<Track> {
    let mut other = SeenIndex::default();
    if op != SetOp::Union {
        for t in b {
            other.insert(TrackKey::new(t));
        }
    }
    let mut seen = SeenIndex::default();
    let mut out = Vec::new();
    let sources: &[&[Track]] = if op == SetOp::Union { &[a, b] } else { &[a] };
    for list in sources {
        for t in *list {
            let key = TrackKey::new(t);
            let wanted = match op {
                SetOp::Union => true,
                SetOp::Intersection => other.contains(&key),
                SetOp::Difference => !other.contains(&key),
            };
            if wanted && !seen.contains(&key) {
                seen.insert(key);
                out.push(t.clone());
            }
        }
    }
    out
}

// ---- snapshots ----------------------------------------------------------------------------

/// Why a snapshot was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotReason {
    /// Several tracks were added at once (import, sync, drag and drop).
    BulkAdd,
    /// Several tracks were removed at once.
    MultiRemove,
    /// Duplicate cleanup.
    Duplicates,
    /// Before a snapshot was restored.
    Restore,
    /// First edit of the day.
    Daily,
    /// Before a paired device removed an entry (its own budget, see `prune_snapshots`).
    RemoteEdit,
}

impl SnapshotReason {
    pub fn as_str(self) -> &'static str {
        match self {
            SnapshotReason::BulkAdd => "bulk_add",
            SnapshotReason::MultiRemove => "multi_remove",
            SnapshotReason::Duplicates => "duplicates",
            SnapshotReason::Restore => "restore",
            SnapshotReason::Daily => "daily",
            SnapshotReason::RemoteEdit => "remote_edit",
        }
    }

    pub fn parse(s: &str) -> SnapshotReason {
        match s {
            "bulk_add" => SnapshotReason::BulkAdd,
            "multi_remove" => SnapshotReason::MultiRemove,
            "duplicates" => SnapshotReason::Duplicates,
            "restore" => SnapshotReason::Restore,
            "remote_edit" => SnapshotReason::RemoteEdit,
            _ => SnapshotReason::Daily,
        }
    }
}

/// One saved state of a playlist, compared with the playlist as it is now.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotInfo {
    pub id: i64,
    /// Unix seconds.
    pub taken_at: i64,
    pub reason: SnapshotReason,
    pub track_count: usize,
    /// Songs restoring would bring back (in the snapshot, not in the playlist now).
    pub added: usize,
    /// Songs restoring would take out (in the playlist now, not in the snapshot).
    pub removed: usize,
}

#[derive(Deserialize)]
struct IdOnly {
    provider: String,
    id: String,
}

pub(crate) fn current_json(tx: &rusqlite::Connection, id: i64) -> rusqlite::Result<Vec<String>> {
    let mut stmt =
        tx.prepare("SELECT json FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position")?;
    stmt.query_map([id], |r| r.get::<_, String>(0))?.collect()
}

/// The entry ids in list order (`null` where a row has none), as a JSON array.
pub(crate) fn current_uids_json(tx: &rusqlite::Connection, id: i64) -> rusqlite::Result<String> {
    let mut stmt = tx.prepare(
        "SELECT entry_uid FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position",
    )?;
    let uids: Vec<Option<String>> = stmt
        .query_map([id], |r| r.get::<_, Option<String>>(0))?
        .collect::<Result<_, _>>()?;
    Ok(serde_json::to_string(&uids).unwrap_or_else(|_| "[]".into()))
}

/// Saves the playlist as it is now. Nothing is saved for an empty playlist (`None`) or when
/// the newest snapshot already holds exactly this content (that row is returned). Otherwise
/// the id of the new row. The flag tells whether a row was added.
pub(crate) fn snapshot_in(
    tx: &rusqlite::Connection,
    id: i64,
    now: i64,
    reason: SnapshotReason,
) -> anyhow::Result<Option<(i64, bool)>> {
    let rows = current_json(tx, id)?;
    if rows.is_empty() {
        return Ok(None);
    }
    let payload = format!("[{}]", rows.join(","));
    let latest: Option<(i64, String)> = tx
        .query_row(
            "SELECT id, tracks_json FROM playlist_snapshots WHERE playlist_id = ?1
             ORDER BY id DESC LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((latest_id, json)) = latest
        && json == payload
    {
        return Ok(Some((latest_id, false)));
    }
    let uids = current_uids_json(tx, id)?;
    tx.execute(
        "INSERT INTO playlist_snapshots
             (playlist_id, taken_at, reason, track_count, tracks_json, entry_uids_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, now, reason.as_str(), rows.len() as i64, payload, uids],
    )?;
    let row = tx.last_insert_rowid();
    prune_snapshots(tx, id, now)?;
    Ok(Some((row, true)))
}

/// The automatic snapshot taken before a change: always for a bulk change, otherwise only
/// when the newest snapshot is a day old or missing.
pub(crate) fn auto_snapshot_in(
    tx: &rusqlite::Connection,
    id: i64,
    now: i64,
    bulk: Option<SnapshotReason>,
) -> anyhow::Result<()> {
    if let Some(reason) = bulk {
        snapshot_in(tx, id, now, reason)?;
        return Ok(());
    }
    let newest: Option<i64> = tx.query_row(
        "SELECT MAX(taken_at) FROM playlist_snapshots WHERE playlist_id = ?1",
        [id],
        |r| r.get(0),
    )?;
    if newest.is_none_or(|t| now.saturating_sub(t) >= SNAPSHOT_EDIT_INTERVAL_SECS) {
        snapshot_in(tx, id, now, SnapshotReason::Daily)?;
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Lets a test shrink the remote byte cap.
    static REMOTE_MAX_OVERRIDE: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

fn remote_max_bytes() -> i64 {
    #[cfg(test)]
    if let Some(v) = REMOTE_MAX_OVERRIDE.with(std::cell::Cell::get) {
        return v;
    }
    REMOTE_SNAPSHOTS_MAX_BYTES
}

fn prune_snapshots(tx: &rusqlite::Connection, id: i64, now: i64) -> anyhow::Result<()> {
    // The ordinary budget never looks at `remote_edit` rows (they are exempt from it)...
    tx.execute(
        "DELETE FROM playlist_snapshots WHERE playlist_id = ?1 AND reason != 'remote_edit' AND id NOT IN
         (SELECT id FROM playlist_snapshots WHERE playlist_id = ?1 AND reason != 'remote_edit'
          ORDER BY id DESC LIMIT ?2)",
        params![id, SNAPSHOTS_PER_PLAYLIST as i64],
    )?;
    tx.execute(
        "DELETE FROM playlist_snapshots WHERE reason != 'remote_edit' AND id NOT IN
         (SELECT id FROM playlist_snapshots WHERE reason != 'remote_edit'
          ORDER BY id DESC LIMIT ?1)",
        params![SNAPSHOTS_TOTAL as i64],
    )?;
    // Byte cap: drop the oldest ordinary rows (never the one just written) until the total fits.
    loop {
        let (bytes, count): (i64, i64) = tx.query_row(
            "SELECT COALESCE(SUM(LENGTH(tracks_json) + COALESCE(LENGTH(entry_uids_json), 0)), 0), COUNT(*) FROM playlist_snapshots
             WHERE reason != 'remote_edit'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if bytes <= SNAPSHOTS_MAX_BYTES || count <= 1 {
            break;
        }
        tx.execute(
            "DELETE FROM playlist_snapshots WHERE id = (SELECT MIN(id) FROM playlist_snapshots
             WHERE reason != 'remote_edit')",
            [],
        )?;
    }
    // ... and the remote budget has its own caps. The row caps (per list, in total) only evict
    // rows older than the minimum keep time; the byte cap is hard.
    let young = now.saturating_sub(REMOTE_SNAPSHOT_MIN_KEEP_SECS);
    tx.execute(
        "DELETE FROM playlist_snapshots WHERE playlist_id = ?1 AND reason = 'remote_edit'
           AND taken_at < ?3 AND id NOT IN
         (SELECT id FROM playlist_snapshots WHERE playlist_id = ?1 AND reason = 'remote_edit'
          ORDER BY id DESC LIMIT ?2)",
        params![id, REMOTE_SNAPSHOTS_PER_PLAYLIST as i64, young],
    )?;
    tx.execute(
        "DELETE FROM playlist_snapshots WHERE reason = 'remote_edit' AND taken_at < ?2 AND id NOT IN
         (SELECT id FROM playlist_snapshots WHERE reason = 'remote_edit'
          ORDER BY id DESC LIMIT ?1)",
        params![REMOTE_SNAPSHOTS_TOTAL as i64, young],
    )?;
    loop {
        let (bytes, count): (i64, i64) = tx.query_row(
            "SELECT COALESCE(SUM(LENGTH(tracks_json) + COALESCE(LENGTH(entry_uids_json), 0)), 0), COUNT(*) FROM playlist_snapshots
             WHERE reason = 'remote_edit'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if bytes <= remote_max_bytes() || count <= 1 {
            return Ok(());
        }
        // The oldest copy of a list within the minimum keep time is what "restore the list to
        // before the phone's edits" needs: the byte cap evicts anything but those.
        let evicted = tx.execute(
            "DELETE FROM playlist_snapshots WHERE id = (
                 SELECT MIN(s.id) FROM playlist_snapshots s
                 WHERE s.reason = 'remote_edit'
                   AND s.id != (SELECT MAX(id) FROM playlist_snapshots WHERE reason = 'remote_edit')
                   AND NOT (s.taken_at >= ?1 AND s.id = (
                       SELECT MIN(o.id) FROM playlist_snapshots o
                       WHERE o.playlist_id = s.playlist_id AND o.reason = 'remote_edit'
                         AND o.taken_at >= ?1)))",
            [young],
        )?;
        if evicted == 0 {
            return Ok(());
        }
    }
}

// ---- resume -------------------------------------------------------------------------------

fn resume_key(id: i64) -> String {
    format!("playlist.resume.{id}")
}

/// Settings keys a deleted playlist leaves behind.
pub(crate) fn resume_key_of(id: i64) -> String {
    resume_key(id)
}

#[derive(Serialize, Deserialize)]
struct StoredResume {
    provider: String,
    id: String,
    index: usize,
}

/// Where playback of a long playlist stopped.
#[derive(Debug, Clone, PartialEq)]
pub struct ResumePoint {
    /// Place in the playlist's own (added) order.
    pub index: usize,
    pub track: Track,
}

// ---- history range ------------------------------------------------------------------------

/// Ranges offered for a playlist built from the listening history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryRange {
    Today,
    ThisWeek,
    ThisMonth,
    Last30Days,
}

impl HistoryRange {
    pub const ALL: [HistoryRange; 4] = [
        HistoryRange::Today,
        HistoryRange::ThisWeek,
        HistoryRange::ThisMonth,
        HistoryRange::Last30Days,
    ];

    /// `[start_ms, end_ms)` in unix milliseconds for the user's local calendar.
    pub fn bounds(self, now_ms: i64, utc_offset_min: i32) -> (i64, i64) {
        let preset = match self {
            HistoryRange::Today => {
                const DAY: i64 = 86_400_000;
                let shift = i64::from(utc_offset_min) * 60_000;
                let start = (now_ms + shift).div_euclid(DAY) * DAY - shift;
                return (start, now_ms.saturating_add(1));
            }
            HistoryRange::ThisWeek => StatsPreset::ThisWeek,
            HistoryRange::ThisMonth => StatsPreset::ThisMonth,
            HistoryRange::Last30Days => StatsPreset::Last30Days,
        };
        let r = StatsRange::preset(preset, now_ms, utc_offset_min);
        (r.start_ms, r.end_ms)
    }
}

impl Store {
    // --- duplicates ---

    /// Finds the duplicate groups of a playlist.
    pub fn duplicate_scan(&self, id: i64) -> anyhow::Result<DuplicateScan> {
        let entries = self.playlist_entries(id)?;
        Ok(DuplicateScan {
            groups: find_duplicate_groups(&entries),
            positions: entries.iter().map(|e| e.position).collect(),
        })
    }

    /// Removes the chosen duplicates (one transaction, a snapshot first) and returns the
    /// removed entries for an undo with [`Store::restore_playlist_entries`]. `expected` is
    /// `DuplicateScan::positions`: a playlist changed since the scan is left alone.
    pub fn remove_duplicate_entries(
        &self,
        id: i64,
        positions: &[i64],
        expected: &[i64],
    ) -> anyhow::Result<Vec<PlaylistEntry>> {
        self.remove_entries_as(
            id,
            positions,
            Some(expected),
            Some(SnapshotReason::Duplicates),
        )
    }

    // --- history (snapshots) ---

    /// Saves the playlist as it is now (no-op for an empty playlist or unchanged content).
    pub fn snapshot_playlist(&self, id: i64, reason: SnapshotReason) -> anyhow::Result<bool> {
        let now = self.now();
        Ok(snapshot_in(&self.conn(), id, now, reason)?.is_some_and(|(_, added)| added))
    }

    /// Saved states of a playlist, newest first, compared with the playlist now.
    pub fn playlist_snapshots(&self, id: i64) -> anyhow::Result<Vec<SnapshotInfo>> {
        let conn = self.conn();
        let current: HashSet<(String, String)> = current_json(&conn, id)?
            .iter()
            .filter_map(|j| serde_json::from_str::<IdOnly>(j).ok())
            .map(|t| (t.provider, t.id))
            .collect();
        let mut stmt = conn.prepare(
            "SELECT id, taken_at, reason, track_count, tracks_json FROM playlist_snapshots
             WHERE playlist_id = ?1 ORDER BY id DESC",
        )?;
        let rows = stmt.query_map([id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (sid, taken_at, reason, count, json) = row?;
            let snap: HashSet<(String, String)> = serde_json::from_str::<Vec<IdOnly>>(&json)
                .unwrap_or_default()
                .into_iter()
                .map(|t| (t.provider, t.id))
                .collect();
            out.push(SnapshotInfo {
                id: sid,
                taken_at,
                reason: SnapshotReason::parse(&reason),
                track_count: usize::try_from(count).unwrap_or(0),
                added: snap.difference(&current).count(),
                removed: current.difference(&snap).count(),
            });
        }
        Ok(out)
    }

    /// Puts the playlist back to a saved state. The state it has now is saved first, so a
    /// restore can itself be taken back: the result holds the number of tracks the playlist
    /// has afterwards and the id of that saved state (`None` when the playlist was empty).
    pub fn restore_playlist_snapshot(
        &self,
        id: i64,
        snapshot: i64,
    ) -> anyhow::Result<(usize, Option<i64>)> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT tracks_json, entry_uids_json FROM playlist_snapshots
                 WHERE id = ?1 AND playlist_id = ?2",
                params![snapshot, id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((json, uids_json)) = row else {
            bail!("kayıt bulunamadı: {snapshot}");
        };
        let tracks: Vec<Track> = serde_json::from_str(&json)?;
        // Entry ids of the snapshot (absent on snapshots from before they existed: the insert
        // trigger then gives every row a fresh id).
        let uids: Option<Vec<Option<String>>> = uids_json
            .and_then(|j| serde_json::from_str(&j).ok())
            .filter(|u: &Vec<Option<String>>| u.len() == tracks.len());
        let before = snapshot_in(&tx, id, now, SnapshotReason::Restore)?.map(|(row, _)| row);
        preserve_next_position(&tx, id)?;
        let gone: Vec<(String, String)> = {
            let mut stmt =
                tx.prepare("SELECT provider, id FROM playlist_tracks WHERE playlist_id = ?1")?;
            stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        tx.execute("DELETE FROM playlist_tracks WHERE playlist_id = ?1", [id])?;
        // Tracks the restore takes out count as removed by the user (a YouTube copy must
        // not bring them back at the next sync).
        record_yt_removed(&tx, id, &gone)?;
        let count = tracks.len();
        add_entries_with_uids_in(&tx, id, &tracks, uids.as_deref(), now)?;
        tx.commit()?;
        Ok((count, before))
    }

    // --- set operations ---

    /// Builds a new playlist named `name` from two playlists. The sources are only read.
    /// `None`: the result is empty and no playlist was created. Otherwise the new
    /// playlist's id and track count.
    pub fn create_playlist_from_sets(
        &self,
        a: i64,
        b: i64,
        op: SetOp,
        name: &str,
    ) -> anyhow::Result<Option<(i64, usize)>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let read = |id: i64| -> anyhow::Result<Vec<Track>> {
            Ok(current_json(&tx, id)?
                .into_iter()
                .map(track_from_json)
                .collect::<Result<_, _>>()?)
        };
        let tracks = set_operation(&read(a)?, &read(b)?, op);
        if tracks.is_empty() {
            return Ok(None);
        }
        let id = create_playlist_in(&tx, name, None, now)?;
        add_to_playlist_in(&tx, id, &tracks, now)?;
        tx.commit()?;
        Ok(Some((id, tracks.len())))
    }

    // --- history range ---

    /// Counted listens in `[start_ms, end_ms)` as tracks, each once, in order of the first
    /// listen. The full track (cover, album) comes from the play history when it still has
    /// it; otherwise it is rebuilt from the listen record.
    pub fn listened_tracks(
        &self,
        start_ms: i64,
        end_ms: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<Track>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT provider, track_id, title, artists_json, album_id, album_name, duration_ms
             FROM listen_events WHERE started_at >= ?1 AND started_at < ?2 AND counted = 1
               AND track_id <> ''
             GROUP BY provider, track_id
             ORDER BY MIN(started_at) ASC, MIN(id) ASC LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![start_ms, end_ms, i64::try_from(limit).unwrap_or(i64::MAX)],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                ))
            },
        )?;
        let mut lookup = conn.prepare(
            "SELECT json FROM plays WHERE provider = ?1 AND id = ?2 ORDER BY at DESC, seq DESC LIMIT 1",
        )?;
        let mut out = Vec::new();
        for row in rows {
            let (provider, id, title, artists, album_id, album_name, duration) = row?;
            let full: Option<Track> = lookup
                .query_row(params![provider, id], |r| track_from_json(r.get(0)?))
                .optional()?;
            out.push(full.unwrap_or_else(|| {
                Track {
                    provider,
                    id,
                    title,
                    artists: crate::listening::artists_from_json(&artists)
                        .into_iter()
                        .map(|a| ArtistRef {
                            id: a.id,
                            name: a.name,
                        })
                        .collect(),
                    album: album_id
                        .zip(album_name)
                        .map(|(id, name)| AlbumRef { id, name }),
                    duration_ms: duration
                        .and_then(|d| u64::try_from(d).ok())
                        .filter(|&d| d > 0),
                    thumbnails: Vec::new(),
                    explicit: false,
                    view_count: None,
                }
            }));
        }
        Ok(out)
    }

    /// Creates a playlist from what was listened to in `range`. `None`: nothing was
    /// listened to, no playlist was created.
    pub fn create_playlist_from_history(
        &self,
        name: &str,
        range: HistoryRange,
        now_ms: i64,
        utc_offset_min: i32,
    ) -> anyhow::Result<Option<(i64, usize)>> {
        let (start, end) = range.bounds(now_ms, utc_offset_min);
        let tracks = self.listened_tracks(start, end, HISTORY_PLAYLIST_MAX)?;
        if tracks.is_empty() {
            return Ok(None);
        }
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let id = create_playlist_in(&tx, name, None, now)?;
        add_to_playlist_in(&tx, id, &tracks, now)?;
        tx.commit()?;
        Ok(Some((id, tracks.len())))
    }

    // --- resume ---

    /// Remembers that playback of playlist `id` is at `track`. Only playlists of
    /// [`RESUME_MIN_TRACKS`] or more remember; a track that is not in the playlist (a
    /// recommendation) changes nothing, and finishing the last track forgets the point.
    /// Returns whether a point is stored afterwards.
    pub fn remember_resume(&self, id: i64, track: &Track) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let keys: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT provider, id FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position",
            )?;
            stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        let key = resume_key(id);
        let index = keys
            .iter()
            .position(|(p, i)| *p == track.provider && *i == track.id);
        let stored = match index {
            // Not a track of this playlist (a recommendation): the old point stays.
            None if keys.len() >= RESUME_MIN_TRACKS => {
                let had: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM settings WHERE key = ?1)",
                    [&key],
                    |r| r.get(0),
                )?;
                tx.commit()?;
                return Ok(had);
            }
            Some(index) if keys.len() >= RESUME_MIN_TRACKS && index + 1 < keys.len() => {
                let value = serde_json::to_string(&StoredResume {
                    provider: track.provider.clone(),
                    id: track.id.clone(),
                    index,
                })?;
                tx.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![key, value],
                )?;
                true
            }
            _ => false,
        };
        if !stored {
            tx.execute("DELETE FROM settings WHERE key = ?1", [&key])?;
        }
        tx.commit()?;
        Ok(stored)
    }

    /// The remembered point of a playlist, when it is still valid: the playlist has
    /// [`RESUME_MIN_TRACKS`] or more tracks and still holds the track. The stored place is
    /// used when that spot still holds the track, otherwise its first occurrence.
    pub fn resume_point(&self, id: i64) -> anyhow::Result<Option<ResumePoint>> {
        let Some(stored) = self.get::<StoredResume>(&resume_key(id)) else {
            return Ok(None);
        };
        let entries = self.playlist_entries(id)?;
        if entries.len() < RESUME_MIN_TRACKS {
            return Ok(None);
        }
        let same =
            |e: &PlaylistEntry| e.track.provider == stored.provider && e.track.id == stored.id;
        let index = entries
            .get(stored.index)
            .filter(|e| same(e))
            .map(|_| stored.index)
            .or_else(|| entries.iter().position(same));
        Ok(index.map(|index| ResumePoint {
            index,
            track: entries[index].track.clone(),
        }))
    }

    pub fn clear_resume(&self, id: i64) -> anyhow::Result<()> {
        self.conn()
            .execute("DELETE FROM settings WHERE key = ?1", [resume_key(id)])?;
        Ok(())
    }
}

#[cfg(test)]
mod remote_budget_tests {
    use super::*;
    use flowy_plugin_api::Track;

    fn yt(n: u32) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: format!("abcdefg{n:04}"),
            title: format!("Şarkı {n}"),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn the_byte_cap_never_evicts_the_oldest_young_copy_of_a_list() {
        REMOTE_MAX_OVERRIDE.with(|c| c.set(Some(1)));
        let s = Store::open_in_memory().unwrap();
        let base: Vec<Track> = (0..30).map(yt).collect();
        let pl = s.create_playlist_with_tracks("L", None, &base).unwrap();
        // A phone grows the list and takes it apart again, one copy per batch.
        for n in 100..106 {
            assert!(s.snapshot_playlist(pl, SnapshotReason::RemoteEdit).unwrap());
            s.add_to_playlist(pl, &[yt(n)]).unwrap();
        }
        let snaps = s.playlist_snapshots(pl).unwrap();
        let remote: Vec<_> = snaps
            .iter()
            .filter(|i| i.reason == SnapshotReason::RemoteEdit)
            .collect();
        // The very first copy (the list before any phone edit) and the newest survive.
        assert_eq!(remote.last().unwrap().track_count, 30, "{remote:?}");
        assert!(remote.len() >= 2 && remote.len() <= 3, "{remote:?}");
        REMOTE_MAX_OVERRIDE.with(|c| c.set(None));
    }
}
