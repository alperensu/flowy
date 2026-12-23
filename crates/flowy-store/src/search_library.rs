//! The user's own songs, indexed in memory for search: plays, likes, playlists, downloads and,
//! on the phone, the mirrored library of the paired computer. The index answers "which of my
//! songs match these words" without the network and tells the ranking (`search_rank.rs`) what is
//! known about a provider result. Also the remembered search choices.
//!
//! Every source keeps its rows with a cheap signature of its tables; a source is read again only
//! when its signature changed (by this or another connection), so a play does not re-read the
//! playlists. Everything stays on the device.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use flowy_plugin_api::{AlbumRef, ArtistRef, Track};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;

use crate::library::track_from_json;
use crate::search_rank::{self, CHOICE_MIN, MIN_PREFIX, Query, Signals, SongText, TextClass};
use crate::taste::{Acc, ArtistKey, TasteProfile, artist_keys, decay, like_weight, normalize_name};
use crate::{LAN_PROVIDER, LanEntry, OFFLINE_COMPLETE, Store, hidden_artist_key, lan_track_id};

/// Rows with larger JSON are skipped.
const MAX_JSON_BYTES: usize = 16 * 1024;
/// Upper bound on rows read per source.
const MAX_ROWS: usize = 200_000;
/// Rows read per lock of the connection, so playback never waits for a whole library.
const PAGE_ROWS: usize = 4_000;
/// Most songs one lookup returns; a two-letter query matches thousands, of which a list shows a
/// few dozen. The best readings and, among them, the most used songs stay.
const MAX_FOUND: usize = 400;
/// Decay drifts slowly: an unchanged library is weighed again after this long.
const REWEIGH_MS: i64 = 6 * 60 * 60 * 1000;
/// Remembered choices kept; the oldest go first.
pub const MAX_SEARCH_CHOICES: usize = 500;
/// Longest remembered query, in characters.
const MAX_CHOICE_QUERY: usize = 200;
/// The only provider a mirrored reference may name, with ids of this length (the same rule as
/// the mirror's own readers).
const REF_PROVIDER: &str = "ytmusic";
const REF_ID_LEN: usize = 11;

// ---- rows -----------------------------------------------------------------------------------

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
    id: Cow<'a, str>,
    #[serde(borrow)]
    name: Cow<'a, str>,
}

#[derive(Debug)]
struct SongMeta {
    provider: Box<str>,
    id: Box<str>,
    text: SongText,
    artists: Vec<ArtistKey>,
    album_id: Option<Box<str>>,
}

impl SongMeta {
    fn parse(provider: &str, id: &str, json: &str) -> Option<SongMeta> {
        if json.len() > MAX_JSON_BYTES {
            return None;
        }
        let t: Lite = serde_json::from_str(json).ok()?;
        Some(SongMeta {
            provider: provider.into(),
            id: id.into(),
            text: SongText::new(
                &t.title,
                t.artists.iter().map(|a| a.name.as_ref()),
                t.album.as_ref().map(|a| a.name.as_ref()),
                t.duration_ms,
            ),
            artists: artist_keys(t.artists.iter().map(|a| (a.id.as_deref(), a.name.as_ref()))),
            album_id: t
                .album
                .map(|a| a.id)
                .filter(|i| !i.is_empty())
                .map(|i| i.as_ref().into()),
        })
    }

    fn of(t: &Track) -> SongMeta {
        SongMeta {
            provider: t.provider.as_str().into(),
            id: t.id.as_str().into(),
            text: SongText::of(t),
            artists: keys_of(t),
            album_id: t
                .album
                .as_ref()
                .filter(|a| !a.id.is_empty())
                .map(|a| a.id.as_str().into()),
        }
    }
}

fn keys_of(t: &Track) -> Vec<ArtistKey> {
    artist_keys(t.artists.iter().map(|a| (a.id.as_deref(), a.name.as_str())))
}

