//! Local search personalization: nudges search results toward what the user
//! listens to. Everything is computed on-device from the store's taste profile;
//! nothing is sent anywhere. Private-session plays are never recorded, so they
//! cannot influence the ranking (personalization itself still works during a
//! private session: it only reads local data).

use flowy_plugin_api::{ArtistRef, SearchResults};
use flowy_store::{Store, TasteProfile, normalize_name};

/// Settings key for the "personalize search by my listening history" toggle
/// (boolean, default [`SEARCH_PERSONALIZE_DEFAULT`]).
pub const SEARCH_PERSONALIZE_KEY: &str = "search.personalize";
pub const SEARCH_PERSONALIZE_DEFAULT: bool = true;
/// Default blend strength.
pub const DEFAULT_STRENGTH: f32 = 1.0;
/// An item with maximal affinity moves up by fewer than this many positions
/// at strength 1.0.
const MAX_SHIFT: f32 = 5.0;
/// Strength is clamped to this range.
const MAX_STRENGTH: f32 = 1.0;

/// True if the normalized `title` equals the normalized `query` (and is
/// non-empty).
pub fn is_exact_title_match(query: &str, title: &str) -> bool {
    let q = normalize_name(query);
    !q.is_empty() && q == normalize_name(title)
}

fn best_artist(profile: &TasteProfile, artists: &[ArtistRef]) -> f32 {
    artists
        .iter()
        .map(|a| profile.artist_affinity(a.id.as_deref(), &a.name))
        .fold(0.0, f32::max)
}

/// Stable reorder by `position score + shift * affinity`. If `pin_first`, the
/// first element is held at position 0.
fn rerank<T>(items: &mut Vec<T>, affinity: impl Fn(&T) -> f32, shift: f32, pin_first: bool) {
    if items.len() < 2 || shift <= 0.0 {
        return;
    }
    let n = items.len();
    let mut keyed: Vec<(f32, T)> = std::mem::take(items)
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let score = if pin_first && i == 0 {
                f32::INFINITY
            } else {
                -(i as f32) + shift * affinity(&t).clamp(0.0, 1.0)
            };
            (score, t)
        })
        .collect();
    // Stable sort: equal scores keep the provider order.
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
    debug_assert_eq!(keyed.len(), n);
    items.extend(keyed.into_iter().map(|(_, t)| t));
}

/// Re-ranks every section by blending the provider order (dominant) with the
/// user's taste. No query is known, so no exact-match pinning; prefer
/// [`personalize_search_for_query`].
pub fn personalize_search(results: &mut SearchResults, profile: &TasteProfile, strength: f32) {
    personalize_search_for_query(results, profile, strength, "");
}

/// Like [`personalize_search`], but a first result whose title/name exactly
/// matches `query` (normalized) stays at position 0 in its section.
///
/// Each item moves up by at most four positions (strictly fewer than 5 at
/// strength 1.0), so a clearly more relevant result is never overtaken by
/// taste alone. `strength` is clamped to `0.0..=1.0`; `0` is a no-op.
pub fn personalize_search_for_query(
    results: &mut SearchResults,
    profile: &TasteProfile,
    strength: f32,
    query: &str,
) {
    let strength = if strength.is_finite() {
        strength.clamp(0.0, MAX_STRENGTH)
    } else {
        0.0
    };
    if strength == 0.0 || profile.is_empty() {
        return;
    }
    let shift = MAX_SHIFT * strength;

    let pin = results
        .tracks
        .first()
        .is_some_and(|t| is_exact_title_match(query, &t.title));
    rerank(
        &mut results.tracks,
        |t| {
            let album = t
                .album
                .as_ref()
                .map_or(0.0, |a| profile.album_affinity(&a.id));
            best_artist(profile, &t.artists) + album
        },
        shift,
        pin,
    );

    let pin = results
        .albums
        .first()
        .is_some_and(|a| is_exact_title_match(query, &a.title));
    rerank(
        &mut results.albums,
        |a| best_artist(profile, &a.artists) + profile.album_affinity(&a.id),
        shift,
        pin,
    );

    let pin = results
        .artists
        .first()
        .is_some_and(|a| is_exact_title_match(query, &a.name));
    rerank(
        &mut results.artists,
        |a| profile.artist_affinity(Some(&a.id), &a.name),
        shift,
        pin,
    );

    let pin = results
        .playlists
        .first()
        .is_some_and(|p| is_exact_title_match(query, &p.title));
    rerank(
        &mut results.playlists,
        // Playlists carry no artist; an owner named like a known artist counts.
        |p| {
            p.owner
                .as_deref()
                .map_or(0.0, |o| profile.artist_affinity(None, o))
        },
        shift,
        pin,
    );
}

