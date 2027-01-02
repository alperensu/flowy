//! Kütüphane: beğenilenler, yerel listeler, klasörler, sabitlenenler.
//!
//! Store'da kayıtlı albüm/sanatçı yok: "Sanatçılar" ve "Albümler" filtreleri sabitlenen
//! albüm/sanatçılarla beğenilen şarkılardan türetilen sanatçı ve albümleri gösterir.

use crate::i18n::{t, tf, tn};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use flowy_plugin_api::{Track, best_thumbnail};
use flowy_store::{Folder, LibrarySort, LocalPlaylist, PinKind};
use serde::{Deserialize, Serialize};
use slint::Image;

use super::{LIKED_ROUTE, SmartEntry, card_art_px};
use crate::CardItem;

/// Filtre çipleri. `None` = hepsi.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryFilter {
    All,
    Lists,
    Artists,
    Albums,
}

impl LibraryFilter {
    /// Arayüz kodu: 0 hepsi, 1 listeler, 2 sanatçılar, 3 albümler.
    pub fn from_index(i: i32) -> LibraryFilter {
        match i {
            1 => LibraryFilter::Lists,
            2 => LibraryFilter::Artists,
            3 => LibraryFilter::Albums,
            _ => LibraryFilter::All,
        }
    }
}

/// Kitaplık sayfasının "En çok dinlenenler" sıralaması (`LibraryState.sort`, varsayılan).
pub const SORT_MOST_PLAYED: i32 = 5;

/// Sıralama: 0 Son, 1 Alfabetik, 2 Oluşturulma; "En çok dinlenenler" listeleri de son
/// değişene göre okunur (hiç çalınmamışlar o sırayla kalır).
pub fn sort_from_index(i: i32) -> LibrarySort {
    match i {
        1 => LibrarySort::Alphabetical,
        2 => LibrarySort::Created,
        _ => LibrarySort::Recent,
    }
}

/// Sabitlenen albüm/sanatçının adı ve görseli (sabitlerken önbelleğe yazılır; sağlayıcıya
/// yeniden gitmeden gösterilir).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PinMeta {
    pub title: String,
    pub subtitle: String,
    pub art_url: String,
}

/// Önbellek kapsamı ve anahtarı.
pub const PIN_META_SCOPE: &str = "pin-meta";
pub fn pin_meta_key(kind: PinKind, id: &str) -> String {
    let k = match kind {
        PinKind::Album => "album",
        PinKind::Artist => "artist",
        PinKind::Playlist => "playlist",
        PinKind::Automatic => "automatic",
        PinKind::Liked => "liked",
    };
    format!("{k}:{id}")
}

pub struct LibraryInput<'a> {
    /// Sanatçı/albüm türetmek için beğenilen şarkılar.
    pub liked: &'a [Track],
    /// "Beğenilen şarkılar" kartının sayısı (Android'de birleşik sayı; `liked` listesinden
    /// bağımsızdır, çünkü bilgisayar beğenileri yalnız anahtar olarak sayılır).
    pub liked_count: usize,
    pub playlists: &'a [LocalPlaylist],
    pub folders: &'a [Folder],
    pub pins: &'a [(PinKind, String)],
    pub pin_meta: &'a HashMap<String, PinMeta>,
    pub filter: LibraryFilter,
    pub sort: LibrarySort,
    /// Açık klasör (yalnız o klasörün listeleri).
    pub folder: Option<i64>,
    /// Akıllı listeler kitaplıkta gösterilsin mi.
    /// Kitaplıkta gösterilecek akıllı listeler (ayar kapalıysa boş).
    pub smart: &'a [SmartEntry],
    /// Yerel liste kapakları (mozaik adresi, `pages::mosaic_art_url`); yoksa simge.
    pub covers: &'a HashMap<i64, String>,
    /// Çalınabilir yerel şarkı sayısı; `Some` ise "Yerel müzik" kartı (en üst düzeyde, Hepsi
    /// ve Listeler filtresinde) gösterilir. `None`: kart yok.
    pub local_count: Option<usize>,
    /// Telefonda: bağlı bilgisayarların aynadaki listeleri (Tümü ve Listeler'de kart olarak).
    /// Bilgisayarın beğenileri ayrı kart değildir: telefonun Beğenilenler listesine karışır
    /// (`merge_liked`). Masaüstünde boş verilir.
    pub lan: &'a [LanLibEntry],
}

/// Bağlı bir bilgisayarın aynadaki listeleri (ana kitaplık kartları için).
pub struct LanLibEntry {
    pub host: flowy_store::LanHostRecord,
    pub playlists: Vec<flowy_store::MirrorPlaylist>,
    /// Liste kapakları (liste kimliği → mozaik adresi); kapağı olmayan listeler yoktur.
    pub covers: HashMap<String, String>,
}

/// Telefonun beğenilerine bilgisayarların beğenilerini karıştırır: önce telefonunkiler (kendi
/// sırasıyla, yeniden eskiye), ardından bilgisayarlarınkiler (aynadaki sırasıyla). Aynada
/// beğeni zamanı olmadığından zamana göre iç içe sıralanamaz. Aynı şarkı (`sağlayıcı:kimlik`)
/// bir kez görünür; telefonun kendi kaydı kazanır.
pub fn merge_liked(local: Vec<Track>, mirror: Vec<Track>) -> Vec<Track> {
    let mut seen: HashSet<String> = HashSet::new();
    local
        .into_iter()
        .chain(mirror)
        .filter(|t| seen.insert(flowy_core::track_key(t)))
        .collect()
}

/// Bilgisayar beğenilerinin okunabileceği toplam satır sayısı (tüm bilgisayarlar birlikte);
/// alıcının kabul tavanıyla (`flowy_lan` `MAX_MIRROR_LIKES`) ve `lan_ctl` `MAX_ROWS` ile aynı.
pub const MAX_MIRROR_LIKES: usize = 50_000;

/// Bütün bilgisayarlar için toplam TARANAN beğeni satırı üst sınırı. Kabul edilen şarkı
/// sınırından (`MAX_MIRROR_LIKES`) ayrıdır: kabul edilmeyen (geçersiz, tekrarlı, aynada
/// olmayan) satırlar ne kadar çok olursa olsun okuma işi bununla sınırlı kalır.
pub const MAX_MIRROR_SCAN: usize = 2 * MAX_MIRROR_LIKES;

/// Aynadan seçilmiş bir beğeni: şarkı anahtarı (`sağlayıcı:kimlik`) ve şarkıyı kurmaya yetecek
/// veri. Anahtar kümesi ve şarkı listesi AYNI seçimden türediği için hiç ayrışmaz.
#[derive(Debug, Clone)]
pub struct MirrorPick {
    pub key: String,
    host_id: String,
    entry: flowy_store::LanEntry,
    /// `Local` girdinin aynadaki şarkısı (toplu sorguyla okunur).
    local: Option<flowy_store::MirrorTrack>,
}

impl MirrorPick {
    /// Seçimin şarkısı.
    pub fn to_track(&self) -> Option<Track> {
        use flowy_store::LanEntry;
        match &self.entry {
            LanEntry::Local { .. } => self.local.as_ref().map(|t| t.to_track(&self.host_id)),
            LanEntry::Ref {
                provider,
                id,
                title,
                artists,
                album,
                duration_ms,
            } => Some(Track {
                thumbnails: flowy_lan::ref_thumbnails(provider, id),
                provider: provider.clone(),
                id: id.clone(),
                title: title.clone(),
                artists: artists
                    .iter()
                    .map(|name| flowy_plugin_api::ArtistRef {
                        id: None,
                        name: name.clone(),
                    })
                    .collect(),
                album: album.as_ref().map(|name| flowy_plugin_api::AlbumRef {
                    id: String::new(),
                    name: name.clone(),
                }),
                duration_ms: *duration_ms,
                explicit: false,
                view_count: None,
            }),
        }
    }
}

/// Bir bilgisayarın aynadaki şarkıları, kimliğe göre.
type MirrorTracks = HashMap<String, flowy_store::MirrorTrack>;

