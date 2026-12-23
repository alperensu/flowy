//! Personal search: the one place every search surface (search page, quick search, phone, MCP)
//! goes through. Provider results and the user's own songs are merged and ordered by
//! `flowy_store`'s ranking; what is known about the user comes from the local store only.
//!
//! Nothing is sent anywhere and the provider's query is never changed. Private-session plays
//! are never recorded, so they cannot influence the order (ranking itself still works during a
//! private session: it only reads local data).

use flowy_plugin_api::{SearchResults, Track};
use flowy_store::{
    Candidate, ChoiceKind, NamedItem, Place, Query, SearchChoice, SearchLibrary, Signals, SongText,
    Store, TextClass, TopKind, View, pick_top, rank_named, rank_songs, text_class,
};

/// Settings key for the "personalize search by my listening history" toggle
/// (boolean, default [`SEARCH_PERSONALIZE_DEFAULT`]). Off: provider order, no own songs added,
/// no choices remembered.
pub const SEARCH_PERSONALIZE_KEY: &str = "search.personalize";
pub const SEARCH_PERSONALIZE_DEFAULT: bool = true;
/// Most own songs added to one result list; the rest stay reachable with a longer query.
const MAX_JOINED: usize = 30;

/// Which songs a call may put into the results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Join {
    /// The user's own matching songs join the results.
    Library,
    /// For another program (MCP): only the likes and playlists of this device exist, which it
    /// can read with its other tools, as songs and as signals. Neither the results nor their
    /// order tell anything about the history, the downloads, the paired computer or what was
    /// picked in searches.
    Shareable,
    /// Only reorder what the provider sent (further pages of a list already shown).
    None,
}

impl Join {
    fn view(self) -> View {
        match self {
            Join::Shareable => View::Shareable,
            Join::Library | Join::None => View::Full,
        }
    }
}

/// Whether a search is ordered at once: the index is there, or the setting is off. Never waits
/// for a build.
pub fn search_ready(store: &Store, now_ms: i64) -> bool {
    !enabled(store) || store.search_library_ready(now_ms)
}

/// Whether the setting is on. Off, the index is dropped too.
fn enabled(store: &Store) -> bool {
    let on = store
        .get::<bool>(SEARCH_PERSONALIZE_KEY)
        .unwrap_or(SEARCH_PERSONALIZE_DEFAULT);
    if !on {
        store.release_search_library();
    }
    on
}

/// The section "Best result" shows when nothing is personalized: the first one with results.
pub fn first_kind(r: &SearchResults) -> TopKind {
    if !r.tracks.is_empty() {
        TopKind::Song
    } else if !r.artists.is_empty() {
        TopKind::Artist
    } else if !r.albums.is_empty() {
        TopKind::Album
    } else if !r.playlists.is_empty() {
        TopKind::Playlist
    } else {
        TopKind::None
    }
}

