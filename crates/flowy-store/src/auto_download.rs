use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, params};

use crate::{DownloadRow, Store};

pub const AUTO_FREQUENT_KEY: &str = "downloads.auto_frequent";
pub const AUTO_LIKED_KEY: &str = "downloads.auto_liked";
pub const AUTO_QUOTA_KEY: &str = "downloads.auto_quota";
pub const AUTO_QUOTA_DEFAULT: u64 = 2 * 1024 * 1024 * 1024;
pub const WIFI_ONLY_KEY: &str = "downloads.wifi_only";
pub const WIFI_QUALITY_KEY: &str = "stream.wifi_quality";
pub const MOBILE_QUALITY_KEY: &str = "stream.mobile_quality";
const MONTH_SECONDS: i64 = 30 * 86400;

impl Store {
    pub fn auto_frequent_enabled(&self) -> bool {
        self.get(AUTO_FREQUENT_KEY)
            .unwrap_or(cfg!(target_os = "android"))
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

    pub fn set_playlist_auto_download(&self, id: i64, enabled: bool) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE playlists SET auto_download = ?2 WHERE id = ?1",
            params![id, enabled],
        )?;
        if enabled {
            self.conn().execute(
                "DELETE FROM auto_download_skipped WHERE (provider, track_id) IN
                (SELECT provider, id FROM playlist_tracks WHERE playlist_id = ?1)",
                [id],
            )?;
        }
        Ok(())
    }

    /// Eligible tracks, most played in the past 30 days first (one row per provider/id).
    pub fn auto_download_candidates(&self) -> anyhow::Result<Vec<Track>> {
        let frequent = self.auto_frequent_enabled();
        let liked = self.get::<bool>(AUTO_LIKED_KEY).unwrap_or(false);
        let now = self.now();
        let conn = self.conn();
        let mut st = conn.prepare(
            "WITH recent AS (
                SELECT provider, id, COUNT(*) AS n, MAX(seq) AS recent_seq
                FROM plays WHERE at BETWEEN ?1 AND ?2 GROUP BY provider, id
             ), eligible AS (
                SELECT provider, id, (SELECT json FROM plays p WHERE p.seq = recent.recent_seq) AS json
                    FROM recent WHERE ?3 AND n >= 3
                UNION ALL SELECT provider, id, json FROM liked WHERE ?4
                UNION ALL SELECT t.provider, t.id, t.json FROM playlist_tracks t
                    JOIN playlists p ON p.id = t.playlist_id WHERE p.auto_download = 1
             )
             SELECT e.json FROM eligible e LEFT JOIN recent r USING(provider, id)
             GROUP BY e.provider, e.id ORDER BY COALESCE(r.n,0) DESC, COALESCE(r.recent_seq,0) DESC,
                e.provider, e.id"
        )?;
        let rows = st.query_map(params![now - MONTH_SECONDS, now, frequent, liked], |r| {
            r.get::<_, String>(0)
        })?;
        Ok(rows
            .flatten()
            .filter_map(|j| serde_json::from_str(&j).ok())
            .collect())
    }

    /// A new automatic request never changes existing manual or automatic rows.
    pub fn auto_download_enqueue(&self, track: &Track) -> anyhow::Result<bool> {
        let quota = self.auto_quota();
        if quota == 0 {
            return Ok(false);
        }
        let now = self.now();
        let conn = self.conn();
        let n = conn.execute(
            "INSERT INTO downloads (provider, track_id, json, state, added_at, seq, automatic)
             SELECT ?1, ?2, ?3, 'queued', ?4, (SELECT COALESCE(MAX(seq),0)+1 FROM downloads), 1
             WHERE NOT EXISTS (SELECT 1 FROM auto_download_skipped s WHERE s.provider = ?1 AND s.track_id = ?2
                AND s.quota = ?5 AND s.play_seq = COALESCE((SELECT MAX(seq) FROM plays WHERE provider = ?1 AND id = ?2),0))
             ON CONFLICT(provider, track_id) DO NOTHING",
            params![track.provider, track.id, serde_json::to_string(track)?, now, quota as i64],
        )?;
        Ok(n > 0)
    }

    pub fn auto_download_usage(&self) -> u64 {
        self.conn().query_row("SELECT COALESCE(SUM(bytes_done),0) FROM downloads WHERE automatic = 1 AND state = 'done'",
            [], |r| r.get::<_, i64>(0)).unwrap_or(0).max(0) as u64
    }

    /// Completed automatic downloads only, ordered least played first, oldest first on ties.
    pub fn auto_download_eviction_order(&self) -> anyhow::Result<Vec<DownloadRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT provider, track_id FROM downloads d WHERE automatic = 1 AND state = 'done'
             ORDER BY (SELECT COUNT(*) FROM plays p WHERE p.provider = d.provider AND p.id = d.track_id
                       AND p.at BETWEEN ?1 AND ?2), added_at, seq"
        )?;
        let now = self.now();
        let ids = st
            .query_map(params![now - MONTH_SECONDS, now], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(st);
        drop(conn);
        Ok(ids
            .into_iter()
            .filter_map(|(p, id)| self.download_get(&p, &id))
            .collect())
    }

    /// Conditional deletion guards manual promotions. Remember evictions until the track is
    /// played again or quota changes, so a full quota does not cause repeated transfers.
    pub fn auto_download_remove(&self, track: &Track) -> anyhow::Result<Option<DownloadRow>> {
        let quota = self.auto_quota();
        let row = self.download_get(&track.provider, &track.id);
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let n = tx.execute(
            "DELETE FROM downloads WHERE provider = ?1 AND track_id = ?2 AND automatic = 1",
            params![track.provider, track.id],
        )?;
        if n == 0 {
            return Ok(None);
        }
        tx.execute("INSERT INTO auto_download_skipped (provider, track_id, play_seq, quota)
            VALUES (?1, ?2, COALESCE((SELECT MAX(seq) FROM plays WHERE provider = ?1 AND id = ?2),0), ?3)
            ON CONFLICT(provider, track_id) DO UPDATE SET play_seq = excluded.play_seq, quota = excluded.quota",
            params![track.provider,track.id,quota as i64])?;
        tx.execute(
            "UPDATE audio_cache SET pinned = 0 WHERE provider = ?1 AND track_id = ?2",
            params![track.provider, track.id],
        )?;
        tx.commit()?;
        Ok(row.filter(|r| r.automatic))
    }

    /// Clearing automatic downloads keeps the currently eligible songs suppressed until
    /// a new play or a change to the relevant settings.
    pub fn auto_download_suppress_candidates(&self) -> anyhow::Result<()> {
        let candidates = self.auto_download_candidates()?;
        let quota = self.auto_quota();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for track in candidates {
            tx.execute("INSERT INTO auto_download_skipped (provider, track_id, play_seq, quota)
                VALUES (?1, ?2, COALESCE((SELECT MAX(seq) FROM plays WHERE provider = ?1 AND id = ?2), 0), ?3)
                ON CONFLICT(provider, track_id) DO UPDATE SET play_seq = excluded.play_seq, quota = excluded.quota",
                params![track.provider, track.id, quota as i64])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn auto_download_reset_skips(&self) -> anyhow::Result<()> {
        self.conn()
            .execute("DELETE FROM auto_download_skipped", [])?;
        Ok(())
    }

    /// At most one automatically queued/running job to limit quota overshoot.
    pub fn auto_download_pending(&self) -> bool {
        self.conn().query_row("SELECT 1 FROM downloads WHERE automatic = 1 AND state IN ('queued','downloading') LIMIT 1",
            [], |_| Ok(())).optional().ok().flatten().is_some()
    }

    pub fn remember_cache_track(&self, track: &Track) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO audio_cache_tracks (provider, track_id, json) VALUES (?1,?2,?3)
            ON CONFLICT(provider,track_id) DO UPDATE SET json = excluded.json",
            params![track.provider, track.id, serde_json::to_string(track)?],
        )?;
        Ok(())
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