/// Bağlı bilgisayarların beğenilerinden, bilgisayar sırasıyla ve satır sırasıyla seçim: TEK
/// ortak algoritma (liste ve kalp/sayaç anahtarları ikisi de bunu kullanır).
///
/// * Başvuru yalnız YouTube Music + geçerli 11 karakterlik video kimliği olabilir; yerel girdi
///   UUID biçiminde olmalı ve aynada bulunmalıdır (`flowy_lan::mirror_entries_to_tracks` ile
///   aynı kurallar). Aynada bulunma bilgisayar başına TOPLU sorguyla öğrenilir.
/// * Aynı anahtar (bilgisayarlar arasında da) bir kez sayılır; bütçe KABUL EDİLEN farklı
///   anahtarlarla azalır, bu yüzden tekrarlı ya da geçersiz satırlar başkasının yerini almaz.
/// * Okunan toplam satır `max_scan` ile ayrıca sınırlıdır.
fn pick_with(
    hosts: &[String],
    max_accept: usize,
    max_scan: usize,
    head: &dyn Fn(&str, usize) -> Vec<String>,
    tracks_by_ids: &dyn Fn(&str, &[&str]) -> MirrorTracks,
) -> Vec<MirrorPick> {
    use flowy_store::LanEntry;
    let mut out: Vec<MirrorPick> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut scanned = 0usize;
    for host_id in hosts {
        let accept_left = max_accept.saturating_sub(out.len());
        let scan_left = max_scan.saturating_sub(scanned);
        if accept_left == 0 || scan_left == 0 {
            break;
        }
        // Bir bilgisayardan en çok kalan tarama bütçesi kadar satır okunur.
        let jsons = head(host_id, scan_left);
        scanned += jsons.len();
        let entries: Vec<Option<LanEntry>> = jsons
            .iter()
            .map(|j| serde_json::from_str::<LanEntry>(j).ok())
            .collect();
        let local_ids: Vec<&str> = entries
            .iter()
            .filter_map(|e| match e {
                Some(LanEntry::Local { track_id }) if flowy_store::is_uuid_like(track_id) => {
                    Some(track_id.as_str())
                }
                _ => None,
            })
            .collect();
        let locals = if local_ids.is_empty() {
            HashMap::new()
        } else {
            tracks_by_ids(host_id, &local_ids)
        };
        for entry in entries.into_iter().flatten() {
            if out.len() >= max_accept {
                break;
            }
            let (key, local) = match &entry {
                LanEntry::Local { track_id } => match locals.get(track_id) {
                    Some(t) => (
                        format!(
                            "{}:{}",
                            flowy_store::LAN_PROVIDER,
                            flowy_store::lan_track_id(host_id, track_id)
                        ),
                        Some(t.clone()),
                    ),
                    None => continue,
                },
                LanEntry::Ref { provider, id, .. } => {
                    if provider != flowy_ytmusic::PROVIDER_ID
                        || !flowy_ytmusic::is_valid_video_id(id)
                    {
                        continue;
                    }
                    (format!("{provider}:{id}"), None)
                }
            };
            if !seen.insert(key.clone()) {
                continue;
            }
            out.push(MirrorPick {
                key,
                host_id: host_id.clone(),
                entry,
                local,
            });
        }
    }
    out
}

/// Bağlı bilgisayarların aynadaki beğenileri (Store'dan; ağ yok), `pick_with` kurallarıyla:
/// toplam en çok `MAX_MIRROR_LIKES` kabul, `MAX_MIRROR_SCAN` satır tarama.
pub fn pick_mirror_likes(st: &flowy_store::Store) -> Vec<MirrorPick> {
    let hosts: Vec<String> = st
        .lan_hosts()
        .unwrap_or_default()
        .into_iter()
        .map(|h| h.host_id)
        .collect();
    pick_with(
        &hosts,
        MAX_MIRROR_LIKES,
        MAX_MIRROR_SCAN,
        &|host, limit| st.lan_mirror_likes_head(host, limit).unwrap_or_default(),
        &|host, ids| st.lan_mirror_tracks_by_ids(host, ids).unwrap_or_default(),
    )
}

/// Bilgisayar beğenilerinin şarkıları (kalp listesi ve Beğenilenler birleşimi için).
pub fn mirror_liked_tracks(st: &flowy_store::Store) -> Vec<Track> {
    pick_mirror_likes(st)
        .iter()
        .filter_map(MirrorPick::to_track)
        .collect()
}

/// Bilgisayar beğenilerinin şarkı anahtarları (`sağlayıcı:kimlik`), `mirror_liked_tracks` ile
/// AYNI seçimden. Kalp kümesi ve sayaçlar bunu kullanır.
pub fn mirror_like_keys(st: &flowy_store::Store) -> HashSet<String> {
    pick_mirror_likes(st).into_iter().map(|p| p.key).collect()
}

/// Birleşik Beğenilenler sayısı: yerel anahtarlara bilgisayarın yerelde olmayan anahtarları
/// eklenir (`merge_liked` ile aynı tekrar kuralı).
pub fn merged_like_count(local: &HashSet<String>, mirror: &HashSet<String>) -> usize {
    local.len() + mirror.iter().filter(|k| !local.contains(*k)).count()
}

/// Kenar çubuğu ve kitaplık için Beğenilenler sayısı: Android'de birleşik (yalnız anahtarlar),
/// başka yerde yerel sayı.
pub fn liked_count_ui(st: &flowy_store::Store) -> Option<usize> {
    if !cfg!(target_os = "android") {
        return st.liked_count().ok();
    }
    let local: HashSet<String> = st.liked().ok()?.iter().map(flowy_core::track_key).collect();
    Some(merged_like_count(&local, &mirror_like_keys(st)))
}

/// Telefonun Beğenilenler listesi: Android'de bilgisayarların beğenileriyle birleşik, başka
/// yerde yalnız yerel beğeniler.
pub fn liked_for_ui(st: &flowy_store::Store) -> anyhow::Result<Vec<Track>> {
    if cfg!(target_os = "android") {
        liked_merged(st)
    } else {
        st.liked()
    }
}

/// Telefonun beğenileri ile bilgisayarların beğenileri, `merge_liked` kuralıyla.
pub fn liked_merged(st: &flowy_store::Store) -> anyhow::Result<Vec<Track>> {
    Ok(merge_liked(st.liked()?, mirror_liked_tracks(st)))
}

/// Aynadaki girdilerin (`entry_json`) ilk şarkılarından kapak: masaüstündeki yerel listelerle
/// aynı kural (`mosaic_art_url`: ilk dört farklı kapaktan mozaik, azsa ilk kapak, yoksa boş).
pub fn lan_cover_url(st: &flowy_store::Store, host_id: &str, jsons: &[String]) -> String {
    lan_cover_url_px(st, host_id, jsons, super::card_art_px())
}

/// [`lan_cover_url`] belirli parça boyutuyla (küçük satırlar için `ROW_ART_PX`).
pub fn lan_cover_url_px(
    st: &flowy_store::Store,
    host_id: &str,
    jsons: &[String],
    tile_px: u32,
) -> String {
    let head = flowy_lan::mirror_entries_to_tracks(st, host_id, jsons, super::MOSAIC_SCAN)
        .unwrap_or_default();
    super::mosaic_art_url(&head, tile_px)
}

/// Bir bilgisayarın liste ve beğeni kapakları.
pub fn lan_covers(
    st: &flowy_store::Store,
    host_id: &str,
    playlists: &[flowy_store::MirrorPlaylist],
) -> HashMap<String, String> {
    playlists
        .iter()
        .filter_map(|l| {
            let jsons = st
                .lan_mirror_playlist_entries_head(host_id, &l.playlist_id, super::MOSAIC_SCAN)
                .unwrap_or_default();
            let url = lan_cover_url(st, host_id, &jsons);
            (!url.is_empty()).then(|| (l.playlist_id.clone(), url))
        })
        .collect()
}

fn card(
    kind: &str,
    id: String,
    title: String,
    subtitle: String,
    round: bool,
    art: String,
) -> CardItem {
    CardItem {
        kind: kind.into(),
        id: id.into(),
        title: super::ui_text(&title),
        subtitle: super::ui_text(&subtitle),
        round,
        art: Image::default(),
        art_url: art.into(),
        pinned: false,
    }
}

