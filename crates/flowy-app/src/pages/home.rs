//! Ana sayfa rafları ve kişisel ana sayfa: zevk profili, kişisel raflar, yakınlık süzgeci
//! ve gizlenen sanatçılar. Ağ ve arayüz içermeyen saf mantık burada; istekleri
//! `controller.rs` yapar.

use std::collections::HashSet;
use std::future::Future;

use flowy_plugin_api::{
    AlbumKind, AlbumSummary, Artist, ArtistRef, ArtistSummary, HomeShelf, MediaItem,
    PlaylistSummary, ProviderResult, Track,
};
use flowy_store::{HiddenArtist, TopArtist, normalize_name};
use serde::{Deserialize, Serialize};

use super::{media_card, track_card};
use crate::CardItem;
use crate::i18n::{mark, t};

/// Raf başına en çok bu kadar kart (yatay kaydırma, bellek sınırı).
pub const SHELF_LIMIT: usize = 20;
/// Zevk profili bu kadar günlük dinlemeden çıkar.
pub const TOP_ARTIST_DAYS: i64 = 90;
/// Zevk profilindeki en çok sanatçı.
pub const TOP_ARTIST_LIMIT: usize = 15;
/// Sayfası alınan en çok sanatçı (istek bütçesi).
pub const FETCH_ARTISTS: usize = 8;
/// Aynı anda en çok bu kadar sanatçı sayfası istenir.
pub const FETCH_CONCURRENCY: usize = 3;
/// Aktarılan kitaplıktaki kimliksiz sanatçılar için en çok arama (istek bütçesi).
pub const LIBRARY_LOOKUPS: usize = 6;
/// Süzülen genel raf bundan az öğeyle kalırsa gösterilmez.
pub const MIN_FILTERED_ITEMS: usize = 3;
/// Bir sanatçının "yeni" rafına verdiği en çok yayın.
const RELEASES_PER_ARTIST: usize = 2;
/// Tür seçimi başına tohum olarak alınan sanatçı.
pub const ARTISTS_PER_GENRE: usize = 3;
/// Tohum sanatçılar için en çok tür araması.
pub const MAX_GENRE_SEARCHES: usize = 4;
/// Kaydedilen en çok tohum sanatçı.
pub const MAX_SEED_ARTISTS: usize = 30;

pub const SHELF_RECENT: &str = mark("Son çalınanlar");
pub const SHELF_SMART: &str = mark("Akıllı listeler");
pub const SHELF_NEW: &str = mark("Yeni çıkanlar");
/// "Yeni çıkanlar" rafı, kişisel öğe azsa diğer yeni çıkanlarla bu sayıya tamamlanır.
pub const NEW_RELEASES_MIN: usize = 8;
pub const SHELF_RELATED: &str = mark("Benzer sanatçılar");
pub const SHELF_MIXES: &str = mark("Sana özel karışımlar");
/// Hesap raflarının sağlayıcıdan (`YtMusic::personal_home`) gelen adları; çeviri için burada.
pub const SHELF_ACCOUNT_LIKED: &str = mark("Beğendiğin şarkılar");
pub const SHELF_ACCOUNT_LISTS: &str = mark("Kütüphanendeki listeler");

/// Ülke rafları: ülke adının hâl eki yalnız Türkçede kurulur, öteki diller ülke adı geçmeyen
/// karşılığı kullanır.
const SHELF_POPULAR: &str = mark("Ülkende popüler");
const SHELF_TOP: &str = mark("Ülkende en çok dinlenenler");
const SHELF_TRENDING: &str = mark("Ülkende yükselenler");
/// Ülke listelerinin sağlayıcıdan gelen öteki adları; çeviri için burada.
const _: [&str; 2] = [mark("Popüler listeler"), mark("Popüler sanatçılar")];

/// Rafın seçili dildeki başlığı. Türkçede ülkenin adı korunur.
pub fn shelf_title(title: &str) -> &str {
    if crate::i18n::active() == "tr" {
        return title;
    }
    t(shelf_source(title))
}

/// Ülke adı geçen başlığın çevrilebilir karşılığı; öteki başlıklar aynen kalır.
fn shelf_source(title: &str) -> &str {
    match flowy_ytmusic::region::without_place(title) {
        Some("popüler") => SHELF_POPULAR,
        Some("en çok dinlenenler") => SHELF_TOP,
        Some("yükselenler") => SHELF_TRENDING,
        _ => title,
    }
}

/// İlk açılış seçicisindeki türler (arama sorgusu olarak da kullanılır).
pub const GENRES: [&str; 12] = [
    "Türkçe rap",
    "Türkçe pop",
    "Türk rock",
    "Arabesk",
    "Anadolu rock",
    "Elektronik",
    "Yabancı pop",
    "Yabancı rap",
    "Lo-fi",
    "Caz",
    "Klasik",
    "Metal",
];

/// Bir rafın görünüm modeli (başlık + kartlar).
#[derive(Debug, Clone)]
pub struct ShelfVm {
    pub title: String,
    pub items: Vec<CardItem>,
}

/// Yerel "Son çalınanlar" rafı (geçmiş varsa) + sağlayıcı rafları. Boş raflar atlanır.
pub fn home_shelves(
    recent: &[Track],
    remote: &[HomeShelf],
    smart: &[super::SmartEntry],
) -> Vec<ShelfVm> {
    home_shelves_with_smart(recent, remote, Some(smart))
}

/// Rafları ilk açılış seçicisi için kurar; seçici görünürken akıllı rafı göstermez.
pub fn picker_shelves(recent: &[Track], remote: &[HomeShelf]) -> Vec<ShelfVm> {
    home_shelves_with_smart(recent, remote, None)
}

fn home_shelves_with_smart(
    recent: &[Track],
    remote: &[HomeShelf],
    smart: Option<&[super::SmartEntry]>,
) -> Vec<ShelfVm> {
    let mut out = Vec::new();
    if !recent.is_empty() {
        out.push(ShelfVm {
            title: SHELF_RECENT.into(),
            items: recent.iter().take(SHELF_LIMIT).map(track_card).collect(),
        });
    }
    if let Some(smart) = smart {
        out.push(ShelfVm {
            title: SHELF_SMART.into(),
            items: super::library::smart_playlist_cards(smart),
        });
    }
    for s in remote {
        let items: Vec<CardItem> = s.items.iter().take(SHELF_LIMIT).map(media_card).collect();
        if !items.is_empty() && !s.title.trim().is_empty() {
            out.push(ShelfVm {
                title: s.title.clone(),
                items,
            });
        }
    }
    out
}

/// Geçmişte aynı şarkı birden çok kez olabilir: ilk görüleni tut.
pub fn dedup_recent(plays: Vec<Track>) -> Vec<Track> {
    let mut seen = std::collections::HashSet::new();
    plays
        .into_iter()
        .filter(|t| seen.insert(flowy_core::track_key(t)))
        .collect()
}

// --- Zevk profili ---

/// İlk açılışta seçilen sanatçı (ayarlarda saklanır).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedArtist {
    pub id: String,
    pub name: String,
}

/// Zevk profilindeki sanatçı. Kimliksiz olanlar yalnız ada göre süzgece katılır.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TasteArtist {
    pub id: Option<String>,
    pub name: String,
}

/// Zevk profilinin kaynağı (rapor ve testler için).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TasteSource {
    History,
    /// Hesabın beğenileri ya da hesaptan aktarılan kitaplık.
    Account,
    Seeds,
    /// Geçmiş, hesap beğenileri ve tohumlar birlikte.
    Mixed,
    None,
}

/// Geçmiş bu toplam puana (yaklaşık dinleme sayısı × 1..2) ulaşınca zevk profili tümüyle
/// geçmişten gelir; altında hesap beğenileri ve tohumlara pay ayrılır.
pub const HISTORY_FULL_WEIGHT: f64 = 40.0;

/// Zevk profili: yerel dinleme geçmişi, bağlı hesabın beğenileri, hesaptan aktarılan kitaplık
/// (`library`) ve ilk açılışta seçilen tohum sanatçılar harmanlanır. Geçmiş azken (toplam puanı [`HISTORY_FULL_WEIGHT`]
/// altında) sayfası alınacak ilk [`FETCH_ARTISTS`] yerin bir kısmı hesap ve tohumlara
/// ayrılır; böylece tek bir dinleme seçilen türleri silmez. Geçmiş biriktikçe pay
/// geçmişe kayar; dolunca aktarılan kitaplık hiç katılmaz. Gizlenen sanatçılar çıkarılır; en çok [`TOP_ARTIST_LIMIT`] sanatçı.
pub fn taste_artists(
    top: &[TopArtist],
    account: &[HomeShelf],
    library: &[TopArtist],
    seeds: &[SeedArtist],
    hidden: &ArtistSet,
) -> (Vec<TasteArtist>, TasteSource) {
    let visible = |v: Vec<TasteArtist>| -> Vec<TasteArtist> {
        v.into_iter()
            .filter(|a| !hidden.contains(a.id.as_deref(), &a.name))
            .collect()
    };
    let ranked = |v: &[TopArtist]| -> Vec<TasteArtist> {
        visible(
            v.iter()
                .map(|t| TasteArtist {
                    id: t.id.clone(),
                    name: t.name.clone(),
                })
                .collect(),
        )
    };
    let history = ranked(top);
    let weight = history_weight(top, hidden);
    let mut acc = visible(account_artists(account));
    if weight < HISTORY_FULL_WEIGHT && !library.is_empty() {
        // Hesap rafı ve aktarılan kitaplık çoğunlukla aynı sanatçılardır: payı bir kez alırlar.
        acc = distinct(interleave(acc, ranked(library), usize::MAX));
    }
    let seeds = visible(
        seeds
            .iter()
            .map(|s| TasteArtist {
                id: Some(s.id.clone()).filter(|i| !i.is_empty()),
                name: s.name.clone(),
            })
            .collect(),
    );
    // Hesap ve tohumlar dönüşümlü (ikisi de kullanıcının açık seçimi).
    let others = interleave(acc.clone(), seeds.clone(), FETCH_ARTISTS + TOP_ARTIST_LIMIT);

    let other_slots = shared_slots(weight)
        .min(others.len())
        // Geçmiş varsa en az iki yer onun.
        .min(if history.is_empty() {
            FETCH_ARTISTS
        } else {
            FETCH_ARTISTS.saturating_sub(2)
        });
    let hist_slots = FETCH_ARTISTS - other_slots;

    // İlk pencere: kotalarla dönüşümlü; sonra geçmişin, sonra diğerlerinin kalanı.
    let (h_head, h_tail) = split(history.clone(), hist_slots);
    let (o_head, o_tail) = split(others, other_slots);
    let mut all = interleave(h_head, o_head, usize::MAX);
    all.extend(h_tail);
    all.extend(o_tail);

    let mut out = distinct(all);
    out.truncate(TOP_ARTIST_LIMIT);

    let from = |set: &[TasteArtist]| {
        out.iter().any(|a| {
            set.iter().any(|b| {
                artist_key(a.id.as_deref(), &a.name) == artist_key(b.id.as_deref(), &b.name)
            })
        })
    };
    let used = [from(&history), from(&acc), from(&seeds)];
    let source = match used {
        [false, false, false] => TasteSource::None,
        [true, false, false] => TasteSource::History,
        [false, true, false] => TasteSource::Account,
        [false, false, true] => TasteSource::Seeds,
        _ => TasteSource::Mixed,
    };
    (out, source)
}

