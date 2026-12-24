//! Local taste profile: which artists the user listens to, derived only from data on this
//! device: plays, likes, and songs saved in lists or downloaded (on the phone also the mirrored
//! library of the paired computer). It is computed together with the search library (see
//! `search_library.rs`). Nothing here leaves the machine, and private-session plays are never
//! recorded, so they cannot appear here.

use std::collections::HashMap;
use std::sync::Arc;

use crate::Store;
use crate::search_fold::fold_search;

/// Half-life of a play's influence, in days.
const HALF_LIFE_DAYS: f64 = 30.0;
/// A like counts this many plays (with a recency floor, see `like_weight`).
const LIKE_MULTIPLIER: f64 = 3.0;
/// A like of the paired computer: its date is not mirrored, so it counts like an old one.
const UNDATED_LIKE: f64 = LIKE_MULTIPLIER * 0.25;
/// Weight of one song of the artist saved in a list or downloaded...
const SAVED_WEIGHT: f64 = 0.5;
/// ...and the most that saved songs add up to, so an imported list of hundreds of songs does
/// not drown what is actually played.
const SAVED_MAX: f64 = 3.0;
/// An artist found only by name although both sides carry an id: the same artist under a second
/// channel, or a namesake. Counts half.
const NAMESAKE_FACTOR: f32 = 0.5;
/// Only the strongest artists are kept.
const MAX_ARTISTS: usize = 1000;
/// Raw weight at which affinity saturates to 1.0 (about five recent plays);
/// keeps a single play from producing a full-strength signal.
const SATURATION: f64 = 5.0;
/// Artists counted per play.
const MAX_ARTISTS_PER_TRACK: usize = 10;
/// Names and ids are truncated to this many chars.
const MAX_KEY_CHARS: usize = 200;
/// Accumulator maps stop admitting new keys beyond this size.
const MAX_ACC_KEYS: usize = 5000;
const MS_PER_DAY: f64 = 86_400_000.0;

fn is_combining_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

/// Folds one char to at most one output char; `None` drops it (combining
/// marks). Turkish letters fold to their ASCII base so "İstanbul" ==
/// "istanbul".
fn fold_char(c: char) -> Option<char> {
    if is_combining_mark(c) {
        return None;
    }
    Some(match c {
        'İ' | 'ı' | 'I' => 'i',
        'ş' | 'Ş' => 's',
        'ğ' | 'Ğ' => 'g',
        'ç' | 'Ç' => 'c',
        'ö' | 'Ö' => 'o',
        'ü' | 'Ü' => 'u',
        c => c.to_lowercase().next().unwrap_or(c),
    })
}

/// Normalizes a name or title for matching: case/diacritic-folded
/// alphanumerics separated by single spaces. Shared by taste lookups and
/// exact-title detection. Single pass, no per-char allocation.
pub fn normalize_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_KEY_CHARS * 4));
    for c in s.chars() {
        let Some(f) = fold_char(c) else { continue };
        if f.is_alphanumeric() {
            out.push(f);
        } else if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out.truncate(out.trim_end().len());
    out
}

/// Truncates to `MAX_KEY_CHARS` chars, then normalizes.
fn normalize_capped(s: &str) -> String {
    match s.char_indices().nth(MAX_KEY_CHARS) {
        Some((i, _)) => fold_search(&s[..i]),
        None => fold_search(s),
    }
}

fn cap_chars(s: &str) -> String {
    s.chars().take(MAX_KEY_CHARS).collect()
}

/// Artist of a song as the profile looks it up.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ArtistKey {
    pub id: Option<Box<str>>,
    /// Normalized, at most `MAX_KEY_CHARS` characters of the original.
    pub name: Box<str>,
}

