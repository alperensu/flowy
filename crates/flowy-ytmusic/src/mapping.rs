//! rustypipe türlerinden `flowy-plugin-api` modellerine saf eşlemeler.

use flowy_plugin_api::{
    Album, AlbumKind, AlbumRef, AlbumSummary, Artist, ArtistRef, ArtistSummary, ErrorKind,
    HomeShelf, MediaItem, Playlist, PlaylistSummary, ProviderError, ReleasePage, SearchResults,
    Thumbnail, Track,
};
use rustypipe::error::{Error, ExtractionError};
use rustypipe::model::{
    AlbumItem, AlbumType, ArtistId, ArtistItem, MusicAlbum, MusicArtist, MusicCharts, MusicItem,
    MusicPlaylist, MusicPlaylistItem, MusicSearchSuggestion, TrackItem,
};

use crate::PROVIDER_ID;

const SHELF_LIMIT: usize = 20;

pub fn map_thumbs(t: &[rustypipe::model::Thumbnail]) -> Vec<Thumbnail> {
    t.iter()
        .map(|t| Thumbnail {
            url: t.url.clone(),
            width: t.width,
            height: t.height,
        })
        .collect()
}

fn map_artist_ids(a: &[ArtistId]) -> Vec<ArtistRef> {
    a.iter()
        .map(|a| ArtistRef {
            id: a.id.clone(),
            name: a.name.clone(),
        })
        .collect()
}

pub fn map_track(t: &TrackItem) -> Track {
    Track {
        provider: PROVIDER_ID.into(),
        id: t.id.clone(),
        title: t.name.clone(),
        artists: map_artist_ids(&t.artists),
        album: t.album.as_ref().map(|a| AlbumRef {
            id: a.id.clone(),
            name: a.name.clone(),
        }),
        duration_ms: t.duration.map(|s| u64::from(s) * 1000),
        thumbnails: map_thumbs(&t.cover),
        explicit: false,
        view_count: t.view_count,
    }
}

/// Folds Turkish letters to ASCII (`ı/İ/I/i` -> `i`, `ş`, `ğ`, `ü`, `ö`, `ç`), lowercases and
/// keeps only letters and digits.
fn fold(s: &str) -> String {
    s.chars()
        .filter_map(|c| {
            let c = match c {
                'ı' | 'İ' | 'I' => 'i',
                'ş' | 'Ş' => 's',
                'ğ' | 'Ğ' => 'g',
                'ü' | 'Ü' => 'u',
                'ö' | 'Ö' => 'o',
                'ç' | 'Ç' => 'c',
                c => c,
            };
            c.is_alphanumeric()
                .then(|| c.to_lowercase().next().unwrap_or(c))
        })
        .collect()
}

fn is_feat(s: &str) -> bool {
    let l = s.to_lowercase();
    ["feat", "ft.", "featuring"].iter().any(|k| l.contains(k))
}

/// Drops bracketed groups that carry a featuring credit, e.g. `Song (feat. X)`.
fn strip_feat_brackets(s: &str) -> String {
    let mut out = String::new();
    let mut group = String::new();
    let mut close = None;
    for c in s.chars() {
        match (close, c) {
            (None, '(') => (close, group) = (Some(')'), String::new()),
            (None, '[') => (close, group) = (Some(']'), String::new()),
            (None, '{') => (close, group) = (Some('}'), String::new()),
            (None, c) => out.push(c),
            (Some(cl), c) if c == cl => {
                if !is_feat(&group) {
                    out.push(' ');
                    out.push_str(&group);
                    out.push(' ');
                }
                close = None;
                group.clear();
            }
            (Some(_), c) => group.push(c),
        }
    }
    if close.is_some() {
        out.push_str(&group); // unclosed bracket: keep its text
    }
    out
}

/// Title key: bracketed and trailing "feat./ft." credits removed, Turkish-folded.
fn title_key(s: &str) -> String {
    fold(&cut_feat(&strip_feat_brackets(s)))
}

