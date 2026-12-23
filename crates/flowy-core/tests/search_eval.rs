//! Evaluation of personal search on invented cases (`data/search_eval.txt`): how often the meant
//! result is first / among the first three, before (the 0.5.3 rule, kept below for comparison
//! only) and now. Half of the cases were used while choosing the weights, the other half only
//! to check them. `cargo test -p flowy-core --test search_eval -- --nocapture` prints the table.

use std::sync::Arc;

use flowy_core::{Join, personalize_with_store};
use flowy_plugin_api::{
    AlbumSummary, ArtistRef, ArtistSummary, PlaylistSummary, SearchResults, Track,
};
use flowy_store::{SongText, Store, TopKind, normalize_name};
use flowy_ytmusic::mapping::merge_ranked;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

#[derive(Debug, Clone)]
enum Own {
    Like,
    List,
    Down,
    Play { times: i64, days: i64 },
}

#[derive(Debug, Clone, PartialEq)]
enum Want {
    Song(String, String),
    Artist(String),
    Album(String, String),
}

#[derive(Debug, Default)]
struct Case {
    category: String,
    query: String,
    own: Vec<(Own, Track)>,
    songs: Vec<Track>,
    videos: Vec<Track>,
    artists: Vec<ArtistSummary>,
    albums: Vec<AlbumSummary>,
    lists: Vec<PlaylistSummary>,
    want: Option<Want>,
}

fn artist_ref(name: &str) -> ArtistRef {
    ArtistRef {
        id: Some(format!("UC-{}", normalize_name(name))),
        name: name.into(),
    }
}

fn track(kind: &str, title: &str, artist: &str) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: format!("{kind}/{title}/{artist}"),
        title: title.into(),
        artists: vec![artist_ref(artist)],
        album: None,
        duration_ms: None,
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

fn parse(text: &str) -> Vec<Case> {
    let mut out: Vec<Case> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, rest) = line.split_once(':').expect(line);
        let rest = rest.trim();
        if let Some(category) = key.strip_prefix("case ") {
            out.push(Case {
                category: category.into(),
                query: rest.into(),
                ..Default::default()
            });
            continue;
        }
        let case = out.last_mut().expect("case first");
        let parts: Vec<&str> = rest.split('|').map(str::trim).collect();
        match key {
            "own" => {
                let words: Vec<&str> = parts[0].split(' ').collect();
                let own = match words[0] {
                    "like" => Own::Like,
                    "list" => Own::List,
                    "down" => Own::Down,
                    "play" => Own::Play {
                        times: words[1].parse().unwrap(),
                        days: words[2].trim_end_matches('d').parse().unwrap(),
                    },
                    w => panic!("{w}"),
                };
                let kind = if parts.get(3) == Some(&"other") {
                    "own"
                } else {
                    "song"
                };
                case.own.push((own, track(kind, parts[1], parts[2])));
                // Unless stated otherwise the first song the user has is the one they mean.
                case.want
                    .get_or_insert_with(|| Want::Song(parts[1].into(), parts[2].into()));
            }
            "song" => case.songs.push(track("song", parts[0], parts[1])),
            "video" => case.videos.push(track("video", parts[0], parts[1])),
            "artist" => case.artists.push(ArtistSummary {
                provider: "ytmusic".into(),
                id: artist_ref(parts[0]).id.unwrap(),
                name: parts[0].into(),
                thumbnails: vec![],
            }),
            "album" => case.albums.push(AlbumSummary {
                provider: "ytmusic".into(),
                id: format!("AL-{}-{}", parts[0], parts[1]),
                title: parts[0].into(),
                artists: vec![artist_ref(parts[1])],
                year: None,
                thumbnails: vec![],
                kind: None,
            }),
            "list" => case.lists.push(PlaylistSummary {
                provider: "ytmusic".into(),
                id: format!("PL-{}", parts[0]),
                title: parts[0].into(),
                owner: None,
                thumbnails: vec![],
                track_count: None,
            }),
            "want" => {
                let (kind, name) = parts[0].split_once(' ').unwrap();
                case.want = Some(match kind {
                    "song" => Want::Song(name.into(), parts[1].into()),
                    "artist" => Want::Artist(name.into()),
                    "album" => Want::Album(name.into(), parts[1].into()),
                    k => panic!("{k}"),
                });
            }
            k => panic!("{k}"),
        }
    }
    out
}

fn store_of(case: &Case) -> Store {
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(|| NOW));
    let list = s.create_playlist("Liste", None).unwrap();
    for (own, t) in &case.own {
        match own {
            Own::Like => s.like(t).unwrap(),
            Own::List => s.add_to_playlist(list, std::slice::from_ref(t)).unwrap(),
            Own::Down => {
                s.download_enqueue(t).unwrap();
                s.download_claim_next().unwrap();
                s.audio_cache_register("stem", &t.provider, &t.id, "m4a", 1, None)
                    .unwrap();
                s.download_finish(&t.provider, &t.id, "stem", 1).unwrap();
            }
            Own::Play { times, days } => {
                for i in 0..*times {
                    s.record_play(t, NOW - days * DAY - i * 60).unwrap();
                }
            }
        }
    }
    s
}