/// Where the full track is read from when the song is shown.
#[derive(Debug, Clone)]
enum Loc {
    Row(&'static str, i64),
    /// Mirrored songs have no track JSON of their own.
    Track(Arc<Track>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum How {
    Liked,
    Listed,
    /// In a playlist the user keeps out of their taste: findable, but no boost.
    ListedQuiet,
    Downloaded,
    Played,
    /// A file of the paired computer: part of the user's music, not in any list.
    Kept,
}

#[derive(Debug, Clone)]
struct Row {
    meta: Arc<SongMeta>,
    loc: Loc,
    how: How,
    /// When it happened (unix seconds), when known.
    at: Option<i64>,
}

const SOURCES: usize = 5;

struct Source {
    /// One value that changes with the rows.
    signature: &'static str,
    load: fn(&Store) -> anyhow::Result<Vec<Row>>,
}

/// In order of preference: the first source that knows a song provides its track.
/// The signatures only touch indexes and small tables.
const SOURCE: [Source; SOURCES] = [
    Source {
        signature: "SELECT COUNT(*) || ',' || COALESCE(MAX(seq), 0) || ',' || TOTAL(seq) FROM liked",
        load: |s| {
            s.rows_of(
                "liked",
                "SELECT seq, provider, id, json, liked_at, 0 FROM liked WHERE seq > ?1
                 ORDER BY seq LIMIT ?2",
                |_| How::Liked,
            )
        },
    },
    Source {
        signature: "SELECT COUNT(*) || ',' || COALESCE(MAX(seq), 0) || ',' || TOTAL(seq)
                    FROM downloads WHERE state = 'done'",
        load: |s| {
            s.rows_of(
                "downloads",
                "SELECT rowid, provider, track_id, json, NULL, 0 FROM downloads
                 WHERE rowid > ?1 AND state = 'done' ORDER BY rowid LIMIT ?2",
                |_| How::Downloaded,
            )
        },
    },
    Source {
        signature: "SELECT (SELECT COUNT(*) || ',' || COALESCE(MAX(rowid), 0) || ',' || TOTAL(rowid)
                            FROM playlist_tracks)
                    || ';' || (SELECT COUNT(*) || ',' || TOTAL(playlist_id) FROM playlist_taste_off)",
        load: |s| {
            s.rows_of(
                "playlist_tracks",
                "SELECT rowid, provider, id, json, NULL,
                        playlist_id IN (SELECT playlist_id FROM playlist_taste_off)
                 FROM playlist_tracks WHERE rowid > ?1 ORDER BY rowid LIMIT ?2",
                |quiet| {
                    if quiet { How::ListedQuiet } else { How::Listed }
                },
            )
        },
    },
    Source {
        // The outbox: edits of the shared account show before the computer confirms them.
        signature: "SELECT (SELECT COALESCE(group_concat(host_id || ':' || COALESCE(active_snapshot, 0)
                                || ':' || device_applied_seq || ':' || account_home), '') FROM lan_hosts)
                    || ';' || (SELECT COALESCE(group_concat(x), '') FROM (
                        SELECT state || COUNT(*) || ':' || TOTAL(seq) || ':'
                               || TOTAL(COALESCE(acked_host_seq, 0)) AS x
                        FROM lan_outbox GROUP BY state))
                    || ';' || (SELECT COUNT(*) || ',' || TOTAL(updated_at)
                               FROM lan_offline WHERE state = 'complete')",
        load: Store::mirror_rows,
    },
    Source {
        signature: "SELECT COUNT(*) || ',' || COALESCE(MAX(seq), 0) FROM plays",
        load: |s| {
            s.rows_of(
                "plays",
                "SELECT seq, provider, id, json, at, 0 FROM plays
                 WHERE seq > ?1 AND taste_off = 0 ORDER BY seq LIMIT ?2",
                |_| How::Played,
            )
        },
    },
];

// ---- index ----------------------------------------------------------------------------------

#[derive(Debug)]
struct LibSong {
    meta: Arc<SongMeta>,
    loc: Loc,
    plays: f32,
    liked: bool,
    listed: bool,
    downloaded: bool,
}

