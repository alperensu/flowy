//! The user's own songs, indexed in memory for search: plays, likes, playlists, downloads and,
//! on the phone, the mirrored library of the paired computer. The index answers "which of my
//! songs match these words" without the network and tells the ranking (`search_rank.rs`) what is
//! known about a provider result. Also the remembered search choices.
//!
//! Freshness: triggers raise a counter per source on every write that matters
//! (`library_revision`, see `schema.rs`), so a change is seen no matter which connection,
//! thread or process made it. A new play is added to the existing index; any other change
//! builds it again. There is one index per database file in the process, whatever the number
//! of [`Store`]s. Everything stays on the device.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use flowy_plugin_api::{AlbumRef, ArtistRef, Track};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;

use crate::lan::split_lan_track_id;
use crate::library::track_from_json;
use crate::search_fold::fold_search;
use crate::search_rank::{self, CHOICE_MIN, Query, Signals, SongText, TextClass};
use crate::taste::{ArtistKey, TasteBuilder, TasteProfile, artist_keys, decay, like_weight};
use crate::{LAN_PROVIDER, LanEntry, OFFLINE_COMPLETE, Store, lan_track_id};

/// Rows with larger JSON are skipped.
const MAX_JSON_BYTES: usize = 16 * 1024;
/// Upper bound on rows read per table.
const MAX_ROWS: usize = 200_000;
/// Upper bound on mirrored rows (likes, list entries and files of all computers together).
const MAX_MIRROR_ROWS: usize = 60_000;
/// Rows read per lock of the connection, so nobody waits for a whole library.
const PAGE_ROWS: usize = 4_000;
/// Most songs one lookup returns; a two-letter query matches thousands, of which a list shows a
/// few dozen. The best readings and, among them, the most used songs stay.
const MAX_FOUND: usize = 400;
/// Weights are relative to the time of the build and drift slowly: a day is close enough.
const REWEIGH_MS: i64 = 24 * 60 * 60 * 1000;
/// Remembered choices kept; the oldest go first.
pub const MAX_SEARCH_CHOICES: usize = 500;
/// Longest remembered query, in characters.
const MAX_CHOICE_QUERY: usize = 200;
/// The only provider a mirrored reference may name, with ids of this length (the same rule as
/// the mirror's own readers).
const REF_PROVIDER: &str = "ytmusic";
const REF_ID_LEN: usize = 11;

// ---- what is read ---------------------------------------------------------------------------

/// The parts of a stored track the index needs.
#[derive(Deserialize)]
struct Lite<'a> {
    #[serde(borrow)]
    title: Cow<'a, str>,
    #[serde(borrow, default)]
    artists: Vec<LiteArtist<'a>>,
    #[serde(borrow, default)]
    album: Option<LiteAlbum<'a>>,
    #[serde(default)]
    duration_ms: Option<u64>,
}

#[derive(Deserialize)]
struct LiteArtist<'a> {
    #[serde(borrow, default)]
    id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    name: Cow<'a, str>,
}

#[derive(Deserialize)]
struct LiteAlbum<'a> {
    #[serde(borrow)]
    name: Cow<'a, str>,
}

/// Where the full track is read from when the song is shown (only its folded text is kept).
#[derive(Debug, Clone)]
enum Loc {
    /// Table and `rowid` of a row with the track JSON.
    Row(&'static str, i64),
    /// A mirrored reference: its short entry JSON.
    Ref(Box<str>),
    /// A file of the paired computer, read from the mirror by its id.
    File,
}

const LIKED: u8 = 1;
const LISTED: u8 = 1 << 1;
/// In a playlist the user keeps out of their taste: findable, but no boost.
const QUIET: u8 = 1 << 2;
const DOWNLOADED: u8 = 1 << 3;
const MIRROR_LIKED: u8 = 1 << 4;
/// In a list of the paired computer, or one of its files.
const MIRRORED: u8 = 1 << 5;
const PLAYED: u8 = 1 << 6;

const SAVED: u8 = LISTED | DOWNLOADED | MIRRORED;
/// What an MCP client can read with its other tools: this device's likes and playlists.
const SHAREABLE: u8 = LIKED | LISTED | QUIET;

/// A table with track JSON: name, what a row means, and the query (columns: key, provider, id,
/// json, time, quiet).
type Table = (&'static str, u8, &'static str);

/// In order of preference: the first one that knows a song provides its text and its track.
const TABLES: [Table; 3] = [
    (
        "liked",
        LIKED,
        "SELECT rowid, provider, id, json, liked_at, 0 FROM liked
         WHERE rowid > ?1 ORDER BY rowid LIMIT ?2",
    ),
    (
        "downloads",
        DOWNLOADED,
        "SELECT rowid, provider, track_id, json, NULL, 0 FROM downloads
         WHERE rowid > ?1 AND state = 'done' ORDER BY rowid LIMIT ?2",
    ),
    (
        "playlist_tracks",
        LISTED,
        "SELECT rowid, provider, id, json, NULL,
                playlist_id IN (SELECT playlist_id FROM playlist_taste_off)
         FROM playlist_tracks WHERE rowid > ?1 ORDER BY rowid LIMIT ?2",
    ),
];
const PLAYS: Table = (
    "plays",
    PLAYED,
    "SELECT seq, provider, id, json, at, 0 FROM plays
     WHERE seq > ?1 AND taste_off = 0 ORDER BY seq LIMIT ?2",
);

// ---- index ----------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct LibSong {
    id: Box<str>,
    text: SongText,
    /// Indices into `artists`.
    artists: Box<[u32]>,
    loc: Loc,
    /// Index into `providers`.
    provider: u8,
    flags: u8,
    blocked: bool,
    /// Decayed plays at the time of the build.
    plays: f32,
}

/// Snapshot of the user's songs, searchable by word.
#[derive(Debug, Clone, Default)]
pub struct SearchLibrary {
    songs: Vec<LibSong>,
    providers: Vec<Box<str>>,
    artists: Vec<ArtistKey>,
    artist_ids: HashMap<ArtistKey, u32>,
    hasher: RandomState,
    /// Hash of provider and id to song.
    ids: HashMap<u64, u32>,
    /// Hash of the folded title to the last song with it; `chain` leads to the others.
    titles: HashMap<u64, u32>,
    chain: Vec<u32>,
    /// Folded words of title, artist and album in order, each with the songs that have it (in
    /// rising order).
    words: Vec<(Box<str>, Vec<u32>)>,
    taste: Arc<TasteProfile>,
    /// Blocked songs (`provider\nid`).
    blocked: HashSet<Box<str>>,
    hidden_ids: HashSet<Box<str>>,
    hidden_names: HashSet<Box<str>>,
}

/// End of a title chain.
const NO_SONG: u32 = u32::MAX;

