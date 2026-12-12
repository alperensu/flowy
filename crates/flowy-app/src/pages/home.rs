//! Ana sayfa rafları ve kişisel ana sayfa: zevk profili, kişisel raflar, yakınlık süzgeci
//! ve gizlenen sanatçılar. Ağ ve arayüz içermeyen saf mantık burada; istekleri
//! `controller.rs` yapar.

use std::collections::HashSet;
use std::future::Future;

use flowy_plugin_api::{
    AlbumSummary, Artist, ArtistRef, ArtistSummary, HomeShelf, MediaItem, PlaylistSummary,
    ProviderResult, Track,
};
use flowy_store::{HiddenArtist, TopArtist, normalize_name};
use serde::{Deserialize, Serialize};

use super::{media_card, track_card};
use crate::CardItem;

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

pub const SHELF_RECENT: &str = "Son çalınanlar";
pub const SHELF_NEW: &str = "Sevdiğin sanatçılardan yeni";
pub const SHELF_RELATED: &str = "Benzer sanatçılar";
pub const SHELF_MIXES: &str = "Sana özel karışımlar";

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
pub fn home_shelves(recent: &[Track], remote: &[HomeShelf]) -> Vec<ShelfVm> {
    let mut out = Vec::new();
    if !recent.is_empty() {
        out.push(ShelfVm {
            title: SHELF_RECENT.into(),
            items: recent.iter().take(SHELF_LIMIT).map(track_card).collect(),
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
    Account,
    Seeds,
    None,
}

/// Zevk profili: önce yerel dinleme geçmişi; yoksa bağlı hesabın beğenileri; o da yoksa
/// ilk açılışta seçilen tohum sanatçılar. Gizlenen sanatçılar çıkarılır; en çok
/// [`TOP_ARTIST_LIMIT`] sanatçı.
pub fn taste_artists(
    top: &[TopArtist],
    account: &[HomeShelf],
    seeds: &[SeedArtist],
    hidden: &ArtistSet,
) -> (Vec<TasteArtist>, TasteSource) {
    let keep = |v: Vec<TasteArtist>| -> Vec<TasteArtist> {
        let mut seen = ArtistSet::default();
        v.into_iter()
            .filter(|a| !hidden.contains(a.id.as_deref(), &a.name))
            .filter(|a| {
                let fresh = !seen.contains(a.id.as_deref(), &a.name);
                seen.insert(a.id.as_deref(), &a.name);
                fresh
            })
            .take(TOP_ARTIST_LIMIT)
            .collect()
    };
    let from_top = keep(
        top.iter()
            .map(|t| TasteArtist {
                id: t.id.clone(),
                name: t.name.clone(),
            })
            .collect(),
    );
    if !from_top.is_empty() {
        return (from_top, TasteSource::History);
    }
    let from_account = keep(account_artists(account));
    if !from_account.is_empty() {
        return (from_account, TasteSource::Account);
    }
    let from_seeds = keep(
        seeds
            .iter()
            .map(|s| TasteArtist {
                id: Some(s.id.clone()).filter(|i| !i.is_empty()),
                name: s.name.clone(),
            })
            .collect(),
    );
    if !from_seeds.is_empty() {
        return (from_seeds, TasteSource::Seeds);
    }
    (Vec::new(), TasteSource::None)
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
        let n = normalize_name(name);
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
        let n = normalize_name(name);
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
                .chain(p.albums.iter())
                .cloned()
                .map(|mut a| {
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
    /// Bölgenin genel rafları (yeni albümler, listeler).
    pub generic: Vec<HomeShelf>,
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

/// Sağlayıcı raflarını sıralar: hesap rafları, kişisel raflar, sonra genel raflar
/// (`show_generic` kapalıyken yakınlık süzgecinden geçmiş, açıkken ham). Gizlenen
/// sanatçıların öğeleri her rafta düşer.
pub fn compose_remote(raw: &HomeRaw, hidden: &ArtistSet, show_generic: bool) -> Vec<HomeShelf> {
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
    for s in &raw.account {
        push(&s.title, s.items.clone());
    }
    push(
        SHELF_NEW,
        raw.feed
            .new_releases
            .iter()
            .cloned()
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
    if show_generic {
        for s in &raw.generic {
            push(&s.title, s.items.clone());
        }
    } else {
        out.extend(affinity_filter(&raw.generic, &allowed_artists(raw), hidden));
    }
    out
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
    fn taste_prefers_history_then_account_then_seeds() {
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

        let (t, src) = taste_artists(&[top(Some("UC_A"), "Athena")], &account, &seeds, &none);
        assert_eq!(src, TasteSource::History);
        assert_eq!(t[0].name, "Athena");

        let (t, src) = taste_artists(&[], &account, &seeds, &none);
        assert_eq!(src, TasteSource::Account);
        assert_eq!(
            t.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            ["Ceza", "Ben Fero"]
        );

        // Geçmiş boşken tohumlar kullanılır.
        let (t, src) = taste_artists(&[], &[], &seeds, &none);
        assert_eq!(src, TasteSource::Seeds);
        assert_eq!(t[0].id.as_deref(), Some("UC_S"));

        assert_eq!(taste_artists(&[], &[], &[], &none).1, TasteSource::None);
    }

    #[test]
    fn taste_drops_hidden_and_caps() {
        let mut hidden = ArtistSet::default();
        hidden.insert(Some("UC_H"), "Gizli");
        let many: Vec<TopArtist> = (0..30)
            .map(|i| top(Some(&format!("id{i}")), &format!("s{i}")))
            .chain([top(Some("UC_H"), "Gizli")])
            .collect();
        let (t, _) = taste_artists(&many, &[], &[], &hidden);
        assert_eq!(t.len(), TOP_ARTIST_LIMIT);
        assert!(t.iter().all(|a| a.name != "Gizli"));
        // Gizlenen tek sanatçıysa tohumlara düşülür.
        let (t, src) = taste_artists(
            &[top(Some("UC_H"), "Gizli")],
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

    fn generic() -> Vec<HomeShelf> {
        vec![
            HomeShelf {
                title: "Yeni çıkan albümler".into(),
                items: vec![
                    MediaItem::Album(album("g1", Some(("A", "Ana")), None)),
                    MediaItem::Album(album("g2", Some(("K", "Kürtçe Sanatçı")), None)),
                    MediaItem::Album(album("g3", Some(("R1", "Rel Bir")), None)),
                    MediaItem::Album(album("g4", Some(("A", "Ana")), None)),
                    MediaItem::Album(album("g5", Some(("Z", "Alakasız")), None)),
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
            generic: generic(),
            ..HomeRaw::default()
        }
    }

    #[test]
    fn affinity_filter_drops_unrelated_and_small_shelves() {
        let raw = raw_with_taste();
        let out = affinity_filter(&raw.generic, &allowed_artists(&raw), &ArtistSet::default());
        // Albüm rafı: yalnız Ana ve benzer sanatçı kalır; liste rafı 1 öğeyle düşer.
        assert_eq!(out.len(), 1);
        let ids: Vec<String> = out[0]
            .items
            .iter()
            .map(|m| match m {
                MediaItem::Album(a) => a.id.clone(),
                _ => String::new(),
            })
            .collect();
        assert_eq!(ids, ["g1", "g3", "g4"]);
    }

    #[test]
    fn filter_uses_full_related_set_beyond_shelf_cap() {
        let mut raw = raw_with_taste();
        raw.feed.related.clear();
        raw.feed.related_all = vec![summary("R1", "Rel Bir")];
        let out = affinity_filter(&raw.generic, &allowed_artists(&raw), &ArtistSet::default());
        assert_eq!(out[0].items.len(), 3);
    }

    #[test]
    fn toggle_on_shows_raw_generic_after_personal() {
        let raw = raw_with_taste();
        let off = compose_remote(&raw, &ArtistSet::default(), false);
        let on = compose_remote(&raw, &ArtistSet::default(), true);
        let titles = |v: &[HomeShelf]| v.iter().map(|s| s.title.clone()).collect::<Vec<_>>();
        assert_eq!(titles(&off), [SHELF_RELATED, "Yeni çıkan albümler"]);
        assert_eq!(
            titles(&on),
            [SHELF_RELATED, "Yeni çıkan albümler", "Türkiye listeleri"]
        );
        // Açıkken genel raflar ham: alakasız öğeler de var.
        assert_eq!(on[1].items.len(), 5);
        assert_eq!(on[2].items.len(), 3);
    }

    #[test]
    fn empty_taste_keeps_generic_but_drops_hidden() {
        // "Geç" seçildi: zevk profili yok; yalnız gizlenenler düşer.
        let raw = HomeRaw {
            generic: generic(),
            ..HomeRaw::default()
        };
        let mut hidden = ArtistSet::default();
        hidden.insert(Some("K"), "Kürtçe Sanatçı");
        let out = compose_remote(&raw, &hidden, false);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].items.len(), 4);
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
        for id in ["home-generic", "home-hidden"] {
            assert!(settings.contains(&format!("sid: \"{id}\"")), "{id}");
            assert!(crate::prefs::ENTRIES.iter().any(|e| e.id == id), "{id}");
        }
        let ids = |q: &str| -> Vec<&str> { crate::prefs::search(q).iter().map(|e| e.id).collect() };
        assert!(ids("genel listeler").contains(&"home-generic"));
        assert!(ids("ilgilenmiyorum").contains(&"home-hidden"));
        assert!(crate::keys::RESETTABLE.contains(&crate::keys::HOME_SHOW_GENERIC));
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