/// Cuts a trailing " feat./ft./featuring ..." credit. The search runs on an ASCII-lowercased
/// copy, which keeps byte offsets identical to `s` (Unicode lowercasing, e.g. `İ`, does not).
fn cut_feat(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let cut = [" feat.", " feat ", " ft.", " ft ", " featuring "]
        .iter()
        .filter_map(|k| lower.find(k))
        .min();
    match cut {
        Some(i) => s[..i].to_string(),
        None => s.to_string(),
    }
}

/// Artist key: a trailing " - Topic" (auto-generated channels) is removed.
fn artist_key(s: &str) -> String {
    let t = s.trim();
    let t = t
        .strip_suffix(" - Topic")
        .or_else(|| t.strip_suffix(" - topic"))
        .unwrap_or(t);
    fold(t)
}

fn title_artist_key(t: &Track) -> Option<String> {
    let artist = t.artists.first()?;
    let (title, artist) = (title_key(&t.title), artist_key(&artist.name));
    (!title.is_empty() && !artist.is_empty()).then(|| format!("{title}|{artist}"))
}

/// Appends video results after the song results. Videos with a repeated video id, or with
/// the same (title, first artist) key as an earlier entry, are dropped; order is kept.
pub fn merge_tracks(songs: Vec<Track>, videos: Vec<Track>) -> Vec<Track> {
    let mut ids: std::collections::HashSet<String> = songs.iter().map(|t| t.id.clone()).collect();
    let mut keys: std::collections::HashSet<String> =
        songs.iter().filter_map(title_artist_key).collect();
    let mut out = songs;
    for v in videos {
        if !ids.insert(v.id.clone()) {
            continue;
        }
        if let Some(k) = title_artist_key(&v)
            && !keys.insert(k)
        {
            continue;
        }
        out.push(v);
    }
    out
}

/// Upper bound on tokens per query/title, which bounds the O(query x title) matching.
const MAX_TOKENS: usize = 64;

/// Folded alphanumeric tokens of `s` (split on anything that is not a letter or digit).
fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .map(fold)
        .filter(|t| !t.is_empty())
        .take(MAX_TOKENS)
        .collect()
}

/// Token sequences that mark a lower-quality variant of a track (tokens are normalized by
/// [`canon_marker_tokens`] first: `lyric` -> `lyrics`, `hours` -> `hour`).
const BAD_MARKERS: &[&[&str]] = &[
    &["karaoke"],
    &["cover"],
    &["sped", "up"],
    &["speed", "up"],
    &["spedup"],
    &["nightcore"],
    &["8d"],
    &["slowed"],
    &["reverb"],
    &["1", "hour"],
    &["lyrics"],
];

fn canon_marker_tokens(tokens: &[String]) -> Vec<String> {
    tokens
        .iter()
        .enumerate()
        .map(|(i, t)| match t.as_str() {
            "lyric" => "lyrics".to_string(),
            "hours" => "hour".to_string(),
            // "<n> hour(s)" -> "1 hour"
            n if n.chars().all(|c| c.is_ascii_digit())
                && tokens
                    .get(i + 1)
                    .is_some_and(|x| x == "hour" || x == "hours") =>
            {
                "1".to_string()
            }
            _ => t.clone(),
        })
        .collect()
}

fn has_seq(hay: &[String], seq: &[&str]) -> bool {
    !seq.is_empty()
        && hay
            .windows(seq.len())
            .any(|w| w.iter().zip(seq).all(|(a, b)| a == b))
}

/// Whether `needle` occurs in `hay` as a run of whole tokens.
fn contains_run(hay: &[String], needle: &[String]) -> bool {
    !needle.is_empty()
        && hay
            .windows(needle.len())
            .any(|w| w.iter().zip(needle).all(|(a, b)| a == b))
}

fn char_len(tokens: &[String]) -> usize {
    tokens.iter().map(|t| t.chars().count()).sum()
}