fn id_key(provider: &str, id: &str) -> Box<str> {
    format!("{provider}\n{id}").into()
}

fn keys_of(t: &Track) -> Vec<ArtistKey> {
    artist_keys(t.artists.iter().map(|a| (a.id.as_deref(), a.name.as_str())))
}

impl SearchLibrary {
    /// Number of distinct songs.
    pub fn len(&self) -> usize {
        self.songs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.songs.is_empty()
    }

    pub fn taste(&self) -> &Arc<TasteProfile> {
        &self.taste
    }

    /// Folded text of a song.
    pub fn text(&self, song: u32) -> &SongText {
        &self.songs[song as usize].text
    }

    /// Provider and id of a song.
    pub fn id(&self, song: u32) -> (&str, &str) {
        let s = &self.songs[song as usize];
        (&self.providers[usize::from(s.provider)], &s.id)
    }

    fn song_of(&self, provider: &str, id: &str) -> Option<u32> {
        let i = *self.ids.get(&self.hasher.hash_one((provider, id)))?;
        (self.id(i) == (provider, id)).then_some(i)
    }

    /// Whether the library has a song under this very id.
    pub fn has(&self, provider: &str, id: &str) -> bool {
        self.song_of(provider, id).is_some()
    }

    /// Whether the user blocked this id from playing.
    pub fn is_blocked(&self, provider: &str, id: &str) -> bool {
        !self.blocked.is_empty() && self.blocked.contains(&id_key(provider, id))
    }

    /// Whether the song is in the likes or a playlist of this device (what MCP clients can
    /// read anyway).
    pub fn is_shareable(&self, song: u32) -> bool {
        self.songs[song as usize].flags & SHAREABLE != 0
    }

    /// Songs with this folded title.
    fn titled(&self, title: &str) -> impl Iterator<Item = u32> + '_ {
        let last = self.titles.get(&self.hasher.hash_one(title)).copied();
        std::iter::successors(last, |i| {
            Some(self.chain[*i as usize]).filter(|n| *n != NO_SONG)
        })
    }

    /// The user's songs that contain every word of the query (or its beginning; with `typos`
    /// also a slightly misspelled one), in no particular order.
    pub fn find(&self, q: &Query, typos: bool) -> Vec<u32> {
        if q.is_empty() || self.songs.is_empty() {
            return Vec::new();
        }
        let blocks = self.songs.len().div_ceil(64);
        let mut all: Option<Vec<u64>> = None;
        let mut hits = vec![0u64; blocks];
        for w in q.index_words() {
            hits.fill(0);
            let mut mark = |songs: &[u32]| {
                for s in songs {
                    hits[*s as usize / 64] |= 1 << (s % 64);
                }
            };
            let prefix = search_rank::is_prefix_long(w);
            let from = self.words.partition_point(|(x, _)| x.as_ref() < w);
            for (x, songs) in &self.words[from..] {
                if x.as_ref() != w && !(prefix && x.starts_with(w)) {
                    break;
                }
                mark(songs);
            }
            if typos {
                for (x, songs) in &self.words {
                    if search_rank::is_typo(w, x) {
                        mark(songs);
                    }
                }
            }
            match &mut all {
                None => all = Some(hits.clone()),
                Some(all) => all.iter_mut().zip(&hits).for_each(|(a, h)| *a &= h),
            }
        }
        let mut all = all.unwrap_or_else(|| vec![0; blocks]);
        // "bir tanem" also finds "Birtanem".
        if let Ok(i) = self
            .words
            .binary_search_by(|(x, _)| x.as_ref().cmp(q.joined()))
        {
            for s in &self.words[i].1 {
                all[*s as usize / 64] |= 1 << (s % 64);
            }
        }
        let mut out = Vec::new();
        for (b, bits) in all.iter().enumerate() {
            let mut bits = *bits;
            while bits != 0 {
                let s = (b * 64) as u32 + bits.trailing_zeros();
                bits &= bits - 1;
                let class = search_rank::text_class(q, self.text(s));
                if class != TextClass::Weak {
                    out.push((class, s));
                }
            }
        }
        if out.len() > MAX_FOUND {
            out.sort_by_cached_key(|(class, s)| {
                let used = self.own_signals(*s).score();
                (*class, std::cmp::Reverse((used * 1000.0) as i64), *s)
            });
            out.truncate(MAX_FOUND);
        }
        out.into_iter().map(|(_, s)| s).collect()
    }

    fn hides(&self, a: &ArtistKey) -> bool {
        a.id.as_ref().is_some_and(|i| self.hidden_ids.contains(i))
            || (!a.name.is_empty() && self.hidden_names.contains(&a.name))
    }

    /// Whether the user hid this artist (by id or by name).
    pub fn is_hidden(&self, id: Option<&str>, name: &str) -> bool {
        artist_keys([(id, name)]).iter().any(|a| self.hides(a))
    }

    /// The user's weight for an artist; 0 when hidden.
    pub fn weight(&self, id: Option<&str>, name: &str) -> f32 {
        artist_keys([(id, name)])
            .iter()
            .filter(|a| !self.hides(a))
            .map(|a| self.taste.weight_of(a))
            .fold(0.0, f32::max)
    }

    /// What the rows of one song say, without its artist and its other ids.
    fn own_signals(&self, song: u32) -> Signals {
        let s = &self.songs[song as usize];
        Signals {
            plays: s.plays,
            liked: s.flags & (LIKED | MIRROR_LIKED) != 0,
            listed: s.flags & (LISTED | MIRRORED) != 0,
            downloaded: s.flags & DOWNLOADED != 0,
            ..Default::default()
        }
    }

    fn signals_with<'a>(
        &self,
        provider: &str,
        id: &str,
        text: &SongText,
        artists: impl Iterator<Item = &'a ArtistKey> + Clone,
    ) -> Signals {
        let mut out = Signals::default();
        if self.is_blocked(provider, id) || artists.clone().any(|a| self.hides(a)) {
            out.muted = true;
            return out;
        }
        out.artist = artists.map(|a| self.taste.weight_of(a)).fold(0.0, f32::max);
        let by_id = self.song_of(provider, id);
        let same = self
            .titled(text.title())
            .filter(|i| Some(*i) != by_id && self.text(*i).same_song(text));
        for i in by_id.into_iter().chain(same) {
            // A blocked copy passes nothing on to the song's other ids.
            if self.songs[i as usize].blocked {
                continue;
            }
            let one = self.own_signals(i);
            out.plays += one.plays;
            out.liked |= one.liked;
            out.listed |= one.listed;
            out.downloaded |= one.downloaded;
        }
        out
    }

    /// What is known about a provider result: its own row and the same song under other ids.
    pub fn signals(&self, track: &Track, text: &SongText) -> Signals {
        self.signals_with(&track.provider, &track.id, text, keys_of(track).iter())
    }

    /// [`SearchLibrary::signals`] of a library song.
    pub fn song_signals(&self, song: u32) -> Signals {
        let s = &self.songs[song as usize];
        let (provider, id) = self.id(song);
        let artists = s.artists.iter().map(|a| &self.artists[*a as usize]);
        self.signals_with(provider, id, &s.text, artists)
    }

    /// How firmly a song is the user's: of several ids of one song the best is shown.
    pub fn keep_order(&self, song: u32) -> impl Ord + use<> {
        let s = &self.songs[song as usize];
        let without = |f: u8| s.flags & f == 0;
        (
            without(DOWNLOADED),
            without(LIKED | MIRROR_LIKED),
            without(LISTED | MIRRORED),
            song,
        )
    }

    // ----- building -----

    fn provider(&mut self, name: &str) -> u8 {
        let at = self.providers.iter().position(|p| p.as_ref() == name);
        at.unwrap_or_else(|| {
            self.providers.push(name.into());
            self.providers.len() - 1
        }) as u8
    }

    fn intern(&mut self, artists: Vec<ArtistKey>) -> Box<[u32]> {
        let known = &mut self.artists;
        let ids = &mut self.artist_ids;
        artists
            .into_iter()
            .map(|a| {
                *ids.entry(a).or_insert_with_key(|a| {
                    known.push(a.clone());
                    known.len() as u32 - 1
                })
            })
            .collect()
    }

    fn insert(
        &mut self,
        provider: &str,
        id: &str,
        text: SongText,
        artists: Vec<ArtistKey>,
        loc: Loc,
    ) -> u32 {
        let i = self.songs.len() as u32;
        let song = LibSong {
            id: id.into(),
            text,
            artists: self.intern(artists),
            loc,
            provider: self.provider(provider),
            flags: 0,
            blocked: self.is_blocked(provider, id),
            plays: 0.0,
        };
        self.ids.insert(self.hasher.hash_one((provider, id)), i);
        let title = self.hasher.hash_one(song.text.title());
        self.chain
            .push(self.titles.insert(title, i).unwrap_or(NO_SONG));
        self.songs.push(song);
        i
    }

    fn insert_track(&mut self, t: &Track, loc: impl FnOnce() -> Loc) -> u32 {
        match self.song_of(&t.provider, &t.id) {
            Some(i) => i,
            None => self.insert(&t.provider, &t.id, SongText::of(t), keys_of(t), loc()),
        }
    }

    /// Notes one row about a song. The taste follows, except for blocked songs.
    fn note(&mut self, song: u32, flag: u8, age_ms: Option<i64>, taste: &mut impl TasteSink) {
        let s = &mut self.songs[song as usize];
        let before = s.flags;
        s.flags |= flag;
        let mut played = 0.0;
        if flag == PLAYED {
            played = decay(age_ms.unwrap_or(i64::MAX));
            s.plays += played as f32;
        }
        if s.blocked {
            return;
        }
        let artists = s.artists.iter().map(|a| &self.artists[*a as usize]);
        let liked = LIKED | MIRROR_LIKED;
        if flag == PLAYED {
            taste.heard(artists, played);
        } else if flag & liked != 0 && before & liked == 0 {
            taste.heard(artists, like_weight(age_ms));
        } else if flag & SAVED != 0 && before & SAVED == 0 {
            taste.kept(artists);
        }
    }

    /// Adds the words of the songs from `from` on to the sorted word list.
    fn index_words(&mut self, from: usize) {
        let mut fresh: HashMap<Cow<'_, str>, Vec<u32>> = HashMap::new();
        for (i, s) in self.songs.iter().enumerate().skip(from) {
            let i = i as u32;
            let mut add = |w: Cow<'_, str>| {
                if let Some(list) = fresh.get_mut(w.as_ref()) {
                    if list.last() != Some(&i) {
                        list.push(i);
                    }
                } else {
                    fresh.insert(Cow::Owned(w.into_owned()), vec![i]);
                }
            };
            for w in s.text.words() {
                add(Cow::Borrowed(w));
            }
            if s.text.title().contains(' ') {
                add(Cow::Owned(s.text.title_joined()));
            }
        }
        if from > 0 {
            for (w, songs) in fresh {
                match self
                    .words
                    .binary_search_by(|(x, _)| x.as_ref().cmp(w.as_ref()))
                {
                    Ok(at) => self.words[at].1.extend(songs),
                    Err(at) => self.words.insert(at, (w.into(), songs)),
                }
            }
            return;
        }
        self.words = fresh
            .into_iter()
            .map(|(w, mut songs)| {
                songs.shrink_to_fit();
                (w.into(), songs)
            })
            .collect();
        self.words.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    }
}

