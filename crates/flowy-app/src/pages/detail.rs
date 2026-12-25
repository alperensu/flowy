//! Sanatçı, albüm ve çalma listesi sayfalarının görünüm modelleri.

use crate::i18n::{mark, t, tf, tn};
use flowy_plugin_api::{Album, AlbumSummary, Artist, Playlist, Thumbnail, Track};

use super::home::ShelfVm;
use super::{artist_card, large_art_url, playlist_card};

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
    pub artist_subscribers: Option<u64>,
    /// Sanatçı sayfasının kendi rafları (diskografi yanıtı gelene kadar gösterilir).
    pub albums: Vec<AlbumSummary>,
    pub singles: Vec<AlbumSummary>,
    /// Sanatçının görselleri (geniş başlık için).
    pub artist_thumbs: Vec<Thumbnail>,
}

/// Compact notation for public audience counts in the active interface language.
pub fn compact_audience(count: u64) -> String {
    compact_audience_in(count, crate::i18n::active())
}

/// Magnitude suffixes (thousand, million, billion, trillion) and the decimal mark of a
/// language: Turkish "B/Mn/Mr/Tr", English and Japanese "K/M/B/T" with a point, the other
/// catalogs the same letters with a comma.
fn audience_style(lang: &str) -> ([&'static str; 4], char) {
    match lang {
        "tr" => (["B", "Mn", "Mr", "Tr"], ','),
        "en" | "ja" => (["K", "M", "B", "T"], '.'),
        _ => (["K", "M", "B", "T"], ','),
    }
}

pub fn compact_audience_in(count: u64, lang: &str) -> String {
    let (units, mark) = audience_style(lang);
    let mut value = u128::from(count);
    for (scale, unit) in [
        (1_000_000_000_000u128, units[3]),
        (1_000_000_000, units[2]),
        (1_000_000, units[1]),
        (1_000, units[0]),
    ] {
        // Values that round to 1,000 at the lower unit start the next unit.
        if value >= scale - scale / 2_000 {
            if value < scale * 10 - scale / 20 {
                let tenths = (value * 10 + scale / 2) / scale;
                if tenths % 10 != 0 {
                    return format!("{}{mark}{} {unit}", tenths / 10, tenths % 10);
                }
            }
            value = (value + scale / 2) / scale;
            return format!("{value} {unit}");
        }
    }
    value.to_string()
}

pub fn audience_text(count: Option<u64>) -> String {
    count.map_or_else(|| "—".into(), compact_audience)
}

/// "YouTube: 1,2 Mn · Flowy: 340 · Sen: 12": only the known numbers (zero counts as unknown
/// for the Flowy and personal parts). Empty when nothing is known.
pub fn now_stats_line(youtube: Option<u64>, flowy: Option<u64>, mine: Option<u64>) -> String {
    let nonzero = |n: Option<u64>| n.filter(|n| *n > 0);
    let parts: Vec<String> = [
        ("YouTube", youtube.filter(|n| *n > 0).map(compact_audience)),
        ("Flowy", nonzero(flowy).map(grouped_count)),
        ("Sen", nonzero(mine).map(grouped_count)),
    ]
    .into_iter()
    .filter_map(|(label, v)| v.map(|v| format!("{label}: {v}")))
    .collect();
    parts.join(" · ")
}

/// Exact count with Turkish thousands dots: "12.345".
pub fn grouped_count(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    out
}

/// One stat chip under the artist header (`None` value = still loading).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChipVm {
    pub label: String,
    pub value: Option<String>,
}

/// What the artist page knows about its listeners. `None` = not loaded yet,
/// `Some(None)` = loaded but unavailable ("—").
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArtistStatsVm {
    pub youtube_subscribers: Option<u64>,
    /// YouTube Music's own "monthly audience" figure for the artist.
    pub youtube_monthly: Option<Option<u64>>,
    pub spotify: Option<Option<u64>>,
    pub flowy_month: Option<Option<u64>>,
    pub personal: Option<flowy_store::ArtistListeningStats>,
}

impl ArtistStatsVm {
    /// Sanatçı adının altındaki tek satır: bilinen aylık dinleyici ve abone sayısı.
    pub fn header_line(&self) -> String {
        let monthly = self
            .youtube_monthly
            .flatten()
            .map(|n| tf("{n} aylık dinleyici", &[("n", &compact_audience(n))]));
        let subscribers = self
            .youtube_subscribers
            .map(|n| tf("{n} abone", &[("n", &compact_audience(n))]));
        join_meta(&[monthly.unwrap_or_default(), subscribers.unwrap_or_default()])
    }