/// Tokens of bracketed groups and of the part after the last " - ": the only places where
/// "cover" or "<n> hours" mark a variant rather than being part of a title proper
/// ("24 Hour Party People").
fn cover_zone_tokens(title: &str) -> Vec<String> {
    let mut zone = String::new();
    let mut depth = 0usize;
    for c in title.chars() {
        match c {
            '(' | '[' | '{' => {
                depth += 1;
                zone.push(' ');
            }
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            c if depth > 0 => zone.push(c),
            _ => {}
        }
    }
    for sep in [" - ", " \u{2013} "] {
        if let Some((_, rest)) = title.rsplit_once(sep) {
            zone.push(' ');
            zone.push_str(rest);
        }
    }
    tokens(&zone)
}

/// Title tokens without a trailing "feat./ft." credit or featuring brackets.
fn clean_title_tokens(title: &str) -> Vec<String> {
    tokens(&cut_feat(&strip_feat_brackets(title)))
}

const SONG_BONUS: f64 = 1.5;
const OFFICIAL_BONUS: f64 = 0.3;
const MAX_RANK_PENALTY: f64 = 0.5;

/// Relevance of `t` to the query (higher is better). Everything is matched on whole folded
/// tokens: coverage of the distinct query tokens in title + artists (0..10, a ratio so
/// query length does not matter), exact (+4) or near-exact (+2) title match, an artist-name
/// match (+1.5), a bonus for official songs (above the "official audio"/Topic bonus, so
/// the song wins over the same recording uploaded as a video), and a penalty for
/// karaoke/cover/sped up/... variants unless the query asks for them.
fn relevance(q_tokens: &[String], t: &Track, is_song: bool) -> f64 {
    let mut q_set: Vec<&String> = q_tokens.iter().collect();
    q_set.sort();
    q_set.dedup();

    let t_tokens = tokens(&t.title);
    let title = clean_title_tokens(&t.title);
    let artists: Vec<Vec<String>> = t
        .artists
        .iter()
        .map(|a| tokens(a.name.trim().trim_end_matches(" - Topic")))
        .collect();
    let mut hay = t_tokens.clone();
    hay.extend(artists.iter().flatten().cloned());
    // Exact token = 1.0; a query token of 3+ chars that is a prefix of a title/artist token
    // (partial typing, Turkish suffixes) = 0.8. Never a mid-word substring.
    let hit: f64 = q_set
        .iter()
        .map(|q| {
            if hay.contains(*q) {
                1.0
            } else if q.chars().count() >= 3 && hay.iter().any(|h| h.starts_with(q.as_str())) {
                0.8
            } else {
                0.0
            }
        })
        .sum();
    let mut score = 10.0 * hit / q_set.len() as f64;

    if !title.is_empty() && char_len(&title) >= 3 {
        let artist_title = artists.first().map(|a| [a.clone(), title.clone()].concat());
        let title_artist = artists.first().map(|a| [title.clone(), a.clone()].concat());
        if title == q_tokens
            || artist_title.is_some_and(|x| x == q_tokens)
            || title_artist.is_some_and(|x| x == q_tokens)
        {
            score += 4.0;
        } else if contains_run(q_tokens, &title) || contains_run(&title, q_tokens) {
            score += 2.0;
        }
    }
    if artists
        .iter()
        .any(|a| char_len(a) >= 2 && contains_run(q_tokens, a))
    {
        score += 1.5;
    }
    if is_song {
        score += SONG_BONUS;
    }
    if t.title.to_lowercase().contains("official audio")
        || t.artists.iter().any(|a| a.name.ends_with(" - Topic"))
    {
        score += OFFICIAL_BONUS;
    }

    let q_canon = canon_marker_tokens(q_tokens);
    let t_canon = canon_marker_tokens(&t_tokens);
    let cover_zone = canon_marker_tokens(&cover_zone_tokens(&t.title));
    let penalized = BAD_MARKERS.iter().any(|m| {
        let hay = if m == &["cover"] || m == &["1", "hour"] {
            &cover_zone
        } else {
            &t_canon
        };
        has_seq(hay, m) && !has_seq(&q_canon, m)
    });
    if penalized {
        score -= 3.0;
    }
    score
}