/// Where the meaning of the rows for the taste goes: a profile being built, or the existing one
/// after a play.
trait TasteSink {
    /// Plays or a like, as a number of plays.
    fn heard<'a>(&mut self, artists: impl Iterator<Item = &'a ArtistKey>, weight: f64);
    fn kept<'a>(&mut self, artists: impl Iterator<Item = &'a ArtistKey>);
}

impl TasteSink for TasteBuilder {
    fn heard<'a>(&mut self, artists: impl Iterator<Item = &'a ArtistKey>, weight: f64) {
        self.add(artists, weight);
    }

    fn kept<'a>(&mut self, artists: impl Iterator<Item = &'a ArtistKey>) {
        self.add_saved(artists);
    }
}

impl TasteSink for TasteProfile {
    fn heard<'a>(&mut self, artists: impl Iterator<Item = &'a ArtistKey>, weight: f64) {
        self.add_play(artists, weight as f32);
    }

    /// Lists and downloads change the revision: the profile is then built again.
    fn kept<'a>(&mut self, _artists: impl Iterator<Item = &'a ArtistKey>) {}
}

// ---- cache ----------------------------------------------------------------------------------

#[derive(Default)]
struct Cached {
    /// `library_revision` the library was built from.
    revision: Vec<i64>,
    /// Newest play it contains.
    last_play: i64,
    built_at: i64,
    library: Option<Arc<SearchLibrary>>,
}

/// The index of one database, shared by every store of the process that opened it. The lock is
/// held while it is read, so concurrent searches wait for one reader instead of all reading.
#[derive(Default)]
pub(crate) struct SearchCache(Mutex<Cached>);

/// The cache of a database file: the same one for every store of the process.
pub(crate) fn shared_cache(path: Option<PathBuf>) -> Arc<SearchCache> {
    static CACHES: OnceLock<Mutex<HashMap<PathBuf, Weak<SearchCache>>>> = OnceLock::new();
    let Some(path) = path else {
        return Arc::default();
    };
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let mut caches = CACHES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(cache) = caches.get(&path).and_then(Weak::upgrade) {
        return cache;
    }
    caches.retain(|_, c| c.strong_count() > 0);
    let cache = Arc::<SearchCache>::default();
    caches.insert(path, Arc::downgrade(&cache));
    cache
}