/// Orders `results` for this user and query, joins their own matching songs and returns the
/// section with the best result. With the setting off nothing changes. Reads the database: call
/// it off the UI thread.
pub fn personalize_with_store(
    store: &Store,
    results: &mut SearchResults,
    query: &str,
    now_ms: i64,
    join: Join,
) -> TopKind {
    let q = Query::new(query);
    if q.is_empty() || !enabled(store) {
        return first_kind(results);
    }
    let lib = store.search_library(now_ms);
    let view = join.view();
    // A blocked song is no longer a choice, whatever was picked before.
    let mut choices = match view {
        View::Full => store.search_choices(query).unwrap_or_default(),
        View::Shareable => Vec::new(),
    };
    choices.retain(|c| !lib.is_blocked(&c.provider, &c.id));
    let songs = rank_tracks(store, &lib, &choices, &q, results, join);
    // Nothing lifts a hidden artist, or an album or list of theirs.
    let chosen = |kind: ChoiceKind, id: &str, hidden: bool| {
        if hidden {
            return 0.0;
        }
        choices
            .iter()
            .filter(|c| c.kind == kind && c.id == id)
            .map(|c| c.weight)
            .fold(0.0, f32::max)
    };

    let artists: Vec<NamedItem> = results
        .artists
        .iter()
        .map(|a| NamedItem {
            text: SongText::new(&a.name, [], None, None),
            weight: lib.weight(Some(&a.id), &a.name, view),
            chosen: chosen(
                ChoiceKind::Artist,
                &a.id,
                lib.is_hidden(Some(&a.id), &a.name),
            ),
        })
        .collect();
    let artists = reorder(&q, &mut results.artists, artists);
    let albums: Vec<NamedItem> = results
        .albums
        .iter()
        .map(|a| NamedItem {
            text: SongText::new(
                &a.title,
                a.artists.iter().map(|x| x.name.as_str()),
                None,
                None,
            ),
            weight: a
                .artists
                .iter()
                .map(|x| lib.weight(x.id.as_deref(), &x.name, view))
                .fold(0.0, f32::max),
            chosen: chosen(
                ChoiceKind::Album,
                &a.id,
                a.artists
                    .iter()
                    .any(|x| lib.is_hidden(x.id.as_deref(), &x.name)),
            ),
        })
        .collect();
    let albums = reorder(&q, &mut results.albums, albums);
    let playlists: Vec<NamedItem> = results
        .playlists
        .iter()
        .map(|p| NamedItem {
            text: SongText::new(&p.title, [], None, None),
            // Playlists carry no artist; an owner named like a known artist counts.
            weight: p
                .owner
                .as_deref()
                .map_or(0.0, |o| lib.weight(None, o, view)),
            chosen: chosen(
                ChoiceKind::Playlist,
                &p.id,
                p.owner.as_deref().is_some_and(|o| lib.is_hidden(None, o)),
            ),
        })
        .collect();
    let playlists = reorder(&q, &mut results.playlists, playlists);

    let songs: Vec<(&SongText, Place)> = songs.iter().map(|(t, p)| (t, *p)).collect();
    pick_top(
        &q,
        &songs,
        artists.first(),
        albums.first(),
        playlists.first(),
    )
}

/// Reorders one section; returns its entries in the new order.
fn reorder<T>(q: &Query, items: &mut Vec<T>, entries: Vec<NamedItem>) -> Vec<NamedItem> {
    let order = rank_named(q, &entries);
    permute(items, &order);
    let mut entries = entries;
    permute(&mut entries, &order);
    entries
}

fn permute<T>(items: &mut Vec<T>, order: &[usize]) {
    let mut slots: Vec<Option<T>> = std::mem::take(items).into_iter().map(Some).collect();
    items.extend(order.iter().filter_map(|&i| slots[i].take()));
}

/// A result being placed: from the provider, from the library, or the same song in both.
struct Entry {
    track: Option<Track>,
    song: Option<u32>,
    text: SongText,
    signals: Signals,
    base: usize,
}

/// How often the song was picked for this query, under this id or another.
fn choice_weight(choices: &[SearchChoice], provider: &str, id: &str, text: &SongText) -> f32 {
    let song = text.identity();
    choices
        .iter()
        .filter(|c| c.kind == ChoiceKind::Song)
        .filter(|c| (c.provider == provider && c.id == id) || c.song == song)
        .map(|c| c.weight)
        .fold(0.0, f32::max)
}

/// Merges and orders the songs; returns their texts and places in the final order.
fn rank_tracks(
    store: &Store,
    lib: &SearchLibrary,
    choices: &[SearchChoice],
    q: &Query,
    results: &mut SearchResults,
    join: Join,
) -> Vec<(SongText, Place)> {
    let view = join.view();
    let mut entries: Vec<Entry> = std::mem::take(&mut results.tracks)
        .into_iter()
        .enumerate()
        .map(|(base, t)| {
            let text = SongText::of(&t);
            let mut signals = lib.signals(&t, &text, view);
            signals.chosen = choice_weight(choices, &t.provider, &t.id, &text);
            Entry {
                track: Some(t),
                song: None,
                text,
                signals,
                base,
            }
        })
        .collect();
    merge_repeats(lib, &mut entries, view);
    if join != Join::None {
        let mut own = lib.find(q, false, view);
        // Misspelled? Only when nothing carries the words as typed: "yara" is not a slip for
        // "para" while there are songs called "Yara".
        let as_typed =
            |t: &SongText| matches!(text_class(q, t), TextClass::Full | TextClass::Close);
        if !own.iter().any(|&s| as_typed(lib.text(s))) && !entries.iter().any(|e| as_typed(&e.text))
        {
            own = lib.find(q, true, view);
        }
        own.sort_by_cached_key(|&s| lib.keep_order(s, view));
        join_own(store, lib, choices, own, &mut entries, view);
    }
    let candidates: Vec<Candidate<'_>> = entries
        .iter()
        .map(|e| Candidate {
            text: &e.text,
            signals: e.signals,
            base: e.base,
        })
        .collect();
    let order = rank_songs(q, &candidates);
    let mut slots: Vec<Option<Entry>> = entries.into_iter().map(Some).collect();
    let mut joined = 0;
    let mut out = Vec::with_capacity(order.len());
    for (i, place) in order {
        let Some(e) = slots[i].take() else { continue };
        let track = match (e.song, e.track) {
            (Some(s), None) => {
                if joined == MAX_JOINED {
                    continue;
                }
                let Some(t) = store.search_library_track(lib, s) else {
                    continue;
                };
                joined += 1;
                t
            }
            // The same song under another id: the user's own copy (its heart, download and
            // lists), completed with what only the provider knows.
            (Some(s), Some(theirs)) => match store.search_library_track(lib, s) {
                Some(ours) => complete(ours, theirs),
                None => theirs,
            },
            (None, Some(t)) => t,
            (None, None) => continue,
        };
        results.tracks.push(track);
        out.push((e.text, place));
    }
    out
}