fn is_pinned(pins: &[(PinKind, String)], kind: PinKind, id: &str) -> bool {
    pins.iter().any(|(k, i)| *k == kind && i == id)
}

pub fn liked_card(count: usize) -> CardItem {
    card(
        "liked",
        LIKED_ROUTE.into(),
        t("Beğenilen şarkılar").into(),
        tn("{n} şarkı", count),
        false,
        String::new(),
    )
}

/// "Yerel müzik" kartı: bilgisayardaki klasörlerden gelen şarkıların sayfasına gider.
pub fn local_library_card(count: usize) -> CardItem {
    card(
        "locallib",
        super::LOCAL_LIBRARY_ROUTE.into(),
        t("Yerel müzik").into(),
        if count == 0 {
            if cfg!(target_os = "android") {
                t("Telefonundaki müzikler").into()
            } else {
                t("Bilgisayarındaki müzikler").into()
            }
        } else {
            tn("{n} şarkı", count)
        },
        false,
        String::new(),
    )
}

/// "Cihazlarımdan" kartı: bağlı bir bilgisayarın tüm şarkıları. Eski liste açıkça yazılır.
pub fn lan_host_card(h: &flowy_store::LanHostRecord, tracks: u64) -> CardItem {
    let state = if h.stale {
        t("Eski liste (ulaşılamıyor olabilir)")
    } else if h.refreshed_at.is_none() {
        t("Henüz eşitlenmedi")
    } else {
        t("Güncel")
    };
    card(
        "lanhost",
        super::LanView::All.route_id(&h.host_id),
        h.label.clone(),
        format!("{} · {state}", tn("{n} şarkı", tracks as usize)),
        false,
        String::new(),
    )
}

/// Bağlı bir bilgisayarın yayınladığı liste.
pub fn lan_list_card(
    h: &flowy_store::LanHostRecord,
    l: &flowy_store::MirrorPlaylist,
    cover: &str,
) -> CardItem {
    card(
        "lanlist",
        super::LanView::Playlist(l.playlist_id.clone()).route_id(&h.host_id),
        l.name.clone(),
        format!("{} · {}", h.label, tn("{n} şarkı", l.track_count as usize)),
        false,
        cover.to_string(),
    )
}

fn smart_card(entry: &SmartEntry) -> CardItem {
    card(
        "smart",
        entry.playlist.route_id().into(),
        entry.playlist.display_title().into(),
        entry.playlist.description().into(),
        false,
        entry.cover.clone(),
    )
}

pub fn smart_playlist_cards(entries: &[SmartEntry]) -> Vec<CardItem> {
    entries.iter().map(smart_card).collect()
}

pub fn local_card(p: &LocalPlaylist, pinned: bool, cover: &str) -> CardItem {
    let sub = if pinned {
        tn("Sabitlendi · {n} şarkı", p.track_count as usize)
    } else {
        tn("{n} şarkı", p.track_count as usize)
    };
    let mut c = card(
        "local",
        p.id.to_string(),
        p.name.clone(),
        sub,
        false,
        cover.to_string(),
    );
    c.pinned = pinned;
    c
}

fn folder_card(f: &Folder, lists: usize, subfolders: usize) -> CardItem {
    let sub = if subfolders == 0 {
        tn("Klasör · {n} liste", lists)
    } else {
        format!(
            "{} · {}",
            tn("Klasör · {n} liste", lists),
            tn("{n} alt klasör", subfolders)
        )
    };
    card(
        "folder",
        f.id.to_string(),
        f.name.clone(),
        sub,
        false,
        String::new(),
    )
}

/// Klasörün başlıktaki yolu: "Üst › Alt".
pub fn folder_title(folders: &[Folder], id: i64) -> Option<String> {
    let path = flowy_store::folder_path(folders, id);
    (!path.is_empty()).then(|| path.join(" › "))
}

/// Klasör kartları: `parent` içindeki doğrudan alt klasörler (`None`: en üst düzey).
fn folder_cards(inp: &LibraryInput, parent: Option<i64>) -> Vec<CardItem> {
    inp.folders
        .iter()
        .filter(|f| f.parent == parent)
        .map(|f| {
            folder_card(
                f,
                inp.playlists
                    .iter()
                    .filter(|p| p.folder == Some(f.id))
                    .count(),
                inp.folders
                    .iter()
                    .filter(|c| c.parent == Some(f.id))
                    .count(),
            )
        })
        .collect()
}

const TR_ALPHABET: &str = "abcçdefgğhıijklmnoöprsştuüvyz";

/// Türkçe alfabe sırasıyla, büyük/küçük harf duyarsız sıralama anahtarı
/// (ç ı ğ ö ş ü doğru yerde; diğer karakterler kod noktasıyla alfabeden sonra).
pub fn sort_key(s: &str) -> Vec<u32> {
    s.chars()
        .flat_map(|c| match c {
            'I' => vec!['ı'],
            'İ' => vec!['i'],
            c => c.to_lowercase().collect(),
        })
        .map(|c| match TR_ALPHABET.chars().position(|a| a == c) {
            Some(i) => 1000 + i as u32,
            // Rakamlar ve boşluk harflerden önce.
            None if c.is_ascii_digit() || c.is_whitespace() => c as u32,
            None => 2000 + c as u32,
        })
        .collect()
}

fn derived_artists(liked: &[Track]) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for t in liked {
        for a in &t.artists {
            if let Some(id) = &a.id
                && seen.insert(id.clone())
            {
                out.push((id.clone(), a.name.clone()));
            }
        }
    }
    out
}

fn derived_albums(liked: &[Track]) -> Vec<(String, String, String, String)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for t in liked {
        if let Some(al) = &t.album
            && seen.insert(al.id.clone())
        {
            let art = best_thumbnail(&t.thumbnails, card_art_px())
                .map(|x| x.url.clone())
                .unwrap_or_default();
            out.push((al.id.clone(), al.name.clone(), t.artist_line(), art));
        }
    }
    out
}

fn pinned_cards(inp: &LibraryInput, kind: PinKind) -> Vec<CardItem> {
    inp.pins
        .iter()
        .filter(|(k, _)| *k == kind)
        .map(|(k, id)| {
            let meta = inp.pin_meta.get(&pin_meta_key(*k, id));
            let (kind_s, round) = if kind == PinKind::Artist {
                ("artist", true)
            } else {
                ("album", false)
            };
            let art = meta.map_or("", |m| m.art_url.as_str());
            let mut c = card(
                kind_s,
                id.clone(),
                meta.map(|m| m.title.clone()).unwrap_or_else(|| id.clone()),
                meta.map(|m| tf("Sabitlendi · {subtitle}", &[("subtitle", &m.subtitle)]))
                    .unwrap_or_else(|| t("Sabitlendi").into()),
                round,
                if kind == PinKind::Artist {
                    crate::images::photo_key(art)
                } else {
                    art.to_string()
                },
            );
            c.pinned = true;
            c
        })
        .collect()
}

fn sort_cards(v: &mut [CardItem], sort: LibrarySort) {
    if sort == LibrarySort::Alphabetical {
        v.sort_by_key(|c| sort_key(&c.title));
    }
}

/// Bağlı bilgisayarların aynadaki listeleri/beğenileri (Store'dan; ağ yok, mevcut ayna).
pub fn lan_library_entries(st: &flowy_store::Store) -> Vec<LanLibEntry> {
    st.lan_hosts()
        .unwrap_or_default()
        .into_iter()
        .map(|host| {
            // A list whose id no surface can route would only offer dead actions.
            let playlists: Vec<_> = st
                .lan_mirror_playlists(&host.host_id)
                .unwrap_or_default()
                .into_iter()
                .filter(|l| flowy_store::is_lan_list_id(&l.playlist_id))
                .collect();
            let covers = lan_covers(st, &host.host_id, &playlists);
            LanLibEntry {
                host,
                playlists,
                covers,
            }
        })
        .filter(|e| !e.playlists.is_empty())
        .collect()
}