impl Store {
    /// The user's songs at `now_ms` (unix milliseconds). Best-effort: on a database error an
    /// empty library is returned (a search never fails because of it) and the next call tries
    /// again. Reads the database: not for the UI thread.
    pub fn search_library(&self, now_ms: i64) -> Arc<SearchLibrary> {
        let mut c = self.search.0.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh_library(&mut c, now_ms).unwrap_or_else(|_| {
            *c = Cached::default();
            Arc::default()
        })
    }

    /// Gives the memory of the index back (personal search was switched off).
    pub fn release_search_library(&self) {
        *self.search.0.lock().unwrap_or_else(|e| e.into_inner()) = Cached::default();
    }

    /// Counters of the sources and the newest play.
    fn library_state(&self) -> anyhow::Result<(Vec<i64>, i64)> {
        let conn = self.conn();
        let revision = conn
            .prepare_cached("SELECT n FROM library_revision ORDER BY source")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let last = conn
            .prepare_cached("SELECT COALESCE(MAX(seq), 0) FROM plays")?
            .query_row([], |r| r.get(0))?;
        Ok((revision, last))
    }

    fn refresh_library(&self, c: &mut Cached, now_ms: i64) -> anyhow::Result<Arc<SearchLibrary>> {
        // Read before the rows: a change in between is seen by the next call.
        let (revision, last_play) = self.library_state()?;
        if let Some(lib) = &mut c.library
            && c.revision == revision
            && last_play >= c.last_play
            && now_ms.saturating_sub(c.built_at).abs() < REWEIGH_MS
        {
            if last_play > c.last_play {
                // Copied only when a search still holds the previous state.
                let lib = Arc::make_mut(lib);
                let known = lib.songs.len();
                let mut taste = std::mem::take(&mut lib.taste);
                let profile = Arc::make_mut(&mut taste);
                c.last_play = self.read_table(lib, profile, &PLAYS, c.last_play, c.built_at)?;
                lib.taste = taste;
                if lib.songs.len() > known {
                    lib.index_words(known);
                }
            }
            return Ok(Arc::clone(lib));
        }
        // The old index goes first: a phone should not hold two.
        *c = Cached::default();
        let mut lib = self.muted_library()?;
        let mut taste = TasteBuilder::default();
        for table in &TABLES {
            self.read_table(&mut lib, &mut taste, table, i64::MIN, now_ms)?;
        }
        self.read_mirror(&mut lib, &mut taste)?;
        let last_play = self.read_table(&mut lib, &mut taste, &PLAYS, i64::MIN, now_ms)?;
        lib.taste = Arc::new(taste.finish());
        lib.songs.shrink_to_fit();
        lib.chain.shrink_to_fit();
        lib.index_words(0);
        let lib = Arc::new(lib);
        *c = Cached {
            revision,
            last_play: last_play.max(0),
            built_at: now_ms,
            library: Some(Arc::clone(&lib)),
        };
        Ok(lib)
    }

    /// An empty library that knows the hidden artists and blocked songs (both lists are short).
    fn muted_library(&self) -> anyhow::Result<SearchLibrary> {
        let mut lib = SearchLibrary::default();
        for h in self.hidden_artists()? {
            lib.hidden_names.insert(fold_search(&h.name).into());
            lib.hidden_ids.extend(h.id.map(Box::<str>::from));
        }
        let conn = self.conn();
        let mut stmt =
            conn.prepare_cached("SELECT provider || char(10) || id FROM blocked_tracks")?;
        lib.blocked = stmt
            .query_map([], |r| Ok(r.get::<_, String>(0)?.into()))?
            .collect::<Result<_, _>>()?;
        Ok(lib)
    }

    /// Adds the rows of one table after `after`, in pages; returns the last key read.
    fn read_table(
        &self,
        lib: &mut SearchLibrary,
        taste: &mut impl TasteSink,
        &(table, meaning, sql): &Table,
        mut after: i64,
        now_ms: i64,
    ) -> anyhow::Result<i64> {
        let mut total = 0;
        loop {
            let conn = self.conn();
            let mut stmt = conn.prepare_cached(sql)?;
            let mut rows = stmt.query(params![after, PAGE_ROWS as i64])?;
            let mut read = 0;
            while let Some(r) = rows.next()? {
                read += 1;
                after = r.get(0)?;
                let (Ok(provider), Ok(id), Ok(json)) = (
                    r.get_ref(1)?.as_str(),
                    r.get_ref(2)?.as_str(),
                    r.get_ref(3)?.as_str(),
                ) else {
                    continue;
                };
                // Known songs are not parsed again: all their rows share one text.
                let song = match lib.song_of(provider, id) {
                    Some(i) => i,
                    None => {
                        let Some((text, artists)) = read_json(json) else {
                            continue;
                        };
                        lib.insert(provider, id, text, artists, Loc::Row(table, after))
                    }
                };
                let flag = if r.get(5)? { QUIET } else { meaning };
                let at: Option<i64> = r.get(4)?;
                let age = at.map(|at| now_ms.saturating_sub(at.saturating_mul(1000)));
                lib.note(song, flag, age, taste);
            }
            total += read;
            if read < PAGE_ROWS || total >= MAX_ROWS {
                return Ok(after);
            }
        }
    }

    /// Adds the paired computers' library as this device shows it (pending edits included).
    fn read_mirror(&self, lib: &mut SearchLibrary, taste: &mut TasteBuilder) -> anyhow::Result<()> {
        let mut left = MAX_MIRROR_ROWS;
        for host in self.lan_hosts()? {
            let host = host.host_id;
            let mut lists = vec![(MIRROR_LIKED, self.lan_mirror_likes_head(&host, left)?)];
            left -= lists[0].1.len().min(left);
            for list in self.lan_effective_playlists_uncounted(&host)?.0 {
                if left == 0 {
                    break;
                }
                let rows = self.lan_mirror_playlist_entries_head(&host, &list.playlist_id, left)?;
                left -= rows.len().min(left);
                lists.push((MIRRORED, rows));
            }
            let mut after: Option<String> = None;
            while left > 0 {
                let page = self.lan_mirror_tracks(&host, after.as_deref(), PAGE_ROWS.min(left))?;
                let done = page.len() < PAGE_ROWS;
                left -= page.len();
                after = page.last().map(|t| t.track_id.clone());
                for t in page {
                    let song = lib.insert_track(&t.to_track(&host), || Loc::File);
                    lib.note(song, MIRRORED, None, taste);
                }
                if done {
                    break;
                }
            }
            for (flag, rows) in lists {
                for json in rows {
                    let song = match serde_json::from_str::<LanEntry>(&json) {
                        // Files are known by now; an entry of an unknown one is skipped.
                        Ok(LanEntry::Local { track_id }) => {
                            lib.song_of(LAN_PROVIDER, &lan_track_id(&host, &track_id))
                        }
                        Ok(entry @ LanEntry::Ref { .. }) => {
                            ref_track(entry).map(|t| lib.insert_track(&t, || Loc::Ref(json.into())))
                        }
                        Err(_) => None,
                    };
                    if let Some(song) = song {
                        lib.note(song, flag, None, taste);
                    }
                }
            }
        }
        for r in self.lan_offline_list(None)?.into_iter().take(left) {
            if r.state == OFFLINE_COMPLETE {
                let song = lib.insert_track(&offline_track(r), || Loc::File);
                lib.note(song, DOWNLOADED, None, taste);
            }
        }
        Ok(())
    }

