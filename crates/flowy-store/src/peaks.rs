//! Waveform peaks per track (`track_peaks`): a small fixed-size byte vector the player bar draws
//! behind the progress slider. Derived from the cached audio file, so it is safe to drop; the
//! table is created idempotently (`schema::ENSURED_TABLES`).

use rusqlite::{OptionalExtension, params};

use crate::Store;

/// Rows kept; the oldest are pruned beyond this.
const MAX_ROWS: i64 = 2000;

impl Store {
    /// Stored peaks; `None` when absent or computed by another `version` (recomputed then).
    /// Reading refreshes the row so often-played tracks outlive one-off ones when pruning.
    pub fn peaks_get(&self, provider: &str, track_id: &str, version: u32) -> Option<Vec<u8>> {
        let now = self.now();
        let conn = self.conn();
        let data: Option<Vec<u8>> = conn
            .query_row(
                "SELECT peaks FROM track_peaks WHERE provider = ?1 AND track_id = ?2 AND version = ?3",
                params![provider, track_id, version],
                |r| r.get(0),
            )
            .optional()
            .ok()?;
        if data.is_some() {
            let _ = conn.execute(
                "UPDATE track_peaks SET created_at = ?3 WHERE provider = ?1 AND track_id = ?2",
                params![provider, track_id, now],
            );
        }
        data
    }

    pub fn peaks_put(
        &self,
        provider: &str,
        track_id: &str,
        version: u32,
        peaks: &[u8],
    ) -> anyhow::Result<()> {
        let now = self.now();
        let conn = self.conn();
        conn.execute(
            "INSERT INTO track_peaks (provider, track_id, version, peaks, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(provider, track_id) DO UPDATE SET version = excluded.version,
                 peaks = excluded.peaks, created_at = excluded.created_at",
            params![provider, track_id, version, peaks, now],
        )?;
        conn.execute(
            "DELETE FROM track_peaks WHERE (provider, track_id) IN (
                 SELECT provider, track_id FROM track_peaks
                 ORDER BY created_at DESC, provider, track_id LIMIT -1 OFFSET ?1)",
            params![MAX_ROWS],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_get_and_version() {
        let st = Store::open_in_memory().unwrap();
        assert_eq!(st.peaks_get("yt", "a", 1), None);
        st.peaks_put("yt", "a", 1, &[1, 2, 3]).unwrap();
        assert_eq!(st.peaks_get("yt", "a", 1), Some(vec![1, 2, 3]));
        assert_eq!(st.peaks_get("yt", "a", 2), None);
        assert_eq!(st.peaks_get("yt", "b", 1), None);
        st.peaks_put("yt", "a", 2, &[9]).unwrap();
        assert_eq!(st.peaks_get("yt", "a", 2), Some(vec![9]));
        assert_eq!(st.peaks_get("yt", "a", 1), None);
    }

    #[test]
    fn old_rows_are_pruned() {
        let st = Store::open_in_memory().unwrap();
        for i in 0..(MAX_ROWS + 5) {
            st.peaks_put("yt", &format!("t{i}"), 1, &[1]).unwrap();
        }
        let n: i64 = st
            .conn()
            .query_row("SELECT COUNT(*) FROM track_peaks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, MAX_ROWS);
    }

    #[test]
    fn the_table_creation_is_idempotent() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::schema::migrate(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO track_peaks VALUES ('yt', 'a', 1, x'0102', 1)",
            [],
        )
        .unwrap();
        // Opening again keeps the data and does not fail.
        crate::schema::migrate(&mut conn).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM track_peaks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }
}