/// Adds the user's songs (best copy first) to the provider's, each song once.
fn join_own(
    store: &Store,
    lib: &SearchLibrary,
    choices: &[SearchChoice],
    own: Vec<u32>,
    entries: &mut Vec<Entry>,
    view: View,
) {
    use std::collections::{HashMap, HashSet};
    let theirs = entries.len();
    let mut ids: HashSet<(String, String)> = entries
        .iter()
        .filter_map(|e| e.track.as_ref())
        .map(|t| (t.provider.clone(), t.id.clone()))
        .collect();
    let mut titles: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, e) in entries.iter().enumerate() {
        titles
            .entry(e.text.title().to_string())
            .or_default()
            .push(i);
    }
    for s in own {
        let (provider, id) = lib.id(s);
        let mut signals = lib.song_signals(s, view);
        // Blocked, or by a hidden artist: not offered.
        if signals.muted {
            continue;
        }
        if !ids.insert((provider.to_string(), id.to_string())) {
            continue;
        }
        let text = lib.text(s);
        let same = titles
            .get(text.title())
            .into_iter()
            .flatten()
            .copied()
            .find(|&i| entries[i].text.same_song(text));
        if let Some(i) = same {
            // A row that already is one of the user's ids stays as it is; a blocked one gives
            // way to the copy that plays.
            let e = &mut entries[i];
            let blocked = e
                .track
                .as_ref()
                .is_some_and(|t| lib.is_blocked(&t.provider, &t.id));
            let stands_in = e
                .track
                .as_ref()
                .is_none_or(|t| !lib.has(&t.provider, &t.id, view) && store.may_replace(lib, s, t));
            if e.song.is_none() && (blocked || stands_in) {
                e.song = Some(s);
            }
            if blocked {
                e.track = None;
                signals.chosen = e.signals.chosen;
                e.signals = signals;
            }
            continue;
        }
        signals.chosen = choice_weight(choices, provider, id, text);
        let base = theirs + entries.len();
        titles
            .entry(text.title().to_string())
            .or_default()
            .push(entries.len());
        entries.push(Entry {
            track: None,
            song: Some(s),
            text: text.clone(),
            signals,
            base,
        });
    }
}

/// The provider often sends one recording twice, as a song and as its clip. One row stays, at
/// the better of the two places: never a blocked id, then the id the user already has, then the
/// song rather than the clip.
fn merge_repeats(lib: &SearchLibrary, entries: &mut Vec<Entry>, view: View) {
    let worse = |e: &Entry| {
        let t = e.track.as_ref();
        (
            t.is_some_and(|t| lib.is_blocked(&t.provider, &t.id)),
            !t.is_some_and(|t| lib.has(&t.provider, &t.id, view)),
            e.text.is_clip(),
            t.is_some_and(|t| t.album.is_none()),
            e.base,
        )
    };
    let mut kept: Vec<Entry> = Vec::with_capacity(entries.len());
    for mut e in entries.drain(..) {
        let Some(k) = kept.iter_mut().find(|k| k.text.same_song(&e.text)) else {
            kept.push(e);
            continue;
        };
        let base = k.base.min(e.base);
        let chosen = k.signals.chosen.max(e.signals.chosen);
        if worse(&e) < worse(k) {
            std::mem::swap(k, &mut e);
        }
        k.base = base;
        k.signals.chosen = chosen;
    }
    *entries = kept;
}