/// Geçmişin puanına göre hesap, kitaplık ve tohumlara kalan sanatçı sayfası sayısı.
fn shared_slots(weight: f64) -> usize {
    let maturity = (weight / HISTORY_FULL_WEIGHT).clamp(0.0, 1.0);
    ((1.0 - maturity) * FETCH_ARTISTS as f64).round() as usize
}

/// Her sanatçının ilk geçişi kalır (kimliğe ya da ada göre).
fn distinct(v: Vec<TasteArtist>) -> Vec<TasteArtist> {
    let mut seen = ArtistSet::default();
    v.into_iter()
        .filter(|a| {
            let fresh = !seen.contains(a.id.as_deref(), &a.name);
            seen.insert(a.id.as_deref(), &a.name);
            fresh
        })
        .collect()
}

/// Aktarılan kitaplıkta kimliği bilinmeyen sanatçılardan aranacaklar (TV oturumu yalnız ad
/// verir; kimliksiz sanatçının sayfası alınamaz). Geçmiş doldukça azalır, dolunca biter.
pub fn library_lookups(library: &[TopArtist], hidden: &ArtistSet, weight: f64) -> Vec<String> {
    let slots = shared_slots(weight);
    library
        .iter()
        .filter(|a| !hidden.contains(a.id.as_deref(), &a.name))
        .take(slots)
        .filter(|a| a.id.is_none())
        .map(|a| a.name.clone())
        .take(LIBRARY_LOOKUPS)
        .collect()
}

/// Arama sonucundan kimliği yalnız ad birebir (normalleştirilmiş) aynıysa alır; benzer adlı
/// başka bir sanatçı profile giremez.
pub fn resolve_library_id(library: &mut [TopArtist], name: &str, found: &[ArtistSummary]) {
    let want = normalize_name(name);
    let Some(hit) = found
        .iter()
        .find(|a| !a.id.trim().is_empty() && normalize_name(&a.name) == want)
    else {
        return;
    };
    for a in library
        .iter_mut()
        .filter(|a| a.id.is_none() && a.name == name)
    {
        a.id = Some(hit.id.clone());
    }
}

fn split<T>(mut v: Vec<T>, n: usize) -> (Vec<T>, Vec<T>) {
    let tail = v.split_off(n.min(v.len()));
    (v, tail)
}

/// İki listeyi dönüşümlü birleştirir (biri bitince diğeri sürer), en çok `limit` öğe.
fn interleave<T>(a: Vec<T>, b: Vec<T>, limit: usize) -> Vec<T> {
    let mut out = Vec::new();
    let (mut a, mut b) = (a.into_iter(), b.into_iter());
    loop {
        let x = a.next();
        let y = b.next();
        if x.is_none() && y.is_none() {
            break;
        }
        out.extend(x);
        out.extend(y);
    }
    out.truncate(limit);
    out
}

/// Yükleme sürerken gizleme listesi değiştiyse (nesil sayacı arttıysa) bellekteki güncel
/// liste kalır; yüklemenin başında okunan liste eskidir. Değişmediyse depodan okunan
/// liste kullanılır.
pub fn hidden_after_load(
    fetched: Vec<HiddenArtist>,
    current: &[HiddenArtist],
    gen_at_start: u64,
    gen_now: u64,
) -> Vec<HiddenArtist> {
    if gen_now != gen_at_start {
        current.to_vec()
    } else {
        fetched
    }
}

/// Oturum çerezi olduğu için seçici atlandıysa ama hesap rafları gelmediyse (oturum
/// süresi dolmuş) ve başka sinyal de yoksa ilk açılış seçicisi yine gösterilir.
pub fn onboard_after_fetch(fallback: bool, raw: &HomeRaw) -> bool {
    fallback && raw.account.is_empty() && raw.taste.is_empty()
}

/// Hesap raflarındaki şarkıların sanatçıları, geçiş sayısına göre sıralı.
fn account_artists(account: &[HomeShelf]) -> Vec<TasteArtist> {
    let mut counts: Vec<(TasteArtist, usize)> = Vec::new();
    for s in account {
        for m in &s.items {
            if let MediaItem::Track(t) = m
                && let Some(a) = t.artists.first()
            {
                let key = artist_key(a.id.as_deref(), &a.name);
                match counts
                    .iter_mut()
                    .find(|(x, _)| artist_key(x.id.as_deref(), &x.name) == key)
                {
                    Some((_, n)) => *n += 1,
                    None if key.is_some() => counts.push((
                        TasteArtist {
                            id: a.id.clone().filter(|i| !i.is_empty()),
                            name: a.name.clone(),
                        },
                        1,
                    )),
                    None => {}
                }
            }
        }
    }
    // Kararlı sıralama: eşit sayıda ilk görülen önde.
    counts.sort_by_key(|c| std::cmp::Reverse(c.1));
    counts.into_iter().map(|(a, _)| a).collect()
}

fn artist_key(id: Option<&str>, name: &str) -> Option<String> {
    flowy_store::hidden_artist_key(id, name)
}

/// Sanatçı kümesi: kimliğe ya da normalleştirilmiş ada göre eşleşir.
#[derive(Debug, Clone, Default)]
pub struct ArtistSet {
    ids: HashSet<String>,
    names: HashSet<String>,
}

impl ArtistSet {
    pub fn insert(&mut self, id: Option<&str>, name: &str) {
        if let Some(i) = id.map(str::trim).filter(|i| !i.is_empty()) {
            self.ids.insert(i.to_string());
        }
        let n = flowy_store::artist_match_name(name);
        if !n.is_empty() {
            self.names.insert(n);
        }
    }

    pub fn contains(&self, id: Option<&str>, name: &str) -> bool {
        if let Some(i) = id.map(str::trim).filter(|i| !i.is_empty())
            && self.ids.contains(i)
        {
            return true;
        }
        let n = flowy_store::artist_match_name(name);
        !n.is_empty() && self.names.contains(&n)
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.names.is_empty()
    }

    pub fn from_hidden(hidden: &[HiddenArtist]) -> ArtistSet {
        let mut s = ArtistSet::default();
        for h in hidden {
            s.insert(h.id.as_deref(), &h.name);
        }
        s
    }
}

/// Öğenin sanatçıları: şarkı ve albümde künye, sanatçı kartında kendisi; listede yok.
pub fn item_artists(m: &MediaItem) -> Vec<(Option<&str>, &str)> {
    fn refs(v: &[ArtistRef]) -> Vec<(Option<&str>, &str)> {
        v.iter()
            .map(|a| (a.id.as_deref(), a.name.as_str()))
            .collect()
    }
    match m {
        MediaItem::Track(t) => refs(&t.artists),
        MediaItem::Album(a) => refs(&a.artists),
        MediaItem::Artist(a) => vec![(Some(a.id.as_str()), a.name.as_str())],
        MediaItem::Playlist(_) => Vec::new(),
    }
}

/// Öğenin "İlgilenmiyorum" ile gizlenecek ana sanatçısı.
pub fn primary_artist(m: &MediaItem) -> Option<(Option<String>, String)> {
    item_artists(m)
        .into_iter()
        .find(|(id, name)| artist_key(*id, name).is_some())
        .map(|(id, name)| (id.map(str::to_string), name.to_string()))
}

fn is_hidden(m: &MediaItem, hidden: &ArtistSet) -> bool {
    item_artists(m)
        .iter()
        .any(|(id, name)| hidden.contains(*id, name))
}

// --- Kişisel raflar ---

/// Sanatçı sayfalarından çıkan kişisel raflar.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PersonalFeed {
    pub new_releases: Vec<AlbumSummary>,
    pub related: Vec<ArtistSummary>,
    pub mixes: Vec<PlaylistSummary>,
    /// Bütün benzer sanatçılar (raf sınırı yok): yakınlık süzgeci bunu kullanır.
    pub related_all: Vec<ArtistSummary>,
}

