//! Sayfalar: saf görünüm modeli eşlemeleri (test edilir) ve UI iş parçacığındaki sayfa durumu.
//!
//! Sunucudan gelen metinler her zaman düz metin olarak gösterilir (Slint `Text`).

pub(crate) mod account_library;
pub mod automatic;
mod chords_ui;
pub mod controller;
pub mod detail;
pub mod devices;
pub mod discography;
pub mod downloads;
pub mod enrich;
pub mod home;
pub mod home_filter;
pub mod import;
pub mod library;
pub mod local_music;
mod lyrics;
pub use lyrics::line_fill;
pub mod now_panel;
pub mod personal;
mod playlist;
mod profile_sync;
mod prompts;
pub(crate) mod row_sync;
pub mod search;
pub mod settings;
pub mod share;
pub mod share_file;
pub mod sidebar_artists;
pub mod track_details;

use std::collections::HashSet;

use flowy_core::{AppCommand, QueueSource, track_key};
use flowy_plugin_api::{
    AlbumKind, AlbumSummary, ArtistSummary, Lyrics, LyricsLine, MediaItem, PlaylistSummary,
    Thumbnail, Track, best_thumbnail,
};
use slint::{Image, ModelRc, SharedString, VecModel};

use crate::bridge::format_ms;
use crate::i18n::{mark, t, tf, tn};
use crate::{ArtistLink, CardItem, MenuEntry, Page, PaletteItem, TrackRow};

/// Liste satırı küçük resmi (36 px satır, yüksek DPI için iki katı).
pub const ROW_ART_PX: u32 = 72;
/// Kart kapağı (152 px kart görseli).
pub const CARD_ART_PX: u32 = 160;
/// Telefon kart kapağı isteği (ekranda ~480 fiziksel px).
pub const PHONE_CARD_ART_PX: u32 = crate::images::PHONE_CARD_REQUEST_PX;
/// Kart kapağı isteği: telefonda yüksek yoğunluklu ekran için büyük, masaüstünde 160.
pub fn card_art_px() -> u32 {
    if cfg!(target_os = "android") {
        PHONE_CARD_ART_PX
    } else {
        CARD_ART_PX
    }
}
/// Büyük kapak (Şimdi Çalıyor, detay başlığı).
pub const LARGE_ART_PX: u32 = 480;

fn thumb_url(thumbs: &[Thumbnail], px: u32) -> SharedString {
    best_thumbnail(thumbs, px)
        .map(|t| SharedString::from(t.url.as_str()))
        .unwrap_or_default()
}

/// Google görsel sunucusu (`lh3/yt3.googleusercontent.com`, `ggpht`) adresindeki
/// `=wN-hN` boyut ekini `px` ile değiştirir: sunucu istenen boyutta üretir, küçük bir
/// kaynağı büyütüp bulanıklaştırmak gerekmez. Diğer adresler aynen döner.
pub fn sized_thumb(url: &str, px: u32) -> String {
    let google = reqwest::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some_and(|h| {
                ["googleusercontent.com", "ggpht.com"].iter().any(|domain| {
                    h == *domain || h.strip_suffix(*domain).is_some_and(|s| s.ends_with('.'))
                })
            })
    });
    let Some(eq) = url.rfind('=') else {
        return url.to_string();
    };
    let tail = &url[eq + 1..];
    let mut parts = tail.splitn(3, '-');
    let (Some(w), Some(h)) = (parts.next(), parts.next()) else {
        return url.to_string();
    };
    let num = |s: &str, c: char| {
        s.strip_prefix(c)
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    if !google || !num(w, 'w') || !num(h, 'h') {
        return url.to_string();
    }
    let rest = parts.next().map(|r| format!("-{r}")).unwrap_or_default();
    format!("{}=w{px}-h{px}{rest}", &url[..eq])
}

/// Şimdi Çalıyor kapağı (en çok 400 px gösterilir; yüksek DPI için 2 kat).
pub const NOW_ART_PX: u32 = 800;

/// Şimdi Çalıyor kapağı için adresler: önce yüksek çözünürlüklü aday, alınamazsa
/// kullanılacak yedek. Google görselleri istenen boyutta üretilir; YouTube video
/// küçük resimlerinde `maxresdefault` denenir (her videoda yoktur), yedek en iyi küçük resim.
pub fn now_art_urls(thumbs: &[Thumbnail]) -> (String, Option<String>) {
    let Some(best) = thumbs
        .iter()
        .max_by_key(|t| u64::from(t.width) * u64::from(t.height))
    else {
        return (String::new(), None);
    };
    let url = best.url.as_str();
    if reqwest::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "https" && u.host_str() == Some("i.ytimg.com") && u.path().starts_with("/vi/")
    }) {
        let base = url.split('?').next().unwrap_or(url);
        if let Some(slash) = base.rfind('/') {
            let file = &base[slash + 1..];
            if file != "maxresdefault.jpg" && file.ends_with(".jpg") {
                let hi = format!("{}/maxresdefault.jpg", &base[..slash]);
                return (hi, Some(url.to_string()));
            }
        }
        return (url.to_string(), None);
    }
    (sized_thumb(url, NOW_ART_PX), None)
}

/// Büyük kapak (detay başlığı, Şimdi Çalıyor) adresi: en uygun küçük resim, boyutu
/// `LARGE_ART_PX`'e ayarlanmış.
pub fn large_art_url(thumbs: &[Thumbnail]) -> String {
    best_thumbnail(thumbs, LARGE_ART_PX)
        .map(|t| sized_thumb(&t.url, LARGE_ART_PX))
        .unwrap_or_default()
}

/// Telefonda liste sayfasının kapağı ekranın yaklaşık üçte ikisidir (~700 fiziksel px):
/// `LARGE_ART_PX` bulanık kalır. `url` sayfanın kapak adresidir; dönen adres ve boyut Şimdi
/// Çalıyor kapağınınkiyle aynıdır, indirilmiş şarkının kapağı çevrimdışı da bulunur. Dört
/// parçalı mozaiğin parçaları (480 px) zaten yeter, yalnız birleşik görüntü büyür.
pub fn phone_detail_art(url: &str) -> (String, u32) {
    let single = match crate::images::parse_mosaic(url) {
        Some((_, urls)) if urls.len() == 1 => urls[0],
        Some(_) => return (url.to_string(), NOW_ART_PX),
        None => url,
    };
    if single.starts_with(flowy_store::LAN_COVER_URL_PREFIX) {
        return (url.to_string(), NOW_ART_PX);
    }
    (sized_thumb(single, NOW_ART_PX), NOW_ART_PX)
}

/// Mozaik için tek seferde okunacak ilk şarkı sayısı (veritabanı sorgusu sınırı). Bu aralıkta dört
/// uygun kapak yoksa yine de eldeki liste sonuna kadar taranır (`mosaic_art_url` sınır koymaz).
pub const MOSAIC_SCAN: usize = 200;

