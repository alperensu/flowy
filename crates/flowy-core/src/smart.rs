//! Smart shuffle ("Akıllı karıştırma"), a shuffle mode: which recommended tracks may enter the
//! queue, which seeds ask for them and what the player bar cycle looks like.

use std::collections::HashSet;

use flowy_plugin_api::Track;
use flowy_store::hidden_artist_key;

use crate::queue::track_key;

/// Seeds asked per batch (context tracks plus taste seeds).
pub const SEEDS_PER_BATCH: usize = 4;
/// At most this many seeds come from the playing context; the rest are taste seeds.
const CONTEXT_SEEDS: usize = 2;
/// A new batch is fetched when fewer recommendations than this wait unplaced.
pub const POOL_LOW: usize = 3;
/// The pool never grows beyond this (older leftovers stay out).
pub const POOL_MAX: usize = 30;

/// The player bar shuffle button: off, plain shuffle, smart shuffle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShuffleMode {
    #[default]
    Off,
    Shuffle,
    Smart,
}

impl ShuffleMode {
    /// One click on the button: Kapalı → Karıştır → Akıllı karıştır → Kapalı. Without smart
    /// shuffle (turned off in settings) the cycle is just Kapalı → Karıştır → Kapalı.
    pub fn next(self, smart_allowed: bool) -> ShuffleMode {
        match self {
            ShuffleMode::Off => ShuffleMode::Shuffle,
            ShuffleMode::Shuffle if smart_allowed => ShuffleMode::Smart,
            ShuffleMode::Shuffle | ShuffleMode::Smart => ShuffleMode::Off,
        }
    }

    pub fn from_flags(shuffle: bool, smart: bool) -> ShuffleMode {
        match (shuffle, smart) {
            (false, _) => ShuffleMode::Off,
            (true, false) => ShuffleMode::Shuffle,
            (true, true) => ShuffleMode::Smart,
        }
    }

    pub fn shuffle(self) -> bool {
        self != ShuffleMode::Off
    }

    pub fn smart(self) -> bool {
        self == ShuffleMode::Smart
    }

    pub fn index(self) -> i32 {
        match self {
            ShuffleMode::Off => 0,
            ShuffleMode::Shuffle => 1,
            ShuffleMode::Smart => 2,
        }
    }

    pub fn from_index(i: i32) -> ShuffleMode {
        match i {
            1 => ShuffleMode::Shuffle,
            2 => ShuffleMode::Smart,
            _ => ShuffleMode::Off,
        }
    }
}

/// What the smart shuffle is doing, for the small inline hint next to the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SmartStatus {
    /// Nothing to say (smart shuffle off, or recommendations are in place).
    #[default]
    Idle,
    /// A batch is being fetched in the background.
    Loading,
    /// No recommendation could be had; the queue is a plain shuffle.
    Unavailable,
}

impl SmartStatus {
    pub fn index(self) -> i32 {
        match self {
            SmartStatus::Idle => 0,
            SmartStatus::Loading => 1,
            SmartStatus::Unavailable => 2,
        }
    }
}

/// The status after a refill decision: `inflight` a batch is on its way, `offline` the
/// connection is known to be down, `pending` recommendations already wait in the queue,
/// `failed` the last batch brought nothing.
pub fn smart_status(
    smart_active: bool,
    inflight: bool,
    offline: bool,
    pending: usize,
    failed: bool,
) -> SmartStatus {
    if !smart_active || pending > 0 {
        SmartStatus::Idle
    } else if offline || failed {
        SmartStatus::Unavailable
    } else if inflight {
        SmartStatus::Loading
    } else {
        SmartStatus::Idle
    }
}

/// Seeds for one recommendation batch: the most recent context tracks first (at most
/// [`CONTEXT_SEEDS`]), then the user's taste: a liked track and a frequently played one, both
/// rotating with `round` so successive batches ask about different tracks. Distinct keys only,
/// at most `n`.
pub fn pick_seeds(
    context: &[Track],
    liked: &[Track],
    history: &[Track],
    round: usize,
    n: usize,
) -> Vec<Track> {
    let mut out: Vec<Track> = Vec::new();
    let mut keys: HashSet<String> = HashSet::new();
    let mut push = |t: &Track, out: &mut Vec<Track>| {
        if out.len() < n && keys.insert(track_key(t)) {
            out.push(t.clone());
        }
    };
    for t in context.iter().take(CONTEXT_SEEDS) {
        push(t, &mut out);
    }
    if !liked.is_empty() {
        // Walk from the rotating start until one new seed is taken.
        for k in 0..liked.len() {
            let before = out.len();
            push(&liked[(round + k) % liked.len()], &mut out);
            if out.len() > before {
                break;
            }
        }
    }
    for t in frequent_tracks(history, 5)
        .iter()
        .cycle()
        .skip(round)
        .take(5)
    {
        let before = out.len();
        push(t, &mut out);
        if out.len() > before {
            break;
        }
    }
    // A thin taste profile leaves room: more context seeds fill it.
    for t in context.iter().skip(CONTEXT_SEEDS) {
        push(t, &mut out);
    }
    out
}

