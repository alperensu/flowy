//! Çalma listesi aktarma: Spotify / YouTube bağlantısı → eşleştirme → gözden geçirme →
//! yerel liste. Hesap gerekmez (arka uç: `flowy-import`).
//!
//! Saf kısım (`Flow`, `Review`, metin eşlemeleri) test edilir; `ImportCtl` UI iş
//! parçacığında yaşar, ağ işleri Meta çalışma zamanında koşar ve sonuçlar
//! `invoke_from_event_loop` ile geri döner. Her iş bir sıra numarası (`seq`) taşır: iptal ya da yeni
//! bağlantıdan sonra gelen eski sonuç yok sayılır.

use std::cell::RefCell;
use std::time::Duration;

use flowy_import::{
    FailKind, ImportError, ImportItem, ImportProgress, ImportResult, ImportSource, Importer,
    MAX_TRACK_LINKS, MatchOutcome, SHORT_LINK_MESSAGE, SourceKind, TrackLinks, parse_input,
    parse_link, parse_track_links,
};
use flowy_plugin_api::Track;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

use super::controller::{post_pages, with_pages};
use super::{row_art_url, ui_text};
use crate::bridge::format_ms;
use crate::meta::Meta;
use crate::{AppState, AppWindow, ImportCandidate, ImportRow, ImportState};

/// Hesapsız Spotify yolunun en çok verdiği şarkı sayısı (gömülü sayfa sınırı).
pub const SPOTIFY_NO_ACCOUNT_LIMIT: u32 = 100;

/// Kısaltma sınırı uyarısı (yalnız arka uç kırpıldığını bildirince gösterilir).
pub const SPOTIFY_CAP_WARNING: &str = "Hesapsız yolla Spotify bağlantısı en fazla 100 şarkı veriyor. Listenin tamamı için: Spotify’da listeyi aç → Ctrl+A → Ctrl+C → buraya yapıştır.";

/// YouTube Music'e ulaşılamıyor (eşleştirme sırasında ağ hatası).
pub const OFFLINE_YT: &str = "YouTube Music'e şu an ulaşılamıyor; birazdan tekrar dene.";
/// Spotify'a ulaşılamıyor (liste okunurken ağ hatası).
pub const OFFLINE_SPOTIFY: &str = "Spotify'a şu an ulaşılamıyor; birazdan tekrar dene.";

/// Yapıştırılan metin aktarılabilir mi: liste/albüm bağlantısı ya da Spotify şarkı
/// bağlantıları (Spotify'da tümünü seç → kopyala).
pub fn is_import_link(text: &str) -> bool {
    parse_input(text).is_ok()
}

/// Yapıştırılan Spotify şarkı bağlantıları (liste bağlantısı değilse).
pub fn pasted_tracks(text: &str) -> Option<TrackLinks> {
    if text.trim().is_empty() {
        return None;
    }
    if parse_link(text).is_ok() {
        return None;
    }
    parse_track_links(text)
}

/// Alanda uzun bağlantı yığını yerine gösterilen kısa özet.
pub fn pasted_label(t: &TrackLinks) -> String {
    format!("{} Spotify şarkı bağlantısı yapıştırıldı", t.ids.len())
}

/// Yapıştırma özeti: atlanan tekrarlar ve tanınmayan parçalar.
pub fn pasted_meta(t: &TrackLinks) -> String {
    let mut parts = vec![format!("{} şarkı", t.ids.len())];
    if t.duplicates > 0 {
        parts.push(format!("{} tekrar atlandı", t.duplicates));
    }
    if t.ignored > 0 {
        parts.push(format!("{} parça tanınmadı", t.ignored));
    }
    parts.join(" · ")
}

