//! Automatic downloads: frequently played songs and liked songs (kept within a quota and evicted
//! least-played first) and the bookkeeping of lists that follow themselves (see `downloads.rs`).
//!
//! Two kinds of download exist besides the manual ones:
//! * `automatic = 1` rows: songs picked by play count / likes. They share one quota and are the
//!   only rows an eviction may ever delete.
//! * Songs of a downloaded list that follows its list are ordinary downloads (`automatic = 0`):
//!   never counted in the quota and never evicted. One exception, on a phone: of the followed
//!   liked songs, those only a paired computer likes are `automatic = 1`. A computer's whole
//!   library must not fill the phone.

use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, params};

use crate::downloads::{DL_COL_COUNT, DL_COLS, all_paused_in, dl_row};
use crate::{DownloadRow, Store};

pub const AUTO_FREQUENT_KEY: &str = "downloads.auto_frequent";
pub const AUTO_LIKED_KEY: &str = "downloads.auto_liked";
pub const AUTO_QUOTA_KEY: &str = "downloads.auto_quota";
pub const AUTO_QUOTA_DEFAULT: u64 = 2 * 1024 * 1024 * 1024;
pub const WIFI_ONLY_KEY: &str = "downloads.wifi_only";
pub const WIFI_QUALITY_KEY: &str = "stream.wifi_quality";
pub const MOBILE_QUALITY_KEY: &str = "stream.mobile_quality";
const MONTH_SECONDS: i64 = 30 * 86400;
/// Plays within the month that make a song "frequently played".
pub const FREQUENT_MIN_PLAYS: u32 = 3;
/// When the quota is full a new song replaces an old one only if it was played at least this
/// many times more: a song at the border does not go in and out (hysteresis).
pub const EVICT_MARGIN: u32 = 2;
/// Learned candidate sizes kept (most recent first).
pub const AUTO_SIZES_CAP: usize = 4000;

/// Where an automatic download comes from (a switched-on source forgets its own suppressions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoSource {
    Frequent,
    Liked,
}

/// A song worth downloading automatically, with its rank (plays in the past 30 days).
#[derive(Debug, Clone, PartialEq)]
pub struct AutoCandidate {
    pub track: Track,
    pub plays: u32,
    pub last_play: i64,
}

/// A finished automatic download with its rank.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoRanked {
    pub row: DownloadRow,
    pub plays: u32,
    pub last_play: i64,
}

/// Plays per song within the window `?1..=?2` (`?1`, `?2` are bound by the caller).
const RECENT: &str = "recent AS (
    SELECT provider, id, COUNT(*) AS n, MAX(at) AS last_at, MAX(seq) AS last_seq
    FROM plays WHERE at BETWEEN ?1 AND ?2 GROUP BY provider, id)";

/// The songs the switched-on sources make eligible (`?3` frequent, `?4` liked, `?5` only the likes
/// of a computer), with plays.
const ELIGIBLE: &str = "eligible AS (
    SELECT r.provider AS provider, r.id AS id, r.n AS n, r.last_at AS last_at,
           (SELECT json FROM plays p WHERE p.seq = r.last_seq) AS json
        FROM recent r WHERE ?3 AND r.n >= 3
    UNION ALL
    SELECT l.provider, l.id, COALESCE(r.n, 0), COALESCE(r.last_at, 0), l.json
        FROM all_liked l LEFT JOIN recent r ON r.provider = l.provider AND r.id = l.id
        WHERE ?4 OR (?5 AND NOT l.own))";

/// Whether the row `l` of `liked` came to this phone only from its computer, by record sync: such
/// a like counts for downloads like one the computer shows (within the quota).
pub(crate) const FROM_COMPUTER: &str = "EXISTS (SELECT 1 FROM sync_record s
    WHERE s.kind = 'like' AND s.key = l.provider || ':' || l.id AND s.from_computer = 1)";

