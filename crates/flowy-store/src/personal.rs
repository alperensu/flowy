//! Personal track data nobody else offers: a 0-5 star rating, a free note and user tags per
//! track, plus the per-playlist "don't affect my taste" switch. Everything stays on the
//! device; a track keeps one row in `track_personal` only while it has a rating, a note or
//! at least one tag (the track JSON lives there so the tag filter can list tracks without any
//! network access).

use std::collections::{BTreeMap, HashMap};

use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, Transaction, params};

use crate::Store;
use crate::library::track_from_json;

pub const MAX_RATING: u8 = 5;
/// Characters kept of a note.
pub const MAX_NOTE_CHARS: usize = 500;
pub const MAX_TAGS_PER_TRACK: usize = 20;
pub const MAX_TAG_CHARS: usize = 30;
/// Tracks that may carry personal data; a new track beyond this is refused.
pub const MAX_PERSONAL_TRACKS: usize = 20_000;
/// Rows with larger JSON are skipped when read back.
const MAX_JSON_BYTES: usize = 16 * 1024;

/// What the user attached to one track. `rating` 0 means unrated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackPersonal {
    pub rating: u8,
    pub note: String,
    /// Display labels, in alphabetical order.
    pub tags: Vec<String>,
}

impl TrackPersonal {
    pub fn is_empty(&self) -> bool {
        self.rating == 0 && self.note.is_empty() && self.tags.is_empty()
    }
}

/// One exported / imported track with its personal data.
#[derive(Debug, Clone, PartialEq)]
pub struct PersonalEntry {
    pub track: Track,
    pub data: TrackPersonal,
}

/// A tag and how many tracks carry it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagCount {
    pub label: String,
    pub count: usize,
}

/// Case-insensitive identity of a tag (`I`, `İ`, `ı` and `i` are one letter).
pub fn tag_key(label: &str) -> String {
    label
        .chars()
        .flat_map(|c| match c {
            'İ' | 'I' | 'ı' => vec!['i'],
            c => c.to_lowercase().collect(),
        })
        .collect()
}

/// Trimmed, whitespace-collapsed, length-capped label; `None` when nothing is left.
pub fn clean_tag(raw: &str) -> Option<String> {
    let joined = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let label: String = joined
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TAG_CHARS)
        .collect();
    let label = label.trim().to_string();
    (!label.is_empty()).then_some(label)
}

/// Cleans, de-duplicates (case-insensitively, first spelling wins) and caps a tag list.
pub fn clean_tags<S: AsRef<str>>(raw: &[S]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for t in raw {
        let Some(label) = clean_tag(t.as_ref()) else {
            continue;
        };
        if out.len() >= MAX_TAGS_PER_TRACK {
            break;
        }
        if seen.insert(tag_key(&label)) {
            out.push(label);
        }
    }
    out.sort_by_key(|l| tag_key(l));
    out
}

/// Trimmed note, capped to [`MAX_NOTE_CHARS`] characters.
pub fn clean_note(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .take(MAX_NOTE_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

fn ensure_row(tx: &Transaction<'_>, track: &Track, now: i64) -> anyhow::Result<()> {
    let exists = tx
        .query_row(
            "SELECT 1 FROM track_personal WHERE provider = ?1 AND id = ?2",
            params![track.provider, track.id],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if exists {
        return Ok(());
    }
    let count: i64 = tx.query_row("SELECT COUNT(*) FROM track_personal", [], |r| r.get(0))?;
    anyhow::ensure!(
        count < MAX_PERSONAL_TRACKS as i64,
        "kişisel veri sınırına ulaşıldı"
    );
    tx.execute(
        "INSERT INTO track_personal (provider, id, json, updated_at) VALUES (?1, ?2, ?3, ?4)",
        params![track.provider, track.id, serde_json::to_string(track)?, now],
    )?;
    Ok(())
}

/// Drops the row of a track that has nothing left to remember.
fn prune_row(tx: &Transaction<'_>, provider: &str, id: &str) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM track_personal WHERE provider = ?1 AND id = ?2 AND rating = 0 AND note = ''
         AND NOT EXISTS (SELECT 1 FROM track_tags t
                         WHERE t.provider = track_personal.provider AND t.id = track_personal.id)",
        params![provider, id],
    )?;
    Ok(())
}

fn write_tags(
    tx: &Transaction<'_>,
    provider: &str,
    id: &str,
    tags: &[String],
) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM track_tags WHERE provider = ?1 AND id = ?2",
        params![provider, id],
    )?;
    for label in tags {
        tx.execute(
            "INSERT OR IGNORE INTO track_tags (provider, id, key, label) VALUES (?1, ?2, ?3, ?4)",
            params![provider, id, tag_key(label), label],
        )?;
    }
    Ok(())
}

