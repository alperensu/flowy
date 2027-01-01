//! Measured beat grids per track (`track_beats`), derived from the cached audio file and so
//! safe to drop. A song with no clear pulse is stored too, so it is not measured again.

use rusqlite::{OptionalExtension, params};

use crate::Store;

/// Rows kept; the oldest are pruned beyond this.
const MAX_ROWS: i64 = 5000;

/// `(period_ms, anchor_ms)` of the pulse at the start and at the end of a song.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StoredBeats {
    pub head: Option<(f64, f64)>,
    pub tail: Option<(f64, f64)>,
}

impl Store {
    /// `None` when not measured (by this `version`).
    pub fn beats_get(&self, provider: &str, track_id: &str, version: u32) -> Option<StoredBeats> {
        let pair = |a: Option<f64>, b: Option<f64>| a.zip(b);
        self.conn()
            .query_row(
                "SELECT head_period, head_anchor, tail_period, tail_anchor FROM track_beats
                 WHERE provider = ?1 AND track_id = ?2 AND version = ?3",
                params![provider, track_id, version],
                |r| {
                    // A broken value reads as "no pulse".
                    let at = |i| r.get::<_, Option<f64>>(i).ok().flatten();
                    Ok(StoredBeats {
                        head: pair(at(0), at(1)),
                        tail: pair(at(2), at(3)),
                    })
                },
            )
            .optional()
            .ok()?
    }

    /// Another recording plays for this track now: its measurement no longer holds.
    pub fn beats_forget(&self, provider: &str, track_id: &str) {
        let _ = self.conn().execute(
            "DELETE FROM track_beats WHERE provider = ?1 AND track_id = ?2",
            params![provider, track_id],
        );
    }

    pub fn beats_put(
        &self,
        provider: &str,
        track_id: &str,
        version: u32,
        beats: StoredBeats,
    ) -> anyhow::Result<()> {
        let now = self.now();
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO track_beats (provider, track_id, version, head_period,
                 head_anchor, tail_period, tail_anchor, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                provider,
                track_id,
                version,
                beats.head.map(|g| g.0),
                beats.head.map(|g| g.1),
                beats.tail.map(|g| g.0),
                beats.tail.map(|g| g.1),
                now
            ],
        )?;
        conn.execute(
            "DELETE FROM track_beats WHERE (provider, track_id) IN (
                 SELECT provider, track_id FROM track_beats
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
    fn put_get_version_and_a_song_without_a_pulse() {
        let st = Store::open_in_memory().unwrap();
        assert_eq!(st.beats_get("yt", "a", 1), None);
        let beats = StoredBeats {
            head: Some((500.0, 12.5)),
            tail: None,
        };
        st.beats_put("yt", "a", 1, beats).unwrap();
        assert_eq!(st.beats_get("yt", "a", 1), Some(beats));
        assert_eq!(st.beats_get("yt", "a", 2), None);
        st.beats_put("yt", "a", 2, StoredBeats::default()).unwrap();
        assert_eq!(st.beats_get("yt", "a", 2), Some(StoredBeats::default()));
        assert_eq!(st.beats_get("yt", "a", 1), None);
        st.beats_forget("yt", "a");
        assert_eq!(st.beats_get("yt", "a", 2), None);
    }
}