/// Snapshot of the user's songs, searchable by word.
#[derive(Debug, Default)]
pub struct SearchLibrary {
    songs: Vec<LibSong>,
    /// `provider\nid` to song.
    ids: HashMap<Box<str>, u32>,
    /// Folded title to songs, for "the same song under another id".
    titles: HashMap<Box<str>, Vec<u32>>,
    /// Folded words of title, artist and album in order, each with the songs that have it.
    words: Vec<(Box<str>, Vec<u32>)>,
    taste: Arc<TasteProfile>,
    /// Blocked songs (`provider\nid`).
    blocked: HashSet<Box<str>>,
    /// Hidden artists (`hidden_artist_key` values, also by name).
    hidden: HashSet<String>,
}

fn id_key(provider: &str, id: &str) -> Box<str> {
    format!("{provider}\n{id}").into()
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
        &self.songs[song as usize].meta.text
    }

    /// Provider and id of a song.
    pub fn id(&self, song: u32) -> (&str, &str) {
        let m = &self.songs[song as usize].meta;
        (&m.provider, &m.id)
    }

    /// Whether the library has a song under this very id.
    pub fn has(&self, provider: &str, id: &str) -> bool {
        self.ids.contains_key(&id_key(provider, id))
    }

    /// Whether the user blocked this song from playing.
    pub fn is_blocked(&self, song: u32) -> bool {
        let (provider, id) = self.id(song);
        self.blocked.contains(&id_key(provider, id))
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
            let from = self.words.partition_point(|(x, _)| x.as_ref() < w);
            for (x, songs) in &self.words[from..] {
                if x.as_ref() != w && (w.len() < MIN_PREFIX || !x.starts_with(w)) {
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
            let use_of = |s: u32| {
                let l = &self.songs[s as usize];
                Signals {
                    plays: l.plays,
                    liked: l.liked,
                    listed: l.listed,
                    downloaded: l.downloaded,
                    ..Default::default()
                }
                .score()
            };
            out.sort_by_cached_key(|(class, s)| {
                (*class, std::cmp::Reverse((use_of(*s) * 1000.0) as i64), *s)
            });
            out.truncate(MAX_FOUND);
        }
        out.into_iter().map(|(_, s)| s).collect()
    }

    /// Weight of the best of these artists; `None` when one of them is hidden.
    fn artist_weight(&self, artists: &[ArtistKey]) -> Option<f32> {
        let hidden = !self.hidden.is_empty()
            && artists.iter().any(|a| {
                a.id.as_ref()
                    .is_some_and(|i| self.hidden.contains(&format!("id:{i}")))
                    || self.hidden.contains(&format!("name:{}", a.name))
            });
        (!hidden).then(|| {
            artists
                .iter()
                .map(|a| self.taste.weight_of(a))
                .fold(0.0, f32::max)
        })
    }

    /// The user's weight for an artist; 0 when hidden.
    pub fn weight(&self, id: Option<&str>, name: &str) -> f32 {
        self.artist_weight(&artist_keys([(id, name)]))
            .unwrap_or(0.0)
    }

    fn signals_with(
        &self,
        provider: &str,
        id: &str,
        text: &SongText,
        artists: &[ArtistKey],
    ) -> Signals {
        let key = id_key(provider, id);
        let artist = self.artist_weight(artists);
        let mut s = Signals {
            artist: artist.unwrap_or(0.0),
            muted: artist.is_none() || self.blocked.contains(&key),
            ..Default::default()
        };
        let by_id = self.ids.get(&key).copied();
        let same = self.titles.get(text.title()).into_iter().flatten().copied();
        for i in by_id
            .into_iter()
            .chain(same.filter(|i| Some(*i) != by_id && self.text(*i).same_song(text)))
        {
            let l = &self.songs[i as usize];
            s.plays += l.plays;
            s.liked |= l.liked;
            s.listed |= l.listed;
            s.downloaded |= l.downloaded;
        }
        s
    }

    /// What is known about a provider result: its own row and the same song under other ids.
    pub fn signals(&self, track: &Track, text: &SongText) -> Signals {
        self.signals_with(&track.provider, &track.id, text, &keys_of(track))
    }

    /// [`SearchLibrary::signals`] of a library song.
    pub fn song_signals(&self, song: u32) -> Signals {
        let m = &self.songs[song as usize].meta;
        self.signals_with(&m.provider, &m.id, &m.text, &m.artists)
    }

    /// How firmly a song is the user's: of several ids of one song the best is shown.
    pub fn keep_order(&self, song: u32) -> impl Ord + use<> {
        let s = &self.songs[song as usize];
        (!s.downloaded, !s.liked, !s.listed, song)
    }

    fn build(sources: &[Vec<Row>], now_ms: i64) -> SearchLibrary {
        let mut lib = SearchLibrary::default();
        let mut acc = Acc::default();
        for r in sources.iter().flatten() {
            let m = &r.meta;
            let next = lib.songs.len() as u32;
            let i = *lib.ids.entry(id_key(&m.provider, &m.id)).or_insert(next);
            if i == next {
                lib.songs.push(LibSong {
                    meta: Arc::clone(m),
                    loc: r.loc.clone(),
                    plays: 0.0,
                    liked: false,
                    listed: false,
                    downloaded: false,
                });
            }
            let s = &mut lib.songs[i as usize];
            let age =
                r.at.map(|at| now_ms.saturating_sub(at.saturating_mul(1000)));
            let saved = s.listed || s.downloaded;
            match r.how {
                How::Liked => {
                    if !s.liked {
                        acc.add(&m.artists, m.album_id.as_deref(), like_weight(age));
                    }
                    s.liked = true;
                }
                How::Played => {
                    let w = decay(age.unwrap_or(i64::MAX));
                    acc.add(&m.artists, m.album_id.as_deref(), w);
                    s.plays += w as f32;
                }
                How::Listed | How::Kept => s.listed = true,
                How::Downloaded => s.downloaded = true,
                How::ListedQuiet => {}
            }
            if !saved && (s.listed || s.downloaded) {
                acc.add_saved(&m.artists);
            }
        }
        lib.taste = Arc::new(acc.finish());

        let songs = &lib.songs;
        let mut words: HashMap<&str, Vec<u32>> = HashMap::new();
        let mut joined: Vec<(Box<str>, u32)> = Vec::new();
        for (i, s) in songs.iter().enumerate() {
            let i = i as u32;
            let text = &s.meta.text;
            for w in text.words() {
                let list = words.entry(w).or_default();
                if list.last() != Some(&i) {
                    list.push(i);
                }
            }
            if text.title().contains(' ') {
                joined.push((text.title_joined().into(), i));
            }
        }
        for (w, i) in &joined {
            words.entry(w).or_default().push(*i);
        }
        let mut words: Vec<(Box<str>, Vec<u32>)> =
            words.into_iter().map(|(w, s)| (w.into(), s)).collect();
        words.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut titles: HashMap<Box<str>, Vec<u32>> = HashMap::with_capacity(songs.len());
        for (i, s) in songs.iter().enumerate() {
            let title = s.meta.text.title();
            match titles.get_mut(title) {
                Some(list) => list.push(i as u32),
                None => {
                    titles.insert(title.into(), vec![i as u32]);
                }
            }
        }
        lib.words = words;
        lib.titles = titles;
        lib
    }
}

