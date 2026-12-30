//! Smart shuffle ("Akıllı Karıştırma") state: which playlists have it on, and the recommended
//! tracks the user asked never to be offered again ("Bunu önerme").

use std::collections::HashSet;

/// Rejected recommendations kept on disk; older ones are pruned.
pub const MAX_BLOCKED: usize = 5000;

use rusqlite::params;

use crate::Store;

impl Store {
    /// Turns smart shuffle on or off for a playlist (`playlist_key` as in `QueueSource`,
    /// e.g. `local:3`).
    pub fn set_smart_shuffle(&self, playlist_key: &str, on: bool) -> anyhow::Result<()> {
        let conn = self.conn();
        if on {
            conn.execute(
                "INSERT OR IGNORE INTO smart_shuffle (playlist_key) VALUES (?1)",
                params![playlist_key],
            )?;
        } else {
            conn.execute(
                "DELETE FROM smart_shuffle WHERE playlist_key = ?1",
                params![playlist_key],
            )?;
        }
        Ok(())
    }

    pub fn smart_shuffle(&self, playlist_key: &str) -> anyhow::Result<bool> {
        let conn = self.conn();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM smart_shuffle WHERE playlist_key = ?1",
            params![playlist_key],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Never offer this track as a recommendation again.
    /// The newest [`MAX_BLOCKED`] blocks are kept; the oldest are pruned.
    pub fn block_recommendation(&self, provider: &str, track_id: &str) -> anyhow::Result<()> {
        self.block_recommendation_capped(provider, track_id, MAX_BLOCKED)
    }

    /// [`Store::block_recommendation`] that also keeps what the song is, so that other
    /// versions of it stay out of the generated lists.
    pub fn block_recommendation_track(
        &self,
        track: &flowy_plugin_api::Track,
    ) -> anyhow::Result<()> {
        self.block_recommendation(&track.provider, &track.id)?;
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO rec_blocked_songs (provider, track_id, json)
             VALUES (?1, ?2, ?3)",
            params![track.provider, track.id, serde_json::to_string(track)?],
        )?;
        conn.execute(
            "DELETE FROM rec_blocked_songs WHERE (provider, track_id) NOT IN
                 (SELECT provider, track_id FROM rec_blocked)",
            [],
        )?;
        Ok(())
    }

    fn block_recommendation_capped(
        &self,
        provider: &str,
        track_id: &str,
        cap: usize,
    ) -> anyhow::Result<()> {
        let now = self.now();
        let conn = self.conn();
        conn.execute(
            "INSERT OR IGNORE INTO rec_blocked (provider, track_id, blocked_at) VALUES (?1, ?2, ?3)",
            params![provider, track_id, now],
        )?;
        conn.execute(
            "DELETE FROM rec_blocked WHERE (provider, track_id) IN (
                 SELECT provider, track_id FROM rec_blocked
                 ORDER BY (provider = ?2 AND track_id = ?3) DESC, blocked_at DESC
                 LIMIT -1 OFFSET ?1)",
            params![cap as i64, provider, track_id],
        )?;
        Ok(())
    }

    /// Undo only the permanent rejection. A separate snooze or playback block still applies.
    pub fn unblock_recommendation(&self, provider: &str, track_id: &str) -> anyhow::Result<()> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM rec_blocked WHERE provider = ?1 AND track_id = ?2",
            params![provider, track_id],
        )?;
        tx.execute(
            "DELETE FROM rec_blocked_songs WHERE provider = ?1 AND track_id = ?2",
            params![provider, track_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// `provider:id` keys of the tracks blocked from recommendations, for good ("Bunu önerme")
    /// or for now (snoozed).
    pub fn blocked_recommendations(&self) -> anyhow::Result<HashSet<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT provider, track_id FROM rec_blocked")?;
        let rows = stmt.query_map([], |r| {
            Ok(format!(
                "{}:{}",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?
            ))
        })?;
        let mut keys: HashSet<String> = rows.collect::<Result<_, _>>()?;
        drop(stmt);
        drop(conn);
        keys.extend(self.snoozed_keys()?);
        Ok(keys)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_shuffle_flag_is_per_playlist_and_persists() {
        let dir = std::env::temp_dir().join(format!("flowy-smart-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite");
        {
            let s = Store::open(&path).unwrap();
            assert!(!s.smart_shuffle("local:1").unwrap());
            s.set_smart_shuffle("local:1", true).unwrap();
            s.set_smart_shuffle("local:1", true).unwrap();
            assert!(s.smart_shuffle("local:1").unwrap());
            assert!(!s.smart_shuffle("local:2").unwrap());
        }
        // Reopened database: the flag survived.
        let s = Store::open(&path).unwrap();
        assert!(s.smart_shuffle("local:1").unwrap());
        s.set_smart_shuffle("local:1", false).unwrap();
        assert!(!s.smart_shuffle("local:1").unwrap());
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_a_playlist_forgets_its_flag() {
        let s = Store::open_in_memory().unwrap();
        let id = s.create_playlist("Liste", None).unwrap();
        let key = format!("local:{id}");
        s.set_smart_shuffle(&key, true).unwrap();
        s.delete_playlist(id).unwrap();
        assert!(!s.smart_shuffle(&key).unwrap());
    }

    #[test]
    fn blocked_recommendations_keep_only_the_newest() {
        let s = Store::open_in_memory().unwrap();
        for n in 0..8 {
            s.block_recommendation_capped("yt", &format!("t{n}"), 3)
                .unwrap();
        }
        let blocked = s.blocked_recommendations().unwrap();
        assert_eq!(blocked.len(), 3);
        assert!(blocked.contains("yt:t7"), "the newest block is always kept");
    }

    #[test]
    fn blocked_recommendations_are_remembered_across_reopen() {
        let dir = std::env::temp_dir().join(format!("flowy-block-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite");
        {
            let s = Store::open(&path).unwrap();
            s.block_recommendation("yt", "abc").unwrap();
            s.block_recommendation("yt", "abc").unwrap();
        }
        let s = Store::open(&path).unwrap();
        let blocked = s.blocked_recommendations().unwrap();
        assert_eq!(blocked.len(), 1);
        assert!(blocked.contains("yt:abc"));
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