/// Sanatçı sayfalarını (zevk sırasıyla) kişisel raflara çevirir: her sanatçının en yeni
/// yayınları, profilde olmayan benzer sanatçılar ve sanatçı listeleri. Sırayla birer birer
/// alınır, kimliğe göre tekilleştirilir, raf başına [`SHELF_LIMIT`].
pub fn personal_feed(taste: &[TasteArtist], pages: &[Artist]) -> PersonalFeed {
    let mut tasteset = ArtistSet::default();
    for a in taste {
        tasteset.insert(a.id.as_deref(), &a.name);
    }
    for p in pages {
        tasteset.insert(Some(&p.summary.id), &p.summary.name);
    }

    let mut per_artist: Vec<Vec<AlbumSummary>> = pages
        .iter()
        .map(|p| {
            let mut v: Vec<AlbumSummary> = p
                .singles
                .iter()
                .map(|a| (a, AlbumKind::Single))
                .chain(p.albums.iter().map(|a| (a, AlbumKind::Album)))
                .map(|(a, kind)| {
                    let mut a = a.clone();
                    // Sağlayıcı türü vermediyse sayfadaki listeden (single'lar / albümler).
                    a.kind = a.kind.or(Some(kind));
                    // Sanatçı sayfasındaki albümlerde künye boş olabilir: sayfanın sanatçısı
                    // yazılır ki gizleme ve süzgeç çalışsın.
                    if a.artists.is_empty() {
                        a.artists.push(ArtistRef {
                            id: Some(p.summary.id.clone()).filter(|i| !i.is_empty()),
                            name: p.summary.name.clone(),
                        });
                    }
                    a
                })
                .collect();
            // En yeni önce; yılı olmayanlar sona (sıra korunur).
            v.sort_by_key(|a| std::cmp::Reverse(a.year.unwrap_or(0)));
            v.truncate(RELEASES_PER_ARTIST);
            v
        })
        .collect();
    let mut new_releases = round_robin(&mut per_artist, |a| a.id.clone());
    new_releases.sort_by_key(|a| std::cmp::Reverse(a.year.unwrap_or(0)));

    let mut related: Vec<Vec<ArtistSummary>> = pages
        .iter()
        .map(|p| {
            p.related
                .iter()
                .filter(|r| !tasteset.contains(Some(&r.id), &r.name))
                .cloned()
                .collect()
        })
        .collect();
    let mut seen_rel = HashSet::new();
    let related_all: Vec<ArtistSummary> = related
        .iter()
        .flatten()
        .filter(|a| !a.id.is_empty() && seen_rel.insert(a.id.clone()))
        .cloned()
        .collect();
    let related = round_robin(&mut related, |a| a.id.clone());

    let mut mixes: Vec<Vec<PlaylistSummary>> = pages.iter().map(|p| p.playlists.clone()).collect();
    let mixes = round_robin(&mut mixes, |p| p.id.clone());

    PersonalFeed {
        new_releases,
        related,
        mixes,
        related_all,
    }
}

/// Listelerden sırayla birer öğe alır (kimliği boş ya da tekrar edenler atlanır).
fn round_robin<T>(lists: &mut [Vec<T>], key: impl Fn(&T) -> String) -> Vec<T> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for l in lists.iter_mut() {
        l.reverse();
    }
    while out.len() < SHELF_LIMIT && lists.iter().any(|l| !l.is_empty()) {
        for l in lists.iter_mut() {
            if let Some(x) = l.pop() {
                let k = key(&x);
                if !k.is_empty() && seen.insert(k) && out.len() < SHELF_LIMIT {
                    out.push(x);
                }
            }
        }
    }
    out
}

/// Sayfası alınacak sanatçı kimlikleri: kimliği olan ilk [`FETCH_ARTISTS`] sanatçı.
pub fn fetch_ids(taste: &[TasteArtist]) -> Vec<String> {
    taste
        .iter()
        .filter_map(|a| a.id.clone())
        .filter(|i| !i.trim().is_empty())
        .take(FETCH_ARTISTS)
        .collect()
}

/// Sanatçı sayfalarını en çok [`FETCH_CONCURRENCY`] eşzamanlı istekle alır; sonuçlar
/// verilen sırayla döner. Başarısız (ya da paniğe düşen) istekler atlanır. Tokio çalışma
/// zamanı içinden çağrılmalıdır.
pub async fn fetch_artist_pages<F, Fut>(ids: Vec<String>, fetch: F) -> Vec<Artist>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = ProviderResult<Artist>> + Send + 'static,
{
    let mut slots: Vec<Option<Artist>> = vec![None; ids.len()];
    let mut set = tokio::task::JoinSet::new();
    let mut next = 0;
    loop {
        while set.len() < FETCH_CONCURRENCY && next < ids.len() {
            let fut = fetch(ids[next].clone());
            let i = next;
            set.spawn(async move { (i, fut.await) });
            next += 1;
        }
        match set.join_next().await {
            Some(Ok((i, Ok(a)))) => slots[i] = Some(a),
            Some(_) => {}
            None => break,
        }
    }
    slots.into_iter().flatten().collect()
}

// --- Raf birleştirme ---

/// Ağdan alınan ham ana sayfa verisi. Önbellekte bu tutulur; gizleme, "Geri al" ve genel
/// liste ayarı ağsız yeniden uygulanır.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HomeRaw {
    /// Bağlı hesabın rafları (beğenilenler, kütüphane listeleri).
    pub account: Vec<HomeShelf>,
    pub taste: Vec<TasteArtist>,
    pub feed: PersonalFeed,
    /// Bölgenin yeni çıkan albüm ve single'ları ("Yeni çıkanlar" rafında kişisel sıralanır).
    pub new_albums: Vec<AlbumSummary>,
    /// Bölgenin liste rafları (en çok dinlenenler, yükselenler, listeler, sanatçılar).
    pub charts: Vec<HomeShelf>,
    /// İlk açılışta seçilen tohum sanatçılar (türler dahil): "Yeni çıkanlar"da benzer
    /// sanatçılarla aynı katmanda sayılır.
    pub seeds: Vec<SeedArtist>,
    /// Ülkede en çok dinlenen şarkılar ve rafın başlığı ("Türkiye'de popüler").
    pub popular: Vec<Track>,
    pub popular_title: String,
    /// Gizlenmemiş yerel geçmişin toplam puanı (bkz. [`HISTORY_FULL_WEIGHT`]).
    pub history_weight: f64,
    /// Yerel geçmişteki sanatçılar: öneri süzgecinden muaf (geçmişin götürdüğü yer).
    pub history_artists: Vec<TasteArtist>,
    /// Hesaptan aktarılmış bir kitaplık var (ülke rafı kişisel rafların ardına iner).
    pub has_library: bool,
}

/// Öneri süzgecinden muaf sanatçılar: yerel geçmiş.
pub fn exempt_artists(raw: &HomeRaw) -> ArtistSet {
    let mut s = ArtistSet::default();
    for a in &raw.history_artists {
        s.insert(a.id.as_deref(), &a.name);
    }
    s
}

/// Kişisel olmayan rafta önerilebilir mi: sanatçısı geçmişte varsa her zaman; yoksa
/// siyasi, taraftar, vaaz ve emeksiz kanal içeriği değilse (bkz. `home_filter`).
pub fn recommendable(m: &MediaItem, exempt: &ArtistSet) -> bool {
    item_artists(m)
        .iter()
        .any(|(id, name)| exempt.contains(*id, name))
        || super::home_filter::classify(m).is_none()
}

/// Süzgeç rafı [`MIN_FILTERED_ITEMS`] altına düşürdüyse, raf temiz ülke listesinden
/// (zaten süzülmüş) tamamlanır; süzülmemiş genel havuz asla kullanılmaz.
pub fn backfill(mut items: Vec<MediaItem>, pool: &[MediaItem]) -> Vec<MediaItem> {
    if items.len() >= MIN_FILTERED_ITEMS {
        return items;
    }
    for m in pool {
        if items.len() >= MIN_FILTERED_ITEMS {
            break;
        }
        if !items.contains(m) {
            items.push(m.clone());
        }
    }
    items
}

/// Ülkede popüler şarkılardan önerilebilir olanlar (ilk açılış rafı ve ana sayfa).
pub fn clean_popular(tracks: &[Track], exempt: &ArtistSet) -> Vec<Track> {
    tracks
        .iter()
        .filter(|t| recommendable(&MediaItem::Track((*t).clone()), exempt))
        .cloned()
        .collect()
}

/// Geçmiş bu puanın altındayken (yaklaşık 10 dinleme) ve bağlı hesap rafı yokken ülke rafı
/// en üstte durur; sonra kişisel rafların ardına iner.
pub const POPULAR_TOP_UNTIL: f64 = HISTORY_FULL_WEIGHT / 2.0;

/// Ülke rafı en üstte mi: ilk kurulum, "Geç" ya da yalnız tohum seçimi (geçmiş az, hesap ya da
/// aktarılmış kitaplık yok).
pub fn popular_first(raw: &HomeRaw) -> bool {
    raw.account.is_empty() && !raw.has_library && raw.history_weight < POPULAR_TOP_UNTIL
}

/// Geçmişin toplam puanı, gizlenen sanatçılar hariç.
pub fn history_weight(top: &[TopArtist], hidden: &ArtistSet) -> f64 {
    top.iter()
        .filter(|t| !hidden.contains(t.id.as_deref(), &t.name))
        .map(|t| t.score)
        .sum()
}

