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

use super::{CARD_ART_PX, LIKED_ROUTE, SmartEntry};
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

/// Sıralama: 0 Son, 1 Alfabetik, 2 Oluşturulma.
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

/// Aynadaki bir girdinin şarkı anahtarı (`sağlayıcı:kimlik`), şarkıyı kurmadan.
/// `flowy_lan::mirror_entries_to_tracks` ile aynı kurallar: başvuru `lan`/`local` olamaz ve
/// YouTube Music kimliği geçerli 11 karakterlik video kimliği olmalıdır (testle sınanır).
pub fn mirror_entry_key(host_id: &str, json: &str) -> Option<String> {
    use flowy_store::LanEntry;
    match serde_json::from_str::<LanEntry>(json).ok()? {
        LanEntry::Local { track_id } => Some(format!(
            "{}:{}",
            flowy_store::LAN_PROVIDER,
            flowy_store::lan_track_id(host_id, &track_id)
        )),
        LanEntry::Ref { provider, id, .. } => {
            let ok = provider != flowy_store::LAN_PROVIDER
                && provider != flowy_store::LOCAL_PROVIDER
                && (provider != flowy_ytmusic::PROVIDER_ID
                    || flowy_ytmusic::is_valid_video_id(&id));
            ok.then(|| format!("{provider}:{id}"))
        }
    }
}

/// Bağlı bilgisayarların aynadaki beğenileri (Store'dan; ağ yok), bilgisayar sırasıyla; toplam
/// en çok `MAX_MIRROR_LIKES` satır okunur.
pub fn mirror_liked_tracks(st: &flowy_store::Store) -> Vec<Track> {
    let mut out = Vec::new();
    let mut budget = MAX_MIRROR_LIKES;
    for h in st.lan_hosts().unwrap_or_default() {
        if budget == 0 {
            break;
        }
        let jsons = st
            .lan_mirror_likes_head(&h.host_id, budget)
            .unwrap_or_default();
        budget = budget.saturating_sub(jsons.len());
        out.extend(
            flowy_lan::mirror_entries_to_tracks(st, &h.host_id, &jsons, usize::MAX)
                .unwrap_or_default(),
        );
    }
    out
}

/// Bilgisayar beğenilerinin şarkı anahtarları (`sağlayıcı:kimlik`): şarkı kurmadan, aynı
/// sınırla (`MAX_MIRROR_LIKES`). Kalp kümesi ve sayaçlar bunu kullanır.
pub fn mirror_like_keys(st: &flowy_store::Store) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut budget = MAX_MIRROR_LIKES;
    for h in st.lan_hosts().unwrap_or_default() {
        if budget == 0 {
            break;
        }
        let jsons = st
            .lan_mirror_likes_head(&h.host_id, budget)
            .unwrap_or_default();
        budget = budget.saturating_sub(jsons.len());
        out.extend(jsons.iter().filter_map(|j| mirror_entry_key(&h.host_id, j)));
    }
    out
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
    let head = flowy_lan::mirror_entries_to_tracks(st, host_id, jsons, super::MOSAIC_SCAN)
        .unwrap_or_default();
    super::mosaic_art_url(&head, super::CARD_ART_PX)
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
            let art = best_thumbnail(&t.thumbnails, CARD_ART_PX)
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
            let mut c = card(
                kind_s,
                id.clone(),
                meta.map(|m| m.title.clone()).unwrap_or_else(|| id.clone()),
                meta.map(|m| tf("Sabitlendi · {subtitle}", &[("subtitle", &m.subtitle)]))
                    .unwrap_or_else(|| t("Sabitlendi").into()),
                round,
                meta.map(|m| m.art_url.clone()).unwrap_or_default(),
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
            let playlists = st.lan_mirror_playlists(&host.host_id).unwrap_or_default();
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

/// "Beğenilenlerden liste yap" için ad: "Beğenilenler (11.12.2026)".
pub fn liked_playlist_name(day: u32, month: u32, year: i32) -> String {
    format!("Beğenilenler ({day:02}.{month:02}.{year})")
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

/// Kalp dolu gösterilmeli mi: çekirdeğin bildirdiği `core_liked` ya da bilgisayarın beğenisi.
pub fn heart_filled(key: &str, core_liked: bool) -> bool {
    core_liked || hearts().1.contains(key)
}

/// Yalnız bilgisayarın beğendiği şarkı mı (telefonda beğeni kaydı yok)?
pub fn pc_only_liked(key: &str) -> bool {
    let h = hearts();
    h.1.contains(key) && !h.0.contains(key)
}

/// Kalp dolu mu: telefonun kendi beğenisi ya da bağlı bilgisayarın beğenisi (çekirdeğin
/// önceki arayüz değerine bakmadan, yalnız kümelerden).
pub fn hearted(key: &str) -> bool {
    let h = hearts();
    h.0.contains(key) || h.1.contains(key)
}

/// Sonucu (`LikedChanged`) henüz gelmemiş beğeni komutları: aynı şarkıya ikinci hızlı dokunuş
/// eski kümelere bakıp "yalnız bilgisayar" engelini aşmasın. Sonuç gelmezse kayıt `TTL` sonra
/// kendiliğinden düşer.
#[derive(Default)]
pub struct PendingLikes(HashMap<String, std::time::Instant>);

impl PendingLikes {
    pub const TTL: std::time::Duration = std::time::Duration::from_secs(3);

    /// Komut gönderilebilir mi? Aynı anahtar için bekleyen varsa `false`; yoksa kaydeder.
    pub fn begin(&mut self, key: &str, now: std::time::Instant) -> bool {
        if let Some(at) = self.0.get(key)
            && now.saturating_duration_since(*at) < Self::TTL
        {
            return false;
        }
        self.0.insert(key.to_string(), now);
        true
    }

    /// Sonuç geldi: anahtar yeniden kullanılabilir.
    pub fn done(&mut self, key: &str) {
        self.0.remove(key);
    }
}

static PENDING_LIKES: std::sync::LazyLock<std::sync::Mutex<PendingLikes>> =
    std::sync::LazyLock::new(Default::default);

/// Yalnız Android: `key` için bir beğeni komutu göndermeden önce çağrılır; `false` ise aynı
/// şarkının bir komutu hâlâ bekliyor, yenisi gönderilmez. Masaüstünde her zaman `true`.
pub fn like_begin(key: &str) -> bool {
    if !cfg!(target_os = "android") {
        return true;
    }
    PENDING_LIKES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .begin(key, std::time::Instant::now())
}

/// `LikedChanged` geldi: `key` için bekleyen komut tamamlandı.
pub fn like_done(key: &str) {
    PENDING_LIKES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .done(key);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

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

    #[test]
    fn pending_like_blocks_second_toggle_until_done_or_ttl() {
        let mut p = PendingLikes::default();
        let t0 = Instant::now();
        assert!(p.begin("ytmusic:a", t0));
        assert!(!p.begin("ytmusic:a", t0 + Duration::from_millis(100)));
        // Başka şarkı etkilenmez.
        assert!(p.begin("ytmusic:b", t0));
        p.done("ytmusic:a");
        assert!(p.begin("ytmusic:a", t0 + Duration::from_millis(200)));
        // Sonuç hiç gelmezse süre dolunca yeniden denenebilir.
        assert!(!p.begin("ytmusic:a", t0 + Duration::from_millis(300)));
        assert!(p.begin(
            "ytmusic:a",
            t0 + Duration::from_millis(200) + PendingLikes::TTL
        ));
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
}