/// `ours` with the fields only the provider's copy has.
fn complete(mut ours: Track, theirs: Track) -> Track {
    if ours.thumbnails.is_empty() {
        ours.thumbnails = theirs.thumbnails;
    }
    if ours.album.as_ref().is_none_or(|a| a.id.is_empty()) && theirs.album.is_some() {
        ours.album = theirs.album;
    }
    if ours.artists.iter().all(|a| a.id.is_none()) && !theirs.artists.is_empty() {
        ours.artists = theirs.artists;
    }
    ours.duration_ms = ours.duration_ms.or(theirs.duration_ms);
    ours.view_count = ours.view_count.or(theirs.view_count);
    ours
}

/// The user's own songs for a query, without any provider: shown at once and offline. Empty
/// with the setting off.
pub fn library_results(store: &Store, query: &str, now_ms: i64) -> SearchResults {
    own_results(store, query, now_ms, Join::Library)
}

/// [`library_results`], limited to what `join` allows.
pub fn own_results(store: &Store, query: &str, now_ms: i64, join: Join) -> SearchResults {
    let mut r = SearchResults {
        tracks: vec![],
        albums: vec![],
        artists: vec![],
        playlists: vec![],
    };
    if enabled(store) {
        personalize_with_store(store, &mut r, query, now_ms, join);
    }
    r
}

/// Reads what changed in the library before a search needs it (the user started typing).
pub fn prepare_search(store: &Store, now_ms: i64) {
    if enabled(store) {
        store.search_library(now_ms);
    }
}

/// Remembers the song picked for a query (setting on only). Not to be called in a private
/// session.
pub fn remember_song(store: &Store, query: &str, track: &Track) -> Result<(), String> {
    if !enabled(store) {
        return Ok(());
    }
    let song = SongText::of(track).identity();
    store
        .record_search_choice(query, ChoiceKind::Song, &track.provider, &track.id, &song)
        .map_err(|e| format!("{e:#}"))
}