/// Görsel yüklemeyen liste kapağı: ilk dört farklı albüm kapağından 2x2 mozaik; dörtten azsa
/// ilk şarkının kapağı (tek parça). `tile_px` parçaların istendiği boyut (`ROW_ART_PX`,
/// `CARD_ART_PX` ya da `LARGE_ART_PX`); kapak yoksa boş.
pub fn mosaic_art_url<'a>(tracks: impl IntoIterator<Item = &'a Track>, tile_px: u32) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut urls: Vec<String> = Vec::with_capacity(4);
    // Telefon kartı (512): dört parçalı mozaikte her parça kartın yarısıdır (256); tek parça tam.
    let part_px = if tile_px == PHONE_CARD_ART_PX {
        tile_px / 2
    } else {
        tile_px
    };
    let mut first: Option<&Track> = None;
    for t in tracks {
        let url = if tile_px == LARGE_ART_PX {
            large_art_url(&t.thumbnails)
        } else {
            thumb_url(&t.thumbnails, part_px).to_string()
        };
        if url.is_empty() {
            continue;
        }
        // Aynı albümün şarkıları (ya da aynı kapak) bir kez sayılır.
        let album = t
            .album
            .as_ref()
            .map(|a| a.id.trim())
            .filter(|id| !id.is_empty())
            .map(|id| format!("a:{id}"));
        // Kümeler yalnız aday KABUL edilince güncellenir; reddedilen aday sonrakini engellemez.
        let url_key = format!("u:{url}");
        let fresh = !seen.contains(&url_key) && album.as_ref().is_none_or(|a| !seen.contains(a));
        if fresh {
            seen.insert(url_key);
            if let Some(a) = album {
                seen.insert(a);
            }
            urls.push(url);
            first.get_or_insert(t);
            if urls.len() == 4 {
                break;
            }
        }
    }
    if urls.len() < 4 {
        urls.truncate(1);
        if part_px != tile_px
            && let Some(t) = first
        {
            urls[0] = thumb_url(&t.thumbnails, tile_px).to_string();
        }
        return crate::images::mosaic_key(tile_px, &urls);
    }
    crate::images::mosaic_key(part_px, &urls)
}

/// Ekranda gösterilen sunucu/kullanıcı metninin üst sınırı (karakter).
pub const DISPLAY_MAX_CHARS: usize = 300;

/// Görünümü sahteleyebilecek karakter mi: C0/C1 denetim karakterleri (sekme hariç) ve
/// yön değiştirme/yalıtma karakterleri (U+202A–202E, U+2066–2069).
pub fn is_unsafe_char(c: char) -> bool {
    // Ortak temizleyici (yön işaretleri U+061C, U+200E, U+200F dahil); sekme kalır.
    c != '\t' && flowy_import::is_unsafe_text_char(c)
}

/// Güvenli görüntü metni: tehlikeli karakterler atılır, `max` karaktere kırpılır.
pub fn safe_text(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !is_unsafe_char(*c))
        .take(max)
        .collect()
}

/// Geri bildirim gönderim satır sonu üst sınırı (sunucu embed'iyle aynı: 30).
pub const FEEDBACK_SATIR_SINIRI: usize = 30;

/// Geri bildirim metni (gönderim): `\r\n` ve `\r` satır sonuna çevrilir, boşluklu boş satırlar
/// boşalır, art arda boş satırlar tek boş satıra iner, satır sonu en fazla
/// `FEEDBACK_SATIR_SINIRI` (fazlası boşluk olur) ve sonuç en fazla `max` kod noktasıdır.
/// Tehlikeli karakterler atılır; `\n` korunur. (`safe_text` satır sonlarını da atar.)
pub fn feedback_safe_text(s: &str, max: usize) -> String {
    let normal = s.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::new();
    let mut any = false;
    let mut prev_blank = false;
    let mut newlines = 0usize;
    for line in normal.split('\n') {
        let temiz: String = line.chars().filter(|c| !is_unsafe_char(*c)).collect();
        let bos = temiz.chars().all(|c| c == ' ' || c == '\t');
        if bos && (prev_blank || !any) {
            continue;
        }
        if any {
            if newlines < FEEDBACK_SATIR_SINIRI {
                out.push('\n');
                newlines += 1;
            } else {
                out.push(' ');
            }
        }
        if !bos {
            out.push_str(&temiz);
        }
        any = true;
        prev_blank = bos;
    }
    out.chars().take(max).collect()
}

/// Geri bildirim sınırının birimi: kod noktası (sunucu `[...metin].length` ile aynısını sayar).
pub fn feedback_points(s: &str) -> usize {
    s.chars().count()
}

/// Metin `max` kod noktasını aşıyorsa, fazlalığı yazımın olduğu yerden (caret öncesinden) atar.
/// Döner: `(yeni metin, yeni caret bayt konumu)`; sınır içindeyse `None`.
/// Caret sonrasındaki mevcut metne dokunulmaz; caret öncesi yetmezse sondan kırpılır.
pub fn feedback_fit(text: &str, caret: usize, max: usize) -> Option<(String, usize)> {
    // Büyük yapıştırmada önce sayım (bellek ayırmadan) yapılır; çıktı tavanı `max` kod noktasıdır.
    let total = feedback_points(text);
    if total <= max {
        return None;
    }
    let mut excess = total - max;
    let mut at = caret.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let (head, tail) = text.split_at(at);
    // Caret öncesinden sondan kes: `cut`'ıncı son karakterin başlangıcı yeni sonu verir.
    let cut_head = excess.min(feedback_points(head));
    let head_end = if cut_head == 0 {
        head.len()
    } else {
        head.char_indices()
            .rev()
            .nth(cut_head - 1)
            .map_or(0, |(i, _)| i)
    };
    excess -= cut_head;
    let tail_keep = feedback_points(tail).saturating_sub(excess);
    let tail_end = tail
        .char_indices()
        .map(|(i, _)| i)
        .nth(tail_keep)
        .unwrap_or(tail.len());
    let mut out = String::with_capacity(max.saturating_mul(4).min(head_end + tail_end));
    out.push_str(&head[..head_end]);
    let caret_new = out.len();
    out.push_str(&tail[..tail_end]);
    Some((out, caret_new))
}

/// Sunucu metnini Slint'e vermeden önce temizler ve 300 karakterle sınırlar.
pub fn ui_text(s: &str) -> SharedString {
    if s.len() <= DISPLAY_MAX_CHARS && !s.chars().any(is_unsafe_char) {
        return s.into();
    }
    safe_text(s, DISPLAY_MAX_CHARS).into()
}

/// Düz sözler için sınırlar.
pub const PLAIN_LYRICS_MAX_BYTES: usize = 64 * 1024;
pub const PLAIN_LYRICS_MAX_LINES: usize = 2000;
const PLAIN_LYRICS_MAX_LINE_CHARS: usize = 1000;

/// Düz sözleri satırlara böler: en çok 64 KiB, 2000 satır, satır başına 1000 karakter;
/// denetim ve yön değiştirme karakterleri atılır. Tek büyük metin düzeni yavaşlatmasın.
pub fn plain_lyric_lines(s: &str) -> Vec<SharedString> {
    let mut end = s.len().min(PLAIN_LYRICS_MAX_BYTES);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end]
        .lines()
        .take(PLAIN_LYRICS_MAX_LINES)
        .map(|l| safe_text(l.trim_end_matches('\r'), PLAIN_LYRICS_MAX_LINE_CHARS).into())
        .collect()
}

/// Şimdi çalıyor kartlarındaki (benzer şarkılar) kapak boyutu: telefonda büyük kart kapağı,
/// masaüstünde satır boyutu.
pub fn panel_art_px() -> u32 {
    if cfg!(target_os = "android") {
        PHONE_CARD_ART_PX
    } else {
        ROW_ART_PX
    }
}

pub fn panel_art_url(t: &Track) -> SharedString {
    panel_art_url_at(&t.thumbnails, panel_art_px())
}

/// `px` boyutundaki kapağın adresi: listede yeterince büyüğü varsa o (ana sayfa kartlarıyla
/// ortak), yoksa sunucudan bu boyut istenir.
pub fn panel_art_url_at(thumbs: &[Thumbnail], px: u32) -> SharedString {
    best_thumbnail(thumbs, px)
        .map(|t| {
            if t.width < px {
                sized_thumb(&t.url, px).into()
            } else {
                t.url.as_str().into()
            }
        })
        .unwrap_or_default()
}

pub fn row_art_url(t: &Track) -> SharedString {
    thumb_url(&t.thumbnails, ROW_ART_PX)
}

/// Sanatçı listesi → arayüz bağlantıları. Kimliği olmayan (veya boş) sanatçı düz metin kalır
/// (`id` boş); adı boş olanlar atlanır.
pub fn artist_links(artists: &[flowy_plugin_api::ArtistRef]) -> ModelRc<ArtistLink> {
    let links: Vec<ArtistLink> = artists
        .iter()
        .filter_map(|a| {
            let name = ui_text(&a.name);
            if name.is_empty() {
                return None;
            }
            let id =
                a.id.as_deref()
                    .filter(|i| !i.trim().is_empty())
                    .map(ui_text)
                    .unwrap_or_default();
            Some(ArtistLink { name, id })
        })
        .collect();
    ModelRc::new(VecModel::from(links))
}

