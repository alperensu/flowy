//! Index of the on-disk audio cache (files live in `flowy-audio`'s `AudioCache` directory).
//!
//! One row per cache file (`stem` = hashed provider + track id + format). Partial files are
//! registered when created (`complete = 0`) so a crash between "file finished" and "row
//! updated" is repaired at startup. Pinned rows (downloads) are never evicted.

use rusqlite::{OptionalExtension, params};

use crate::Store;

/// Remembered metadata without a complete cached file of the same track goes.
pub(crate) const PRUNE_CACHE_TRACKS: &str = "DELETE FROM audio_cache_tracks
     WHERE NOT EXISTS (SELECT 1 FROM audio_cache c
                       WHERE c.provider = audio_cache_tracks.provider
                         AND c.track_id = audio_cache_tracks.track_id AND c.complete = 1);";

/// Setting: byte cap for the (unpinned) audio cache; 0 disables caching of played tracks.
pub const CACHE_MAX_BYTES_KEY: &str = "cache.max_bytes";
/// Default cap: 2 GiB.
pub const CACHE_MAX_BYTES_DEFAULT: u64 = 2 * 1024 * 1024 * 1024;
/// Setting: `"off" | "next" | "next2"` (default `"next"`).
pub const CACHE_PREFETCH_KEY: &str = "cache.prefetch";
/// Setting: `"best" | "saver"` (default `"best"`).
pub const DOWNLOADS_QUALITY_KEY: &str = "downloads.quality";

/// Each play is worth this much recency in the eviction order (capped at `PLAY_WEIGHT_CAP` plays).
const PLAY_WEIGHT_SECS: i64 = 24 * 3600;
const PLAY_WEIGHT_CAP: i64 = 14;

#[derive(Debug, Clone, PartialEq)]
pub struct CacheRow {
    pub stem: String,
    pub provider: String,
    pub track_id: String,
    pub format: String,
    pub bytes: u64,
    pub complete: bool,
    pub pinned: bool,
    pub loudness_db: Option<f32>,
    pub last_played: i64,
    pub play_count: u32,
}

/// Totals of the audio cache index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheUsage {
    /// Bytes of evictable (unpinned) entries.
    pub cached_bytes: u64,
    /// Bytes of pinned (downloaded) entries.
    pub pinned_bytes: u64,
    pub entries: u32,
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CacheRow> {
    Ok(CacheRow {
        stem: r.get(0)?,
        provider: r.get(1)?,
        track_id: r.get(2)?,
        format: r.get(3)?,
        bytes: r.get::<_, i64>(4)?.max(0) as u64,
        complete: r.get::<_, i64>(5)? != 0,
        pinned: r.get::<_, i64>(6)? != 0,
        loudness_db: r.get::<_, Option<f64>>(7)?.map(|v| v as f32),
        last_played: r.get(8)?,
        play_count: r.get::<_, i64>(9)?.clamp(0, u32::MAX as i64) as u32,
    })
}

const COLS: &str = "stem, provider, track_id, format, bytes, complete, pinned, loudness_db, \
                    last_played, play_count";