fn tags_of(conn: &rusqlite::Connection, provider: &str, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT label FROM track_tags WHERE provider = ?1 AND id = ?2 ORDER BY key",
    )?;
    stmt.query_map(params![provider, id], |r| r.get(0))?
        .collect()
}

impl Store {
    /// Sets the 0-5 star rating (0 removes it).
    pub fn set_rating(&self, track: &Track, rating: u8) -> anyhow::Result<()> {
        anyhow::ensure!(rating <= MAX_RATING, "puan 0-5 arasında olmalı");
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        ensure_row(&tx, track, now)?;
        tx.execute(
            "UPDATE track_personal SET rating = ?3, updated_at = ?4 WHERE provider = ?1 AND id = ?2",
            params![track.provider, track.id, rating, now],
        )?;
        prune_row(&tx, &track.provider, &track.id)?;
        tx.commit()?;
        Ok(())
    }

    /// Sets the note (empty removes it). Returns the stored text (trimmed, capped).
    pub fn set_note(&self, track: &Track, note: &str) -> anyhow::Result<String> {
        let note = clean_note(note);
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        ensure_row(&tx, track, now)?;
        tx.execute(
            "UPDATE track_personal SET note = ?3, updated_at = ?4 WHERE provider = ?1 AND id = ?2",
            params![track.provider, track.id, note, now],
        )?;
        prune_row(&tx, &track.provider, &track.id)?;
        tx.commit()?;
        Ok(note)
    }

    /// Replaces the track's tags (cleaned, de-duplicated, at most 20). Returns what was stored.
    pub fn set_tags<S: AsRef<str>>(
        &self,
        track: &Track,
        tags: &[S],
    ) -> anyhow::Result<Vec<String>> {
        let tags = clean_tags(tags);
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        ensure_row(&tx, track, now)?;
        write_tags(&tx, &track.provider, &track.id, &tags)?;
        tx.execute(
            "UPDATE track_personal SET updated_at = ?3 WHERE provider = ?1 AND id = ?2",
            params![track.provider, track.id, now],
        )?;
        prune_row(&tx, &track.provider, &track.id)?;
        tx.commit()?;
        Ok(tags)
    }

    /// Adds (`on`) or removes one tag. Fails when the track already has 20 other tags.
    pub fn toggle_tag(&self, track: &Track, tag: &str, on: bool) -> anyhow::Result<Vec<String>> {
        let Some(label) = clean_tag(tag) else {
            return Ok(self.personal_of(&track.provider, &track.id)?.tags);
        };
        let key = tag_key(&label);
        let mut tags = self.personal_of(&track.provider, &track.id)?.tags;
        let present = tags.iter().any(|t| tag_key(t) == key);
        if on {
            if present {
                return Ok(tags);
            }
            anyhow::ensure!(
                tags.len() < MAX_TAGS_PER_TRACK,
                "bir şarkıya en çok 20 etiket"
            );
            tags.push(label);
        } else {
            tags.retain(|t| tag_key(t) != key);
        }
        self.set_tags(track, &tags)
    }

