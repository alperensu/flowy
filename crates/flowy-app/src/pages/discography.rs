//! Diskografinin saf mantığı: sıralama, süzme, en son yayın seçimi, pencereleme ve albüm
//! şarkılarının sırayla yüklenmesi. Arayüz ve ağ `controller/artist_ctl.rs` içindedir.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;

use flowy_plugin_api::{AlbumKind, AlbumSummary, Artist, ReleasePage, Track};
use serde::{Deserialize, Serialize};

use super::home_filter::fold;
use super::library::sort_key;

/// Sanatçı rotasının alt görünümü. Kimliğe eklenen ek yalnız gezinme geçmişinde yaşar; sayfa
/// verisi hep yalın sanatçı kimliğiyle yüklenir.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ArtistView {
    #[default]
    Main,
    Discography,
    Liked,
}

const DISCOGRAPHY_SUFFIX: &str = "/discography";
const LIKED_SUFFIX: &str = "/liked";

impl ArtistView {
    pub fn index(self) -> i32 {
        match self {
            ArtistView::Main => 0,
            ArtistView::Discography => 1,
            ArtistView::Liked => 2,
        }
    }

    pub fn route(self, artist: &str) -> String {
        match self {
            ArtistView::Main => artist.to_string(),
            ArtistView::Discography => format!("{artist}{DISCOGRAPHY_SUFFIX}"),
            ArtistView::Liked => format!("{artist}{LIKED_SUFFIX}"),
        }
    }