/// Dedupes like [`merge_tracks`], then orders every candidate by relevance to `query`.
/// YouTube's own rank inside its category only breaks near-ties (a penalty normalized to at
/// most 0.5). Songs and videos compete on equal terms, so a video that matches the query
/// exactly outranks unrelated songs. A query without letters or digits keeps the plain
/// songs-then-videos order.
pub fn merge_ranked(query: &str, songs: Vec<Track>, videos: Vec<Track>) -> Vec<Track> {
    let n_songs = songs.len();
    let merged = merge_tracks(songs, videos);
    let q_tokens = tokens(query);
    if q_tokens.is_empty() {
        return merged;
    }
    let n_videos = merged.len() - n_songs;
    let mut scored: Vec<(f64, Track)> = merged
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let is_song = i < n_songs;
            let (rank, len) = if is_song {
                (i, n_songs)
            } else {
                (i - n_songs, n_videos)
            };
            let penalty = MAX_RANK_PENALTY * rank as f64 / len.max(1) as f64;
            (relevance(&q_tokens, &t, is_song) - penalty, t)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.into_iter().map(|(_, t)| t).collect()
}

/// Combines the song and video outcomes of one search and ranks them with
/// [`merge_ranked`]. A failed category is skipped and the other is still returned; `Auth`
/// errors take priority; both failing yields the first error.
pub fn combine_track_results(
    query: &str,
    songs: Result<Vec<Track>, ProviderError>,
    videos: Result<Vec<Track>, ProviderError>,
) -> Result<Vec<Track>, ProviderError> {
    match (songs, videos) {
        (Ok(s), Ok(v)) => Ok(merge_ranked(query, s, v)),
        (Ok(_), Err(e)) | (Err(e), Ok(_)) if e.kind == ErrorKind::Auth => Err(e),
        (Ok(s), Err(_)) => Ok(merge_ranked(query, s, vec![])),
        (Err(_), Ok(v)) => Ok(merge_ranked(query, vec![], v)),
        (Err(a), Err(b)) => Err(if b.kind == ErrorKind::Auth { b } else { a }),
    }
}

/// Error to report when some categories failed: an `Auth` error wins over any other.
pub fn pick_error(a: Option<ProviderError>, b: ProviderError) -> ProviderError {
    match a {
        Some(a) if a.kind == ErrorKind::Auth || b.kind != ErrorKind::Auth => a,
        _ => b,
    }
}

pub fn map_album_item(a: &AlbumItem) -> AlbumSummary {
    AlbumSummary {
        provider: PROVIDER_ID.into(),
        id: a.id.clone(),
        title: a.name.clone(),
        artists: map_artist_ids(&a.artists),
        year: a.year,
        thumbnails: map_thumbs(&a.cover),
        kind: album_kind(a.album_type),
    }
}

/// Yayın türü; sesli kitap ve diziler için `None`.
pub fn album_kind(t: AlbumType) -> Option<AlbumKind> {
    match t {
        AlbumType::Album => Some(AlbumKind::Album),
        AlbumType::Ep => Some(AlbumKind::Ep),
        AlbumType::Single => Some(AlbumKind::Single),
        _ => None,
    }
}

/// Diskografi sayfasının "en yeni önce" sırası (filtresiz).
pub(crate) const RELEASES_NEWEST_FIRST: &str = "GguCAwh6BhABGgIBAg==";

/// Sonraki diskografi sayfasının anahtarı. Devam isteği, ilk yanıttaki ziyaretçi kimliği
/// olmadan boş ileti döndürür; sanatçı adı yalnız ilk sayfada gelir.
pub(crate) struct ReleaseToken {
    pub visitor: String,
    pub continuation: String,
    pub artist: String,
}

