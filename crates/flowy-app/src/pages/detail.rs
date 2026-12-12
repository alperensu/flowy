//! Sanatçı, albüm ve çalma listesi sayfalarının görünüm modelleri.

use flowy_plugin_api::{Album, Artist, Playlist, Track};

use super::home::ShelfVm;
use super::{album_card, artist_card, large_art_url};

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

pub fn join_meta(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ")
}

pub fn count_text(n: usize) -> String {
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
        art_url: large_art_url(&s.thumbnails),
        tracks: a.tracks.clone(),
        shelves: vec![],
        artist_id: s
            .artists
            .iter()
            .find_map(|x| x.id.clone())
            .unwrap_or_default(),
    }
}

/// Yalnız yayın biçimini anlatan ayraç içerikleri (şarkıyı değiştirmez).
const TITLE_NOISE: [&str; 12] = [
    "official",
    "audio",
    "video",
    "lyric",
    "visualizer",
    "hd",
    "4k",
    "klip",
    "resmi",
    "sözleri",
    "sozleri",
    "music",
];

/// Karşılaştırma için başlık: sanatçı öneki ("Sezen Aksu - ") ve yalnız biçim bildiren
/// ayraçlar ("(Official Audio)", "[Lyrics]") atılır, küçük harfe çevrilir. "(Canlı)",
/// "(Remix)" ya da başlığın parçası olan ayraçlar ("(I Can't Get No) Satisfaction")
/// korunur; farklı şarkılar birleşmez.
pub fn title_key(title: &str, artist: &str) -> String {
    let mut t = title.trim();
    let lower_artist = artist.to_lowercase();
    if let Some((head, rest)) = t.split_once(" - ")
        && head.trim().to_lowercase() == lower_artist
    {
        t = rest;
    }
    let lower = t.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut rest = lower.as_str();
    while let Some(open) = rest.find(['(', '[']) {
        let close_ch = if rest[open..].starts_with('(') {
            ')'
        } else {
            ']'
        };
        let Some(len) = rest[open..].find(close_ch) else {
            break;
        };
        let inner = &rest[open + 1..open + len];
        out.push_str(&rest[..open]);
        let noise = inner
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| TITLE_NOISE.iter().any(|n| w.starts_with(n)));
        if !noise {
            out.push_str(&rest[open..=open + len]);
        }
        rest = &rest[open + len + 1..];
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Kullanıcı yüklemesi söz videosu işareti (albümsüz kayıtlarda aranır).
fn is_lyric_upload(title: &str) -> bool {
    let t = title.to_lowercase();
    ["lyrics", "lyric video", "sözleri", "karaoke"]
        .iter()
        .any(|m| t.contains(m))
}

/// Sanatçının popüler şarkıları: aynı başlık bir kez (albümlü kayıt yeğlenir), albümsüz söz
/// videoları çıkarılır, albümsüz diğer kayıtlar sona alınır; en çok `n` şarkı.
pub fn popular_tracks(tracks: &[Track], artist: &str, n: usize) -> Vec<Track> {
    let mut picked: Vec<(String, Track)> = Vec::new();
    for t in tracks {
        if t.album.is_none() && is_lyric_upload(&t.title) {
            continue;
        }
        let key = title_key(&t.title, artist);
        // Boş anahtar (yalnız biçim ayracından oluşan başlık): hiçbir şeyle birleştirme.
        let existing = if key.is_empty() {
            None
        } else {
            picked.iter_mut().find(|(k, _)| *k == key)
        };
        match existing {
            Some((_, kept)) => {
                if kept.album.is_none() && t.album.is_some() {
                    *kept = t.clone();
                }
            }
            None => picked.push((key, t.clone())),
        }
    }
    let (mut with_album, without): (Vec<_>, Vec<_>) = picked
        .into_iter()
        .map(|(_, t)| t)
        .partition(|t| t.album.is_some());
    with_album.extend(without);
    with_album.truncate(n);
    with_album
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
        art_url: large_art_url(&a.summary.thumbnails),
        tracks: popular_tracks(&a.top_tracks, &a.summary.name, ARTIST_TOP),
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
        art_url: large_art_url(&s.thumbnails),
        tracks: p.tracks.clone(),
        shelves: vec![],
        artist_id: String::new(),
    }
}

/// Yerel liste veya beğenilenler: kapak ilk şarkınınki.
pub fn local_vm(eyebrow: &str, title: &str, tracks: Vec<Track>) -> DetailVm {
    let art_url = tracks
        .first()
        .map(|t| large_art_url(&t.thumbnails))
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