/// "Yeni çıkanlar" rafı: sanatçı sayfalarından gelen yayınlar ve bölgenin yeni çıkanları
/// tek listede, kimliğe göre tekil, gizlenen sanatçılar hariç. Sıra:
/// 1. kullanıcının kendi sanatçıları (geçmiş ve hesap; zevk profili eksi tohumlar),
/// 2. benzer sanatçılar ve ilk açılışta seçilen tür/sanatçı tohumları,
/// 3. diğer yeni çıkanlar.
///
/// İlk iki katman yıla göre (yeniden eskiye), üçüncüsü sağlayıcı sırasıyla. Ayar kapalıyken
/// üçüncü katman yalnız raf [`NEW_RELEASES_MIN`] öğeye ulaşana kadar dolgu olarak eklenir;
/// ayar açıksa ya da zevk profili hiç yoksa raf sınırına kadar hepsi gelir.
pub fn rank_new_releases(
    raw: &HomeRaw,
    hidden: &ArtistSet,
    show_generic: bool,
) -> Vec<AlbumSummary> {
    let mut seeds = ArtistSet::default();
    for s in &raw.seeds {
        seeds.insert(Some(&s.id), &s.name);
    }
    let mut own = ArtistSet::default();
    for a in &raw.taste {
        if !seeds.contains(a.id.as_deref(), &a.name) {
            own.insert(a.id.as_deref(), &a.name);
        }
    }
    let mut near = seeds;
    for a in raw.feed.related.iter().chain(&raw.feed.related_all) {
        near.insert(Some(&a.id), &a.name);
    }
    let any = |set: &ArtistSet, a: &AlbumSummary| {
        a.artists
            .iter()
            .any(|x| set.contains(x.id.as_deref(), &x.name))
    };
    let mut seen = HashSet::new();
    let exempt = exempt_artists(raw);
    let mut cands: Vec<(u8, usize, AlbumSummary)> = Vec::new();
    for (i, a) in raw
        .feed
        .new_releases
        .iter()
        .chain(&raw.new_albums)
        .enumerate()
    {
        if a.id.trim().is_empty() || !seen.insert(a.id.clone()) || any(hidden, a) {
            continue;
        }
        let tier = if any(&own, a) {
            0
        } else if any(&near, a) {
            1
        } else {
            2
        };
        // Kendi sanatçıları (geçmiş ve hesap) kişisel; diğerleri öneri süzgecinden geçer.
        if tier > 0 && !recommendable(&MediaItem::Album(a.clone()), &exempt) {
            continue;
        }
        cands.push((tier, i, a.clone()));
    }
    cands.sort_by_key(|(tier, i, a)| {
        let year = if *tier < 2 { a.year.unwrap_or(0) } else { 0 };
        // Dolguda resmî sanatçı sayfasına bağlı yayınlar genel yükleyicilerden önce.
        let generic_uploader =
            *tier == 2 && !super::home_filter::has_official_artist(&MediaItem::Album(a.clone()));
        (*tier, generic_uploader, std::cmp::Reverse(year), *i)
    });
    let personal = cands.iter().filter(|(t, ..)| *t < 2).count();
    let no_taste = own.is_empty() && near.is_empty();
    let keep = if show_generic || no_taste {
        SHELF_LIMIT
    } else {
        personal.max(NEW_RELEASES_MIN)
    };
    cands
        .into_iter()
        .take(keep.min(SHELF_LIMIT))
        .map(|(.., a)| a)
        .collect()
}

fn filtered(items: &[MediaItem], keep: impl Fn(&MediaItem) -> bool) -> Vec<MediaItem> {
    items.iter().filter(|m| keep(m)).cloned().collect()
}

/// Genel rafa yakınlık süzgeci: öğe yalnız sanatçısı `allowed` içindeyse kalır (sanatçısı
/// bilinmeyen listeler düşer). `allowed` boşsa (zevk profili yok) yalnız gizlenenler
/// düşer. Süzgeçten sonra [`MIN_FILTERED_ITEMS`]'ten az öğe kalan raf atılır.
pub fn affinity_filter(
    generic: &[HomeShelf],
    allowed: &ArtistSet,
    hidden: &ArtistSet,
) -> Vec<HomeShelf> {
    generic
        .iter()
        .filter_map(|s| {
            let items = filtered(&s.items, |m| {
                !is_hidden(m, hidden)
                    && (allowed.is_empty()
                        || item_artists(m)
                            .iter()
                            .any(|(id, name)| allowed.contains(*id, name)))
            });
            (items.len() >= MIN_FILTERED_ITEMS).then(|| HomeShelf {
                title: s.title.clone(),
                items,
            })
        })
        .collect()
}

/// Süzgecin izin verdiği sanatçılar: zevk profili ve benzer sanatçılar.
pub fn allowed_artists(raw: &HomeRaw) -> ArtistSet {
    let mut s = ArtistSet::default();
    for a in &raw.taste {
        s.insert(a.id.as_deref(), &a.name);
    }
    for a in raw.feed.related.iter().chain(&raw.feed.related_all) {
        s.insert(Some(&a.id), &a.name);
    }
    s
}

/// Sağlayıcı raflarını sıralar: hesap rafları, kişisel raflar, ülke rafı, sonra genel raflar
/// (`show_generic` kapalıyken yakınlık süzgecinden geçmiş, açıkken ham). İlk kurulumda
/// (bkz. [`popular_first`]) ülke rafı en üsttedir. Ülke rafı yakınlık süzgecine girmez.
/// Gizlenen sanatçıların öğeleri her rafta düşer.
pub fn compose_remote(raw: &HomeRaw, hidden: &ArtistSet, show_generic: bool) -> Vec<HomeShelf> {
    let exempt = exempt_artists(raw);
    let popular: Vec<MediaItem> = clean_popular(&raw.popular, &exempt)
        .into_iter()
        .filter(|t| {
            !t.artists
                .iter()
                .any(|a| hidden.contains(a.id.as_deref(), &a.name))
        })
        .map(MediaItem::Track)
        .collect();
    // Bölge listeleri: önce öneri süzgeci; raf en azın altına düştüyse temiz ülke
    // listesinden tamamlanır.
    let charts: Vec<HomeShelf> = raw
        .charts
        .iter()
        .filter_map(|s| {
            let clean = filtered(&s.items, |m| recommendable(m, &exempt));
            let items = if clean.len() < s.items.len() {
                backfill(clean, &popular)
            } else {
                clean
            };
            (!items.is_empty()).then(|| HomeShelf {
                title: s.title.clone(),
                items,
            })
        })
        .collect();
    let top = popular_first(raw);
    let mut out = Vec::new();
    let mut push = |title: &str, items: Vec<MediaItem>| {
        let items: Vec<MediaItem> = filtered(&items, |m| !is_hidden(m, hidden));
        if !items.is_empty() {
            out.push(HomeShelf {
                title: title.into(),
                items: items.into_iter().take(SHELF_LIMIT).collect(),
            });
        }
    };
    if top {
        push(&raw.popular_title, popular.clone());
    }
    for s in &raw.account {
        push(&s.title, s.items.clone());
    }
    push(
        SHELF_NEW,
        rank_new_releases(raw, hidden, show_generic)
            .into_iter()
            .map(MediaItem::Album)
            .collect(),
    );
    push(
        SHELF_RELATED,
        raw.feed
            .related
            .iter()
            .cloned()
            .map(MediaItem::Artist)
            .collect(),
    );
    push(
        SHELF_MIXES,
        raw.feed
            .mixes
            .iter()
            .cloned()
            .map(MediaItem::Playlist)
            .collect(),
    );
    if !top {
        push(&raw.popular_title, popular);
    }
    if show_generic {
        for s in &charts {
            push(&s.title, s.items.clone());
        }
    } else {
        out.extend(affinity_filter(&charts, &allowed_artists(raw), hidden));
    }
    if !raw.account.is_empty() {
        drop_repeats(&mut out);
    }
    out
}

/// Hesap rafları yerel raflarla aynı öğeleri getirebilir: her öğe yalnız ilk rafında kalır.
fn drop_repeats(shelves: &mut Vec<HomeShelf>) {
    let mut seen = HashSet::new();
    for s in shelves.iter_mut() {
        s.items.retain(|m| {
            seen.insert(match m {
                MediaItem::Track(t) => ("track", t.id.clone()),
                MediaItem::Album(a) => ("album", a.id.clone()),
                MediaItem::Artist(a) => ("artist", a.id.clone()),
                MediaItem::Playlist(p) => ("playlist", p.id.clone()),
            })
        });
    }
    shelves.retain(|s| !s.items.is_empty());
}

/// "Son çalınanlar"dan gizlenen sanatçıların şarkıları çıkar.
pub fn visible_recent(recent: &[Track], hidden: &ArtistSet) -> Vec<Track> {
    recent
        .iter()
        .filter(|t| {
            !t.artists
                .iter()
                .any(|a| hidden.contains(a.id.as_deref(), &a.name))
        })
        .cloned()
        .collect()
}

/// İlk açılış seçicisi gösterilsin mi: geçmiş, hesap, tohum yok ve seçici geçilmemiş.
pub fn needs_onboarding(
    has_history: bool,
    has_account: bool,
    seeds: &[SeedArtist],
    onboarding_done: bool,
) -> bool {
    !has_history && !has_account && seeds.is_empty() && !onboarding_done
}

/// Dokunulmamış ilk açılış seçicisine dönüşte seçici kapanıp öneriler yüklenmeli mi?
/// Dinleme geçmişi oluştuysa ya da seçici açıldıktan sonra hesap bağlandıysa evet. Seçici
/// açılırken de hesap bağlı görünüyorduysa (süresi dolmuş oturum) her dönüşte boşuna
/// yeniden denenmez.
pub fn leave_picker(has_history: bool, account_now: bool, account_at_open: bool) -> bool {
    has_history || (account_now && !account_at_open)
}

