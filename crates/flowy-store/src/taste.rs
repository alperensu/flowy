//! Local taste profile: what the user listens to, derived only from the
//! on-device `plays` and `liked` tables. Nothing here leaves the machine, and
//! private-session plays are never recorded, so they cannot appear here.

use std::collections::HashMap;

use flowy_plugin_api::Track;
use rusqlite::params;

use crate::Store;
use crate::library::track_from_json;

/// Half-life of a play's influence, in days.
const HALF_LIFE_DAYS: f64 = 30.0;
/// A like counts this many plays (with a recency floor, see `like_weight`).
const LIKE_MULTIPLIER: f64 = 3.0;
/// Album weight relative to artist weight.
const ALBUM_FACTOR: f64 = 0.5;
/// Only the strongest artists are kept.
const MAX_ARTISTS: usize = 200;
/// Only the strongest albums are kept.
const MAX_ALBUMS: usize = 200;
/// Raw weight at which affinity saturates to 1.0 (about five recent plays);
/// keeps a single play from producing a full-strength signal.
const SATURATION: f64 = 5.0;
/// Cached profiles older than this are recomputed (decay drifts slowly).
const CACHE_TTL_MS: i64 = 10 * 60 * 1000;
/// Upper bound on plays read per computation.
const MAX_PLAYS_READ: i64 = 10_000;
const MS_PER_DAY: f64 = 86_400_000.0;

fn is_combining_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

/// Folds one char for matching; `None` drops it (combining marks).
fn fold_char(c: char) -> Option<char> {
    if is_combining_mark(c) {
        return None;
    }
    Some(match c {
        // Turkish letters fold to their ASCII base so "İstanbul" == "istanbul".
        'İ' | 'ı' | 'I' => 'i',
        'ş' | 'Ş' => 's',
        'ğ' | 'Ğ' => 'g',
        'ç' | 'Ç' => 'c',
        'ö' | 'Ö' => 'o',
        'ü' | 'Ü' => 'u',
        c => {
            return c
                .to_lowercase()
                .next()
                .filter(|_| c.to_lowercase().count() == 1);
        }
    })
}

