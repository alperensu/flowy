//! What may be shown: the one rule used when a list is generated and when a stored one is read,
//! copied or turned into a radio, so the two cannot differ.

use std::collections::{BTreeSet, HashMap, HashSet};

use flowy_plugin_api::Track;
use flowy_store::{Excluded, Store, artist_match_name, hidden_artist_key};

use super::build::song_key;
use crate::queue::track_key;
use crate::smart::artist_hidden;

/// What the rules need of the whole history, kept in memory, fed the new listens and emptied
/// of what retention deleted, so it always says what a fresh read would.
#[derive(Default)]
pub(super) struct HistoryIndex {
    generation: Option<i64>,
    cursor: i64,
    /// `provider:id` to song key and newest listen of every listened track.
    keys: HashMap<String, (String, i64)>,
    /// Per song key: start of its newest listen and whether that one was skipped early.
    newest: HashMap<String, (i64, bool)>,
    /// `(started_at, id)` of the counted listens that may steer taste.
    counted: BTreeSet<(i64, i64)>,
    /// Oldest stored listen at the last sync.
    floor: (i64, i64),
    /// Rows looked at so far (tests: nothing is read twice).
    pub rows_read: usize,
}

impl HistoryIndex {
    pub(super) fn counted(&self) -> usize {
        self.counted.len()
    }

    pub(super) fn sync(&mut self, store: &Store) -> anyhow::Result<()> {
        let batch = store.listens_after(self.cursor, self.generation)?;
        if self.generation != Some(batch.generation) {
            *self = HistoryIndex {
                generation: Some(batch.generation),
                rows_read: self.rows_read,
                ..HistoryIndex::default()
            };
        }
        self.cursor = batch.last_id;
        self.rows_read += batch.scanned;
        for note in batch.notes {
            if note.counted {
                self.counted.insert((note.started_at_ms, note.id));
            }
            let song = song_key(&note.track);
            let newest = self.newest.entry(song.clone()).or_insert((i64::MIN, false));
            if note.started_at_ms >= newest.0 {
                *newest = (note.started_at_ms, note.early_skip);
            }
            let key = self
                .keys
                .entry(track_key(&note.track))
                .or_insert((String::new(), i64::MIN));
            *key = (song, key.1.max(note.started_at_ms));
        }
        // Retention deletes the oldest listens: whatever is older than the oldest one left.
        if batch.floor > self.floor {
            let oldest = batch.floor.0;
            self.counted = self.counted.split_off(&batch.floor);
            self.newest.retain(|_, (at, _)| *at >= oldest);
            self.keys.retain(|_, (_, at)| *at >= oldest);
        }
        self.floor = batch.floor;
        Ok(())
    }
}

/// Excluded, hidden and early skipped songs, under every version of them.
#[derive(Clone, Default)]
pub(super) struct Gate {
    keys: HashSet<String>,
    songs: HashSet<String>,
    pub hidden: HashSet<String>,
}

impl Gate {
    pub(super) fn new(
        excluded: &Excluded,
        history: &HistoryIndex,
        hidden: HashSet<String>,
    ) -> Gate {
        let mut songs: HashSet<String> = excluded.tracks.iter().map(song_key).collect();
        songs.extend(
            excluded
                .keys
                .iter()
                .filter_map(|k| history.keys.get(k).map(|(song, _)| song.clone())),
        );
        // The most recent listen of a song decides whether it counts as skipped.
        songs.extend(
            history
                .newest
                .iter()
                .filter(|(_, (_, skipped))| *skipped)
                .map(|(song, _)| song.clone()),
        );
        Gate {
            keys: excluded.keys.clone(),
            songs,
            hidden,
        }
    }

    pub(super) fn admits(&self, track: &Track) -> bool {
        !self.keys.contains(&track_key(track))
            && !self.songs.contains(&song_key(track))
            && !artist_hidden(track, &self.hidden)
    }

    /// Whether an artist known by name only is hidden.
    pub(super) fn hides_name(&self, name: &str) -> bool {
        hidden_artist_key(None, name).is_some_and(|k| self.hidden.contains(&k))
            || self
                .hidden
                .contains(&format!("name:{}", artist_match_name(name)))
    }
}