fn provider_results(case: &Case) -> SearchResults {
    SearchResults {
        tracks: merge_ranked(&case.query, case.songs.clone(), case.videos.clone()),
        albums: case.albums.clone(),
        artists: case.artists.clone(),
        playlists: case.lists.clone(),
    }
}

/// Position (0-based) of the meant result; `None`: absent from the first three.
fn place(case: &Case, r: &SearchResults, top: TopKind) -> Option<usize> {
    let section = |found: Option<usize>, kind: TopKind| match found {
        Some(0) if top == kind => Some(0),
        Some(i) if i < 3 => Some(i.max(1)),
        _ => None,
    };
    match case.want.as_ref().expect("want") {
        Want::Song(title, artist) => {
            let want = SongText::of(&track("", title, artist));
            section(
                r.tracks
                    .iter()
                    .position(|t| SongText::of(t).same_song(&want)),
                TopKind::Song,
            )
        }
        Want::Artist(name) => section(
            r.artists.iter().position(|a| a.name == *name),
            TopKind::Artist,
        ),
        Want::Album(title, artist) => section(
            r.albums
                .iter()
                .position(|a| a.title == *title && a.artists[0].name == *artist),
            TopKind::Album,
        ),
    }
}

/// The rule of 0.5.3, for the comparison only: plays and likes of this device, at most four
/// places up, a first result whose title equals the query never moves, the top result is
/// always the first song.
mod before {
    use super::*;
    use std::collections::HashMap;

    pub fn rank(case: &Case, r: &mut SearchResults) -> TopKind {
        let mut weights: HashMap<String, f64> = HashMap::new();
        for (own, t) in &case.own {
            let w = match own {
                Own::Like => 3.0,
                Own::Play { times, days } => *times as f64 * 0.5f64.powf(*days as f64 / 30.0),
                Own::List | Own::Down => continue,
            };
            *weights
                .entry(normalize_name(&t.artists[0].name))
                .or_default() += w;
        }
        let scale = weights.values().copied().fold(5.0, f64::max);
        let affinity = |artists: &[ArtistRef]| {
            artists
                .iter()
                .filter_map(|a| weights.get(&normalize_name(&a.name)))
                .fold(0.0f64, |m, w| m.max(w / scale))
        };
        let q = normalize_name(&case.query);
        fn sort<T: Clone>(items: &mut Vec<T>, pin: bool, affinity: impl Fn(&T) -> f64) {
            let mut keyed: Vec<(f64, T)> = items
                .drain(..)
                .enumerate()
                .map(|(i, t)| {
                    let score = if pin && i == 0 {
                        f64::INFINITY
                    } else {
                        -(i as f64) + 5.0 * affinity(&t)
                    };
                    (score, t)
                })
                .collect();
            keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
            items.extend(keyed.into_iter().map(|k| k.1));
        }
        let pin = r
            .tracks
            .first()
            .is_some_and(|t| normalize_name(&t.title) == q);
        sort(&mut r.tracks, pin, |t| affinity(&t.artists));
        let pin = r
            .albums
            .first()
            .is_some_and(|a| normalize_name(&a.title) == q);
        sort(&mut r.albums, pin, |a| affinity(&a.artists));
        let pin = r
            .artists
            .first()
            .is_some_and(|a| normalize_name(&a.name) == q);
        sort(&mut r.artists, pin, |a| affinity(&[artist_ref(&a.name)]));
        if r.tracks.is_empty() {
            TopKind::None
        } else {
            TopKind::Song
        }
    }
}

#[derive(Default, Clone, Copy, Debug)]
struct Score {
    cases: usize,
    first: usize,
    three: usize,
}

impl Score {
    fn add(&mut self, place: Option<usize>) {
        self.cases += 1;
        self.first += usize::from(place == Some(0));
        self.three += usize::from(place.is_some());
    }
}

