//! Smart shuffle ("Akıllı Karıştırma"): which recommended tracks may enter the queue.

use std::collections::HashSet;

use flowy_plugin_api::Track;

use crate::queue::track_key;

/// Toast when no recommendation could be had (offline, empty or failed provider answer).
pub const NO_RECOMMENDATIONS_TOAST: &str = "Öneri bulunamadı, normal karıştırma";

/// Seeds (recent playlist tracks) asked per batch.
pub const SEEDS_PER_BATCH: usize = 3;
/// A new batch is fetched when fewer recommendations than this wait unplaced.
pub const POOL_LOW: usize = 3;
/// The pool never grows beyond this (older leftovers stay out).
pub const POOL_MAX: usize = 30;

/// Merges the provider answers (one list per seed, round-robin so every seed contributes) and
/// keeps only tracks that are fit to recommend: not in any `excluded` set (playlist tracks,
/// blocked "Bunu önerme" tracks), not already suggested this session (`seen`, which also
/// receives the kept keys) and not repeated inside the batch.
pub fn filter_recommendations(
    batches: Vec<Vec<Track>>,
    excluded: &[&HashSet<String>],
    seen: &mut HashSet<String>,
) -> Vec<Track> {
    let longest = batches.iter().map(Vec::len).max().unwrap_or(0);
    let mut out = Vec::new();
    for round in 0..longest {
        for batch in &batches {
            let Some(t) = batch.get(round) else { continue };
            let key = track_key(t);
            if excluded.iter().any(|set| set.contains(&key)) || !seen.insert(key) {
                continue;
            }
            out.push(t.clone());
        }
    }
    out
}

/// `local:<id>` playlist key → the local playlist id.
pub fn local_playlist_id(playlist_key: &str) -> Option<i64> {
    playlist_key.strip_prefix("local:")?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::ArtistRef;

    fn t(id: &str) -> Track {
        Track {
            provider: "p".into(),
            id: id.into(),
            title: id.into(),
            artists: vec![ArtistRef {
                id: None,
                name: "A".into(),
            }],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn set(keys: &[&str]) -> HashSet<String> {
        keys.iter().map(|k| format!("p:{k}")).collect()
    }

    #[test]
    fn excludes_playlist_blocked_and_seen_and_dedupes() {
        let playlist = set(&["a", "b"]);
        let blocked = set(&["x"]);
        let mut seen = set(&["old"]);
        let out = filter_recommendations(
            vec![
                vec![t("a"), t("n1"), t("x"), t("old")],
                vec![t("n1"), t("n2"), t("b")],
            ],
            &[&playlist, &blocked],
            &mut seen,
        );
        let ids: Vec<&str> = out.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["n1", "n2"]);
        // Kept ones are now "seen": the next batch cannot offer them again.
        let again = filter_recommendations(vec![vec![t("n1"), t("n3")]], &[], &mut seen);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].id, "n3");
    }

    #[test]
    fn answers_interleave_round_robin() {
        let mut seen = HashSet::new();
        let out = filter_recommendations(
            vec![vec![t("a1"), t("a2")], vec![t("b1"), t("b2")]],
            &[],
            &mut seen,
        );
        let ids: Vec<&str> = out.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["a1", "b1", "a2", "b2"]);
    }

    #[test]
    fn local_keys_parse() {
        assert_eq!(local_playlist_id("local:12"), Some(12));
        assert_eq!(local_playlist_id("PL123"), None);
        assert_eq!(local_playlist_id("local:x"), None);
    }
}
