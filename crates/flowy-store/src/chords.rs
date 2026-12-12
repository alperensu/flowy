//! Akor çözümlemesi önbelleği: parça başına JSON (içeriği `flowy-chords` yorumlar).

use rusqlite::{OptionalExtension, params};

use crate::Store;

/// Bu kadar parçadan sonra en eskiler silinir.
const MAX_ROWS: i64 = 500;

impl Store {
    /// Kayıtlı çözümleme; sürüm uyuşmuyorsa `None` (yeniden hesaplanır). Okuma kaydı tazeler:
    /// sık dinlenen eski parçalar budamada yeni ama tek seferlik olanlardan önce gitmez.
    pub fn chords_get(&self, provider: &str, track_id: &str, version: u32) -> Option<String> {
        let now = self.now();
        let conn = self.conn();
        let data: Option<String> = conn
            .query_row(
                "SELECT data FROM chord_analysis WHERE provider = ?1 AND track_id = ?2 AND version = ?3",
                params![provider, track_id, version],
                |r| r.get(0),
            )
            .optional()
            .ok()?;
        if data.is_some() {
            let _ = conn.execute(
                "UPDATE chord_analysis SET created_at = ?3 WHERE provider = ?1 AND track_id = ?2",
                params![provider, track_id, now],
            );
        }
        data
    }

    pub fn chords_put(
        &self,
        provider: &str,
        track_id: &str,
        version: u32,
        data: &str,
    ) -> anyhow::Result<()> {
        let now = self.now();
        let conn = self.conn();
        conn.execute(
            "INSERT INTO chord_analysis (provider, track_id, version, data, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(provider, track_id) DO UPDATE SET version = excluded.version,
                 data = excluded.data, created_at = excluded.created_at",
            params![provider, track_id, version, data, now],
        )?;
        conn.execute(
            "DELETE FROM chord_analysis WHERE rowid IN (
                 SELECT rowid FROM chord_analysis ORDER BY created_at DESC LIMIT -1 OFFSET ?1)",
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
        assert_eq!(st.chords_get("yt", "a", 1), None);
        st.chords_put("yt", "a", 1, "{\"x\":1}").unwrap();
        assert_eq!(st.chords_get("yt", "a", 1).as_deref(), Some("{\"x\":1}"));
        assert_eq!(st.chords_get("yt", "a", 2), None);
        assert_eq!(st.chords_get("yt", "b", 1), None);
        st.chords_put("yt", "a", 2, "{}").unwrap();
        assert_eq!(st.chords_get("yt", "a", 2).as_deref(), Some("{}"));
        assert_eq!(st.chords_get("yt", "a", 1), None);
    }

    #[test]
    fn reading_a_row_keeps_it_from_being_pruned() {
        let tick = std::sync::atomic::AtomicI64::new(1000);
        let st = Store::open_in_memory()
            .unwrap()
            .with_clock(std::sync::Arc::new(move || {
                tick.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }));
        st.chords_put("yt", "old", 1, "{}").unwrap();
        for i in 0..MAX_ROWS - 1 {
            st.chords_put("yt", &format!("t{i}"), 1, "{}").unwrap();
        }
        // "old" en eski satırdır; okununca tazelenir, sonraki ekleme onu değil t0'ı budar.
        assert!(st.chords_get("yt", "old", 1).is_some());
        st.chords_put("yt", "fresh", 1, "{}").unwrap();
        assert!(st.chords_get("yt", "old", 1).is_some());
        assert!(st.chords_get("yt", "t0", 1).is_none());
    }

    #[test]
    fn old_rows_are_pruned() {
        let st = Store::open_in_memory().unwrap();
        for i in 0..(MAX_ROWS + 5) {
            st.chords_put("yt", &format!("t{i}"), 1, "{}").unwrap();
        }
        let n: i64 = st
            .conn()
            .query_row("SELECT COUNT(*) FROM chord_analysis", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, MAX_ROWS);
    }
}