/// Seçilen ve türlerden bulunan sanatçıları birleştirir (tekil, en çok
/// [`MAX_SEED_ARTISTS`]). Elle seçilenler önce gelir.
pub fn merge_seeds(picked: &[SeedArtist], from_genres: &[Vec<ArtistSummary>]) -> Vec<SeedArtist> {
    let mut out: Vec<SeedArtist> = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |id: &str, name: &str, out: &mut Vec<SeedArtist>| {
        if !id.trim().is_empty() && seen.insert(id.to_string()) && out.len() < MAX_SEED_ARTISTS {
            out.push(SeedArtist {
                id: id.into(),
                name: name.into(),
            });
        }
    };
    for p in picked {
        add(&p.id, &p.name, &mut out);
    }
    for g in from_genres {
        for a in g.iter().take(ARTISTS_PER_GENRE) {
            add(&a.id, &a.name, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use flowy_plugin_api::{ErrorKind, ProviderError};

    use super::*;

    fn ar(id: &str, name: &str) -> ArtistRef {
        ArtistRef {
            id: Some(id.into()),
            name: name.into(),
        }
    }

    fn track(id: &str, artist: (&str, &str)) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("şarkı {id}"),
            artists: vec![ar(artist.0, artist.1)],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn album(id: &str, artist: Option<(&str, &str)>, year: Option<u16>) -> AlbumSummary {
        AlbumSummary {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("albüm {id}"),
            artists: artist.map(|(i, n)| vec![ar(i, n)]).unwrap_or_default(),
            year,
            thumbnails: vec![],
            kind: None,
        }
    }

    fn summary(id: &str, name: &str) -> ArtistSummary {
        ArtistSummary {
            provider: "ytmusic".into(),
            id: id.into(),
            name: name.into(),
            thumbnails: vec![],
        }
    }

    fn playlist(id: &str) -> PlaylistSummary {
        PlaylistSummary {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("liste {id}"),
            owner: None,
            thumbnails: vec![],
            track_count: None,
        }
    }

    fn page(id: &str, name: &str) -> Artist {
        Artist {
            subscriber_count: None,
            summary: summary(id, name),
            top_tracks: vec![],
            albums: vec![],
            singles: vec![],
            related: vec![],
            radio_seed: None,
            playlists: vec![],
        }
    }

    fn top(id: Option<&str>, name: &str) -> TopArtist {
        TopArtist {
            id: id.map(str::to_string),
            name: name.into(),
            score: 1.0,
        }
    }

    fn seed(id: &str, name: &str) -> SeedArtist {
        SeedArtist {
            id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn ulke_raflari_cevrilebilir_basliga_doner() {
        assert_eq!(shelf_source("Almanya'da popüler"), SHELF_POPULAR);
        assert_eq!(shelf_source("ABD'de en çok dinlenenler"), SHELF_TOP);
        assert_eq!(shelf_source("Ülkende yükselenler"), SHELF_TRENDING);
        for title in ["Popüler listeler", SHELF_NEW, "Benim popüler"] {
            assert_eq!(shelf_source(title), title);
        }
    }

    #[test]
    fn taste_sources_when_alone() {
        let none = ArtistSet::default();
        let account = vec![HomeShelf {
            title: "Beğendiğin şarkılar".into(),
            items: vec![
                MediaItem::Track(track("1", ("UC_B", "Ben Fero"))),
                MediaItem::Track(track("2", ("UC_C", "Ceza"))),
                MediaItem::Track(track("3", ("UC_C", "Ceza"))),
            ],
        }];
        let seeds = vec![seed("UC_S", "Sezen Aksu")];

        let (t, src) = taste_artists(&[top(Some("UC_A"), "Athena")], &[], &[], &[], &none);
        assert_eq!(src, TasteSource::History);
        assert_eq!(t[0].name, "Athena");

        let (t, src) = taste_artists(&[], &account, &[], &[], &none);
        assert_eq!(src, TasteSource::Account);
        assert_eq!(
            t.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            ["Ceza", "Ben Fero"]
        );

        // Geçmiş boşken tohumlar kullanılır.
        let (t, src) = taste_artists(&[], &[], &[], &seeds, &none);
        assert_eq!(src, TasteSource::Seeds);
        assert_eq!(t[0].id.as_deref(), Some("UC_S"));

        assert_eq!(
            taste_artists(&[], &[], &[], &[], &none).1,
            TasteSource::None
        );
    }

    fn weighted(i: usize, score: f64) -> TopArtist {
        TopArtist {
            id: Some(format!("h{i}")),
            name: format!("Geçmiş {i}"),
            score,
        }
    }

    fn genre_seeds() -> Vec<SeedArtist> {
        (0..12)
            .map(|i| seed(&format!("s{i}"), &format!("Tohum {i}")))
            .collect()
    }

    #[test]
    fn one_listen_does_not_wipe_out_genre_seeds() {
        let none = ArtistSet::default();
        // Tür seçiminden 12 tohum, sonra tek şarkı dinlendi.
        let (t, src) = taste_artists(&[weighted(0, 2.0)], &[], &[], &genre_seeds(), &none);
        assert_eq!(src, TasteSource::Mixed);
        let ids = fetch_ids(&t);
        assert_eq!(ids[0], "h0");
        // Sayfası alınacak 8 sanatçının 7'si tohum.
        assert_eq!(ids.iter().filter(|i| i.starts_with('s')).count(), 7);
        assert!(t.len() >= 12);
    }

    #[test]
    fn growing_history_gradually_takes_over() {
        let none = ArtistSet::default();
        let seeds = genre_seeds();
        let history =
            |n: usize, each: f64| -> Vec<TopArtist> { (0..n).map(|i| weighted(i, each)).collect() };
        let seeds_fetched = |top: &[TopArtist]| {
            fetch_ids(&taste_artists(top, &[], &[], &seeds, &none).0)
                .iter()
                .filter(|i| i.starts_with('s'))
                .count()
        };
        // ~10 dinleme: tohumlar hâlâ çoğunlukta.
        let few = seeds_fetched(&history(5, 2.0));
        // ~20 dinleme: yarı yarıya.
        let some = seeds_fetched(&history(10, 2.0));
        // 40+ puan: yalnız geçmiş.
        let many = seeds_fetched(&history(10, 5.0));
        assert!(few > some, "{few} {some}");
        assert!(some > many, "{some} {many}");
        assert_eq!(many, 0);
        // Geçmiş her zaman en az iki yer alır.
        let (t, _) = taste_artists(&history(3, 0.1), &[], &[], &seeds, &none);
        assert_eq!(
            fetch_ids(&t).iter().filter(|i| i.starts_with('h')).count(),
            2
        );
    }

    #[test]
    fn account_likes_and_seeds_blend_with_small_history() {
        let none = ArtistSet::default();
        let account = vec![HomeShelf {
            title: "Beğendiğin şarkılar".into(),
            items: (0..6)
                .map(|i| {
                    MediaItem::Track(track(
                        &i.to_string(),
                        (&format!("a{i}"), &format!("Hesap {i}")),
                    ))
                })
                .collect(),
        }];
        let (t, src) = taste_artists(&[weighted(0, 1.0)], &account, &[], &genre_seeds(), &none);
        assert_eq!(src, TasteSource::Mixed);
        let ids = fetch_ids(&t);
        assert!(ids.iter().any(|i| i.starts_with('a')));
        assert!(ids.iter().any(|i| i.starts_with('s')));
        // Aynı sanatçı geçmişte ve tohumda: bir kez.
        let (t, _) = taste_artists(
            &[top(Some("s0"), "Tohum 0")],
            &[],
            &[],
            &[seed("s0", "Tohum 0")],
            &none,
        );
        assert_eq!(t.len(), 1);
    }

    fn imported(names: &[(Option<&str>, &str)]) -> Vec<TopArtist> {
        names.iter().map(|(id, name)| top(*id, name)).collect()
    }

    #[test]
    fn imported_library_shapes_the_home_page_until_history_takes_over() {
        let none = ArtistSet::default();
        let library = imported(&[(Some("k0"), "Kitaplık 0"), (Some("k1"), "Kitaplık 1")]);
        // Geçmiş yokken profil kitaplıktan gelir.
        let (t, src) = taste_artists(&[], &[], &library, &[], &none);
        assert_eq!(src, TasteSource::Account);
        assert_eq!(fetch_ids(&t), ["k0", "k1"]);
        // Az geçmiş: ikisi birlikte.
        let (t, src) = taste_artists(&[weighted(0, 2.0)], &[], &library, &[], &none);
        assert_eq!(src, TasteSource::Mixed);
        assert_eq!(fetch_ids(&t), ["h0", "k0", "k1"]);
        // Gizlenen sanatçı kitaplıktan da gelmez.
        let mut hidden = ArtistSet::default();
        hidden.insert(None, "kitaplık 0");
        let (t, _) = taste_artists(&[], &[], &library, &[], &hidden);
        assert_eq!(fetch_ids(&t), ["k1"]);
    }

    #[test]
    fn full_history_gives_the_same_profile_with_and_without_a_library() {
        let none = ArtistSet::default();
        let library = imported(&[(Some("k0"), "Kitaplık 0"), (None, "Kitaplık 1")]);
        let account = vec![HomeShelf {
            title: "Beğendiğin şarkılar".into(),
            items: vec![MediaItem::Track(track("1", ("a0", "Hesap 0")))],
        }];
        // Az sanatçılı ama dolu geçmiş: listenin kuyruğunda da kitaplık görünmez.
        let history = [
            weighted(0, HISTORY_FULL_WEIGHT / 2.0),
            weighted(1, HISTORY_FULL_WEIGHT / 2.0),
        ];
        let seeds = genre_seeds();
        assert_eq!(
            taste_artists(&history, &account, &library, &seeds, &none),
            taste_artists(&history, &account, &[], &seeds, &none)
        );
        assert!(library_lookups(&library, &none, HISTORY_FULL_WEIGHT).is_empty());
    }

    #[test]
    fn hidden_topic_artist_stays_out_of_library_taste_and_lookups() {
        let hidden = ArtistSet::from_hidden(&[HiddenArtist {
            key: "name:ceza topic".into(),
            id: None,
            name: "Ceza - Topic".into(),
            hidden_at: 1,
        }]);
        let library = imported(&[(None, "Ceza"), (None, "Başka")]);
        assert_eq!(library_lookups(&library, &hidden, 0.0), ["Başka"]);
        let (taste, _) = taste_artists(&[], &[], &library, &[], &hidden);
        assert_eq!(taste.len(), 1);
        assert_eq!(taste[0].name, "Başka");
        assert!(!hidden.contains(None, "Ceza - Topic Canlı"));

        let mut reverse = ArtistSet::default();
        reverse.insert(None, "Ceza");
        assert!(reverse.contains(None, "Ceza - Topic"));
    }

    #[test]
    fn name_only_library_artists_are_resolved_by_exact_name() {
        let mut hidden = ArtistSet::default();
        hidden.insert(None, "Gizli");
        let mut library = imported(&[
            (None, "Gizli"),
            (None, "Ceza"),
            (Some("k1"), "Kimlikli"),
            (None, "Şebnem Ferah"),
        ]);
        assert_eq!(
            library_lookups(&library, &hidden, 0.0),
            ["Ceza", "Şebnem Ferah"]
        );
        let many: Vec<TopArtist> = (0..20).map(|i| top(None, &format!("Ad {i}"))).collect();
        assert_eq!(library_lookups(&many, &hidden, 0.0).len(), LIBRARY_LOOKUPS);

        resolve_library_id(
            &mut library,
            "Ceza",
            &[summary("UC_X", "Ceza Tribute"), summary("UC_C", "CEZA")],
        );
        assert_eq!(library[1].id.as_deref(), Some("UC_C"));
        resolve_library_id(&mut library, "Şebnem Ferah", &[summary("UC_Y", "Şebnem")]);
        assert!(library[3].id.is_none());
    }

    #[test]
    fn account_shelves_do_not_repeat_items_and_respect_hidden_artists() {
        let song = |id: &str, artist| MediaItem::Track(track(id, artist));
        let shelf = |title: &str, items| HomeShelf {
            title: title.into(),
            items,
        };
        let raw = HomeRaw {
            account: vec![
                shelf("Beğendiğin şarkılar", vec![song("1", ("A", "Ana"))]),
                shelf(
                    "Yeniden dinle",
                    vec![
                        song("1", ("A", "Ana")),
                        song("2", ("A", "Ana")),
                        song("3", ("H", "Gizli")),
                    ],
                ),
                shelf("Hızlı seçimler", vec![song("2", ("A", "Ana"))]),
            ],
            ..HomeRaw::default()
        };
        let mut hidden = ArtistSet::default();
        hidden.insert(Some("H"), "Gizli");
        let out = compose_remote(&raw, &hidden, false);
        assert_eq!(out.len(), 2, "tümü tekrar olan raf düşer");
        assert_eq!(out[1].items, [song("2", ("A", "Ana"))]);
    }

    #[test]
    fn an_imported_library_moves_the_country_shelf_down() {
        assert!(popular_first(&HomeRaw::default()));
        assert!(!popular_first(&HomeRaw {
            has_library: true,
            ..HomeRaw::default()
        }));
    }

    #[test]
    fn hidden_changed_during_load_keeps_live_list() {
        let row = |k: &str| HiddenArtist {
            key: k.into(),
            id: None,
            name: k.into(),
            hidden_at: 1,
        };
        let fetched = vec![row("name:eski")];
        let live = vec![row("name:yeni"), row("name:eski")];
        // Yükleme sürerken "İlgilenmiyorum": canlı liste kalır.
        assert_eq!(hidden_after_load(fetched.clone(), &live, 4, 5), live);
        // Değişiklik yoksa depodan okunan liste.
        assert_eq!(hidden_after_load(fetched.clone(), &live, 5, 5), fetched);

        // Canlı listeyle süzülen raflarda yükleme sırasında gizlenen sanatçı görünmez.
        let raw = HomeRaw {
            feed: PersonalFeed {
                new_releases: vec![album("x", Some(("A", "Ana")), None)],
                ..PersonalFeed::default()
            },
            ..HomeRaw::default()
        };
        let mut live_set = ArtistSet::default();
        live_set.insert(Some("A"), "Ana");
        assert!(compose_remote(&raw, &live_set, false).is_empty());
    }

    #[test]
    fn expired_session_still_gets_onboarding() {
        let empty = HomeRaw::default();
        assert!(onboard_after_fetch(true, &empty));
        assert!(!onboard_after_fetch(false, &empty));
        let with_account = HomeRaw {
            account: vec![HomeShelf {
                title: "x".into(),
                items: vec![MediaItem::Track(track("1", ("A", "Ana")))],
            }],
            ..HomeRaw::default()
        };
        assert!(!onboard_after_fetch(true, &with_account));
    }

    #[test]
    fn taste_drops_hidden_and_caps() {
        let mut hidden = ArtistSet::default();
        hidden.insert(Some("UC_H"), "Gizli");
        let many: Vec<TopArtist> = (0..30)
            .map(|i| top(Some(&format!("id{i}")), &format!("s{i}")))
            .chain([top(Some("UC_H"), "Gizli")])
            .collect();
        let (t, _) = taste_artists(&many, &[], &[], &[], &hidden);
        assert_eq!(t.len(), TOP_ARTIST_LIMIT);
        assert!(t.iter().all(|a| a.name != "Gizli"));
        // Gizlenen tek sanatçıysa yalnız tohumlar kalır.
        let (t, src) = taste_artists(
            &[top(Some("UC_H"), "Gizli")],
            &[],
            &[],
            &[seed("x", "X")],
            &hidden,
        );
        assert_eq!((t.len(), src), (1, TasteSource::Seeds));
    }

    #[test]
    fn personal_feed_builds_three_shelves() {
        let taste = vec![
            TasteArtist {
                id: Some("A".into()),
                name: "Ana".into(),
            },
            TasteArtist {
                id: Some("B".into()),
                name: "Bora".into(),
            },
        ];
        let mut a = page("A", "Ana");
        a.albums = vec![
            album("a-old", None, Some(2015)),
            album("a-new", None, Some(2026)),
        ];
        a.singles = vec![album("a-single", Some(("A", "Ana")), Some(2025))];
        a.related = vec![summary("B", "Bora"), summary("R1", "Rel Bir")];
        a.playlists = vec![playlist("P1")];
        let mut b = page("B", "Bora");
        b.albums = vec![album("b-1", None, Some(2024))];
        b.related = vec![summary("R1", "Rel Bir"), summary("R2", "Rel İki")];
        let f = personal_feed(&taste, &[a, b]);
        // En yeni iki yayın (sanatçı başına), yıla göre.
        let ids: Vec<&str> = f.new_releases.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, ["a-new", "a-single", "b-1"]);
        // Boş künyeye sayfanın sanatçısı yazılır.
        assert_eq!(f.new_releases[0].artists[0].name, "Ana");
        // Profildeki sanatçılar benzerlerde yok; tekrar yok.
        let rel: Vec<&str> = f.related.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(rel, ["R1", "R2"]);
        assert_eq!(f.mixes.len(), 1);
        assert_eq!(f.related_all.len(), 2);
    }

    #[test]
    fn mixes_shelf_is_skipped_when_provider_has_none() {
        let raw = HomeRaw {
            feed: PersonalFeed {
                new_releases: vec![album("x", Some(("A", "Ana")), None)],
                ..PersonalFeed::default()
            },
            ..HomeRaw::default()
        };
        let titles: Vec<String> = compose_remote(&raw, &ArtistSet::default(), false)
            .into_iter()
            .map(|s| s.title)
            .collect();
        assert_eq!(titles, [SHELF_NEW]);
    }

    fn charts() -> Vec<HomeShelf> {
        vec![
            HomeShelf {
                title: "Türkiye'de en çok dinlenenler".into(),
                items: vec![
                    MediaItem::Track(track("c1", ("A", "Ana"))),
                    MediaItem::Track(track("c2", ("K", "Kürtçe Sanatçı"))),
                    MediaItem::Track(track("c3", ("R1", "Rel Bir"))),
                    MediaItem::Track(track("c4", ("A", "Ana"))),
                    MediaItem::Track(track("c5", ("Z", "Alakasız"))),
                ],
            },
            HomeShelf {
                title: "Türkiye listeleri".into(),
                items: vec![
                    MediaItem::Track(track("t1", ("A", "Ana"))),
                    MediaItem::Track(track("t2", ("Z", "Alakasız"))),
                    MediaItem::Playlist(playlist("p")),
                ],
            },
        ]
    }

    fn new_albums() -> Vec<AlbumSummary> {
        vec![
            album("g1", Some(("A", "Ana")), Some(2025)),
            album("g2", Some(("K", "Kürtçe Sanatçı")), Some(2026)),
            album("g3", Some(("R1", "Rel Bir")), Some(2026)),
            album("g4", Some(("A", "Ana")), Some(2026)),
            album("g5", Some(("Z", "Alakasız")), Some(2026)),
        ]
    }

    fn raw_with_taste() -> HomeRaw {
        HomeRaw {
            taste: vec![TasteArtist {
                id: Some("A".into()),
                name: "Ana".into(),
            }],
            feed: PersonalFeed {
                related: vec![summary("R1", "Rel Bir")],
                ..PersonalFeed::default()
            },
            charts: charts(),
            new_albums: new_albums(),
            ..HomeRaw::default()
        }
    }

    fn track_ids(s: &HomeShelf) -> Vec<String> {
        s.items
            .iter()
            .map(|m| match m {
                MediaItem::Track(t) => t.id.clone(),
                MediaItem::Album(a) => a.id.clone(),
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn affinity_filter_drops_unrelated_and_small_shelves() {
        let raw = raw_with_taste();
        let out = affinity_filter(&raw.charts, &allowed_artists(&raw), &ArtistSet::default());
        // Liste rafı: yalnız Ana ve benzer sanatçı kalır; ikinci raf 1 öğeyle düşer.
        assert_eq!(out.len(), 1);
        assert_eq!(track_ids(&out[0]), ["c1", "c3", "c4"]);
    }

    #[test]
    fn filter_uses_full_related_set_beyond_shelf_cap() {
        let mut raw = raw_with_taste();
        raw.feed.related.clear();
        raw.feed.related_all = vec![summary("R1", "Rel Bir")];
        let out = affinity_filter(&raw.charts, &allowed_artists(&raw), &ArtistSet::default());
        assert_eq!(out[0].items.len(), 3);
    }

    #[test]
    fn toggle_on_shows_raw_generic_after_personal() {
        let raw = raw_with_taste();
        let off = compose_remote(&raw, &ArtistSet::default(), false);
        let on = compose_remote(&raw, &ArtistSet::default(), true);
        let titles = |v: &[HomeShelf]| v.iter().map(|s| s.title.clone()).collect::<Vec<_>>();
        assert_eq!(
            titles(&off),
            [SHELF_NEW, SHELF_RELATED, "Türkiye'de en çok dinlenenler"]
        );
        assert_eq!(
            titles(&on),
            [
                SHELF_NEW,
                SHELF_RELATED,
                "Türkiye'de en çok dinlenenler",
                "Türkiye listeleri"
            ]
        );
        // Açıkken genel raflar ham: alakasız öğeler de var.
        assert_eq!(on[2].items.len(), 5);
        assert_eq!(on[3].items.len(), 3);
    }

    #[test]
    fn empty_taste_keeps_generic_but_drops_hidden() {
        // "Geç" seçildi: zevk profili yok; yalnız gizlenenler düşer.
        let raw = HomeRaw {
            charts: charts(),
            new_albums: new_albums(),
            ..HomeRaw::default()
        };
        let mut hidden = ArtistSet::default();
        hidden.insert(Some("K"), "Kürtçe Sanatçı");
        let out = compose_remote(&raw, &hidden, false);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].title, SHELF_NEW);
        assert_eq!(out[0].items.len(), 4);
        assert_eq!(out[1].items.len(), 4);
    }

    #[test]
    fn sensitive_and_low_effort_releases_are_not_recommended() {
        // Yeni kullanıcı: geçmiş yok, "Geç" seçildi.
        let raw = HomeRaw {
            new_albums: vec![
                album("chant", Some(("GS", "Grup Seyran")), None),
                album("lab", Some(("AL", "Alya Music Lab")), None),
                album("march", Some(("X", "Ülkü Ocakları")), None),
                album("kurdish", Some(("AY", "Aynur Doğan")), None),
                album("love", Some(("SV", "Şivan Perwer")), None),
            ],
            ..HomeRaw::default()
        };
        let mut chant = raw.new_albums[0].clone();
        chant.title = "Lêxa Amed Spor".into();
        let mut march = raw.new_albums[2].clone();
        march.title = "Ülkücü Marşı".into();
        let mut love = raw.new_albums[4].clone();
        love.title = "Ez Te Hez Dikim".into();
        let raw = HomeRaw {
            new_albums: vec![
                chant,
                raw.new_albums[1].clone(),
                march,
                raw.new_albums[3].clone(),
                love,
            ],
            ..raw
        };
        let ids: Vec<String> = rank_new_releases(&raw, &ArtistSet::default(), false)
            .into_iter()
            .map(|a| a.id)
            .collect();
        // Kürtçe aşk şarkısı ve Kürtçe sanatçı kalır; tribün bestesi, siyasi marş ve
        // "music lab" kanalı düşer. Genel liste ayarı açık olsa da aynı.
        assert_eq!(ids, ["kurdish", "love"]);
        assert_eq!(
            rank_new_releases(&raw, &ArtistSet::default(), true).len(),
            2
        );
    }

    #[test]
    fn history_artists_are_exempt_from_the_filter() {
        let mut chant = album("chant", Some(("GS", "Grup Seyran")), None);
        chant.title = "Lêxa Amed Spor".into();
        let raw = HomeRaw {
            new_albums: vec![chant],
            popular: vec![track("t", ("GS", "Grup Seyran"))],
            popular_title: "Türkiye'de popüler".into(),
            history_artists: vec![TasteArtist {
                id: Some("GS".into()),
                name: "Grup Seyran".into(),
            }],
            ..HomeRaw::default()
        };
        // Kullanıcı bu sanatçıyı dinlemiş: geçmişin götürdüğü yerde görünür.
        assert_eq!(
            rank_new_releases(&raw, &ArtistSet::default(), false).len(),
            1
        );
        let none = HomeRaw {
            history_artists: vec![],
            ..raw
        };
        assert!(rank_new_releases(&none, &ArtistSet::default(), false).is_empty());
    }

    #[test]
    fn search_results_are_never_filtered() {
        let mut chant = track("c", ("GS", "Grup Seyran"));
        chant.title = "Lêxa Amed Spor".into();
        let r = flowy_plugin_api::SearchResults {
            tracks: vec![chant],
            albums: vec![],
            artists: vec![summary("AL", "Alya Music Lab")],
            playlists: vec![],
        };
        let tabs = super::super::search::search_tabs(&r, |_| false);
        assert_eq!(tabs.tracks.len(), 1);
        assert_eq!(tabs.artists.len(), 1);
    }

    #[test]
    fn filtered_chart_shelf_is_backfilled_from_clean_country_chart() {
        let named = |id: &str, title: &str, artist: (&str, &str)| {
            let mut t = track(id, artist);
            t.title = title.into();
            MediaItem::Track(t)
        };
        let raw = HomeRaw {
            charts: vec![HomeShelf {
                title: "Türkiye'de yükselenler".into(),
                items: vec![
                    named("ok", "Kırgınım", ("B", "Blok3")),
                    named("c1", "Lêxa Amed Spor", ("GS", "Grup Seyran")),
                    named("c2", "Galatasaray Marşı", ("GS", "Grup Seyran")),
                ],
            }],
            popular: vec![
                track("p1", ("M", "Mabel Matiz")),
                {
                    let mut t = track("pc", ("FB", "Tribün"));
                    t.title = "Fenerbahçe Taraftar Bestesi".into();
                    t
                },
                track("p2", ("E", "Ezhel")),
            ],
            popular_title: "Türkiye'de popüler".into(),
            ..HomeRaw::default()
        };
        let out = compose_remote(&raw, &ArtistSet::default(), true);
        let shelf = out
            .iter()
            .find(|s| s.title == "Türkiye'de yükselenler")
            .unwrap();
        // İki tribün bestesi düştü; raf temiz ülke listesinden 3'e tamamlandı, süzülmemiş
        // havuzdaki taraftar bestesi gelmedi.
        assert_eq!(track_ids(shelf), ["ok", "p1", "p2"]);
        let popular = out
            .iter()
            .find(|s| s.title == "Türkiye'de popüler")
            .unwrap();
        assert_eq!(track_ids(popular), ["p1", "p2"]);
    }

    fn popular_raw(weight: f64) -> HomeRaw {
        HomeRaw {
            popular: vec![
                track("p1", ("Y", "Yerli")),
                track("p2", ("K", "Kürtçe Sanatçı")),
            ],
            popular_title: "Türkiye'de popüler".into(),
            history_weight: weight,
            ..raw_with_taste()
        }
    }

    #[test]
    fn popular_shelf_tops_first_run_then_moves_down() {
        let titles = |raw: &HomeRaw| -> Vec<String> {
            compose_remote(raw, &ArtistSet::default(), false)
                .into_iter()
                .map(|s| s.title)
                .collect()
        };
        // İlk kurulum / "Geç" / yalnız tohum: en üstte.
        let fresh = titles(&popular_raw(0.0));
        assert_eq!(fresh[0], "Türkiye'de popüler");
        // Geçmiş birikti: kişisel rafların ardında, genel listelerden önce, yine var.
        let returning = titles(&popular_raw(POPULAR_TOP_UNTIL + 1.0));
        assert_eq!(
            returning,
            [
                SHELF_NEW,
                SHELF_RELATED,
                "Türkiye'de popüler",
                "Türkiye'de en çok dinlenenler"
            ]
        );
        // Bağlı hesap rafları varsa geçmiş olmasa da kişisel raflar önce.
        let mut acc = popular_raw(0.0);
        acc.account = vec![HomeShelf {
            title: "Beğendiğin şarkılar".into(),
            items: vec![MediaItem::Track(track("l", ("A", "Ana")))],
        }];
        assert!(!popular_first(&acc));
        assert_eq!(titles(&acc)[0], "Beğendiğin şarkılar");
    }

    #[test]
    fn popular_shelf_skips_affinity_filter_but_drops_hidden() {
        let raw = popular_raw(0.0);
        let mut hidden = ArtistSet::default();
        hidden.insert(Some("K"), "Kürtçe Sanatçı");
        let out = compose_remote(&raw, &hidden, false);
        // "Yerli" zevk profilinde yok ama ülke rafında kalır; gizlenen düşer.
        assert_eq!(track_ids(&out[0]), ["p1"]);
        // Liste alınamadıysa (boş) raf hiç çıkmaz, diğer raflar sürer.
        let none = HomeRaw {
            popular: vec![],
            ..popular_raw(0.0)
        };
        assert!(
            compose_remote(&none, &hidden, false)
                .iter()
                .all(|s| s.title != "Türkiye'de popüler")
        );
    }

    #[test]
    fn history_weight_ignores_hidden_artists() {
        let mut hidden = ArtistSet::default();
        hidden.insert(Some("h0"), "Geçmiş 0");
        let w = history_weight(&[weighted(0, 30.0), weighted(1, 2.0)], &hidden);
        assert_eq!(w, 2.0);
    }

    #[test]
    fn new_releases_rank_own_then_similar_and_seeds_then_others() {
        let mut raw = raw_with_taste();
        raw.seeds = vec![seed("S", "Tohum")];
        raw.taste.push(TasteArtist {
            id: Some("S".into()),
            name: "Tohum".into(),
        });
        // Sanatçı sayfasından (kendi sanatçısı) ve genel listede de aynı albüm: bir kez.
        raw.feed.new_releases = vec![
            album("own-old", Some(("A", "Ana")), Some(2024)),
            album("g4", Some(("A", "Ana")), Some(2026)),
        ];
        raw.new_albums
            .push(album("seed-new", Some(("S", "Tohum")), Some(2026)));
        raw.new_albums
            .extend((0..10).map(|i| album(&format!("o{i}"), Some(("Z", "Alakasız")), Some(2026))));
        let ids: Vec<String> = rank_new_releases(&raw, &ArtistSet::default(), false)
            .into_iter()
            .map(|a| a.id)
            .collect();
        // Kendi sanatçısı (yıla göre), sonra benzer ve tohum (yıla göre), sonra diğerleri
        // sağlayıcı sırasıyla, 8'e tamamlanana kadar.
        assert_eq!(
            ids,
            ["g4", "g1", "own-old", "g3", "seed-new", "g2", "g5", "o0"]
        );
        // Ayar açıkken hepsi (raf sınırına kadar), sıra aynı.
        let all = rank_new_releases(&raw, &ArtistSet::default(), true);
        assert_eq!(all.len(), 17);
        assert_eq!(all[0].id, "g4");
    }

    #[test]
    fn new_releases_exclude_hidden_artists_even_as_padding() {
        let raw = raw_with_taste();
        let mut hidden = ArtistSet::default();
        hidden.insert(Some("K"), "Kürtçe Sanatçı");
        hidden.insert(Some("R1"), "Rel Bir");
        for show in [false, true] {
            let ids: Vec<String> = rank_new_releases(&raw, &hidden, show)
                .into_iter()
                .map(|a| a.id)
                .collect();
            assert_eq!(ids, ["g4", "g1", "g5"], "show_generic={show}");
        }
    }

    #[test]
    fn album_cards_show_kind_and_year() {
        let mut a = album("x", Some(("A", "Ana")), Some(2026));
        a.kind = Some(AlbumKind::Single);
        assert_eq!(
            super::super::album_card(&a).subtitle.as_str(),
            "Single · 2026 · Ana"
        );
        a.kind = Some(AlbumKind::Album);
        a.year = None;
        assert_eq!(
            super::super::album_card(&a).subtitle.as_str(),
            "Albüm · Ana"
        );
        a.kind = None;
        assert_eq!(super::super::album_card(&a).subtitle.as_str(), "Ana");
    }

    #[test]
    fn artist_page_releases_get_kind_from_their_list() {
        let taste = vec![TasteArtist {
            id: Some("A".into()),
            name: "Ana".into(),
        }];
        let mut p = page("A", "Ana");
        p.singles = vec![album("s", None, Some(2026))];
        p.albums = vec![album("l", None, Some(2025))];
        let f = personal_feed(&taste, &[p]);
        let kinds: Vec<_> = f
            .new_releases
            .iter()
            .map(|a| (a.id.as_str(), a.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                ("s", Some(AlbumKind::Single)),
                ("l", Some(AlbumKind::Album))
            ]
        );
    }

    #[test]
    fn hidden_artist_disappears_everywhere_and_undo_restores() {
        let mut raw = raw_with_taste();
        raw.account = vec![HomeShelf {
            title: "Beğendiğin şarkılar".into(),
            items: vec![
                MediaItem::Track(track("l1", ("R1", "Rel Bir"))),
                MediaItem::Track(track("l2", ("A", "Ana"))),
            ],
        }];
        let before = compose_remote(&raw, &ArtistSet::default(), true);
        let mut hidden = ArtistSet::default();
        // Ada göre de eşleşir (kimliksiz künyeler).
        hidden.insert(Some("R1"), "rel bir");
        let after = compose_remote(&raw, &hidden, true);
        let has_r1 = |v: &[HomeShelf]| {
            v.iter().any(|s| {
                s.items
                    .iter()
                    .any(|m| item_artists(m).iter().any(|(id, _)| *id == Some("R1")))
            })
        };
        assert!(has_r1(&before));
        assert!(!has_r1(&after));
        assert!(!after.iter().any(|s| s.title == SHELF_RELATED));
        // "Geri al": gizleme kalkınca aynı ham veriden önceki raflar döner (ağ yok).
        assert_eq!(compose_remote(&raw, &ArtistSet::default(), true), before);

        let recent = vec![track("r", ("R1", "Rel Bir")), track("s", ("A", "Ana"))];
        assert_eq!(visible_recent(&recent, &hidden).len(), 1);
    }

    #[test]
    fn primary_artist_of_cards() {
        assert_eq!(
            primary_artist(&MediaItem::Track(track("1", ("UC", "Ad")))),
            Some((Some("UC".into()), "Ad".into()))
        );
        assert_eq!(
            primary_artist(&MediaItem::Artist(summary("UC2", "Sanatçı"))),
            Some((Some("UC2".into()), "Sanatçı".into()))
        );
        assert_eq!(primary_artist(&MediaItem::Playlist(playlist("p"))), None);
    }

    #[test]
    fn onboarding_only_without_any_signal() {
        assert!(needs_onboarding(false, false, &[], false));
        assert!(!needs_onboarding(true, false, &[], false));
        assert!(!needs_onboarding(false, true, &[], false));
        assert!(!needs_onboarding(false, false, &[seed("a", "A")], false));
        assert!(!needs_onboarding(false, false, &[], true));
    }

    #[test]
    fn untouched_picker_closes_when_history_or_a_new_account_appears() {
        assert!(!leave_picker(false, false, false));
        assert!(leave_picker(true, false, false));
        assert!(leave_picker(false, true, false));
        // Süresi dolmuş oturumla açılan seçici her dönüşte yeniden denenmez.
        assert!(!leave_picker(false, true, true));
        assert!(leave_picker(true, true, true));
    }

    #[test]
    fn seeds_merge_picked_first_and_dedupe() {
        let picked = vec![seed("A", "Ana")];
        let genres = vec![
            vec![
                summary("A", "Ana"),
                summary("B", "Bora"),
                summary("C", "Cem"),
                summary("D", "Dört"),
            ],
            vec![summary("E", "Ece")],
        ];
        let ids: Vec<String> = merge_seeds(&picked, &genres)
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, ["A", "B", "C", "E"]);
    }

    #[tokio::test]
    async fn fetch_keeps_order_skips_failures_and_limits_concurrency() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let ids: Vec<String> = (0..7).map(|i| format!("id{i}")).collect();
        let (l, p) = (live.clone(), peak.clone());
        let pages = fetch_artist_pages(ids, move |id| {
            let (l, p) = (l.clone(), p.clone());
            async move {
                let now = l.fetch_add(1, Ordering::SeqCst) + 1;
                p.fetch_max(now, Ordering::SeqCst);
                tokio::task::yield_now().await;
                tokio::task::yield_now().await;
                l.fetch_sub(1, Ordering::SeqCst);
                if id == "id3" {
                    return Err(ProviderError::new(ErrorKind::Network, "yok"));
                }
                if id == "id5" {
                    panic!("sağlayıcı paniği");
                }
                Ok(page(&id, &id))
            }
        })
        .await;
        let got: Vec<&str> = pages.iter().map(|a| a.summary.id.as_str()).collect();
        assert_eq!(got, ["id0", "id1", "id2", "id4", "id6"]);
        assert!(peak.load(Ordering::SeqCst) <= FETCH_CONCURRENCY);
        assert!(peak.load(Ordering::SeqCst) > 1);
    }

    #[test]
    fn ui_matches_rust_lists_and_settings_are_searchable() {
        let home = include_str!("../../ui/pages/home.slint");
        for g in GENRES {
            assert!(home.contains(&format!("\"{g}\"")), "{g}");
        }
        let settings = include_str!("../../ui/pages/settings.slint");
        for id in ["home-personalize", "home-generic", "home-hidden"] {
            assert!(settings.contains(&format!("sid: \"{id}\"")), "{id}");
            assert!(crate::prefs::ENTRIES.iter().any(|e| e.id == id), "{id}");
        }
        let ids = |q: &str| -> Vec<&str> { crate::prefs::search(q).iter().map(|e| e.id).collect() };
        assert!(ids("genel listeler").contains(&"home-generic"));
        assert!(ids("ilgilenmiyorum").contains(&"home-hidden"));
        assert!(crate::keys::RESETTABLE.contains(&crate::keys::HOME_SHOW_GENERIC));
        assert!(crate::keys::RESETTABLE.contains(&crate::keys::HOME_PERSONALIZE));
    }

    #[test]
    fn fetch_ids_skip_name_only_artists_and_cap() {
        let mut taste: Vec<TasteArtist> = (0..12)
            .map(|i| TasteArtist {
                id: Some(format!("id{i}")),
                name: format!("s{i}"),
            })
            .collect();
        taste.insert(
            0,
            TasteArtist {
                id: None,
                name: "Adsız".into(),
            },
        );
        let ids = fetch_ids(&taste);
        assert_eq!(ids.len(), FETCH_ARTISTS);
        assert_eq!(ids[0], "id0");
    }
}