impl Store {
    /// Registers a (partial) cache file. An existing row keeps its state, pin and play count.
    pub fn audio_cache_register(
        &self,
        stem: &str,
        provider: &str,
        track_id: &str,
        format: &str,
        bytes: u64,
        loudness_db: Option<f32>,
    ) -> anyhow::Result<()> {
        let now = self.now();
        self.conn().execute(
            "INSERT INTO audio_cache (stem, provider, track_id, format, bytes, loudness_db,
                 created_at, last_played)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(stem) DO UPDATE SET bytes = excluded.bytes,
                 loudness_db = COALESCE(excluded.loudness_db, audio_cache.loudness_db)",
            params![
                stem,
                provider,
                track_id,
                format,
                bytes as i64,
                loudness_db.map(f64::from),
                now
            ],
        )?;
        Ok(())
    }

    /// Marks a registered entry complete with its verified length. False if no row exists.
    pub fn audio_cache_complete(&self, stem: &str, bytes: u64) -> anyhow::Result<bool> {
        let n = self.conn().execute(
            "UPDATE audio_cache SET complete = 1, bytes = ?2 WHERE stem = ?1",
            params![stem, bytes as i64],
        )?;
        Ok(n > 0)
    }

    pub fn audio_cache_get(&self, stem: &str) -> Option<CacheRow> {
        self.conn()
            .query_row(
                &format!("SELECT {COLS} FROM audio_cache WHERE stem = ?1"),
                params![stem],
                row,
            )
            .optional()
            .ok()?
    }

    /// The best complete entry of a track (pinned first, then the largest file).
    pub fn audio_cache_find(&self, provider: &str, track_id: &str) -> Option<CacheRow> {
        self.conn()
            .query_row(
                &format!(
                    "SELECT {COLS} FROM audio_cache
                     WHERE provider = ?1 AND track_id = ?2 AND complete = 1
                     ORDER BY pinned DESC, bytes DESC LIMIT 1"
                ),
                params![provider, track_id],
                row,
            )
            .optional()
            .ok()?
    }

    /// Records a play from the cache (recency and play count drive eviction).
    pub fn audio_cache_touch(&self, stem: &str) -> anyhow::Result<()> {
        let now = self.now();
        self.conn().execute(
            "UPDATE audio_cache SET last_played = ?2, play_count = play_count + 1
             WHERE stem = ?1",
            params![stem, now],
        )?;
        Ok(())
    }

    pub fn audio_cache_set_pinned(&self, stem: &str, pinned: bool) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE audio_cache SET pinned = ?2 WHERE stem = ?1",
            params![stem, pinned as i64],
        )?;
        Ok(())
    }

    pub fn audio_cache_remove(&self, stem: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        let track: Option<(String, String)> = conn
            .query_row(
                "SELECT provider, track_id FROM audio_cache WHERE stem = ?1",
                params![stem],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        conn.execute("DELETE FROM audio_cache WHERE stem = ?1", params![stem])?;
        // The remembered metadata of a track goes with its last cached file (it must not
        // outlive "clear the audio cache").
        if let Some((provider, track_id)) = track {
            conn.execute(
                "DELETE FROM audio_cache_tracks WHERE provider = ?1 AND track_id = ?2
                 AND NOT EXISTS (SELECT 1 FROM audio_cache c
                                 WHERE c.provider = ?1 AND c.track_id = ?2)",
                params![provider, track_id],
            )?;
        }
        Ok(())
    }

    /// Deletes remembered metadata whose track has no complete cached file (history and cache
    /// clearing call it; so does every start).
    pub fn audio_cache_tracks_prune(&self) -> anyhow::Result<()> {
        self.conn().execute_batch(PRUNE_CACHE_TRACKS)?;
        Ok(())
    }

    pub fn audio_cache_all(&self) -> anyhow::Result<Vec<CacheRow>> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!("SELECT {COLS} FROM audio_cache"))?;
        let rows = st.query_map([], row)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn audio_cache_usage(&self) -> CacheUsage {
        self.conn()
            .query_row(
                "SELECT COALESCE(SUM(CASE WHEN pinned = 0 THEN bytes END), 0),
                        COALESCE(SUM(CASE WHEN pinned = 1 THEN bytes END), 0), COUNT(*)
                 FROM audio_cache",
                [],
                |r| {
                    Ok(CacheUsage {
                        cached_bytes: r.get::<_, i64>(0)?.max(0) as u64,
                        pinned_bytes: r.get::<_, i64>(1)?.max(0) as u64,
                        entries: r.get::<_, i64>(2)?.max(0) as u32,
                    })
                },
            )
            .unwrap_or_default()
    }

    /// Stems to delete so that evictable bytes fit `max_bytes`: least valuable first
    /// (last play, plus one day per play up to 14). Pinned entries, entries of a pending
    /// download and `keep` (files in use) are never chosen.
    pub fn audio_cache_evict_plan(&self, max_bytes: u64, keep: &[String]) -> Vec<String> {
        let conn = self.conn();
        let Ok(mut st) = conn.prepare(
            "SELECT c.stem, c.bytes FROM audio_cache c
             WHERE c.pinned = 0 AND NOT EXISTS (
                 SELECT 1 FROM downloads d WHERE d.stem = c.stem
                     OR (d.provider = c.provider AND d.track_id = c.track_id
                         AND d.state IN ('queued', 'downloading', 'paused')))
             ORDER BY c.last_played + MIN(c.play_count, ?1) * ?2 ASC, c.stem",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = st.query_map(params![PLAY_WEIGHT_CAP, PLAY_WEIGHT_SECS], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?.max(0) as u64))
        }) else {
            return Vec::new();
        };
        let rows: Vec<(String, u64)> = rows.flatten().collect();
        let mut total: u64 = rows.iter().map(|(_, b)| *b).sum();
        let mut out = Vec::new();
        for (stem, bytes) in rows {
            if total <= max_bytes {
                break;
            }
            if keep.contains(&stem) {
                continue;
            }
            total = total.saturating_sub(bytes);
            out.push(stem);
        }
        out
    }
}