/// Normalizes a name or title for matching: case/diacritic-folded
/// alphanumerics separated by single spaces. Shared by taste lookups and
/// exact-title detection.
pub fn normalize_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        // Multi-char lowercase expansions (other than the Turkish ones above)
        // are folded by hand.
        let folded: Vec<char> = match fold_char(c) {
            Some(f) => vec![f],
            None if is_combining_mark(c) => continue,
            None => c.to_lowercase().collect(),
        };
        for f in folded {
            if is_combining_mark(f) {
                continue;
            }
            if f.is_alphanumeric() {
                out.push(f);
            } else if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Affinity values are in `0.0..=1.0`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TasteProfile {
    /// Keyed by `id:<artist id>` and `name:<normalized name>`.
    artists: HashMap<String, f32>,
    /// Keyed by album id.
    albums: HashMap<String, f32>,
}

impl TasteProfile {
    pub fn is_empty(&self) -> bool {
        self.artists.is_empty() && self.albums.is_empty()
    }

    /// Affinity for an artist: by id when present, falling back to the
    /// normalized name.
    pub fn artist_affinity(&self, id: Option<&str>, name: &str) -> f32 {
        let by_id = id
            .filter(|i| !i.is_empty())
            .and_then(|i| self.artists.get(&format!("id:{i}")))
            .copied();
        let v = by_id
            .or_else(|| {
                self.artists
                    .get(&format!("name:{}", normalize_name(name)))
                    .copied()
            })
            .unwrap_or(0.0);
        if v.is_finite() { v } else { 0.0 }
    }

    /// Affinity for an album id.
    pub fn album_affinity(&self, album_id: &str) -> f32 {
        let v = self.albums.get(album_id).copied().unwrap_or(0.0);
        if v.is_finite() { v } else { 0.0 }
    }

    /// Number of distinct artists in the profile.
    pub fn artist_count(&self) -> usize {
        self.artists
            .keys()
            .filter(|k| k.starts_with("name:"))
            .count()
    }
}

#[derive(Default)]
pub(crate) struct TasteCache {
    slot: Option<(i64, TasteProfile)>,
    /// Bumped on every invalidation; a computation only stores its result if
    /// the generation did not change while it ran.
    generation: u64,
}

impl TasteCache {
    pub(crate) fn invalidate(&mut self) {
        self.slot = None;
        self.generation = self.generation.wrapping_add(1);
    }
}

#[derive(Default)]
struct Acc {
    /// canonical key -> (weight, optional id, normalized name)
    artists: HashMap<String, (f64, Option<String>, String)>,
    albums: HashMap<String, f64>,
}

impl Acc {
    fn add(&mut self, t: &Track, w: f64) {
        for a in &t.artists {
            let name = normalize_name(&a.name);
            let id = a.id.clone().filter(|i| !i.is_empty());
            let key = match &id {
                Some(i) => format!("id:{i}"),
                None if !name.is_empty() => format!("name:{name}"),
                None => continue,
            };
            let e = self.artists.entry(key).or_insert((0.0, id, name));
            e.0 += w;
        }
        if let Some(al) = &t.album {
            *self.albums.entry(al.id.clone()).or_insert(0.0) += w * ALBUM_FACTOR;
        }
    }

    fn finish(self) -> TasteProfile {
        let mut artists: Vec<_> = self.artists.into_values().collect();
        // Strongest first; ties by name for determinism.
        artists.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
        artists.truncate(MAX_ARTISTS);
        let mut albums: Vec<_> = self.albums.into_iter().collect();
        albums.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        albums.truncate(MAX_ALBUMS);

        let top = artists.first().map_or(0.0, |a| a.0);
        let scale = top.max(SATURATION);
        let mut profile = TasteProfile::default();
        for (w, id, name) in artists {
            let v = (w / scale).min(1.0) as f32;
            if let Some(id) = id {
                profile.artists.insert(format!("id:{id}"), v);
            }
            if !name.is_empty() {
                let slot = profile.artists.entry(format!("name:{name}")).or_insert(0.0);
                *slot = slot.max(v);
            }
        }
        for (id, w) in albums {
            profile.albums.insert(id, (w / scale).min(1.0) as f32);
        }
        profile
    }
}

fn decay(age_ms: i64) -> f64 {
    let days = age_ms.max(0) as f64 / MS_PER_DAY;
    0.5f64.powf(days / HALF_LIFE_DAYS)
}

/// A like keeps some influence however old it is.
fn like_weight(age_ms: i64) -> f64 {
    LIKE_MULTIPLIER * (0.25 + 0.75 * decay(age_ms))
}

impl Store {
    /// Taste profile at `now_ms` (unix milliseconds). Cached for a few minutes
    /// and invalidated by `record_play`, `like`, `unlike` and `clear_history`.
    /// On a database error returns an empty profile (personalization is
    /// best-effort and must never break search).
    pub fn taste_profile(&self, now_ms: i64) -> TasteProfile {
        self.taste_profile_with(now_ms, || {})
    }

    /// `between` runs after the computation and before the result is stored
    /// (test hook for interleavings).
    fn taste_profile_with(&self, now_ms: i64, between: impl FnOnce()) -> TasteProfile {
        let generation = {
            let cache = self.taste.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, p)) = &cache.slot
                && now_ms.saturating_sub(*at).abs() < CACHE_TTL_MS
            {
                return p.clone();
            }
            cache.generation
        };
        let computed = self.compute_taste(now_ms);
        between();
        let Ok(profile) = computed else {
            // Do not cache a failure (e.g. a transient busy database).
            return TasteProfile::default();
        };
        let mut cache = self.taste.lock().unwrap_or_else(|e| e.into_inner());
        if cache.generation == generation {
            cache.slot = Some((now_ms, profile.clone()));
        }
        profile
    }

    fn compute_taste(&self, now_ms: i64) -> anyhow::Result<TasteProfile> {
        // Copy the rows out so the connection lock is not held while parsing.
        let (plays, likes) = {
            let conn = self.conn();
            let mut stmt =
                conn.prepare("SELECT json, at FROM plays ORDER BY at DESC, seq DESC LIMIT ?1")?;
            let plays = stmt
                .query_map(params![MAX_PLAYS_READ], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut stmt = conn.prepare("SELECT json, liked_at FROM liked")?;
            let likes = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            (plays, likes)
        };
        let mut acc = Acc::default();
        for (json, at) in plays {
            if let Ok(t) = track_from_json(json) {
                acc.add(&t, decay(now_ms.saturating_sub(at.saturating_mul(1000))));
            }
        }
        // Likes are explicit library actions: they count even if made during a
        // private session (only automatic play history is suppressed there).
        for (json, at) in likes {
            if let Ok(t) = track_from_json(json) {
                acc.add(
                    &t,
                    like_weight(now_ms.saturating_sub(at.saturating_mul(1000))),
                );
            }
        }
        Ok(acc.finish())
    }

    pub(crate) fn invalidate_taste(&self) {
        self.taste
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .invalidate();
    }
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::{AlbumRef, ArtistRef};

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
        }
    }

    const DAY_MS: i64 = 86_400_000;
    const NOW_MS: i64 = 1_800_000_000_000;

    #[test]
    fn plays_build_artist_and_album_affinity() {
        let s = Store::open_in_memory().unwrap();
        for i in 0..5 {
            s.record_play(
                &track(&i.to_string(), (Some("A1"), "Alpha"), Some("AL1")),
                NOW_MS / 1000,
            )
            .unwrap();
        }
        let p = s.taste_profile(NOW_MS);
        assert!((p.artist_affinity(Some("A1"), "x") - 1.0).abs() < 1e-6);
        // Name fallback when the result carries no id.
        assert!((p.artist_affinity(None, "  ALPHA ") - 1.0).abs() < 1e-6);
        assert!((p.album_affinity("AL1") - 0.5).abs() < 1e-6);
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
        for i in 0..250 {
            s.record_play(
                &track(&i.to_string(), (None, &format!("artist {i}")), None),
                NOW_MS / 1000,
            )
            .unwrap();
        }
        assert_eq!(s.taste_profile(NOW_MS).artist_count(), 200);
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
    fn invalidation_during_compute_is_not_cached() {
        let s = Store::open_in_memory().unwrap();
        s.record_play(&track("1", (None, "Old"), None), NOW_MS / 1000)
            .unwrap();
        // A like lands between compute and store: the stale result must not stick.
        let stale = s.taste_profile_with(NOW_MS, || {
            s.like(&track("2", (None, "Fresh"), None)).unwrap();
        });
        assert_eq!(stale.artist_affinity(None, "Fresh"), 0.0);
        assert!(s.taste_profile(NOW_MS).artist_affinity(None, "Fresh") > 0.0);
    }
}
