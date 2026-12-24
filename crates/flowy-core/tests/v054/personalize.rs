//! Copied unchanged from 0.5.4 (`eb787e3`, crates/flowy-core/src/personalize.rs) for the
//! evaluation only; the store helper and the tests are left out.
#![allow(dead_code)]

use super::taste::{TasteProfile, normalize_name};
use flowy_plugin_api::{ArtistRef, SearchResults};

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
