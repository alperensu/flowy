//! Sanatçı, albüm ve çalma listesi sayfalarının görünüm modelleri.

use flowy_plugin_api::{Album, Artist, Playlist, Track, best_thumbnail};

use super::home::ShelfVm;
use super::{LARGE_ART_PX, album_card, artist_card};

/// Sanatçı sayfasında gösterilen popüler şarkı sayısı.
pub const ARTIST_TOP: usize = 10;

/// Detay sayfası başlığı ve içeriği.
#[derive(Debug, Clone, Default)]
pub struct DetailVm {
    /// "Albüm", "Single", "Sanatçı", "Çalma listesi"
    pub eyebrow: String,
    pub title: String,
    pub subtitle: String,
    pub meta: String,
    pub art_url: String,
    pub tracks: Vec<Track>,
    pub shelves: Vec<ShelfVm>,
    /// Sanatçı sayfasının ilk sanatçı kimliği (albüm başlığındaki sanatçı bağlantısı).
    pub artist_id: String,
}

/// Toplam süre metni: "42 dk", "1 sa 5 dk".
pub fn total_duration(tracks: &[Track]) -> String {
    let ms: u64 = tracks.iter().filter_map(|t| t.duration_ms).sum();
    let min = ms.div_ceil(60_000);
    if min == 0 {
        String::new()
    } else if min >= 60 {
        format!("{} sa {} dk", min / 60, min % 60)
    } else {
        format!("{min} dk")
    }
}

fn join_meta(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ")
}

fn count_text(n: usize) -> String {
    format!("{n} şarkı")
}

pub fn album_vm(a: &Album) -> DetailVm {
    let s = &a.summary;
    DetailVm {
        eyebrow: if a.tracks.len() <= 3 {
            "Single".into()
        } else {
            "Albüm".into()
        },
        title: s.title.clone(),
        subtitle: s
            .artists
            .iter()
            .map(|x| x.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        meta: join_meta(&[
            s.year.map(|y| y.to_string()).unwrap_or_default(),
            count_text(a.tracks.len()),
            total_duration(&a.tracks),
        ]),
        art_url: best_thumbnail(&s.thumbnails, LARGE_ART_PX)
            .map(|t| t.url.clone())
            .unwrap_or_default(),
        tracks: a.tracks.clone(),
        shelves: vec![],
        artist_id: s
            .artists
            .iter()
            .find_map(|x| x.id.clone())
            .unwrap_or_default(),
    }
}

pub fn artist_vm(a: &Artist) -> DetailVm {
    let mut shelves = Vec::new();
    let mut push = |title: &str, items: Vec<crate::CardItem>| {
        if !items.is_empty() {
            shelves.push(ShelfVm {
                title: title.into(),
                items,
            });
        }
    };
    push("Albümler", a.albums.iter().map(album_card).collect());
    push("Single'lar", a.singles.iter().map(album_card).collect());
    push(
        "Benzer sanatçılar",
        a.related.iter().map(artist_card).collect(),
    );
    DetailVm {
        eyebrow: "Sanatçı".into(),
        title: a.summary.name.clone(),
        subtitle: String::new(),
        meta: String::new(),
        art_url: best_thumbnail(&a.summary.thumbnails, LARGE_ART_PX)
            .map(|t| t.url.clone())
            .unwrap_or_default(),
        tracks: a.top_tracks.iter().take(ARTIST_TOP).cloned().collect(),
        shelves,
        artist_id: a.summary.id.clone(),
    }
}

pub fn playlist_vm(p: &Playlist) -> DetailVm {
    let s = &p.summary;
    DetailVm {
        eyebrow: "Çalma listesi".into(),
        title: s.title.clone(),
        subtitle: s.owner.clone().unwrap_or_default(),
        meta: join_meta(&[count_text(p.tracks.len()), total_duration(&p.tracks)]),
        art_url: best_thumbnail(&s.thumbnails, LARGE_ART_PX)
            .map(|t| t.url.clone())
            .unwrap_or_default(),
        tracks: p.tracks.clone(),
        shelves: vec![],
        artist_id: String::new(),
    }
}

/// Yerel liste veya beğenilenler: kapak ilk şarkınınki.
pub fn local_vm(eyebrow: &str, title: &str, tracks: Vec<Track>) -> DetailVm {
    let art_url = tracks
        .first()
        .and_then(|t| t.best_thumbnail(LARGE_ART_PX))
        .map(|t| t.url.clone())
        .unwrap_or_default();
    DetailVm {
        eyebrow: eyebrow.into(),
        title: title.into(),
        subtitle: String::new(),
        meta: join_meta(&[count_text(tracks.len()), total_duration(&tracks)]),
        art_url,
        tracks,
        shelves: vec![],
        artist_id: String::new(),
    }
}