/// The `limit` most played tracks of a play history (ties keep the more recent first; the
/// history is newest first).
pub fn frequent_tracks(history: &[Track], limit: usize) -> Vec<Track> {
    let mut counts: Vec<(String, usize, Track)> = Vec::new();
    for t in history {
        let key = track_key(t);
        match counts.iter_mut().find(|(k, _, _)| *k == key) {
            Some(e) => e.1 += 1,
            None => counts.push((key, 1, t.clone())),
        }
    }
    // Stable sort: equal counts keep their first-seen (most recent) order.
    counts.sort_by_key(|a| std::cmp::Reverse(a.1));
    counts.into_iter().take(limit).map(|(_, _, t)| t).collect()
}

/// The `hidden` set for [`artist_hidden`]: every hidden artist under its stored key and under
/// its name key, so a track that carries no channel id (or another one) is still caught.
pub fn hidden_artist_set(rows: &[flowy_store::HiddenArtist]) -> HashSet<String> {
    let mut set = HashSet::new();
    for h in rows {
        set.insert(h.key.clone());
        if let Some(k) = hidden_artist_key(None, &h.name) {
            set.insert(k);
        }
    }
    set
}

/// Whether one of the track's artists is hidden by the user ("Bunu önerme" for artists on the
/// home page); `hidden` holds `hidden_artist_key` values.
pub fn artist_hidden(t: &Track, hidden: &HashSet<String>) -> bool {
    !hidden.is_empty()
        && t.artists.iter().any(|a| {
            hidden_artist_key(a.id.as_deref(), &a.name).is_some_and(|k| hidden.contains(&k))
                || hidden_artist_key(None, &a.name).is_some_and(|k| hidden.contains(&k))
        })
}

