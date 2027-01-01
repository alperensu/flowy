//! Song-specific start and end trim. Values stay local and are validated by the player.

use rusqlite::{OptionalExtension, params};

use crate::Store;

/// Songs that may carry a trim; a new song beyond this is refused.
pub const MAX_SONG_TRIMS: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SongTrim {
    pub start_ms: u64,
    /// `None`: the song's own end (only the start is trimmed).
    pub end_ms: Option<u64>,
}

impl Store {
    /// The trim set for this recording of the song (empty: the song's own). Broken rows
    /// (negative numbers, text) read as no trim.
    pub fn song_trim(
        &self,
        provider: &str,
        id: &str,
        recording: &str,
    ) -> anyhow::Result<Option<SongTrim>> {
        let row = self
            .conn()
            .query_row(
                "SELECT start_ms, end_ms FROM song_trim
                 WHERE provider = ?1 AND id = ?2 AND recording = ?3",
                params![provider, id, recording],
                |r| Ok((r.get::<_, i64>(0).ok(), r.get::<_, Option<i64>>(1).ok())),
            )
            .optional()?;
        Ok(row.and_then(|(start, end)| {
            let start_ms = u64::try_from(start?).ok()?;
            let end_ms = match end? {
                Some(end) => Some(u64::try_from(end).ok()?),
                None => None,
            };
            Some(SongTrim { start_ms, end_ms })
        }))
    }

    pub fn set_song_trim(
        &self,
        provider: &str,
        id: &str,
        recording: &str,
        trim: SongTrim,
    ) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO song_trim (provider, id, start_ms, end_ms, updated_at, recording)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (provider, id, recording) DO UPDATE SET
                start_ms = excluded.start_ms, end_ms = excluded.end_ms,
                updated_at = excluded.updated_at",
            params![
                provider,
                id,
                i64::try_from(trim.start_ms)?,
                trim.end_ms.map(i64::try_from).transpose()?,
                now,
                recording
            ],
        )?;
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM song_trim", [], |r| r.get(0))?;
        anyhow::ensure!(
            count <= MAX_SONG_TRIMS as i64,
            "kırpılan şarkı sınırına ulaşıldı"
        );
        tx.commit()?;
        Ok(())
    }

    pub fn forget_song_trim(
        &self,
        provider: &str,
        id: &str,
        recording: &str,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM song_trim WHERE provider = ?1 AND id = ?2 AND recording = ?3",
            params![provider, id, recording],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn song_trim_is_stored_replaced_and_forgotten_per_song_and_recording() {
        let store = Store::open_in_memory().unwrap();
        let trim = SongTrim {
            start_ms: 12_000,
            end_ms: Some(80_000),
        };
        let read = |p: &str, rec: &str| store.song_trim(p, "a", rec).unwrap();
        assert_eq!(read("ytmusic", ""), None);
        store.set_song_trim("ytmusic", "a", "", trim).unwrap();
        assert_eq!(read("ytmusic", ""), Some(trim));
        let replacement = SongTrim {
            start_ms: 20_000,
            end_ms: None,
        };
        store
            .set_song_trim("ytmusic", "a", "ytmusic:b", replacement)
            .unwrap();
        store.set_song_trim("local", "a", "", trim).unwrap();
        // Another recording never replaces the trim of the song's own.
        assert_eq!(read("ytmusic", "ytmusic:b"), Some(replacement));
        assert_eq!(read("ytmusic", ""), Some(trim));
        store
            .set_song_trim("ytmusic", "a", "", replacement)
            .unwrap();
        assert_eq!(read("ytmusic", ""), Some(replacement));
        assert_eq!(read("local", ""), Some(trim));
        store.forget_song_trim("ytmusic", "a", "").unwrap();
        assert_eq!(read("ytmusic", ""), None);
        assert_eq!(read("ytmusic", "ytmusic:b"), Some(replacement));
    }

    #[test]
    fn broken_stored_values_read_as_no_trim() {
        let store = Store::open_in_memory().unwrap();
        for (id, start, end) in [
            ("neg", "-5", "NULL"),
            ("end", "0", "-1"),
            ("text", "'x'", "90"),
        ] {
            store
                .conn()
                .execute_batch(&format!(
                    "INSERT INTO song_trim VALUES ('p', '{id}', '', {start}, {end}, 1)"
                ))
                .unwrap();
            assert_eq!(store.song_trim("p", id, "").unwrap(), None, "{id}");
        }
    }

    #[test]
    fn a_song_beyond_the_limit_is_refused_but_stored_ones_still_change() {
        let store = Store::open_in_memory().unwrap();
        store
            .conn()
            .execute_batch(&format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {MAX_SONG_TRIMS})
                 INSERT INTO song_trim SELECT 'p', 's' || i, '', 1, NULL, 1 FROM n"
            ))
            .unwrap();
        let trim = SongTrim {
            start_ms: 5_000,
            end_ms: None,
        };
        assert!(store.set_song_trim("p", "new", "", trim).is_err());
        assert_eq!(store.song_trim("p", "new", "").unwrap(), None);
        store.set_song_trim("p", "s1", "", trim).unwrap();
    }
}