/// `Track` → tablo satırı. `number` 1'den başlar; 0 verilirse boş kalır.
pub fn track_row(t: &Track, number: usize, liked: bool) -> TrackRow {
    TrackRow {
        key: track_key(t).into(),
        number: if number > 0 {
            number.to_string().into()
        } else {
            SharedString::new()
        },
        title: ui_text(&t.title),
        artist: ui_text(&t.artist_line()),
        artists: artist_links(&t.artists),
        album: t
            .album
            .as_ref()
            .map(|a| ui_text(&a.name))
            .unwrap_or_default(),
        album_id: t
            .album
            .as_ref()
            .map(|a| a.id.as_str().into())
            .unwrap_or_default(),
        duration: t.duration_ms.map(format_ms).unwrap_or_default(),
        plays: t
            .view_count
            .map(detail::compact_audience)
            .unwrap_or_default()
            .into(),
        explicit: t.explicit,
        liked,
        art: Image::default(),
        art_url: thumb_url(&t.thumbnails, ROW_ART_PX),
        dl: downloads::DL_NONE,
        dl_progress: 0.0,
        dimmed: false,
        unavailable: false,
        // Kişisel puan ve not satır kurulunca `decorate_rows` ile yazılır.
        rating: 0,
        note: SharedString::new(),
        // Yalnız eklenme zamanı bilinen yerel listede dolar.
        added: SharedString::new(),
    }
}

fn album_kind_label(kind: AlbumKind) -> &'static str {
    match kind {
        AlbumKind::Album => t("Albüm"),
        AlbumKind::Ep => t("EP"),
        AlbumKind::Single => t("Single"),
    }
}