/// Kütüphane ızgarası.
pub fn library_cards(inp: &LibraryInput) -> Vec<CardItem> {
    if let Some(fid) = inp.folder {
        // Önce alt klasörler, sonra klasörün kendi listeleri.
        let mut v = folder_cards(inp, Some(fid));
        sort_cards(&mut v, inp.sort);
        v.extend(
            inp.playlists
                .iter()
                .filter(|p| p.folder == Some(fid))
                .map(|p| {
                    local_card(
                        p,
                        is_pinned(inp.pins, PinKind::Playlist, &p.id.to_string()),
                        inp.covers.get(&p.id).map_or("", String::as_str),
                    )
                }),
        );
        return v;
    }
    let lists = || {
        let mut v = vec![liked_card(inp.liked_count)];
        v.extend(inp.local_count.map(local_library_card));
        v.extend(smart_playlist_cards(inp.smart));
        let mut folders = folder_cards(inp, None);
        sort_cards(&mut folders, inp.sort);
        v.extend(folders);
        // Listeler Store'da sıralanmış gelir; klasördekiler klasörün içinde.
        v.extend(
            inp.playlists
                .iter()
                .filter(|p| p.folder.is_none())
                .map(|p| {
                    local_card(
                        p,
                        is_pinned(inp.pins, PinKind::Playlist, &p.id.to_string()),
                        inp.covers.get(&p.id).map_or("", String::as_str),
                    )
                }),
        );
        for e in inp.lan {
            v.extend(e.playlists.iter().map(|l| {
                lan_list_card(
                    &e.host,
                    l,
                    e.covers.get(&l.playlist_id).map_or("", String::as_str),
                )
            }));
        }
        v
    };
    let artists = || {
        let mut v = pinned_cards(inp, PinKind::Artist);
        let pinned: HashSet<String> = v.iter().map(|c| c.id.to_string()).collect();
        let mut rest: Vec<CardItem> = derived_artists(inp.liked)
            .into_iter()
            .filter(|(id, _)| !pinned.contains(id))
            .map(|(id, name)| {
                card(
                    "artist",
                    id,
                    name,
                    t("Beğendiğin şarkılardan").into(),
                    true,
                    String::new(),
                )
            })
            .collect();
        sort_cards(&mut rest, inp.sort);
        v.extend(rest);
        v
    };
    let albums = || {
        let mut v = pinned_cards(inp, PinKind::Album);
        let pinned: HashSet<String> = v.iter().map(|c| c.id.to_string()).collect();
        let mut rest: Vec<CardItem> = derived_albums(inp.liked)
            .into_iter()
            .filter(|(id, ..)| !pinned.contains(id))
            .map(|(id, name, artist, art)| card("album", id, name, artist, false, art))
            .collect();
        sort_cards(&mut rest, inp.sort);
        v.extend(rest);
        v
    };
    match inp.filter {
        LibraryFilter::Lists => lists(),
        LibraryFilter::Artists => artists(),
        LibraryFilter::Albums => albums(),
        LibraryFilter::All => {
            let mut v = lists();
            v.extend(pinned_cards(inp, PinKind::Artist));
            v.extend(pinned_cards(inp, PinKind::Album));
            v
        }
    }
}

/// Kitaplık okumasının sırası: `fresh` ise önce güncel sayılar alınır. İlk değer sıranın
/// değiştiğini, ikincisi (yalnız `most_played` iken) kartların dizileceği sayıları söyler.
pub fn order_for_view(
    store: &flowy_store::Store,
    fresh: bool,
    most_played: bool,
) -> (bool, flowy_store::SourceStats) {
    let reordered = fresh && store.refresh_source_stats().unwrap_or_default();
    let stats = if most_played {
        store.source_stats().unwrap_or_default()
    } else {
        Default::default()
    };
    (reordered, stats)
}

/// Kenar çubuğundaki takip edilen sanatçılar ile çalınmış albüm, uzak liste ve sanatçılar, kart
/// bilgisi olarak: (tür, kimlik, ad, alt yazı, kapak). Depo iş parçacığında okunur.
pub fn mixed_cards(
    store: &flowy_store::Store,
    stats: &flowy_store::SourceStats,
) -> Vec<[String; 5]> {
    let pins = store.pinned().unwrap_or_default();
    let keys = |kind: PinKind| -> HashSet<String> {
        pins.iter()
            .filter(|(k, _)| *k == kind)
            .map(|(_, id)| id.clone())
            .collect()
    };
    let played = store.played_sources().unwrap_or_default();
    let (artists, remote) = crate::bridge::followed_and_played(
        store,
        &keys(PinKind::Artist),
        &keys(PinKind::Album),
        &played,
        stats,
    );
    artists
        .into_iter()
        .chain(remote)
        .map(|e| {
            let kind = if e.kind == "rplaylist" {
                "playlist".to_string()
            } else {
                e.kind
            };
            [kind, e.id, e.title, e.subtitle, e.art_url]
        })
        .collect()
}

/// [`mixed_cards`] satırlarını sayfada henüz olmayan kartlar olarak ekler.
pub fn append_mixed(cards: &mut Vec<CardItem>, mixed: Vec<[String; 5]>) {
    for [kind, id, title, subtitle, art] in mixed {
        if cards
            .iter()
            .any(|c| c.kind.as_str() == kind && c.id.as_str() == id)
        {
            continue;
        }
        let round = kind == "artist";
        cards.push(card(&kind, id, title, subtitle, round, art));
    }
}

/// Ters sıra, masaüstünde de telefonda da; elle sıra (4) ters çevrilmez.
pub fn reverse_if_descending(cards: &mut [CardItem], sort: i32, descending: bool) {
    if sort != 4 && descending {
        cards.reverse();
    }
}

/// "En çok dinlenenler" sırasının baş tarafındaki öğe sayısı.
pub const TOP_PLAYED: usize = 5;

/// "En çok dinlenenler": önce en çok dinlenen [`TOP_PLAYED`] öğe (eşitlikte son çalınan önde),
/// sonra kalanların hepsi en son çalınandan eskiye, hiç çalınmamışlar verilen sırayla en sonda.
/// `stat`: (dinlenme sayısı, son çalınma; 0 hiç). Kenar çubuğu, raflar ve kitaplık bunu kullanır.
pub fn most_played<T>(items: Vec<T>, stat: impl Fn(&T) -> (u32, i64)) -> Vec<T> {
    let stats: Vec<(u32, i64)> = items.iter().map(stat).collect();
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(stats[i].1));
    let mut top: Vec<usize> = order.iter().copied().filter(|&i| stats[i].0 > 0).collect();
    top.sort_by_key(|&i| std::cmp::Reverse(stats[i].0));
    top.truncate(TOP_PLAYED);
    order.retain(|i| !top.contains(i));
    let mut slots: Vec<Option<T>> = items.into_iter().map(Some).collect();
    top.into_iter()
        .chain(order)
        .filter_map(|i| slots[i].take())
        .collect()
}