/// Remembers the artist, album or playlist opened for a query (setting on only). Not to be
/// called in a private session.
pub fn remember_opened(
    store: &Store,
    query: &str,
    kind: ChoiceKind,
    id: &str,
) -> Result<(), String> {
    if !enabled(store) {
        return Ok(());
    }
    store
        .record_search_choice(query, kind, "", id, "")
        .map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::{AlbumSummary, ArtistRef, ArtistSummary};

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
            album: None,
            duration_ms: Some(200_000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn store() -> Store {
        Store::open_in_memory()
            .unwrap()
            .with_clock(std::sync::Arc::new(|| NOW_MS / 1000))
    }

    fn results(tracks: &[(&str, &str, &str)]) -> SearchResults {
        SearchResults {
            tracks: tracks.iter().map(|(i, t, a)| track(i, t, a)).collect(),
            albums: vec![],
            artists: vec![],
            playlists: vec![],
        }
    }

    fn ids(r: &SearchResults) -> Vec<&str> {
        r.tracks.iter().map(|t| t.id.as_str()).collect()
    }

    fn run(s: &Store, r: &mut SearchResults, q: &str) -> TopKind {
        personalize_with_store(s, r, q, NOW_MS, Join::Library)
    }

    fn strangers() -> SearchResults {
        results(&[
            ("1", "Lodos", "Yabancı Bir"),
            ("2", "Lodos", "Yabancı İki"),
            ("3", "Lodos Vakti", "Yabancı Üç"),
        ])
    }

    #[test]
    fn own_song_the_provider_omits_joins_on_top_and_works_offline() {
        let s = store();
        s.like(&track("mine", "Lodos", "Mira")).unwrap();
        let mut r = strangers();
        assert_eq!(run(&s, &mut r, "lodos"), TopKind::Song);
        assert_eq!(ids(&r), ["mine", "1", "2", "3"]);
        assert_eq!(ids(&library_results(&s, "lod", NOW_MS)), ["mine"]);
        // Further pages only reorder.
        let mut r = strangers();
        personalize_with_store(&s, &mut r, "lodos", NOW_MS, Join::None);
        assert_eq!(ids(&r), ["1", "2", "3"]);
    }

    #[test]
    fn the_same_song_under_another_id_is_shown_once_as_the_users_copy() {
        let s = store();
        let mut mine = track("mine", "Lodos (Official Video)", "Mira");
        mine.duration_ms = Some(205_000);
        s.like(&mine).unwrap();
        s.record_play(&track("mine2", "Lodos", "Mira"), NOW_MS / 1000)
            .unwrap();
        let mut r = results(&[
            ("1", "Lodos", "Yabancı"),
            ("theirs", "Lodos", "Mira"),
            ("live", "Lodos (Canlı)", "Mira"),
            ("remix", "Lodos (Remix)", "Mira"),
        ]);
        r.tracks[1].view_count = Some(7);
        run(&s, &mut r, "lodos");
        assert_eq!(ids(&r), ["mine", "live", "remix", "1"]);
        assert!(r.tracks[0].title.contains("Official"));
        assert_eq!(r.tracks[0].view_count, Some(7));
    }

    #[test]
    fn a_provider_row_that_is_already_the_users_keeps_its_fresh_data() {
        let s = store();
        s.like(&track("a", "Lodos", "Mira")).unwrap();
        let mut r = results(&[("1", "Lodos", "Yabancı"), ("a", "Lodos", "Mira")]);
        r.tracks[1].view_count = Some(9);
        run(&s, &mut r, "lodos");
        assert_eq!(ids(&r), ["a", "1"]);
        assert_eq!(r.tracks[0].view_count, Some(9));
    }

    #[test]
    fn misspelled_words_find_own_songs_only_when_nothing_matches_as_typed() {
        let s = store();
        s.like(&track("para", "Pusula", "Mira")).unwrap();
        let mut r = results(&[]);
        run(&s, &mut r, "pusla");
        assert_eq!(ids(&r), ["para"]);
        let mut r = results(&[("1", "Pusla", "Yabancı")]);
        run(&s, &mut r, "pusla");
        assert_eq!(ids(&r), ["1"]);
    }

    #[test]
    fn blocked_songs_do_not_join() {
        let s = store();
        let t = track("mine", "Lodos", "Mira");
        s.like(&t).unwrap();
        s.block_track(&t).unwrap();
        let mut r = strangers();
        run(&s, &mut r, "lodos");
        assert_eq!(ids(&r), ["1", "2", "3"]);
    }

    #[test]
    fn a_blocked_copy_gives_way_to_the_one_that_plays() {
        let s = store();
        let bad = track("bad", "Lodos", "Mira");
        s.like(&bad).unwrap();
        s.block_track(&bad).unwrap();
        // The other id gets nothing from the blocked one, not even its remembered choice.
        remember_song(&s, "lodos", &bad).unwrap();
        remember_song(&s, "lodos", &bad).unwrap();
        let sent = || {
            results(&[
                ("1", "Lodos", "Yabancı"),
                ("bad", "Lodos", "Mira"),
                ("good", "Lodos", "Mira"),
            ])
        };
        let mut r = sent();
        run(&s, &mut r, "lodos");
        assert_eq!(ids(&r), ["1", "good"]);
        // Heard under the good id: that one is the user's.
        s.record_play(&track("good", "Lodos", "Mira"), NOW_MS / 1000)
            .unwrap();
        let mut r = results(&[("1", "Lodos", "Yabancı"), ("bad", "Lodos", "Mira")]);
        run(&s, &mut r, "lodos");
        assert_eq!(ids(&r), ["good", "1"]);
    }

    #[test]
    fn the_providers_repeats_are_shown_once() {
        let s = store();
        let sent = || {
            let mut r = results(&[
                ("clip", "Lodos (Official Video)", "Mira"),
                ("1", "Lodos", "Yabancı"),
                ("song", "Lodos", "Mira"),
                ("ali", "Lodos (Dj Ali Remix)", "Mira"),
                ("veli", "Lodos (Dj Veli Remix)", "Mira"),
            ]);
            r.tracks[0].duration_ms = Some(225_000);
            r
        };
        let mut r = sent();
        run(&s, &mut r, "lodos");
        assert_eq!(ids(&r), ["song", "1", "ali", "veli"]);
        // The user's own id stays, clip or not.
        s.like(&sent().tracks[0]).unwrap();
        let mut r = sent();
        run(&s, &mut r, "lodos");
        assert_eq!(ids(&r)[0], "clip");
        assert!(!ids(&r).contains(&"song"));
    }

    #[test]
    fn a_hidden_artist_is_not_lifted_by_choices() {
        let s = store();
        for _ in 0..3 {
            remember_opened(&s, "lodos", ChoiceKind::Artist, "l").unwrap();
            remember_opened(&s, "lodos", ChoiceKind::Album, "al").unwrap();
            remember_song(&s, "lodos", &track("3", "Lodos Vakti", "Lodos")).unwrap();
        }
        s.hide_artist(Some("l"), "Lodos").unwrap();
        let mut r = strangers();
        r.tracks[2].artists[0].name = "Lodos".into();
        r.artists = vec![artist("z", "Lodosçu"), artist("l", "Lodos")];
        r.albums = vec![AlbumSummary {
            provider: "p".into(),
            id: "al".into(),
            title: "Bambaşka".into(),
            artists: vec![ArtistRef {
                id: Some("l".into()),
                name: "Lodos".into(),
            }],
            year: None,
            thumbnails: vec![],
            kind: None,
        }];
        assert_eq!(run(&s, &mut r, "lodos"), TopKind::Song);
        assert_eq!(ids(&r)[0], "1");
    }

    #[test]
    fn only_shareable_songs_join_for_other_programs() {
        let s = store();
        s.like(&track("liked", "Lodos", "Mira")).unwrap();
        s.record_play(&track("played", "Lodos", "Umay"), NOW_MS / 1000)
            .unwrap();
        let mut r = results(&[("1", "Lodos", "Yabancı"), ("2", "Lodos", "Umay")]);
        personalize_with_store(&s, &mut r, "lodos", NOW_MS, Join::Shareable);
        assert_eq!(ids(&r), ["liked", "1", "2"]);
        let own = own_results(&s, "lodos", NOW_MS, Join::Shareable);
        assert_eq!(ids(&own), ["liked"]);
    }

    #[test]
    fn songs_of_a_hidden_artist_do_not_join() {
        let s = store();
        s.like(&track("mine", "Lodos", "Mira")).unwrap();
        s.hide_artist(None, "Mira").unwrap();
        assert!(library_results(&s, "lodos", NOW_MS).tracks.is_empty());
        let mut r = strangers();
        run(&s, &mut r, "lodos");
        assert_eq!(ids(&r), ["1", "2", "3"]);
        // Nor instead of a blocked row of the provider.
        let bad = track("1", "Lodos", "Yabancı Bir");
        s.block_track(&bad).unwrap();
        s.like(&track("copy", "Lodos", "Yabancı Bir")).unwrap();
        s.hide_artist(None, "Yabancı Bir").unwrap();
        let mut r = strangers();
        run(&s, &mut r, "lodos");
        assert!(!ids(&r).contains(&"copy"));
    }

    #[test]
    fn other_programs_learn_nothing_from_the_order() {
        let sent = || {
            results(&[
                ("1", "Lodos", "Bir"),
                ("2", "Lodos", "İki"),
                ("3", "Lodos", "Üç"),
                ("4", "Lodos", "Dört"),
            ])
        };
        let order = |s: &Store| {
            let mut r = sent();
            personalize_with_store(s, &mut r, "lodos", NOW_MS, Join::Shareable);
            r.tracks.iter().map(|t| t.id.clone()).collect::<Vec<_>>()
        };
        // History, a remembered choice and a download: all private.
        let s = store();
        for i in 0..5 {
            s.record_play(&sent().tracks[1], NOW_MS / 1000 - i).unwrap();
        }
        remember_song(&s, "lodos", &sent().tracks[2]).unwrap();
        let down = &sent().tracks[3];
        s.download_enqueue(down).unwrap();
        s.download_claim_next().unwrap();
        s.audio_cache_register("stem", "p", "4", "m4a", 1, None)
            .unwrap();
        s.download_finish("p", "4", "stem", 1).unwrap();
        assert_eq!(order(&s), ["1", "2", "3", "4"]);
        // A like can be read with the other tools.
        s.like(&sent().tracks[2]).unwrap();
        assert_eq!(order(&s), ["3", "1", "2", "4"]);
    }

    #[test]
    fn a_copy_on_the_computer_lends_its_like_but_not_its_place() {
        let s = store();
        let mut there = track(
            "11111111-1111-4111-8111-111111111111_33333333-3333-4333-8333-333333333333",
            "Lodos",
            "Mira",
        );
        there.provider = flowy_store::LAN_PROVIDER.into();
        s.like(&there).unwrap();
        let mut r = results(&[("1", "Lodos", "Yabancı"), ("yt", "Lodos", "Mira")]);
        run(&s, &mut r, "lodos");
        assert_eq!(ids(&r), ["yt", "1"]);
        // Two own copies: the one that plays everywhere is shown.
        s.record_play(&track("mine", "Lodos", "Mira"), NOW_MS / 1000)
            .unwrap();
        assert_eq!(ids(&library_results(&s, "lodos", NOW_MS)), ["mine"]);
    }

    #[test]
    fn a_picked_result_is_first_next_time() {
        let s = store();
        let mut r = strangers();
        let pick = r.tracks[1].clone();
        remember_song(&s, "Lodos", &pick).unwrap();
        run(&s, &mut r, "lodos");
        assert_eq!(ids(&r), ["2", "1", "3"]);
        s.clear_history().unwrap();
        let mut r = strangers();
        run(&s, &mut r, "lodos");
        assert_eq!(ids(&r), ["1", "2", "3"]);
    }

    fn artist(id: &str, name: &str) -> ArtistSummary {
        ArtistSummary {
            provider: "p".into(),
            id: id.into(),
            name: name.into(),
            thumbnails: vec![],
        }
    }

    #[test]
    fn the_top_result_can_be_an_artist_or_an_album() {
        let s = store();
        let by_mira = || {
            results(&[
                ("1", "Poyraz", "Mira"),
                ("2", "Uçurtma", "Mira"),
                ("3", "Mira", "Yabancı"),
            ])
        };
        let mut r = by_mira();
        r.artists = vec![artist("x", "Miray"), artist("m", "Mira")];
        assert_eq!(run(&s, &mut r, "mira"), TopKind::Artist);
        assert_eq!(r.artists[0].id, "m");
        // Mostly songs of that title: a song is meant.
        let mut r = strangers();
        r.artists = vec![artist("l", "Lodos")];
        assert_eq!(run(&s, &mut r, "lodos"), TopKind::Song);
        // Unless that artist is one the user opened for these words.
        remember_opened(&s, "lodos", ChoiceKind::Artist, "l").unwrap();
        assert_eq!(run(&s, &mut r, "lodos"), TopKind::Artist);

        let mut r = results(&[("1", "Karma Karışık", "Yabancı")]);
        r.albums = vec![AlbumSummary {
            provider: "p".into(),
            id: "al".into(),
            title: "Karma".into(),
            artists: vec![],
            year: None,
            thumbnails: vec![],
            kind: None,
        }];
        assert_eq!(run(&s, &mut r, "karma"), TopKind::Album);
    }

    #[test]
    fn same_named_artists_are_ordered_by_listening() {
        let s = store();
        for i in 0..4 {
            s.record_play(&track(&format!("h{i}"), "h", "Mira"), NOW_MS / 1000)
                .unwrap();
        }
        let mut r = results(&[]);
        r.artists = vec![
            artist("other", "Mira"),
            artist("ch-Mira", "Mira"),
            artist("z", "Mira Solen"),
        ];
        run(&s, &mut r, "mira");
        let order: Vec<_> = r.artists.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(order, ["ch-Mira", "other", "z"]);
    }

    #[test]
    fn the_setting_turns_all_of_it_off() {
        let s = store();
        s.like(&track("mine", "Lodos", "Mira")).unwrap();
        s.set(SEARCH_PERSONALIZE_KEY, &false).unwrap();
        let mut r = strangers();
        let before = r.clone();
        assert_eq!(run(&s, &mut r, "lodos"), TopKind::Song);
        assert_eq!(r, before);
        assert!(library_results(&s, "lodos", NOW_MS).tracks.is_empty());
        remember_song(&s, "lodos", &before.tracks[2]).unwrap();
        assert!(s.search_choices("lodos").unwrap().is_empty());
    }

    #[test]
    fn a_new_user_sees_the_providers_order() {
        let s = store();
        let mut r = strangers();
        let before = r.clone();
        run(&s, &mut r, "lodos");
        assert_eq!(r, before);
        run(&s, &mut r, "?!");
        assert_eq!(r, before);
    }
}
