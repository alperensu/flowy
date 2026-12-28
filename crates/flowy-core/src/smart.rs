//! Smart shuffle ("Akıllı karıştırma"), a shuffle mode: which recommended tracks may enter the
//! queue, which seeds ask for them and what the player bar cycle looks like.

use std::collections::{HashMap, HashSet};

use flowy_plugin_api::Track;
use flowy_store::hidden_artist_key;

use crate::queue::track_key;

/// Seeds asked per batch from the playing context.
pub const SEEDS_PER_BATCH: usize = 4;
/// A new batch is fetched when fewer recommendations than this wait unplaced.
pub const POOL_LOW: usize = 3;
/// The pool never grows beyond this (older leftovers stay out).
pub const POOL_MAX: usize = 30;

const RADIO_HEAD: usize = 10;
const RADIO_LIMIT: usize = 25;
const CONSENSUS_WEIGHT: i32 = 3;
const PLAYLIST_ARTIST_WEIGHT: i32 = 2;
/// Bonus for a candidate by an artist of the playlist's most-played tracks. Stronger than
/// [`PLAYLIST_ARTIST_WEIGHT`] (it replaces it, it does not add to it): the playlist's favourites
/// steer the mix more than its other artists.
const TOP_ARTIST_WEIGHT: i32 = 4;
/// Share of the playlist (a quarter, rounded up, played tracks only) that counts as its most
/// played tracks: `ceil(len / TOP_QUARTILE_DIVISOR)`.
const TOP_QUARTILE_DIVISOR: usize = 4;
/// Of the seeds after the current track, this share (percent, rounded up) comes from the most
/// played tracks; the rest keeps sampling the whole playlist by section.
const HOT_SEED_PERCENT: usize = 60;
const HEAD_WEIGHT: i32 = 3;
const TAIL_WEIGHT: i32 = 1;
const CLUSTERED_ARTIST_PENALTY: i32 = 5;
const MIXED_ARTIST_PENALTY: i32 = 2;
const MIN_SCORE: i32 = 3;
/// Two suggestions sharing an artist must be at least this far apart in play order.
pub(crate) const ARTIST_SPACING: usize = 10;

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

/// The playlist's most-played tracks: a quarter of the playlist (rounded up) taken from the
/// tracks the user has actually played (`plays` maps `provider:id` to the play count, any
/// context), most played first, ties in playlist order. Each distinct track appears once.
/// Empty when nothing in the playlist was ever played.
fn top_played<'a>(context: &[&'a Track], plays: &HashMap<String, u32>) -> Vec<&'a Track> {
    let mut seen = HashSet::new();
    let mut played: Vec<(u32, usize, &'a Track)> = context
        .iter()
        .enumerate()
        .filter_map(|(i, track)| {
            let key = track_key(track);
            let count = plays.get(&key).copied().filter(|&c| c > 0)?;
            seen.insert(key).then_some((count, i, *track))
        })
        .collect();
    played.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let distinct: HashSet<String> = context.iter().map(|t| track_key(t)).collect();
    played.truncate(distinct.len().div_ceil(TOP_QUARTILE_DIVISOR).max(1));
    played.into_iter().map(|(_, _, track)| track).collect()
}