    /// The full track of a library song; `None` when it is gone since the snapshot.
    pub fn search_library_track(&self, lib: &SearchLibrary, song: u32) -> Option<Track> {
        let s = lib.songs.get(song as usize)?;
        let (provider, id) = lib.id(song);
        let track = match &s.loc {
            Loc::Ref(json) => ref_track(serde_json::from_str(json).ok()?)?,
            Loc::File => {
                let (host, file) = split_lan_track_id(id)?;
                match self.lan_mirror_track(host, file).ok().flatten() {
                    Some(t) => t.to_track(host),
                    None => offline_track(self.lan_offline_get(host, file).ok().flatten()?),
                }
            }
            // `rowid` is the name of the key of all these tables.
            Loc::Row(table, key) => self
                .conn()
                .prepare_cached(&format!("SELECT json FROM {table} WHERE rowid = ?1"))
                .and_then(|mut st| {
                    st.query_row([key], |r| track_from_json(r.get(0)?))
                        .optional()
                })
                .ok()
                .flatten()?,
        };
        (track.provider == provider && track.id == id).then_some(track)
    }
}

fn read_json(json: &str) -> Option<(SongText, Vec<ArtistKey>)> {
    if json.len() > MAX_JSON_BYTES {
        return None;
    }
    let t: Lite = serde_json::from_str(json).ok()?;
    let text = SongText::new(
        &t.title,
        t.artists.iter().map(|a| a.name.as_ref()),
        t.album.as_ref().map(|a| a.name.as_ref()),
        t.duration_ms,
    );
    let artists = artist_keys(t.artists.iter().map(|a| (a.id.as_deref(), a.name.as_ref())));
    Some((text, artists))
}

fn offline_track(r: crate::LanOfflineRow) -> Track {
    plain_track(
        LAN_PROVIDER.to_string(),
        lan_track_id(&r.host_id, &r.track_id),
        r.title,
        r.artists,
        r.album,
        r.duration_ms,
    )
}

fn plain_track(
    provider: String,
    id: String,
    title: String,
    artists: Vec<String>,
    album: Option<String>,
    duration_ms: Option<u64>,
) -> Track {
    Track {
        provider,
        id,
        title,
        artists: artists
            .into_iter()
            .map(|name| ArtistRef { id: None, name })
            .collect(),
        album: album.map(|name| AlbumRef {
            id: String::new(),
            name,
        }),
        duration_ms,
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

/// The track of a mirrored reference, when this device may play it.
fn ref_track(entry: LanEntry) -> Option<Track> {
    let LanEntry::Ref {
        provider,
        id,
        title,
        artists,
        album,
        duration_ms,
    } = entry
    else {
        return None;
    };
    let ok = provider == REF_PROVIDER
        && id.len() == REF_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    ok.then(|| plain_track(provider, id, title, artists, album, duration_ms))
}

// ---- remembered choices ---------------------------------------------------------------------

/// What kind of result was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChoiceKind {
    Song,
    Artist,
    Album,
    Playlist,
}

impl ChoiceKind {
    fn as_str(self) -> &'static str {
        match self {
            ChoiceKind::Song => "song",
            ChoiceKind::Artist => "artist",
            ChoiceKind::Album => "album",
            ChoiceKind::Playlist => "playlist",
        }
    }
}

/// A result the user picked for a query.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchChoice {
    pub kind: ChoiceKind,
    pub provider: String,
    pub id: String,
    /// [`SongText::identity`] of a song (the same song under another id is the same choice).
    pub song: String,
    /// How often, faded with time.
    pub weight: f32,
}

/// Key of a remembered query: folded, bounded.
pub(crate) fn choice_query(q: &str) -> String {
    fold_search(q).chars().take(MAX_CHOICE_QUERY).collect()
}

