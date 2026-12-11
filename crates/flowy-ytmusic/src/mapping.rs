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

/// Karşılaştırma anahtarı: küçük harf, yalnız harf/rakam (Türkçe `İ`/`I` dahil).
fn norm_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .filter(|c| *c != '\u{307}')
        .collect()
}

fn title_artist_key(t: &Track) -> Option<String> {
    let artist = t.artists.first()?;
    let (title, artist) = (norm_key(&t.title), norm_key(&artist.name));
    (!title.is_empty() && !artist.is_empty()).then(|| format!("{title}|{artist}"))
}

/// Şarkı sonuçlarının ardına video sonuçlarını ekler. Aynı video kimliği ya da şarkı
/// sürümüyle aynı (başlık + ilk sanatçı) olan videolar atılır; sıra korunur.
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