// ---- cache ----------------------------------------------------------------------------------

#[derive(Default)]
struct Cached {
    signatures: [Option<String>; SOURCES],
    rows: [Vec<Row>; SOURCES],
    /// Hidden artists and blocked songs the library was built with.
    muted: (Vec<String>, Vec<String>),
    built_at: i64,
    generation: u64,
    /// Rows were read that `library` does not contain yet (a refresh failed halfway).
    stale: bool,
    library: Option<Arc<SearchLibrary>>,
}

/// Shared by every clone of the store. The lock is held while a changed source is read, so
/// concurrent searches wait for one reader instead of all reading.
#[derive(Default)]
pub(crate) struct SearchCache {
    cached: Mutex<Cached>,
    /// Lock-free: callers may hold the connection.
    generation: AtomicU64,
}

impl SearchCache {
    pub(crate) fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }
}

impl Store {
    /// The user's songs at `now_ms` (unix milliseconds), read again only where something
    /// changed. Best-effort: on a database error the last known library (or an empty one) is
    /// returned, a search never fails because of it. Reads the database: not for the UI thread.
    pub fn search_library(&self, now_ms: i64) -> Arc<SearchLibrary> {
        let mut c = self.search.cached.lock().unwrap_or_else(|e| e.into_inner());
        let c = &mut *c;
        match self.refresh_library(c, now_ms) {
            Ok(lib) => lib,
            Err(_) => c.library.clone().unwrap_or_default(),
        }
    }