/// Every liked song: the own likes, then (on a phone) those a computer has or gets. `own`: liked
/// on this device. Needs
/// [`Store::conn_with_computer_likes`].
pub(crate) const ALL_LIKED: &str = "all_liked AS (
    SELECT l.provider, l.id, l.json, l.liked_at, l.seq,
           NOT EXISTS (SELECT 1 FROM sync_record s WHERE s.kind = 'like'
                       AND s.key = l.provider || ':' || l.id AND s.from_computer = 1) AS own
        FROM liked l
    UNION ALL
    SELECT c.provider, c.id, c.json, 9223372036854775807, c.place, c.own FROM temp.computer_likes c
        WHERE NOT EXISTS (SELECT 1 FROM liked o WHERE o.provider = c.provider AND o.id = c.id))";

/// The automatic sources as they are switched on now.
#[derive(Debug, Clone, Copy)]
struct Sources {
    frequent: bool,
    liked: bool,
    /// Phone: the downloaded liked songs follow their list, so songs a computer likes come too.
    computer: bool,
}

impl Sources {
    fn any(self) -> bool {
        self.frequent || self.liked || self.computer
    }

    /// Whether the likes of the computers matter at all.
    fn needs_computers(self) -> bool {
        self.liked || self.computer
    }
}

impl Store {
    fn auto_sources(&self) -> Sources {
        Sources {
            frequent: self.auto_frequent_enabled(),
            liked: self.auto_liked_enabled(),
            computer: self.phone
                && self
                    .conn()
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM download_collections
                                       WHERE kind = 'liked' AND auto_download = 1)",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap_or(false),
        }
    }

    pub fn auto_frequent_enabled(&self) -> bool {
        self.get(AUTO_FREQUENT_KEY)
            .unwrap_or(cfg!(target_os = "android"))
    }

    pub fn auto_liked_enabled(&self) -> bool {
        self.get::<bool>(AUTO_LIKED_KEY).unwrap_or(false)
    }

    /// Whether any automatic source is switched on (cheap: three small reads).
    pub fn auto_sources_enabled(&self) -> bool {
        self.auto_sources().any()
    }

    pub fn auto_quota(&self) -> u64 {
        self.get::<u64>(AUTO_QUOTA_KEY)
            .unwrap_or(AUTO_QUOTA_DEFAULT)
            .min(i64::MAX as u64)
    }

    pub fn playlist_auto_download(&self, id: i64) -> bool {
        self.conn()
            .query_row(
                "SELECT auto_download FROM playlists WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap_or(false)
    }

    /// Switches a local playlist's follow-up on or off. On: the playlist is recorded as a
    /// downloaded collection and its songs are downloaded (and the ones added later); they are
    /// ordinary downloads, never part of the automatic quota. Off: songs already downloaded
    /// stay, nothing new is queued.
    pub fn set_playlist_auto_download(&self, id: i64, enabled: bool) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let n = tx.execute(
            "UPDATE playlists SET auto_download = ?2 WHERE id = ?1",
            params![id, enabled],
        )?;
        if n > 0 {
            let cid = format!("{}{id}", crate::LOCAL_COLLECTION_PREFIX);
            if enabled {
                tx.execute(
                    "INSERT INTO download_collections (kind, id, title, added_at, auto_download)
                     SELECT 'playlist', ?1, name, ?2, 1 FROM playlists WHERE id = ?3
                     ON CONFLICT(kind, id) DO UPDATE SET auto_download = 1",
                    params![cid, now, id],
                )?;
            } else {
                tx.execute(
                    "UPDATE download_collections SET auto_download = 0
                     WHERE kind = 'playlist' AND id = ?1",
                    params![cid],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Eligible `provider` songs not downloaded yet, not suppressed and not removed by the user,
    /// best first: most played in the past 30 days, then most recently played, then a fixed
    /// order (so the order never shuffles between two scans). At most `limit` rows. Songs of
    /// another provider are filtered here, so they never use up the batch.
    pub fn auto_download_candidates(
        &self,
        provider: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<AutoCandidate>> {
        self.auto_download_candidates_from(provider, 0, limit)
    }

    /// [`Self::auto_download_candidates`] from position `offset` of the same order: the next
    /// page, when every song of the first one is too large for the quota.
    pub fn auto_download_candidates_from(
        &self,
        provider: &str,
        offset: usize,
        limit: usize,
    ) -> anyhow::Result<Vec<AutoCandidate>> {
        let from = self.auto_sources();
        let now = self.now();
        let quota = self.auto_quota();
        if !from.any() || all_paused_in(&self.conn())? {
            return Ok(Vec::new());
        }
        let conn = self.conn_with_computer_likes(from.needs_computers())?;
        let mut st = conn.prepare(&format!(
            "WITH {RECENT}, {ALL_LIKED}, {ELIGIBLE}
             SELECT e.json, MAX(e.n), MAX(e.last_at) FROM eligible e
             WHERE e.provider = ?8
               AND NOT EXISTS (SELECT 1 FROM downloads d
                               WHERE d.provider = e.provider AND d.track_id = e.id)
               AND NOT EXISTS (SELECT 1 FROM download_removed x
                               WHERE x.provider = e.provider AND x.track_id = e.id)
               AND NOT EXISTS (SELECT 1 FROM auto_download_skipped s
                   WHERE s.provider = e.provider AND s.track_id = e.id AND s.quota = ?6
                     AND s.play_seq = COALESCE((SELECT MAX(seq) FROM plays p
                                                WHERE p.provider = e.provider AND p.id = e.id), 0))
             GROUP BY e.provider, e.id
             ORDER BY MAX(e.n) DESC, MAX(e.last_at) DESC, e.provider, e.id
             LIMIT ?7 OFFSET ?9"
        ))?;
        let rows = st.query_map(
            params![
                now.saturating_sub(MONTH_SECONDS),
                now,
                from.frequent,
                from.liked,
                from.computer,
                quota as i64,
                limit as i64,
                provider,
                offset as i64
            ],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )?;
        Ok(rows
            .flatten()
            .filter_map(|(j, n, last)| {
                Some(AutoCandidate {
                    track: serde_json::from_str(&j).ok()?,
                    plays: n.max(0) as u32,
                    last_play: last,
                })
            })
            .collect())
    }

    /// A new automatic request never changes existing manual or automatic rows. Refused while
    /// "pause all" holds.
    pub fn auto_download_enqueue(&self, track: &Track) -> anyhow::Result<bool> {
        let quota = self.auto_quota();
        if quota == 0 {
            return Ok(false);
        }
        let now = self.now();
        let from = self.auto_sources();
        let from_computer = from.computer
            && !from.liked
            && !(from.frequent && self.auto_download_plays(track) >= FREQUENT_MIN_PLAYS);
        let conn = self.conn();
        if all_paused_in(&conn)? {
            return Ok(false);
        }
        let n = conn.execute(
            "INSERT INTO downloads (provider, track_id, json, state, added_at, seq, automatic,
                                    from_computer)
             SELECT ?1, ?2, ?3, 'queued', ?4, (SELECT COALESCE(MAX(seq),0)+1 FROM downloads), 1, ?6
             WHERE NOT EXISTS (SELECT 1 FROM auto_download_skipped s WHERE s.provider = ?1 AND s.track_id = ?2
                AND s.quota = ?5 AND s.play_seq = COALESCE((SELECT MAX(seq) FROM plays WHERE provider = ?1 AND id = ?2),0))
               AND NOT EXISTS (SELECT 1 FROM download_removed x WHERE x.provider = ?1 AND x.track_id = ?2)
             ON CONFLICT(provider, track_id) DO NOTHING",
            params![
                track.provider,
                track.id,
                serde_json::to_string(track)?,
                now,
                quota as i64,
                from_computer
            ],
        )?;
        Ok(n > 0)
    }

    /// Bytes of finished automatic downloads (what the quota limits and the settings show).
    pub fn auto_download_usage(&self) -> u64 {
        self.sum_auto_bytes("state = 'done'")
    }

    /// Finished automatic downloads plus what a running one has already written.
    pub fn auto_download_committed(&self) -> u64 {
        self.sum_auto_bytes("state IN ('done', 'downloading', 'queued')")
    }

    fn sum_auto_bytes(&self, states: &str) -> u64 {
        // TOTAL() is a float sum: it cannot overflow the way an integer SUM() raises.
        self.conn()
            .query_row(
                &format!(
                    "SELECT TOTAL(MAX(bytes_done, 0)) FROM downloads WHERE automatic = 1 AND {states}"
                ),
                [],
                |r| r.get::<_, f64>(0),
            )
            .map(|v| v.clamp(0.0, i64::MAX as f64) as u64)
            .unwrap_or(0)
    }

    /// Completed automatic downloads with their rank, worst first: least played, then played
    /// longest ago, then oldest. One query; the eviction order and the candidate order agree.
    pub fn auto_download_ranked(&self) -> anyhow::Result<Vec<AutoRanked>> {
        let now = self.now();
        let conn = self.conn();
        let cols = DL_COLS
            .split(", ")
            .map(|c| format!("d.{c}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut st = conn.prepare(&format!(
            "WITH {RECENT}
             SELECT {cols}, COALESCE(r.n, 0), COALESCE(r.last_at, 0)
             FROM downloads d LEFT JOIN recent r ON r.provider = d.provider AND r.id = d.track_id
             WHERE d.automatic = 1 AND d.state = 'done'
             ORDER BY COALESCE(r.n, 0), COALESCE(r.last_at, 0), d.added_at, d.seq"
        ))?;
        let rows = st.query_map(params![now.saturating_sub(MONTH_SECONDS), now], |r| {
            Ok((
                dl_row(r)?,
                r.get::<_, i64>(DL_COL_COUNT)?,
                r.get::<_, i64>(DL_COL_COUNT + 1)?,
            ))
        })?;
        Ok(rows
            .flatten()
            .filter_map(|(row, n, last)| {
                Some(AutoRanked {
                    row: row?,
                    plays: n.max(0) as u32,
                    last_play: last,
                })
            })
            .collect())
    }

    /// Every automatic row, whatever its state.
    pub fn auto_downloads_all(&self) -> anyhow::Result<Vec<DownloadRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {DL_COLS} FROM downloads WHERE automatic = 1 ORDER BY seq"
        ))?;
        let rows = st.query_map([], dl_row)?.flatten().flatten().collect();
        Ok(rows)
    }

    /// Conditional deletion of an automatic row (a row the user made manual meanwhile is left
    /// alone); the row is read inside the transaction, so it is exactly the one deleted.
    /// `suppress`: keep the song out of the candidates until it is played again or the quota
    /// changes (the user removed it, or it cannot be downloaded); an eviction needs no mark,
    /// the ranking keeps the song out until it ranks high enough.
    pub fn auto_download_remove(
        &self,
        track: &Track,
        suppress: bool,
    ) -> anyhow::Result<Option<DownloadRow>> {
        let quota = self.auto_quota();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let row = tx
            .query_row(
                &format!(
                    "SELECT {DL_COLS} FROM downloads
                     WHERE provider = ?1 AND track_id = ?2 AND automatic = 1"
                ),
                params![track.provider, track.id],
                dl_row,
            )
            .optional()?
            .flatten();
        let n = tx.execute(
            "DELETE FROM downloads WHERE provider = ?1 AND track_id = ?2 AND automatic = 1",
            params![track.provider, track.id],
        )?;
        if n == 0 {
            return Ok(None);
        }
        if suppress {
            tx.execute(
                "INSERT INTO auto_download_skipped (provider, track_id, play_seq, quota)
                 VALUES (?1, ?2, COALESCE((SELECT MAX(seq) FROM plays WHERE provider = ?1 AND id = ?2),0), ?3)
                 ON CONFLICT(provider, track_id) DO UPDATE SET play_seq = excluded.play_seq, quota = excluded.quota",
                params![track.provider, track.id, quota as i64],
            )?;
        }
        tx.execute(
            "UPDATE audio_cache SET pinned = 0 WHERE provider = ?1 AND track_id = ?2",
            params![track.provider, track.id],
        )?;
        tx.commit()?;
        Ok(row)
    }

    /// Deletes automatic rows that are only queued (a source was switched off meanwhile).
    pub fn auto_download_drop_queued(&self) -> anyhow::Result<usize> {
        Ok(self.conn().execute(
            "DELETE FROM downloads WHERE automatic = 1 AND state = 'queued'",
            [],
        )?)
    }

    /// Clearing automatic downloads keeps every currently eligible song suppressed until it is
    /// played again or the quota changes (one statement, whatever the number of songs).
    pub fn auto_download_suppress_eligible(&self) -> anyhow::Result<()> {
        let from = self.auto_sources();
        let now = self.now();
        let quota = self.auto_quota();
        let conn = self.conn_with_computer_likes(from.needs_computers())?;
        conn.execute(
            &format!(
                "WITH {RECENT}, {ALL_LIKED}, {ELIGIBLE}
                 INSERT INTO auto_download_skipped (provider, track_id, play_seq, quota)
                 SELECT e.provider, e.id,
                        COALESCE((SELECT MAX(seq) FROM plays p
                                  WHERE p.provider = e.provider AND p.id = e.id), 0), ?6
                 FROM eligible e WHERE true GROUP BY e.provider, e.id
                 ON CONFLICT(provider, track_id)
                     DO UPDATE SET play_seq = excluded.play_seq, quota = excluded.quota"
            ),
            params![
                now.saturating_sub(MONTH_SECONDS),
                now,
                from.frequent,
                from.liked,
                from.computer,
                quota as i64
            ],
        )?;
        Ok(())
    }

    /// Switching a source on forgets the suppressions of ITS songs only: the songs the user
    /// removed from the other source stay removed.
    pub fn auto_download_reset_skips(&self, source: AutoSource) -> anyhow::Result<()> {
        let now = self.now();
        let conn = self.conn_with_computer_likes(source == AutoSource::Liked)?;
        match source {
            AutoSource::Liked => conn.execute(
                "DELETE FROM auto_download_skipped
                     WHERE (provider, track_id) IN (SELECT provider, id FROM liked
                           UNION ALL SELECT provider, id FROM temp.computer_likes)",
                [],
            )?,
            AutoSource::Frequent => conn.execute(
                "DELETE FROM auto_download_skipped
                 WHERE (provider, track_id) IN (
                     SELECT provider, id FROM plays WHERE at BETWEEN ?1 AND ?2
                     GROUP BY provider, id HAVING COUNT(*) >= ?3)",
                params![
                    now.saturating_sub(MONTH_SECONDS),
                    now,
                    FREQUENT_MIN_PLAYS as i64
                ],
            )?,
        };
        Ok(())
    }

    /// Plays of `track` in the past 30 days (the rank the quota compares).
    pub fn auto_download_plays(&self, track: &Track) -> u32 {
        let now = self.now();
        self.conn()
            .query_row(
                "SELECT COUNT(*) FROM plays WHERE provider = ?1 AND id = ?2 AND at BETWEEN ?3 AND ?4",
                params![
                    track.provider,
                    track.id,
                    now.saturating_sub(MONTH_SECONDS),
                    now
                ],
                |r| r.get::<_, i64>(0),
            )
            .map_or(0, |n| n.max(0) as u32)
    }

    /// Whether a switched-on source still makes `track` eligible right now and the user did not
    /// remove it (checked again when its automatic download starts).
    pub fn auto_download_eligible(&self, track: &Track) -> bool {
        let from = self.auto_sources();
        if self.download_removed_by_user(&track.provider, &track.id) {
            return false;
        }
        (from.frequent && self.auto_download_plays(track) >= FREQUENT_MIN_PLAYS)
            || from.needs_computers()
                && self
                    .shown_as_liked(track)
                    .is_ok_and(|(here, computer)| (from.liked && here) || computer)
    }

    /// Whether the song is among the liked songs this device shows: (its own, a computer's).
    pub(crate) fn shown_as_liked(&self, track: &Track) -> anyhow::Result<(bool, bool)> {
        let conn = self.conn_with_computer_likes(true)?;
        Ok(conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM liked WHERE provider = ?1 AND id = ?2),
                    EXISTS(SELECT 1 FROM temp.computer_likes WHERE provider = ?1 AND id = ?2)
                    OR EXISTS(SELECT 1 FROM liked l WHERE provider = ?1 AND id = ?2
                              AND {FROM_COMPUTER})"
            ),
            params![track.provider, track.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// The liked collection was removed: the automatic downloads it brought from a computer's
    /// likes, and that no other source asks for.
    pub fn auto_downloads_of_computer_likes(&self) -> anyhow::Result<Vec<Track>> {
        if !self.phone || self.auto_liked_enabled() {
            return Ok(Vec::new());
        }
        let frequent = self.auto_frequent_enabled();
        let now = self.now();
        let conn = self.conn();
        let rows: Vec<String> = conn
            .prepare(
                "SELECT d.json FROM downloads d
                 WHERE d.automatic = 1 AND d.from_computer = 1
                   AND NOT (?1 AND (SELECT COUNT(*) FROM plays p
                                    WHERE p.provider = d.provider AND p.id = d.track_id
                                      AND p.at BETWEEN ?2 AND ?3) >= ?4)",
            )?
            .query_map(
                params![
                    frequent,
                    now.saturating_sub(MONTH_SECONDS),
                    now,
                    FREQUENT_MIN_PLAYS as i64
                ],
                |r| r.get(0),
            )?
            .collect::<Result<_, _>>()?;
        Ok(rows
            .iter()
            .filter_map(|j| serde_json::from_str(j).ok())
            .collect())
    }

    /// Deletes queued automatic rows that no switched-on source makes eligible any more (one
    /// source of two was switched off, the song was unliked, removed by the user).
    pub fn auto_download_drop_ineligible(&self) -> anyhow::Result<usize> {
        let from = self.auto_sources();
        let now = self.now();
        let conn = self.conn_with_computer_likes(from.needs_computers())?;
        Ok(conn.execute(
            &format!(
                "DELETE FROM downloads
             WHERE automatic = 1 AND state = 'queued'
               AND (EXISTS (SELECT 1 FROM download_removed x
                            WHERE x.provider = downloads.provider AND x.track_id = downloads.track_id)
                    OR NOT ((?1 AND (SELECT COUNT(*) FROM plays p
                                     WHERE p.provider = downloads.provider AND p.id = downloads.track_id
                                       AND p.at BETWEEN ?3 AND ?4) >= ?5)
                            OR (?2 AND EXISTS (SELECT 1 FROM liked l
                                     WHERE l.provider = downloads.provider AND l.id = downloads.track_id))
                            OR (?6 AND EXISTS (SELECT 1 FROM temp.computer_likes l
                                     WHERE l.provider = downloads.provider AND l.id = downloads.track_id))
                            OR (?6 AND EXISTS (SELECT 1 FROM liked l
                                     WHERE l.provider = downloads.provider AND l.id = downloads.track_id
                                       AND {FROM_COMPUTER}))))"
            ),
            params![
                from.frequent,
                from.liked,
                now.saturating_sub(MONTH_SECONDS),
                now,
                FREQUENT_MIN_PLAYS as i64,
                from.needs_computers()
            ],
        )?)
    }

    /// The size learned for `track` at download quality `quality` (see
    /// [`Self::auto_size_learn`]).
    pub fn auto_size(&self, track: &Track, quality: &str) -> Option<u64> {
        self.conn()
            .query_row(
                "SELECT bytes FROM auto_download_sizes
                 WHERE provider = ?1 AND track_id = ?2 AND quality = ?3",
                params![track.provider, track.id, quality],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .ok()
            .flatten()
            .map(|b| b.max(0) as u64)
    }

    /// Remembers the real size of an automatic candidate (from the stream, or the finished
    /// file): the quota then judges it without asking the network again. The table keeps the
    /// most recent [`AUTO_SIZES_CAP`] entries.
    pub fn auto_size_learn(&self, track: &Track, quality: &str, bytes: u64) -> anyhow::Result<()> {
        let now = self.now();
        let conn = self.conn();
        conn.execute(
            "INSERT INTO auto_download_sizes (provider, track_id, quality, bytes, learned_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(provider, track_id, quality)
                 DO UPDATE SET bytes = excluded.bytes, learned_at = excluded.learned_at",
            params![
                track.provider,
                track.id,
                quality,
                bytes.min(i64::MAX as u64) as i64,
                now
            ],
        )?;
        conn.execute(
            "DELETE FROM auto_download_sizes WHERE rowid IN (
                 SELECT rowid FROM auto_download_sizes ORDER BY learned_at DESC
                 LIMIT -1 OFFSET ?1)",
            params![AUTO_SIZES_CAP as i64],
        )?;
        Ok(())
    }

    /// At most one automatically queued/running job to limit quota overshoot. One the user paused
    /// keeps the place: the next song does not start in its stead.
    pub fn auto_download_pending(&self) -> bool {
        self.conn().query_row("SELECT 1 FROM downloads WHERE automatic = 1 AND state IN ('queued','downloading','paused') LIMIT 1",
            [], |_| Ok(())).optional().ok().flatten().is_some()
    }

    /// Remembers the metadata of a track whose audio is cached (for the offline-ready list).
    pub fn remember_cache_track(&self, track: &Track) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO audio_cache_tracks (provider, track_id, json) VALUES (?1,?2,?3)
            ON CONFLICT(provider,track_id) DO UPDATE SET json = excluded.json",
            params![track.provider, track.id, serde_json::to_string(track)?],
        )?;
        Ok(())
    }

    /// How many tracks have remembered cache metadata (each has a cached file).
    pub fn audio_cache_tracks_count(&self) -> usize {
        self.conn()
            .query_row("SELECT COUNT(*) FROM audio_cache_tracks", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(0)
            .max(0) as usize
    }

    /// Only complete cache entries, with metadata from downloads, cache or existing library/history.
    pub fn offline_ready_tracks(&self) -> anyhow::Result<Vec<Track>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT COALESCE(
                (SELECT json FROM downloads d WHERE d.provider = c.provider AND d.track_id = c.track_id AND d.state = 'done'),
                (SELECT json FROM audio_cache_tracks m WHERE m.provider = c.provider AND m.track_id = c.track_id),
                (SELECT json FROM plays p WHERE p.provider = c.provider AND p.id = c.track_id ORDER BY at DESC,seq DESC LIMIT 1),
                (SELECT json FROM liked l WHERE l.provider = c.provider AND l.id = c.track_id),
                (SELECT json FROM playlist_tracks t WHERE t.provider = c.provider AND t.id = c.track_id LIMIT 1))
             FROM audio_cache c WHERE complete = 1
             GROUP BY c.provider,c.track_id ORDER BY MAX(c.last_played) DESC,c.provider,c.track_id"
        )?;
        let rows = st.query_map([], |r| r.get::<_, Option<String>>(0))?;
        Ok(rows
            .flatten()
            .flatten()
            .filter_map(|j| serde_json::from_str(&j).ok())
            .collect())
    }
}