    /// Public audience numbers (everyone), then the user's own numbers.
    pub fn chips(&self) -> (Vec<ChipVm>, Vec<ChipVm>) {
        let chip = |label: &str, value: Option<String>| ChipVm {
            label: label.into(),
            value,
        };
        let mut audience = Vec::new();
        // Aylık kitle bulunamadıysa çip gizlenir; abone sayısı her zaman kalır.
        if self.youtube_monthly != Some(None) {
            audience.push(chip(
                t("YouTube Music · aylık dinleyici"),
                self.youtube_monthly.map(audience_text),
            ));
        }
        audience.push(chip(
            t("YouTube · abone"),
            Some(audience_text(self.youtube_subscribers)),
        ));
        // Spotify sayısı bulunamadıysa (güvenilir eşleşme yok ya da istek başarısız) çip
        // gösterilmez: "—" bir bilgi vermez. Yüklenirken iskelet olarak kalır.
        if self.spotify != Some(None) {
            audience.push(chip(
                t("Spotify · aylık dinleyici"),
                self.spotify.map(audience_text),
            ));
        }
        audience.push(chip(
            t("Flowy · bu ay (tüm dinleyiciler)"),
            self.flowy_month
                .map(|n| n.map_or_else(|| "—".into(), grouped_count)),
        ));
        let mut personal = vec![chip(
            t("Senin dinlemen · son 30 gün"),
            self.personal
                .as_ref()
                .map(|p| grouped_count(p.plays_last_30_days)),
        )];
        if let Some(p) = &self.personal {
            if let Some(t) = &p.top_track {
                personal.push(chip(
                    &format!(
                        "Senin en çok dinlediğin şarkı · son {} gün",
                        flowy_store::ARTIST_TOP_WINDOW_DAYS
                    ),
                    Some(t.clone()),
                ));
            }
            if let Some(d) = p.first_listen {
                personal.push(chip(t("İlk dinlemen"), Some(d.label())));
            }
        }
        (audience, personal)
    }
}

