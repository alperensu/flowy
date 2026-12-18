//! Two small side tables kept outside the numbered migrations (see `ENSURED_TABLES`):
//! the user's "play another recording" choice per track, and how an imported track was matched.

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