/// Sınır aşıldıysa uyarı: şarkı sayısı sınırı ile metin uzunluğu sınırı ayrı söylenir.
pub fn pasted_warning(t: &TrackLinks) -> Option<String> {
    let mut parts = vec![];
    if t.capped {
        parts.push(format!(
            "Bir seferde en fazla {MAX_TRACK_LINKS} şarkı aktarılabilir; ilk {MAX_TRACK_LINKS} şarkı alındı."
        ));
    }
    if t.text_truncated {
        parts.push("Yapıştırılan metin çok uzun; yalnız ilk kısmı okundu.".to_string());
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Akışta tutulan kısa biçim: yalnız ayrıştırılmış kimlikler (ham pano metni saklanmaz).
pub fn canonical_tracks(t: &TrackLinks) -> String {
    t.ids
        .iter()
        .map(|i| format!("spotify:track:{i}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Bağlantı olmayan uzun metinden saklanan en çok bu kadar karakter (bağlantılar kısadır).
const MAX_KEPT_CHARS: usize = 4096;

/// Aktarma penceresine verilecek girdi: şarkı bağlantıları kısa biçime çevrilir ve
/// ayrıştırma özeti (sınırlar, tekrarlar, tanınmayanlar) yanında taşınır; diğer metin
/// kırpılır. Ham büyük metin kopyalanmaz, özet yeniden ayrıştırmada kaybolmaz.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportInput {
    pub text: String,
    pub pasted: Option<TrackLinks>,
}

impl ImportInput {
    pub fn from_text(text: &str) -> Self {
        match pasted_tracks(text) {
            Some(t) => ImportInput {
                text: canonical_tracks(&t),
                pasted: Some(t),
            },
            None => ImportInput {
                text: text.trim().chars().take(MAX_KEPT_CHARS).collect(),
                pasted: None,
            },
        }
    }
}

/// Seyreltme aralığı: aynı aşamadaki ilerleme bundan sık arayüze yazılmaz.
pub const PROGRESS_EVERY: Duration = Duration::from_millis(60);

/// İlerleme seyreltici. Aynı aşamadaki (okuma ya da eşleştirme) ardışık olaylar
/// birleşir; aşama geçişleri (`Fetching`, `Listed`, okuma → eşleştirme) asla kaybolmaz.
/// Zaman, başlangıçtan geçen süre olarak verilir (test edilebilir).
#[derive(Debug, Default)]
pub struct Throttle {
    pending: Option<ImportProgress>,
    last: Option<Duration>,
}

fn same_stage(a: &ImportProgress, b: &ImportProgress) -> bool {
    matches!(
        (a, b),
        (
            ImportProgress::Reading { .. },
            ImportProgress::Reading { .. }
        ) | (ImportProgress::Track { .. }, ImportProgress::Track { .. })
    )
}

impl Throttle {
    /// Yeni olay; hemen arayüze gidecek olayları sırayla döner.
    pub fn offer(&mut self, p: ImportProgress, now: Duration) -> Vec<ImportProgress> {
        let mut out = vec![];
        let milestone = matches!(
            p,
            ImportProgress::Fetching
                | ImportProgress::Listed { .. }
                | ImportProgress::Waiting { .. }
        );
        // Önceki aşamanın son durumu gösterilir; aynı aşamada yeni olay eskisinin yerini
        // alır.
        if let Some(q) = self.pending.take()
            && (milestone || !same_stage(&q, &p))
        {
            out.push(q);
        }
        let due = self.last.is_none_or(|l| now >= l + PROGRESS_EVERY);
        if milestone {
            // Aşama işareti hemen gider; sayaç seyreltmesini etkilemez.
            out.push(p);
        } else if due || !out.is_empty() {
            out.push(p);
            self.last = Some(now);
        } else {
            self.pending = Some(p);
        }
        out
    }

    /// Bekleyen olay varsa en geç ne zaman yazılmalı.
    pub fn deadline(&self) -> Option<Duration> {
        self.pending
            .as_ref()
            .map(|_| self.last.unwrap_or_default() + PROGRESS_EVERY)
    }

    /// Bekleyen olayı bırakır (süre doldu ya da akış bitti).
    pub fn flush(&mut self, now: Duration) -> Option<ImportProgress> {
        let p = self.pending.take();
        if p.is_some() {
            self.last = Some(now);
        }
        p
    }
}

/// Spotify kısa paylaşım bağlantısı (spotify.link, spoti.fi): aktarılamaz ama pencere
/// açılır ve tam bağlantının nasıl alınacağını söyler.
pub fn is_short_link(text: &str) -> bool {
    matches!(parse_link(text), Err(ImportError::Unsupported(m)) if m == SHORT_LINK_MESSAGE)
}

/// Palet "Bu listeyi aktar" satırını sunar mı.
pub fn offers_import(text: &str) -> bool {
    is_import_link(text) || is_short_link(text)
}

/// Yazarken otomatik inceleme başlasın mı: bağlantı tam olmalı (yarım YouTube kimliğiyle
/// ağa gidilmez). Kısa bağlantı ağa gitmeden yerel açıklamayı gösterir. Enter / düğme her
/// geçerli bağlantıyı inceler.
pub fn ready_to_inspect(text: &str) -> bool {
    match parse_input(text) {
        Ok(flowy_import::ImportLink::YouTubePlaylist(id)) => youtube_list_complete(&id),
        Ok(_) => true,
        Err(ImportError::Unsupported(m)) => m == SHORT_LINK_MESSAGE,
        Err(_) => false,
    }
}

/// Bilinen YouTube liste kimliği biçimlerinin tam uzunlukları.
fn youtube_list_complete(id: &str) -> bool {
    let n = id.len();
    if id.starts_with("RDCLAK5uy_") {
        n == 43
    } else if id.starts_with("OLAK5uy_") {
        n == 41
    } else if id.starts_with("PL") {
        // Güncel 34, eski (16 onaltılık) 18 karakter.
        n == 34 || n == 18
    } else {
        // UU / FL / UULF… kanal listeleri.
        n == 24 || n == 26
    }
}

/// Günlüğe yazılacak hata türü: bağlantı ya da kimlik içermez.
fn error_kind(e: &ImportError) -> &'static str {
    match e {
        ImportError::InvalidUrl(_) => "geçersiz bağlantı",
        ImportError::Unsupported(_) => "desteklenmeyen bağlantı",
        ImportError::NotFound => "bulunamadı",
        ImportError::Network(_) => "ağ",
        ImportError::Parse(_) => "ayrıştırma",
        ImportError::Provider(_) => "sağlayıcı",
        ImportError::Cancelled => "iptal",
    }
}

/// Bağlantı Spotify'a mı ait (hata metni hangi servisi anacak).
fn is_spotify_link(url: &str) -> bool {
    matches!(
        parse_input(url),
        Ok(flowy_import::ImportLink::SpotifyAlbum(_)
            | flowy_import::ImportLink::SpotifyPlaylist(_)
            | flowy_import::ImportLink::SpotifyTracks(_))
    )
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

fn sentence(s: &str) -> String {
    let s = capitalize(s.trim());
    if s.ends_with(['.', '!', '?']) {
        s
    } else {
        format!("{s}.")
    }
}

/// Aşama: liste okunurken mi, eşleştirirken mi (ağ hatasında hangi servis anılacak).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Inspect,
    Match,
}

/// Arka uç hatası → sakin Türkçe metin. Ham hata metni gösterilmez (yalnız uyarı kaydına).
/// İptal için `None`.
pub fn error_text(e: &ImportError, url: &str, stage: Stage) -> Option<String> {
    let spotify = is_spotify_link(url);
    Some(match e {
        ImportError::Cancelled => return None,
        ImportError::InvalidUrl(m) if m == "bağlantı boş" => "Önce bir bağlantı yapıştır.".into(),
        ImportError::InvalidUrl(_) => "Bu bağlantıyı tanıyamadım. Spotify çalma listesi ya da albümü, veya YouTube çalma listesi bağlantısı yapıştır.".into(),
        ImportError::Unsupported(m) if m == SHORT_LINK_MESSAGE => sentence(m),
        // Arka uç metinleri zaten Türkçe ve kullanıcıya yönelik (karışım, gizli liste…).
        ImportError::Unsupported(m) => sentence(m),
        ImportError::NotFound => {
            "Liste bulunamadı ya da herkese açık değil. Bağlantıyı ve listenin gizlilik ayarını kontrol et.".into()
        }
        ImportError::Parse(_) => {
            if spotify {
                "Spotify listesi okunamadı; birazdan tekrar dene.".into()
            } else {
                "Liste okunamadı; birazdan tekrar dene.".into()
            }
        }
        ImportError::Network(_) | ImportError::Provider(_) => {
            if spotify && stage == Stage::Inspect {
                OFFLINE_SPOTIFY.into()
            } else {
                OFFLINE_YT.into()
            }
        }
    })
}

pub fn kind_label(k: SourceKind) -> &'static str {
    match k {
        SourceKind::SpotifyPlaylist => "Spotify çalma listesi",
        SourceKind::SpotifyAlbum => "Spotify albümü",
        SourceKind::YouTubePlaylist => "YouTube çalma listesi",
        SourceKind::SpotifyTracks => "Spotify şarkıları",
    }
}

fn is_spotify(k: SourceKind) -> bool {
    matches!(
        k,
        SourceKind::SpotifyPlaylist | SourceKind::SpotifyAlbum | SourceKind::SpotifyTracks
    )
}

/// İncelemede kırpılma belli mi: Spotify liste sayfası toplamı 100'den büyük bildirdiyse
/// (yapıştırılan şarkı bağlantılarında sınır yok).
pub fn inspect_truncated(s: &ImportSource) -> bool {
    matches!(
        s.kind,
        SourceKind::SpotifyPlaylist | SourceKind::SpotifyAlbum
    ) && s.track_count.is_some_and(|n| n > SPOTIFY_NO_ACCOUNT_LIMIT)
}

/// Kaynak kartının alt satırı: "sahip · 42 şarkı".
pub fn source_meta(s: &ImportSource) -> String {
    let count = match s.track_count {
        Some(n) if inspect_truncated(s) => {
            format!("{n} şarkı · ilk {SPOTIFY_NO_ACCOUNT_LIMIT} şarkı aktarılabilir")
        }
        Some(n) => format!("{n} şarkı"),
        None => "Şarkı sayısı bilinmiyor".into(),
    };
    match s.owner.as_deref().map(str::trim).filter(|o| !o.is_empty()) {
        Some(o) => format!("{o} · {count}"),
        None => count,
    }
}

// --- Gözden geçirme ---

/// Emin olunamayan bir şarkı için kullanıcının kararı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Undecided,
    /// Aday dizini (0 = en iyi tahmin).
    Chosen(usize),
    /// "Hiçbiri": listeye eklenmez.
    Nothing,
}

impl Pick {
    /// Arayüz kodu: -1 karar yok, -2 hiçbiri, ≥0 aday.
    pub fn code(self) -> i32 {
        match self {
            Pick::Undecided => -1,
            Pick::Nothing => -2,
            Pick::Chosen(i) => i as i32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Matched,
    Uncertain,
    Missing,
}

pub fn group_of(o: &MatchOutcome) -> Group {
    match o {
        MatchOutcome::Matched { .. } => Group::Matched,
        MatchOutcome::Uncertain { .. } => Group::Uncertain,
        MatchOutcome::NotFound | MatchOutcome::Failed { .. } => Group::Missing,
    }
}

/// Bir sonucun adayları: en iyi tahmin önce, sonra seçenekler.
pub fn candidates(o: &MatchOutcome) -> Vec<&Track> {
    match o {
        MatchOutcome::Matched { track, .. } => vec![track],
        MatchOutcome::Uncertain {
            best, alternatives, ..
        } => std::iter::once(best).chain(alternatives.iter()).collect(),
        _ => vec![],
    }
}

/// Eşleştirme sonucu ve kullanıcı kararları.
#[derive(Debug, Clone)]
pub struct Review {
    pub title: String,
    pub kind: SourceKind,
    pub items: Vec<ImportItem>,
    pub picks: Vec<Pick>,
    pub truncated: bool,
    pub source_total: Option<u32>,
    pub stopped: Option<String>,
    /// Yapıştırılan şarkılarda `items` ile aynı sırada Spotify kimlikleri (aksi halde boş):
    /// başarısız olanlar bunlarla yeniden denenir.
    pub ids: Vec<String>,
}

impl Review {
    pub fn new(r: ImportResult) -> Review {
        let picks = vec![Pick::Undecided; r.items.len()];
        Review {
            ids: vec![],
            title: r.title,
            kind: r.kind,
            items: r.items,
            picks,
            truncated: r.truncated,
            source_total: r.source_total,
            stopped: r.stopped,
        }
    }

    /// Kaynak sırasındaki dizinler, gruplara ayrılmış.
    pub fn indices(&self, g: Group) -> Vec<usize> {
        (0..self.items.len())
            .filter(|&i| group_of(&self.items[i].outcome) == g)
            .collect()
    }

    pub fn count(&self, g: Group) -> usize {
        self.items
            .iter()
            .filter(|i| group_of(&i.outcome) == g)
            .count()
    }

    pub fn undecided(&self) -> usize {
        self.items
            .iter()
            .zip(&self.picks)
            .filter(|(i, p)| group_of(&i.outcome) == Group::Uncertain && **p == Pick::Undecided)
            .count()
    }

    /// Yalnız emin olunamayan şarkılar için; geçersiz aday yok sayılır.
    pub fn set_pick(&mut self, item: usize, pick: Pick) -> bool {
        let Some(it) = self.items.get(item) else {
            return false;
        };
        if group_of(&it.outcome) != Group::Uncertain {
            return false;
        }
        if let Pick::Chosen(c) = pick
            && c >= candidates(&it.outcome).len()
        {
            return false;
        }
        self.picks[item] = pick;
        true
    }

    /// Karar verilmemiş her belirsiz şarkıda en iyi tahmini seçer (verilen kararlar kalır).
    pub fn accept_all_best(&mut self) -> usize {
        let mut n = 0;
        for (it, p) in self.items.iter().zip(self.picks.iter_mut()) {
            if group_of(&it.outcome) == Group::Uncertain && *p == Pick::Undecided {
                *p = Pick::Chosen(0);
                n += 1;
            }
        }
        n
    }

    /// Listeye girecek şarkılar, kaynak sırasıyla.
    pub fn final_tracks(&self) -> Vec<Track> {
        self.items
            .iter()
            .zip(&self.picks)
            .filter_map(|(it, p)| match (&it.outcome, p) {
                (MatchOutcome::Matched { track, .. }, _) => Some(track.clone()),
                (o @ MatchOutcome::Uncertain { .. }, Pick::Chosen(c)) => {
                    candidates(o).get(*c).map(|t| (*t).clone())
                }
                _ => None,
            })
            .collect()
    }

    pub fn track(&self, item: usize, cand: usize) -> Option<Track> {
        let it = self.items.get(item)?;
        candidates(&it.outcome).get(cand).map(|t| (*t).clone())
    }

    /// Yeniden denenebilecek (Spotify sınırı ya da ağ hatası) şarkıların dizinleri;
    /// yalnız kimliği bilinen (yapıştırılmış) şarkılar.
    pub fn retry_indices(&self) -> Vec<usize> {
        if self.ids.len() != self.items.len() {
            return vec![];
        }
        (0..self.items.len())
            .filter(|&i| {
                matches!(&self.items[i].outcome, MatchOutcome::Failed { kind, .. } if kind.retryable())
            })
            .collect()
    }

    /// Eşleşmeyenler sekmesinin özeti: "Bulunamadı 3 · Spotify sınırı 40 · Ağ hatası 2".
    pub fn missing_summary(&self) -> String {
        let mut counts = [0usize; 3];
        for it in &self.items {
            match &it.outcome {
                MatchOutcome::NotFound => counts[0] += 1,
                MatchOutcome::Failed { kind, .. } => {
                    counts[match kind {
                        FailKind::NotFound => 0,
                        FailKind::SpotifyLimit => 1,
                        FailKind::Network => 2,
                    }] += 1
                }
                _ => {}
            }
        }
        [
            FailKind::NotFound,
            FailKind::SpotifyLimit,
            FailKind::Network,
        ]
        .iter()
        .zip(counts)
        .filter(|(_, n)| *n > 0)
        .map(|(k, n)| format!("{} {n}", k.label()))
        .collect::<Vec<_>>()
        .join(" · ")
    }

    /// Yeniden denemenin sonucunu yerine koyar: `idx[k]` dizinli şarkı `r.items[k]` olur
    /// (eski kararı sıfırlanır). Sayılar uymazsa hiçbir şey değişmez.
    pub fn merge_retry(&mut self, idx: &[usize], r: ImportResult) -> bool {
        if r.items.len() != idx.len() || idx.iter().any(|&i| i >= self.items.len()) {
            return false;
        }
        for (&i, it) in idx.iter().zip(r.items) {
            self.items[i] = it;
            self.picks[i] = Pick::Undecided;
        }
        self.stopped = r.stopped;
        true
    }

    /// Kırpılma uyarısı: yalnız arka uç Spotify listesinin kırpıldığını bildirdiyse.
    pub fn cap_warning(&self) -> bool {
        self.truncated && is_spotify(self.kind)
    }

    /// Üst bilgi satırı: "100 şarkıdan 92'si eklenecek" vb.
    pub fn notes(&self) -> Vec<String> {
        let mut v = vec![];
        if self.cap_warning() {
            v.push(SPOTIFY_CAP_WARNING.to_string());
        } else if self.truncated {
            v.push(match self.source_total {
                Some(t) => format!(
                    "Listenin ilk {} şarkısı alındı (toplam {t}).",
                    self.items.len()
                ),
                None => format!("Listenin ilk {} şarkısı alındı.", self.items.len()),
            });
        }
        if let Some(s) = &self.stopped {
            v.push(sentence(&format!("Eşleştirme erken durdu: {s}")));
        }
        v
    }
}

/// Spotify hız sınırı beklemesi: "Spotify bekletiyor, 30 sn…" (beklenmiyorsa boş).
pub fn wait_text(secs: Option<u64>) -> String {
    match secs {
        Some(n) if n > 0 => {
            format!("Spotify bekletiyor, {n} sn… Sonra kendiliğinden devam edecek.")
        }
        _ => String::new(),
    }
}

/// Bulunamayan satırın açıklaması.
pub fn missing_note(o: &MatchOutcome) -> String {
    match o {
        MatchOutcome::Failed { reason, kind } => format!("{}: {reason}", kind.label()),
        _ => "Bulunamadı: YouTube Music'te bulunamadı".into(),
    }
}

/// Oluşturma düğmesinin altındaki ipucu.
pub fn create_hint(r: &Review) -> String {
    let n = r.final_tracks().len();
    let u = r.undecided();
    match (n, u) {
        (0, 0) => "Eklenecek şarkı yok.".into(),
        (_, 0) => format!("{n} şarkı eklenecek."),
        (_, u) => format!("{n} şarkı eklenecek · karar vermediğin {u} şarkı eklenmeyecek."),
    }
}

// --- Akış ---

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// Bağlantı bekleniyor.
    Empty,
    Inspecting,
    Inspected(ImportSource),
    /// İnceleme/eşleştirme hatası (sakin metin).
    Failed(String),
    Matching {
        done: usize,
        total: usize,
    },
    Review,
    Creating,
}

impl Phase {
    /// Arayüz adımı: 0 bağlantı, 1 eşleştirme, 2 sonuçlar.
    pub fn step(&self) -> i32 {
        match self {
            Phase::Empty | Phase::Inspecting | Phase::Inspected(_) | Phase::Failed(_) => 0,
            Phase::Matching { .. } => 1,
            Phase::Review | Phase::Creating => 2,
        }
    }
}

/// Saf akış durumu (UI'dan bağımsız, test edilir).
#[derive(Debug, Clone)]
pub struct Flow {
    pub url: String,
    pub phase: Phase,
    pub seq: u64,
    /// Son başarılı inceleme (eşleştirme iptal/başarısız olunca kart yeniden gösterilir).
    pub source: Option<ImportSource>,
    pub review: Option<Review>,
    /// Alanda bağlantı yığını yerine gösterilen özet (yapıştırılan şarkılar).
    pub shown: String,
    /// Eşleştirmeden önce Spotify şarkı sayfaları okunuyor.
    pub reading: bool,
    /// Yapıştırılan şarkı bağlantılarının özeti (`url` bunların kısa biçimidir).
    pub pasted: Option<TrackLinks>,
    /// Spotify bekletiyor: kalan saniye (okuma kendiliğinden sürer).
    pub waiting: Option<u64>,
    /// Başarısız şarkılar yeniden deneniyor: `review` içindeki dizinleri.
    pub retrying: Option<Vec<usize>>,
}

impl Default for Flow {
    fn default() -> Self {
        Flow {
            url: String::new(),
            phase: Phase::Empty,
            seq: 0,
            source: None,
            review: None,
            shown: String::new(),
            reading: false,
            pasted: None,
            waiting: None,
            retrying: None,
        }
    }
}

/// `Flow::set_url` sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlChange {
    /// Metin aynı (yapıştırma `edited`i iki kez tetikler) ya da adım değiştirilemez.
    Unchanged,
    /// Yeni metin incelemeye değer bir bağlantı.
    Link,
    /// Yeni metin bağlantı değil.
    NotLink,
}

impl Flow {
    /// Baştan başlar; sıra numarası korunur ki eski işlerin sonuçları yeni oturuma karışmasın.
    pub fn reset(&mut self) {
        *self = Flow {
            seq: self.seq + 1,
            ..Flow::default()
        };
    }

    /// Bağlantı değişti.
    pub fn set_url(&mut self, url: &str) -> UrlChange {
        let url = url.trim();
        if url == self.url
            || (!self.shown.is_empty() && url == self.shown)
            || self.phase.step() != 0
        {
            return UrlChange::Unchanged;
        }
        // Ham pano metni saklanmaz: şarkı bağlantıları kısa biçime çevrilir, diğer metin
        // kırpılır.
        self.apply(ImportInput::from_text(url))
    }

    /// Hazır girdi (paletten): özetiyle birlikte alınır.
    pub fn set_input(&mut self, input: ImportInput) -> UrlChange {
        if self.phase.step() != 0 || (input.text == self.url && input.pasted == self.pasted) {
            return UrlChange::Unchanged;
        }
        self.apply(input)
    }

    fn apply(&mut self, input: ImportInput) -> UrlChange {
        self.pasted = input.pasted;
        self.url = input.text;
        self.shown.clear();
        self.seq += 1;
        self.source = None;
        self.phase = Phase::Empty;
        if self.pasted.is_some() || ready_to_inspect(&self.url) {
            UrlChange::Link
        } else {
            UrlChange::NotLink
        }
    }

    /// İnceleme başlar; kuşak döner. Bağlantı geçersizse hemen `Failed`.
    pub fn begin_inspect(&mut self) -> Option<u64> {
        if self.phase.step() != 0 {
            return None;
        }
        self.seq += 1;
        if let Err(e) = parse_input(&self.url) {
            self.phase =
                Phase::Failed(error_text(&e, &self.url, Stage::Inspect).unwrap_or_default());
            return None;
        }
        self.source = None;
        self.phase = Phase::Inspecting;
        Some(self.seq)
    }

    pub fn inspect_done(&mut self, seq: u64, r: Result<ImportSource, ImportError>) -> bool {
        if seq != self.seq || self.phase != Phase::Inspecting {
            return false;
        }
        match r {
            Ok(s) => {
                self.source = Some(s.clone());
                self.phase = Phase::Inspected(s);
            }
            Err(e) => {
                self.phase = match error_text(&e, &self.url, Stage::Inspect) {
                    Some(m) => Phase::Failed(m),
                    None => Phase::Empty,
                };
            }
        }
        true
    }

    /// Eşleştirme başlar (yalnız incelenmiş bir listede).
    pub fn begin_match(&mut self) -> Option<u64> {
        let Phase::Inspected(s) = &self.phase else {
            return None;
        };
        let total = s.track_count.map(|n| n as usize).unwrap_or(0);
        self.seq += 1;
        self.review = None;
        self.waiting = None;
        self.retrying = None;
        // Yapıştırılan şarkılarda iş Spotify okumasıyla başlar: ilk okumadan önceki
        // hatalar da Spotify'ı anar.
        self.reading = s.kind == SourceKind::SpotifyTracks;
        self.phase = Phase::Matching { done: 0, total };
        Some(self.seq)
    }

    pub fn progress(&mut self, seq: u64, p: &ImportProgress) -> bool {
        if seq != self.seq {
            return false;
        }
        let Phase::Matching { done, total } = &mut self.phase else {
            return false;
        };
        if !matches!(p, ImportProgress::Waiting { .. }) {
            self.waiting = None;
        }
        match p {
            ImportProgress::Fetching => {}
            ImportProgress::Waiting {
                secs,
                done: d,
                total: t,
            } => {
                self.reading = true;
                self.waiting = Some(*secs);
                *total = *t;
                *done = (*d).min(*t);
            }
            ImportProgress::Reading { done: d, total: t } => {
                self.reading = true;
                *total = *t;
                *done = (*d).min(*t);
            }
            ImportProgress::Listed { total: t, .. } => {
                self.reading = false;
                *total = *t;
                *done = 0;
            }
            ImportProgress::Track {
                done: d, total: t, ..
            } => {
                self.reading = false;
                *total = *t;
                *done = (*d).max(*done).min(*t);
            }
        }
        true
    }

    pub fn match_done(&mut self, seq: u64, r: Result<ImportResult, ImportError>) -> bool {
        if seq != self.seq || !matches!(self.phase, Phase::Matching { .. }) {
            return false;
        }
        self.waiting = None;
        if let Some(idx) = self.retrying.take() {
            // Yeniden deneme: sonuçlar gözden geçirmeye döner; hata olursa eski sonuçlar
            // kalır ve nedeni üst bilgide gösterilir.
            let stage = if self.reading {
                Stage::Inspect
            } else {
                Stage::Match
            };
            self.reading = false;
            self.phase = Phase::Review;
            if let Some(rev) = self.review.as_mut() {
                match r {
                    Ok(res) => {
                        if !rev.merge_retry(&idx, res) {
                            rev.stopped = Some("yeniden deneme sonucu uyuşmadı".into());
                        }
                    }
                    Err(ImportError::Cancelled) => {}
                    Err(e) => {
                        rev.stopped = Some(
                            error_text(&e, &self.url, stage)
                                .unwrap_or_else(|| "yeniden deneme durdu".into()),
                        );
                    }
                }
            }
            return true;
        }
        match r {
            Ok(res) => {
                let mut rev = Review::new(res);
                if let Some(p) = &self.pasted
                    && p.ids.len() == rev.items.len()
                {
                    rev.ids = p.ids.clone();
                }
                self.review = Some(rev);
                self.phase = Phase::Review;
            }
            Err(e) => {
                // Şarkı sayfaları okunurken düştüyse Spotify anılır.
                let stage = if self.reading {
                    Stage::Inspect
                } else {
                    Stage::Match
                };
                self.reading = false;
                self.phase = match error_text(&e, &self.url, stage) {
                    Some(m) => Phase::Failed(m),
                    None => self.back_to_source(),
                };
            }
        }
        true
    }

    fn back_to_source(&self) -> Phase {
        match &self.source {
            Some(s) => Phase::Inspected(s.clone()),
            None => Phase::Empty,
        }
    }

    /// Eşleştirmeyi iptal eder: kaynak kartına döner. Dönen `true`: bir iş iptal edildi.
    pub fn cancel(&mut self) -> bool {
        if !matches!(self.phase, Phase::Matching { .. }) {
            return false;
        }
        self.seq += 1;
        self.reading = false;
        self.waiting = None;
        // Yeniden denemeyi iptal etmek sonuçları atmaz.
        self.phase = if self.retrying.take().is_some() {
            Phase::Review
        } else {
            self.back_to_source()
        };
        true
    }

    /// Başarısız şarkıları yeniden dener: sonuçlar saklı kalır, yalnız o şarkılar okunur.
    /// Dönen: kuşak ve denenecek Spotify kimlikleri.
    pub fn begin_retry(&mut self) -> Option<(u64, Vec<String>)> {
        if self.phase != Phase::Review {
            return None;
        }
        let rev = self.review.as_ref()?;
        let idx = rev.retry_indices();
        if idx.is_empty() {
            return None;
        }
        let ids: Vec<String> = idx.iter().map(|&i| rev.ids[i].clone()).collect();
        self.seq += 1;
        self.reading = true;
        self.waiting = None;
        self.phase = Phase::Matching {
            done: 0,
            total: ids.len(),
        };
        self.retrying = Some(idx);
        Some((self.seq, ids))
    }

    /// Sonuçlardan bağlantı adımına döner (sonuçlar atılır).
    pub fn restart(&mut self) {
        self.seq += 1;
        self.review = None;
        self.phase = self.back_to_source();
    }

    /// Eşleştirme hatasından sonra (kaynak geçerli) kaynak kartına döner.
    pub fn retry_source(&mut self) -> bool {
        match (&self.phase, &self.source) {
            (Phase::Failed(_), Some(s)) => {
                self.phase = Phase::Inspected(s.clone());
                true
            }
            _ => false,
        }
    }

    pub fn begin_create(&mut self) -> bool {
        if self.phase != Phase::Review {
            return false;
        }
        self.phase = Phase::Creating;
        true
    }

    pub fn create_failed(&mut self) {
        if self.phase == Phase::Creating {
            self.phase = Phase::Review;
        }
    }

    /// Hata durumunda kaynak kartı gösterilir mi (eşleştirme hatası, kaynak hâlâ geçerli).
    pub fn shown_source(&self) -> Option<&ImportSource> {
        match &self.phase {
            Phase::Inspected(s) => Some(s),
            Phase::Failed(_) => self.source.as_ref(),
            _ => None,
        }
    }
}

// --- Arayüz denetleyicisi ---

/// Sonuç satırı arayüz modeli.
fn candidate_vm(t: &Track) -> ImportCandidate {
    ImportCandidate {
        title: ui_text(&t.title),
        artist: ui_text(&t.artist_line()),
        duration: t.duration_ms.map(format_ms).unwrap_or_default(),
        art: Image::default(),
        art_url: row_art_url(t),
    }
}

fn row_vm(r: &Review, i: usize) -> ImportRow {
    let it = &r.items[i];
    let cands: Vec<ImportCandidate> = candidates(&it.outcome)
        .into_iter()
        .map(candidate_vm)
        .collect();
    let note = if group_of(&it.outcome) == Group::Missing {
        missing_note(&it.outcome)
    } else {
        String::new()
    };
    ImportRow {
        index: i as i32,
        title: ui_text(&it.source.title),
        artist: ui_text(&it.source.artists.join(", ")),
        duration: it.source.duration_ms.map(format_ms).unwrap_or_default(),
        note: ui_text(&note),
        cands: ModelRc::new(VecModel::from(cands)),
        picked: if group_of(&it.outcome) == Group::Matched {
            0
        } else {
            r.picks[i].code()
        },
    }
}

/// Model satırlarındaki küçük resimleri doldurur (iç içe aday modeli yerinde güncellenir).
fn fill_rows(m: &ModelRc<ImportRow>, url: &str, img: &Image) {
    for i in 0..m.row_count() {
        let Some(row) = m.row_data(i) else { continue };
        for c in 0..row.cands.row_count() {
            if let Some(mut cand) = row.cands.row_data(c)
                && cand.art_url == url
                && cand.art.size().width == 0
            {
                cand.art = img.clone();
                row.cands.set_row_data(c, cand);
            }
        }
    }
}

struct ImportCtl {
    ui: slint::Weak<AppWindow>,
    flow: Flow,
    importer: Option<Importer>,
    /// Koşan eşleştirmenin iptal tutamacı (kuşağıyla).
    abort: Option<(u64, tokio::task::AbortHandle)>,
    inspect_timer: slint::Timer,
    /// Bir önizleme çalındı: pencere kapanınca kullanıcının kuyruğu geri yüklenir.
    previewing: bool,
    /// Eşleştirmede ad alanına yazılan kaynak adı; kullanıcı değiştirdiyse yeniden yazılmaz.
    auto_name: SharedString,
}

/// Liste oluşturma sonucu bildirmeden biterse (iş paniği, depo kuyruğu kapalı, iş hiç
/// gönderilemedi) "Oluşturuluyor…" takılı kalmasın: düşürülünce hata gösterilir.
struct CreateGuard {
    armed: bool,
}

impl CreateGuard {
    /// İş sonucunu kendisi bildirdi. Kapanış koruyucuyu bütün olarak yakalasın diye
    /// değerle alır (alan atamasında yalnız alan yakalanır, koruma hemen düşerdi).
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for CreateGuard {
    fn drop(&mut self) {
        if self.armed {
            post_ctl(|c| c.create_failed());
        }
    }
}

/// Liste kaydedilemedi.
pub const CREATE_FAILED: &str = "Liste oluşturulamadı; tekrar dene.";

thread_local! {
    static CTL: RefCell<Option<ImportCtl>> = const { RefCell::new(None) };
}

fn with_ctl(f: impl FnOnce(&mut ImportCtl)) {
    CTL.with(|c| match c.try_borrow_mut() {
        Ok(mut c) => {
            if let Some(c) = c.as_mut() {
                f(c)
            }
        }
        Err(_) => crate::warn("aktarma durumu meşgul, güncelleme atlandı"),
    });
}

fn post_ctl(f: impl FnOnce(&mut ImportCtl) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_ctl(f));
}

/// Ağ istemcisi (Meta) sayfa denetleyicisinden alınır.
fn meta() -> Option<Meta> {
    let mut m = None;
    with_pages(|p| m = p.meta());
    m
}

/// Bağlantıyı (varsa) doldurup aktarma penceresini açar.
pub fn show(url: &str) {
    show_input(ImportInput::from_text(url));
}

/// Paletten: ayrıştırılmış girdiyle açar (özet korunur).
pub fn show_input(input: ImportInput) {
    with_ctl(|c| c.show(input));
}

/// Küçük resim geldi (controller `apply_art`).
pub fn apply_art(ui: &AppWindow, url: &str, img: &Image) {
    let s = ui.global::<ImportState>();
    if !s.get_open() || s.get_step() != 2 {
        return;
    }
    fill_rows(&s.get_matched(), url, img);
    fill_rows(&s.get_uncertain(), url, img);
}

pub fn install(ui: &AppWindow) {
    CTL.with(|c| {
        *c.borrow_mut() = Some(ImportCtl {
            ui: ui.as_weak(),
            flow: Flow::default(),
            importer: None,
            abort: None,
            inspect_timer: slint::Timer::default(),
            previewing: false,
            auto_name: SharedString::new(),
        })
    });
    let s = ui.global::<ImportState>();
    s.on_show(|u| show(&u));
    s.on_close(|| with_ctl(|c| c.close()));
    s.on_edited(|t| with_ctl(|c| c.edited(&t)));
    s.on_submit(|| with_ctl(|c| c.submit()));
    s.on_cancel(|| with_ctl(|c| c.cancel()));
    s.on_restart(|| with_ctl(|c| c.restart()));
    s.on_retry_failed(|| with_ctl(|c| c.retry_failed()));
    s.on_pick(|row, cand| with_ctl(|c| c.pick(row, cand)));
    s.on_accept_all(|| with_ctl(|c| c.accept_all()));
    s.on_preview(|row, cand| with_ctl(|c| c.preview(row, cand)));
    s.on_create(|name| with_ctl(|c| c.create(&name)));
    if let Some(url) = demo_url() {
        demo_open(url, 0);
    }
}

/// `--demo-import <bağlantı>`: pencereyi bu bağlantıyla açar (ekran görüntüsü ve duman
/// testi için). Yalnız geliştirme derlemesinde ya da `FLOWY_DEMO_BUILD` ile derlenmiş
/// kopyada; dağıtım derlemesinde yok sayılır.
fn demo_url() -> Option<String> {
    if !(cfg!(debug_assertions) || option_env!("FLOWY_DEMO_BUILD").is_some()) {
        return None;
    }
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == "--demo-import")
        .and_then(|i| args.get(i + 1).cloned())
}