/// "Single · 2026": türü ve yılı, bilinen kadarıyla (sağlayıcı tam tarih vermiyor).
pub fn release_line(a: &AlbumSummary) -> String {
    a.kind
        .map(|k| album_kind_label(k).to_string())
        .into_iter()
        .chain(a.year.map(|y| y.to_string()))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Sanatçının kendi sayfasındaki yayın kartı: sanatçı adı yinelenmez.
pub fn release_card(a: &AlbumSummary) -> CardItem {
    CardItem {
        subtitle: release_line(a).into(),
        ..album_card(a)
    }
}

/// Sanatçı başlığının geniş görseli: (adres, istenecek uzun kenar). Kaynak geniş görsel
/// vermiyorsa `None` (kare kanal resmi enlemesine büyütülmez).
pub fn artist_hero_art(thumbs: &[Thumbnail], phone: bool) -> Option<(String, u32)> {
    // Telefonda görsel dikey bir alana kırpılır: yüksekliği yetsin diye daha büyüğü istenir.
    let want = if phone {
        crate::images::HERO_PHONE_PX
    } else {
        crate::images::HERO_PX
    };
    let mut wide: Vec<&Thumbnail> = thumbs
        .iter()
        .filter(|t| {
            t.width >= 800 && t.height > 0 && u64::from(t.width) * 2 >= u64::from(t.height) * 3
        })
        .collect();
    wide.sort_by_key(|t| t.width);
    wide.iter()
        .find(|t| t.width >= want)
        .or(wide.last())
        .map(|t| (t.url.clone(), want))
}

pub fn album_card(a: &AlbumSummary) -> CardItem {
    let artists = a
        .artists
        .iter()
        .map(|x| x.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    // "Single · 2026 · Sanatçı": tür ve yıl biliniyorsa (sağlayıcı tam tarih vermiyor).
    let subtitle = a
        .kind
        .map(|k| album_kind_label(k).to_string())
        .into_iter()
        .chain(a.year.map(|y| y.to_string()))
        .chain(Some(artists).filter(|s| !s.is_empty()))
        .collect::<Vec<_>>()
        .join(" · ");
    CardItem {
        kind: "album".into(),
        id: a.id.as_str().into(),
        title: ui_text(&a.title),
        subtitle: ui_text(&subtitle),
        round: false,
        art: Image::default(),
        art_url: thumb_url(&a.thumbnails, card_art_px()),
        pinned: false,
    }
}

pub fn artist_card(a: &ArtistSummary) -> CardItem {
    CardItem {
        kind: "artist".into(),
        id: a.id.as_str().into(),
        title: ui_text(&a.name),
        subtitle: t("Sanatçı").into(),
        round: true,
        art: Image::default(),
        art_url: thumb_url(&a.thumbnails, card_art_px()),
        pinned: false,
    }
}

pub fn playlist_card(p: &PlaylistSummary) -> CardItem {
    let subtitle = match (&p.owner, p.track_count) {
        (Some(o), Some(n)) => format!("{o} · {}", tn("{n} şarkı", n as usize)),
        (Some(o), None) => o.clone(),
        (None, Some(n)) => tn("{n} şarkı", n as usize),
        (None, None) => t("Çalma listesi").into(),
    };
    CardItem {
        kind: "playlist".into(),
        id: p.id.as_str().into(),
        title: ui_text(&p.title),
        subtitle: ui_text(&subtitle),
        round: false,
        art: Image::default(),
        art_url: thumb_url(&p.thumbnails, card_art_px()),
        pinned: false,
    }
}

pub fn track_card(t: &Track) -> CardItem {
    CardItem {
        kind: "track".into(),
        id: track_key(t).into(),
        title: ui_text(&t.title),
        subtitle: ui_text(&t.artist_line()),
        round: false,
        art: Image::default(),
        art_url: thumb_url(&t.thumbnails, card_art_px()),
        pinned: false,
    }
}

pub fn media_card(m: &MediaItem) -> CardItem {
    match m {
        MediaItem::Track(t) => track_card(t),
        MediaItem::Album(a) => album_card(a),
        MediaItem::Artist(a) => artist_card(a),
        MediaItem::Playlist(p) => playlist_card(p),
    }
}

/// Kart tıklanınca gidilecek sayfa (şarkı kartı gezinmez, çalar).
pub fn card_route(kind: &str, id: &str) -> Option<(Page, String)> {
    let page = match kind {
        "album" => Page::Album,
        "artist" => Page::Artist,
        "playlist" => Page::Playlist,
        "local" => return Some((Page::Playlist, format!("{LOCAL_PREFIX}{id}"))),
        "liked" => return Some((Page::Playlist, LIKED_ROUTE.into())),
        "locallib" => return Some((Page::Playlist, LOCAL_LIBRARY_ROUTE.into())),
        // Kitaplık → Cihazlarımdan: kartın kimliği doğrudan rota.
        "lanhost" | "lanlist" | "lanlikes"
            if matches!(PlaylistRoute::parse(id), Some(PlaylistRoute::Lan { .. })) =>
        {
            return Some((Page::Playlist, id.to_string()));
        }
        "smart" if matches!(PlaylistRoute::parse(id), Some(PlaylistRoute::Smart(_))) => {
            return Some((Page::Playlist, id.to_string()));
        }
        "automatic" if automatic::Route::parse(id).is_some() => {
            return Some((Page::Playlist, id.to_string()));
        }
        "folder" => return Some((Page::Library, format!("{FOLDER_PREFIX}{id}"))),
        _ => return None,
    };
    Some((page, id.to_string()))
}

// --- Rotalar ---

pub const LIKED_ROUTE: &str = "liked";
/// "Yerel müzik" sayfası (Kitaplık kartı): bilgisayardaki klasörlerden gelen şarkılar.
pub const LOCAL_LIBRARY_ROUTE: &str = "yerel-muzik";
pub const LOCAL_PREFIX: &str = "local:";
/// Kitaplık → Cihazlarımdan rotaları: `lan:<bilgisayar>`, `lan:<bilgisayar>/likes`,
/// `lan:<bilgisayar>/p/<liste>`.
pub const LAN_PREFIX: &str = "lan:";
pub const FOLDER_PREFIX: &str = "folder:";
pub const SMART_PREFIX: &str = "smart:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SmartPlaylist {
    OfflineReady,
    RecentFavorites,
    ForgottenLikes,
    NewDiscoveries,
    ReplayedLately,
    NightListens,
    OldFlames,
    NeverSkipped,
    MonthDiscoveries,
}

/// Yeni akıllı listelerin görünmesi için gereken en az şarkı sayısı.
pub const SMART_MIN_TRACKS: usize = 5;

impl SmartPlaylist {
    /// Dinleme geçmişine dayalı akıllı listeler. Çevrimdışı liste dosyalardan türetilir.
    pub const ALL: [SmartPlaylist; 8] = [
        SmartPlaylist::RecentFavorites,
        SmartPlaylist::ForgottenLikes,
        SmartPlaylist::NewDiscoveries,
        SmartPlaylist::ReplayedLately,
        SmartPlaylist::NightListens,
        SmartPlaylist::OldFlames,
        SmartPlaylist::NeverSkipped,
        SmartPlaylist::MonthDiscoveries,
    ];

    pub fn route_id(self) -> &'static str {
        match self {
            SmartPlaylist::OfflineReady => "smart:offline-ready",
            SmartPlaylist::RecentFavorites => "smart:recent-favorites",
            SmartPlaylist::ForgottenLikes => "smart:forgotten-likes",
            SmartPlaylist::NewDiscoveries => "smart:new-discoveries",
            SmartPlaylist::ReplayedLately => "smart:replayed-lately",
            SmartPlaylist::NightListens => "smart:night-listens",
            SmartPlaylist::OldFlames => "smart:old-flames",
            SmartPlaylist::NeverSkipped => "smart:never-skipped",
            SmartPlaylist::MonthDiscoveries => "smart:month-discoveries",
        }
    }

    /// Kaynak (Türkçe) ad; çeviri için `display_title`.
    pub fn title(self) -> &'static str {
        match self {
            SmartPlaylist::OfflineReady => "Çevrimdışı hazır",
            SmartPlaylist::RecentFavorites => "Son 30 günün favorileri",
            SmartPlaylist::ForgottenLikes => "Unutulan beğeniler",
            SmartPlaylist::NewDiscoveries => "Yeni keşifler",
            SmartPlaylist::ReplayedLately => "Tekrar tekrar",
            SmartPlaylist::NightListens => "Gece dinlediklerin",
            SmartPlaylist::OldFlames => "Eski aşklar",
            SmartPlaylist::NeverSkipped => "Hiç atlamadıkların",
            SmartPlaylist::MonthDiscoveries => "Bu ayın keşifleri",
        }
    }

    /// Arayüz dilindeki ad.
    pub fn display_title(self) -> &'static str {
        match self {
            SmartPlaylist::OfflineReady => t("Çevrimdışı hazır"),
            SmartPlaylist::RecentFavorites => t("Son 30 günün favorileri"),
            SmartPlaylist::ForgottenLikes => t("Unutulan beğeniler"),
            SmartPlaylist::NewDiscoveries => t("Yeni keşifler"),
            SmartPlaylist::ReplayedLately => t("Tekrar tekrar"),
            SmartPlaylist::NightListens => t("Gece dinlediklerin"),
            SmartPlaylist::OldFlames => t("Eski aşklar"),
            SmartPlaylist::NeverSkipped => t("Hiç atlamadıkların"),
            SmartPlaylist::MonthDiscoveries => t("Bu ayın keşifleri"),
        }
    }

    /// Tek satırlık açıklama (arayüz dilinde).
    pub fn description(self) -> &'static str {
        match self {
            SmartPlaylist::OfflineReady => t("İnternet olmadan çalabileceğin şarkılar"),
            SmartPlaylist::RecentFavorites => t("Son 30 günde en çok çaldıkların"),
            SmartPlaylist::ForgottenLikes => t("Beğendiğin ama uzun süredir açmadıkların"),
            SmartPlaylist::NewDiscoveries => t("Son iki haftada ilk kez dinlediklerin"),
            SmartPlaylist::ReplayedLately => t("Son iki haftada defalarca açtıkların"),
            SmartPlaylist::NightListens => t("Gece 22.00 ile 04.00 arasında çaldıkların"),
            SmartPlaylist::OldFlames => t("Aylar önce çok çaldığın, sonra unuttukların"),
            SmartPlaylist::NeverSkipped => t("Hep sonuna kadar dinlediğin şarkılar"),
            SmartPlaylist::MonthDiscoveries => t("Bu ay ilk kez duyup tekrar açtıkların"),
        }
    }

    /// Listenin görünmesi için gereken en az şarkı: ilk üçü hep görünür, yenileri yeterli
    /// geçmiş birikince.
    pub fn min_tracks(self) -> usize {
        match self {
            SmartPlaylist::OfflineReady => 1,
            SmartPlaylist::RecentFavorites
            | SmartPlaylist::ForgottenLikes
            | SmartPlaylist::NewDiscoveries => 0,
            _ => SMART_MIN_TRACKS,
        }
    }

    /// Şarkıları cihazdaki dinleme geçmişinden okur (en çok 50-100 şarkı).
    pub fn tracks(self, st: &flowy_store::Store) -> anyhow::Result<Vec<Track>> {
        match self {
            SmartPlaylist::OfflineReady => st.offline_ready_tracks(),
            SmartPlaylist::RecentFavorites => st.recent_favorites(),
            SmartPlaylist::ForgottenLikes => st.forgotten_likes(),
            SmartPlaylist::NewDiscoveries => st.new_discoveries(),
            SmartPlaylist::ReplayedLately => st.replayed_lately(),
            SmartPlaylist::NightListens => st.night_listens(),
            SmartPlaylist::OldFlames => st.old_flames(),
            SmartPlaylist::NeverSkipped => st.never_skipped(),
            SmartPlaylist::MonthDiscoveries => st.month_discoveries(),
        }
    }

    fn parse(id: &str) -> Option<SmartPlaylist> {
        Self::ALL
            .into_iter()
            .chain(std::iter::once(SmartPlaylist::OfflineReady))
            .find(|playlist| playlist.route_id() == id)
    }
}

/// Görünen bir akıllı liste ve kapağı (`mosaic_art_url`: ilk dört farklı şarkının kapağı;
/// kapak yoksa boş, arayüz simgeyi gösterir).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartEntry {
    pub playlist: SmartPlaylist,
    pub cover: String,
}

/// Şarkıları okunmuş bir akıllı listeyi kapağıyla birlikte döndürür; yeterli şarkı yoksa `None`.
pub fn smart_entry(playlist: SmartPlaylist, tracks: &[Track], tile_px: u32) -> Option<SmartEntry> {
    (tracks.len() >= playlist.min_tracks()).then(|| SmartEntry {
        playlist,
        cover: mosaic_art_url(tracks, tile_px),
    })
}

/// Görünür akıllı listeler (şarkı sayısı yetmeyenler gizlenir), sırayla. Okuma hatası listeyi
/// boş sayar.
pub fn smart_entries(st: &flowy_store::Store, tile_px: u32) -> Vec<SmartEntry> {
    SmartPlaylist::ALL
        .into_iter()
        .chain(std::iter::once(SmartPlaylist::OfflineReady))
        .filter_map(|playlist| {
            let tracks = playlist.tracks(st).unwrap_or_else(|e| {
                crate::warn(format!("akıllı liste okunamadı: {e:#}"));
                Vec::new()
            });
            smart_entry(playlist, &tracks, tile_px)
        })
        .collect()
}