    /// Personal data of one track (empty when there is none).
    pub fn personal_of(&self, provider: &str, id: &str) -> anyhow::Result<TrackPersonal> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT rating, note FROM track_personal WHERE provider = ?1 AND id = ?2",
                params![provider, id],
                |r| Ok((r.get::<_, u8>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((rating, note)) = row else {
            return Ok(TrackPersonal::default());
        };
        Ok(TrackPersonal {
            rating: rating.min(MAX_RATING),
            note,
            tags: tags_of(&conn, provider, id)?,
        })
    }

    /// Every track's personal data keyed `provider:id` (the UI keeps this in memory to
    /// decorate rows).
    pub fn personal_all(&self) -> anyhow::Result<HashMap<String, TrackPersonal>> {
        let conn = self.conn();
        let mut map: HashMap<String, TrackPersonal> = HashMap::new();
        let mut stmt = conn.prepare("SELECT provider, id, rating, note FROM track_personal")?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u8>(2)?,
                r.get::<_, String>(3)?,
            ))
        })? {
            let (p, i, rating, note) = row?;
            map.insert(
                format!("{p}:{i}"),
                TrackPersonal {
                    rating: rating.min(MAX_RATING),
                    note,
                    tags: Vec::new(),
                },
            );
        }
        let mut stmt =
            conn.prepare("SELECT provider, id, label FROM track_tags ORDER BY provider, id, key")?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (p, i, label) = row?;
            if let Some(e) = map.get_mut(&format!("{p}:{i}")) {
                e.tags.push(label);
            }
        }
        Ok(map)
    }

    /// Every tag in use with its track count, alphabetical by key. Where spellings differ the
    /// most used one is the label.
    pub fn all_tags(&self) -> anyhow::Result<Vec<TagCount>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT key, label, COUNT(*) FROM track_tags GROUP BY key, label ORDER BY key",
        )?;
        let mut by_key: BTreeMap<String, (String, usize, usize)> = BTreeMap::new();
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? as usize,
            ))
        })? {
            let (key, label, n) = row?;
            let e = by_key.entry(key).or_insert((label.clone(), 0, 0));
            e.2 += n;
            if n > e.1 {
                e.0 = label;
                e.1 = n;
            }
        }
        Ok(by_key
            .into_values()
            .map(|(label, _, count)| TagCount { label, count })
            .collect())
    }

    /// Tracks carrying every one of `tags` (AND), newest change first. An empty selection
    /// lists nothing.
    pub fn tracks_with_tags<S: AsRef<str>>(&self, tags: &[S]) -> anyhow::Result<Vec<Track>> {
        let mut keys: Vec<String> = tags
            .iter()
            .filter_map(|t| clean_tag(t.as_ref()))
            .map(|t| tag_key(&t))
            .collect();
        keys.sort();
        keys.dedup();
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; keys.len()].join(",");
        let sql = format!(
            "SELECT p.json FROM track_personal p
             WHERE (SELECT COUNT(DISTINCT t.key) FROM track_tags t
                    WHERE t.provider = p.provider AND t.id = p.id AND t.key IN ({marks})) = ?
             ORDER BY p.updated_at DESC, p.provider, p.id"
        );
        let conn = self.conn();
        let mut stmt = conn.prepare(&sql)?;
        let mut args: Vec<rusqlite::types::Value> = keys.iter().map(|k| k.clone().into()).collect();
        args.push((keys.len() as i64).into());
        let rows = stmt.query_map(rusqlite::params_from_iter(args), |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            let json = json?;
            if json.len() > MAX_JSON_BYTES {
                continue;
            }
            if let Ok(t) = track_from_json(json) {
                out.push(t);
            }
        }
        Ok(out)
    }

    /// Renames a tag everywhere; a name that already exists merges into it. Returns the number
    /// of tracks that carried the old tag.
    pub fn rename_tag(&self, old: &str, new: &str) -> anyhow::Result<usize> {
        let (old_key, Some(new_label)) =
            (tag_key(&clean_tag(old).unwrap_or_default()), clean_tag(new))
        else {
            anyhow::bail!("etiket adı boş olamaz");
        };
        let new_key = tag_key(&new_label);
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let carriers: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT provider, id FROM track_tags WHERE key = ?1")?;
            stmt.query_map(params![old_key], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (provider, id) in &carriers {
            // The target spelling wins on a merge; a track that has both keeps one row.
            tx.execute(
                "DELETE FROM track_tags WHERE provider = ?1 AND id = ?2 AND key = ?3",
                params![provider, id, old_key],
            )?;
            tx.execute(
                "INSERT INTO track_tags (provider, id, key, label) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(provider, id, key) DO UPDATE SET label = excluded.label",
                params![provider, id, new_key, new_label],
            )?;
        }
        // A pure re-casing also relabels the tracks that already used the new key.
        tx.execute(
            "UPDATE track_tags SET label = ?2 WHERE key = ?1",
            params![new_key, new_label],
        )?;
        tx.commit()?;
        Ok(carriers.len())
    }

    /// Removes a tag from every track. Returns how many tracks carried it.
    pub fn delete_tag(&self, tag: &str) -> anyhow::Result<usize> {
        let key = tag_key(&clean_tag(tag).unwrap_or_default());
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let carriers: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT provider, id FROM track_tags WHERE key = ?1")?;
            stmt.query_map(params![key], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        tx.execute("DELETE FROM track_tags WHERE key = ?1", params![key])?;
        for (p, i) in &carriers {
            prune_row(&tx, p, i)?;
        }
        tx.commit()?;
        Ok(carriers.len())
    }

    /// Deletes every rating, note and tag.
    pub fn clear_personal(&self) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM track_tags", [])?;
        tx.execute("DELETE FROM track_personal", [])?;
        tx.commit()?;
        Ok(())
    }

    /// All tracks with personal data, for the profile export.
    pub fn export_personal(&self) -> anyhow::Result<Vec<PersonalEntry>> {
        let mut data = self.personal_all()?;
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT provider, id, json FROM track_personal ORDER BY updated_at DESC, provider, id",
        )?;
        let mut out = Vec::new();
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (p, i, json) = row?;
            if json.len() > MAX_JSON_BYTES {
                continue;
            }
            let Ok(track) = track_from_json(json) else {
                continue;
            };
            if let Some(d) = data.remove(&format!("{p}:{i}")) {
                out.push(PersonalEntry { track, data: d });
            }
        }
        Ok(out)
    }

    /// Replaces all personal data with `entries` in one transaction (entries are cleaned and
    /// capped like live edits). Returns how many tracks were stored.
    pub fn import_personal(&self, entries: &[PersonalEntry]) -> anyhow::Result<usize> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM track_tags", [])?;
        tx.execute("DELETE FROM track_personal", [])?;
        let mut stored = 0;
        for e in entries.iter().take(MAX_PERSONAL_TRACKS) {
            let tags = clean_tags(&e.data.tags);
            let note = clean_note(&e.data.note);
            let rating = e.data.rating.min(MAX_RATING);
            if rating == 0 && note.is_empty() && tags.is_empty() {
                continue;
            }
            let t = &e.track;
            let n = tx.execute(
                "INSERT OR IGNORE INTO track_personal (provider, id, json, rating, note, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    t.provider,
                    t.id,
                    serde_json::to_string(t)?,
                    rating,
                    note,
                    now - stored as i64
                ],
            )?;
            if n == 1 {
                write_tags(&tx, &t.provider, &t.id, &tags)?;
                stored += 1;
            }
        }
        tx.commit()?;
        Ok(stored)
    }

    // --- Playlists that do not shape the taste ---

    /// Whether listens started from this local playlist are kept out of the taste profile.
    pub fn playlist_taste_off(&self, playlist_id: i64) -> bool {
        self.conn()
            .query_row(
                "SELECT 1 FROM playlist_taste_off WHERE playlist_id = ?1",
                params![playlist_id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// Turns the exclusion on or off for a local playlist (an unknown playlist is ignored).
    /// The taste profile is recomputed on next use.
    pub fn set_playlist_taste_off(&self, playlist_id: i64, off: bool) -> anyhow::Result<()> {
        {
            let conn = self.conn();
            if off {
                conn.execute(
                    "INSERT OR IGNORE INTO playlist_taste_off (playlist_id)
                     SELECT id FROM playlists WHERE id = ?1",
                    params![playlist_id],
                )?;
            } else {
                conn.execute(
                    "DELETE FROM playlist_taste_off WHERE playlist_id = ?1",
                    params![playlist_id],
                )?;
            }
        }
        self.invalidate_taste();
        Ok(())
    }

    /// Ids of every excluded playlist.
    pub fn taste_off_playlists(&self) -> anyhow::Result<Vec<i64>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT playlist_id FROM playlist_taste_off ORDER BY 1")?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::{AlbumRef, ArtistRef};

    use super::*;

    const NOW_MS: i64 = 1_800_000_000_000;

    fn track(id: &str, artist: &str) -> Track {
        Track {
            provider: "p".into(),
            id: id.into(),
            title: format!("song {id}"),
            artists: vec![ArtistRef {
                id: Some(format!("ch-{artist}")),
                name: artist.into(),
            }],
            album: Some(AlbumRef {
                id: format!("al-{id}"),
                name: "x".into(),
            }),
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn rating_round_trip_and_cap() {
        let s = Store::open_in_memory().unwrap();
        let t = track("a", "x");
        assert!(s.personal_of("p", "a").unwrap().is_empty());
        s.set_rating(&t, 4).unwrap();
        assert_eq!(s.personal_of("p", "a").unwrap().rating, 4);
        assert!(s.set_rating(&t, 6).is_err());
        assert_eq!(s.personal_of("p", "a").unwrap().rating, 4);
        s.set_rating(&t, 0).unwrap();
        // Nothing left: the row is gone.
        assert!(s.personal_all().unwrap().is_empty());
    }

    #[test]
    fn note_is_trimmed_capped_and_removable() {
        let s = Store::open_in_memory().unwrap();
        let t = track("a", "x");
        let long = "ş".repeat(MAX_NOTE_CHARS + 50);
        let stored = s.set_note(&t, &format!("  {long}  ")).unwrap();
        assert_eq!(stored.chars().count(), MAX_NOTE_CHARS);
        assert_eq!(s.personal_of("p", "a").unwrap().note, stored);
        s.set_rating(&t, 3).unwrap();
        s.set_note(&t, "   ").unwrap();
        let d = s.personal_of("p", "a").unwrap();
        assert!(d.note.is_empty());
        assert_eq!(d.rating, 3);
    }

    #[test]
    fn tags_are_case_insensitive_deduped_and_capped() {
        let s = Store::open_in_memory().unwrap();
        let t = track("a", "x");
        let stored = s
            .set_tags(&t, &["Gece", "  gece ", "İyi  Ruh", "iyi ruh", ""])
            .unwrap();
        assert_eq!(stored, vec!["Gece", "İyi Ruh"]);
        let long = "x".repeat(MAX_TAG_CHARS + 10);
        let stored = s.set_tags(&t, &[long]).unwrap();
        assert_eq!(stored[0].chars().count(), MAX_TAG_CHARS);
        let many: Vec<String> = (0..MAX_TAGS_PER_TRACK + 5)
            .map(|i| format!("t{i}"))
            .collect();
        assert_eq!(s.set_tags(&t, &many).unwrap().len(), MAX_TAGS_PER_TRACK);
        // The 21st tag is refused by the single toggle.
        assert!(s.toggle_tag(&t, "extra", true).is_err());
        assert_eq!(
            s.toggle_tag(&t, "T0", false).unwrap().len(),
            MAX_TAGS_PER_TRACK - 1
        );
        assert_eq!(
            s.toggle_tag(&t, "extra", true).unwrap().len(),
            MAX_TAGS_PER_TRACK
        );
        s.set_tags::<&str>(&t, &[]).unwrap();
        assert!(s.personal_all().unwrap().is_empty());
    }

    #[test]
    fn filter_uses_and_semantics() {
        let s = Store::open_in_memory().unwrap();
        let (a, b, c) = (track("a", "x"), track("b", "x"), track("c", "x"));
        s.set_tags(&a, &["rock", "gece"]).unwrap();
        s.set_tags(&b, &["Rock"]).unwrap();
        s.set_tags(&c, &["gece", "yol"]).unwrap();
        let ids = |tags: &[&str]| -> Vec<String> {
            let mut v: Vec<String> = s
                .tracks_with_tags(tags)
                .unwrap()
                .into_iter()
                .map(|t| t.id)
                .collect();
            v.sort();
            v
        };
        assert_eq!(ids(&["ROCK"]), ["a", "b"]);
        assert_eq!(ids(&["rock", "gece"]), ["a"]);
        assert_eq!(ids(&["gece", "yol"]), ["c"]);
        assert!(ids(&["rock", "yol"]).is_empty());
        assert!(ids(&[]).is_empty());
        let tags = s.all_tags().unwrap();
        assert_eq!(
            tags.iter()
                .map(|t| (t.label.to_lowercase(), t.count))
                .collect::<Vec<_>>(),
            [
                ("gece".to_string(), 2),
                ("rock".to_string(), 2),
                ("yol".to_string(), 1)
            ]
        );
    }

    #[test]
    fn rename_merges_and_delete_prunes() {
        let s = Store::open_in_memory().unwrap();
        let (a, b) = (track("a", "x"), track("b", "x"));
        s.set_tags(&a, &["rock", "metal"]).unwrap();
        s.set_tags(&b, &["metal"]).unwrap();
        assert_eq!(s.rename_tag("rock", "Metal").unwrap(), 1);
        let d = s.personal_of("p", "a").unwrap();
        assert_eq!(d.tags, vec!["Metal"]);
        assert_eq!(s.personal_of("p", "b").unwrap().tags, vec!["Metal"]);
        assert!(s.rename_tag("metal", " ").is_err());
        assert_eq!(s.delete_tag("METAL").unwrap(), 2);
        assert!(s.personal_all().unwrap().is_empty());
        // A track with a rating survives the deletion of its last tag.
        s.set_tags(&a, &["z"]).unwrap();
        s.set_rating(&a, 2).unwrap();
        s.delete_tag("z").unwrap();
        assert_eq!(s.personal_of("p", "a").unwrap().rating, 2);
    }

    #[test]
    fn export_import_round_trip_replaces() {
        let s = Store::open_in_memory().unwrap();
        let (a, b) = (track("a", "x"), track("b", "y"));
        s.set_rating(&a, 5).unwrap();
        s.set_note(&a, "ilk dinleyiş").unwrap();
        s.set_tags(&a, &["gece", "yol"]).unwrap();
        s.set_tags(&b, &["gece"]).unwrap();
        let exported = s.export_personal().unwrap();
        assert_eq!(exported.len(), 2);

        let other = Store::open_in_memory().unwrap();
        other.set_rating(&track("old", "z"), 1).unwrap();
        assert_eq!(other.import_personal(&exported).unwrap(), 2);
        assert!(other.personal_of("p", "old").unwrap().is_empty());
        assert_eq!(other.personal_all().unwrap(), s.personal_all().unwrap());
        assert_eq!(
            other.tracks_with_tags(&["gece", "yol"]).unwrap(),
            vec![a.clone()]
        );
        other.clear_personal().unwrap();
        assert!(other.export_personal().unwrap().is_empty());
    }

    #[test]
    fn personal_track_cap_refuses_new_tracks() {
        let s = Store::open_in_memory().unwrap();
        {
            let conn = s.conn();
            let tx = conn.unchecked_transaction().unwrap();
            for i in 0..MAX_PERSONAL_TRACKS {
                tx.execute(
                    "INSERT INTO track_personal (provider, id, json, rating) VALUES ('p', ?1, '{}', 1)",
                    params![format!("n{i}")],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        assert!(s.set_rating(&track("new", "x"), 3).is_err());
        // An existing track can still change.
        let json = serde_json::to_string(&track("n0", "x")).unwrap();
        s.conn()
            .execute(
                "UPDATE track_personal SET json = ?1 WHERE id = 'n0'",
                params![json],
            )
            .unwrap();
        s.set_rating(&track("n0", "x"), 2).unwrap();
    }

    #[test]
    fn flagged_playlist_listens_do_not_change_the_taste_profile() {
        let s = Store::open_in_memory().unwrap();
        for i in 0..6 {
            s.record_play_with(&track(&format!("f{i}"), "flagged"), NOW_MS / 1000, true)
                .unwrap();
            s.record_play(&track(&format!("n{i}"), "normal"), NOW_MS / 1000)
                .unwrap();
        }
        let p = s.taste_profile(NOW_MS);
        assert_eq!(p.artist_affinity(Some("ch-flagged"), "flagged"), 0.0);
        assert!(p.artist_affinity(Some("ch-normal"), "normal") > 0.0);
        // History keeps both.
        assert_eq!(s.recent_plays(100).unwrap().len(), 12);
        // Home seeds skip them too.
        let top = s.home_top_artists(NOW_MS, 30, 10).unwrap();
        assert!(top.iter().all(|a| a.name != "flagged"));
        assert!(top.iter().any(|a| a.name == "normal"));
    }

    #[test]
    fn flagged_listen_events_stay_in_statistics_but_not_home_seeds() {
        use crate::{EndedReason, ListenEvent};
        let s = Store::open_in_memory().unwrap();
        let ev = |t: &Track, at: i64| {
            let mut e = ListenEvent::from_track(t, 60_000, at, EndedReason::Completed, 0);
            e.duration_ms = Some(60_000);
            e
        };
        let start = NOW_MS - 3_600_000;
        let f = track("f", "flagged");
        let n = track("n", "normal");
        let s = s.with_clock(std::sync::Arc::new(|| NOW_MS / 1000));
        assert!(s.record_listen_with(ev(&f, start), true).unwrap());
        assert!(s.record_listen_with(ev(&n, start + 1000), false).unwrap());
        let top = s.home_top_artists(NOW_MS, 30, 10).unwrap();
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].name, "normal");
        let flagged: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM listen_events WHERE taste_off = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(flagged, 1);
        let total: i64 = s
            .conn()
            .query_row("SELECT COUNT(*) FROM listen_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 2);
    }

    #[test]
    fn playlist_flag_toggles_and_dies_with_the_playlist() {
        let s = Store::open_in_memory().unwrap();
        let id = s.create_playlist("liste", None).unwrap();
        assert!(!s.playlist_taste_off(id));
        s.set_playlist_taste_off(id, true).unwrap();
        assert!(s.playlist_taste_off(id));
        assert_eq!(s.taste_off_playlists().unwrap(), vec![id]);
        // An unknown playlist is not flagged.
        s.set_playlist_taste_off(9999, true).unwrap();
        assert!(!s.playlist_taste_off(9999));
        s.set_playlist_taste_off(id, false).unwrap();
        assert!(!s.playlist_taste_off(id));
        s.set_playlist_taste_off(id, true).unwrap();
        s.delete_playlist(id).unwrap();
        assert!(s.taste_off_playlists().unwrap().is_empty());
    }
}