/// Convenience for callers holding a [`Store`]: honors the `search.personalize`
/// setting (default on), reads the cached taste profile at `now_ms` (unix
/// milliseconds) and applies [`personalize_search_for_query`] at default
/// strength. Returns whether personalization was applied.
pub fn personalize_with_store(
    store: &Store,
    results: &mut SearchResults,
    query: &str,
    now_ms: i64,
) -> bool {
    let on = store
        .get::<bool>(SEARCH_PERSONALIZE_KEY)
        .unwrap_or(SEARCH_PERSONALIZE_DEFAULT);
    if !on {
        return false;
    }
    let profile = store.taste_profile(now_ms);
    personalize_search_for_query(results, &profile, DEFAULT_STRENGTH, query);
    true
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::{AlbumRef, ArtistRef, ArtistSummary, Track};

    use super::*;

    const NOW_MS: i64 = 1_800_000_000_000;

    fn track(id: &str, title: &str, artist: &str) -> Track {
        Track {
            provider: "p".into(),
            id: id.into(),
            title: title.into(),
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

    fn profile_for(artist: &str) -> std::sync::Arc<TasteProfile> {
        let s = Store::open_in_memory().unwrap();
        for i in 0..6 {
            s.record_play(&track(&format!("h{i}"), "h", artist), NOW_MS / 1000)
                .unwrap();
        }
        s.taste_profile(NOW_MS)
    }

    fn ids(r: &SearchResults) -> Vec<&str> {
        r.tracks.iter().map(|t| t.id.as_str()).collect()
    }

    fn results(n: usize, fav_at: usize) -> SearchResults {
        let tracks = (0..n)
            .map(|i| {
                track(
                    &i.to_string(),
                    &format!("song {i}"),
                    if i == fav_at { "fav" } else { "other" },
                )
            })
            .collect();
        SearchResults {
            tracks,
            albums: vec![],
            artists: vec![],
            playlists: vec![],
        }
    }

    #[test]
    fn listened_artist_moves_up_but_bounded() {
        let p = profile_for("fav");
        let mut r = results(12, 8);
        personalize_search_for_query(&mut r, &p, 1.0, "zzz");
        let pos = ids(&r).iter().position(|i| *i == "8").unwrap();
        assert!(pos < 8, "should move up, at {pos}");
        assert!(pos >= 4, "at most 4 positions up, at {pos}");
    }

    #[test]
    fn far_result_is_not_promoted_past_bound() {
        let p = profile_for("fav");
        let mut r = results(20, 19);
        personalize_search_for_query(&mut r, &p, 1.0, "zzz");
        assert!(ids(&r).iter().position(|i| *i == "19").unwrap() >= 15);
    }

    #[test]
    fn exact_title_top_result_is_pinned() {
        let p = profile_for("fav");
        let mut r = results(6, 3);
        r.tracks[0].title = "Hello".into();
        personalize_search_for_query(&mut r, &p, 1.0, "  hello! ");
        assert_eq!(r.tracks[0].id, "0");
        assert!(is_exact_title_match("Hello", "hello"));
        assert!(!is_exact_title_match("", ""));
    }

    #[test]
    fn strength_zero_is_noop() {
        let p = profile_for("fav");
        let mut r = results(10, 7);
        let before = r.clone();
        personalize_search(&mut r, &p, 0.0);
        assert_eq!(r, before);
        personalize_search(&mut r, &p, f32::NAN);
        assert_eq!(r, before);
    }

    #[test]
    fn deterministic_and_stable_without_affinity() {
        let p = profile_for("fav");
        let mut r = results(8, 99);
        let before = r.clone();
        personalize_search(&mut r, &p, 1.0);
        assert_eq!(r, before);
        let mut a = results(12, 8);
        let mut b = a.clone();
        personalize_search(&mut a, &p, 1.0);
        personalize_search(&mut b, &p, 1.0);
        assert_eq!(a, b);
    }

    #[test]
    fn artists_section_is_reranked_by_name_fallback() {
        let p = profile_for("fav");
        let mk = |id: &str, name: &str| ArtistSummary {
            provider: "p".into(),
            id: id.into(),
            name: name.into(),
            thumbnails: vec![],
        };
        let mut r = SearchResults {
            tracks: vec![],
            albums: vec![],
            artists: vec![mk("1", "a"), mk("2", "b"), mk("ch-fav", "Fav")],
            playlists: vec![],
        };
        personalize_search(&mut r, &p, 1.0);
        assert_eq!(r.artists[0].id, "ch-fav");
    }

    #[test]
    fn store_helper_honors_setting_and_clear_history() {
        let s = Store::open_in_memory().unwrap();
        for i in 0..6 {
            s.record_play(&track(&format!("h{i}"), "h", "fav"), NOW_MS / 1000)
                .unwrap();
        }
        let mut r = results(12, 8);
        assert!(personalize_with_store(&s, &mut r, "zzz", NOW_MS));
        assert_ne!(ids(&r)[8], "8");

        s.set(SEARCH_PERSONALIZE_KEY, &false).unwrap();
        let mut r = results(12, 8);
        let before = r.clone();
        assert!(!personalize_with_store(&s, &mut r, "zzz", NOW_MS));
        assert_eq!(r, before);

        s.set(SEARCH_PERSONALIZE_KEY, &true).unwrap();
        s.clear_history().unwrap();
        let mut r = results(12, 8);
        let before = r.clone();
        personalize_with_store(&s, &mut r, "zzz", NOW_MS);
        assert_eq!(r, before);
    }
}