/// Çalma listesi sayfasının kaynağı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistRoute {
    Liked,
    /// Yerel müzik kitaplığı (`LOCAL_LIBRARY_ROUTE`).
    LocalLibrary,
    Smart(SmartPlaylist),
    Automatic(automatic::Route),
    Local(i64),
    /// Bağlı bir bilgisayarın şarkıları, listesi ya da beğenileri (salt okunur).
    Lan {
        host: String,
        view: LanView,
    },
    Remote(String),
}

/// Bağlı bilgisayar sayfasının içeriği.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LanView {
    All,
    Likes,
    Playlist(String),
}

impl LanView {
    /// Rota kimliği: `lan:` + bilgisayar kimliği + görünüm.
    pub fn route_id(&self, host: &str) -> String {
        match self {
            LanView::All => format!("{LAN_PREFIX}{host}"),
            LanView::Likes => format!("{LAN_PREFIX}{host}/likes"),
            LanView::Playlist(id) => format!("{LAN_PREFIX}{host}/p/{id}"),
        }
    }
}

impl PlaylistRoute {
    pub fn parse(id: &str) -> Option<PlaylistRoute> {
        if id == LIKED_ROUTE {
            return Some(PlaylistRoute::Liked);
        }
        if id == LOCAL_LIBRARY_ROUTE {
            return Some(PlaylistRoute::LocalLibrary);
        }
        if let Some(playlist) = SmartPlaylist::parse(id) {
            return Some(PlaylistRoute::Smart(playlist));
        }
        if id.starts_with(automatic::PREFIX) {
            return automatic::Route::parse(id).map(PlaylistRoute::Automatic);
        }
        if let Some(n) = id.strip_prefix(LOCAL_PREFIX) {
            return n.parse().ok().map(PlaylistRoute::Local);
        }
        if let Some(rest) = id.strip_prefix(LAN_PREFIX) {
            let mut parts = rest.split('/');
            let host = parts.next().filter(|h| flowy_store::is_uuid_like(h))?;
            let view = match (parts.next(), parts.next(), parts.next()) {
                (None, _, _) => LanView::All,
                (Some("likes"), None, _) => LanView::Likes,
                (Some("p"), Some(p), None) if flowy_store::is_lan_list_id(p) => {
                    LanView::Playlist(p.to_string())
                }
                _ => return None,
            };
            return Some(PlaylistRoute::Lan {
                host: host.to_string(),
                view,
            });
        }
        if id.is_empty() {
            return None;
        }
        Some(PlaylistRoute::Remote(id.to_string()))
    }

    pub fn source(&self) -> QueueSource {
        match self {
            PlaylistRoute::Liked => QueueSource::Liked,
            PlaylistRoute::LocalLibrary => QueueSource::Playlist(LOCAL_LIBRARY_ROUTE.to_string()),
            PlaylistRoute::Smart(playlist) => {
                QueueSource::Playlist(playlist.route_id().to_string())
            }
            PlaylistRoute::Local(n) => QueueSource::Playlist(format!("{LOCAL_PREFIX}{n}")),
            PlaylistRoute::Automatic(route) => QueueSource::Automatic(route.key()),
            PlaylistRoute::Lan { host, view } => QueueSource::Playlist(view.route_id(host)),
            PlaylistRoute::Remote(id) => QueueSource::Playlist(id.clone()),
        }
    }
}

// --- Bağlam menüsü ---

/// Şarkı bağlam menüsü eylemleri; `MenuEntry.action` bu sıradır.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    AddLast,
    AddNext,
    AddToPlaylist,
    Like,
    Radio,
    GoArtist,
    GoAlbum,
    RemoveFromPlaylist,
    /// İndir ya da (indirilmişse / iniyorsa) indirilenlerden kaldır.
    Download,
    RemoveDownload,
    BlockTrack,
    /// Alt menü: puan ver (eylemler `personal::RATE_BASE`..).
    Rate,
    /// Not ekle / düzenle (iletişim kutusu).
    Note,
    /// Alt menü: etiketler (eylemler `personal::TAG_NEW`, `TAG_BASE`..).
    Tags,
    /// "Şarkı ayrıntıları": sağlayıcı, kimlik, akış ve önbellek bilgisi.
    Details,
    /// "Başka kayıt seç": aynı şarkının başka bir yüklemesini seç (hatırlanır).
    OtherRecording,
    /// "Arkadaşa gönder": şarkıyı `.flowy-share` dosyasına yazar (ayar açıkken).
    ShareFile,
    /// "Kart olarak paylaş": şarkı kartını (görsel) açar.
    ShareCard,
    RejectRecommendation,
    Snooze,
    SongTrim,
}

impl MenuAction {
    pub const ALL: [MenuAction; 21] = [
        MenuAction::AddLast,
        MenuAction::AddNext,
        MenuAction::AddToPlaylist,
        MenuAction::Like,
        MenuAction::Radio,
        MenuAction::GoArtist,
        MenuAction::GoAlbum,
        MenuAction::RemoveFromPlaylist,
        MenuAction::Download,
        MenuAction::RemoveDownload,
        MenuAction::BlockTrack,
        MenuAction::Rate,
        MenuAction::Note,
        MenuAction::Tags,
        MenuAction::Details,
        MenuAction::OtherRecording,
        MenuAction::ShareFile,
        MenuAction::ShareCard,
        MenuAction::RejectRecommendation,
        MenuAction::Snooze,
        MenuAction::SongTrim,
    ];

    pub fn from_index(i: i32) -> Option<MenuAction> {
        usize::try_from(i)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
    }

    pub fn index(self) -> i32 {
        Self::ALL.iter().position(|a| *a == self).unwrap_or(0) as i32
    }
}

/// Menü eyleminin sonucu.
#[derive(Debug, Clone)]
// Komut tek seferlik üretilir ve hemen gönderilir; kutulamak 7 çağrı yerini gereksiz büyütür.
#[allow(clippy::large_enum_variant)]
pub enum MenuEffect {
    Command(AppCommand),
    Navigate(Page, String),
    /// Liste seçiciyi aç.
    PickPlaylist,
    /// Yerel listeden bu konumdaki şarkıyı çıkar.
    RemoveFromPlaylist,
    BlockTrack,
    /// Not ekle / düzenle iletişim kutusunu aç.
    EditNote,
    Details,
    OtherRecording,
    ShareFile,
    ShareCard,
    /// Bağlı bilgisayardan çevrimdışı indir (`true`) ya da çevrimdışı kopyayı kaldır (`false`).
    LanOffline(Track, bool),
    OpenSongTrim,
}

/// "Sanatçıya git" alt menüsündeki sanatçılar: `GO_ARTIST_BASE + sıra`.
pub const GO_ARTIST_BASE: i32 = 50_000;

/// Şarkının sayfası açılabilen sanatçıları (kimlik, ad); yinelenenler bir kez.
pub fn track_artists(t: &Track) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for a in &t.artists {
        if let Some(id) = a.id.as_ref().filter(|id| !id.is_empty())
            && !out.iter().any(|(x, _)| x == id)
        {
            out.push((id.clone(), a.name.clone()));
        }
    }
    out
}

fn first_artist_id(t: &Track) -> Option<&str> {
    t.artists.iter().find_map(|a| a.id.as_deref())
}

/// Şarkı için menü öğeleri. Yerel listedeyse "Listeden çıkar" eklenir. Sanatçı/albüm
/// kimliği yoksa ilgili öğe devre dışıdır.
///
/// `dl`: şarkının indirme kodu (`downloads::DL_*`); indirilmiş, iniyor ya da duraklatılmışsa
/// "İndirilenlerden kaldır", aksi halde "İndir" gösterilir.
pub fn menu_entries(t: &Track, liked: bool, in_local_playlist: bool, dl: i32) -> Vec<MenuEntry> {
    menu_entries_with(t, liked, in_local_playlist, dl, None).0
}

