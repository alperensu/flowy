//! rustypipe türlerinden `flowy-plugin-api` modellerine saf eşlemeler.

use flowy_plugin_api::{
    Album, AlbumRef, AlbumSummary, Artist, ArtistRef, ArtistSummary, ErrorKind, HomeShelf,
    MediaItem, Playlist, PlaylistSummary, ProviderError, SearchResults, Thumbnail, Track,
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
            }
            (Some(_), c) => group.push(c),
        }
    }
    out.push_str(&group); // unclosed bracket: keep its text
    out
}

/// Title key: bracketed and trailing "feat./ft." credits removed, Turkish-folded.
fn title_key(s: &str) -> String {
    let s = strip_feat_brackets(s);
    let lower = s.to_lowercase();
    let cut = [" feat.", " feat ", " ft.", " ft ", " featuring "]
        .iter()
        .filter_map(|k| lower.find(k))
        .min();
    match cut {
        Some(i) if s.is_char_boundary(i) => fold(&s[..i]),
        _ => fold(&s),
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

/// Folded alphanumeric tokens of `s` (split on anything that is not a letter or digit).
fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .map(fold)
        .filter(|t| !t.is_empty())
        .collect()
}

/// Token sequences that mark a lower-quality variant of a track.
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
    &["lyric"],
];

fn has_seq(hay: &[String], seq: &[&str]) -> bool {
    hay.windows(seq.len())
        .any(|w| w.iter().zip(seq).all(|(a, b)| a == b))
}

/// Relevance of `t` to the query (higher is better): token coverage of the query in
/// title + artists, exact/near title match, artist match, a small bonus for official
/// songs and "official audio"/Topic uploads, and a penalty for karaoke/cover/sped up/...
/// variants unless the query asks for them.
fn relevance(q_tokens: &[String], t: &Track, is_song: bool) -> f64 {
    if q_tokens.is_empty() {
        return 0.0;
    }
    let t_tokens = tokens(&t.title);
    let artists: Vec<String> = t.artists.iter().map(|a| artist_key(&a.name)).collect();
    let mut hay = t_tokens.clone();
    for a in &t.artists {
        hay.extend(tokens(&a.name));
    }
    let joined = hay.join(" ");
    let hit = q_tokens
        .iter()
        .filter(|q| hay.contains(q) || (q.len() >= 4 && joined.contains(q.as_str())))
        .count();
    let mut score = 10.0 * hit as f64 / q_tokens.len() as f64;

    let q_key = q_tokens.concat();
    let title = title_key(&t.title);
    if !title.is_empty() {
        if title == q_key {
            score += 4.0;
        } else if title.len() >= 3 && (q_key.contains(&title) || title.contains(&q_key)) {
            score += 2.0;
        }
    }
    if artists
        .iter()
        .any(|a| a.len() >= 2 && q_key.contains(a.as_str()))
    {
        score += 1.5;
    }
    if is_song {
        score += 0.5;
    }
    let lower = t.title.to_lowercase();
    if lower.contains("official audio") || t.artists.iter().any(|a| a.name.ends_with(" - Topic")) {
        score += 0.3;
    }
    if BAD_MARKERS
        .iter()
        .any(|m| has_seq(&t_tokens, m) && !has_seq(q_tokens, m))
    {
        score -= 3.0;
    }
    score
}

/// Dedupes like [`merge_tracks`], then orders every candidate by relevance to `query`
/// (score minus a small penalty for YouTube's own rank within its category, which also
/// breaks ties in YouTube's order). Songs and videos compete on equal terms, so a video
/// that matches the query exactly outranks unrelated songs.
pub fn merge_ranked(query: &str, songs: Vec<Track>, videos: Vec<Track>) -> Vec<Track> {
    let n_songs = songs.len();
    let merged = merge_tracks(songs, videos);
    let q_tokens = tokens(query);
    let mut scored: Vec<(f64, Track)> = merged
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let is_song = i < n_songs;
            let rank = if is_song { i } else { i - n_songs };
            let score = relevance(&q_tokens, &t, is_song) - 0.02 * rank as f64;
            (score, t)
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
    }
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
    shelf(
        "Yeni çıkan albümler",
        albums
            .iter()
            .map(|a| MediaItem::Album(map_album_item(a)))
            .collect(),
    )
}

/// Ülke listelerini raflara çevirir (en çok dinlenenler, yükselenler, listeler, sanatçılar).
pub fn shelves_from_charts(c: &MusicCharts) -> Vec<HomeShelf> {
    [
        shelf(
            "Türkiye'de en çok dinlenenler",
            c.top_tracks
                .iter()
                .map(|t| MediaItem::Track(map_track(t)))
                .collect(),
        ),
        shelf(
            "Türkiye'de yükselenler",
            c.trending_tracks
                .iter()
                .map(|t| MediaItem::Track(map_track(t)))
                .collect(),
        ),
        shelf(
            "Türkiye listeleri",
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