impl Store {
    /// Remembers that `id` was picked for `query`. Other picks of the same query lose half
    /// their weight, so a changed mind is learned after one or two searches. The caller must
    /// not call this in a private session.
    pub fn record_search_choice(
        &self,
        query: &str,
        kind: ChoiceKind,
        provider: &str,
        id: &str,
        song: &str,
    ) -> anyhow::Result<()> {
        let q = choice_query(query);
        if q.is_empty() || id.is_empty() {
            return Ok(());
        }
        let now = self.now();
        let before = self
            .search_choices(query)?
            .into_iter()
            .filter(|c| {
                c.kind == kind
                    && ((c.provider == provider && c.id == id)
                        || (!song.is_empty() && c.song == song))
            })
            .map(|c| c.weight)
            .fold(0.0, f32::max);
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE search_choices SET weight = weight * 0.5 WHERE q = ?1",
            params![q],
        )?;
        tx.execute(
            "INSERT INTO search_choices (q, kind, provider, id, song, weight, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(q, kind, provider, id)
             DO UPDATE SET song = excluded.song, weight = excluded.weight, at = excluded.at",
            params![
                q,
                kind.as_str(),
                provider,
                id,
                song,
                f64::from(before) + 1.0,
                now
            ],
        )?;
        tx.execute(
            "DELETE FROM search_choices WHERE (q, kind, provider, id) IN (
                 SELECT q, kind, provider, id FROM search_choices
                 ORDER BY at DESC, weight DESC LIMIT -1 OFFSET ?1)",
            params![MAX_SEARCH_CHOICES as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// What was picked for this query before, faded picks left out.
    pub fn search_choices(&self, query: &str) -> anyhow::Result<Vec<SearchChoice>> {
        let now = self.now();
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT kind, provider, id, song, weight, at FROM search_choices WHERE q = ?1",
        )?;
        let rows = stmt.query_map(params![choice_query(query)], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get::<_, f64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (kind, provider, id, song, weight, at) = row?;
            let kind = match kind.as_str() {
                "song" => ChoiceKind::Song,
                "artist" => ChoiceKind::Artist,
                "album" => ChoiceKind::Album,
                "playlist" => ChoiceKind::Playlist,
                _ => continue,
            };
            let weight = (weight * decay(now.saturating_sub(at).saturating_mul(1000))) as f32;
            if weight >= CHOICE_MIN {
                out.push(SearchChoice {
                    kind,
                    provider,
                    id,
                    song,
                    weight,
                });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    const NOW: i64 = 1_800_000_000;
    const NOW_MS: i64 = NOW * 1000;
    const DAY: i64 = 86_400;

    fn track(id: &str, title: &str, artist: &str) -> Track {
        plain_track(
            "p".into(),
            id.into(),
            title.into(),
            vec![artist.into()],
            None,
            None,
        )
    }

    fn found(s: &Store, q: &str, typos: bool) -> Vec<String> {
        let lib = s.search_library(NOW_MS);
        let mut ids: Vec<String> = lib
            .find(&Query::new(q), typos)
            .into_iter()
            .map(|i| lib.id(i).1.to_string())
            .collect();
        ids.sort();
        ids
    }

    #[test]
    fn every_source_is_searchable_and_changes_show_at_once() {
        let s = Store::open_in_memory().unwrap();
        assert!(s.search_library(NOW_MS).is_empty());
        s.like(&track("liked", "Lodos", "Mira Solen")).unwrap();
        s.record_play(&track("played", "Lodos Vakti", "Arda Velin"), NOW)
            .unwrap();
        let list = s.create_playlist("Yol", None).unwrap();
        s.add_to_playlist(list, &[track("listed", "Uçurtma", "Lodos Üçlüsü")])
            .unwrap();
        let down = track("down", "Eski Lodos", "Deniz Kor");
        s.download_enqueue(&down).unwrap();
        assert_eq!(found(&s, "lodos", false), ["liked", "listed", "played"]);
        s.download_claim_next().unwrap();
        s.audio_cache_register("stem", "p", "down", "m4a", 1, None)
            .unwrap();
        s.download_finish("p", "down", "stem", 1).unwrap();
        assert_eq!(
            found(&s, "lodos", false),
            ["down", "liked", "listed", "played"]
        );
        let lib = s.search_library(NOW_MS);
        for i in lib.find(&Query::new("lodos"), false) {
            let t = s.search_library_track(&lib, i).unwrap();
            assert_eq!(t.id, lib.id(i).1);
        }
        s.unlike("p", "liked").unwrap();
        s.delete_playlist(list).unwrap();
        s.clear_history().unwrap();
        assert_eq!(found(&s, "lodos", false), ["down"]);
    }

    #[test]
    fn turkish_letters_beginnings_and_typos() {
        let s = Store::open_in_memory().unwrap();
        s.like(&track("a", "Şımarık Çığlık", "İnci Gür")).unwrap();
        s.like(&track("b", "Bir Tanem", "Ozan")).unwrap();
        for q in ["simarik ciglik", "ŞIMARIK", "sim", "cig inci", "inci gür"] {
            assert_eq!(found(&s, q, false), ["a"], "{q}");
        }
        assert_eq!(found(&s, "birtanem", false), ["b"]);
        assert!(found(&s, "simarki", false).is_empty());
        assert_eq!(found(&s, "simarki", true), ["a"]);
        assert!(found(&s, "simarik ozan", true).is_empty());
        assert!(found(&s, "", true).is_empty());
    }

    #[test]
    fn a_very_short_query_keeps_the_best_readings_and_most_used_songs() {
        let s = Store::open_in_memory().unwrap();
        let list = s.create_playlist("Yol", None).unwrap();
        let many: Vec<Track> = (0..MAX_FOUND + 100)
            .map(|i| track(&format!("t{i}"), &format!("Kar {i}"), "Umay"))
            .collect();
        s.add_to_playlist(list, &many).unwrap();
        s.like(&many[MAX_FOUND + 50]).unwrap();
        s.add_to_playlist(list, &[track("full", "Ka", "Mira")])
            .unwrap();
        let ids = found(&s, "ka", false);
        assert_eq!(ids.len(), MAX_FOUND);
        assert!(ids.contains(&"full".to_string()));
        assert!(ids.contains(&format!("t{}", MAX_FOUND + 50)));
    }

    #[test]
    fn signals_join_the_ids_of_one_song_and_mute_blocked_ones() {
        let s = Store::open_in_memory().unwrap();
        s.like(&track("a", "Lodos", "Mira")).unwrap();
        s.record_play(&track("b", "Lodos (Official Video)", "Mira"), NOW)
            .unwrap();
        let lib = s.search_library(NOW_MS);
        let of = |lib: &SearchLibrary, t: &Track| lib.signals(t, &SongText::of(t));
        let other = of(&lib, &track("c", "Lodos", "Mira"));
        assert!(other.liked && other.plays > 0.9 && other.artist > 1.0);
        let live = of(&lib, &track("d", "Lodos (Canlı)", "Mira"));
        assert!(!live.liked && live.plays == 0.0 && live.artist > 1.0);
        s.block_track(&track("a", "Lodos", "Mira")).unwrap();
        let lib = s.search_library(NOW_MS);
        assert!(of(&lib, &track("a", "Lodos", "Mira")).muted);
        // The blocked copy passes nothing on; the other id keeps its own play.
        let other = of(&lib, &track("c", "Lodos", "Mira"));
        assert!(!other.muted && !other.liked);
        assert!(other.plays > 0.9 && other.artist < 1.5, "{other:?}");
        s.hide_artist(None, "Mira").unwrap();
        let lib = s.search_library(NOW_MS);
        assert!(of(&lib, &track("c", "Lodos", "Mira")).muted);
        assert_eq!(lib.weight(None, "mira"), 0.0);
    }

    #[test]
    fn the_mirrored_computer_counts_as_the_users_library() {
        use crate::{LanHostRecord, MirrorTrack};
        const HOST: &str = "11111111-1111-4111-8111-111111111111";
        const FILE: &str = "33333333-3333-4333-8333-333333333333";
        let s = Store::open_in_memory().unwrap();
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
        let reference = |provider: &str, id: &str, title: &str| {
            serde_json::to_string(&LanEntry::Ref {
                provider: provider.into(),
                id: id.into(),
                title: title.into(),
                artists: vec!["Mira".into()],
                album: None,
                duration_ms: None,
            })
            .unwrap()
        };
        let snap = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_tracks(
            HOST,
            snap,
            &[MirrorTrack {
                track_id: FILE.into(),
                title: "Lodos Kaydı".into(),
                artists: vec!["Umay".into()],
                album: None,
                duration_ms: None,
                container: "mp3".into(),
                size_bytes: 1,
                media_rev: "r".into(),
                has_cover: false,
            }],
        )
        .unwrap();
        s.lan_mirror_put_like(HOST, snap, 0, &reference("ytmusic", "abcdefghijk", "Lodos"))
            .unwrap();
        s.lan_mirror_put_like(HOST, snap, 1, &reference("ytmusic", "../kotu", "Lodos"))
            .unwrap();
        s.lan_mirror_put_like(HOST, snap, 2, "bozuk").unwrap();
        s.lan_mirror_put_playlist(
            HOST,
            snap,
            &crate::MirrorPlaylist {
                playlist_id: "P".into(),
                name: "Yol".into(),
                track_count: 1,
            },
        )
        .unwrap();
        s.lan_mirror_put_entry(
            HOST,
            snap,
            "P",
            0,
            &reference("ytmusic", "lmnopqrstuv", "Eski Lodos"),
        )
        .unwrap();
        assert!(found(&s, "lodos", false).is_empty(), "etkin değil");
        s.lan_mirror_activate(HOST, snap, 1, "d").unwrap();
        let file = lan_track_id(HOST, FILE);
        let mut want = vec!["abcdefghijk".to_string(), "lmnopqrstuv".into(), file];
        want.sort();
        assert_eq!(found(&s, "lodos", false), want);
        let lib = s.search_library(NOW_MS);
        let liked = lib.find(&Query::new("lodos mira"), false)[0];
        assert!(lib.song_signals(liked).liked);
        assert_eq!(s.search_library_track(&lib, liked).unwrap().title, "Lodos");
        assert!(lib.weight(None, "Mira") > 1.0);
    }

    #[test]
    fn an_excluded_list_is_searchable_without_a_boost() {
        let s = Store::open_in_memory().unwrap();
        let list = s.create_playlist("Uyku", None).unwrap();
        s.add_to_playlist(list, &[track("a", "Yağmur Sesi", "Doğa")])
            .unwrap();
        assert!(s.search_library(NOW_MS).song_signals(0).listed);
        s.set_playlist_taste_off(list, true).unwrap();
        let lib = s.search_library(NOW_MS);
        assert_eq!(lib.song_signals(0), Signals::default());
        assert_eq!(found(&s, "yagmur", false), ["a"]);
    }

    #[test]
    fn an_unchanged_library_is_shared_and_other_connections_are_seen() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("flowy.db")).unwrap();
        s.like(&track("a", "Lodos", "Mira")).unwrap();
        let first = s.search_library(NOW_MS);
        assert!(Arc::ptr_eq(&first, &s.search_library(NOW_MS + 1000)));
        let other = s.reopen().unwrap();
        other.like(&track("b", "Lodos", "Arda")).unwrap();
        assert_eq!(found(&s, "lodos", false), ["a", "b"]);
        assert!(Arc::ptr_eq(
            &s.search_library(NOW_MS),
            &other.search_library(NOW_MS)
        ));
        let third = Store::open(&dir.path().join("flowy.db")).unwrap();
        assert!(Arc::ptr_eq(&s.search, &third.search));
    }

    #[test]
    fn a_refresh_that_fails_halfway_is_repeated_by_the_next_search() {
        let s = Store::open_in_memory().unwrap();
        s.like(&track("a", "Lodos", "Mira")).unwrap();
        assert_eq!(found(&s, "lodos", false), ["a"]);
        s.like(&track("b", "Lodos", "Umay")).unwrap();
        let rename = |from: &str, to: &str| {
            s.conn()
                .execute_batch(&format!("ALTER TABLE {from} RENAME TO {to}"))
                .unwrap()
        };
        // Likes are read before the downloads, whose table is gone for a moment.
        rename("downloads", "downloads_away");
        assert!(found(&s, "lodos", false).is_empty());
        rename("downloads_away", "downloads");
        assert_eq!(found(&s, "lodos", false), ["a", "b"]);
    }

    /// The counts, largest and summed keys of the tables stay the same in these edits.
    #[test]
    fn a_song_that_takes_the_place_of_another_is_seen() {
        let s = Store::open_in_memory().unwrap();
        let list = s.create_playlist("Yol", None).unwrap();
        s.add_to_playlist(
            list,
            &[track("a", "Fener", "Mira"), track("b", "Lodos", "Mira")],
        )
        .unwrap();
        assert_eq!(found(&s, "lodos", false), ["b"]);
        s.remove_from_playlist(list, 1).unwrap();
        s.add_to_playlist(list, &[track("c", "Poyraz", "Mira")])
            .unwrap();
        assert!(found(&s, "lodos", false).is_empty());
        assert_eq!(found(&s, "poyraz", false), ["c"]);

        let download = |id: &str, title: &str| {
            s.download_enqueue(&track(id, title, "Umay")).unwrap();
            s.download_claim_next().unwrap();
            s.audio_cache_register(id, "p", id, "m4a", 1, None).unwrap();
            s.download_finish("p", id, id, 1).unwrap();
        };
        download("d", "Kelebek");
        assert_eq!(found(&s, "kelebek", false), ["d"]);
        s.download_remove("p", "d").unwrap();
        download("e", "Yankı");
        assert!(found(&s, "kelebek", false).is_empty());
        assert_eq!(found(&s, "yanki", false), ["e"]);
        // A deleted list takes its rows along (foreign key).
        s.delete_playlist(list).unwrap();
        assert!(found(&s, "poyraz", false).is_empty());
    }

    #[test]
    fn a_play_is_added_to_the_index_and_equals_a_fresh_build() {
        let s = Store::open_in_memory().unwrap();
        s.like(&track("a", "Lodos", "Mira")).unwrap();
        s.record_play(&track("a", "Lodos", "Mira"), NOW - DAY)
            .unwrap();
        let revision = || s.library_state().unwrap().0;
        s.search_library(NOW_MS);
        let before = revision();
        s.record_play(&track("a", "Lodos", "Mira"), NOW).unwrap();
        s.record_play(&track("n", "Kara Lodos", "Umay"), NOW)
            .unwrap();
        assert_eq!(revision(), before, "a play does not ask for a new build");
        assert_eq!(found(&s, "lodos", false), ["a", "n"]);
        assert_eq!(found(&s, "karalodos", false), ["n"]);
        let grown = s.search_library(NOW_MS);
        s.release_search_library();
        let built = s.search_library(NOW_MS);
        assert!(!Arc::ptr_eq(&grown, &built));
        for id in ["a", "n"] {
            let of = |l: &SearchLibrary| l.song_signals(l.song_of("p", id).unwrap());
            let (g, b) = (of(&grown), of(&built));
            assert!((g.plays - b.plays).abs() < 1e-3, "{g:?} {b:?}");
            assert!((g.artist - b.artist).abs() < 1e-3, "{g:?} {b:?}");
            assert_eq!(g.liked, b.liked);
        }
        // Removing a play is a change.
        s.clear_history().unwrap();
        assert_eq!(found(&s, "lodos", false), ["a"]);
    }

    #[test]
    fn trimming_the_oldest_plays_is_not_a_change() {
        let s = Store::open_in_memory().unwrap();
        s.conn()
            .execute(
                "INSERT INTO plays (seq, provider, id, json, at) VALUES (1, 'p', 'old', '{}', 1)",
                [],
            )
            .unwrap();
        s.conn()
            .execute(
                "INSERT INTO plays (seq, provider, id, json, at) VALUES (?1, 'p', 'x', '{}', 1)",
                [crate::history::MAX_PLAYS],
            )
            .unwrap();
        let before = s.library_state().unwrap().0;
        s.record_play(&track("a", "Lodos", "Mira"), NOW).unwrap();
        let left: i64 = s
            .conn()
            .query_row("SELECT COUNT(*) FROM plays", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 2, "the oldest row was trimmed");
        assert_eq!(s.library_state().unwrap().0, before);
        s.remove_play(crate::history::MAX_PLAYS + 1).unwrap();
        assert_ne!(s.library_state().unwrap().0, before);
    }

    #[test]
    fn a_play_outside_the_taste_does_not_refresh_every_search() {
        let s = Store::open_in_memory().unwrap();
        s.record_play(&track("a", "Lodos", "Mira"), NOW).unwrap();
        s.record_play_with(&track("b", "Lodos", "Umay"), NOW, true)
            .unwrap();
        let first = s.search_library(NOW_MS);
        for _ in 0..3 {
            assert!(Arc::ptr_eq(&first, &s.search_library(NOW_MS)));
        }
    }

    #[test]
    fn a_play_during_a_search_never_copies_the_index() {
        let s = Store::open_in_memory().unwrap();
        s.like(&track("a", "Lodos", "Mira")).unwrap();
        let held = s.search_library(NOW_MS);
        s.record_play(&track("b", "Lodos", "Umay"), NOW).unwrap();
        // While a search holds the index the play waits; the next one sees it.
        assert!(Arc::ptr_eq(&held, &s.search_library(NOW_MS)));
        drop(held);
        assert_eq!(found(&s, "lodos", false), ["a", "b"]);
    }

    #[test]
    fn switching_off_and_reading_the_taste_do_not_wait_for_a_build() {
        let s = Store::open_in_memory().unwrap();
        s.like(&track("a", "Lodos", "Mira")).unwrap();
        // The build stands still in the middle: the connection is taken.
        let conn = s.conn();
        let builder = {
            let s = s.clone();
            std::thread::spawn(move || s.search_library(NOW_MS).len())
        };
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (tx, rx) = std::sync::mpsc::channel();
        let other = s.clone();
        std::thread::spawn(move || {
            other.release_search_library();
            other.taste_profile(NOW_MS);
            tx.send(()).unwrap();
        });
        let waited = rx.recv_timeout(std::time::Duration::from_secs(3)).is_err();
        drop(conn);
        builder.join().unwrap();
        assert!(!waited, "bekledi");
        // The build that was overtaken did not bring the memory back.
        assert_eq!(found(&s, "lodos", false), ["a"]);
    }

    #[test]
    fn only_likes_and_lists_of_this_device_are_shareable() {
        let s = Store::open_in_memory().unwrap();
        s.like(&track("liked", "Lodos", "Mira")).unwrap();
        s.record_play(&track("played", "Lodos", "Umay"), NOW)
            .unwrap();
        let lib = s.search_library(NOW_MS);
        let shareable = |id: &str| lib.is_shareable(lib.song_of("p", id).unwrap());
        assert!(shareable("liked") && !shareable("played"));
    }

    fn clocked() -> (Store, Arc<AtomicI64>) {
        let clock = Arc::new(AtomicI64::new(NOW));
        let c = Arc::clone(&clock);
        let s = Store::open_in_memory()
            .unwrap()
            .with_clock(Arc::new(move || c.load(Ordering::Relaxed)));
        (s, clock)
    }

    fn weights(s: &Store, q: &str) -> Vec<(String, f32)> {
        let mut v: Vec<_> = s
            .search_choices(q)
            .unwrap()
            .into_iter()
            .map(|c| (c.id, c.weight))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    #[test]
    fn choices_fade_switch_and_follow_the_folded_query() {
        let (s, clock) = clocked();
        let pick = |id: &str| {
            s.record_search_choice(
                "Lodos ",
                ChoiceKind::Song,
                "p",
                id,
                &format!("lodos|0|{id}"),
            )
            .unwrap()
        };
        pick("a");
        pick("a");
        assert_eq!(weights(&s, "LODOS!"), [("a".to_string(), 2.0)]);
        assert!(weights(&s, "lod").is_empty());
        pick("b");
        assert_eq!(weights(&s, "lodos"), [("a".into(), 1.0), ("b".into(), 1.0)]);
        clock.store(NOW + 30 * DAY, Ordering::Relaxed);
        assert_eq!(weights(&s, "lodos"), [("a".into(), 0.5), ("b".into(), 0.5)]);
        clock.store(NOW + 365 * DAY, Ordering::Relaxed);
        assert!(weights(&s, "lodos").is_empty());
    }

    #[test]
    fn the_same_song_under_another_id_continues_the_choice() {
        let (s, _) = clocked();
        for id in ["a", "b"] {
            s.record_search_choice("lodos", ChoiceKind::Song, "p", id, "lodos|0|mira")
                .unwrap();
        }
        assert_eq!(weights(&s, "lodos")[1], ("b".to_string(), 2.0));
    }

    #[test]
    fn choices_are_bounded_and_cleared_with_the_history() {
        let (s, clock) = clocked();
        let pick = |i: i64| {
            clock.store(NOW + i, Ordering::Relaxed);
            s.record_search_choice(&format!("q{i}"), ChoiceKind::Artist, "p", "a", "")
                .unwrap();
        };
        for i in 0..MAX_SEARCH_CHOICES as i64 + 20 {
            pick(i);
        }
        let count = || -> i64 {
            s.conn()
                .query_row("SELECT COUNT(*) FROM search_choices", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(count(), MAX_SEARCH_CHOICES as i64);
        assert!(weights(&s, "q0").is_empty());
        assert_eq!(weights(&s, "q519").len(), 1);
        s.remove_search("Q519").unwrap();
        assert!(weights(&s, "q519").is_empty());
        s.clear_history().unwrap();
        assert_eq!(count(), 0);
        pick(1);
        s.clear_searches().unwrap();
        assert_eq!(count(), 0);
    }
}