/// Toplam süre metni: "42 dk", "1 sa 5 dk".
pub fn total_duration(tracks: &[Track]) -> String {
    let ms: u64 = tracks.iter().filter_map(|t| t.duration_ms).sum();
    let min = ms.div_ceil(60_000);
    if min == 0 {
        String::new()
    } else if min >= 60 {
        tf("{h} sa {m} dk", &[("h", &(min / 60)), ("m", &(min % 60))])
    } else {
        tf("{n} dk", &[("n", &min)])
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
    tn("{n} şarkı", n)
}

pub fn album_vm(a: &Album) -> DetailVm {
    let s = &a.summary;
    DetailVm {
        eyebrow: if a.tracks.len() <= 3 {
            t("Single").into()
        } else {
            t("Albüm").into()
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
        ..Default::default()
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
    push(
        mark("Çalma listeleri"),
        a.playlists.iter().map(playlist_card).collect(),
    );
    push(
        mark("Benzer sanatçılar"),
        a.related.iter().map(artist_card).collect(),
    );
    DetailVm {
        eyebrow: t("Sanatçı").into(),
        title: a.summary.name.clone(),
        subtitle: String::new(),
        meta: String::new(),
        art_url: large_art_url(&a.summary.thumbnails),
        tracks: popular_tracks(&a.top_tracks, &a.summary.name, ARTIST_TOP),
        shelves,
        artist_id: a.summary.id.clone(),
        artist_subscribers: a.subscriber_count,
        albums: a.albums.clone(),
        singles: a.singles.clone(),
        artist_thumbs: a.summary.thumbnails.clone(),
    }
}

pub fn playlist_vm(p: &Playlist) -> DetailVm {
    let s = &p.summary;
    DetailVm {
        eyebrow: t("Çalma listesi").into(),
        title: s.title.clone(),
        subtitle: s.owner.clone().unwrap_or_default(),
        meta: join_meta(&[count_text(p.tracks.len()), total_duration(&p.tracks)]),
        art_url: large_art_url(&s.thumbnails),
        tracks: p.tracks.clone(),
        shelves: vec![],
        artist_id: String::new(),
        ..Default::default()
    }
}

/// Yerel liste, beğenilenler ya da indirilmiş koleksiyonun yerel kaydı: kapak ilk dört farklı
/// albüm kapağından mozaik (dörtten azsa ilk şarkınınki). Beğenilenlerin kapağı arayüzde
/// çizilen kalp karosudur (adres boş).
pub fn local_vm(eyebrow: &str, title: &str, tracks: Vec<Track>) -> DetailVm {
    let art_url = super::mosaic_art_url(&tracks, super::LARGE_ART_PX);
    DetailVm {
        eyebrow: eyebrow.into(),
        title: title.into(),
        subtitle: String::new(),
        meta: join_meta(&[count_text(tracks.len()), total_duration(&tracks)]),
        art_url,
        tracks,
        shelves: vec![],
        artist_id: String::new(),
        ..Default::default()
    }
}

#[cfg(test)]
mod audience_tests {
    use super::*;

    #[test]
    fn formats_counts_with_turkish_units_and_decimal_comma() {
        for (count, text) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1 B"),
            (845_123, "845 B"),
            (999_999, "1 Mn"),
            (1_234_567, "1,2 Mn"),
            (1_250_000, "1,3 Mn"),
            (1_000_000_000, "1 Mr"),
        ] {
            assert_eq!(compact_audience(count), text);
        }
        assert_eq!(audience_text(None), "—");
    }

    #[test]
    fn now_stats_line_hides_unknown_parts() {
        assert_eq!(
            now_stats_line(Some(1_234_567), Some(340), Some(12)),
            "YouTube: 1,2 Mn · Flowy: 340 · Sen: 12"
        );
        assert_eq!(
            now_stats_line(None, Some(12_345), Some(3)),
            "Flowy: 12.345 · Sen: 3"
        );
        assert_eq!(now_stats_line(Some(845_123), None, None), "YouTube: 845 B");
        assert_eq!(now_stats_line(Some(0), Some(0), Some(0)), "");
        assert_eq!(now_stats_line(None, None, None), "");
    }

    #[test]
    fn audience_counts_follow_the_language() {
        for (lang, count, text) in [
            ("tr", 2_300_000, "2,3 Mn"),
            ("tr", 41_200_000, "41 Mn"),
            ("tr", 951_000, "951 B"),
            ("en", 2_300_000, "2.3 M"),
            ("en", 951_000, "951 K"),
            ("en", 1_500_000_000, "1.5 B"),
            ("de", 2_300_000, "2,3 M"),
            ("ja", 12_000, "12 K"),
            ("en", 845, "845"),
        ] {
            assert_eq!(compact_audience_in(count, lang), text, "{lang} {count}");
        }
    }

    #[test]
    fn groups_exact_counts_with_dots() {
        for (count, text) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1.000"),
            (12_345, "12.345"),
            (1_234_567, "1.234.567"),
        ] {
            assert_eq!(grouped_count(count), text);
        }
    }

    #[test]
    fn chips_keep_public_and_personal_numbers_apart() {
        let (audience, personal) = ArtistStatsVm::default().chips();
        // Aylık kitle ve Spotify yüklenirken iskelet; abone sayısı bilinmiyorsa "—".
        assert_eq!(audience.len(), 4);
        assert!(audience[0].value.is_none());
        assert_eq!(audience[1].value.as_deref(), Some("—"));
        assert!(audience[2].value.is_none() && audience[3].value.is_none());
        assert_eq!(personal.len(), 1);
        assert!(personal[0].value.is_none());
        let vm = ArtistStatsVm {
            youtube_subscribers: Some(1_234_567),
            youtube_monthly: Some(Some(2_300_000)),
            spotify: Some(Some(41_200_000)),
            flowy_month: Some(Some(12_345)),
            personal: Some(flowy_store::ArtistListeningStats {
                plays_last_30_days: 7,
                top_track: Some("Şarkı".into()),
                first_listen: None,
            }),
        };
        let (audience, personal) = vm.chips();
        let values: Vec<_> = audience.iter().map(|c| c.value.clone().unwrap()).collect();
        assert_eq!(values, ["2,3 Mn", "1,2 Mn", "41 Mn", "12.345"]);
        assert!(audience[0].label.starts_with("YouTube Music · aylık"));
        assert!(audience[2].label.starts_with("Spotify"));
        assert!(audience[3].label.starts_with("Flowy · bu ay"));
        // Bulunamayan kaynaklar gizlenir; abone sayısı kalır.
        let none = ArtistStatsVm {
            youtube_subscribers: Some(5_000),
            youtube_monthly: Some(None),
            spotify: Some(None),
            ..Default::default()
        };
        let labels: Vec<_> = none.chips().0.into_iter().map(|c| c.label).collect();
        assert_eq!(labels.len(), 2);
        assert!(labels[0].starts_with("YouTube · abone"));
        assert_eq!(personal.len(), 2);
        assert!(personal.iter().all(|c| c.label.starts_with("Senin")));
        assert_eq!(personal[0].value.as_deref(), Some("7"));
        assert_eq!(
            personal[1].label,
            "Senin en çok dinlediğin şarkı · son 90 gün"
        );
    }
}