/// Merges the provider answers (one list per seed, round-robin so every seed contributes) and
/// keeps only tracks that are fit to recommend: not in any `excluded` set (context tracks,
/// blocked "Bunu önerme" tracks, recently played tracks), not by a hidden artist, not already
/// suggested this session (`seen`, which also receives the kept keys) and not repeated inside
/// the batch.
pub fn filter_recommendations(
    batches: Vec<Vec<Track>>,
    excluded: &[&HashSet<String>],
    hidden_artists: &HashSet<String>,
    seen: &mut HashSet<String>,
) -> Vec<Track> {
    let longest = batches.iter().map(Vec::len).max().unwrap_or(0);
    let mut out = Vec::new();
    for round in 0..longest {
        for batch in &batches {
            let Some(t) = batch.get(round) else { continue };
            let key = track_key(t);
            if excluded.iter().any(|set| set.contains(&key))
                || artist_hidden(t, hidden_artists)
                || !seen.insert(key)
            {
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
            &HashSet::new(),
            &mut seen,
        );
        let ids: Vec<&str> = out.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["n1", "n2"]);
        // Kept ones are now "seen": the next batch cannot offer them again.
        let again = filter_recommendations(
            vec![vec![t("n1"), t("n3")]],
            &[],
            &HashSet::new(),
            &mut seen,
        );
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].id, "n3");
    }

    #[test]
    fn answers_interleave_round_robin() {
        let mut seen = HashSet::new();
        let out = filter_recommendations(
            vec![vec![t("a1"), t("a2")], vec![t("b1"), t("b2")]],
            &[],
            &HashSet::new(),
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

    fn tk(id: &str, artist_id: Option<&str>, artist: &str) -> Track {
        let mut x = t(id);
        x.artists = vec![ArtistRef {
            id: artist_id.map(String::from),
            name: artist.into(),
        }];
        x
    }

    #[test]
    fn cycle_goes_off_shuffle_smart_off() {
        let mut m = ShuffleMode::Off;
        let mut seen = vec![];
        for _ in 0..4 {
            m = m.next(true);
            seen.push(m);
        }
        assert_eq!(
            seen,
            [
                ShuffleMode::Shuffle,
                ShuffleMode::Smart,
                ShuffleMode::Off,
                ShuffleMode::Shuffle
            ]
        );
        // Smart shuffle turned off in settings: the cycle skips it, and an active smart mode
        // still leaves to Off.
        assert_eq!(ShuffleMode::Shuffle.next(false), ShuffleMode::Off);
        assert_eq!(ShuffleMode::Smart.next(false), ShuffleMode::Off);
    }

    #[test]
    fn mode_flags_and_indexes_round_trip() {
        for m in [ShuffleMode::Off, ShuffleMode::Shuffle, ShuffleMode::Smart] {
            assert_eq!(ShuffleMode::from_flags(m.shuffle(), m.smart()), m);
            assert_eq!(ShuffleMode::from_index(m.index()), m);
        }
        // Smart without shuffle is just "off".
        assert_eq!(ShuffleMode::from_flags(false, true), ShuffleMode::Off);
        assert_eq!(ShuffleMode::from_index(9), ShuffleMode::Off);
    }

    #[test]
    fn seeds_mix_context_and_taste_and_rotate() {
        let ctx = [t("c1"), t("c2"), t("c3")];
        let liked = [t("l1"), t("l2")];
        let hist = [t("h1"), t("h2"), t("h1"), t("h3")];
        let ids = |v: Vec<Track>| v.into_iter().map(|x| x.id).collect::<Vec<_>>();
        let first = ids(pick_seeds(&ctx, &liked, &hist, 0, 4));
        assert_eq!(first, ["c1", "c2", "l1", "h1"]);
        let second = ids(pick_seeds(&ctx, &liked, &hist, 1, 4));
        assert_eq!(second, ["c1", "c2", "l2", "h2"]);
        // No taste data: the context fills the room; with nothing at all there is no seed.
        assert_eq!(ids(pick_seeds(&ctx, &[], &[], 0, 4)), ["c1", "c2", "c3"]);
        assert!(pick_seeds(&[], &[], &[], 0, 4).is_empty());
        // A liked track already in the context is not asked twice.
        let dup = ids(pick_seeds(&[t("l1")], &[t("l1")], &[], 0, 4));
        assert_eq!(dup, ["l1"]);
    }

    #[test]
    fn frequent_tracks_orders_by_count_then_recency() {
        let hist = [t("a"), t("b"), t("b"), t("c"), t("a"), t("b")];
        let ids: Vec<String> = frequent_tracks(&hist, 2)
            .into_iter()
            .map(|x| x.id)
            .collect();
        assert_eq!(ids, ["b", "a"]);
    }

    #[test]
    fn hidden_artists_and_recent_plays_are_excluded() {
        let recent = set(&["just-played"]);
        let hidden: HashSet<String> = [
            hidden_artist_key(Some("UC1"), "X").unwrap(),
            hidden_artist_key(None, "Gizli Ad").unwrap(),
        ]
        .into_iter()
        .collect();
        let mut seen = HashSet::new();
        let out = filter_recommendations(
            vec![vec![
                tk("ok", Some("UC9"), "Iyi"),
                t("just-played"),
                tk("byid", Some("UC1"), "Başka Ad"),
                tk("byname", Some("UC7"), "Gizli Ad"),
                tk("noid", None, "gizli ad"),
            ]],
            &[&recent],
            &hidden,
            &mut seen,
        );
        let ids: Vec<&str> = out.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, ["ok"]);
    }

    #[test]
    fn status_falls_back_quietly_when_offline_or_empty() {
        // Smart off: never a hint.
        assert_eq!(smart_status(false, true, true, 0, true), SmartStatus::Idle);
        // Recommendations in place: no hint even offline.
        assert_eq!(smart_status(true, false, true, 2, false), SmartStatus::Idle);
        // Offline or an empty answer: plain shuffle plus the unavailable hint.
        assert_eq!(
            smart_status(true, false, true, 0, false),
            SmartStatus::Unavailable
        );
        assert_eq!(
            smart_status(true, false, false, 0, true),
            SmartStatus::Unavailable
        );
        // Fetching: loading hint.
        assert_eq!(
            smart_status(true, true, false, 0, false),
            SmartStatus::Loading
        );
        assert_eq!(
            smart_status(true, false, false, 0, false),
            SmartStatus::Idle
        );
    }
}
