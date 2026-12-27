//! Playback speed and pitch remembered for single songs ("Bu şarkıda hatırla"). Stays on the
//! device; `updated_at` is kept so a later sync can tell which side changed last.

use rusqlite::{OptionalExtension, params};

use crate::Store;

/// Songs that may carry their own speed; a new song beyond this is refused.
pub const MAX_SONG_TUNES: usize = 20_000;

/// The remembered values. The store keeps them as given; the player checks the ranges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SongTune {
    pub speed: f32,
    pub pitch_semitones: f32,
    pub preserve_pitch: bool,
}

/// One exported / imported song.
#[derive(Debug, Clone, PartialEq)]
pub struct SongTuneEntry {
    pub provider: String,
    pub id: String,
    pub tune: SongTune,
}

const UPSERT: &str =
    "INSERT INTO track_tune (provider, id, speed, pitch, preserve_pitch, updated_at)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
     ON CONFLICT (provider, id) DO UPDATE SET speed = excluded.speed, pitch = excluded.pitch,
        preserve_pitch = excluded.preserve_pitch, updated_at = excluded.updated_at";

impl Store {
    pub fn song_tune(&self, provider: &str, id: &str) -> anyhow::Result<Option<SongTune>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT speed, pitch, preserve_pitch FROM track_tune WHERE provider = ?1 AND id = ?2",
                params![provider, id],
                |r| {
                    Ok(SongTune {
                        speed: r.get(0)?,
                        pitch_semitones: r.get(1)?,
                        preserve_pitch: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn set_song_tune(&self, provider: &str, id: &str, tune: SongTune) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT,
            params![
                provider,
                id,
                tune.speed,
                tune.pitch_semitones,
                tune.preserve_pitch,
                now
            ],
        )?;
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM track_tune", [], |r| r.get(0))?;
        anyhow::ensure!(
            count <= MAX_SONG_TUNES as i64,
            "hızı hatırlanan şarkı sınırına ulaşıldı"
        );
        tx.commit()?;
        Ok(())
    }

    pub fn forget_song_tune(&self, provider: &str, id: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "DELETE FROM track_tune WHERE provider = ?1 AND id = ?2",
            params![provider, id],
        )?;
        Ok(())
    }

    /// Every remembered song, latest change first.
    pub fn export_song_tunes(&self) -> anyhow::Result<Vec<SongTuneEntry>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT provider, id, speed, pitch, preserve_pitch FROM track_tune
             ORDER BY updated_at DESC, provider, id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SongTuneEntry {
                provider: r.get(0)?,
                id: r.get(1)?,
                tune: SongTune {
                    speed: r.get(2)?,
                    pitch_semitones: r.get(3)?,
                    preserve_pitch: r.get(4)?,
                },
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Replaces every remembered song with `entries` in one transaction.
    pub fn import_song_tunes(&self, entries: &[SongTuneEntry]) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM track_tune", [])?;
        for (i, e) in entries.iter().take(MAX_SONG_TUNES).enumerate() {
            tx.execute(
                UPSERT,
                params![
                    e.provider,
                    e.id,
                    e.tune.speed,
                    e.tune.pitch_semitones,
                    e.tune.preserve_pitch,
                    now - i as i64
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tune(speed: f32) -> SongTune {
        SongTune {
            speed,
            pitch_semitones: -2.0,
            preserve_pitch: false,
        }
    }

    #[test]
    fn values_are_kept_replaced_and_forgotten_per_song() {
        let st = Store::open_in_memory().unwrap();
        assert_eq!(st.song_tune("ytmusic", "a").unwrap(), None);
        st.set_song_tune("ytmusic", "a", tune(0.85)).unwrap();
        st.set_song_tune("local", "a", tune(1.5)).unwrap();
        st.set_song_tune("ytmusic", "a", tune(0.9)).unwrap();
        assert_eq!(st.song_tune("ytmusic", "a").unwrap(), Some(tune(0.9)));
        assert_eq!(st.song_tune("local", "a").unwrap(), Some(tune(1.5)));
        st.forget_song_tune("ytmusic", "a").unwrap();
        assert_eq!(st.song_tune("ytmusic", "a").unwrap(), None);
        assert_eq!(st.export_song_tunes().unwrap().len(), 1);
    }

    #[test]
    fn export_and_import_replace_everything() {
        let a = Store::open_in_memory().unwrap();
        a.set_song_tune("ytmusic", "a", tune(0.85)).unwrap();
        a.set_song_tune("ytmusic", "b", tune(1.25)).unwrap();
        let b = Store::open_in_memory().unwrap();
        b.set_song_tune("ytmusic", "eski", tune(2.0)).unwrap();
        let entries = a.export_song_tunes().unwrap();
        b.import_song_tunes(&entries).unwrap();
        assert_eq!(b.export_song_tunes().unwrap(), entries);
    }
}