    fn refresh_library(&self, c: &mut Cached, now_ms: i64) -> anyhow::Result<Arc<SearchLibrary>> {
        let generation = self.search.generation.load(Ordering::Acquire);
        // Signatures are read before the rows: a change in between is seen by the next call.
        let muted = self.muted_keys()?;
        c.stale |= c.muted != muted || c.generation != generation;
        for (i, source) in SOURCE.iter().enumerate() {
            let sig: String = self
                .conn()
                .prepare_cached(source.signature)?
                .query_row([], |r| r.get(0))?;
            if c.signatures[i].as_ref() != Some(&sig) {
                c.stale = true;
                c.signatures[i] = None;
                c.rows[i] = (source.load)(self)?;
                c.signatures[i] = Some(sig);
            }
        }
        if let Some(lib) = &c.library
            && !c.stale
            && now_ms.saturating_sub(c.built_at).abs() < REWEIGH_MS
        {
            return Ok(Arc::clone(lib));
        }
        let mut lib = SearchLibrary::build(&c.rows, now_ms);
        lib.hidden = muted.0.iter().cloned().collect();
        lib.blocked = muted.1.iter().map(|k| k.as_str().into()).collect();
        let lib = Arc::new(lib);
        c.muted = muted;
        c.built_at = now_ms;
        c.generation = generation;
        c.stale = false;
        c.library = Some(Arc::clone(&lib));
        Ok(lib)
    }