/// Anchor the batch on the current track. Without play data: one nearby track, then one
/// rotating sample per equal section of the original playlist order. With play data
/// (`plays`, see [`top_played`]): about [`HOT_SEED_PERCENT`] % of the other seeds come from the
/// playlist's most-played tracks, rotating across rounds so the same few do not repeat forever,
/// and the rest are section samples so the whole playlist still contributes. Each distinct
/// track can seed a radio once.
pub(crate) fn pick_seeds<'a>(
    context: &[&'a Track],
    current: usize,
    round: usize,
    n: usize,
    plays: &HashMap<String, u32>,
) -> Vec<&'a Track> {
    let len = context.len();
    let n = n.min(len);
    if n == 0 {
        return Vec::new();
    }
    let current = current.min(len - 1);
    let mut seeds = Vec::with_capacity(n);
    let mut keys = HashSet::new();
    let mut take = |index, seeds: &mut Vec<&'a Track>| {
        let track = context[index];
        keys.insert(track_key(track)).then(|| seeds.push(track))
    };
    take(current, &mut seeds);
    let hot = top_played(context, plays);
    if hot.is_empty() {
        if n >= 3 {
            // Alternate sides and rotate between nearby offsets 1 and 2.
            let distance = 1 + round / 2 % 2;
            let left = current.checked_sub(distance);
            let right = Some(current + distance).filter(|&i| i < len);
            let nearby = if round.is_multiple_of(2) {
                [right, left]
            } else {
                [left, right]
            };
            nearby
                .into_iter()
                .flatten()
                .find_map(|i| take(i, &mut seeds));
        }
    } else {
        let wanted = ((n - 1) * HOT_SEED_PERCENT).div_ceil(100);
        let mut chosen = 0;
        let mut tried = 0;
        // The window of hot tracks moves by `wanted` each round; a hot track that is the
        // current one (or already taken) is skipped, so fewer than `wanted` may land.
        while chosen < wanted && tried < hot.len() {
            let track = hot[(round * wanted + tried) % hot.len()];
            tried += 1;
            let index = context
                .iter()
                .position(|t| track_key(t) == track_key(track))
                .unwrap_or(current);
            if take(index, &mut seeds).is_some() {
                chosen += 1;
            }
        }
    }
    let sections = n - seeds.len();
    for section in 0..sections {
        let start = len * section / sections;
        let end = len * (section + 1) / sections;
        let width = end - start;
        let offset = start + (width / 2 + round % width) % width;
        (offset..end)
            .chain(start..offset)
            .find_map(|i| take(i, &mut seeds));
    }
    // Fill gaps when duplicates made a section unable to contribute.
    for i in 0..len {
        if seeds.len() == n {
            break;
        }
        take(i, &mut seeds);
    }
    seeds
}

/// Both forms allow matching an artist when only some tracks carry the provider ID.
pub(crate) fn artist_keys(track: &Track) -> impl Iterator<Item = String> + '_ {
    track.artists.iter().flat_map(|artist| {
        [
            artist
                .id
                .as_deref()
                .and_then(|id| hidden_artist_key(Some(id), "")),
            hidden_artist_key(None, &artist.name),
        ]
        .into_iter()
        .flatten()
    })
}

/// Mean pairwise Jaccard overlap among the artist sets in the radio heads of the radios that
/// answered. Empty sets are ignored since a missing radio result is not evidence of an
/// eclectic playlist. With fewer than two answering radios out of several asked there is no
/// pair to compare, so the playlist counts as mixed instead of as a clean match.
fn outside_artist_penalty(radios: &[Vec<Track>], asked: usize) -> i32 {
    let heads: Vec<HashSet<String>> = radios
        .iter()
        .map(|radio| {
            radio
                .iter()
                .take(RADIO_HEAD)
                .flat_map(artist_keys)
                .collect()
        })
        .filter(|artists: &HashSet<_>| !artists.is_empty())
        .collect();
    if heads.len() < 2 {
        return if asked >= 2 { MIXED_ARTIST_PENALTY } else { 0 };
    }
    let mut sum = 0.0;
    let mut pairs = 0;
    for (i, head) in heads.iter().enumerate() {
        for other in &heads[..i] {
            let shared = head.intersection(other).count();
            sum += shared as f64 / (head.len() + other.len() - shared) as f64;
            pairs += 1;
        }
    }
    let overlap = sum / f64::from(pairs.max(1));
    if overlap >= 0.4 {
        CLUSTERED_ARTIST_PENALTY
    } else if overlap >= 0.2 {
        MIXED_ARTIST_PENALTY
    } else {
        0
    }
}

/// Title and first artist, normalized: letters and digits only, lowercase, with the version
/// tags of the clip ("(Official Video)", "[Lyrics]" ...) dropped. The clip and the audio version
/// of one song share this key although their video ids differ. Other bracketed parts (remix,
/// live, part, cover credits) are kept, so those versions stay distinct songs.
pub(crate) fn title_key(track: &Track) -> Option<String> {
    let artist = normalize_key(&track.artists.first()?.name);
    let title = normalize_key(&strip_version_tags(&track.title));
    (!title.is_empty() && !artist.is_empty()).then(|| format!("{title}\u{1f}{artist}"))
}