/// [`menu_entries`] ve kişisel giriş grubu (Puan ver, Not, Etiketler: yıkıcı gruptan önce) ile
/// her ana girişin alt menüsü (alt menüsü olmayanda boş). `personal` yoksa grup eklenmez.
pub fn menu_entries_with(
    t: &Track,
    liked: bool,
    in_local_playlist: bool,
    dl: i32,
    personal: Option<&personal::PersonalFacts>,
) -> (Vec<MenuEntry>, Vec<Vec<MenuEntry>>) {
    menu_entries_with_share(
        t,
        liked,
        in_local_playlist,
        dl,
        personal,
        share_file::export_enabled(),
    )
}

/// [`menu_entries_with`]; `share_file`: "Arkadaşa gönder" girişi gösterilsin mi (ayar açık).
pub fn menu_entries_with_share(
    t: &Track,
    liked: bool,
    in_local_playlist: bool,
    dl: i32,
    personal: Option<&personal::PersonalFacts>,
    share_file: bool,
) -> (Vec<MenuEntry>, Vec<Vec<MenuEntry>>) {
    // Gruplar: sıra | liste/beğeni/radyo | gezinme | yıkıcı.
    let entry = |a: MenuAction, label: &str, enabled: bool, icon: &str, group: i32| MenuEntry {
        label: label.into(),
        action: a.index(),
        enabled,
        icon: icon.into(),
        group,
        danger: matches!(
            a,
            MenuAction::RemoveFromPlaylist | MenuAction::RemoveDownload | MenuAction::BlockTrack
        ),
        ..Default::default()
    };
    let mut v = vec![
        entry(
            MenuAction::AddLast,
            crate::i18n::t("Sıraya ekle"),
            true,
            "list-plus",
            0,
        ),
        entry(
            MenuAction::AddNext,
            crate::i18n::t("Sonra çal"),
            true,
            "skip-forward",
            0,
        ),
        entry(
            MenuAction::AddToPlaylist,
            crate::i18n::t("Listeye ekle"),
            true,
            "plus",
            1,
        ),
        entry(
            MenuAction::Like,
            if liked {
                crate::i18n::t("Beğeniyi kaldır")
            } else {
                crate::i18n::t("Beğen")
            },
            true,
            if liked { "heart-fill" } else { "heart" },
            1,
        ),
        entry(
            MenuAction::Radio,
            crate::i18n::t("Radyo başlat"),
            true,
            "radio",
            1,
        ),
        if matches!(
            dl,
            downloads::DL_DONE | downloads::DL_ACTIVE | downloads::DL_PAUSED
        ) {
            entry(
                MenuAction::RemoveDownload,
                crate::i18n::t("İndirilenlerden kaldır"),
                true,
                "trash-2",
                1,
            )
        } else {
            entry(
                MenuAction::Download,
                crate::i18n::t("İndir"),
                true,
                "download",
                1,
            )
        },
        entry(
            MenuAction::GoArtist,
            crate::i18n::t("Sanatçıya git"),
            first_artist_id(t).is_some(),
            "user-round",
            2,
        ),
        entry(
            MenuAction::GoAlbum,
            crate::i18n::t("Albüme git"),
            t.album.as_ref().is_some_and(|a| !a.id.is_empty()),
            "disc-album",
            2,
        ),
        entry(
            MenuAction::Details,
            crate::i18n::t("Şarkı ayrıntıları"),
            true,
            "audio-lines",
            2,
        ),
        entry(
            MenuAction::OtherRecording,
            crate::i18n::t("Başka kayıt seç"),
            true,
            "disc-3",
            2,
        ),
        entry(
            MenuAction::ShareCard,
            crate::i18n::t("Kart olarak paylaş"),
            true,
            "share-2",
            2,
        ),
    ];
    // Ayar kapalıyken giriş hiç görünmez.
    if share_file {
        let at = v
            .iter()
            .position(|e| e.group == 2)
            .map_or(v.len(), |i| i + v.iter().filter(|e| e.group == 2).count());
        v.insert(
            at,
            entry(
                MenuAction::ShareFile,
                crate::i18n::t("Arkadaşa gönder"),
                true,
                "share-2",
                2,
            ),
        );
    }
    if flowy_core::is_local(t) {
        // Yerel dosyanın radyosu, indirmesi, başka kaydı ve paylaşım dosyası yok: bunlar
        // YouTube Music kimliği ister. Bağlı bilgisayardan gelen şarkı ise çevrimdışı
        // indirilebilir (kopya bu bilgisayarda kalır).
        let lan = t.provider == flowy_store::LAN_PROVIDER;
        v.retain(|e| {
            !matches!(
                MenuAction::from_index(e.action),
                Some(MenuAction::Radio | MenuAction::OtherRecording | MenuAction::ShareFile)
            ) && (lan
                || !matches!(
                    MenuAction::from_index(e.action),
                    Some(MenuAction::Download | MenuAction::RemoveDownload)
                ))
        });
        if lan {
            for e in &mut v {
                match MenuAction::from_index(e.action) {
                    Some(MenuAction::Download) => {
                        e.label = crate::i18n::t("Çevrimdışı indir").into();
                    }
                    Some(MenuAction::RemoveDownload) => {
                        e.label = crate::i18n::t("Çevrimdışı kopyayı kaldır").into();
                    }
                    _ => {}
                }
            }
        }
    }
    v.push(entry(
        MenuAction::RejectRecommendation,
        crate::i18n::t("Bunu önerme"),
        true,
        "x",
        3,
    ));
    v.push(entry(
        MenuAction::Snooze,
        crate::i18n::t("30 gün önerme"),
        true,
        "clock-3",
        3,
    ));
    if in_local_playlist {
        v.push(entry(
            MenuAction::RemoveFromPlaylist,
            crate::i18n::t("Listeden çıkar"),
            true,
            "trash-2",
            3,
        ));
    }
    v.push(entry(
        MenuAction::BlockTrack,
        "Bunu bir daha çalma",
        true,
        "x",
        3,
    ));
    let mut subs = vec![Vec::new(); v.len()];
    // Birden çok sanatçı: hangisine gidileceği alt menüden seçilir.
    let artists = track_artists(t);
    if artists.len() > 1
        && let Some(at) = v
            .iter()
            .position(|e| e.action == MenuAction::GoArtist.index())
    {
        v[at].submenu = true;
        subs[at] = artists
            .iter()
            .enumerate()
            .map(|(i, (_, name))| MenuEntry {
                label: ui_text(name),
                action: GO_ARTIST_BASE + i as i32,
                enabled: true,
                icon: "user-round".into(),
                ..Default::default()
            })
            .collect();
    }
    if let Some(f) = personal {
        // Kişisel grup gezinmeden sonra, yıkıcı gruptan önce; yıkıcı grup bir basamak kayar.
        let at = v.iter().position(|e| e.group == 3).unwrap_or(v.len());
        for e in &mut v[at..] {
            e.group = 4;
        }
        let (group, group_subs) = personal::menu_group(
            f,
            MenuAction::Rate.index(),
            MenuAction::Note.index(),
            MenuAction::Tags.index(),
            3,
        );
        v.splice(at..at, group);
        subs.splice(at..at, group_subs);
    }
    (v, subs)
}