/// Kitaplık sayfasında "En çok dinlenenler": Beğenilenler, yerel müzik ve akıllı listeler
/// yerinde, altında sabitlenenler (sabitleme sırasıyla), sonra kalanlar [`most_played`] ile.
/// Sıra listeler üzerinden kurulur; klasör, sıradaki ilk listesinin yerinde durur. `playlists`
/// son değişene göre gelir.
pub fn most_played_cards(
    cards: Vec<CardItem>,
    playlists: &[LocalPlaylist],
    folders: &[Folder],
    pins: &[(PinKind, String)],
    stats: &flowy_store::SourceStats,
) -> Vec<CardItem> {
    let stat = |kind: &str, key: &str| {
        stats
            .get(&(kind.to_string(), key.to_string()))
            .copied()
            .unwrap_or_default()
    };
    let head = |c: &CardItem| matches!(c.kind.as_str(), "liked" | "locallib" | "smart");
    let pin_place = |c: &CardItem| {
        let kind = match c.kind.as_str() {
            "local" => PinKind::Playlist,
            "artist" => PinKind::Artist,
            "album" => PinKind::Album,
            "automatic" => PinKind::Automatic,
            _ => return usize::MAX,
        };
        pins.iter()
            .position(|(k, id)| *k == kind && id == c.id.as_str())
            .unwrap_or(usize::MAX)
    };
    let find = |kind: &str, id: &str| {
        cards
            .iter()
            .position(|c| c.kind.as_str() == kind && c.id.as_str() == id)
    };
    // (kartın yeri, sayı, son çalınma): yerel listeler (görünümde kendi kartı olmayan, içinde
    // durduğu en yakın klasör kartıyla), sonra
    // diğer kartlar, en sonda içinde liste olmayan klasörler.
    let mut leaves: Vec<(usize, u32, i64)> = Vec::new();
    for p in playlists {
        let id = p.id.to_string();
        let card = find("local", &id).or_else(|| {
            let mut folder = p.folder;
            // Yakından uzağa (kısır döngüye karşı sınırlı).
            for _ in 0..folders.len() {
                let f = folder?;
                if let Some(i) = find("folder", &f.to_string()) {
                    return Some(i);
                }
                folder = folders.iter().find(|x| x.id == f).and_then(|x| x.parent);
            }
            None
        });
        // Sabitlenmiş liste zaten yukarıda: içinde durduğu klasörü öne taşıyıp yer harcamaz.
        let pinned = pins
            .iter()
            .any(|(k, i)| *k == PinKind::Playlist && *i == id);
        if let Some(card) = card.filter(|_| !pinned) {
            let (plays, at) = stat("local", &id);
            leaves.push((card, plays, at));
        }
    }
    for (i, c) in cards.iter().enumerate() {
        if !matches!(c.kind.as_str(), "local" | "folder") && !head(c) {
            let (plays, at) = stat(c.kind.as_str(), c.id.as_str());
            leaves.push((i, plays, at));
        }
    }
    for (i, c) in cards.iter().enumerate() {
        if c.kind.as_str() == "folder" && !leaves.iter().any(|l| l.0 == i) {
            leaves.push((i, 0, 0));
        }
    }
    let mut order: Vec<usize> = (0..cards.len()).filter(|&i| head(&cards[i])).collect();
    let mut pinned: Vec<usize> = (0..cards.len())
        .filter(|&i| !head(&cards[i]) && cards[i].pinned)
        .collect();
    pinned.sort_by_key(|&i| pin_place(&cards[i]));
    order.extend(pinned);
    leaves.retain(|l| !cards[l.0].pinned);
    for (card, ..) in most_played(leaves, |l| (l.1, l.2)) {
        if !order.contains(&card) {
            order.push(card);
        }
    }
    // Hiçbir kart kaybolmaz: sırada yeri olmayan (ör. klasördeki sabitlenmiş liste) sona girer.
    for i in 0..cards.len() {
        if !order.contains(&i) {
            order.push(i);
        }
    }
    let mut slots: Vec<Option<CardItem>> = cards.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// "Beğenilenlerden liste yap" için ad: "Beğenilenler (11.12.2026)".
pub fn liked_playlist_name(day: u32, month: u32, year: i32) -> String {
    format!("Beğenilenler ({day:02}.{month:02}.{year})")
}

/// Yalnız gerçekten açılabilen yerel veya tam önbellekli parçalar, anahtar başına bir kez.
fn offline_filter(
    tracks: impl IntoIterator<Item = Track>,
    mut playable: impl FnMut(&Track) -> bool,
) -> Vec<Track> {
    let mut seen = HashSet::new();
    tracks
        .into_iter()
        .filter(|t| seen.insert(flowy_core::track_key(t)) && playable(t))
        .collect()
}

/// `lan`: LAN hizmeti, **arayüz iş parçacığında** (`devices::service`) alınıp buraya verilir;
/// depo iş parçacığında thread-local denetleyiciden okunamaz.
pub fn offline_tracks(
    st: &flowy_store::Store,
    cache: Option<&flowy_core::MediaCache>,
    lan: Option<Arc<crate::lan_service::LanService>>,
) -> Vec<Track> {
    let library = flowy_local::LocalLibrary::new(st.clone(), std::path::PathBuf::new());
    let mut tracks = st.downloaded_tracks().unwrap_or_default();
    tracks.extend(
        st.local_all_tracks()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.record.available)
            .map(|r| r.record.to_track()),
    );
    tracks.extend(st.liked().unwrap_or_default());
    for playlist in st.playlists().unwrap_or_default() {
        tracks.extend(st.playlist_tracks(playlist.id).unwrap_or_default());
    }
    // Önbellekteki çalınmış parçalar, kalıcı listelerde olmayanları da kapsar.
    tracks.extend(
        st.recent_plays(50_000)
            .unwrap_or_default()
            .into_iter()
            .map(|(t, _)| t),
    );
    if let Some(service) = &lan {
        tracks.extend(
            service
                .receiver()
                .offline_rows(None)
                .unwrap_or_default()
                .into_iter()
                .map(|row| Track {
                    provider: flowy_store::LAN_PROVIDER.into(),
                    id: flowy_store::lan_track_id(&row.host_id, &row.track_id),
                    title: row.title,
                    artists: row
                        .artists
                        .into_iter()
                        .map(|name| flowy_plugin_api::ArtistRef { id: None, name })
                        .collect(),
                    album: row.album.map(|name| flowy_plugin_api::AlbumRef {
                        id: String::new(),
                        name,
                    }),
                    duration_ms: row.duration_ms,
                    thumbnails: vec![],
                    explicit: false,
                    view_count: None,
                }),
        );
    }
    let cached: HashSet<_> = st
        .audio_cache_all()
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.complete)
        .map(|r| (r.provider, r.track_id))
        .collect();
    offline_filter(tracks, |t| {
        if t.provider == flowy_store::LOCAL_PROVIDER {
            library.open_track(&t.id).is_ok()
        } else if t.provider == flowy_store::LAN_PROVIDER {
            flowy_store::split_lan_track_id(&t.id).is_some_and(|(host, id)| {
                lan.as_ref()
                    .is_some_and(|s| s.receiver().open_offline(host, id).is_some())
            })
        } else {
            cached.contains(&(t.provider.clone(), t.id.clone()))
                && cache.is_some_and(|c| c.lookup(t).is_some())
        }
    })
}

/// Yeni liste/klasör adı: kırpılır, boşsa `None`, 100 karakterde kesilir.
pub fn clean_name(s: &str) -> Option<String> {
    // Denetim ve yön değiştirme karakterleri atılır (görünüm sahtelenmesin).
    let s = super::safe_text(s, usize::MAX);
    let s = s.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.chars().take(100).collect())
    }
}

/// Kalp kümeleri, sayfalar dışındaki (Şimdi Çalıyor) arayüz için de okunur: telefonun kendi
/// beğenileri ile bağlı bilgisayarların beğenileri (yalnız Android'de dolu). Bilgisayar
/// kümesi `Arc` ile paylaşılır; bellekte ikinci bir kopyası tutulmaz.
type Hearts = (HashSet<String>, Arc<HashSet<String>>);
static HEARTS: std::sync::LazyLock<std::sync::Mutex<Hearts>> =
    std::sync::LazyLock::new(Default::default);

fn hearts() -> std::sync::MutexGuard<'static, Hearts> {
    HEARTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Kümeleri tümden yeniler (`yerel`, `bilgisayar`).
pub fn hearts_set(local: &HashSet<String>, mirror: Arc<HashSet<String>>) {
    *hearts() = (local.clone(), mirror);
}

/// Bir beğeni olayını yerel kümeye işler.
pub fn hearts_local_changed(key: &str, liked: bool) {
    let mut h = hearts();
    if liked {
        h.0.insert(key.to_string());
    } else {
        h.0.remove(key);
    }
}

/// Kalp dolu gösterilmeli mi: çekirdeğin bildirdiği `core_liked` ya da bilgisayarın beğenisi;
/// sonucu beklenen bir dokunuş varsa onun istediği durum.
pub fn heart_filled(key: &str, core_liked: bool) -> bool {
    heart_wanted(key).unwrap_or_else(|| core_liked || hearts().1.contains(key))
}

/// Yalnız bilgisayarın beğendiği şarkı mı (telefonda beğeni kaydı yok)?
pub fn pc_only_liked(key: &str) -> bool {
    let h = hearts();
    h.1.contains(key) && !h.0.contains(key)
}