#[test]
fn the_meant_result_comes_first() {
    let cases = parse(include_str!("data/search_eval.txt"));
    assert!(cases.len() >= 60, "{} cases", cases.len());
    let mut before_scores = [Score::default(); 2];
    let mut now_scores = [Score::default(); 2];
    let mut misses = Vec::new();
    for (i, case) in cases.iter().enumerate() {
        let half = i % 2;
        let mut r = provider_results(case);
        let top = before::rank(case, &mut r);
        let old = place(case, &r, top);
        before_scores[half].add(old);

        let store = store_of(case);
        let mut r = provider_results(case);
        let top = personalize_with_store(&store, &mut r, &case.query, NOW * 1000, Join::Library);
        let new = place(case, &r, top);
        now_scores[half].add(new);
        println!(
            "{:<8} {:<16} {:<28} before {:<8} now {:?}",
            ["tuning", "held-out"][half],
            case.category,
            case.query,
            format!("{old:?}"),
            new
        );
        if new != Some(0) {
            let head: Vec<String> = r
                .tracks
                .iter()
                .take(3)
                .map(|t| format!("{} ~ {}", t.title, t.artist_line()))
                .collect();
            misses.push(format!(
                "{} / {}: want {:?}, top {top:?}, songs {head:?}",
                case.category, case.query, case.want
            ));
        }
    }
    println!(
        "\n{:<10}{:<8}{:>6}{:>8}{:>8}",
        "set", "rule", "cases", "top-1", "top-3"
    );
    for (half, name) in ["tuning", "held-out"].iter().enumerate() {
        for (rule, s) in [("before", before_scores[half]), ("now", now_scores[half])] {
            println!(
                "{name:<10}{rule:<8}{:>6}{:>8}{:>8}",
                s.cases, s.first, s.three
            );
        }
    }
    println!("\nmisses (top-1):");
    for m in &misses {
        println!("  {m}");
    }
    // A change that makes search worse fails here; the accepted misses are listed above.
    for s in now_scores {
        assert!(s.first * 100 >= s.cases * 90, "top-1 {s:?}: {misses:#?}");
        assert!(s.three * 100 >= s.cases * 95, "top-3 {s:?}: {misses:#?}");
    }
}

/// Library of `n` songs for the timing below.
fn big_library(n: usize) -> Store {
    const SYLLABLES: [&str; 24] = [
        "ka", "le", "mi", "so", "ru", "ta", "be", "yi", "do", "gü", "şe", "çı", "ra", "ne", "vu",
        "pö", "ha", "si", "zo", "te", "la", "ği", "ye", "mo",
    ];
    let word = |mut x: usize| {
        let mut w = String::new();
        for _ in 0..3 {
            w.push_str(SYLLABLES[x % 24]);
            x /= 24;
        }
        w
    };
    let song = |i: usize| {
        let h = i.wrapping_mul(2_654_435_761) % 1_000_003;
        let mut t = track(
            "song",
            &format!("{} {}", word(h), word(h / 7 + i)),
            &format!("{} {}", word(i % 3_000), word(i % 3_000 / 5)),
        );
        t.id = format!("{i:011}");
        t.duration_ms = Some(180_000 + (h as u64 % 90_000));
        t.thumbnails = vec![
            flowy_plugin_api::Thumbnail {
                url: format!("https://example.invalid/{i}/cover=w544-h544-l90-rj"),
                width: 544,
                height: 544,
            };
            3
        ];
        t
    };
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(|| NOW));
    let tracks: Vec<Track> = (0..n).map(song).collect();
    for (i, chunk) in tracks.chunks(1_000).enumerate() {
        let id = s.create_playlist(&format!("L{i}"), None).unwrap();
        s.add_to_playlist(id, chunk).unwrap();
    }
    s.like_new(&tracks[..n / 10]).unwrap();
    for t in tracks.iter().step_by((n / 2_000).max(1)) {
        s.record_play(t, NOW - DAY).unwrap();
    }
    s
}

/// `cargo test --release -p flowy-core --test search_eval -- --ignored --nocapture timing`
#[test]
#[ignore = "ölçüm: release derlemesinde elle çalıştırılır"]
fn timing_with_fifty_thousand_songs() {
    use std::time::Instant;
    let s = big_library(50_000);
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let t = Instant::now();
    let lib = s.search_library(NOW * 1000);
    println!("first read: {:.1} ms ({} songs)", ms(t), lib.len());
    let any = s.search_library_track(&lib, 25_000).unwrap();
    s.record_play(&any, NOW).unwrap();
    let t = Instant::now();
    s.search_library(NOW * 1000);
    println!("after one play: {:.1} ms", ms(t));
    let mut provider = Vec::new();
    for i in 0..40 {
        provider.push(track("p", &any.title, &format!("Yabancı {i}")));
    }
    let artist = any.artists[0].name.clone();
    let misspelled: String = {
        let mut c: Vec<char> = any.title.chars().collect();
        c.swap(2, 3);
        c.into_iter().collect()
    };
    for (name, q) in [
        ("title", any.title.clone()),
        ("title + artist", format!("{} {artist}", any.title)),
        ("artist", artist.clone()),
        ("two letters", "ka".to_string()),
        ("misspelled", misspelled),
        ("nothing", "qqqq wwww xxxx".to_string()),
    ] {
        let mut times: Vec<f64> = (0..50)
            .map(|_| {
                let mut r = SearchResults {
                    tracks: provider.clone(),
                    albums: vec![],
                    artists: vec![],
                    playlists: vec![],
                };
                let t = Instant::now();
                personalize_with_store(&s, &mut r, &q, NOW * 1000, Join::Library);
                ms(t)
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!(
            "{name:<16} median {:.1} ms, worst {:.1} ms",
            times[25], times[49]
        );
        assert!(times[25] < 30.0, "{name}: {:.1} ms", times[25]);
    }
}