    /// Hidden artist keys and blocked song keys (both lists are short).
    fn muted_keys(&self) -> anyhow::Result<(Vec<String>, Vec<String>)> {
        let mut hidden = Vec::new();
        for h in self.hidden_artists()? {
            hidden.extend(hidden_artist_key(None, &h.name));
            hidden.push(h.key);
        }
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT provider || char(10) || id FROM blocked_tracks ORDER BY provider, id",
        )?;
        let blocked = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok((hidden, blocked))
    }

    /// Reads one table in pages (`sql`: key, provider, id, json, time, quiet).
    fn rows_of(
        &self,
        table: &'static str,
        sql: &str,
        how: fn(bool) -> How,
    ) -> anyhow::Result<Vec<Row>> {
        let mut out: Vec<Row> = Vec::new();
        // The same song is often in several rows (plays, lists): parsed once.
        let mut metas: HashMap<Box<str>, Option<Arc<SongMeta>>> = HashMap::new();
        let mut after = i64::MIN;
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
                let meta = metas
                    .entry(id_key(provider, id))
                    .or_insert_with(|| SongMeta::parse(provider, id, json).map(Arc::new));
                if let Some(meta) = meta {
                    out.push(Row {
                        meta: Arc::clone(meta),
                        loc: Loc::Row(table, after),
                        how: how(r.get(5)?),
                        at: r.get(4)?,
                    });
                }
            }
            if read < PAGE_ROWS || out.len() >= MAX_ROWS {
                return Ok(out);
            }
        }
    }

    /// The paired computers' library as this device shows it (pending edits included).
    fn mirror_rows(&self) -> anyhow::Result<Vec<Row>> {
        let mut out = Vec::new();
        let row = |t: Track, how: How| Row {
            meta: Arc::new(SongMeta::of(&t)),
            loc: Loc::Track(Arc::new(t)),
            how,
            at: None,
        };
        for host in self.lan_hosts()? {
            let host = host.host_id;
            let mut files: HashMap<String, Row> = HashMap::new();
            let mut after: Option<String> = None;
            loop {
                let page = self.lan_mirror_tracks(&host, after.as_deref(), PAGE_ROWS)?;
                let done = page.len() < PAGE_ROWS || files.len() >= MAX_ROWS;
                after = page.last().map(|t| t.track_id.clone());
                for t in page {
                    let r = row(t.to_track(&host), How::Kept);
                    files.insert(t.track_id, r);
                }
                if done {
                    break;
                }
            }
            let mut push = |jsons: Vec<String>, how: How| {
                for j in jsons {
                    match serde_json::from_str::<LanEntry>(&j) {
                        Ok(LanEntry::Local { track_id }) => {
                            if let Some(r) = files.get(&track_id) {
                                out.push(Row { how, ..r.clone() });
                            }
                        }
                        Ok(entry @ LanEntry::Ref { .. }) => {
                            out.extend(ref_track(entry).map(|t| row(t, how)));
                        }
                        Err(_) => {}
                    }
                }
            };
            push(self.lan_mirror_likes(&host)?, How::Liked);
            for list in self.lan_effective_playlists_uncounted(&host)?.0 {
                push(
                    self.lan_mirror_playlist_entries(&host, &list.playlist_id)?,
                    How::Listed,
                );
            }
            out.extend(files.into_values());
        }
        for r in self.lan_offline_list(None)? {
            if r.state != OFFLINE_COMPLETE {
                continue;
            }
            let t = plain_track(
                LAN_PROVIDER.to_string(),
                lan_track_id(&r.host_id, &r.track_id),
                r.title,
                r.artists,
                r.album,
                r.duration_ms,
            );
            out.push(row(t, How::Downloaded));
        }
        Ok(out)
    }

    /// The full track of a library song; `None` when it is gone since the snapshot.
    pub fn search_library_track(&self, lib: &SearchLibrary, song: u32) -> Option<Track> {
        let s = lib.songs.get(song as usize)?;
        let (table, key) = match &s.loc {
            Loc::Track(t) => return Some(Track::clone(t)),
            Loc::Row(table, key) => (table, key),
        };
        // `rowid` is the name of the key of all four tables.
        let track = self
            .conn()
            .prepare_cached(&format!("SELECT json FROM {table} WHERE rowid = ?1"))
            .and_then(|mut st| {
                st.query_row([key], |r| track_from_json(r.get(0)?))
                    .optional()
            })
            .ok()
            .flatten()?;
        (track.provider == *s.meta.provider && track.id == *s.meta.id).then_some(track)
    }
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
    normalize_name(q).chars().take(MAX_CHOICE_QUERY).collect()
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
    use std::sync::atomic::AtomicI64;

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
        assert!(!of(&lib, &track("c", "Lodos", "Mira")).muted);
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
    }

    #[test]
    fn a_refresh_that_fails_halfway_is_finished_by_the_next_search() {
        let s = Store::open_in_memory().unwrap();
        s.like(&track("a", "Lodos", "Mira")).unwrap();
        assert_eq!(found(&s, "lodos", false), ["a"]);
        s.like(&track("b", "Lodos", "Umay")).unwrap();
        // Likes are read before the plays, whose table is gone for a moment.
        let rename = |from: &str, to: &str| {
            s.conn()
                .execute_batch(&format!("ALTER TABLE {from} RENAME TO {to}"))
                .unwrap()
        };
        rename("plays", "plays_away");
        assert_eq!(found(&s, "lodos", false), ["a"], "last known library");
        rename("plays_away", "plays");
        assert_eq!(found(&s, "lodos", false), ["a", "b"]);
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