/// Ağ istemcisi hazır olunca (en çok ~30 sn bekler) pencereyi açar.
fn demo_open(url: String, tries: u32) {
    slint::Timer::single_shot(Duration::from_millis(300), move || {
        if meta().is_some() || tries >= 100 {
            show(&url);
        } else {
            demo_open(url, tries + 1);
        }
    });
}

impl ImportCtl {
    fn ui(&self) -> Option<AppWindow> {
        self.ui.upgrade()
    }

    fn importer(&mut self, meta: &Meta) -> Option<Importer> {
        if self.importer.is_none() {
            match Importer::new(meta.yt.clone()) {
                Ok(i) => self.importer = Some(i),
                Err(e) => crate::warn(format!("aktarıcı kurulamadı: {e}")),
            }
        }
        self.importer.clone()
    }

    fn show(&mut self, input: ImportInput) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        // Palet ve kuyruk çekmecesi kapanır (tek modal).
        ui.global::<AppState>().set_queue_open(false);
        if !s.get_open() {
            self.flow.reset();
            s.set_text(SharedString::new());
            s.set_name(SharedString::new());
            self.auto_name = SharedString::new();
            s.set_tab(0);
            s.set_confirm_close(false);
        }
        s.set_open(true);
        s.set_focus_seq(s.get_focus_seq() + 1);
        if !input.text.is_empty() && self.flow.phase.step() == 0 {
            s.set_text(input.text.as_str().into());
            if self.flow.set_input(input) == UrlChange::Link {
                self.compact_field();
                self.inspect();
            }
        }
        self.render();
    }

    fn close(&mut self) {
        if self.flow.phase == Phase::Creating {
            return;
        }
        self.abort_running();
        self.inspect_timer.stop();
        self.flow.reset();
        self.end_preview();
        self.auto_name = SharedString::new();
        if let Some(ui) = self.ui() {
            let s = ui.global::<ImportState>();
            s.set_open(false);
            s.set_confirm_close(false);
            s.set_text(SharedString::new());
            s.set_name(SharedString::new());
            clear_rows(&s);
            ui.global::<AppState>().invoke_restore_focus();
        }
    }

    /// Önizleme yapıldıysa kullanıcının kuyruğu kaldığı yerde, duraklatılmış döner.
    fn end_preview(&mut self) {
        if std::mem::take(&mut self.previewing) {
            with_pages(|p| p.end_preview());
        }
    }

    fn abort_running(&mut self) {
        if let Some((_, h)) = self.abort.take() {
            h.abort();
        }
    }

    /// Yapıştırılan şarkı bağlantıları alanda kısa bir özetle gösterilir (binlerce
    /// bağlantı tek satırda tutulmaz); asıl metin akışta kalır.
    fn compact_field(&mut self) {
        let Some(t) = &self.flow.pasted else {
            return;
        };
        let label = pasted_label(t);
        if let Some(ui) = self.ui() {
            ui.global::<ImportState>().set_text(label.as_str().into());
        }
        self.flow.shown = label;
    }

    fn edited(&mut self, text: &str) {
        let change = self.flow.set_url(text);
        if change == UrlChange::Link {
            self.compact_field();
        }
        match change {
            // Yazarken her harfte ağa gitme: kısa bekleme.
            UrlChange::Link => self.inspect_timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(350),
                || with_ctl(|c| c.inspect()),
            ),
            UrlChange::NotLink => self.inspect_timer.stop(),
            // Yapıştırma `edited`i iki kez çağırır: başlamış incelemeyi durdurma.
            UrlChange::Unchanged => {}
        }
        self.render();
    }

    /// Enter / birincil düğme: bağlantı adımında incele ya da eşleştirmeyi başlat.
    fn submit(&mut self) {
        if let Some(ui) = self.ui() {
            let t = ui.global::<ImportState>().get_text();
            self.flow.set_url(&t);
        }
        // Eşleştirme hatasından sonra kaynak hâlâ geçerliyse doğrudan yeniden dener.
        if self.flow.retry_source() {
            self.start_match();
            return;
        }
        match &self.flow.phase {
            Phase::Inspected(_) => self.start_match(),
            Phase::Empty | Phase::Failed(_) => self.inspect(),
            _ => {}
        }
    }

    fn inspect(&mut self) {
        self.inspect_timer.stop();
        let Some(seq) = self.flow.begin_inspect() else {
            self.render();
            return;
        };
        let url = self.flow.url.clone();
        let Some(meta) = meta() else {
            self.flow
                .inspect_done(seq, Err(ImportError::Network(String::new())));
            self.render();
            return;
        };
        let Some(importer) = self.importer(&meta) else {
            self.flow
                .inspect_done(seq, Err(ImportError::Network(String::new())));
            self.render();
            return;
        };
        self.render();
        meta.spawn(async move {
            // Sağlayıcı içindeki bir panik sayfayı "okunuyor"da bırakmasın.
            let r = match tokio::spawn(async move { importer.inspect(&url).await }).await {
                Ok(r) => r,
                Err(_) => Err(ImportError::Network("inceleme görevi durdu".into())),
            };
            if let Err(e) = &r {
                crate::warn(format!("liste incelenemedi ({})", error_kind(e)));
            }
            post_ctl(move |c| {
                if c.flow.inspect_done(seq, r) {
                    c.render();
                }
            });
        });
    }

    fn start_match(&mut self) {
        let Some(seq) = self.flow.begin_match() else {
            return;
        };
        let url = self.flow.url.clone();
        let importer = meta().and_then(|m| self.importer(&m).map(|i| (m, i)));
        let Some((meta, importer)) = importer else {
            self.flow
                .match_done(seq, Err(ImportError::Network(String::new())));
            self.render();
            return;
        };
        if let Some(ui) = self.ui() {
            let s = ui.global::<ImportState>();
            let title = self
                .flow
                .source
                .as_ref()
                .map(|s| s.title.clone())
                .unwrap_or_default();
            let title = ui_text(&title);
            // Kullanıcının yazdığı ad yeniden eşleştirmede ezilmez.
            let cur = s.get_name();
            if cur.trim().is_empty() || cur == self.auto_name {
                s.set_name(title.clone());
            }
            self.auto_name = title;
            s.set_tab(0);
        }
        self.render();
        Self::run_job(meta, importer, seq, url);
    }

    /// Eşleştirme işini başlatır (ilk eşleştirme ve başarısızları yeniden deneme).
    fn run_job(meta: Meta, importer: Importer, seq: u64, url: String) {
        meta.spawn(async move {
            let (mut rx, handle) = importer.import(&url);
            let abort = handle.abort_handle();
            post_ctl(move |c| {
                if c.flow.seq == seq && matches!(c.flow.phase, Phase::Matching { .. }) {
                    c.abort = Some((seq, abort));
                } else {
                    // Başlamadan iptal edildi.
                    abort.abort();
                }
            });
            // İlerleme: kanal boşaltılır, aynı aşamadaki durum arayüze en çok ~16 kez/sn
            // yazılır; aşama geçişleri kaybolmaz.
            let start = tokio::time::Instant::now();
            let mut th = Throttle::default();
            let post = |p: ImportProgress| post_ctl(move |c| c.on_progress(seq, p));
            loop {
                let next = match th.deadline() {
                    Some(d) => match tokio::time::timeout_at(start + d, rx.recv()).await {
                        Ok(v) => v,
                        Err(_) => {
                            if let Some(p) = th.flush(start.elapsed()) {
                                post(p);
                            }
                            continue;
                        }
                    },
                    None => rx.recv().await,
                };
                let Some(p) = next else { break };
                for p in th.offer(p, start.elapsed()) {
                    post(p);
                }
            }
            if let Some(p) = th.flush(start.elapsed()) {
                post(p);
            }
            let r = match handle.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => Err(ImportError::Cancelled),
                Err(_) => Err(ImportError::Network("aktarma görevi durdu".into())),
            };
            if let Err(e) = &r {
                crate::warn(format!("aktarma başarısız ({})", error_kind(e)));
            }
            post_ctl(move |c| c.on_done(seq, r));
        });
    }

    /// "Tekrar dene": Spotify sınırı ya da ağ hatasıyla düşen şarkıları yeniden okur ve
    /// eşleştirir; diğer sonuçlar ve kararlar korunur.
    fn retry_failed(&mut self) {
        let Some((seq, ids)) = self.flow.begin_retry() else {
            return;
        };
        let text = ids
            .iter()
            .map(|i| format!("spotify:track:{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let Some((meta, importer)) = meta().and_then(|m| self.importer(&m).map(|i| (m, i))) else {
            self.flow
                .match_done(seq, Err(ImportError::Network(String::new())));
            self.render();
            return;
        };
        self.render();
        Self::run_job(meta, importer, seq, text);
    }

    fn on_progress(&mut self, seq: u64, p: ImportProgress) {
        if self.flow.progress(seq, &p) {
            self.render_progress();
        }
    }

    fn on_done(&mut self, seq: u64, r: Result<ImportResult, ImportError>) {
        if matches!(&self.abort, Some((g, _)) if *g == seq) {
            self.abort = None;
        }
        let retried = self.flow.retrying.is_some();
        if !self.flow.match_done(seq, r) {
            return;
        }
        if let (Some(ui), Some(rev)) = (self.ui(), &self.flow.review) {
            let s = ui.global::<ImportState>();
            // Belirsiz varsa önce onlar gösterilir; yeniden denemeden sonra sekme kalır.
            if !retried {
                s.set_tab(if rev.count(Group::Uncertain) > 0 {
                    1
                } else {
                    0
                });
            }
            set_rows(&s, rev);
        }
        self.render();
    }

    fn cancel(&mut self) {
        if self.flow.cancel() {
            self.abort_running();
            self.render();
        }
    }

    fn restart(&mut self) {
        if self.flow.phase != Phase::Review {
            return;
        }
        self.flow.restart();
        if let Some(ui) = self.ui() {
            clear_rows(&ui.global::<ImportState>());
        }
        self.render();
    }

    fn pick(&mut self, item: i32, cand: i32) {
        if self.flow.phase != Phase::Review {
            return;
        }
        let Some(rev) = self.flow.review.as_mut() else {
            return;
        };
        let Ok(item) = usize::try_from(item) else {
            return;
        };
        let pick = match cand {
            -2 => Pick::Nothing,
            c if c >= 0 => Pick::Chosen(c as usize),
            _ => Pick::Undecided,
        };
        // Aynı seçeneğe yeniden tıklamak kararı geri alır.
        let pick = if rev.picks.get(item) == Some(&pick) {
            Pick::Undecided
        } else {
            pick
        };
        if rev.set_pick(item, pick)
            && let Some(ui) = self.ui()
        {
            let s = ui.global::<ImportState>();
            update_pick(&s.get_uncertain(), item, pick.code());
            self.render_counts();
        }
    }

    fn accept_all(&mut self) {
        if self.flow.phase != Phase::Review {
            return;
        }
        let Some(rev) = self.flow.review.as_mut() else {
            return;
        };
        if rev.accept_all_best() == 0 {
            return;
        }
        if let Some(ui) = self.ui() {
            let s = ui.global::<ImportState>();
            let m = s.get_uncertain();
            for i in 0..m.row_count() {
                if let Some(mut r) = m.row_data(i)
                    && r.picked == -1
                {
                    r.picked = 0;
                    m.set_row_data(i, r);
                }
            }
            self.render_counts();
        }
    }

    fn preview(&mut self, item: i32, cand: i32) {
        let t = self
            .flow
            .review
            .as_ref()
            .and_then(|r| r.track(usize::try_from(item).ok()?, usize::try_from(cand).ok()?));
        if let Some(t) = t {
            self.previewing = true;
            with_pages(|p| p.preview_track(t));
        }
    }

    fn create(&mut self, name: &str) {
        let Some(name) = super::library::clean_name(name) else {
            if let Some(ui) = self.ui() {
                ui.global::<ImportState>()
                    .set_create_error("Listeye bir ad ver.".into());
            }
            return;
        };
        let Some(tracks) = self.flow.review.as_ref().map(Review::final_tracks) else {
            return;
        };
        if tracks.is_empty() {
            return;
        }
        if !self.flow.begin_create() {
            return;
        }
        self.render();
        let n = tracks.len();
        // İş çalışmadan düşerse (gönderilemedi, panik) koruma hatayı gösterir.
        let guard = CreateGuard { armed: true };
        with_pages(move |p| {
            p.store_job(move |st| {
                let res = st.create_playlist(&name, None).and_then(|id| {
                    match st.add_to_playlist(id, &tracks) {
                        Ok(()) => Ok(id),
                        Err(e) => {
                            // Yarım liste kalmasın.
                            let _ = st.delete_playlist(id);
                            Err(e)
                        }
                    }
                });
                match res {
                    Ok(id) => {
                        guard.disarm();
                        post_ctl(|c| {
                            c.flow.phase = Phase::Review;
                            c.close();
                        });
                        post_pages(move |p| p.open_created_playlist(id, &name, n));
                    }
                    Err(e) => {
                        // Ayrıntı yerel depo hatasıdır (bağlantı içermez).
                        crate::warn(format!("aktarılan liste kaydedilemedi: {e:#}"));
                        // Koruma düşünce hatayı gösterir.
                    }
                }
            })
        });
    }

    /// Oluşturma başarısız: düğmeler ve kapatma yeniden açılır, sakin bir hata gösterilir.
    fn create_failed(&mut self) {
        if self.flow.phase != Phase::Creating {
            return;
        }
        self.flow.create_failed();
        if let Some(ui) = self.ui() {
            ui.global::<ImportState>()
                .set_create_error(CREATE_FAILED.into());
        }
        self.render();
    }

    fn render_progress(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        if let Phase::Matching { done, total } = self.flow.phase {
            s.set_done(done as i32);
            s.set_total(total as i32);
        }
        s.set_reading(self.flow.reading);
        s.set_wait_text(wait_text(self.flow.waiting).into());
    }

    fn render_counts(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        let Some(r) = &self.flow.review else { return };
        s.set_n_matched(r.count(Group::Matched) as i32);
        s.set_n_uncertain(r.count(Group::Uncertain) as i32);
        s.set_n_missing(r.count(Group::Missing) as i32);
        s.set_n_retry(r.retry_indices().len() as i32);
        s.set_missing_summary(ui_text(&r.missing_summary()));
        s.set_n_undecided(r.undecided() as i32);
        s.set_n_final(r.final_tracks().len() as i32);
        s.set_create_hint(create_hint(r).into());
    }

    fn render(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        let f = &self.flow;
        s.set_step(f.phase.step());
        s.set_inspecting(f.phase == Phase::Inspecting);
        s.set_creating(f.phase == Phase::Creating);
        s.set_message(match &f.phase {
            Phase::Failed(m) => m.as_str().into(),
            _ => SharedString::new(),
        });
        s.set_retry(matches!(f.phase, Phase::Failed(_)) && f.source.is_some());
        match f.shown_source() {
            Some(src) => {
                s.set_has_source(true);
                s.set_src_title(ui_text(&src.title));
                s.set_src_kind(kind_label(src.kind).into());
                s.set_src_spotify(is_spotify(src.kind));
                match f
                    .pasted
                    .as_ref()
                    .filter(|_| src.kind == SourceKind::SpotifyTracks)
                {
                    Some(t) => {
                        s.set_src_meta(ui_text(&pasted_meta(t)));
                        s.set_warning(pasted_warning(t).unwrap_or_default().into());
                    }
                    None => {
                        s.set_src_meta(ui_text(&source_meta(src)));
                        s.set_warning(if inspect_truncated(src) {
                            SPOTIFY_CAP_WARNING.into()
                        } else {
                            SharedString::new()
                        });
                    }
                }
            }
            None => {
                s.set_has_source(false);
                s.set_warning(SharedString::new());
            }
        }
        if f.phase.step() == 0 {
            s.set_create_error(SharedString::new());
        }
        self.render_progress();
        if let Some(r) = &f.review {
            s.set_notes(ui_text(&r.notes().join("\n")));
            s.set_list_title(ui_text(&r.title));
            self.render_counts();
        }
    }
}

