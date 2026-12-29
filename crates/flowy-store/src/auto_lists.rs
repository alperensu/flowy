//! Data behind the automatic playlists: the listening history they are built from, the generated
//! lists (one snapshot per list and period), the 30-day snooze of a song and the releases already
//! seen of an artist. Tables are in `ENSURED_TABLES`, so older releases still open the database.
//! Everything stays on this device; private-session plays are never recorded, so none appear here.

use std::collections::{HashMap, HashSet};

use flowy_plugin_api::{AlbumRef, ArtistRef, Track};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use crate::Store;
use crate::home::HISTORY_CLEARED_AT_KEY;
use crate::library::track_from_json;
use crate::listening::artists_from_json;

/// How long a snoozed song is not recommended.
pub const SNOOZE_SECS: i64 = 30 * 86_400;
/// A listen skipped before this much was heard keeps the song out of generated lists.
const EARLY_SKIP_MS: i64 = 30_000;
/// Releases remembered per artist; the oldest sightings go first.
const MAX_SEEN_PER_ARTIST: i64 = 500;
/// Counts the clearings of the history or the statistics (see [`Store::history_generation`]).
const HISTORY_GENERATION_KEY: &str = "lists.history_generation";
/// A release first seen further ahead of now than this was noted by a wrong clock.
const CLOCK_SLACK_S: i64 = 86_400;

/// What [`Store::listens_after`] read.
#[derive(Debug, Clone)]
pub struct ListenBatch {
    pub generation: i64,
    pub notes: Vec<ListenNote>,
    /// Highest row id looked at, whether or not its row qualified.
    pub last_id: i64,
    /// Rows looked at.
    pub scanned: usize,
    /// `(started_at, id)` of the oldest listen still stored: retention deleted all before it.
    pub floor: (i64, i64),
}

/// One listen as the skip and version rules of the lists need it.
#[derive(Debug, Clone, PartialEq)]
pub struct ListenNote {
    pub id: i64,
    /// Identity fields only: provider, id, title and artists.
    pub track: Track,
    pub started_at_ms: i64,
    /// Counted and allowed to steer taste.
    pub counted: bool,
    /// Skipped before 30 seconds.
    pub early_skip: bool,
}

fn read_generation(conn: &rusqlite::Connection) -> rusqlite::Result<i64> {
    Ok(conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM settings WHERE key = ?1",
            [HISTORY_GENERATION_KEY],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

/// Called inside the transaction that clears the history or the statistics.
pub(crate) fn bump_history_generation(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, '1')
         ON CONFLICT(key) DO UPDATE SET value = CAST(CAST(value AS INTEGER) + 1 AS TEXT)",
        [HISTORY_GENERATION_KEY],
    )?;
    Ok(())
}

/// One song of the listening history with everything list generation needs.
#[derive(Debug, Clone, PartialEq)]
pub struct SongHistory {
    /// From the newest listen; without artwork until [`Store::fill_tracks`].
    pub track: Track,
    /// Counted listens that may steer taste: start (unix ms) and the UTC offset then (minutes).
    pub counted: Vec<(i64, i32)>,
    /// Start of the newest listen of any kind.
    pub last_ms: i64,
    /// The newest listen was skipped before 30 seconds.
    pub skipped: bool,
}

/// Songs that must not be recommended: blocked from playing, "Bunu önerme" and snoozed.
#[derive(Debug, Clone, Default)]
pub struct Excluded {
    /// `provider:id` keys.
    pub keys: HashSet<String>,
    /// The excluded songs whose metadata is known, to catch other versions of them.
    pub tracks: Vec<Track>,
}

/// A stored snapshot of a generated list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredList {
    pub list_id: String,
    /// Ordinal of the local calendar period the snapshot belongs to.
    pub period: i64,
    /// Counts the user's "refresh" requests within the period.
    pub nonce: u32,
    /// The last refresh failed; `content` is still the last good one.
    pub failed: bool,
    /// Unix ms of the last successful refresh; `None`: never.
    pub generated_at_ms: Option<i64>,
    pub attempted_at_ms: i64,
    /// JSON owned by `flowy-core`; empty before the first successful refresh.
    pub content: String,
}

fn list_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredList> {
    Ok(StoredList {
        list_id: row.get(0)?,
        period: row.get(1)?,
        nonce: row.get(2)?,
        failed: row.get::<_, String>(3)? == "failed",
        generated_at_ms: row.get(4)?,
        attempted_at_ms: row.get(5)?,
        content: row.get(6)?,
    })
}