impl ReleaseToken {
    pub fn parse(s: &str) -> Option<Self> {
        let [visitor, continuation, artist]: [String; 3] = serde_json::from_str(s).ok()?;
        (!continuation.is_empty()).then_some(Self {
            visitor,
            continuation,
            artist,
        })
    }

    fn encode(&self) -> String {
        serde_json::json!([self.visitor, self.continuation, self.artist]).to_string()
    }
}

/// `key` adlı ilk düğüm (derinlik öncelikli).
fn find_node<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    match v {
        serde_json::Value::Object(o) => o
            .get(key)
            .or_else(|| o.values().find_map(|c| find_node(c, key))),
        serde_json::Value::Array(a) => a.iter().find_map(|c| find_node(c, key)),
        _ => None,
    }
}

fn runs_text(v: &serde_json::Value) -> String {
    v["runs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["text"].as_str())
        .collect()
}

// Bozuk ya da aşırı büyük bir yanıt arayüzü ve kaydı şişirmesin. Gerçek sayfa 100 yayın ve
// yarım MB dolayındadır.
const MAX_RELEASE_BODY: usize = 8 << 20;
const MAX_RELEASE_ITEMS: usize = 500;
const MAX_RELEASE_TEXT: usize = 300;
const MAX_RELEASE_ID: usize = 128;
const MAX_RELEASE_URL: usize = 2048;
const MAX_RELEASE_THUMBS: usize = 16;
const MAX_RELEASE_TOKEN: usize = 16 << 10;

/// En çok `MAX_RELEASE_TEXT` karakter (bayt değil: harf ortadan bölünmez).
fn short_text(v: &serde_json::Value) -> String {
    runs_text(v).chars().take(MAX_RELEASE_TEXT).collect()
}

/// Diskografi yanıtını (İngilizce istenmiş) çözer. Yalnız kaynağın verdiği tür ve yıl
/// yazılır; tanınmayan alan boş kalır. Izgara yoksa (YouTube hatayı 200 ile ileti olarak
/// döndürür) ya da öğeler tanınmıyorsa sonuç "yayın yok" değil hatadır; boş ve devamsız
/// ızgara ise listenin bittiğini söyler.
pub fn parse_release_page(
    raw: &str,
    artist_id: &str,
    visitor: &str,
    artist_name: Option<&str>,
) -> Result<ReleasePage, ProviderError> {
    let bad = |m: &str| ProviderError::new(ErrorKind::Other, m.to_string());
    if raw.len() > MAX_RELEASE_BODY {
        return Err(bad("diskografi yanıtı çok büyük"));
    }
    let v: serde_json::Value = serde_json::from_str(raw)
        .map_err(|e| bad(&format!("diskografi yanıtı çözülemedi: {e}")))?;
    let grid = find_node(&v, "gridRenderer")
        .or_else(|| find_node(&v, "gridContinuation"))
        .ok_or_else(|| bad("diskografi yanıtında yayın listesi yok"))?;
    let items = grid["items"]
        .as_array()
        .ok_or_else(|| bad("diskografi listesinin yapısı tanınmadı"))?;
    if items.len() > MAX_RELEASE_ITEMS {
        return Err(bad("diskografi sayfasında çok fazla yayın var"));
    }
    let name = artist_name
        .map(str::to_string)
        .unwrap_or_else(|| short_text(&v["header"]["musicHeaderRenderer"]["title"]));
    let artists = if name.is_empty() {
        vec![]
    } else {
        vec![ArtistRef {
            id: Some(artist_id.to_string()),
            name: name.clone(),
        }]
    };
    let releases: Vec<AlbumSummary> = items
        .iter()
        .filter_map(|i| release_item(&i["musicTwoRowItemRenderer"], &artists))
        .collect();
    let next = find_node(&grid["continuations"], "nextContinuationData")
        .and_then(|c| c["continuation"].as_str())
        .filter(|c| !c.is_empty());
    if next.is_some_and(|c| c.len() > MAX_RELEASE_TOKEN) {
        return Err(bad("diskografinin devam belirteci çok uzun"));
    }
    if releases.is_empty() {
        // Yalnız yayın olmayan öğe (çalma listesi gibi) bilerek atlanmıştır; okunamayan yayın
        // "yayını yok" sayılıp kayıtlı listenin üstüne yazılmasın.
        let skipped = |i: &serde_json::Value| {
            release_id(&i["musicTwoRowItemRenderer"])
                .is_some_and(|id| !id.is_empty() && !id.starts_with("MPREb"))
        };
        if next.is_some() || !items.iter().all(skipped) {
            return Err(bad("diskografi sayfasında tanınan yayın yok"));
        }
    }
    let next = next.map(|c| {
        ReleaseToken {
            visitor: v["responseContext"]["visitorData"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= MAX_RELEASE_TOKEN)
                .unwrap_or(visitor)
                .to_string(),
            continuation: c.to_string(),
            artist: name,
        }
        .encode()
    });
    Ok(ReleasePage {
        releases,
        next,
        ordered: true,
    })
}

fn release_id(i: &serde_json::Value) -> Option<&str> {
    i["navigationEndpoint"]["browseEndpoint"]["browseId"].as_str()
}

fn release_item(i: &serde_json::Value, artists: &[ArtistRef]) -> Option<AlbumSummary> {
    let id = release_id(i)?;
    let title = short_text(&i["title"]);
    if !id.starts_with("MPREb") || id.len() > MAX_RELEASE_ID || title.is_empty() {
        return None;
    }
    let subtitle = runs_text(&i["subtitle"]);
    let (mut kind, mut year) = (None, None);
    for part in subtitle.split('•').map(str::trim) {
        match part {
            "Album" => kind = Some(AlbumKind::Album),
            "EP" => kind = Some(AlbumKind::Ep),
            "Single" => kind = Some(AlbumKind::Single),
            p if p.len() == 4 && p.bytes().all(|b| b.is_ascii_digit()) => {
                year = p
                    .parse()
                    .ok()
                    .filter(|y| (1900..=2100).contains(y))
                    .or(year);
            }
            _ => {}
        }
    }
    let px = |n: &serde_json::Value| n.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
    let thumbnails = find_node(&i["thumbnailRenderer"], "thumbnails")
        .and_then(|t| t.as_array())
        .into_iter()
        .flatten()
        .filter_map(|t| {
            Some(Thumbnail {
                url: t["url"]
                    .as_str()
                    .filter(|u| u.len() <= MAX_RELEASE_URL)?
                    .to_string(),
                width: px(&t["width"]),
                height: px(&t["height"]),
            })
        })
        .take(MAX_RELEASE_THUMBS)
        .collect();
    Some(AlbumSummary {
        provider: PROVIDER_ID.into(),
        id: id.to_string(),
        title,
        artists: artists.to_vec(),
        year,
        thumbnails,
        kind,
    })
}

pub fn map_artist_item(a: &ArtistItem) -> ArtistSummary {
    ArtistSummary {
        provider: PROVIDER_ID.into(),
        id: a.id.clone(),
        name: a.name.clone(),
        thumbnails: map_thumbs(&a.avatar),
    }
}

pub fn map_playlist_item(p: &MusicPlaylistItem) -> PlaylistSummary {
    PlaylistSummary {
        provider: PROVIDER_ID.into(),
        id: p.id.clone(),
        title: p.name.clone(),
        owner: p.channel.as_ref().map(|c| c.name.clone()),
        thumbnails: map_thumbs(&p.thumbnail),
        track_count: p.track_count.and_then(|n| u32::try_from(n).ok()),
    }
}

pub fn map_music_item(i: &MusicItem) -> Option<MediaItem> {
    match i {
        MusicItem::Track(t) => Some(MediaItem::Track(map_track(t))),
        MusicItem::Album(a) => Some(MediaItem::Album(map_album_item(a))),
        MusicItem::Artist(a) => Some(MediaItem::Artist(map_artist_item(a))),
        MusicItem::Playlist(p) => Some(MediaItem::Playlist(map_playlist_item(p))),
        MusicItem::User(_) => None,
    }
}

pub fn map_search(items: &[MusicItem]) -> SearchResults {
    let mut r = SearchResults {
        tracks: vec![],
        albums: vec![],
        artists: vec![],
        playlists: vec![],
    };
    for i in items {
        match i {
            MusicItem::Track(t) => r.tracks.push(map_track(t)),
            MusicItem::Album(a) => r.albums.push(map_album_item(a)),
            MusicItem::Artist(a) => r.artists.push(map_artist_item(a)),
            MusicItem::Playlist(p) => r.playlists.push(map_playlist_item(p)),
            MusicItem::User(_) => {}
        }
    }
    r
}

pub fn map_music_album(a: &MusicAlbum) -> Album {
    let summary = AlbumSummary {
        provider: PROVIDER_ID.into(),
        id: a.id.clone(),
        title: a.name.clone(),
        artists: map_artist_ids(&a.artists),
        year: a.year,
        thumbnails: map_thumbs(&a.cover),
        kind: album_kind(a.album_type),
    };
    // Albüm sayfasındaki şarkılar çoğunlukla albüm ve (bazen) sanatçı bilgisi taşımaz.
    let tracks = a
        .tracks
        .iter()
        .map(|t| {
            let mut m = map_track(t);
            if m.album.is_none() {
                m.album = Some(AlbumRef {
                    id: a.id.clone(),
                    name: a.name.clone(),
                });
            }
            if m.artists.is_empty() {
                m.artists = summary.artists.clone();
            }
            if m.thumbnails.is_empty() {
                m.thumbnails = summary.thumbnails.clone();
            }
            m
        })
        .collect();
    Album { summary, tracks }
}

pub fn map_music_artist(a: &MusicArtist) -> Artist {
    let top_tracks: Vec<Track> = a.tracks.iter().map(map_track).collect();
    let (singles, albums): (Vec<&AlbumItem>, Vec<&AlbumItem>) = a
        .albums
        .iter()
        .partition(|x| matches!(x.album_type, AlbumType::Single | AlbumType::Ep));
    Artist {
        subscriber_count: a.subscriber_count,
        summary: ArtistSummary {
            provider: PROVIDER_ID.into(),
            id: a.id.clone(),
            name: a.name.clone(),
            thumbnails: map_thumbs(&a.header_image),
        },
        // `radio()` bir şarkı kimliği bekler; sanatçının ilk popüler şarkısı tohum olur.
        radio_seed: top_tracks.first().map(|t| t.id.clone()),
        top_tracks,
        albums: albums.into_iter().map(map_album_item).collect(),
        singles: singles.into_iter().map(map_album_item).collect(),
        related: a.similar_artists.iter().map(map_artist_item).collect(),
        playlists: a.playlists.iter().map(map_playlist_item).collect(),
    }
}

pub fn map_music_playlist(p: &MusicPlaylist, tracks: &[TrackItem]) -> Playlist {
    Playlist {
        summary: PlaylistSummary {
            provider: PROVIDER_ID.into(),
            id: p.id.clone(),
            title: p.name.clone(),
            owner: p.channel.as_ref().map(|c| c.name.clone()),
            thumbnails: map_thumbs(&p.thumbnail),
            track_count: p.track_count.and_then(|n| u32::try_from(n).ok()),
        },
        tracks: tracks.iter().map(map_track).collect(),
    }
}

fn shelf(title: &str, items: Vec<MediaItem>) -> Option<HomeShelf> {
    if items.is_empty() {
        None
    } else {
        Some(HomeShelf {
            title: title.into(),
            items: items.into_iter().take(SHELF_LIMIT).collect(),
        })
    }
}

pub fn shelf_new_albums(albums: &[AlbumItem]) -> Option<HomeShelf> {
    shelf_from_albums(albums.iter().map(map_album_item).collect())
}

pub fn shelf_from_albums(albums: Vec<AlbumSummary>) -> Option<HomeShelf> {
    shelf(
        "Yeni çıkan albümler",
        albums.into_iter().map(MediaItem::Album).collect(),
    )
}

/// Genel ana sayfanın parçaları (bkz. `YtMusic::generic_home_parts`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GenericHome {
    /// Ülkede en çok dinlenen şarkılar (listeler yoksa yedek aramadan).
    pub popular: Vec<Track>,
    /// Ülke rafı başlığı ("Türkiye'de popüler").
    pub popular_title: String,
    /// Bölgenin yeni çıkan albüm ve single'ları.
    pub new_albums: Vec<AlbumSummary>,
    /// Ülke listeleri rafları (en çok dinlenenler, yükselenler, listeler, sanatçılar).
    pub charts: Vec<HomeShelf>,
}

