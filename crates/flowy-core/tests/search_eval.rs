//! Evaluation of personal search on invented cases (`data/search_eval*.txt`): how often the
//! meant result is first / among the first three with the real 0.5.4 code (`v054/`, copied
//! unchanged, on the same provider merge) and now.
//!
//! Three sets: the tuning half and the held-out half of the first file, and a second held-out
//! file written before the fixes that followed the independent review. The judge does not use
//! the ranking code: a result is the meant one when it is the same recording by the marks of
//! the case file (or literally the same title and artist). A list that shows one recording
//! twice, or that lost a recording it must keep, counts as a miss.
//!
//! `cargo test -p flowy-core --test search_eval -- --nocapture` prints the table.

mod v054;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use flowy_core::{
    Join, SEARCH_PERSONALIZE_KEY, personalize_with_store, remember_opened, remember_song,
};
use flowy_plugin_api::{
    AlbumRef, AlbumSummary, ArtistRef, ArtistSummary, PlaylistSummary, SearchResults, Track,
};
use flowy_store::{ChoiceKind, LanEntry, LanHostRecord, MirrorPlaylist, Store, TopKind};
use flowy_ytmusic::mapping::merge_ranked;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const HOST: &str = "11111111-1111-4111-8111-111111111111";

#[derive(Debug, Clone, PartialEq)]
enum Own {
    Like,
    List,
    Down,
    Quiet,
    Mirror,
    MirrorList,
    Play { times: i64, days: i64 },
}

#[derive(Debug, Clone, PartialEq)]
enum Name {
    /// Title and artist, or a recording mark.
    Song(String),
    Artist(String),
    Album(String, String),
}

#[derive(Debug, Clone, PartialEq)]
enum Want {
    One(Name),
    /// Exactly what 0.5.4 shows with the setting off.
    Order054,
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
    picks: Vec<(i64, i64, Name)>,
    blocked: Vec<String>,
    hidden: Vec<String>,
    off: bool,
    keep: Vec<String>,
    want: Option<Want>,
    /// Track id to recording, and recording names ("title | artist") to recordings.
    recording: HashMap<String, String>,
    named: HashMap<String, String>,
    next: usize,
}

fn artist_id(name: &str) -> String {
    format!("UC-{name}")
}

fn artist_ref(name: &str) -> ArtistRef {
    ArtistRef {
        id: Some(artist_id(name)),
        name: name.into(),
    }
}