/// Keys of the first `MAX_ARTISTS_PER_TRACK` artists of a song.
pub(crate) fn artist_keys<'a>(
    artists: impl IntoIterator<Item = (Option<&'a str>, &'a str)>,
) -> Vec<ArtistKey> {
    artists
        .into_iter()
        .take(MAX_ARTISTS_PER_TRACK)
        .map(|(id, name)| ArtistKey {
            id: id.filter(|i| !i.is_empty()).map(|i| cap_chars(i).into()),
            name: normalize_capped(name).into(),
        })
        .filter(|k| k.id.is_some() || !k.name.is_empty())
        .collect()
}

/// What the user listens to. Weights are decayed plays; affinities are scaled to `0.0..=1.0`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TasteProfile {
    /// Weight by artist id.
    ids: HashMap<Box<str>, f32>,
    /// Weight by normalized name, and whether it was collected under an id.
    names: HashMap<Box<str>, (f32, bool)>,
    /// Weight that counts as affinity 1.0.
    scale: f32,
}

impl TasteProfile {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.names.is_empty()
    }

    fn affinity(&self, weight: f32) -> f32 {
        if self.scale > 0.0 && weight.is_finite() {
            (weight / self.scale).min(1.0)
        } else {
            0.0
        }
    }

    pub(crate) fn weight_of(&self, key: &ArtistKey) -> f32 {
        if let Some(w) = key.id.as_ref().and_then(|i| self.ids.get(i)) {
            return *w;
        }
        match self.names.get(&key.name) {
            Some((w, true)) if key.id.is_some() => w * NAMESAKE_FACTOR,
            Some((w, _)) => *w,
            None => 0.0,
        }
    }

    /// Weight of an artist in decayed plays: by id when present, falling back to the
    /// normalized name.
    pub fn artist_weight(&self, id: Option<&str>, name: &str) -> f32 {
        artist_keys([(id, name)])
            .first()
            .map_or(0.0, |k| self.weight_of(k))
    }

    /// [`TasteProfile::artist_weight`] relative to the strongest artist.
    pub fn artist_affinity(&self, id: Option<&str>, name: &str) -> f32 {
        self.affinity(self.artist_weight(id, name))
    }

    /// A new play, without building the profile again.
    pub(crate) fn add_play<'a>(&mut self, artists: impl Iterator<Item = &'a ArtistKey>, w: f32) {
        for a in artists {
            // Bounded between two builds too.
            if self.names.len() >= 2 * MAX_ARTISTS && !self.names.contains_key(&a.name) {
                continue;
            }
            let mut total = w;
            if let Some(id) = &a.id {
                let slot = self.ids.entry(id.clone()).or_insert(0.0);
                *slot += w;
                total = *slot;
            }
            if !a.name.is_empty() {
                let has_id = a.id.is_some();
                let slot = self.names.entry(a.name.clone()).or_insert((0.0, has_id));
                slot.0 = if has_id {
                    slot.0.max(total)
                } else {
                    slot.0 + w
                };
                slot.1 &= has_id;
                total = slot.0;
            }
            self.scale = self.scale.max(total).max(SATURATION as f32);
        }
    }

    /// Number of distinct artists in the profile.
    pub fn artist_count(&self) -> usize {
        self.names.len()
    }
}

struct ArtistAcc {
    weight: f64,
    saved: f64,
    key: ArtistKey,
}

/// Collects the weights of one profile.
#[derive(Default)]
pub(crate) struct TasteBuilder {
    /// By id, or by name for artists without one.
    artists: HashMap<Box<str>, ArtistAcc>,
}

impl TasteBuilder {
    fn artist(&mut self, a: &ArtistKey) -> Option<&mut ArtistAcc> {
        // Ids and names cannot collide: a name key never holds the separator.
        let key: Box<str> = match &a.id {
            Some(i) => i.clone(),
            None => format!("\n{}", a.name).into(),
        };
        if !self.artists.contains_key(&key) && self.artists.len() >= MAX_ACC_KEYS {
            return None;
        }
        Some(self.artists.entry(key).or_insert_with(|| ArtistAcc {
            weight: 0.0,
            saved: 0.0,
            key: a.clone(),
        }))
    }