/// Ülke listelerini raflara çevirir (en çok dinlenenler, yükselenler, listeler, sanatçılar).
/// `place`: bulunma hâlinde ülke adı ("Türkiye'de").
pub fn shelves_from_charts(c: &MusicCharts, place: &str) -> Vec<HomeShelf> {
    let mut v = vec![];
    v.extend(shelf(
        &format!("{place} en çok dinlenenler"),
        c.top_tracks
            .iter()
            .map(|t| MediaItem::Track(map_track(t)))
            .collect(),
    ));
    v.extend(chart_extra_shelves(c, place));
    v
}

/// En çok dinlenenler dışındaki liste rafları (o liste ana sayfada ayrı ülke rafıdır).
pub fn chart_extra_shelves(c: &MusicCharts, place: &str) -> Vec<HomeShelf> {
    [
        shelf(
            &format!("{place} yükselenler"),
            c.trending_tracks
                .iter()
                .map(|t| MediaItem::Track(map_track(t)))
                .collect(),
        ),
        shelf(
            "Popüler listeler",
            c.playlists
                .iter()
                .map(|p| MediaItem::Playlist(map_playlist_item(p)))
                .collect(),
        ),
        shelf(
            "Popüler sanatçılar",
            c.artists
                .iter()
                .map(|a| MediaItem::Artist(map_artist_item(a)))
                .collect(),
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Öneri metinleri; YouTube bazen yalnız öğe önerileri döndürür, o zaman öğe adları kullanılır.
pub fn suggestion_terms(s: &MusicSearchSuggestion) -> Vec<String> {
    let mut out: Vec<String> = s.terms.clone();
    if out.is_empty() {
        for i in &s.items {
            let name = match i {
                MusicItem::Track(t) => &t.name,
                MusicItem::Album(a) => &a.name,
                MusicItem::Artist(a) => &a.name,
                MusicItem::Playlist(p) => &p.name,
                MusicItem::User(_) => continue,
            };
            if !out.contains(name) {
                out.push(name.clone());
            }
        }
    }
    out
}

/// rustypipe hatalarını sağlayıcı hata türlerine eşler.
pub fn map_error(e: &Error) -> ProviderError {
    let kind = match e {
        Error::Extraction(ExtractionError::NotFound { .. }) => ErrorKind::NotFound,
        Error::Extraction(ExtractionError::Unavailable { .. }) => ErrorKind::Unavailable,
        Error::Extraction(_) => ErrorKind::Other,
        Error::Http(_) => ErrorKind::Network,
        Error::HttpStatus(404, _) => ErrorKind::NotFound,
        Error::HttpStatus(429, _) => ErrorKind::RateLimited,
        Error::HttpStatus(401 | 403, _) => ErrorKind::Auth,
        Error::HttpStatus(s, _) if *s >= 500 => ErrorKind::Network,
        Error::HttpStatus(..) => ErrorKind::Other,
        Error::Auth(_) => ErrorKind::Auth,
        Error::Other(_) => ErrorKind::Other,
    };
    ProviderError::new(kind, e.to_string())
}