/// Kalp dolu mu: telefonun kendi beğenisi ya da bağlı bilgisayarın beğenisi (çekirdeğin
/// önceki arayüz değerine bakmadan, yalnız kümelerden); sonucu beklenen bir dokunuş varsa onun
/// istediği durum.
pub fn hearted(key: &str) -> bool {
    heart_wanted(key).unwrap_or_else(|| {
        let h = hearts();
        h.0.contains(key) || h.1.contains(key)
    })
}

/// Yalnız Android: depo iş parçacığında henüz sonuçlanmamış kalp dokunuşları. Kalp dokunulduğu
/// anda istenen durumu gösterir; yazım bitip kümeler Store'dan yeniden okununca gerçek durum
/// geçerli olur. Hiç yazılamayan dokunuşu [`crate::likes`] geri alır.
#[derive(Default)]
pub struct LikeTaps {
    taps: HashMap<String, LikeTap>,
    next: u64,
}

struct LikeTap {
    want: bool,
    id: u64,
    /// Yazım bitti; kümelerin yeniden okunması bekleniyor.
    written: bool,
}

impl LikeTaps {
    /// Yeni dokunuş: aynı şarkının öncekinin yerine geçer. Dönen kimlik sonucunu eşler.
    pub fn tap(&mut self, key: &str, want: bool) -> u64 {
        self.next += 1;
        self.taps.insert(
            key.to_string(),
            LikeTap {
                want,
                id: self.next,
                written: false,
            },
        );
        self.next
    }

    pub fn wanted(&self, key: &str) -> Option<bool> {
        self.taps.get(key).map(|t| t.want)
    }

    /// `id` dokunuşunun yazımı bitti (sonradan gelen bir dokunuş varsa o bekler).
    pub fn written(&mut self, key: &str, id: u64) {
        if let Some(t) = self.taps.get_mut(key)
            && t.id == id
        {
            t.written = true;
        }
    }

    /// Şimdi başlayan bir okumanın sonucunu göreceği dokunuşlar.
    pub fn settled(&self) -> Vec<u64> {
        self.taps
            .values()
            .filter(|t| t.written)
            .map(|t| t.id)
            .collect()
    }

    /// Okuma bitti: `ids` artık kümelerde.
    pub fn forget(&mut self, ids: &[u64]) {
        self.taps.retain(|_, t| !ids.contains(&t.id));
    }
}

static LIKE_TAPS: std::sync::LazyLock<std::sync::Mutex<LikeTaps>> =
    std::sync::LazyLock::new(Default::default);

pub fn like_taps() -> std::sync::MutexGuard<'static, LikeTaps> {
    LIKE_TAPS.lock().unwrap_or_else(|e| e.into_inner())
}

fn heart_wanted(key: &str) -> Option<bool> {
    like_taps().wanted(key)
}

/// Beğeni kümelerinin okunması ile `LikedChanged` olaylarının sırası: eski bir Store okuması
/// (okurken gelen olayı bilmeyen) yeni olayın sonucunu ezmesin. `begin` okumayı başlatırken
/// jeton alır, sonuç gelince `is_current` olay arada işlendiyse `false` döner ve okuma
/// yeniden yapılır.
#[derive(Debug, Default)]
pub struct LikedSync {
    events: u64,
}

impl LikedSync {
    /// Bir `LikedChanged` işlendi.
    pub fn event(&mut self) {
        self.events += 1;
    }

    /// Okuma başlıyor: jeton.
    pub fn begin(&self) -> u64 {
        self.events
    }