impl Case {
    /// A track line: `title | artists [| field ...]`.
    fn track(&mut self, parts: &[&str]) -> Track {
        let name = format!("{} | {}", parts[0], parts[1]);
        let mut album = None;
        let mut duration_ms = None;
        let mut mark = None;
        let mut other = false;
        for f in &parts[2..] {
            if *f == "other" {
                other = true;
            } else if f.starts_with('@') {
                mark = Some(f.to_string());
            } else if let Some(t) = f.strip_prefix("t=") {
                duration_ms = Some(t.parse::<u64>().unwrap() * 1000);
            } else {
                album = Some(f.to_string());
            }
        }
        self.next += 1;
        // Shaped like a video id (the mirror accepts nothing else).
        let id = format!("{}{:010}", if other { "x" } else { "v" }, self.next);
        let mark = mark
            .or_else(|| self.named.get(&name).cloned())
            .unwrap_or_else(|| name.clone());
        self.recording.insert(id.clone(), mark.clone());
        self.named.insert(name, mark);
        Track {
            provider: "ytmusic".into(),
            id,
            title: parts[0].into(),
            artists: parts[1].split(';').map(|a| artist_ref(a.trim())).collect(),
            album: album.map(|a| AlbumRef {
                id: format!("AL-{a}"),
                name: a,
            }),
            duration_ms,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn recording_of(&self, name: &str) -> String {
        self.named
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_string())
    }

    /// Own songs the provider also sends get the provider's id.
    fn share_ids(&mut self) {
        let sent: HashMap<(String, String), String> = self
            .songs
            .iter()
            .chain(&self.videos)
            .map(|t| ((t.title.clone(), t.artist_line()), t.id.clone()))
            .collect();
        for (_, t) in &mut self.own {
            if t.id.starts_with('v')
                && let Some(id) = sent.get(&(t.title.clone(), t.artist_line()))
            {
                t.id = id.clone();
            }
        }
    }
}

fn name_of(text: &str) -> Name {
    let (kind, rest) = text.split_once(' ').expect(text);
    let rest = rest.trim();
    match kind {
        "song" => Name::Song(rest.into()),
        "artist" => Name::Artist(rest.into()),
        "album" => {
            let (title, artist) = rest.split_once(" | ").expect(text);
            Name::Album(title.into(), artist.into())
        }
        k => panic!("{k}"),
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
        let words: Vec<&str> = key.split(' ').collect();
        match words[0] {
            "own" => {
                let how: Vec<&str> = parts[0].split(' ').collect();
                let own = match how[0] {
                    "like" => Own::Like,
                    "list" => Own::List,
                    "down" => Own::Down,
                    "quiet" => Own::Quiet,
                    "mirror" => Own::Mirror,
                    "mirrorlist" => Own::MirrorList,
                    "play" => Own::Play {
                        times: how[1].parse().unwrap(),
                        days: how[2].trim_end_matches('d').parse().unwrap(),
                    },
                    w => panic!("{w}"),
                };
                let t = case.track(&parts[1..]);
                case.own.push((own, t));
                // Unless stated otherwise the first song the user has is the one they mean.
                let first = format!("{} | {}", parts[1], parts[2]);
                case.want.get_or_insert(Want::One(Name::Song(first)));
            }
            "song" => {
                let t = case.track(&parts);
                case.songs.push(t);
            }
            "video" => {
                let t = case.track(&parts);
                case.videos.push(t);
            }
            "artist" => case.artists.push(ArtistSummary {
                provider: "ytmusic".into(),
                id: artist_id(rest),
                name: rest.into(),
                thumbnails: vec![],
            }),
            "album" => case.albums.push(AlbumSummary {
                provider: "ytmusic".into(),
                id: format!("AL-{rest}"),
                title: parts[0].into(),
                artists: vec![artist_ref(parts[1])],
                year: None,
                thumbnails: vec![],
                kind: None,
            }),
            "list" => case.lists.push(PlaylistSummary {
                provider: "ytmusic".into(),
                id: format!("PL-{rest}"),
                title: rest.into(),
                owner: None,
                thumbnails: vec![],
                track_count: None,
            }),
            "pick" => case.picks.push((
                words[1].parse().unwrap(),
                words[2].trim_end_matches('d').parse().unwrap(),
                name_of(rest),
            )),
            "block" => case.blocked.push(rest.into()),
            "hide" => case.hidden.push(rest.into()),
            "off" => case.off = true,
            "keep" => case.keep.push(rest.into()),
            "want" => {
                case.want = Some(if rest == "order054" {
                    Want::Order054
                } else {
                    Want::One(name_of(rest))
                });
            }
            k => panic!("{k}"),
        }
    }
    for case in &mut out {
        // `pick`, `artist` ... write a day count as "N Dd" before the colon.
        case.share_ids();
        assert!(case.want.is_some(), "{} / {}", case.category, case.query);
    }
    out
}

fn mirror(s: &Store, case: &Case) {
    let own: Vec<&(Own, Track)> = case
        .own
        .iter()
        .filter(|(o, _)| matches!(o, Own::Mirror | Own::MirrorList))
        .collect();
    if own.is_empty() {
        return;
    }
    s.lan_host_put(&LanHostRecord {
        host_id: HOST.into(),
        label: "Bilgisayar".into(),
        address: "192.0.2.1".into(),
        port: 1,
        fingerprint: "f".into(),
        device_id: "d".into(),
        paired_at: 1,
        active_snapshot: None,
        catalog_revision: 0,
        refreshed_at: None,
        stale: false,
    })
    .unwrap();
    let snap = s.lan_mirror_begin(HOST).unwrap();
    s.lan_mirror_put_playlist(
        HOST,
        snap,
        &MirrorPlaylist {
            playlist_id: "P".into(),
            name: "Yol".into(),
            track_count: own.len() as u32,
        },
    )
    .unwrap();
    for (i, (how, t)) in own.into_iter().enumerate() {
        let json = serde_json::to_string(&LanEntry::Ref {
            provider: t.provider.clone(),
            id: t.id.clone(),
            title: t.title.clone(),
            artists: t.artists.iter().map(|a| a.name.clone()).collect(),
            album: None,
            duration_ms: t.duration_ms,
        })
        .unwrap();
        match how {
            Own::Mirror => s.lan_mirror_put_like(HOST, snap, i as i64, &json).unwrap(),
            _ => s
                .lan_mirror_put_entry(HOST, snap, "P", i as i64, &json)
                .unwrap(),
        }
    }
    s.lan_mirror_activate(HOST, snap, 1, "d").unwrap();
}

/// A database file with everything the case says the user did.
fn store_of(case: &Case, dir: &std::path::Path) -> Store {
    let clock = Arc::new(AtomicI64::new(NOW));
    let read = Arc::clone(&clock);
    let s = Store::open(&dir.join("flowy.db"))
        .unwrap()
        .with_clock(Arc::new(move || read.load(Ordering::Relaxed)));
    let list = s.create_playlist("Liste", None).unwrap();
    let quiet = s.create_playlist("Uyku", None).unwrap();
    s.set_playlist_taste_off(quiet, true).unwrap();
    for (own, t) in &case.own {
        let one = std::slice::from_ref(t);
        match own {
            Own::Like => s.like(t).unwrap(),
            Own::List => s.add_to_playlist(list, one).unwrap(),
            Own::Quiet => s.add_to_playlist(quiet, one).unwrap(),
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
            Own::Mirror | Own::MirrorList => {}
        }
    }
    mirror(&s, case);
    let line = |name: &str| -> Track {
        case.own
            .iter()
            .map(|(_, t)| t)
            .chain(&case.songs)
            .chain(&case.videos)
            .find(|t| format!("{} | {}", t.title, t.artist_line().replace(", ", "; ")) == name)
            .unwrap_or_else(|| panic!("{name}"))
            .clone()
    };
    for (times, days, name) in &case.picks {
        for i in 0..*times {
            clock.store(NOW - days * DAY - (times - i) * 60, Ordering::Relaxed);
            match name {
                Name::Song(n) => remember_song(&s, &case.query, &line(n)),
                Name::Artist(n) => {
                    remember_opened(&s, &case.query, ChoiceKind::Artist, &artist_id(n))
                }
                Name::Album(t, a) => {
                    remember_opened(&s, &case.query, ChoiceKind::Album, &format!("AL-{t} | {a}"))
                }
            }
            .unwrap();
        }
    }
    clock.store(NOW, Ordering::Relaxed);
    for b in &case.blocked {
        s.block_track(&line(b)).unwrap();
    }
    for h in &case.hidden {
        s.hide_artist(Some(&artist_id(h)), h).unwrap();
    }
    if case.off {
        s.set(SEARCH_PERSONALIZE_KEY, &false).unwrap();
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

/// Place (0-based) of the meant result; `None`: absent from the first three, a recording shown
/// twice, or a recording lost.
fn place(case: &Case, r: &SearchResults, top: TopKind) -> Option<usize> {
    let ids: Vec<&str> = r.tracks.iter().map(|t| t.id.as_str()).collect();
    let shown: Vec<&String> = ids.iter().map(|id| &case.recording[*id]).collect();
    let mut seen = HashSet::new();
    let twice = shown.iter().any(|rec| !seen.insert(*rec));
    let lost = case
        .keep
        .iter()
        .any(|k| !shown.contains(&&case.recording_of(k)));
    let section = |found: Option<usize>, kind: TopKind| match found {
        Some(0) if top == kind => Some(0),
        Some(i) if i < 3 => Some(i.max(1)),
        _ => None,
    };
    match case.want.as_ref().unwrap() {
        // The provider's own repeats belong to that order.
        Want::Order054 => {
            let want = provider_results(case);
            let same = want.tracks.iter().map(|t| t.id.as_str()).eq(ids)
                && want.artists == r.artists
                && want.albums == r.albums
                && want.playlists == r.playlists;
            same.then_some(0)
        }
        Want::One(_) if twice || lost => None,
        Want::One(Name::Song(name)) => {
            let want = case.recording_of(name);
            section(shown.iter().position(|rec| **rec == want), TopKind::Song)
        }
        Want::One(Name::Artist(name)) => section(
            r.artists.iter().position(|a| a.name == *name),
            TopKind::Artist,
        ),
        Want::One(Name::Album(title, artist)) => section(
            r.albums
                .iter()
                .position(|a| a.title == *title && a.artists[0].name == *artist),
            TopKind::Album,
        ),
    }
}

/// 0.5.4: its taste profile, its reordering, and the first song as the best result.
fn before(case: &Case, db: &std::path::Path) -> (SearchResults, TopKind) {
    let mut r = provider_results(case);
    if !case.off {
        let conn = rusqlite::Connection::open(db.join("flowy.db")).unwrap();
        let profile = v054::taste::compute_taste(&conn, NOW * 1000).unwrap();
        v054::personalize::personalize_search_for_query(
            &mut r,
            &profile,
            v054::personalize::DEFAULT_STRENGTH,
            &case.query,
        );
    }
    // The page showed the first song as the best result, the other sections as shelves.
    let top = if r.tracks.is_empty() {
        TopKind::None
    } else {
        TopKind::Song
    };
    (r, top)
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

const SETS: [&str; 3] = ["tuning", "held-out 1", "held-out 2"];

#[test]
fn the_meant_result_comes_first() {
    let first = parse(include_str!("data/search_eval.txt"));
    let second = parse(include_str!("data/search_eval_heldout2.txt"));
    assert!(first.len() >= 60, "{} cases", first.len());
    let cases = first
        .iter()
        .enumerate()
        .map(|(i, c)| (i % 2, c))
        .chain(second.iter().map(|c| (2, c)));
    let mut old_scores = [Score::default(); 3];
    let mut new_scores = [Score::default(); 3];
    let mut misses = Vec::new();
    let mut worse = Vec::new();
    for (set, case) in cases {
        let dir = tempfile::tempdir().unwrap();
        let store = store_of(case, dir.path());
        let (r, top) = before(case, dir.path());
        let old = place(case, &r, top);
        old_scores[set].add(old);

        let mut r = provider_results(case);
        let top = personalize_with_store(&store, &mut r, &case.query, NOW * 1000, Join::Library);
        let new = place(case, &r, top);
        new_scores[set].add(new);
        println!(
            "{:<11} {:<16} {:<28} before {:<8} now {new:?}",
            SETS[set],
            case.category,
            case.query,
            format!("{old:?}"),
        );
        let head: Vec<String> = r
            .tracks
            .iter()
            .take(4)
            .map(|t| format!("{} ~ {}", t.title, t.artist_line()))
            .collect();
        let line = format!(
            "{} / {} / {}: want {:?}, top {top:?}, songs {head:?}",
            SETS[set],
            case.category,
            case.query,
            case.want.as_ref().unwrap()
        );
        if old == Some(0) && new != Some(0) {
            worse.push(line.clone());
        }
        if new != Some(0) {
            misses.push(line);
        }
    }
    println!(
        "\n{:<12}{:<8}{:>6}{:>8}{:>8}",
        "set", "rule", "cases", "top-1", "top-3"
    );
    for (i, name) in SETS.iter().enumerate() {
        for (rule, s) in [("before", old_scores[i]), ("now", new_scores[i])] {
            println!(
                "{name:<12}{rule:<8}{:>6}{:>8}{:>8}",
                s.cases, s.first, s.three
            );
        }
    }
    println!("\nmisses (top-1):");
    for m in &misses {
        println!("  {m}");
    }
    println!("\nright before, not now:");
    for m in &worse {
        println!("  {m}");
    }
    // A change that makes search worse fails here; the accepted misses are listed above.
    for s in new_scores {
        assert!(s.first * 100 >= s.cases * 90, "top-1 {s:?}: {misses:#?}");
        assert!(s.three * 100 >= s.cases * 95, "top-3 {s:?}: {misses:#?}");
    }
}

fn track(title: &str, artist: &str) -> Track {
    Case::default().track(&[title, artist])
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

/// Bytes in use, for the memory figure below.
struct Counting;
static IN_USE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

// SAFETY: every call goes unchanged to the system allocator; only a counter is kept.
unsafe impl std::alloc::GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        IN_USE.fetch_add(l.size(), Ordering::Relaxed);
        unsafe { std::alloc::System.alloc(l) }
    }

    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        IN_USE.fetch_sub(l.size(), Ordering::Relaxed);
        unsafe { std::alloc::System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// `cargo test --release -p flowy-core --test search_eval -- --ignored --nocapture timing`
#[test]
#[ignore = "ölçüm: release derlemesinde elle çalıştırılır"]
fn timing_with_fifty_thousand_songs() {
    use std::time::Instant;
    let s = big_library(50_000);
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let mb = |b: usize| b as f64 / (1024.0 * 1024.0);
    let empty = IN_USE.load(Ordering::Relaxed);
    let t = Instant::now();
    let lib = s.search_library(NOW * 1000);
    println!("first read: {:.1} ms ({} songs)", ms(t), lib.len());
    let used = IN_USE.load(Ordering::Relaxed) - empty;
    println!("memory of the index: {:.1} MB", mb(used));
    let any = s.search_library_track(&lib, 25_000).unwrap();
    // The search that used the previous state is over.
    drop(lib);
    s.record_play(&any, NOW).unwrap();
    let t = Instant::now();
    s.search_library(NOW * 1000);
    let known = ms(t);
    let mut new = any.clone();
    new.id = "yeni0000001".into();
    new.title = "Bambaşka Bir Şarkı".into();
    s.record_play(&new, NOW).unwrap();
    let t = Instant::now();
    s.search_library(NOW * 1000);
    let unknown = ms(t);
    println!("after one play: known song {known:.1} ms, new song {unknown:.1} ms");
    assert!(known < 30.0 && unknown < 30.0);
    let mut provider = Vec::new();
    for i in 0..40 {
        let mut t = track(&any.title, &format!("Yabancı {i}"));
        t.id = format!("p{i:010}");
        provider.push(t);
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
    s.release_search_library();
    let left = IN_USE.load(Ordering::Relaxed).saturating_sub(empty);
    println!("after switching the setting off: {:.1} MB", mb(left));
    assert!(used < 80 * 1024 * 1024 && left < used / 10);

    // The largest mirror that is read: 60 000 references in one list.
    let s = Store::open_in_memory().unwrap();
    let case = Case {
        own: (0..60_000)
            .map(|i| {
                let mut t = track(&format!("Şarkı {i}"), &format!("Sanatçı {}", i % 3_000));
                t.id = format!("{i:011}");
                (Own::MirrorList, t)
            })
            .collect(),
        ..Default::default()
    };
    mirror(&s, &case);
    drop(case);
    let empty = IN_USE.load(Ordering::Relaxed);
    let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watch = {
        let (peak, done) = (Arc::clone(&peak), Arc::clone(&done));
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                peak.fetch_max(IN_USE.load(Ordering::Relaxed), Ordering::Relaxed);
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        })
    };
    let t = Instant::now();
    let lib = s.search_library(NOW * 1000);
    let took = ms(t);
    done.store(true, Ordering::Relaxed);
    watch.join().unwrap();
    println!(
        "mirror of {} songs: {took:.1} ms, {:.1} MB, peak while reading {:.1} MB",
        lib.len(),
        mb(IN_USE.load(Ordering::Relaxed) - empty),
        mb(peak.load(Ordering::Relaxed).saturating_sub(empty))
    );
    assert_eq!(lib.len(), 60_000);
}
