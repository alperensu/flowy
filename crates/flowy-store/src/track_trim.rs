//! Song-specific start and end trim. Values stay local and are validated by the player.

use rusqlite::{OptionalExtension, params};

use crate::Store;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SongTrim {
    pub start_ms: u64,
    pub end_ms: u64,
}

impl Store {
    pub fn song_trim(&self, provider: &str, id: &str) -> anyhow::Result<Option<SongTrim>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT start_ms, end_ms FROM track_trim WHERE provider = ?1 AND id = ?2",
                params![provider, id],
                |r| {
                    Ok(SongTrim {
                        start_ms: r.get(0)?,
                        end_ms: r.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn set_song_trim(
        &self,
        provider: &str,
        id: &str,
        trim: SongTrim,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO track_trim (provider, id, start_ms, end_ms, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (provider, id) DO UPDATE SET
                start_ms = excluded.start_ms, end_ms = excluded.end_ms,
                updated_at = excluded.updated_at",
            params![provider, id, trim.start_ms, trim.end_ms, self.now()],
        )?;
        Ok(())
    }

    pub fn forget_song_trim(&self, provider: &str, id: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM track_trim WHERE provider = ?1 AND id = ?2",
            params![provider, id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn song_trim_is_stored_replaced_and_forgotten_per_song() {
        let store = Store::open_in_memory().unwrap();
        let trim = SongTrim {
            start_ms: 12_000,
            end_ms: 80_000,
        };
        assert_eq!(store.song_trim("ytmusic", "a").unwrap(), None);
        store.set_song_trim("ytmusic", "a", trim).unwrap();
        assert_eq!(store.song_trim("ytmusic", "a").unwrap(), Some(trim));
        let replacement = SongTrim {
            start_ms: 20_000,
            end_ms: 90_000,
        };
        store
            .set_song_trim("ytmusic", "a", replacement)
            .unwrap();
        store
            .set_song_trim("local", "a", trim)
            .unwrap();
        assert_eq!(
            store.song_trim("ytmusic", "a").unwrap(),
            Some(replacement)
        );
        assert_eq!(store.song_trim("local", "a").unwrap(), Some(trim));
        store.forget_song_trim("ytmusic", "a").unwrap();
        assert_eq!(store.song_trim("ytmusic", "a").unwrap(), None);
    }
}
