//! Copied unchanged from 0.5.4 (`eb787e3`, crates/flowy-store/src/taste.rs) for the evaluation only.
//! Left out: the cache and the tests; `compute_taste` takes the connection it used to own.
#![allow(dead_code)]

use std::collections::HashMap;

use flowy_plugin_api::Track;
use rusqlite::params;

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
/// Upper bound on plays read per computation.
const MAX_PLAYS_READ: i64 = 10_000;
/// Rows with larger JSON are skipped.
const MAX_JSON_BYTES: usize = 16 * 1024;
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
        Some((i, _)) => normalize_name(&s[..i]),
        None => normalize_name(s),
    }
}

fn cap_chars(s: &str) -> String {
    s.chars().take(MAX_KEY_CHARS).collect()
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
struct Acc {
    /// canonical key -> (weight, optional id, normalized name)
    artists: HashMap<String, (f64, Option<String>, String)>,
    albums: HashMap<String, f64>,
}

impl Acc {
    fn add(&mut self, t: &Track, w: f64) {
        for a in t.artists.iter().take(MAX_ARTISTS_PER_TRACK) {
            let name = normalize_capped(&a.name);
            let id = a.id.as_deref().filter(|i| !i.is_empty()).map(cap_chars);
            let key = match &id {
                Some(i) => format!("id:{i}"),
                None if !name.is_empty() => format!("name:{name}"),
                None => continue,
            };
            if let Some(e) = self.artists.get_mut(&key) {
                e.0 += w;
            } else if self.artists.len() < MAX_ACC_KEYS {
                self.artists.insert(key, (w, id, name));
            }
        }
        if let Some(al) = &t.album {
            let key = cap_chars(&al.id);
            if let Some(v) = self.albums.get_mut(&key) {
                *v += w * ALBUM_FACTOR;
            } else if self.albums.len() < MAX_ACC_KEYS {
                self.albums.insert(key, w * ALBUM_FACTOR);
            }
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

pub fn compute_taste(conn: &rusqlite::Connection, now_ms: i64) -> anyhow::Result<TasteProfile> {
    // Copy the rows out so the connection lock is not held while parsing.
    let (plays, likes) = {
        let mut stmt = conn.prepare(
            "SELECT json, at FROM plays WHERE taste_off = 0
             ORDER BY at DESC, seq DESC LIMIT ?1",
        )?;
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
        if json.len() > MAX_JSON_BYTES {
            continue;
        }
        if let Ok(t) = serde_json::from_str::<Track>(&json) {
            acc.add(&t, decay(now_ms.saturating_sub(at.saturating_mul(1000))));
        }
    }
    // Likes are explicit library actions: they count even if made during a
    // private session (only automatic play history is suppressed there).
    for (json, at) in likes {
        if let Ok(t) = serde_json::from_str::<Track>(&json) {
            acc.add(
                &t,
                like_weight(now_ms.saturating_sub(at.saturating_mul(1000))),
            );
        }
    }
    Ok(acc.finish())
}