    /// Okuma sonucu hâlâ geçerli mi (arada olay işlenmedi mi)?
    pub fn is_current(&self, token: u64) -> bool {
        self.events == token
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_artist_photos_use_the_sidebar_key_but_album_covers_keep_their_url() {
        let url = "https://lh3.googleusercontent.com/sanatci=w160-h160";
        let pins = [
            (PinKind::Artist, "UCa".to_string()),
            (PinKind::Album, "MPREb".to_string()),
        ];
        let meta = pins
            .iter()
            .map(|(kind, id)| {
                (
                    pin_meta_key(*kind, id),
                    PinMeta {
                        title: id.clone(),
                        subtitle: String::new(),
                        art_url: url.into(),
                    },
                )
            })
            .collect();
        let cards = library_cards(&LibraryInput {
            liked: &[],
            liked_count: 0,
            playlists: &[],
            folders: &[],
            pins: &pins,
            pin_meta: &meta,
            filter: LibraryFilter::All,
            sort: LibrarySort::Recent,
            folder: None,
            smart: &[],
            covers: &HashMap::new(),
            local_count: None,
            lan: &[],
        });
        let art = |kind: &str| {
            cards
                .iter()
                .find(|c| c.kind == kind)
                .unwrap()
                .art_url
                .as_str()
        };
        assert_eq!(art("artist"), crate::images::photo_key(url));
        assert_eq!(art("album"), url);
    }

    #[test]
    fn offline_filter_keeps_playable_local_and_cached_tracks_once() {
        let make = |provider: &str, id: &str| Track {
            provider: provider.into(),
            id: id.into(),
            title: id.into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        let offline = offline_filter(
            [
                make("local", "available"),
                make("local", "missing"),
                make("ytmusic", "cached"),
                make("ytmusic", "stream-only"),
                make("lan", "remote"),
                make("ytmusic", "cached"),
            ],
            |t| t.id == "available" || t.id == "cached",
        );
        assert_eq!(
            offline.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["available", "cached"]
        );
    }

    /// Çevrimdışı liste depo iş parçacığında hazırlanır; LAN hizmeti thread-local olduğundan
    /// orada okunursa hep `None` döner ve çevrimdışı LAN kopyaları düşer. Hizmet arayüz
    /// iş parçacığında alınıp parametre olarak geçmelidir.
    #[test]
    fn offline_tracks_takes_the_lan_service_as_a_parameter() {
        let src = include_str!("library.rs");
        let start = src.find("pub fn offline_tracks(").expect("işlev var");
        let end = src[start..]
            .find("/// Yeni liste/klasör adı")
            .expect("sonraki işlev");
        let body = &src[start..start + end];
        assert!(body.contains("lan: Option<Arc<crate::lan_service::LanService>>"));
        assert!(
            !body.contains("devices::service()"),
            "thread-local okunamaz"
        );
        let ctl = include_str!("controller.rs");
        let call = ctl.find("library::offline_tracks(").expect("çağrı var");
        let before = &ctl[call.saturating_sub(400)..call];
        assert!(before.contains("let lan = super::devices::service();"));
    }

    fn set(keys: &[&str]) -> HashSet<String> {
        keys.iter().map(|k| k.to_string()).collect()
    }

    #[test]
    fn merged_count_dedupes_by_key() {
        let local = set(&["ytmusic:a", "ytmusic:b"]);
        let mirror = set(&["ytmusic:b", "ytmusic:c", "lan:h_t"]);
        assert_eq!(merged_like_count(&local, &mirror), 4);
        assert_eq!(merged_like_count(&local, &HashSet::new()), 2);
        assert_eq!(merged_like_count(&HashSet::new(), &mirror), 3);
    }

    fn ref_json(id: &str) -> String {
        serde_json::to_string(&flowy_store::LanEntry::Ref {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("T {id}"),
            artists: vec![],
            album: None,
            duration_ms: None,
        })
        .unwrap()
    }

    fn local_json(id: &str) -> String {
        serde_json::to_string(&flowy_store::LanEntry::Local {
            track_id: id.into(),
        })
        .unwrap()
    }

    fn mirror_track(id: &str) -> flowy_store::MirrorTrack {
        flowy_store::MirrorTrack {
            track_id: id.into(),
            title: format!("L {id}"),
            artists: vec![],
            album: None,
            duration_ms: None,
            container: "mp3".into(),
            size_bytes: 1,
            media_rev: "r".into(),
            has_cover: false,
        }
    }

    /// Sahte okuma: bilgisayar -> satırlar; çağrı kayıtları tutulur.
    struct Fake {
        rows: Vec<(String, Vec<String>)>,
        mirror: HashMap<String, Vec<String>>,
        head_limits: std::cell::RefCell<Vec<(String, usize)>>,
        id_queries: std::cell::Cell<usize>,
    }

    impl Fake {
        fn new(rows: Vec<(&str, Vec<String>)>) -> Fake {
            Fake {
                rows: rows.into_iter().map(|(h, r)| (h.to_string(), r)).collect(),
                mirror: HashMap::new(),
                head_limits: Default::default(),
                id_queries: Default::default(),
            }
        }

        fn pick(&self, max_accept: usize, max_scan: usize) -> Vec<MirrorPick> {
            let hosts: Vec<String> = self.rows.iter().map(|(h, _)| h.clone()).collect();
            pick_with(
                &hosts,
                max_accept,
                max_scan,
                &|host, limit| {
                    self.head_limits
                        .borrow_mut()
                        .push((host.to_string(), limit));
                    let rows = &self.rows.iter().find(|(h, _)| h == host).unwrap().1;
                    rows.iter().take(limit).cloned().collect()
                },
                &|host, ids| {
                    self.id_queries.set(self.id_queries.get() + 1);
                    let have = self.mirror.get(host).cloned().unwrap_or_default();
                    ids.iter()
                        .filter(|id| have.iter().any(|h| h == *id))
                        .map(|id| (id.to_string(), mirror_track(id)))
                        .collect()
                },
            )
        }
    }

    fn keys_of(picks: &[MirrorPick]) -> Vec<String> {
        picks.iter().map(|p| p.key.clone()).collect()
    }

    #[test]
    fn overlapping_hosts_share_one_budget_and_the_two_views_agree() {
        // Üç bilgisayar, çakışan anahtarlar: A=a1..a4, B=a1..a4 + b5, C=c6 c7. Bütçe 6.
        let a: Vec<String> = ["aaaaaaaaaa1", "aaaaaaaaaa2", "aaaaaaaaaa3", "aaaaaaaaaa4"]
            .iter()
            .map(|i| ref_json(i))
            .collect();
        let mut b = a.clone();
        b.push(ref_json("bbbbbbbbbb5"));
        let c = vec![ref_json("cccccccccc6"), ref_json("cccccccccc7")];
        let fake = Fake::new(vec![("A", a), ("B", b), ("C", c)]);
        let picks = fake.pick(6, 100);
        assert_eq!(
            keys_of(&picks),
            [
                "ytmusic:aaaaaaaaaa1",
                "ytmusic:aaaaaaaaaa2",
                "ytmusic:aaaaaaaaaa3",
                "ytmusic:aaaaaaaaaa4",
                "ytmusic:bbbbbbbbbb5",
                "ytmusic:cccccccccc6",
            ]
        );
        // Liste ve anahtar kümesi aynı seçimden: şarkı anahtarları anahtar kümesine eşittir.
        let from_tracks: Vec<String> = picks
            .iter()
            .filter_map(MirrorPick::to_track)
            .map(|t| flowy_core::track_key(&t))
            .collect();
        assert_eq!(from_tracks, keys_of(&picks));
        // Bütçe dolunca sonraki bilgisayarlar hiç okunmaz.
        let fake = Fake::new(vec![
            ("A", vec![ref_json("aaaaaaaaaa1"), ref_json("aaaaaaaaaa2")]),
            ("B", vec![ref_json("bbbbbbbbbb1")]),
        ]);
        assert_eq!(fake.pick(2, 100).len(), 2);
        assert_eq!(fake.head_limits.borrow().len(), 1, "B okunmamalı");
    }

    #[test]
    fn duplicate_heavy_hosts_do_not_eat_the_budget_of_others() {
        // A aynı şarkıyı 20 kez gönderir; kabul bütçesi 3 farklı anahtarla azalır.
        let mut a: Vec<String> = (0..20).map(|_| ref_json("aaaaaaaaaa1")).collect();
        a.push(ref_json("aaaaaaaaaa2"));
        let b = vec![ref_json("bbbbbbbbbb1"), ref_json("bbbbbbbbbb2")];
        let fake = Fake::new(vec![("A", a), ("B", b)]);
        let picks = fake.pick(3, 100);
        assert_eq!(
            keys_of(&picks),
            [
                "ytmusic:aaaaaaaaaa1",
                "ytmusic:aaaaaaaaaa2",
                "ytmusic:bbbbbbbbbb1"
            ]
        );
    }

    #[test]
    fn phantom_and_foreign_rows_are_bounded_by_the_scan_budget_and_use_batched_lookups() {
        const L1: &str = "11111111-1111-4111-8111-111111111111";
        const L2: &str = "22222222-2222-4222-8222-222222222222";
        let ghost = |n: usize| -> Vec<String> {
            (0..n)
                .map(|i| local_json(&format!("00000000-0000-4000-8000-{i:012}")))
                .collect()
        };
        // A: 10 hayalet Local + 1 gerçek Local; B: 10 hayalet + bir geçerli başvuru.
        let mut a = ghost(10);
        a.push(local_json(L1));
        let mut b = ghost(10);
        b.push(ref_json("bbbbbbbbbb1"));
        let mut fake = Fake::new(vec![("A", a.clone()), ("B", b.clone())]);
        fake.mirror.insert("A".into(), vec![L1.into(), L2.into()]);
        // Tarama bütçesi 12: A 11 satır okunur, B yalnız 1 satır (hayalet) okunur ve geçerli
        // başvuruya hiç ulaşılmaz.
        let picks = fake.pick(100, 12);
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].key, format!("lan:A_{L1}"));
        assert_eq!(
            *fake.head_limits.borrow(),
            vec![("A".to_string(), 12), ("B".to_string(), 1)]
        );
        // Satır başına değil, bilgisayar başına bir toplu sorgu.
        assert_eq!(fake.id_queries.get(), 2);
        // Bütçe yetince ikisi de gelir.
        let mut fake = Fake::new(vec![("A", a), ("B", b)]);
        fake.mirror.insert("A".into(), vec![L1.into()]);
        let picks = fake.pick(100, 100);
        assert_eq!(
            keys_of(&picks),
            [format!("lan:A_{L1}"), "ytmusic:bbbbbbbbbb1".to_string()]
        );
        assert!(picks.iter().all(|p| p.to_track().is_some()));
        // Başvurusuz (yalnız Ref) bilgisayarda toplu sorgu hiç yapılmaz.
        let fake = Fake::new(vec![("A", vec![ref_json("aaaaaaaaaa1")])]);
        fake.pick(10, 10);
        assert_eq!(fake.id_queries.get(), 0);
    }

    #[test]
    fn the_last_tap_shows_until_its_own_write_is_read_back() {
        let mut p = LikeTaps::default();
        let first = p.tap("a", true);
        assert_eq!(p.wanted("a"), Some(true));
        let second = p.tap("a", false);
        // The first write ends after the second tap: the heart does not jump back.
        p.written("a", first);
        assert!(p.settled().is_empty());
        p.forget(&[first]);
        assert_eq!(p.wanted("a"), Some(false));
        // A read that began before the write ended does not know its result.
        let early = p.settled();
        p.written("a", second);
        p.forget(&early);
        assert_eq!(p.wanted("a"), Some(false));
        let read = p.settled();
        p.forget(&read);
        assert_eq!(p.wanted("a"), None);
    }

    #[test]
    fn liked_read_started_before_an_event_is_not_applied_over_it() {
        // Olay sırası: okuma başlar -> LikedChanged işlenir -> eski okuma sonucu gelir.
        let mut sync = LikedSync::default();
        let early = sync.begin();
        sync.event();
        assert!(!sync.is_current(early), "eski okuma yeni olayı ezmemeli");
        // Yeniden okuma olaydan sonra başladıysa geçerlidir.
        let retry = sync.begin();
        assert!(sync.is_current(retry));
        // Olaysız okuma doğrudan uygulanır; iki ardışık olay iki jeton atlatır.
        sync.event();
        sync.event();
        assert!(!sync.is_current(retry));
        assert!(sync.is_current(sync.begin()));
    }