    /// Rota kimliğini sanatçı kimliği ve görünüme ayırır.
    pub fn parse(route: &str) -> (&str, ArtistView) {
        if let Some(id) = route.strip_suffix(DISCOGRAPHY_SUFFIX) {
            (id, ArtistView::Discography)
        } else if let Some(id) = route.strip_suffix(LIKED_SUFFIX) {
            (id, ArtistView::Liked)
        } else {
            (route, ArtistView::Main)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReleaseFilter {
    #[default]
    All,
    Albums,
    Singles,
}

impl ReleaseFilter {
    pub fn from_index(i: i32) -> Self {
        match i {
            1 => ReleaseFilter::Albums,
            2 => ReleaseFilter::Singles,
            _ => ReleaseFilter::All,
        }
    }

    /// Türü bilinmeyen yayın yalnız "Tümü" altında görünür.
    fn accepts(self, r: &AlbumSummary) -> bool {
        match self {
            ReleaseFilter::All => true,
            ReleaseFilter::Albums => r.kind == Some(AlbumKind::Album),
            ReleaseFilter::Singles => matches!(r.kind, Some(AlbumKind::Single | AlbumKind::Ep)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReleaseSort {
    #[default]
    Newest,
    Oldest,
    Name,
}

impl ReleaseSort {
    pub fn from_index(i: i32) -> Self {
        match i {
            1 => ReleaseSort::Oldest,
            2 => ReleaseSort::Name,
            _ => ReleaseSort::Newest,
        }
    }
}

/// Bir sanatçının yayınları, kaynağın verdiği sırayla. Dizinler yalnız sona eklenerek büyür.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Discography {
    pub releases: Vec<AlbumSummary>,
    #[serde(default)]
    pub next: Option<String>,
    /// Kaynak tarihe göre sıraladı mı (sanatçı sayfasının raflarında hayır).
    #[serde(default)]
    pub ordered: bool,
    /// Ağdan alındığı an (Unix, sn).
    #[serde(default)]
    pub fetched_at: i64,
    /// Sayfa sınırına gelindi: liste tamam değil, devamı da istenmez.
    #[serde(default)]
    pub capped: bool,
    /// Bu oturumda alınan sayfa sayısı.
    #[serde(skip)]
    pages: usize,
}

/// Bir sanatçı için en çok bu kadar sayfa (100'er yayın) istenir.
pub const MAX_PAGES: usize = 20;

impl Discography {
    /// Diskografi isteği dönene (ya da başarısız olana) kadar sanatçı sayfasının kendi rafları.
    pub fn from_shelves(albums: &[AlbumSummary], singles: &[AlbumSummary]) -> Self {
        let mut d = Discography::default();
        d.push(albums.iter().chain(singles).cloned());
        d
    }

    fn push(&mut self, items: impl IntoIterator<Item = AlbumSummary>) -> usize {
        let mut seen: HashSet<String> = self.releases.iter().map(|r| r.id.clone()).collect();
        let before = self.releases.len();
        for r in items {
            if seen.insert(r.id.clone()) {
                self.releases.push(r);
            }
        }
        self.releases.len() - before
    }

    /// Sayfayı sona ekler; eklenen yeni yayın sayısını döndürür. Hiç yeni yayın getirmeyen
    /// sayfa zinciri bitirir (aynı sayfayı sonsuza dek istemeyelim).
    pub fn append(&mut self, page: ReleasePage) -> usize {
        self.ordered = page.ordered && (self.releases.is_empty() || self.ordered);
        let added = self.push(page.releases);
        self.next = page.next.filter(|_| added > 0);
        self.pages += 1;
        if self.pages >= MAX_PAGES && self.next.take().is_some() {
            self.capped = true;
        }
        added
    }

    pub fn complete(&self) -> bool {
        self.ordered && self.next.is_none() && !self.capped
    }

    /// (tümü, albümler, single ve EP'ler)
    pub fn counts(&self) -> (usize, usize, usize) {
        let n = |f: ReleaseFilter| self.releases.iter().filter(|r| f.accepts(r)).count();
        (
            self.releases.len(),
            n(ReleaseFilter::Albums),
            n(ReleaseFilter::Singles),
        )
    }
}

/// Gösterilecek yayınların dizinleri. Kaynak yalnız yıl verir: aynı yıldakiler kaynağın kendi
/// (yeniden eskiye) sırasında kalır, yılı bilinmeyenler her yönde sondadır.
pub fn arrange(
    releases: &[AlbumSummary],
    filter: ReleaseFilter,
    sort: ReleaseSort,
    query: &str,
) -> Vec<usize> {
    let query = fold(query);
    let mut out: Vec<usize> = (0..releases.len())
        .filter(|&i| {
            let r = &releases[i];
            filter.accepts(r) && (query.is_empty() || fold(&r.title).contains(&query))
        })
        .collect();
    let year = |i: usize| releases[i].year;
    match sort {
        ReleaseSort::Newest => {
            out.sort_by_key(|&i| (year(i).is_none(), std::cmp::Reverse(year(i)), i));
        }
        ReleaseSort::Oldest => {
            out.sort_by_key(|&i| (year(i).is_none(), year(i), std::cmp::Reverse(i)));
        }
        ReleaseSort::Name => out.sort_by_cached_key(|&i| (sort_key(&releases[i].title), i)),
    }
    out
}

/// Öne çıkarılacak yayın. `certain` değilse "En son çıkan" denmez.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Newest {
    pub index: usize,
    pub certain: bool,
}

/// En yeni yayını seçer. Kaynak önce ana bloğu, sonra (canlı, remiks, derleme gibi) ek blokları
/// verir; her blok kendi içinde yeniden eskiyedir ve yılın yükseldiği yerde yeni blok başlar.
/// En büyük yılı taşıyan tek bir blok varsa ilk yayını en yenidir. Birden çok blok aynı yılı
/// taşıyorsa ya da henüz gelmemiş sayfa varsa hangisinin yeni olduğu yıldan anlaşılamaz. En
/// büyük yılı tek bir yayın taşıyorsa nerede durduğu önemli değildir.
pub fn newest(d: &Discography) -> Option<Newest> {
    if !d.ordered {
        return None;
    }
    let max = d.releases.iter().filter_map(|r| r.year).max()?;
    let years: Vec<Option<u16>> = d.releases.iter().map(|r| r.year).collect();
    let mut runs = 0;
    let mut first = None;
    let mut open_end = false;
    let mut prev = None;
    for (i, &y) in years.iter().enumerate() {
        if y == Some(max) {
            if prev != Some(max) {
                runs += 1;
                first.get_or_insert(i);
            }
            open_end = i + 1 == years.len() && prev == y;
        }
        prev = y;
    }
    // Yılsız yayın daha yeni olabilir; liste aynı yıldan birkaç yayınla biterse blok sınırı
    // görünmez.
    let unknown = years.iter().any(Option::is_none);
    Some(Newest {
        index: first?,
        certain: runs == 1 && !open_end && !unknown && d.complete(),
    })
}

/// Liste görünümünün ölçüleri (arayüzden gelir; piksel).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockMetrics {
    /// Yayın başlığı (kapak, ad, düğmeler).
    pub head: f32,
    pub row: f32,
    /// Bloğun altındaki boşluk.
    pub gap: f32,
}

/// Şarkıları henüz gelmemiş yayın için ayrılan satır sayısı.
pub fn placeholder_rows(kind: Option<AlbumKind>) -> usize {
    match kind {
        Some(AlbumKind::Single) => 1,
        Some(AlbumKind::Ep) => 4,
        _ => 8,
    }
}

/// Blokların üst kenarları; son öğe toplam yüksekliktir.
pub fn block_tops(rows: impl IntoIterator<Item = usize>, m: BlockMetrics) -> Vec<f32> {
    let mut tops = vec![0.0];
    let mut y = 0.0;
    for n in rows {
        y += m.head + n as f32 * m.row + m.gap;
        tops.push(y);
    }
    tops
}

/// `[y - over, y + h + over]` aralığına değen bloklar.
pub fn window(tops: &[f32], y: f32, h: f32, over: f32) -> Range<usize> {
    let n = tops.len().saturating_sub(1);
    if n == 0 {
        return 0..0;
    }
    let (from, to) = (y - over, y + h + over);
    let start = tops[1..].partition_point(|&bottom| bottom <= from).min(n);
    let end = tops[..n].partition_point(|&top| top < to).max(start);
    start..end
}

/// Izgarada aynı aralığa değen kartlar.
pub fn grid_window(n: usize, cols: usize, cell: f32, y: f32, h: f32, over: f32) -> Range<usize> {
    if n == 0 || cols == 0 || cell <= 0.0 {
        return 0..0;
    }
    let first = (((y - over) / cell).floor().max(0.0) as usize)
        .saturating_mul(cols)
        .min(n);
    let last = (((y + h + over) / cell).ceil().max(0.0) as usize)
        .saturating_mul(cols)
        .min(n);
    first..last.max(first)
}

/// Izgarada her kartın üst kenarı; son öğe toplam yüksekliktir.
pub fn grid_tops(n: usize, cols: usize, cell: f32) -> Vec<f32> {
    let cols = cols.max(1);
    (0..n)
        .map(|i| (i / cols) as f32 * cell)
        .chain([n.div_ceil(cols) as f32 * cell])
        .collect()
}

/// Sıra ya da yükseklikler değişince (yeni sayfa, gelen şarkılar) görünen yayının yerinde
/// kalması için yeni kaydırma konumu. Yayın yeni sırada yoksa liste baştan gösterilir.
pub fn anchor_y<T: PartialEq>(
    old: &[T],
    old_tops: &[f32],
    new: &[T],
    new_tops: &[f32],
    y: f32,
) -> f32 {
    let fits = old_tops.len() == old.len() + 1 && new_tops.len() == new.len() + 1;
    if y <= 0.0 || old.is_empty() || !fits {
        return y.max(0.0);
    }
    let i = old_tops[1..]
        .partition_point(|&bottom| bottom <= y)
        .min(old.len() - 1);
    match new.iter().position(|x| *x == old[i]) {
        Some(n) => (y + new_tops[n] - old_tops[i]).max(0.0),
        None => 0.0,
    }
}

/// Aynı anda en çok bu kadar yayının şarkıları istenir.
pub const TRACK_REQUESTS: usize = 2;

/// Görünen yayınların şarkılarını sırayla ister: aynı yayın iki kez istenmez, görünümden çıkan
/// ve daha başlamamış istek düşer, sayfa kapanınca (`cancel`) eski yanıtlar sayılmaz.
#[derive(Debug, Default)]
pub struct TrackQueue {
    generation: u64,
    waiting: VecDeque<String>,
    running: HashSet<String>,
    failed: HashSet<String>,
    /// Kullanıcının düğmesine bastığı yayın: ekrandan çıksa da sıranın başında kalır.
    wanted: Option<String>,
}

impl TrackQueue {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn failed(&self, id: &str) -> bool {
        self.failed.contains(id)
    }

    /// Görünen ve şarkısı olmayan yayınlar (ekran sırasıyla) bekleyenlerin yerine geçer.
    pub fn show(&mut self, missing: impl IntoIterator<Item = String>) {
        let wanted = self.wanted.clone();
        self.waiting = wanted
            .iter()
            .cloned()
            .chain(missing.into_iter().filter(|id| Some(id) != wanted.as_ref()))
            .filter(|id| !self.running.contains(id) && !self.failed.contains(id))
            .collect();
    }

    /// Sınırın izin verdiği yeni istekler.
    pub fn start(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while self.running.len() < TRACK_REQUESTS {
            let Some(id) = self.waiting.pop_front() else {
                break;
            };
            if self.running.insert(id.clone()) {
                out.push(id);
            }
        }
        out
    }

    /// İstek bitti. Eski neslin yanıtıysa `false` (sıra değişmez).
    pub fn finish(&mut self, generation: u64, id: &str, ok: bool) -> bool {
        if generation != self.generation {
            return false;
        }
        self.running.remove(id);
        self.wanted.take_if(|w| w == id);
        if !ok {
            self.failed.insert(id.to_string());
        }
        true
    }

    /// "Yeniden dene": yayın yeniden sıranın başına girer.
    pub fn retry(&mut self, id: &str) {
        if self.failed.remove(id) {
            self.waiting.push_front(id.to_string());
        }
    }

    /// Kaydet / İndir: şarkılar beklemeden, sıradaki ilk istek olarak gelsin.
    pub fn want(&mut self, id: &str) {
        self.failed.remove(id);
        self.wanted = Some(id.to_string());
        self.waiting.retain(|w| w != id);
        if !self.running.contains(id) {
            self.waiting.push_front(id.to_string());
        }
    }

    pub fn cancel(&mut self) {
        self.generation += 1;
        self.wanted = None;
        self.waiting.clear();
        self.running.clear();
        self.failed.clear();
    }
}

/// Yayın listesinin düz şarkı dizisi: satır dizinleri değişmesin diye yalnız sona eklenir.
#[derive(Debug, Default)]
pub struct TrackBook {
    spans: HashMap<String, Range<usize>>,
}

impl TrackBook {
    pub fn insert(&mut self, id: &str, flat: &mut Vec<Track>, tracks: Vec<Track>) {
        if self.spans.contains_key(id) {
            return;
        }
        let start = flat.len();
        flat.extend(tracks);
        self.spans.insert(id.to_string(), start..flat.len());
    }

    pub fn span(&self, id: &str) -> Option<Range<usize>> {
        self.spans.get(id).cloned()
    }

    /// Düz dizideki satırın yayını ve yayın içindeki sırası.
    pub fn locate(&self, index: usize) -> Option<(&str, Range<usize>)> {
        self.spans
            .iter()
            .find(|(_, s)| s.contains(&index))
            .map(|(id, s)| (id.as_str(), s.clone()))
    }

    pub fn clear(&mut self) {
        self.spans.clear();
    }
}

/// Kaydedilmiş sanatçı sayfası (çevrimdışı ve hızlı açılış için).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedArtist {
    pub fetched_at: i64,
    pub artist: Artist,
}

/// Kayıtların saklanma süresi. Ekranda hep yenisi istenir; süre yalnız çevrimdışı kullanım içindir.
pub const SAVED_TTL_SECS: i64 = 60 * 24 * 3600;
/// Kayda en çok bu kadar yayın yazılır.
const SAVED_RELEASES: usize = 600;

pub fn artist_key(id: &str) -> String {
    format!("artist.page.v1:{id}")
}

pub fn releases_key(id: &str) -> String {
    format!("artist.releases.v1:{id}")
}

impl Discography {
    /// Kayda yazılacak hali. Kırpılan liste tamam sayılmaz ama devam anahtarı da taşımaz.
    pub fn to_saved(&self) -> Discography {
        let mut d = self.clone();
        d.next = None;
        if self.next.is_some() || d.releases.len() > SAVED_RELEASES {
            d.releases.truncate(SAVED_RELEASES);
            d.ordered = false;
        }
        d
    }
}

/// Beğenilenler içinde bu sanatçının şarkıları: kimlik eşleşir, kimliği olmayan kayıtta
/// (yerel dosya gibi) ad tam eşleşir.
pub fn liked_by(liked: Vec<Track>, id: &str, name: &str) -> Vec<Track> {
    let name = fold(name);
    liked
        .into_iter()
        .filter(|t| {
            t.artists
                .iter()
                .any(|a| match a.id.as_deref().filter(|x| !x.trim().is_empty()) {
                    Some(x) => x == id,
                    None => !name.is_empty() && fold(&a.name) == name,
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(id: &str, year: Option<u16>, kind: AlbumKind) -> AlbumSummary {
        AlbumSummary {
            provider: "ytmusic".into(),
            id: id.into(),
            title: id.into(),
            artists: vec![],
            year,
            thumbnails: vec![],
            kind: Some(kind),
        }
    }

    fn disc(years: &[u16]) -> Discography {
        Discography {
            releases: years
                .iter()
                .enumerate()
                .map(|(i, y)| rel(&format!("r{i}"), Some(*y), AlbumKind::Single))
                .collect(),
            ordered: true,
            ..Default::default()
        }
    }

    #[test]
    fn routes_split_into_artist_and_view() {
        for v in [ArtistView::Main, ArtistView::Discography, ArtistView::Liked] {
            assert_eq!(ArtistView::parse(&v.route("UC1")), ("UC1", v));
        }
    }

    #[test]
    fn order_uses_the_year_and_then_the_source_order() {
        // Ana blok 2026, 2026, 2024; ek blok 2025'ten yeniden başlar; sonda yılsız.
        let mut d = disc(&[2026, 2026, 2024, 2025, 2014]);
        d.releases.push(rel("yok", None, AlbumKind::Album));
        let at = |s| arrange(&d.releases, ReleaseFilter::All, s, "");
        assert_eq!(at(ReleaseSort::Newest), [0, 1, 3, 2, 4, 5]);
        assert_eq!(at(ReleaseSort::Oldest), [4, 2, 3, 1, 0, 5]);
    }

    #[test]
    fn filter_and_search_combine() {
        let r = vec![
            rel("İyi Günler", Some(2020), AlbumKind::Album),
            rel("Çığlık", Some(2021), AlbumKind::Single),
            rel("Iğdır", Some(2019), AlbumKind::Ep),
        ];
        let f = |f, q: &str| arrange(&r, f, ReleaseSort::Newest, q);
        assert_eq!(f(ReleaseFilter::Albums, ""), [0]);
        assert_eq!(f(ReleaseFilter::Singles, ""), [1, 2]);
        assert_eq!(f(ReleaseFilter::All, "iyi gun"), [0]);
        assert_eq!(f(ReleaseFilter::All, "CIGLIK"), [1]);
        assert!(f(ReleaseFilter::Albums, "çığlık").is_empty());
        assert_eq!(
            arrange(&r, ReleaseFilter::All, ReleaseSort::Name, ""),
            [1, 2, 0]
        );
    }

    #[test]
    fn unknown_kind_is_listed_only_under_all() {
        let mut r = rel("a", Some(2020), AlbumKind::Album);
        r.kind = None;
        let one = [r];
        for (f, n) in [
            (ReleaseFilter::All, 1),
            (ReleaseFilter::Albums, 0),
            (ReleaseFilter::Singles, 0),
        ] {
            assert_eq!(arrange(&one, f, ReleaseSort::Newest, "").len(), n);
        }
    }

    #[test]
    fn newest_is_certain_only_when_the_year_settles_it() {
        let at = |index, certain| Some(Newest { index, certain });
        // Wegh gibi: tek blokta 2026.
        assert_eq!(newest(&disc(&[2026, 2026, 2025, 2020])), at(0, true));
        // Adamlar gibi: ek blok daha eski yıldan başlar.
        assert_eq!(newest(&disc(&[2026, 2014, 2025, 2025])), at(0, true));
        // Ek blok daha yeni yıldan başlar: en yeni oradadır.
        assert_eq!(newest(&disc(&[2020, 2017, 2024, 2019])), at(2, true));
        // İki blok da aynı yılda: hangisi yeni bilinemez.
        assert_eq!(newest(&disc(&[2026, 2011, 2026, 2020])), at(0, false));
        // Hepsi aynı yıl: blok sınırı görünmez.
        assert_eq!(newest(&disc(&[2026, 2026])), at(0, false));
        assert_eq!(newest(&disc(&[2026])), at(0, true));
        // En büyük yılı tek yayın taşıyor: sonda da olsa en yeni odur.
        assert_eq!(newest(&disc(&[2024, 2020, 2026])), at(2, true));
        assert_eq!(newest(&disc(&[2020, 2026, 2026])), at(1, false));
        // Gelmemiş sayfa var.
        let mut more = disc(&[2026, 2020]);
        more.next = Some("x".into());
        assert_eq!(newest(&more), at(0, false));
        // Sıralanmamış kaynak ya da hiç yıl yok: seçilmez.
        let mut shelf = disc(&[2026, 2020]);
        shelf.ordered = false;
        assert_eq!(newest(&shelf), None);
        let mut none = disc(&[2026]);
        none.releases[0].year = None;
        assert_eq!(newest(&none), None);
        // Yılı bilinmeyen yayın kesinliği kaldırır.
        let mut gap = disc(&[2026, 2020]);
        gap.releases[1].year = None;
        assert_eq!(newest(&gap), at(0, false));
    }

    #[test]
    fn pages_append_without_repeats_and_an_empty_page_ends_the_chain() {
        let page = |ids: &[&str], next: Option<&str>| ReleasePage {
            releases: ids
                .iter()
                .map(|i| rel(i, Some(2020), AlbumKind::Album))
                .collect(),
            next: next.map(Into::into),
            ordered: true,
        };
        let mut d = Discography::default();
        assert_eq!(d.append(page(&["a", "b"], Some("2"))), 2);
        assert!(!d.complete());
        assert_eq!(d.append(page(&["b", "c"], Some("3"))), 1);
        assert_eq!(d.append(page(&["c"], Some("4"))), 0);
        assert!(d.complete());
        assert_eq!(d.releases.len(), 3);
    }

    #[test]
    fn saved_lists_are_complete_only_when_nothing_was_left_out() {
        let full = disc(&[2026, 2020]);
        assert!(full.to_saved().complete());
        let mut partial = full.clone();
        partial.next = Some("jeton".into());
        let saved = partial.to_saved();
        assert_eq!(saved.next, None, "devam anahtarı kayda yazılmaz");
        assert!(!saved.complete());
    }

    #[test]
    fn a_list_cut_at_the_page_limit_is_never_complete() {
        let page = |i: usize, next: bool| ReleasePage {
            releases: vec![rel(
                &format!("s{i}"),
                Some(2040 - i as u16),
                AlbumKind::Album,
            )],
            next: next.then(|| "devam".into()),
            ordered: true,
        };
        let mut cut = Discography::default();
        for i in 0..MAX_PAGES {
            cut.append(page(i, true));
        }
        assert!(cut.capped && cut.next.is_none() && !cut.complete());
        assert!(!newest(&cut).unwrap().certain);
        let json = serde_json::to_string(&cut.to_saved()).unwrap();
        let saved: Discography = serde_json::from_str(&json).unwrap();
        assert!(saved.capped && !saved.complete(), "kayıt da bunu bilir");
        // Sınırda biten liste ise tamdır.
        let mut whole = Discography::default();
        for i in 0..MAX_PAGES {
            whole.append(page(i, i + 1 < MAX_PAGES));
        }
        assert!(!whole.capped && whole.complete());
    }

    #[test]
    fn old_saved_json_without_new_fields_still_opens() {
        let d: Discography = serde_json::from_str(
            r#"{"releases":[{"provider":"ytmusic","id":"a","title":"A","artists":[],"year":2020,"thumbnails":[]}]}"#,
        )
        .unwrap();
        assert_eq!(d.releases[0].kind, None);
        assert!(!d.ordered && d.next.is_none());
        let a: SavedArtist = serde_json::from_str(
            r#"{"fetched_at":1,"artist":{"summary":{"provider":"ytmusic","id":"UC1","name":"A","thumbnails":[]},"top_tracks":[],"albums":[],"singles":[],"related":[],"radio_seed":null}}"#,
        )
        .unwrap();
        assert!(a.artist.playlists.is_empty());
    }

    #[test]
    fn window_covers_the_view_and_stays_small() {
        let m = BlockMetrics {
            head: 100.0,
            row: 50.0,
            gap: 20.0,
        };
        let tops = block_tops(vec![1usize; 300], m);
        assert_eq!(tops[300], 300.0 * 170.0);
        assert_eq!(window(&tops, 0.0, 800.0, 0.0), 0..5);
        let mid = window(&tops, 17_000.0, 800.0, 400.0);
        assert!(mid.contains(&100) && mid.len() < 12, "{mid:?}");
        assert_eq!(window(&tops, 1e9, 800.0, 0.0), 300..300);
        assert_eq!(window(&[0.0], 0.0, 800.0, 0.0), 0..0);
        assert_eq!(grid_window(10, 3, 0.001, f32::MAX, 800.0, 0.0), 10..10);
        assert_eq!(window(&[], 0.0, 800.0, 0.0), 0..0, "daha dizilmedi");
        assert_eq!(grid_window(300, 5, 200.0, 0.0, 800.0, 0.0), 0..20);
        assert_eq!(grid_window(7, 5, 200.0, 0.0, 800.0, 400.0), 0..7);
        assert_eq!(grid_window(0, 5, 200.0, 0.0, 800.0, 0.0), 0..0);
    }

    #[test]
    fn loading_songs_above_the_view_does_not_move_it() {
        let m = BlockMetrics {
            head: 100.0,
            row: 50.0,
            gap: 0.0,
        };
        let old = block_tops([8, 8, 8], m);
        let new = block_tops([2, 8, 8], m);
        // İkinci yayının 30 px içindeydik; aynı yerde kalınır.
        let ids = ["a", "b", "c"];
        let at = |y| anchor_y(&ids, &old, &ids, &new, y);
        assert_eq!(at(530.0), 230.0);
        // Görünen yayının kendisi değişince ve en üstteyken yer değişmez.
        assert_eq!(at(40.0), 40.0);
        assert_eq!(at(0.0), 0.0);
        // Üste yeni yayın girince de aynı yayın görünür; süzülüp çıkarsa liste baştan.
        let more = ["yeni", "a", "b", "c"];
        let tops = block_tops([8, 8, 8, 8], m);
        assert_eq!(anchor_y(&ids, &old, &more, &tops, 530.0), 1030.0);
        assert_eq!(anchor_y(&ids, &old, &["c"], &old[..2], 530.0), 0.0);
        // Boyu tutmayan ölçüyle hesap yapılmaz.
        assert_eq!(anchor_y(&ids, &old, &ids, &[0.0], 530.0), 530.0);
        assert_eq!(grid_tops(5, 2, 10.0), [0.0, 0.0, 10.0, 10.0, 20.0, 30.0]);
    }

    #[test]
    fn track_queue_is_bounded_ordered_and_cancellable() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut q = TrackQueue::default();
        q.show(ids(&["a", "b", "c", "d"]));
        assert_eq!(q.start(), ["a", "b"]);
        assert!(q.start().is_empty(), "sınır dolu");
        // Kaydırıldı: c ve d artık görünmüyor, a ve b sürüyor.
        q.show(ids(&["b", "x"]));
        let g = q.generation();
        assert!(q.finish(g, "a", true));
        assert_eq!(q.start(), ["x"]);
        // Hata yeniden denenene kadar tekrar istenmez.
        assert!(q.finish(g, "b", false));
        q.show(ids(&["b"]));
        assert!(q.start().is_empty() && q.failed("b"));
        q.retry("b");
        assert_eq!(q.start(), ["b"]);
        // Sayfa kapandı: süren isteğin yanıtı sayılmaz.
        q.cancel();
        assert!(!q.finish(g, "x", true));
        q.show(ids(&["x"]));
        assert_eq!(q.start(), ["x"]);
    }

    #[test]
    fn a_pressed_release_goes_first_and_survives_scrolling() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut q = TrackQueue::default();
        q.show(ids(&["a", "b", "c", "d"]));
        q.start();
        q.want("d");
        q.show(ids(&["x", "y"]));
        let g = q.generation();
        assert!(q.finish(g, "a", true));
        assert_eq!(q.start(), ["d"]);
        assert!(q.finish(g, "d", true));
        q.show(ids(&["y"]));
        assert_eq!(q.start(), ["y"], "biten iş yeniden istenmez");
    }

    fn track(id: &str, artist: Option<&str>, name: &str) -> Track {
        serde_json::from_value(serde_json::json!({
            "provider": "ytmusic", "id": id, "title": id,
            "artists": [{"id": artist, "name": name}],
            "album": null, "duration_ms": 1000, "thumbnails": [], "explicit": false
        }))
        .unwrap()
    }

    #[test]
    fn row_indices_stay_valid_as_releases_load() {
        let mut flat = Vec::new();
        let mut book = TrackBook::default();
        book.insert(
            "b",
            &mut flat,
            vec![track("1", None, "x"), track("2", None, "x")],
        );
        book.insert("a", &mut flat, vec![track("3", None, "x")]);
        book.insert("b", &mut flat, vec![track("4", None, "x")]);
        assert_eq!(flat.len(), 3);
        assert_eq!(book.locate(1), Some(("b", 0..2)));
        assert_eq!(book.locate(2), Some(("a", 2..3)));
        assert_eq!(book.locate(3), None);
    }

    #[test]
    fn liked_songs_match_the_artist_exactly() {
        let liked = vec![
            track("1", Some("UC1"), "Duman"),
            track("2", Some("UC2"), "Duman"),
            track("3", None, "DUMAN"),
            track("4", None, "Dumanlı"),
            track("5", Some(""), "Duman"),
        ];
        let got: Vec<String> = liked_by(liked, "UC1", "Duman")
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(got, ["1", "3", "5"]);
    }
}