/// Lowercases first (so "İ" becomes "i" plus a combining dot), then keeps letters and digits
/// only; combining marks are dropped as well.
fn normalize_key(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() && !('\u{300}'..='\u{36f}').contains(c))
        .collect()
}

/// Words that make a bracketed part a clip or audio label rather than a different version.
const VERSION_TAG_WORDS: &[&str] = &[
    "official",
    "resmi",
    "music",
    "video",
    "klip",
    "clip",
    "audio",
    "lyric",
    "lyrics",
    "sözleri",
    "visualizer",
    "visualiser",
    "hd",
    "hq",
    "4k",
];

/// Drops "(...)" and "[...]" parts whose words are all clip labels. A bracket without a
/// closing partner is kept as written, so the rest of the title survives.
fn strip_version_tags(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let closer = match chars[i] {
            '(' => Some(')'),
            '[' => Some(']'),
            _ => None,
        };
        if let Some(closer) = closer
            && let Some(end) = chars[i + 1..].iter().position(|&c| c == closer)
        {
            let inner: String = chars[i + 1..i + 1 + end].iter().collect();
            if is_version_tag(&inner) {
                i += end + 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn is_version_tag(inner: &str) -> bool {
    // Combining marks go first: "RESMİ" lowercases to "resmi" plus a dot that would split words.
    let lowered: String = inner
        .to_lowercase()
        .chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .collect();
    let mut words = lowered
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .peekable();
    words.peek().is_some() && words.all(|w| VERSION_TAG_WORDS.contains(&w))
}

/// Rank and filter a full batch without IO or changes to the caller's exclusion sets.
/// `asked` is how many radios were asked (answers that failed included). `plays` are the
/// user's play counts per `provider:id` (see [`top_played`]); candidates by the artists of the
/// playlist's most-played tracks get [`TOP_ARTIST_WEIGHT`]. No other taste data is used.
pub(crate) fn select_recommendations(
    playlist: &[&Track],
    radios: &[Vec<Track>],
    asked: usize,
    excluded: &[&HashSet<String>],
    hidden: &HashSet<String>,
    limit: usize,
    plays: &HashMap<String, u32>,
) -> Vec<Track> {
    let top_artists: HashSet<String> = top_played(playlist, plays)
        .into_iter()
        .flat_map(artist_keys)
        .collect();
    let playlist_artists: HashSet<String> = playlist.iter().flat_map(|t| artist_keys(t)).collect();
    let playlist_titles: HashSet<String> = playlist.iter().filter_map(|t| title_key(t)).collect();
    let outside_penalty = outside_artist_penalty(radios, asked);
    let mut by_key = HashMap::new();
    for radio in radios {
        let mut radio_keys = HashSet::new();
        for (position, track) in radio.iter().take(RADIO_LIMIT).enumerate() {
            let key = track_key(track);
            if excluded.iter().any(|set| set.contains(&key))
                || title_key(track).is_some_and(|t| playlist_titles.contains(&t))
                || artist_hidden(track, hidden)
                || !radio_keys.insert(key.clone())
            {
                continue;
            }
            let candidate = by_key.entry(key).or_insert((track, position, 0));
            candidate.2 += 1;
            if position < candidate.1 {
                candidate.0 = track;
                candidate.1 = position;
            }
        }
    }
    let mut ranked = Vec::new();
    for (key, (track, position, count)) in by_key {
        let artists: HashSet<String> = artist_keys(track).collect();
        let artist_weight = if !artists.is_disjoint(&top_artists) {
            TOP_ARTIST_WEIGHT
        } else if !artists.is_disjoint(&playlist_artists) {
            PLAYLIST_ARTIST_WEIGHT
        } else {
            -outside_penalty
        };
        let position_weight = if position < RADIO_HEAD {
            HEAD_WEIGHT
        } else {
            TAIL_WEIGHT
        };
        let score = (count - 1) * CONSENSUS_WEIGHT + artist_weight + position_weight;
        if score >= MIN_SCORE && !artists.is_empty() {
            ranked.push((score, position, key, track, artists));
        }
    }
    ranked.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut selected_artists = HashSet::new();
    ranked
        .into_iter()
        .filter_map(|(_, _, _, track, artists)| {
            if artists.is_disjoint(&selected_artists) {
                selected_artists.extend(artists);
                Some(track.clone())
            } else {
                None
            }
        })
        .take(limit)
        .collect()
}

/// The `hidden` set for [`artist_hidden`]: every hidden artist under its stored key and under
/// its name key, so a track that carries no channel id (or another one) is still caught.
pub fn hidden_artist_set(rows: &[flowy_store::HiddenArtist]) -> HashSet<String> {
    let mut set = HashSet::new();
    for h in rows {
        set.insert(h.key.clone());
        let name = flowy_store::artist_match_name(&h.name);
        if !name.is_empty() {
            set.insert(format!("name:{name}"));
        }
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
                || hidden.contains(&format!("name:{}", flowy_store::artist_match_name(&a.name)))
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
    fn seeds_anchor_locally_and_rotate_across_the_playlist() {
        let tracks: Vec<_> = (0..20).map(|i| t(&i.to_string())).collect();
        let context: Vec<_> = tracks.iter().collect();
        let ids = |round| {
            pick_seeds(&context, 8, round, 4, &HashMap::new())
                .into_iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(0), ["8", "9", "5", "15"]);
        assert_eq!(ids(1), ["8", "7", "6", "16"]);
        assert_eq!((0..10).flat_map(ids).collect::<HashSet<_>>().len(), 20);
        assert!(pick_seeds(&[], 0, 0, 4, &HashMap::new()).is_empty());
        assert_eq!(
            pick_seeds(&[&tracks[0]; 4], 0, 0, 4, &HashMap::new()),
            [&tracks[0]]
        );
    }

    #[test]
    fn blocked_artists_never_enter_the_smart_recommendation_pool() {
        let store = flowy_store::Store::open_in_memory().unwrap();
        store.hide_artist(Some("UC1"), "Blocked Artist").unwrap();
        let hidden = hidden_artist_set(&store.hidden_artists().unwrap());
        let radios = [vec![
            tk("by-id", Some("UC1"), "Renamed Artist"),
            tk("by-name", None, "blocked artist"),
            tk("by-name-with-other-id", Some("UC2"), "Blocked Artist"),
            tk("allowed", None, "Allowed Artist"),
        ]];
        for candidate in &radios[0] {
            let radio = [vec![candidate.clone()]];
            assert_eq!(
                select_recommendations(&[], &radio, 1, &[], &HashSet::new(), 10, &HashMap::new())
                    .as_slice(),
                std::slice::from_ref(candidate)
            );
        }
        assert_eq!(
            select_recommendations(&[], &radios, 1, &[], &hidden, 10, &HashMap::new()),
            [radios[0][3].clone()]
        );
    }

    #[test]
    fn clustered_radios_reject_an_unrelated_head_item() {
        let playlist = [t("a"), tk("b", None, "B"), tk("c", None, "C")];
        let radios = [
            vec![
                tk("outlier", None, "X"),
                t("a1"),
                tk("b1", None, "B"),
                tk("c1", None, "C"),
            ],
            vec![t("a2"), tk("b2", None, "B"), tk("c2", None, "C")],
            vec![t("a3"), tk("b3", None, "B"), tk("c3", None, "C")],
        ];
        let refs: Vec<_> = playlist.iter().collect();
        let chosen = select_recommendations(
            &refs,
            &radios,
            radios.len(),
            &[],
            &HashSet::new(),
            10,
            &HashMap::new(),
        );
        let ids: Vec<_> = chosen.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["a2", "b2", "c2"]);
    }

    #[test]
    fn consensus_counts_each_radio_once_and_beats_a_head_item() {
        let head = t("head");
        let filler = vec![head.clone(); RADIO_HEAD];
        let mut first = filler.clone();
        first.extend([t("shared"), t("shared")]);
        let mut second = filler;
        second.fill(t("filler"));
        second.push(t("shared"));
        let excluded = set(&["filler"]);
        let playlist = [t("playlist")];
        let refs: Vec<_> = playlist.iter().collect();
        let pick = |radios: &[Vec<Track>]| {
            select_recommendations(
                &refs,
                radios,
                radios.len(),
                &[&excluded],
                &HashSet::new(),
                10,
                &HashMap::new(),
            )
            .into_iter()
            .map(|t| t.id)
            .collect::<Vec<_>>()
        };
        assert_eq!(pick(&[first.clone()]), ["head"]);
        assert_eq!(pick(&[first, second]), ["shared"]);
    }

    #[test]
    fn diversity_uses_all_credited_artists_and_normalizes_names() {
        let mut duet = tk("duet", Some("UC-A"), "A");
        duet.artists.extend(tk("b", None, "B").artists);
        let radios = [vec![
            duet,
            tk("same-id", Some("UC-A"), "Alias"),
            tk("same-name", None, " b "),
            tk("other", None, "C"),
        ]];
        let playlist = [t("a"), tk("b", None, "B"), tk("c", None, "C")];
        let refs: Vec<_> = playlist.iter().collect();
        let chosen = select_recommendations(
            &refs,
            &radios,
            radios.len(),
            &[],
            &HashSet::new(),
            10,
            &HashMap::new(),
        );
        let ids: Vec<_> = chosen.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["duet", "other"]);
    }

    #[test]
    fn eclectic_radios_keep_novel_head_items_and_drop_items_beyond_25() {
        let playlist = [t("a"), tk("b", None, "B"), tk("c", None, "C")];
        let refs: Vec<_> = playlist.iter().collect();
        let mut first = vec![tk("x", None, "X"); RADIO_LIMIT - 1];
        first.push(t("last-allowed"));
        first.push(tk("past-limit", None, "B"));
        let radios = [first, vec![tk("y", None, "Y")], vec![tk("z", None, "Z")]];
        let chosen = select_recommendations(
            &refs,
            &radios,
            radios.len(),
            &[],
            &HashSet::new(),
            10,
            &HashMap::new(),
        );
        let ids: Vec<_> = chosen.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["x", "y", "z", "last-allowed"]);
    }

    #[test]
    fn rejected_tracks_stay_out_even_with_consensus_in_later_batches() {
        let playlist = [t("a"), tk("b", None, "B")];
        let refs: Vec<_> = playlist.iter().collect();
        let blocked = set(&["rejected"]);
        let excluded = set(&["a", "recent", "seen"]);
        let hidden = HashSet::from([hidden_artist_key(None, "Hidden").unwrap()]);
        let radio = vec![
            t("rejected"),
            t("a"),
            t("recent"),
            t("seen"),
            tk("hidden", None, "Hidden"),
            tk("good", None, "B"),
        ];
        for radios in [vec![radio.clone()], vec![radio.clone(), radio]] {
            let chosen = select_recommendations(
                &refs,
                &radios,
                radios.len(),
                &[&blocked, &excluded],
                &hidden,
                10,
                &HashMap::new(),
            );
            let ids: Vec<_> = chosen.iter().map(|t| t.id.as_str()).collect();
            assert_eq!(ids, ["good"]);
        }
    }

    #[test]
    fn hidden_topic_artists_match_in_both_directions() {
        for (stored, candidate) in [(" X - Topic ", "X"), ("X", "X - Topic")] {
            let hidden = hidden_artist_set(&[flowy_store::HiddenArtist {
                key: hidden_artist_key(Some("UC1"), stored).unwrap(),
                id: Some("UC1".into()),
                name: stored.into(),
                hidden_at: 0,
            }]);
            let track = tk("blocked", Some("UC2"), candidate);
            assert!(artist_hidden(&track, &hidden));
            assert!(!artist_hidden(
                &tk("other", None, "X - Topic Canlı"),
                &hidden
            ));
            assert!(
                filter_recommendations(vec![vec![track]], &[], &hidden, &mut HashSet::new())
                    .is_empty()
            );
        }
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
    fn a_partial_radio_failure_keeps_the_outside_artist_penalty() {
        let playlist = [t("a"), tk("b", None, "B")];
        let refs: Vec<_> = playlist.iter().collect();
        let radios = [vec![tk("x", None, "X"), tk("y", None, "B")]];
        // One radio answered out of four asked: no pair to compare, so the outside track is
        // judged as mixed (score 1 < 3) instead of free of charge.
        let chosen =
            select_recommendations(&refs, &radios, 4, &[], &HashSet::new(), 10, &HashMap::new());
        let ids: Vec<_> = chosen.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["y"]);
        // A single-seed playlist has nothing to compare with either: no penalty there.
        let chosen =
            select_recommendations(&refs, &radios, 1, &[], &HashSet::new(), 10, &HashMap::new());
        let ids: Vec<_> = chosen.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["y", "x"]);
    }

    #[test]
    fn another_video_of_a_playlist_song_is_not_recommended() {
        let mut listed = tk("listed", None, "B");
        listed.title = "Song".into();
        let playlist = [t("a"), listed];
        let refs: Vec<_> = playlist.iter().collect();
        let mut clip = tk("clip", None, "B");
        clip.title = "Song (Official Video)".into();
        let radios = [vec![clip, tk("other", None, "C")]];
        let chosen =
            select_recommendations(&refs, &radios, 1, &[], &HashSet::new(), 10, &HashMap::new());
        let ids: Vec<_> = chosen.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["other"]);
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

    fn titled(title: &str, artist: &str) -> Track {
        Track {
            title: title.into(),
            artists: vec![ArtistRef {
                id: None,
                name: artist.into(),
            }],
            ..t("x")
        }
    }

    #[test]
    fn clip_labels_do_not_change_the_song_key() {
        let plain = title_key(&titled("Song", "Band"));
        assert_eq!(title_key(&titled("Song (Official Video)", "Band")), plain);
        assert_eq!(title_key(&titled("Song [Lyrics]", "Band")), plain);
        assert_eq!(title_key(&titled("Song (Resmi Klip)", "Band")), plain);
        assert_eq!(title_key(&titled("Song (RESMİ KLİP)", "Band")), plain);
        assert_eq!(title_key(&titled("Song (RESMİ VİDEO)", "Band")), plain);
        assert_eq!(title_key(&titled("song (Official Audio)", "BAND")), plain);
    }

    #[test]
    fn remixes_live_parts_and_covers_stay_distinct_songs() {
        let plain = title_key(&titled("Song", "Band"));
        for title in [
            "Song (Tiësto Remix)",
            "Song [Acoustic]",
            "Song (Live)",
            "Song (Cover by Someone)",
        ] {
            assert_ne!(title_key(&titled(title, "Band")), plain, "{title}");
        }
        assert_ne!(
            title_key(&titled("Suite (Part 1)", "Band")),
            title_key(&titled("Suite (Part 2)", "Band"))
        );
        assert_ne!(
            title_key(&titled("(Intro) Theme", "Band")),
            title_key(&titled("(Outro) Theme", "Band"))
        );
    }

    #[test]
    fn an_unclosed_bracket_keeps_the_rest_of_the_title() {
        assert_eq!(
            title_key(&titled("Song (Live", "Band")),
            title_key(&titled("song live", "Band"))
        );
    }

    #[test]
    fn turkish_dotted_capital_i_matches_its_plain_spelling() {
        assert_eq!(
            title_key(&titled("İstanbul", "Band")),
            title_key(&titled("istanbul", "Band"))
        );
    }

    #[test]
    fn an_artist_without_letters_has_no_key() {
        assert_eq!(title_key(&titled("Song", "!!!")), None);
        assert_eq!(title_key(&titled("(Official Video)", "Band")), None);
    }

    fn counts(list: &[(&str, u32)]) -> HashMap<String, u32> {
        list.iter().map(|(id, n)| (format!("p:{id}"), *n)).collect()
    }

    fn seed_ids(
        context: &[&Track],
        current: usize,
        round: usize,
        plays: &HashMap<String, u32>,
    ) -> Vec<String> {
        pick_seeds(context, current, round, 4, plays)
            .into_iter()
            .map(|t| t.id.clone())
            .collect()
    }

    #[test]
    fn seeds_favour_most_played_tracks_but_still_cover_the_playlist() {
        let tracks: Vec<_> = (0..20).map(|i| t(&i.to_string())).collect();
        let context: Vec<_> = tracks.iter().collect();
        // Quartile = 5 tracks: 2, 4, 6, 10, 12 (counts 9..5); 17 is played once but outside it.
        let plays = counts(&[
            ("2", 9),
            ("4", 8),
            ("6", 7),
            ("10", 6),
            ("12", 5),
            ("17", 1),
        ]);
        let hot: HashSet<&str> = ["2", "4", "6", "10", "12"].into();
        let mut hot_seen = HashSet::new();
        let mut all = HashSet::new();
        for round in 0..10 {
            let ids = seed_ids(&context, 8, round, &plays);
            assert_eq!(ids[0], "8", "the current track stays the first seed");
            assert_eq!(ids.len(), 4);
            let hot_count = ids[1..]
                .iter()
                .filter(|id| hot.contains(id.as_str()))
                .count();
            assert!(hot_count >= 2, "round {round}: {ids:?}");
            hot_seen.extend(ids.iter().filter(|id| hot.contains(id.as_str())).cloned());
            all.extend(ids);
        }
        assert_eq!(hot_seen.len(), 5, "the hot seeds rotate, not the same few");
        assert!(
            all.len() > 8,
            "section samples keep covering the playlist: {all:?}"
        );
    }

    #[test]
    fn no_play_data_keeps_the_old_seeds() {
        let tracks: Vec<_> = (0..20).map(|i| t(&i.to_string())).collect();
        let context: Vec<_> = tracks.iter().collect();
        let none = HashMap::new();
        assert_eq!(seed_ids(&context, 8, 0, &none), ["8", "9", "5", "15"]);
        assert_eq!(seed_ids(&context, 8, 1, &none), ["8", "7", "6", "16"]);
        // Plays of tracks outside this playlist change nothing.
        let elsewhere = counts(&[("x1", 50), ("x2", 40)]);
        for round in 0..6 {
            assert_eq!(
                seed_ids(&context, 8, round, &elsewhere),
                seed_ids(&context, 8, round, &none)
            );
        }
    }

    #[test]
    fn candidates_by_top_played_artists_rank_first() {
        let playlist: Vec<_> = (0..8)
            .map(|i| tk(&format!("p{i}"), None, &format!("Artist{i}")))
            .collect();
        let refs: Vec<_> = playlist.iter().collect();
        let radios = [vec![
            tk("y", None, "Artist5"),
            tk("x", None, "Artist0"),
            tk("z", None, "Stranger"),
        ]];
        let ids = |plays: &HashMap<String, u32>| {
            select_recommendations(&refs, &radios, 1, &[], &HashSet::new(), 10, plays)
                .iter()
                .map(|t| t.id.clone())
                .collect::<Vec<_>>()
        };
        // Without play data the head order stands; with it the favourite's artist leads.
        assert_eq!(ids(&HashMap::new()), ["y", "x", "z"]);
        assert_eq!(ids(&counts(&[("p0", 7), ("p1", 2)])), ["x", "y", "z"]);
        // The outside-artist penalty is still there.
        let clustered = [
            vec![tk("a", None, "Artist0"), tk("o", None, "Out")],
            vec![tk("a2", None, "Artist0"), tk("o2", None, "Out")],
        ];
        let chosen = select_recommendations(
            &refs,
            &clustered,
            2,
            &[],
            &HashSet::new(),
            10,
            &counts(&[("p0", 3)]),
        );
        assert!(chosen.iter().all(|t| t.id != "o" && t.id != "o2"));
    }

    #[test]
    fn global_taste_does_not_change_smart_shuffle() {
        let store = flowy_store::Store::open_in_memory().unwrap();
        for n in 0..40 {
            let mut fav = tk(&format!("f{n}"), Some("UCfav"), "Unrelated Favourite");
            fav.provider = "p".into();
            store.record_play(&fav, 1_000 + n).unwrap();
        }
        let global = store.play_counts().unwrap();
        assert_eq!(global.len(), 40);
        let playlist: Vec<_> = (0..8).map(|i| tk(&format!("p{i}"), None, "B")).collect();
        let refs: Vec<_> = playlist.iter().collect();
        let radios = [vec![
            tk("y", None, "B"),
            tk("fav", Some("UCfav"), "Unrelated Favourite"),
        ]];
        let run = |plays: &HashMap<String, u32>| {
            let seeds = seed_ids(&refs, 3, 0, plays);
            let picked = select_recommendations(&refs, &radios, 1, &[], &HashSet::new(), 10, plays);
            (seeds, picked)
        };
        assert_eq!(run(&global), run(&HashMap::new()));
    }
}