    #[test]
    fn hearts_share_one_mirror_set_and_report_state_from_sets_only() {
        // Süreç geneli statik: yalnız bu test yazar (benzersiz anahtarlar).
        let mirror = Arc::new(set(&["ytmusic:onlypc00001", "ytmusic:both0000001"]));
        hearts_set(
            &set(&["ytmusic:both0000001", "ytmusic:onlyme00001"]),
            mirror.clone(),
        );
        assert!(Arc::ptr_eq(&mirror, &hearts().1));
        assert!(hearted("ytmusic:onlypc00001"));
        assert!(pc_only_liked("ytmusic:onlypc00001"));
        assert!(hearted("ytmusic:onlyme00001"));
        assert!(!pc_only_liked("ytmusic:both0000001"));
        assert!(!hearted("ytmusic:nobody00001"));
        // PC beğenisi kalkınca (küme yenilenince) kalp önceki değere bakmadan boşalır.
        hearts_set(&HashSet::new(), Arc::new(HashSet::new()));
        assert!(!hearted("ytmusic:onlypc00001"));
    }
    #[test]
    fn most_played_takes_five_then_goes_by_recency_and_leaves_unplayed_last() {
        // (ad, dinlenme sayısı, son çalınma)
        let rows = vec![
            ("hiç-1", 0, 0),
            ("az", 1, 1),
            ("sayısız-yeni", 0, 90),
            ("a", 9, 2),
            ("b", 7, 3),
            ("eşit-eski", 5, 4),
            ("eşit-yeni", 5, 8),
            ("c", 6, 5),
            ("d", 2, 6),
            ("hiç-2", 0, 0),
        ];
        let names: Vec<&str> = most_played(rows, |r| (r.1, r.2))
            .into_iter()
            .map(|r| r.0)
            .collect();
        assert_eq!(
            names,
            [
                "a",
                "b",
                "c",
                "eşit-yeni",
                "eşit-eski",
                "sayısız-yeni",
                "d",
                "az",
                "hiç-1",
                "hiç-2"
            ]
        );
        // Sayı birikene kadar sıra "son dinlenen"dir; sayısı 0 olan ilk beşe girmez.
        let rows = vec![("eski", 0, 1), ("yeni", 0, 2), ("sayılı", 1, 0)];
        let names: Vec<&str> = most_played(rows, |r| (r.1, r.2))
            .into_iter()
            .map(|r| r.0)
            .collect();
        assert_eq!(names, ["sayılı", "yeni", "eski"]);
    }
    #[test]
    fn entering_the_library_orders_the_first_read_by_the_new_counts() {
        let s = flowy_store::Store::open_in_memory().unwrap();
        s.touch_played_source("album", "al", "Albüm", "", "")
            .unwrap();
        let key = ("album".to_string(), "al".to_string());
        assert_eq!(order_for_view(&s, false, true).1[&key].0, 0);
        s.count_source_play("album", "al").unwrap();
        // Bakılırken yenilenen okuma eski sayıyı korur.
        let (reordered, stats) = order_for_view(&s, false, true);
        assert!(!reordered && stats[&key].0 == 0);
        // Giriş: aynı okuma yeni sayıyla gelir; sonraki girişte değişen bir şey yoktur.
        let (reordered, stats) = order_for_view(&s, true, true);
        assert!(reordered && stats[&key].0 == 1);
        assert!(!order_for_view(&s, true, true).0);
    }

    #[test]
    fn reversing_applies_to_every_order_but_the_manual_one() {
        let names = |sort, descending| {
            let mut cards: Vec<CardItem> = ["a", "b"]
                .iter()
                .map(|n| {
                    card(
                        "local",
                        (*n).into(),
                        String::new(),
                        String::new(),
                        false,
                        String::new(),
                    )
                })
                .collect();
            reverse_if_descending(&mut cards, sort, descending);
            cards.iter().map(|c| c.id.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(names(SORT_MOST_PLAYED, true), ["b", "a"]);
        assert_eq!(names(SORT_MOST_PLAYED, false), ["a", "b"]);
        assert_eq!(names(4, true), ["a", "b"]);
    }

    #[test]
    fn the_all_view_gets_the_sidebars_candidates_once() {
        use flowy_store::PinKind;
        let s = flowy_store::Store::open_in_memory().unwrap();
        s.touch_played_source("album", "al", "Albüm", "Biri", "http://a")
            .unwrap();
        s.touch_played_source("playlist", "PL1", "Uzak", "", "")
            .unwrap();
        s.touch_played_source("artist", "UC1", "Sanatçı", "", "")
            .unwrap();
        s.touch_played_source("album", "sabit", "Sabitli", "", "")
            .unwrap();
        s.set_pinned(PinKind::Album, "sabit", true).unwrap();
        let mixed = mixed_cards(&s, &s.source_stats().unwrap());
        let mut cards = vec![card(
            "album",
            "al".into(),
            "Albüm".into(),
            String::new(),
            false,
            String::new(),
        )];
        append_mixed(&mut cards, mixed);
        let mut got: Vec<String> = cards
            .iter()
            .map(|c| format!("{}:{}", c.kind, c.id))
            .collect();
        got.sort();
        assert_eq!(got, ["album:al", "artist:UC1", "playlist:PL1"]);
        assert!(cards.iter().find(|c| c.kind == "artist").unwrap().round);
    }

    #[test]
    fn a_pinned_list_does_not_drag_its_folder_forward() {
        let s = flowy_store::Store::open_in_memory().unwrap();
        let folder = s.create_folder("Klasör", None).unwrap();
        let pinned = s.create_playlist("Sabit", Some(folder)).unwrap();
        s.create_playlist("İçerdeki", Some(folder)).unwrap();
        let other = s.create_playlist("Diğer", None).unwrap();
        s.set_pinned(PinKind::Playlist, &pinned.to_string(), true)
            .unwrap();
        let playlists = s.playlists_sorted(LibrarySort::Recent).unwrap();
        let folders = s.folders().unwrap();
        let cards = vec![
            folder_card(&folders[0], 2, 0),
            local_card(playlists.iter().find(|p| p.id == other).unwrap(), false, ""),
        ];
        let stats: flowy_store::SourceStats = [
            (("local".to_string(), pinned.to_string()), (9, 20)),
            (("local".to_string(), other.to_string()), (1, 10)),
        ]
        .into_iter()
        .collect();
        let pins = s.pinned().unwrap();
        let out = most_played_cards(cards, &playlists, &folders, &pins, &stats);
        assert_eq!(out[0].kind.as_str(), "local");
        assert_eq!(out[1].kind.as_str(), "folder");
    }

    #[test]
    fn a_folder_stands_at_its_first_list_and_keeps_its_lists_inside() {
        let s = flowy_store::Store::open_in_memory().unwrap();
        let top = s.create_folder("Üst", None).unwrap();
        let sub = s.create_folder("Alt", Some(top)).unwrap();
        let add = |name: &str, folder: Option<i64>| s.create_playlist(name, folder).unwrap();
        let (root, inner, deep) = (
            add("Kök", None),
            add("İç", Some(top)),
            add("Derin", Some(sub)),
        );
        let playlists = s.playlists_sorted(LibrarySort::Recent).unwrap();
        let folders = s.folders().unwrap();
        let list = |id: i64| local_card(playlists.iter().find(|p| p.id == id).unwrap(), false, "");
        let folder = |id: i64| folder_card(folders.iter().find(|f| f.id == id).unwrap(), 1, 0);
        let mut stats = flowy_store::SourceStats::new();
        stats.insert(("local".into(), deep.to_string()), (9, 1));
        stats.insert(("local".into(), root.to_string()), (1, 2));
        let names = |cards: Vec<CardItem>| -> Vec<String> {
            most_played_cards(cards, &playlists, &folders, &[], &stats)
                .into_iter()
                .map(|c| c.title.to_string())
                .collect()
        };
        // En üstte: klasör, içindeki en çok dinlenen listenin yerinde.
        assert_eq!(names(vec![folder(top), list(root)]), ["Üst", "Kök"]);
        // Klasörün içinde: hiçbir liste kaybolmaz, alt klasör kendi listesinin yerinde.
        assert_eq!(names(vec![folder(sub), list(inner)]), ["Alt", "İç"]);
        assert_eq!(names(vec![list(deep)]), ["Derin"]);
    }
}