const LIST_COLUMNS: &str = "list_id, period, nonce, state, generated_at, attempted_at, content";

impl Store {
    /// Keeps a song out of every recommendation for [`SNOOZE_SECS`]. It stays playable.
    pub fn snooze_track(&self, track: &Track) -> anyhow::Result<()> {
        let now = self.now();
        let conn = self.conn();
        conn.execute("DELETE FROM rec_snoozed WHERE until <= ?1", [now])?;
        conn.execute(
            "INSERT INTO rec_snoozed (provider, track_id, until, json) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(provider, track_id) DO UPDATE SET until = excluded.until,
                 json = excluded.json",
            params![
                track.provider,
                track.id,
                now.saturating_add(SNOOZE_SECS),
                serde_json::to_string(track)?
            ],
        )?;
        Ok(())
    }

    pub fn unsnooze_track(&self, provider: &str, id: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM rec_snoozed WHERE provider = ?1 AND track_id = ?2",
            params![provider, id],
        )?;
        Ok(())
    }

    /// Songs snoozed now with the unix second each one returns, newest snooze first.
    pub fn snoozed_tracks(&self) -> anyhow::Result<Vec<(Track, i64)>> {
        let now = self.now();
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT json, until FROM rec_snoozed WHERE until > ?1
             ORDER BY until DESC, provider, track_id",
        )?;
        let rows = stmt.query_map([now], |r| Ok((track_from_json(r.get(0)?)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// `provider:id` keys of the songs snoozed now.
    pub(crate) fn snoozed_keys(&self) -> anyhow::Result<HashSet<String>> {
        let now = self.now();
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT provider, track_id FROM rec_snoozed WHERE until > ?1")?;
        let rows = stmt.query_map([now], |r| {
            Ok(format!(
                "{}:{}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Everything that must not be recommended.
    pub fn excluded_from_recommendations(&self) -> anyhow::Result<Excluded> {
        let mut out = Excluded {
            keys: self.blocked_recommendations()?,
            tracks: self.blocked_tracks()?,
        };
        out.tracks
            .extend(self.snoozed_tracks()?.into_iter().map(|(t, _)| t));
        out.tracks.extend(self.rejected_tracks()?);
        out.keys.extend(
            out.tracks
                .iter()
                .map(|t| format!("{}:{}", t.provider, t.id)),
        );
        Ok(out)
    }

    /// Changes whenever the history or the statistics are cleared: what was derived from an
    /// older value must not be written any more.
    pub fn history_generation(&self) -> anyhow::Result<i64> {
        Ok(read_generation(&self.conn())?)
    }

    /// The listens recorded after `after_id`, in id order, without those from before the
    /// history was cleared. Reads by row id, so the cost is that of the new rows. With a
    /// `generation` other than the current one the whole history is read again.
    pub fn listens_after(
        &self,
        after_id: i64,
        generation: Option<i64>,
    ) -> anyhow::Result<ListenBatch> {
        let mut conn = self.conn();
        // One snapshot: the generation, the rows and the floor belong together.
        let tx = conn.transaction()?;
        let now_generation = read_generation(&tx)?;
        let after_id = if generation == Some(now_generation) {
            after_id
        } else {
            0
        };
        let cleared: i64 = tx
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [HISTORY_CLEARED_AT_KEY],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or(0);
        let mut batch = ListenBatch {
            generation: now_generation,
            notes: Vec::new(),
            last_id: after_id,
            scanned: 0,
            floor: tx
                .query_row(
                    "SELECT started_at, id FROM listen_events ORDER BY started_at, id LIMIT 1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .unwrap_or((i64::MAX, i64::MAX)),
        };
        let (sql, param) = if after_id == 0 && cleared > 0 {
            batch.last_id =
                tx.query_row("SELECT COALESCE(MAX(id), 0) FROM listen_events", [], |r| {
                    r.get(0)
                })?;
            (
                "SELECT id, provider, track_id, title, artists_json, started_at, counted,
                        taste_off, ended_reason, listened_ms
                 FROM listen_events WHERE started_at >= ?1 ORDER BY id",
                cleared,
            )
        } else {
            (
                "SELECT id, provider, track_id, title, artists_json, started_at, counted,
                        taste_off, ended_reason, listened_ms
                 FROM listen_events WHERE id > ?1 ORDER BY id",
                after_id,
            )
        };
        let mut stmt = tx.prepare(sql)?;
        let mut rows = stmt.query([param])?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            batch.last_id = batch.last_id.max(id);
            batch.scanned += 1;
            if r.get::<_, i64>(5)? < cleared {
                continue;
            }
            let counted: bool = r.get(6)?;
            let taste_off: bool = r.get(7)?;
            batch.notes.push(ListenNote {
                id,
                track: Track {
                    provider: r.get(1)?,
                    id: r.get(2)?,
                    title: r.get(3)?,
                    artists: artists_from_json(&r.get::<_, String>(4)?)
                        .into_iter()
                        .map(|a| ArtistRef {
                            id: a.id,
                            name: a.name,
                        })
                        .collect(),
                    album: None,
                    duration_ms: None,
                    thumbnails: Vec::new(),
                    explicit: false,
                    view_count: None,
                },
                started_at_ms: r.get(5)?,
                counted: counted && !taste_off,
                early_skip: !counted
                    && r.get::<_, String>(8)? == "skipped"
                    && r.get::<_, i64>(9)? < EARLY_SKIP_MS,
            });
        }
        Ok(batch)
    }

    /// The "Bunu önerme" songs whose metadata is known: noted when rejected, else from a play
    /// or a like of it.
    fn rejected_tracks(&self) -> anyhow::Result<Vec<Track>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT m.json FROM rec_blocked r JOIN rec_blocked_songs m
                 ON m.provider = r.provider AND m.track_id = r.track_id
             UNION ALL
             SELECT p.json FROM rec_blocked r JOIN plays p
                 ON p.provider = r.provider AND p.id = r.track_id
             UNION ALL
             SELECT l.json FROM rec_blocked r JOIN liked l
                 ON l.provider = r.provider AND l.id = r.track_id",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            if let Ok(track) = track_from_json(json?) {
                out.push(track);
            }
        }
        Ok(out)
    }

    /// The listening history per song, oldest listen first inside each song, songs in
    /// `provider`, `id` order. Listens from before "Dinleme geçmişini temizle" are left out.
    pub fn song_history(&self) -> anyhow::Result<Vec<SongHistory>> {
        let cleared: i64 = self.get(HISTORY_CLEARED_AT_KEY).unwrap_or(0);
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT provider, track_id, title, artists_json, album_id, album_name, duration_ms,
                    started_at, counted, ended_reason, listened_ms, utc_offset_min, taste_off
             FROM listen_events WHERE started_at >= ?1
             ORDER BY provider, track_id, started_at, id",
        )?;
        let mut rows = stmt.query([cleared])?;
        let mut out: Vec<SongHistory> = Vec::new();
        // Metadata columns of the newest row of the current song, parsed once per song.
        let mut artists = String::new();
        while let Some(r) = rows.next()? {
            let provider = r.get_ref(0)?.as_str()?;
            let id = r.get_ref(1)?.as_str()?;
            if !out
                .last()
                .is_some_and(|s| s.track.provider == provider && s.track.id == id)
            {
                finish_song(&mut out, &artists);
                out.push(SongHistory {
                    track: Track {
                        provider: provider.to_string(),
                        id: id.to_string(),
                        title: String::new(),
                        artists: Vec::new(),
                        album: None,
                        duration_ms: None,
                        thumbnails: Vec::new(),
                        explicit: false,
                        view_count: None,
                    },
                    counted: Vec::new(),
                    last_ms: 0,
                    skipped: false,
                });
            }
            let Some(song) = out.last_mut() else { continue };
            let title = r.get_ref(2)?.as_str()?;
            if song.track.title != title {
                song.track.title = title.to_string();
            }
            artists.clear();
            artists.push_str(r.get_ref(3)?.as_str()?);
            let album_id: Option<String> = r.get(4)?;
            let album_name: Option<String> = r.get(5)?;
            song.track.album = (album_id.is_some() || album_name.is_some()).then(|| AlbumRef {
                id: album_id.unwrap_or_default(),
                name: album_name.unwrap_or_default(),
            });
            song.track.duration_ms = r.get::<_, Option<i64>>(6)?.map(|d| d.max(0) as u64);
            let started: i64 = r.get(7)?;
            let counted: bool = r.get(8)?;
            song.last_ms = started;
            song.skipped = !counted
                && r.get_ref(9)?.as_str()? == "skipped"
                && r.get::<_, i64>(10)? < EARLY_SKIP_MS;
            if counted && !r.get::<_, bool>(12)? {
                song.counted.push((started, r.get(11)?));
            }
        }
        finish_song(&mut out, &artists);
        Ok(out)
    }

    /// Counted listens that may steer taste, since the history was last cleared.
    pub fn counted_listens(&self) -> anyhow::Result<usize> {
        let cleared: i64 = self.get(HISTORY_CLEARED_AT_KEY).unwrap_or(0);
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM listen_events
             WHERE counted = 1 AND taste_off = 0 AND started_at >= ?1",
            [cleared],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// Replaces each track by the full stored one (artwork, explicit flag) where a play or a
    /// like of it is kept.
    pub fn fill_tracks(&self, tracks: &mut [Track]) -> anyhow::Result<()> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT json FROM (
                 SELECT json, 0 AS src, at, seq FROM plays WHERE provider = ?1 AND id = ?2
                 UNION ALL
                 SELECT json, 1, liked_at, seq FROM liked WHERE provider = ?1 AND id = ?2
             ) ORDER BY src, at DESC, seq DESC LIMIT 1",
        )?;
        for track in tracks {
            let json: Option<String> = stmt
                .query_row(params![track.provider, track.id], |r| r.get(0))
                .optional()?;
            if let Some(full) = json.and_then(|j| track_from_json(j).ok()) {
                *track = full;
            }
        }
        Ok(())
    }

    /// The newest snapshot of every list, in list id order.
    pub fn latest_generated_lists(&self) -> anyhow::Result<Vec<StoredList>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {LIST_COLUMNS} FROM gen_lists g
             WHERE period = (SELECT MAX(period) FROM gen_lists x WHERE x.list_id = g.list_id)
             ORDER BY list_id"
        ))?;
        let rows = stmt.query_map([], list_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Every kept snapshot of one list, newest period first.
    pub fn generated_list_history(&self, list_id: &str) -> anyhow::Result<Vec<StoredList>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {LIST_COLUMNS} FROM gen_lists WHERE list_id = ?1 ORDER BY period DESC"
        ))?;
        let rows = stmt.query_map([list_id], list_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Stores a generated snapshot and drops the periods before `oldest_kept` (and any later
    /// than this one, left by a clock that ran ahead). `ok`: the refresh succeeded; otherwise
    /// the snapshot is a partial first one. A successful snapshot of a higher `nonce` in the
    /// same period stays: a manual refresh wins over an automatic one. `false`: nothing was
    /// written, the history was cleared since `generation`.
    #[allow(clippy::too_many_arguments)]
    pub fn save_generated_list(
        &self,
        list_id: &str,
        period: i64,
        nonce: u32,
        now_ms: i64,
        content: &str,
        oldest_kept: i64,
        ok: bool,
        generation: i64,
    ) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !allowed(&tx, generation)? {
            return Ok(false);
        }
        tx.execute(
            "DELETE FROM gen_lists WHERE list_id = ?1 AND (period < ?2 OR period > ?3)",
            params![list_id, oldest_kept.min(period), period],
        )?;
        tx.execute(
            "INSERT INTO gen_lists
                 (list_id, period, nonce, state, generated_at, attempted_at, content)
             VALUES (?1, ?2, ?3, ?6, ?4, ?4, ?5)
             ON CONFLICT(list_id, period) DO UPDATE SET nonce = excluded.nonce,
                 state = excluded.state, generated_at = excluded.generated_at,
                 attempted_at = excluded.attempted_at, content = excluded.content
             WHERE gen_lists.state <> 'ok' OR excluded.nonce >= gen_lists.nonce",
            params![
                list_id,
                period,
                nonce,
                now_ms,
                content,
                if ok { "ok" } else { "failed" }
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Notes a failed refresh: the newest snapshot stays as it is; a list without one gets an
    /// empty placeholder for `period`. `false`: nothing was written, the history was cleared
    /// since `generation` or statistics are off.
    pub fn mark_generated_list_failed(
        &self,
        list_id: &str,
        period: i64,
        now_ms: i64,
        generation: i64,
    ) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !allowed(&tx, generation)? {
            return Ok(false);
        }
        let changed = tx.execute(
            "UPDATE gen_lists SET state = 'failed', attempted_at = ?2
             WHERE list_id = ?1
               AND period = (SELECT MAX(period) FROM gen_lists WHERE list_id = ?1)",
            params![list_id, now_ms],
        )?;
        if changed == 0 {
            tx.execute(
                "INSERT INTO gen_lists
                     (list_id, period, nonce, state, generated_at, attempted_at, content)
                 VALUES (?1, ?2, 0, 'failed', NULL, ?3, '')",
                params![list_id, period, now_ms],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Drops a list that no longer exists. Nothing happens unless the lists may still be
    /// written (`generation`).
    pub fn delete_generated_list(&self, list_id: &str, generation: i64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if allowed(&tx, generation)? {
            tx.execute("DELETE FROM gen_lists WHERE list_id = ?1", [list_id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Whether what was derived from the history at `generation` may still be used: nothing
    /// was cleared since and listening statistics are on. Asked before every request and
    /// inside every write.
    pub fn lists_allowed(&self, generation: i64) -> anyhow::Result<bool> {
        Ok(allowed(&self.conn(), generation)?)
    }

    /// Forgets the releases seen for artists outside `keep`. An artist that comes back is
    /// looked at as for the first time, so none of its releases counts as new.
    pub fn retain_release_artists(&self, keep: &[String], generation: i64) -> anyhow::Result<()> {
        let keep: HashSet<&str> = keep.iter().map(String::as_str).collect();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !allowed(&tx, generation)? {
            return Ok(());
        }
        let known: Vec<String> = tx
            .prepare("SELECT DISTINCT artist_id FROM gen_release_seen")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for artist in known.iter().filter(|a| !keep.contains(a.as_str())) {
            tx.execute(
                "DELETE FROM gen_release_seen WHERE artist_id = ?1",
                [artist],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Records the releases listed for an artist and returns when each was first seen (unix
    /// seconds). 0: it was already there the first time the artist was looked at. `None`:
    /// nothing was written, the history was cleared since `generation`.
    pub fn note_releases(
        &self,
        artist_id: &str,
        release_ids: &[String],
        generation: i64,
    ) -> anyhow::Result<Option<HashMap<String, i64>>> {
        let now = self.now();
        let page = &release_ids[..release_ids.len().min(MAX_SEEN_PER_ARTIST as usize)];
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !allowed(&tx, generation)? {
            return Ok(None);
        }
        // Sightings dated by a clock that ran ahead would count as new for too long.
        tx.execute(
            "UPDATE gen_release_seen SET first_seen = 0
             WHERE artist_id = ?1 AND first_seen > ?2",
            params![artist_id, now.saturating_add(CLOCK_SLACK_S)],
        )?;
        let known: i64 = tx.query_row(
            "SELECT COUNT(*) FROM gen_release_seen WHERE artist_id = ?1",
            [artist_id],
            |r| r.get(0),
        )?;
        let first = if known == 0 { 0 } else { now };
        let mut out = HashMap::new();
        {
            let mut insert = tx.prepare(
                "INSERT OR IGNORE INTO gen_release_seen (artist_id, release_id, first_seen)
                 VALUES (?1, ?2, ?3)",
            )?;
            let mut read = tx.prepare(
                "SELECT first_seen FROM gen_release_seen
                 WHERE artist_id = ?1 AND release_id = ?2",
            )?;
            for id in page {
                insert.execute(params![artist_id, id, first])?;
                out.insert(
                    id.clone(),
                    read.query_row(params![artist_id, id], |r| r.get(0))?,
                );
            }
        }
        // Over the bound, releases the artist no longer lists go first: one that is still
        // listed would come back as new.
        let all: Vec<String> = tx
            .prepare(
                "SELECT release_id FROM gen_release_seen WHERE artist_id = ?1
                 ORDER BY first_seen, release_id",
            )?
            .query_map([artist_id], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let excess = all.len().saturating_sub(MAX_SEEN_PER_ARTIST as usize);
        let listed: HashSet<&String> = page.iter().collect();
        for id in all.iter().filter(|id| !listed.contains(id)).take(excess) {
            tx.execute(
                "DELETE FROM gen_release_seen WHERE artist_id = ?1 AND release_id = ?2",
                params![artist_id, id],
            )?;
        }
        tx.commit()?;
        Ok(Some(out))
    }
}

/// See [`Store::lists_allowed`].
pub(crate) fn allowed(conn: &rusqlite::Connection, generation: i64) -> rusqlite::Result<bool> {
    let stats: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [crate::STATS_ENABLED_KEY],
            |r| r.get(0),
        )
        .optional()?;
    let on = stats
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or(true);
    Ok(on && read_generation(conn)? == generation)
}

/// Parses the artists of the last song of `out` from its newest row.
fn finish_song(out: &mut [SongHistory], artists: &str) {
    if let Some(song) = out.last_mut() {
        song.track.artists = artists_from_json(artists)
            .into_iter()
            .map(|a| ArtistRef {
                id: a.id,
                name: a.name,
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;
    use crate::{EndedReason, ListenEvent};

    const NOW: i64 = 2_000_000_000;

    fn track(id: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("T {id}"),
            artists: vec![ArtistRef {
                id: Some("UC".into()),
                name: "A".into(),
            }],
            album: None,
            duration_ms: Some(200_000),
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        }
    }

    fn store() -> (Store, Arc<AtomicI64>) {
        let now = Arc::new(AtomicI64::new(NOW));
        let clock = now.clone();
        let store = Store::open_in_memory()
            .unwrap()
            .with_clock(Arc::new(move || clock.load(Ordering::Relaxed)));
        (store, now)
    }

    fn listen(s: &Store, id: &str, ago_s: i64, ms: u64, reason: EndedReason) {
        let ev = ListenEvent::from_track(&track(id), ms, (NOW - ago_s) * 1000, reason, 180);
        assert!(s.record_listen(ev).unwrap());
    }

    #[test]
    fn a_snooze_lasts_30_days_and_joins_the_recommendation_blocks() {
        let (s, now) = store();
        s.snooze_track(&track("a")).unwrap();
        s.block_recommendation("ytmusic", "b").unwrap();
        s.block_track(&track("c")).unwrap();
        let ex = s.excluded_from_recommendations().unwrap();
        for id in ["a", "b", "c"] {
            assert!(ex.keys.contains(&format!("ytmusic:{id}")), "{id}");
        }
        // Smart shuffle reads this set.
        assert!(s.blocked_recommendations().unwrap().contains("ytmusic:a"));
        // Not a playback block.
        assert_eq!(s.blocked_tracks().unwrap().len(), 1);
        assert_eq!(s.snoozed_tracks().unwrap()[0].1, NOW + SNOOZE_SECS);
        now.store(NOW + SNOOZE_SECS - 1, Ordering::Relaxed);
        assert!(s.blocked_recommendations().unwrap().contains("ytmusic:a"));
        now.store(NOW + SNOOZE_SECS, Ordering::Relaxed);
        assert!(!s.blocked_recommendations().unwrap().contains("ytmusic:a"));
        assert!(s.snoozed_tracks().unwrap().is_empty());
        now.store(NOW, Ordering::Relaxed);
        s.unsnooze_track("ytmusic", "a").unwrap();
        assert!(!s.blocked_recommendations().unwrap().contains("ytmusic:a"));
    }

    #[test]
    fn history_marks_early_skips_and_honours_clearing() {
        let (s, _) = store();
        listen(&s, "a", 500, 60_000, EndedReason::Stopped);
        listen(&s, "a", 100, 10_000, EndedReason::Skipped);
        listen(&s, "b", 400, 10_000, EndedReason::Skipped);
        listen(&s, "b", 90, 60_000, EndedReason::Skipped);
        let h = s.song_history().unwrap();
        assert_eq!(h.len(), 2);
        assert!(h[0].skipped && h[0].counted.len() == 1);
        assert!(!h[1].skipped && h[1].counted.len() == 1);
        assert_eq!(h[0].track.artists[0].name, "A");
        s.set(HISTORY_CLEARED_AT_KEY, &((NOW - 200) * 1000))
            .unwrap();
        let h = s.song_history().unwrap();
        assert!(h.iter().all(|s| s.last_ms >= (NOW - 200) * 1000));
        assert!(h[0].counted.is_empty());
    }

    #[test]
    fn a_failed_refresh_keeps_the_last_snapshot_and_old_periods_are_pruned() {
        let (s, _) = store();
        for week in 0..7 {
            assert!(
                s.save_generated_list("w", week * 7, 0, week, "[]", week * 7 - 28, true, 0)
                    .unwrap()
            );
        }
        let periods: Vec<i64> = s
            .generated_list_history("w")
            .unwrap()
            .iter()
            .map(|l| l.period)
            .collect();
        assert_eq!(periods, [42, 35, 28, 21, 14]);
        s.mark_generated_list_failed("w", 49, 99, 0).unwrap();
        let latest = s.latest_generated_lists().unwrap();
        assert_eq!(latest.len(), 1);
        assert!(latest[0].failed && latest[0].period == 42 && latest[0].content == "[]");
        assert_eq!(latest[0].generated_at_ms, Some(6));
        s.mark_generated_list_failed("n", 49, 99, 0).unwrap();
        let none = &s.latest_generated_lists().unwrap()[0];
        assert!(none.failed && none.generated_at_ms.is_none());
        s.clear_history().unwrap();
        assert!(s.latest_generated_lists().unwrap().is_empty());
    }

    #[test]
    fn a_manual_snapshot_is_not_replaced_by_an_automatic_one() {
        let (s, _) = store();
        let save = |nonce, content: &str, ok| {
            s.save_generated_list("l", 1, nonce, 0, content, 1, ok, 0)
                .unwrap();
            s.latest_generated_lists().unwrap()[0].content.clone()
        };
        assert_eq!(save(1, "manual", true), "manual");
        assert_eq!(save(0, "stale", true), "manual");
        assert_eq!(save(2, "again", true), "again");
        // A partial one may be replaced by the next day's retry.
        assert_eq!(save(3, "partial", false), "partial");
        assert_eq!(save(0, "retry", true), "retry");
    }

    #[test]
    fn nothing_derived_is_written_after_a_clearing_and_the_users_choices_stay() {
        for statistics in [false, true] {
            let (s, _) = store();
            listen(&s, "a", 100, 60_000, EndedReason::Stopped);
            s.snooze_track(&track("sn")).unwrap();
            s.block_recommendation_track(&track("no")).unwrap();
            let before = s.history_generation().unwrap();
            s.save_generated_list("l", 1, 0, 0, "[]", 1, true, before)
                .unwrap();
            s.note_releases("UC", &["r".to_string()], before).unwrap();
            if statistics {
                s.clear_listen_events().unwrap();
            } else {
                s.clear_history().unwrap();
            }
            assert_ne!(s.history_generation().unwrap(), before);
            // Answers of requests that were still in flight.
            assert!(
                !s.save_generated_list("l", 1, 0, 0, "[]", 1, true, before)
                    .unwrap()
            );
            assert!(!s.mark_generated_list_failed("m", 1, 0, before).unwrap());
            assert!(
                s.note_releases("UC", &["r".to_string()], before)
                    .unwrap()
                    .is_none()
            );
            let left: i64 = s
                .conn()
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM gen_lists)
                          + (SELECT COUNT(*) FROM gen_release_seen)",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(left, 0, "statistics: {statistics}");
            let excluded = s.excluded_from_recommendations().unwrap();
            assert!(excluded.keys.contains("ytmusic:sn") && excluded.keys.contains("ytmusic:no"));
        }
    }

    #[test]
    fn a_rejected_song_is_known_by_its_metadata() {
        let (s, _) = store();
        s.block_recommendation_track(&track("rejected")).unwrap();
        s.block_recommendation("ytmusic", "liked-one").unwrap();
        s.like(&track("liked-one")).unwrap();
        let tracks = s.excluded_from_recommendations().unwrap().tracks;
        let mut ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["liked-one", "rejected"]);
    }

    #[test]
    fn writing_waits_for_the_other_connection_instead_of_failing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        let s = Store::open(&path).unwrap();
        let mut other = rusqlite::Connection::open(&path).unwrap();
        let generation = s.history_generation().unwrap();
        for writer in 0..3 {
            other
                .execute_batch(
                    "BEGIN IMMEDIATE;
                     INSERT INTO settings (key, value) VALUES ('t', '1')
                     ON CONFLICT(key) DO UPDATE SET value = '1';",
                )
                .unwrap();
            let commit = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(200));
                other.execute_batch("COMMIT").unwrap();
                other
            });
            // A deferred transaction would read first and fail at once with "busy".
            match writer {
                0 => drop(
                    s.note_releases("UC", &["r".to_string()], generation)
                        .unwrap(),
                ),
                1 => drop(
                    s.save_generated_list("l", 1, 0, 0, "[]", 1, true, generation)
                        .unwrap(),
                ),
                _ => drop(s.mark_generated_list_failed("l", 1, 0, generation).unwrap()),
            }
            other = commit.join().unwrap();
        }
    }

    #[test]
    fn releases_seen_at_the_first_look_are_not_new() {
        let (s, now) = store();
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let note = |v: &[&str]| s.note_releases("UC", &ids(v), 0).unwrap().unwrap();
        assert_eq!(note(&["r1"])["r1"], 0);
        now.store(NOW + 10, Ordering::Relaxed);
        let seen = note(&["r2", "r1"]);
        assert_eq!((seen["r1"], seen["r2"]), (0, NOW + 10));
        // Seen while the clock was two months ahead, then corrected.
        now.store(NOW + 60 * 86_400, Ordering::Relaxed);
        assert_eq!(note(&["r3"])["r3"], NOW + 60 * 86_400);
        now.store(NOW + 20, Ordering::Relaxed);
        let seen = note(&["r1", "r2", "r3"]);
        assert_eq!((seen["r2"], seen["r3"]), (NOW + 10, 0));
    }

    #[test]
    fn the_new_tables_claim_no_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flowy.db");
        Store::open(&path).unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        // 0.5.11 has 12 migrations and refuses a database with a higher user_version.
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, 12);
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN
                     ('rec_snoozed', 'rec_blocked_songs', 'gen_lists', 'gen_release_seen')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 4);
    }

    #[test]
    fn nothing_is_written_while_statistics_are_off() {
        let (s, _now) = store();
        let g = s.history_generation().unwrap();
        assert!(
            s.save_generated_list("x", 1, 0, 1, "kept", 1, true, g)
                .unwrap()
        );
        s.set(crate::STATS_ENABLED_KEY, &false).unwrap();
        assert!(!s.lists_allowed(g).unwrap());
        assert!(
            !s.save_generated_list("x", 2, 0, 2, "new", 2, true, g)
                .unwrap()
        );
        assert!(!s.mark_generated_list_failed("x", 2, 2, g).unwrap());
        s.delete_generated_list("x", g).unwrap();
        assert!(
            s.note_releases("UC", &["r".to_string()], g)
                .unwrap()
                .is_none()
        );
        assert!(
            s.create_playlist_from_lists("Kopya", &[track("a")], g)
                .unwrap()
                .is_none()
        );
        let kept = s.latest_generated_lists().unwrap();
        assert_eq!((kept.len(), kept[0].period, kept[0].failed), (1, 1, false));
        s.set(crate::STATS_ENABLED_KEY, &true).unwrap();
        assert!(s.lists_allowed(g).unwrap());
    }

    #[test]
    fn trimming_the_seen_releases_never_drops_a_listed_one() {
        let (s, _now) = store();
        let g = s.history_generation().unwrap();
        // The release that leaves the page sorts first in one case and last in the other.
        for (artist, gone) in [("UC-first", 0), ("UC-last", 499)] {
            let mut page: Vec<String> = (0..500).map(|i| format!("r{i:03}")).collect();
            s.note_releases(artist, &page, g).unwrap();
            page.remove(gone);
            page.insert(0, "new".to_string());
            s.note_releases(artist, &page, g).unwrap();
            let seen = s.note_releases(artist, &page, g).unwrap().unwrap();
            assert_eq!(seen.values().filter(|&&at| at > 0).count(), 1, "{artist}");
        }
    }

    #[test]
    fn listens_after_skips_pre_clear_rows_on_cold_read() {
        let (s, now) = store();
        for i in 0..5 {
            listen(
                &s,
                &format!("old{i}"),
                100 + i,
                60_000,
                EndedReason::Stopped,
            );
        }
        let max_before = s.listens_after(0, None).unwrap().last_id;
        assert_eq!(max_before, 5);
        s.clear_history().unwrap();

        let cold = s.listens_after(0, None).unwrap();
        assert_eq!(cold.scanned, 0);
        assert!(cold.notes.is_empty());
        assert_eq!(cold.last_id, max_before);

        now.store(NOW + 10, Ordering::Relaxed);
        let ev = ListenEvent::from_track(
            &track("fresh"),
            60_000,
            (NOW + 10) * 1000,
            EndedReason::Stopped,
            180,
        );
        assert!(s.record_listen(ev).unwrap());

        let inc = s
            .listens_after(cold.last_id, Some(cold.generation))
            .unwrap();
        assert_eq!(inc.scanned, 1);
        assert_eq!(inc.notes.len(), 1);
        assert_eq!(inc.notes[0].track.id, "fresh");

        // Simulating a restart after a post-clear listen: still skips the pre-clear rows.
        let restart = s.listens_after(0, None).unwrap();
        assert_eq!(restart.scanned, 1);
        assert_eq!(restart.notes.len(), 1);
        assert_eq!(restart.notes[0].track.id, "fresh");
        assert_eq!(restart.last_id, inc.last_id);
    }
}