    /// A play or a like of weight `w`.
    pub(crate) fn add<'a>(&mut self, artists: impl Iterator<Item = &'a ArtistKey>, w: f64) {
        for a in artists {
            if let Some(e) = self.artist(a) {
                e.weight += w;
            }
        }
    }

    /// A song kept in a list or downloaded (once per song).
    pub(crate) fn add_saved<'a>(&mut self, artists: impl Iterator<Item = &'a ArtistKey>) {
        for a in artists {
            if let Some(e) = self.artist(a) {
                e.saved = (e.saved + SAVED_WEIGHT).min(SAVED_MAX);
            }
        }
    }

    pub(crate) fn finish(self) -> TasteProfile {
        let mut artists: Vec<(f64, ArtistKey)> = self
            .artists
            .into_values()
            .map(|a| (a.weight + a.saved, a.key))
            .collect();
        // Strongest first; ties by name for determinism.
        artists.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        artists.truncate(MAX_ARTISTS);
        let top = artists.first().map_or(0.0, |a| a.0);
        let mut profile = TasteProfile {
            scale: top.max(SATURATION) as f32,
            ..Default::default()
        };
        for (w, key) in artists {
            let w = w as f32;
            let has_id = key.id.is_some();
            if let Some(id) = key.id {
                profile.ids.insert(id, w);
            }
            if !key.name.is_empty() {
                let slot = profile.names.entry(key.name).or_insert((0.0, true));
                slot.0 = slot.0.max(w);
                slot.1 &= has_id;
            }
        }
        profile
    }
}

/// Influence left of something that happened `age_ms` ago.
pub(crate) fn decay(age_ms: i64) -> f64 {
    let days = age_ms.max(0) as f64 / MS_PER_DAY;
    0.5f64.powf(days / HALF_LIFE_DAYS)
}

/// A like keeps some influence however old it is; `None`: its date is unknown.
pub(crate) fn like_weight(age_ms: Option<i64>) -> f64 {
    age_ms.map_or(UNDATED_LIKE, |age| {
        LIKE_MULTIPLIER * (0.25 + 0.75 * decay(age))
    })
}

impl Store {
    /// Taste profile at `now_ms` (unix milliseconds), cached with the search library and
    /// refreshed when plays, likes, lists or downloads change. On a database error returns an
    /// empty profile (personalization is best-effort and must never break search). Does not
    /// wait for a build under way: the last known profile is returned then.
    pub fn taste_profile(&self, now_ms: i64) -> Arc<TasteProfile> {
        Arc::clone(self.search_library_now(now_ms).taste())
    }

    /// Nothing to do any more: the database counts its own changes (`library_revision`), also
    /// those of other connections. Kept because every writer of a taste source calls it.
    pub fn invalidate_taste(&self) {}
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::{AlbumRef, ArtistRef, Track};

    use super::*;