/// Menü eylemini komuta/gezinmeye çevirir. Gerçekleştirilemiyorsa `None`.
pub fn menu_effect(a: MenuAction, t: &Track) -> Option<MenuEffect> {
    Some(match a {
        MenuAction::AddLast => MenuEffect::Command(AppCommand::AddLast(t.clone())),
        MenuAction::AddNext => MenuEffect::Command(AppCommand::AddNext(t.clone())),
        MenuAction::AddToPlaylist => MenuEffect::PickPlaylist,
        MenuAction::Like => MenuEffect::Command(AppCommand::ToggleLike(t.clone())),
        MenuAction::Radio => MenuEffect::Command(AppCommand::StartRadio(t.clone())),
        MenuAction::GoArtist => MenuEffect::Navigate(Page::Artist, first_artist_id(t)?.into()),
        // Yerel dosyanın albüm kimliği boştur: gidilecek sayfa yok.
        MenuAction::GoAlbum => MenuEffect::Navigate(
            Page::Album,
            t.album.as_ref().filter(|a| !a.id.is_empty())?.id.clone(),
        ),
        MenuAction::RemoveFromPlaylist => MenuEffect::RemoveFromPlaylist,
        MenuAction::Download if t.provider == flowy_store::LAN_PROVIDER => {
            MenuEffect::LanOffline(t.clone(), true)
        }
        MenuAction::RemoveDownload if t.provider == flowy_store::LAN_PROVIDER => {
            MenuEffect::LanOffline(t.clone(), false)
        }
        MenuAction::Download => MenuEffect::Command(AppCommand::DownloadTrack(t.clone())),
        MenuAction::RemoveDownload => MenuEffect::Command(AppCommand::RemoveDownload(t.clone())),
        MenuAction::BlockTrack => MenuEffect::BlockTrack,
        // Alt menü girişi kendi başına bir şey yapmaz; seçimler `personal::*_BASE` eylemleridir.
        MenuAction::Rate | MenuAction::Tags => return None,
        MenuAction::Note => MenuEffect::EditNote,
        MenuAction::Details => MenuEffect::Details,
        MenuAction::OtherRecording => MenuEffect::OtherRecording,
        MenuAction::ShareFile => MenuEffect::ShareFile,
        MenuAction::ShareCard => MenuEffect::ShareCard,
        MenuAction::RejectRecommendation => {
            MenuEffect::Command(AppCommand::RejectRecommendation(t.clone()))
        }
        MenuAction::Snooze => return None,
        MenuAction::SongTrim => MenuEffect::OpenSongTrim,
    })
}

// --- Sözler ---

pub const LYRICS_NOT_FOUND: &str = mark("Bu şarkının sözleri bulunamadı");

/// Şimdi Çalıyor sözleri.
#[derive(Debug, Clone, PartialEq)]
pub enum LyricsView {
    Loading,
    Synced(Vec<LyricsLine>),
    Plain(String),
    NotFound,
}

impl LyricsView {
    /// Arayüz kodu: 0 yükleniyor, 1 senkron, 2 düz, 3 bulunamadı.
    pub fn kind(&self) -> i32 {
        match self {
            LyricsView::Loading => 0,
            LyricsView::Synced(_) => 1,
            LyricsView::Plain(_) => 2,
            LyricsView::NotFound => 3,
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            LyricsView::Loading => t("Sözler yükleniyor…"),
            LyricsView::NotFound => t(LYRICS_NOT_FOUND),
            _ => "",
        }
    }
}

/// Çekirdek her şarkı başında `Lyrics(None)` (sıfırlama), ardından sonucu gönderir; sonuç da
/// `None` olabilir (bulunamadı / zaman aşımı). Bu izleyici ikisini ayırır.
#[derive(Debug, Clone)]
pub struct LyricsTracker {
    view: LyricsView,
    awaiting_reset: bool,
}

impl Default for LyricsTracker {
    fn default() -> Self {
        LyricsTracker {
            view: LyricsView::NotFound,
            awaiting_reset: false,
        }
    }
}

impl LyricsTracker {
    pub fn view(&self) -> &LyricsView {
        &self.view
    }

    /// Yeni şarkı başladı: sıfırlama olayı beklenir, sonuç gelene kadar "yükleniyor".
    pub fn track_changed(&mut self) {
        self.view = LyricsView::Loading;
        self.awaiting_reset = true;
    }

    /// Çalan şarkı yok.
    pub fn cleared(&mut self) {
        self.view = LyricsView::NotFound;
        self.awaiting_reset = false;
    }

    pub fn on_event(&mut self, lyrics: Option<Lyrics>) {
        match lyrics {
            None if self.awaiting_reset => self.awaiting_reset = false,
            // Aynı şarkı yeniden yüklendi (tek şarkı tekrarı): sıfırlama geldi, sonuç yine
            // gelecek; eldeki sözler kalır.
            None if matches!(self.view, LyricsView::Synced(_) | LyricsView::Plain(_)) => {}
            None => self.view = LyricsView::NotFound,
            Some(l) => {
                self.awaiting_reset = false;
                self.view = match l {
                    Lyrics::Synced(lines) if !lines.is_empty() => LyricsView::Synced(lines),
                    Lyrics::Synced(_) => LyricsView::NotFound,
                    Lyrics::Plain(s) if s.trim().is_empty() => LyricsView::NotFound,
                    Lyrics::Plain(s) => LyricsView::Plain(s),
                };
            }
        }
    }
}

/// Konumda çalan satırın dizini; ilk satırdan önceyse -1.
pub fn active_line(lines: &[LyricsLine], pos_ms: u64) -> i32 {
    lines.partition_point(|l| l.start_ms <= pos_ms) as i32 - 1
}

/// Söz satırı metni: boş satırlar (ara müzik) "…" olarak gösterilir.
pub fn lyric_text(l: &LyricsLine) -> SharedString {
    let t = l.text.trim();
    if t.is_empty() {
        "…".into()
    } else {
        safe_text(t, PLAIN_LYRICS_MAX_LINE_CHARS).into()
    }
}

// --- Kuyruk ---

/// Kuyruk paneli bölümleri: (elle eklenenler, bağlamdan sonrakiler) uzunlukları.
pub fn queue_sections(total: usize, manual: usize) -> (usize, usize) {
    let m = manual.min(total);
    (m, total - m)
}

/// Sürükleme hedefi: `dy` piksel kaydırılan satırın yeni dizini (satır yüksekliği `row_h`).
pub fn drag_target(from: usize, dy: f32, row_h: f32, len: usize) -> usize {
    if len == 0 || row_h <= 0.0 {
        return from;
    }
    let shift = (dy / row_h).round() as i64;
    (from as i64 + shift).clamp(0, len as i64 - 1) as usize
}

// --- Hızlı arama paleti ---

/// Palet öğesi ne yapar.
#[derive(Debug, Clone, PartialEq)]
pub enum PaletteTarget {
    Play(Track),
    Open(Page, String),
    /// Yapıştırılan liste bağlantısını ya da şarkı bağlantılarını aktarma penceresinde
    /// açar (ayrıştırma özeti korunur).
    Import(import::ImportInput),
}