fn set_rows(s: &ImportState, r: &Review) {
    let rows = |g| -> ModelRc<ImportRow> {
        ModelRc::new(VecModel::from(
            r.indices(g)
                .into_iter()
                .map(|i| row_vm(r, i))
                .collect::<Vec<_>>(),
        ))
    };
    s.set_matched(rows(Group::Matched));
    s.set_uncertain(rows(Group::Uncertain));
    s.set_missing(rows(Group::Missing));
}

fn clear_rows(s: &ImportState) {
    let empty = || ModelRc::new(VecModel::<ImportRow>::default());
    s.set_matched(empty());
    s.set_uncertain(empty());
    s.set_missing(empty());
}

fn update_pick(m: &ModelRc<ImportRow>, item: usize, code: i32) {
    for i in 0..m.row_count() {
        if let Some(mut r) = m.row_data(i)
            && r.index == item as i32
        {
            r.picked = code;
            m.set_row_data(i, r);
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::ArtistRef;

    fn t(id: &str, title: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: title.into(),
            artists: vec![ArtistRef {
                id: None,
                name: "Sanatçı".into(),
            }],
            album: None,
            duration_ms: Some(200_000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn src(title: &str) -> flowy_import::SourceTrack {
        flowy_import::SourceTrack {
            title: title.into(),
            artists: vec!["Sanatçı".into()],
            album: None,
            duration_ms: Some(200_000),
            isrc: None,
        }
    }

    fn item(title: &str, outcome: MatchOutcome) -> ImportItem {
        ImportItem {
            source: src(title),
            outcome,
        }
    }

    fn matched(id: &str) -> MatchOutcome {
        MatchOutcome::Matched {
            track: t(id, id),
            confidence: 0.95,
        }
    }

    fn uncertain(best: &str, alts: &[&str]) -> MatchOutcome {
        MatchOutcome::Uncertain {
            best: t(best, best),
            confidence: 0.6,
            alternatives: alts.iter().map(|a| t(a, a)).collect(),
        }
    }

    fn result(items: Vec<ImportItem>, kind: SourceKind, truncated: bool) -> ImportResult {
        ImportResult {
            title: "Liste".into(),
            kind,
            items,
            truncated,
            source_total: if truncated { Some(250) } else { None },
            stopped: None,
        }
    }

    fn sample() -> Review {
        Review::new(result(
            vec![
                item("a", matched("A")),
                item("b", uncertain("B1", &["B2", "B3"])),
                item("c", MatchOutcome::NotFound),
                item("d", uncertain("D1", &[])),
                item(
                    "e",
                    MatchOutcome::Failed {
                        reason: "arama zaman aşımına uğradı".into(),
                        kind: FailKind::Network,
                    },
                ),
                item("f", matched("F")),
            ],
            SourceKind::SpotifyPlaylist,
            false,
        ))
    }

    fn ids(v: &[Track]) -> Vec<&str> {
        v.iter().map(|t| t.id.as_str()).collect()
    }

    fn source(kind: SourceKind, n: Option<u32>) -> ImportSource {
        ImportSource {
            kind,
            title: "Yol Şarkıları".into(),
            owner: Some("alp".into()),
            track_count: n,
        }
    }

    #[test]
    fn url_detection() {
        for ok in [
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
            "open.spotify.com/intl-tr/playlist/37i9dQZF1DXcBWIGoYBM5M?si=abc",
            "https://open.spotify.com/album/4aawyAB9vmqN3uQ7FjRGTy",
            "spotify:playlist:37i9dQZF1DXcBWIGoYBM5M",
            "https://www.youtube.com/playlist?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI",
            "https://music.youtube.com/playlist?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI",
            "  https://youtube.com/watch?v=dQw4w9WgXcQ&list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI  ",
        ] {
            assert!(is_import_link(ok), "{ok}");
        }
        for bad in [
            "",
            "tarkan şımarık",
            "https://open.spotify.com/artist/4uLU6hMCjMI75M1A2tKUQC",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://example.com/playlist?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI",
        ] {
            assert!(!is_import_link(bad), "{bad}");
        }
    }

    #[test]
    fn pasted_track_links_flow() {
        // Spotify kopyası tek satırlık alanda boşluklarla gelir.
        let text = "https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC https://open.spotify.com/track/7GhIk7Il098yCjg4BQjzvb?si=x https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC çöp";
        assert!(is_import_link(text) && ready_to_inspect(text));
        let t = pasted_tracks(text).unwrap();
        assert_eq!(t.ids.len(), 2);
        assert_eq!(pasted_label(&t), "2 Spotify şarkı bağlantısı yapıştırıldı");
        assert_eq!(
            pasted_meta(&t),
            "2 şarkı · 1 tekrar atlandı · 1 parça tanınmadı"
        );
        assert_eq!(pasted_warning(&t), None);
        assert!(
            pasted_tracks("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M").is_none()
        );
        // Alanda özet gösterilince akış özeti yeni metin saymaz.
        let mut f = Flow::default();
        assert_eq!(f.set_url(text), UrlChange::Link);
        f.shown = pasted_label(&t);
        assert_eq!(f.set_url(&pasted_label(&t)), UrlChange::Unchanged);
        // Ham metin değil, yalnız kimlikler saklanır.
        assert_eq!(
            f.url,
            "spotify:track:4uLU6hMCjMI75M1A2tKUQC\nspotify:track:7GhIk7Il098yCjg4BQjzvb"
        );
        assert_eq!(f.pasted.as_ref().unwrap().duplicates, 1);
        assert!(f.begin_inspect().is_some());
        // Yapıştırılan şarkılarda 100 sınırı uyarısı yok.
        let src = ImportSource {
            kind: SourceKind::SpotifyTracks,
            title: "x".into(),
            owner: None,
            track_count: Some(3000),
        };
        assert!(!inspect_truncated(&src));
        assert!(is_spotify(src.kind));
        // Okuma ilerlemesi ve okuma sırasında düşen ağ hatası Spotify'ı anar.
        let mut f = Flow::default();
        f.set_url(text);
        let g = f.begin_inspect().unwrap();
        f.inspect_done(g, Ok(src));
        let g = f.begin_match().unwrap();
        // Okuma hemen başlar: ilk okumadan önceki hata da Spotify'ı anar.
        assert!(f.reading);
        assert!(f.progress(g, &ImportProgress::Reading { done: 1, total: 2 }));
        assert!(f.reading);
        assert_eq!(f.phase, Phase::Matching { done: 1, total: 2 });
        f.match_done(g, Err(ImportError::Network(String::new())));
        assert_eq!(f.phase, Phase::Failed(OFFLINE_SPOTIFY.into()));
        assert!(!f.reading);
    }

    #[test]
    fn spotify_failure_before_the_first_read_names_spotify() {
        let text = "spotify:track:4uLU6hMCjMI75M1A2tKUQC";
        let mut f = Flow::default();
        f.set_url(text);
        let g = f.begin_inspect().unwrap();
        f.inspect_done(
            g,
            Ok(ImportSource {
                kind: SourceKind::SpotifyTracks,
                title: "x".into(),
                owner: None,
                track_count: Some(1),
            }),
        );
        let g = f.begin_match().unwrap();
        f.match_done(g, Err(ImportError::Network(String::new())));
        assert_eq!(f.phase, Phase::Failed(OFFLINE_SPOTIFY.into()));
    }

    #[test]
    fn progress_counters_never_exceed_total_and_track_ends_reading() {
        let mut f = Flow::default();
        f.set_url("spotify:track:4uLU6hMCjMI75M1A2tKUQC");
        let g = f.begin_inspect().unwrap();
        f.inspect_done(
            g,
            Ok(ImportSource {
                kind: SourceKind::SpotifyTracks,
                title: "x".into(),
                owner: None,
                track_count: Some(150),
            }),
        );
        let g = f.begin_match().unwrap();
        f.progress(
            g,
            &ImportProgress::Reading {
                done: 150,
                total: 150,
            },
        );
        // `Listed` kaybolsa bile: eşleştirme olayı okumayı bitirir, sayaç toplamı aşmaz.
        f.progress(
            g,
            &ImportProgress::Track {
                index: 0,
                done: 1,
                total: 149,
            },
        );
        assert!(!f.reading);
        assert_eq!(
            f.phase,
            Phase::Matching {
                done: 149,
                total: 149
            }
        );
    }

    #[test]
    fn throttle_keeps_stage_changes_and_coalesces_within_a_stage() {
        use ImportProgress::*;
        let ms = Duration::from_millis;
        let mut th = Throttle::default();
        assert_eq!(th.offer(Fetching, ms(0)), vec![Fetching]);
        assert_eq!(
            th.offer(Reading { done: 1, total: 3 }, ms(1)),
            vec![Reading { done: 1, total: 3 }]
        );
        // Aynı aşama, çok yakın: bekler, sonra yenisi eskisinin yerini alır.
        assert!(th.offer(Reading { done: 2, total: 3 }, ms(2)).is_empty());
        assert!(th.offer(Reading { done: 3, total: 3 }, ms(3)).is_empty());
        assert_eq!(th.deadline(), Some(ms(61)));
        // Aşama geçişi: son okuma durumu ve `Listed` birlikte, sırayla gider.
        let listed = Listed {
            title: "x".into(),
            total: 2,
        };
        assert_eq!(
            th.offer(listed.clone(), ms(4)),
            vec![Reading { done: 3, total: 3 }, listed]
        );
        let t1 = Track {
            index: 0,
            done: 1,
            total: 2,
        };
        let t2 = Track {
            index: 1,
            done: 2,
            total: 2,
        };
        assert!(th.offer(t1, ms(5)).is_empty());
        assert!(th.offer(t2.clone(), ms(6)).is_empty());
        assert_eq!(th.flush(ms(64)), Some(t2));
        assert_eq!(th.flush(ms(65)), None);
        // Okumadan eşleştirmeye `Listed` olmadan geçilse de son okuma kaybolmaz.
        let mut th = Throttle::default();
        th.offer(Reading { done: 1, total: 2 }, ms(0));
        assert!(th.offer(Reading { done: 2, total: 2 }, ms(1)).is_empty());
        let t = Track {
            index: 0,
            done: 1,
            total: 2,
        };
        assert_eq!(
            th.offer(t.clone(), ms(2)),
            vec![Reading { done: 2, total: 2 }, t]
        );
    }

    #[test]
    fn pasted_text_limits_have_their_own_messages() {
        let mut t = parse_track_links("spotify:track:4uLU6hMCjMI75M1A2tKUQC").unwrap();
        assert_eq!(pasted_warning(&t), None);
        t.text_truncated = true;
        let w = pasted_warning(&t).unwrap();
        assert!(w.contains("metin çok uzun") && !w.contains("5000"), "{w}");
        t.text_truncated = false;
        t.capped = true;
        let w = pasted_warning(&t).unwrap();
        assert!(w.contains("5000") && !w.contains("metin"), "{w}");
        // Bağlantı olmayan dev metin akışta kırpılarak tutulur.
        let mut f = Flow::default();
        f.set_url(&"x".repeat(100_000));
        assert_eq!(f.url.chars().count(), 4096);
        assert!(ImportInput::from_text(&"y".repeat(9000)).text.len() <= 4096);
    }

    #[test]
    fn display_text_drops_direction_marks() {
        let t = super::super::ui_text("a\u{200E}b\u{200F}c\u{061C}d\u{202E}e");
        assert_eq!(t.as_str(), "abcde");
        // ZWJ emoji dizileri bozulmaz.
        let family = "👨\u{200D}👩\u{200D}👧";
        assert_eq!(super::super::ui_text(family).as_str(), family);
    }

    #[test]
    fn palette_keeps_the_paste_summary() {
        // 5001 benzersiz bağlantı + tekrar + çöp: özet paletten pencereye kaybolmadan gelir.
        let mut text: String = (0..MAX_TRACK_LINKS + 1)
            .map(|i| format!("spotify:track:{i:0>22} "))
            .collect();
        text.push_str("spotify:track:0000000000000000000000 çöp");
        let (_, target) = super::super::palette_import_item(&text).unwrap();
        let super::super::PaletteTarget::Import(input) = target else {
            panic!("aktarma hedefi değil");
        };
        let t = input.pasted.clone().unwrap();
        assert!(t.capped);
        assert_eq!(
            (t.ids.len(), t.duplicates, t.ignored),
            (MAX_TRACK_LINKS, 1, 1)
        );
        let mut f = Flow::default();
        assert_eq!(f.set_input(input.clone()), UrlChange::Link);
        let p = f.pasted.as_ref().unwrap();
        assert!(p.capped);
        assert!(pasted_warning(p).unwrap().contains("5000"));
        assert_eq!(
            pasted_meta(p),
            "5000 şarkı · 1 tekrar atlandı · 1 parça tanınmadı"
        );
        // Aynı girdi yeniden gelirse değişiklik sayılmaz.
        assert_eq!(f.set_input(input), UrlChange::Unchanged);
    }

    #[test]
    fn cap_warning_offers_the_copy_route() {
        assert!(SPOTIFY_CAP_WARNING.contains("Ctrl+A → Ctrl+C"));
    }

    #[test]
    fn auto_inspect_waits_for_a_complete_list_id() {
        let full = "https://www.youtube.com/playlist?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI";
        assert!(ready_to_inspect(full));
        // Yazılmakta olan (yarım) kimlik ağa gitmez; Enter yine inceler.
        let partial = "https://www.youtube.com/playlist?list=PLFgquLnL59alC";
        assert!(is_import_link(partial));
        assert!(!ready_to_inspect(partial));
        assert!(ready_to_inspect(
            "https://music.youtube.com/playlist?list=OLAK5uy_kXZDLz6hTdF7zRY1ZZ4VTYGEZsZ7FxLWQ"
        ));
        assert!(ready_to_inspect(
            "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M"
        ));
        assert!(!ready_to_inspect(
            "https://open.spotify.com/playlist/37i9dQZF1DX"
        ));
        let mut f = Flow::default();
        assert_eq!(f.set_url(partial), UrlChange::NotLink);
        assert_eq!(f.set_url(full), UrlChange::Link);
    }

    #[test]
    fn short_links_open_the_dialog_with_a_calm_message() {
        for short in ["https://spotify.link/AbCdEf", "spoti.fi/3xYz"] {
            assert!(is_short_link(short), "{short}");
            assert!(offers_import(short), "{short}");
            assert!(ready_to_inspect(short), "{short}");
            let (row, _) = super::super::palette_import_item(short).unwrap();
            assert!(row.subtitle.starts_with("Spotify"));
        }
        // Kısa bağlantı ağa gitmeden yerel açıklamaya düşer.
        let mut f = Flow::default();
        assert_eq!(f.set_url("https://spotify.link/AbCdEf"), UrlChange::Link);
        assert_eq!(f.begin_inspect(), None);
        assert!(matches!(&f.phase, Phase::Failed(m) if m.contains("open.spotify.com")));
        assert!(!offers_import("https://example.com/x"));
    }

    #[test]
    fn logged_error_kinds_carry_no_link() {
        let url = "https://www.youtube.com/playlist?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI";
        for e in [
            ImportError::InvalidUrl(url.into()),
            ImportError::Unsupported(url.into()),
            ImportError::NotFound,
            ImportError::Network(format!("error sending request for url ({url})")),
            ImportError::Parse(url.into()),
            ImportError::Provider(url.into()),
            ImportError::Cancelled,
        ] {
            let k = error_kind(&e);
            assert!(!k.contains("http") && !k.contains("PLFg"), "{k}");
        }
    }

    #[test]
    fn palette_offers_import_only_for_links() {
        let (row, target) = super::super::palette_import_item(
            " https://music.youtube.com/playlist?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI ",
        )
        .unwrap();
        assert_eq!(row.kind, "Aktar");
        assert_eq!(row.title, "Bu listeyi aktar");
        assert!(row.subtitle.starts_with("YouTube Music"));
        assert!(
            matches!(target, super::super::PaletteTarget::Import(u) if u.text.starts_with("https://music"))
        );
        assert!(super::super::palette_import_item("tarkan şımarık").is_none());
    }

    #[test]
    fn grouping_keeps_source_order() {
        let r = sample();
        assert_eq!(r.indices(Group::Matched), vec![0, 5]);
        assert_eq!(r.indices(Group::Uncertain), vec![1, 3]);
        assert_eq!(r.indices(Group::Missing), vec![2, 4]);
        assert_eq!(r.count(Group::Missing), 2);
        assert_eq!(r.undecided(), 2);
        assert_eq!(
            missing_note(&r.items[4].outcome),
            "Ağ hatası: arama zaman aşımına uğradı"
        );
        assert_eq!(
            missing_note(&r.items[2].outcome),
            "Bulunamadı: YouTube Music'te bulunamadı"
        );
    }

    #[test]
    fn picks_and_final_tracks_in_source_order() {
        let mut r = sample();
        // Karar yoksa yalnız eşleşenler.
        assert_eq!(ids(&r.final_tracks()), vec!["A", "F"]);
        assert!(r.set_pick(1, Pick::Chosen(2)));
        assert_eq!(ids(&r.final_tracks()), vec!["A", "B3", "F"]);
        // Geçersiz aday ve belirsiz olmayan satır reddedilir.
        assert!(!r.set_pick(3, Pick::Chosen(1)));
        assert!(!r.set_pick(0, Pick::Nothing));
        assert!(!r.set_pick(99, Pick::Nothing));
        assert!(r.set_pick(3, Pick::Nothing));
        assert_eq!(r.undecided(), 0);
        assert_eq!(ids(&r.final_tracks()), vec!["A", "B3", "F"]);
        assert_eq!(create_hint(&r), "3 şarkı eklenecek.");
    }

    #[test]
    fn accept_all_keeps_existing_decisions() {
        let mut r = sample();
        r.set_pick(3, Pick::Nothing);
        assert_eq!(r.accept_all_best(), 1);
        assert_eq!(r.picks[1], Pick::Chosen(0));
        assert_eq!(r.picks[3], Pick::Nothing);
        assert_eq!(ids(&r.final_tracks()), vec!["A", "B1", "F"]);
        assert_eq!(r.accept_all_best(), 0);
    }

    #[test]
    fn create_hint_mentions_undecided() {
        let r = sample();
        assert_eq!(
            create_hint(&r),
            "2 şarkı eklenecek · karar vermediğin 2 şarkı eklenmeyecek."
        );
        assert_eq!(Pick::Undecided.code(), -1);
        assert_eq!(Pick::Nothing.code(), -2);
        assert_eq!(Pick::Chosen(1).code(), 1);
    }

    #[test]
    fn cap_warning_only_when_backend_signals_truncation() {
        let r = Review::new(result(vec![], SourceKind::SpotifyPlaylist, true));
        assert!(r.cap_warning());
        assert_eq!(r.notes(), vec![SPOTIFY_CAP_WARNING.to_string()]);
        let r = Review::new(result(vec![], SourceKind::SpotifyPlaylist, false));
        assert!(!r.cap_warning());
        assert!(r.notes().is_empty());
        // YouTube kırpılması Spotify uyarısını göstermez.
        let r = Review::new(result(vec![], SourceKind::YouTubePlaylist, true));
        assert!(!r.cap_warning());
        assert_eq!(
            r.notes(),
            vec!["Listenin ilk 0 şarkısı alındı (toplam 250).".to_string()]
        );
        // İnceleme: yalnız sayfa toplamı 100'ü aşınca.
        assert!(inspect_truncated(&source(
            SourceKind::SpotifyPlaylist,
            Some(250)
        )));
        assert!(!inspect_truncated(&source(
            SourceKind::SpotifyPlaylist,
            Some(100)
        )));
        assert!(!inspect_truncated(&source(
            SourceKind::SpotifyPlaylist,
            None
        )));
        assert!(!inspect_truncated(&source(
            SourceKind::YouTubePlaylist,
            Some(900)
        )));
    }

    #[test]
    fn source_meta_text() {
        assert_eq!(
            source_meta(&source(SourceKind::SpotifyPlaylist, Some(42))),
            "alp · 42 şarkı"
        );
        assert_eq!(
            source_meta(&source(SourceKind::SpotifyPlaylist, Some(250))),
            "alp · 250 şarkı · ilk 100 şarkı aktarılabilir"
        );
        let mut s = source(SourceKind::YouTubePlaylist, None);
        s.owner = None;
        assert_eq!(source_meta(&s), "Şarkı sayısı bilinmiyor");
    }

    #[test]
    fn errors_are_calm_turkish() {
        let sp = "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M";
        let yt = "https://www.youtube.com/playlist?list=PLFgquLnL59alCl_2TQvOiD5Vgm1hCaGSI";
        let net = ImportError::Network("error sending request for url (...)".into());
        assert_eq!(
            error_text(&net, yt, Stage::Inspect).as_deref(),
            Some(OFFLINE_YT)
        );
        assert_eq!(
            error_text(&net, sp, Stage::Match).as_deref(),
            Some(OFFLINE_YT)
        );
        assert_eq!(
            error_text(&net, sp, Stage::Inspect).as_deref(),
            Some(OFFLINE_SPOTIFY)
        );
        let p = ImportError::Provider("rustypipe: HTTP 500 at /youtubei/v1".into());
        assert_eq!(
            error_text(&p, yt, Stage::Inspect).as_deref(),
            Some(OFFLINE_YT)
        );
        assert_eq!(error_text(&ImportError::Cancelled, yt, Stage::Match), None);
        let parse = ImportError::Parse("missing field `trackList`".into());
        let m = error_text(&parse, sp, Stage::Inspect).unwrap();
        assert!(!m.contains("trackList"), "{m}");
        let short = ImportError::Unsupported(SHORT_LINK_MESSAGE.into());
        assert_eq!(
            error_text(&short, "x", Stage::Inspect).as_deref(),
            Some("Kısa bağlantı yerine tam open.spotify.com bağlantısını yapıştır.")
        );
        let bad = parse_link("merhaba dünya").unwrap_err();
        let m = error_text(&bad, "merhaba dünya", Stage::Inspect).unwrap();
        assert!(m.starts_with("Bu bağlantıyı tanıyamadım"), "{m}");
    }

    const SP: &str = "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M";

    #[test]
    fn flow_inspect_then_match_then_review() {
        let mut f = Flow::default();
        assert_eq!(f.phase.step(), 0);
        assert_eq!(f.set_url("tarkan"), UrlChange::NotLink);
        assert_eq!(f.set_url(SP), UrlChange::Link);
        // Aynı metin (yapıştır + edited) ikinci kez incelemeyi tetiklemez.
        assert_eq!(f.set_url(SP), UrlChange::Unchanged);
        let g = f.begin_inspect().unwrap();
        assert_eq!(f.phase, Phase::Inspecting);
        let s = source(SourceKind::SpotifyPlaylist, Some(3));
        assert!(f.inspect_done(g, Ok(s.clone())));
        assert_eq!(f.phase, Phase::Inspected(s.clone()));
        let g = f.begin_match().unwrap();
        assert_eq!(f.phase, Phase::Matching { done: 0, total: 3 });
        assert_eq!(f.phase.step(), 1);
        assert!(f.progress(
            g,
            &ImportProgress::Listed {
                title: "x".into(),
                total: 2
            }
        ));
        assert!(f.progress(
            g,
            &ImportProgress::Track {
                index: 1,
                done: 1,
                total: 2
            }
        ));
        assert_eq!(f.phase, Phase::Matching { done: 1, total: 2 });
        // URL alanı eşleştirme sırasında değişmez.
        assert_eq!(
            f.set_url("https://open.spotify.com/album/4aawyAB9vmqN3uQ7FjRGTy"),
            UrlChange::Unchanged
        );
        let r = result(
            vec![item("a", matched("A")), item("b", MatchOutcome::NotFound)],
            SourceKind::SpotifyPlaylist,
            false,
        );
        assert!(f.match_done(g, Ok(r)));
        assert_eq!(f.phase, Phase::Review);
        assert_eq!(f.phase.step(), 2);
        assert!(f.begin_create());
        assert!(!f.begin_create());
        f.create_failed();
        assert_eq!(f.phase, Phase::Review);
        f.restart();
        assert_eq!(f.phase, Phase::Inspected(s));
        assert!(f.review.is_none());
    }

    #[test]
    fn flow_ignores_stale_results() {
        let mut f = Flow::default();
        f.set_url(SP);
        let g1 = f.begin_inspect().unwrap();
        // Kullanıcı bağlantıyı değiştirdi: eski inceleme sonucu yok sayılır.
        f.set_url("https://open.spotify.com/album/4aawyAB9vmqN3uQ7FjRGTy");
        assert!(!f.inspect_done(g1, Ok(source(SourceKind::SpotifyPlaylist, Some(5)))));
        assert_eq!(f.phase, Phase::Empty);
        let g2 = f.begin_inspect().unwrap();
        assert!(f.inspect_done(g2, Ok(source(SourceKind::SpotifyAlbum, Some(5)))));
        let g3 = f.begin_match().unwrap();
        // İptal: kaynak kartına döner, geç gelen ilerleme ve sonuç yok sayılır.
        assert!(f.cancel());
        assert!(matches!(f.phase, Phase::Inspected(_)));
        assert!(!f.progress(g3, &ImportProgress::Fetching));
        assert!(!f.match_done(g3, Ok(result(vec![], SourceKind::SpotifyAlbum, false))));
        assert!(matches!(f.phase, Phase::Inspected(_)));
        assert!(!f.cancel());
    }

    #[test]
    fn reset_keeps_sequence_so_late_results_are_ignored() {
        let mut f = Flow::default();
        f.set_url(SP);
        let old = f.begin_inspect().unwrap();
        // Pencere kapandı ve yeniden açıldı, başka bağlantı incelemede.
        f.reset();
        f.set_url("https://open.spotify.com/album/4aawyAB9vmqN3uQ7FjRGTy");
        let new = f.begin_inspect().unwrap();
        assert_ne!(old, new);
        assert!(!f.inspect_done(old, Ok(source(SourceKind::SpotifyPlaylist, Some(9)))));
        assert_eq!(f.phase, Phase::Inspecting);
        assert!(f.inspect_done(new, Ok(source(SourceKind::SpotifyAlbum, Some(9)))));
    }

    #[test]
    fn flow_errors() {
        let mut f = Flow::default();
        f.set_url("bu bir bağlantı değil");
        assert_eq!(f.begin_inspect(), None);
        assert!(matches!(&f.phase, Phase::Failed(m) if m.starts_with("Bu bağlantıyı")));
        f.set_url(SP);
        let g = f.begin_inspect().unwrap();
        f.inspect_done(g, Err(ImportError::NotFound));
        assert!(matches!(&f.phase, Phase::Failed(m) if m.starts_with("Liste bulunamadı")));
        assert!(f.shown_source().is_none());
        // Eşleştirme ağ hatası: mesaj + kaynak kartı (yeniden dene).
        let g = {
            f.phase = Phase::Empty;
            let g = f.begin_inspect().unwrap();
            f.inspect_done(g, Ok(source(SourceKind::SpotifyPlaylist, Some(2))));
            f.begin_match().unwrap()
        };
        f.match_done(g, Err(ImportError::Network("x".into())));
        assert_eq!(f.phase, Phase::Failed(OFFLINE_YT.into()));
        assert!(f.shown_source().is_some());
        // İptal hatası sessizce kaynağa döner.
        f.phase = Phase::Inspected(f.source.clone().unwrap());
        let g = f.begin_match().unwrap();
        f.match_done(g, Err(ImportError::Cancelled));
        assert!(matches!(f.phase, Phase::Inspected(_)));
        // Belirsiz olmayan aşamada begin_match yok.
        f.phase = Phase::Empty;
        assert_eq!(f.begin_match(), None);
    }

    fn failed(kind: FailKind) -> MatchOutcome {
        MatchOutcome::Failed {
            reason: "x".into(),
            kind,
        }
    }

    fn pasted_review() -> Review {
        let mut r = Review::new(result(
            vec![
                item("a", matched("A")),
                item("b", failed(FailKind::SpotifyLimit)),
                item("c", MatchOutcome::NotFound),
                item("d", failed(FailKind::NotFound)),
                item("e", failed(FailKind::Network)),
            ],
            SourceKind::SpotifyTracks,
            false,
        ));
        r.ids = ["i1", "i2", "i3", "i4", "i5"].map(String::from).to_vec();
        r
    }

    #[test]
    fn retry_targets_only_limit_and_network_failures_with_known_ids() {
        let r = pasted_review();
        assert_eq!(r.retry_indices(), vec![1, 4]);
        assert_eq!(
            r.missing_summary(),
            "Bulunamadı 2 · Spotify sınırı 1 · Ağ hatası 1"
        );
        // Kimlikleri bilinmeyen (liste bağlantısı) sonuçlarda tekrar dene sunulmaz.
        let mut no_ids = pasted_review();
        no_ids.ids.clear();
        assert!(no_ids.retry_indices().is_empty());
    }

    #[test]
    fn retry_merge_replaces_only_the_retried_items_and_keeps_the_rest() {
        let mut r = pasted_review();
        r.picks[0] = Pick::Nothing;
        let res = result(
            vec![
                item("b", matched("B")),
                item("e", failed(FailKind::SpotifyLimit)),
            ],
            SourceKind::SpotifyTracks,
            false,
        );
        assert!(r.merge_retry(&[1, 4], res));
        assert_eq!(r.items.len(), 5);
        assert!(matches!(r.items[1].outcome, MatchOutcome::Matched { .. }));
        assert!(matches!(
            r.items[4].outcome,
            MatchOutcome::Failed {
                kind: FailKind::SpotifyLimit,
                ..
            }
        ));
        assert_eq!(r.picks[0], Pick::Nothing);
        // Sayılar uymazsa hiçbir şey değişmez (sessizce şarkı kaybolmaz).
        let before = r.items.clone();
        assert!(!r.merge_retry(&[1, 4], result(vec![], SourceKind::SpotifyTracks, false)));
        assert_eq!(r.items, before);
        assert_eq!(r.retry_indices(), vec![4]);
    }

    fn review_flow() -> Flow {
        let mut f = Flow {
            phase: Phase::Review,
            review: Some(pasted_review()),
            ..Flow::default()
        };
        f.seq = 7;
        f
    }

    #[test]
    fn retry_flow_keeps_results_and_returns_to_review() {
        let mut f = review_flow();
        let (g, ids) = f.begin_retry().unwrap();
        assert_eq!(ids, vec!["i2", "i5"]);
        assert_eq!(f.phase, Phase::Matching { done: 0, total: 2 });
        assert!(f.review.is_some() && f.reading);
        let res = result(
            vec![item("b", matched("B")), item("e", matched("E"))],
            SourceKind::SpotifyTracks,
            false,
        );
        assert!(f.match_done(g, Ok(res)));
        assert_eq!(f.phase, Phase::Review);
        let r = f.review.as_ref().unwrap();
        assert_eq!(r.count(Group::Matched), 3);
        assert!(r.retry_indices().is_empty());
        // Hiç denenecek şey kalmadı.
        assert!(f.begin_retry().is_none());
    }

    #[test]
    fn cancelling_or_failing_a_retry_keeps_the_review() {
        let mut f = review_flow();
        let _ = f.begin_retry().unwrap();
        assert!(f.cancel());
        assert_eq!(f.phase, Phase::Review);
        assert_eq!(f.review.as_ref().unwrap().items.len(), 5);
        let (g, _) = f.begin_retry().unwrap();
        f.match_done(g, Err(ImportError::Network(String::new())));
        assert_eq!(f.phase, Phase::Review);
        let r = f.review.as_ref().unwrap();
        assert_eq!(r.items.len(), 5);
        assert!(r.stopped.is_some());
        assert_eq!(r.retry_indices(), vec![1, 4]);
    }

    #[test]
    fn waiting_progress_shows_the_pause_and_clears_on_next_event() {
        let mut f = Flow {
            phase: Phase::Matching { done: 0, total: 9 },
            ..Flow::default()
        };
        assert!(f.progress(
            0,
            &ImportProgress::Waiting {
                secs: 30,
                done: 4,
                total: 9
            }
        ));
        assert_eq!(f.waiting, Some(30));
        assert_eq!(f.phase, Phase::Matching { done: 4, total: 9 });
        assert_eq!(
            wait_text(f.waiting),
            "Spotify bekletiyor, 30 sn… Sonra kendiliğinden devam edecek."
        );
        f.progress(0, &ImportProgress::Reading { done: 5, total: 9 });
        assert_eq!(f.waiting, None);
        assert_eq!(wait_text(f.waiting), "");
    }

    #[test]
    fn throttle_never_swallows_a_wait_notice() {
        let mut t = Throttle::default();
        let w = ImportProgress::Waiting {
            secs: 5,
            done: 1,
            total: 2,
        };
        assert!(
            t.offer(
                ImportProgress::Reading { done: 1, total: 2 },
                Duration::ZERO
            )
            .len()
                == 1
        );
        assert_eq!(t.offer(w.clone(), Duration::from_millis(1)), vec![w]);
    }
}