    fn track(id: &str, artist: (Option<&str>, &str), album: Option<&str>) -> Track {
        Track {
            provider: "p".into(),
            id: id.into(),
            title: format!("t{id}"),
            artists: vec![ArtistRef {
                id: artist.0.map(str::to_string),
                name: artist.1.into(),
            }],
            album: album.map(|a| AlbumRef {
                id: a.into(),
                name: a.into(),
            }),
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    const DAY_MS: i64 = 86_400_000;
    const NOW_MS: i64 = 1_800_000_000_000;

    #[test]
    fn plays_build_artist_affinity() {
        let s = Store::open_in_memory().unwrap();
        for i in 0..5 {
            s.record_play(
                &track(&i.to_string(), (Some("A1"), "Alpha"), None),
                NOW_MS / 1000,
            )
            .unwrap();
        }
        let p = s.taste_profile(NOW_MS);
        assert!((p.artist_affinity(Some("A1"), "x") - 1.0).abs() < 1e-6);
        // Name fallback when the result carries no id.
        assert!((p.artist_affinity(None, "  ALPHA ") - 1.0).abs() < 1e-6);
        assert_eq!(p.artist_affinity(Some("zzz"), "Nobody"), 0.0);
    }

    #[test]
    fn single_play_is_a_weak_signal() {
        let s = Store::open_in_memory().unwrap();
        s.record_play(&track("1", (None, "Solo"), None), NOW_MS / 1000)
            .unwrap();
        let a = s.taste_profile(NOW_MS).artist_affinity(None, "solo");
        assert!(a > 0.0 && a < 0.3);
    }

    #[test]
    fn decay_halves_every_thirty_days() {
        let s = Store::open_in_memory().unwrap();
        s.record_play(
            &track("1", (None, "Old"), None),
            (NOW_MS - 30 * DAY_MS) / 1000,
        )
        .unwrap();
        s.record_play(&track("2", (None, "New"), None), NOW_MS / 1000)
            .unwrap();
        let p = s.taste_profile(NOW_MS);
        let old = p.artist_affinity(None, "Old");
        let new = p.artist_affinity(None, "New");
        assert!((old * 2.0 - new).abs() < 1e-4, "old={old} new={new}");
    }

    #[test]
    fn like_counts_triple_and_is_invalidated() {
        let s = Store::open_in_memory()
            .unwrap()
            .with_clock(std::sync::Arc::new(|| NOW_MS / 1000));
        let t = track("1", (None, "Liked"), None);
        s.record_play(&track("2", (None, "Played"), None), NOW_MS / 1000)
            .unwrap();
        let before = s.taste_profile(NOW_MS);
        assert_eq!(before.artist_affinity(None, "Liked"), 0.0);
        s.like(&t).unwrap();
        let p = s.taste_profile(NOW_MS);
        let liked = p.artist_affinity(None, "Liked");
        let played = p.artist_affinity(None, "Played");
        assert!((liked - 3.0 * played).abs() < 1e-4, "{liked} vs {played}");
        s.unlike("p", "1").unwrap();
        assert_eq!(s.taste_profile(NOW_MS).artist_affinity(None, "Liked"), 0.0);
    }

    #[test]
    fn clear_history_empties_profile() {
        let s = Store::open_in_memory().unwrap();
        s.record_play(&track("1", (Some("A"), "A"), Some("X")), NOW_MS / 1000)
            .unwrap();
        assert!(!s.taste_profile(NOW_MS).is_empty());
        s.clear_history().unwrap();
        assert!(s.taste_profile(NOW_MS).is_empty());
    }

    #[test]
    fn capped_to_top_artists() {
        let s = Store::open_in_memory().unwrap();
        for i in 0..MAX_ARTISTS + 50 {
            s.record_play(
                &track(&i.to_string(), (None, &format!("artist {i}")), None),
                NOW_MS / 1000,
            )
            .unwrap();
        }
        assert_eq!(s.taste_profile(NOW_MS).artist_count(), MAX_ARTISTS);
    }

    #[test]
    fn caps_bound_work() {
        let s = Store::open_in_memory().unwrap();
        // Oversized JSON row is skipped.
        let mut big = track("big", (None, "Huge"), None);
        big.title = "x".repeat(20_000);
        s.record_play(&big, NOW_MS / 1000).unwrap();
        // Many artists on one play: only the first 10 count; long names truncated.
        let mut many = track("many", (None, "a0"), None);
        many.artists = (0..50)
            .map(|i| ArtistRef {
                id: None,
                name: format!("artist{i}"),
            })
            .collect();
        many.artists[0].name = "n".repeat(1000);
        s.record_play(&many, NOW_MS / 1000).unwrap();
        let p = s.taste_profile(NOW_MS);
        assert_eq!(p.artist_affinity(None, "Huge"), 0.0);
        assert!(p.artist_affinity(None, "artist9") > 0.0);
        assert_eq!(p.artist_affinity(None, "artist10"), 0.0);
        assert!(p.artist_affinity(None, &"n".repeat(200)) > 0.0);
        assert_eq!(normalize_capped(&"é".repeat(500)).chars().count(), 200);
    }

    #[test]
    fn accumulator_stops_admitting_new_keys() {
        let mut acc = TasteBuilder::default();
        for i in 0..(MAX_ACC_KEYS + 100) {
            acc.add(
                artist_keys([(None, format!("artist {i}").as_str())]).iter(),
                1.0,
            );
        }
        assert_eq!(acc.artists.len(), MAX_ACC_KEYS);
        // Existing keys still update.
        acc.add(artist_keys([(None, "artist 0")]).iter(), 1.0);
        assert_eq!(acc.artists["\nartist 0"].weight, 2.0);
    }

    #[test]
    fn profile_is_shared_not_copied() {
        let s = Store::open_in_memory().unwrap();
        let a = s.taste_profile(NOW_MS);
        let b = s.taste_profile(NOW_MS);
        assert!(Arc::ptr_eq(&a, &b));
    }

    #[test]
    fn normalizes_names() {
        assert_eq!(normalize_name("  Sezen  Aksu!! "), "sezen aksu");
        assert_eq!(normalize_name("İstanbul"), normalize_name("istanbul"));
        assert_eq!(normalize_name("ISPARTA ılık"), "isparta ilik");
        assert_eq!(normalize_name("Şağlık çöp ÜÖ"), "saglik cop uo");
        assert_eq!(normalize_name("Mo\u{308}tley"), normalize_name("Motley"));
    }

    #[test]
    fn saved_songs_shape_the_profile_but_do_not_drown_plays() {
        let s = Store::open_in_memory().unwrap();
        let list = s.create_playlist("Yol", None).unwrap();
        let saved: Vec<Track> = (0..200)
            .map(|i| track(&format!("s{i}"), (None, "Saved"), None))
            .collect();
        s.add_to_playlist(list, &saved).unwrap();
        for i in 0..5 {
            s.record_play(
                &track(&format!("p{i}"), (None, "Played"), None),
                NOW_MS / 1000,
            )
            .unwrap();
        }
        let p = s.taste_profile(NOW_MS);
        assert_eq!(p.artist_weight(None, "Saved"), SAVED_MAX as f32);
        assert_eq!(p.artist_weight(None, "Played"), 5.0);
        // An excluded list says nothing about the taste.
        s.set_playlist_taste_off(list, true).unwrap();
        assert_eq!(s.taste_profile(NOW_MS).artist_weight(None, "Saved"), 0.0);
    }

    #[test]
    fn a_namesake_with_another_id_counts_half() {
        let s = Store::open_in_memory().unwrap();
        for i in 0..4 {
            s.record_play(
                &track(&i.to_string(), (Some("A1"), "Alpha"), None),
                NOW_MS / 1000,
            )
            .unwrap();
        }
        let p = s.taste_profile(NOW_MS);
        assert_eq!(p.artist_weight(Some("A1"), "Alpha"), 4.0);
        assert_eq!(p.artist_weight(None, "Alpha"), 4.0);
        assert_eq!(p.artist_weight(Some("B7"), "Alpha"), 2.0);
    }

    #[test]
    fn changes_are_seen_at_once() {
        let s = Store::open_in_memory().unwrap();
        s.record_play(&track("1", (None, "Old"), None), NOW_MS / 1000)
            .unwrap();
        assert_eq!(s.taste_profile(NOW_MS).artist_affinity(None, "Fresh"), 0.0);
        s.like(&track("2", (None, "Fresh"), None)).unwrap();
        assert!(s.taste_profile(NOW_MS).artist_affinity(None, "Fresh") > 0.0);
    }
}