/// Palet metni bir çalma listesi bağlantısıysa tek satırlık "Bu listeyi aktar" önerisi.
pub fn palette_import_item(text: &str) -> Option<(PaletteItem, PaletteTarget)> {
    let url = text.trim();
    if !import::offers_import(url) {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    let service = if lower.contains("spotify") || import::is_short_link(url) {
        "Spotify"
    } else if lower.contains("music.youtube") {
        "YouTube Music"
    } else {
        "YouTube"
    };
    Some((
        PaletteItem {
            key: "import".into(),
            kind: t("Aktar").into(),
            title: t("Bu listeyi aktar").into(),
            subtitle: match import::pasted_tracks(url) {
                Some(t) => tn("{n} Spotify şarkısını Flowy’ye taşı", t.ids.len()),
                None => tf(
                    "{service} çalma listesini Flowy’ye taşı",
                    &[("service", &service)],
                ),
            }
            .into(),
            art: Image::default(),
            art_url: SharedString::new(),
        },
        PaletteTarget::Import(import::ImportInput::from_text(url)),
    ))
}

/// Paletteki en çok şarkı sayısı.
pub const PALETTE_TRACKS: usize = 8;

/// Arama sonuçlarından palet listesi: en çok 8 şarkı, 3 sanatçı, 3 albüm, 3 liste.
pub fn palette_items(r: &flowy_plugin_api::SearchResults) -> Vec<(PaletteItem, PaletteTarget)> {
    palette_items_for(r, flowy_store::TopKind::Song)
}

/// [`palette_items`]; en iyi sonucun bölümü (sanatçı, albüm ya da liste) en üste gelir.
pub fn palette_items_for(
    r: &flowy_plugin_api::SearchResults,
    top: flowy_store::TopKind,
) -> Vec<(PaletteItem, PaletteTarget)> {
    use flowy_store::TopKind;
    let mut out = Vec::new();
    for t in r.tracks.iter().take(PALETTE_TRACKS) {
        out.push((
            PaletteItem {
                key: format!("song:{}", flowy_core::track_key(t)).into(),
                kind: crate::i18n::t("Şarkı").into(),
                title: ui_text(&t.title),
                subtitle: ui_text(&t.artist_line()),
                art: Image::default(),
                art_url: thumb_url(&t.thumbnails, ROW_ART_PX),
            },
            PaletteTarget::Play(t.clone()),
        ));
    }
    for a in r.artists.iter().take(3) {
        out.push((
            PaletteItem {
                key: format!("artist:{}", a.id).into(),
                kind: t("Sanatçı").into(),
                title: ui_text(&a.name),
                subtitle: SharedString::new(),
                art: Image::default(),
                art_url: thumb_url(&a.thumbnails, ROW_ART_PX),
            },
            PaletteTarget::Open(Page::Artist, a.id.clone()),
        ));
    }
    for a in r.albums.iter().take(3) {
        out.push((
            PaletteItem {
                key: format!("album:{}", a.id).into(),
                kind: t("Albüm").into(),
                title: ui_text(&a.title),
                subtitle: album_card(a).subtitle,
                art: Image::default(),
                art_url: thumb_url(&a.thumbnails, ROW_ART_PX),
            },
            PaletteTarget::Open(Page::Album, a.id.clone()),
        ));
    }
    for p in r.playlists.iter().take(3) {
        out.push((
            PaletteItem {
                key: format!("playlist:{}", p.id).into(),
                kind: t("Liste").into(),
                title: ui_text(&p.title),
                subtitle: playlist_card(p).subtitle,
                art: Image::default(),
                art_url: thumb_url(&p.thumbnails, ROW_ART_PX),
            },
            PaletteTarget::Open(Page::Playlist, p.id.clone()),
        ));
    }
    let first = match top {
        TopKind::Artist => Page::Artist,
        TopKind::Album => Page::Album,
        TopKind::Playlist => Page::Playlist,
        TopKind::Song | TopKind::None => return out,
    };
    // Kararlı sıralama: öteki bölümlerin ve satırların sırası değişmez.
    out.sort_by_key(|(_, t)| !matches!(t, PaletteTarget::Open(page, _) if *page == first));
    out
}

/// Ok tuşlarıyla seçim: listede döner.
pub fn move_selection(cur: i32, delta: i32, len: usize) -> i32 {
    if len == 0 {
        return -1;
    }
    let len = len as i32;
    if cur < 0 {
        return if delta >= 0 { 0 } else { len - 1 };
    }
    (cur + delta).rem_euclid(len)
}

#[cfg(test)]
mod feedback_limit_tests {
    use super::*;

    #[test]
    fn sayim_kod_noktasi_sayar() {
        assert_eq!(feedback_points("abc"), 3);
        // Birleştirici işaret ayrı kod noktasıdır (grapheme olarak tek karakter).
        assert_eq!(feedback_points("e\u{301}"), 2);
        assert_eq!(feedback_points(""), 0);
    }

    #[test]
    fn sinir_icindeyse_degismez() {
        assert_eq!(feedback_fit("kısa", 4, 2000), None);
        assert_eq!(feedback_fit("tam", 3, 3), None);
    }

    #[test]
    fn caret_oncesindeki_fazla_atilir() {
        let mevcut = "a".repeat(10);
        let yapistirma = "b".repeat(5);
        let metin = format!("{mevcut}{yapistirma}");
        // Caret yapıştırmanın sonunda; max 12: 3 fazla kod noktası atılır.
        let (yeni, caret) = feedback_fit(&metin, 15, 12).expect("sınır aşıldı");
        assert_eq!(yeni, format!("{}bb", "a".repeat(10)));
        assert_eq!(caret, 12);
        assert_eq!(feedback_points(&yeni), 12);
    }

    #[test]
    fn ortadaki_yapistirma_mevcut_sonu_korur() {
        // Mevcut "abcdefgh" (8, sınırda); caret 2'de "X" yapıştırıldı: "abX|cdefgh" (9, aşım).
        // Fazlalık yapıştırılan "X"ten alınır; mevcut metin aynen kalır.
        let metin = "abXcdefgh";
        let (yeni, caret) = feedback_fit(metin, 3, 8).expect("sınır aşıldı");
        assert_eq!(yeni, "abcdefgh");
        assert_eq!(caret, 2);
    }

    #[test]
    fn caret_oncesi_yetmezse_sondan_kirpar() {
        // Caret başta: öncesinde 1 kod noktası var; kalan fazlalık sondan atılır.
        let metin = "xyzabcdef";
        let (yeni, caret) = feedback_fit(metin, 1, 4).expect("sınır aşıldı");
        assert_eq!(yeni, "yzab");
        assert_eq!(caret, 0);
    }

    #[test]
    fn cok_baytli_karakterlerde_sinir_kod_noktasiyla() {
        // Türkçe harf ve emoji: bayt sayısı değil kod noktası sayılır.
        let metin = "ğüşıöç🙂🙂🙂";
        let (yeni, caret) = feedback_fit(metin, metin.len(), 6).expect("sınır aşıldı");
        assert_eq!(yeni, "ğüşıöç");
        assert_eq!(caret, yeni.len());
    }

    #[test]
    fn caret_karakter_ortasinda_degilse_sinir_duzeltilir() {
        // 'ğ' 2 bayt; caret 1 (ortasında) verilirse bir önceki sınıra (0) iner, sondan kırpılır.
        let (yeni, caret) = feedback_fit("ğab", 1, 2).expect("sınır aşıldı");
        assert_eq!(yeni, "ğa");
        assert_eq!(caret, 0);
    }

    #[test]
    fn dev_yapistirma_sinirli_bellekle_kirpilir() {
        // 3 MB yapıştırma, caret sonda: çıktı en fazla `max` kod noktası (8 KB) olur.
        let buyuk = "ç".repeat(1_500_000) + &"x".repeat(1_500_000);
        let (yeni, caret) = feedback_fit(&buyuk, buyuk.len(), 2000).expect("sınır aşıldı");
        assert_eq!(feedback_points(&yeni), 2000);
        assert_eq!(caret, yeni.len());
        assert!(yeni.starts_with("ççç"));
    }

    #[test]
    fn gecersiz_caret_asmaz() {
        let (yeni, caret) = feedback_fit("abcdef", 999, 4).expect("sınır aşıldı");
        assert_eq!(yeni, "abcd");
        assert_eq!(caret, 4);
    }

    #[test]
    fn gonderim_satir_sonu_sinirli_ve_normallesir() {
        // Boşluklu boş satırlar ve CRLF tümüyle boşalır.
        assert_eq!(feedback_safe_text(&" \n".repeat(500), 2000), "");
        assert_eq!(feedback_safe_text(&"\r\n".repeat(1000), 2000), "");
        // Art arda boş satırlar tek boş satıra iner.
        assert_eq!(feedback_safe_text("a\n\n\n\nb", 2000), "a\n\nb");
        // CR tek başına da satır sonudur.
        assert_eq!(feedback_safe_text("a\rb", 2000), "a\nb");
        // Satır sonu tam 30 ile sınırlı; fazlası boşluk olur, metin kesilmez.
        let uzun = feedback_safe_text(&"a\n".repeat(500), 2000);
        assert_eq!(uzun.matches('\n').count(), FEEDBACK_SATIR_SINIRI);
        // 500 harf + 500 ayraç (30 satır sonu, 470 boşluk).
        assert_eq!(feedback_points(&uzun), 1000);
    }

    #[test]
    fn geri_bildirim_satir_sonunu_korur() {
        assert_eq!(feedback_safe_text("a\nb\u{202E}c", 10), "a\nbc");
        assert_eq!(feedback_safe_text("abcdef\n", 3), "abc");
    }
}
