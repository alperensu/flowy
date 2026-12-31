//! Çalma listesi aktarma: Spotify / YouTube bağlantısı → eşleştirme → gözden geçirme →
//! yerel liste. Hesap gerekmez (arka uç: `flowy-import`).
//!
//! Saf kısım (`Flow`, `Review`, metin eşlemeleri) test edilir; `ImportCtl` UI iş
//! parçacığında yaşar, ağ işleri Meta çalışma zamanında koşar ve sonuçlar
//! `invoke_from_event_loop` ile geri döner. Her iş bir sıra numarası (`seq`) taşır: iptal ya da yeni
//! bağlantıdan sonra gelen eski sonuç yok sayılır.

use crate::i18n::{t, tf, tn};
use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use flowy_import::link::{episode_id, spotify_link_tokens};
use flowy_import::{
    FailKind, ImportError, ImportItem, ImportProgress, ImportResult, ImportSource, Importer,
    MAX_TRACK_LINKS, MatchOutcome, SHORT_LINK_MESSAGE, SourceKind, TrackLinks, parse_input,
    parse_link, parse_track_links,
};
use flowy_plugin_api::Track;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

use super::controller::{post_pages, with_pages};
#[path = "import_files.rs"]
mod files;
use super::{row_art_url, ui_text};
use crate::bridge::format_ms;
use crate::meta::Meta;
use crate::{AppState, AppWindow, ImportCandidate, ImportRow, ImportState};
use files::{DraftCard, FileRun, ListEntry, Session};

/// Hesapsız Spotify yolunun en çok verdiği şarkı sayısı (gömülü sayfa sınırı).
pub const SPOTIFY_NO_ACCOUNT_LIMIT: u32 = 100;

/// Kısaltma sınırı uyarısı (yalnız arka uç kırpıldığını bildirince gösterilir).
pub const SPOTIFY_CAP_WARNING: &str = "Hesapsız yolla Spotify bağlantısı en fazla 100 şarkı veriyor. Listenin tamamı için: Spotify’da listeyi aç → Ctrl+A → Ctrl+C.";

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
    tn("{n} Spotify şarkı bağlantısı yapıştırıldı", t.ids.len())
}

/// Yapıştırma özeti: atlanan tekrarlar ve tanınmayan parçalar.
pub fn pasted_meta(t: &TrackLinks) -> String {
    let mut parts = vec![tn("{n} şarkı", t.ids.len())];
    if t.duplicates > 0 {
        parts.push(tn("{n} tekrar atlandı", t.duplicates));
    }
    if t.ignored > 0 {
        parts.push(tn("{n} parça tanınmadı", t.ignored));
    }
    parts.join(" · ")
}

/// Sınır aşıldıysa uyarı: şarkı sayısı sınırı ile metin uzunluğu sınırı ayrı söylenir.
pub fn pasted_warning(t: &TrackLinks) -> Option<String> {
    let mut parts = vec![];
    if t.capped {
        parts.push(tf(
            "Bir seferde en fazla {limit} şarkı aktarılabilir; ilk {limit} şarkı alındı.",
            &[("limit", &MAX_TRACK_LINKS)],
        ));
    }
    if t.text_truncated {
        parts.push(
            crate::i18n::t("Yapıştırılan metin çok uzun; yalnız ilk kısmı okundu.").to_string(),
        );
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

pub const MAX_CLIPBOARD_BYTES: usize = flowy_import::link::MAX_TRACK_TEXT;

/// Pano metninden yalnız doğrulanmış ve normalleştirilmiş bağlantılar kalır.
pub struct ClipboardImport {
    input: ImportInput,
    episodes: usize,
}

pub fn clipboard_import(text: &str) -> Option<ClipboardImport> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        return None;
    }
    let mut unique_episodes = std::collections::HashSet::new();
    let episode_links = spotify_link_tokens(text)
        .filter_map(episode_id)
        .inspect(|id| {
            unique_episodes.insert(*id);
        })
        .count();
    let episodes = unique_episodes.len();
    let mut tracks = parse_track_links(text);
    if let Some(tracks) = &mut tracks {
        // Bölümler ayrıca bildirilir; tanınmayan metin sayısına karışmasın.
        tracks.ignored -= episode_links;
    } else if episodes == 0 {
        return None;
    }
    let input = ImportInput {
        text: tracks.as_ref().map(canonical_tracks).unwrap_or_default(),
        pasted: tracks,
    };
    Some(ClipboardImport { input, episodes })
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
        ImportError::InvalidUrl(m) if m == "bağlantı boş" => t("Önce bir bağlantı yapıştır.").into(),
        ImportError::InvalidUrl(_) => t("Bu bağlantıyı tanıyamadım. Spotify çalma listesi ya da albümü, veya YouTube çalma listesi bağlantısı yapıştır.").into(),
        ImportError::Unsupported(m) if m == SHORT_LINK_MESSAGE => {
            sentence(t("Kısa bağlantı yerine tam open.spotify.com bağlantısını yapıştır"))
        }
        // Arka uç metinleri zaten Türkçe ve kullanıcıya yönelik (karışım, gizli liste…).
        ImportError::Unsupported(m) => sentence(t(m)),
        ImportError::NotFound => {
            t("Liste bulunamadı ya da herkese açık değil. Bağlantıyı ve listenin gizlilik ayarını kontrol et.").into()
        }
        ImportError::Parse(_) => {
            if spotify {
                t("Spotify listesi okunamadı; birazdan tekrar dene.").into()
            } else {
                t("Liste okunamadı; birazdan tekrar dene.").into()
            }
        }
        ImportError::Network(_) | ImportError::Provider(_) => {
            if spotify && stage == Stage::Inspect {
                t(OFFLINE_SPOTIFY).into()
            } else {
                t(OFFLINE_YT).into()
            }
        }
    })
}

pub fn kind_label(k: SourceKind) -> &'static str {
    match k {
        SourceKind::SpotifyPlaylist => t("Spotify çalma listesi"),
        SourceKind::SpotifyAlbum => t("Spotify albümü"),
        SourceKind::YouTubePlaylist => t("YouTube çalma listesi"),
        SourceKind::SpotifyTracks => t("Spotify şarkıları"),
        SourceKind::SpotifyExport => t("Spotify veri dosyası"),
        SourceKind::ShareFile => t("Arkadaşının paylaşım dosyası"),
        SourceKind::ExportifyCsv => t("Exportify CSV dosyası"),
        SourceKind::CsvFile => t("CSV / tablo dosyası"),
        SourceKind::AppleLibrary => t("Apple Music kitaplığı"),
        SourceKind::M3u => t("M3U çalma listesi"),
        SourceKind::PlainText => t("Metin listesi"),
    }
}

fn fail_kind_label(k: FailKind) -> &'static str {
    match k {
        FailKind::NotFound => t("Bulunamadı"),
        FailKind::SpotifyLimit => t("Spotify sınırı"),
        FailKind::Network => t("Ağ hatası"),
    }
}

fn is_spotify(k: SourceKind) -> bool {
    matches!(
        k,
        SourceKind::SpotifyPlaylist
            | SourceKind::SpotifyAlbum
            | SourceKind::SpotifyTracks
            | SourceKind::SpotifyExport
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
        Some(n) if inspect_truncated(s) => tf(
            "{n} şarkı · ilk {limit} şarkı aktarılabilir",
            &[("n", &n), ("limit", &SPOTIFY_NO_ACCOUNT_LIMIT)],
        ),
        Some(n) => tn("{n} şarkı", n as usize),
        None => t("Şarkı sayısı bilinmiyor").into(),
    };
    match s.owner.as_deref().map(str::trim).filter(|o| !o.is_empty()) {
        Some(o) => format!("{o} · {count}"),
        None => count,
    }
}

// --- Gözden geçirme ---

/// Emin olunamayan bir şarkı için kullanıcının kararı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Undecided,
    /// Seçili adaylar (0 = en iyi tahmin): artan sırada, tekrarsız, boş değil. Bir
    /// şarkının birden çok sürümü birlikte seçilebilir.
    Chosen(Vec<usize>),
    /// "Hiçbiri": listeye eklenmez.
    Nothing,
}

impl Pick {
    /// Arayüz kodu: -1 karar yok, -2 hiçbiri, 0 en az bir aday seçili.
    pub fn code(&self) -> i32 {
        match self {
            Pick::Undecided => -1,
            Pick::Nothing => -2,
            Pick::Chosen(_) => 0,
        }
    }

    /// Aday seçili mi.
    pub fn has(&self, cand: usize) -> bool {
        matches!(self, Pick::Chosen(v) if v.contains(&cand))
    }

    /// Aday seçimini tersine çevirir; hiçbiri kalmazsa karar geri alınır.
    fn toggled(&self, cand: usize) -> Pick {
        let mut v = match self {
            Pick::Chosen(v) => v.clone(),
            _ => vec![],
        };
        match v.iter().position(|&c| c == cand) {
            Some(i) => {
                v.remove(i);
            }
            None => {
                v.push(cand);
                v.sort_unstable();
            }
        }
        if v.is_empty() {
            Pick::Undecided
        } else {
            Pick::Chosen(v)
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
    /// Paylaşımlı: oluşturma işi 50.000 şarkıyı kopyalamadan arka planda okur.
    pub items: Arc<Vec<ImportItem>>,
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
            items: Arc::new(r.items),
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
        if let Pick::Chosen(v) = &pick {
            let n = candidates(&it.outcome).len();
            if v.is_empty() || v.iter().any(|&c| c >= n) {
                return false;
            }
        }
        self.picks[item] = pick;
        true
    }

    /// Adayı seçer ya da seçimini kaldırır (yalnız emin olunamayan satırlarda).
    pub fn toggle(&mut self, item: usize, cand: usize) -> bool {
        let Some(p) = self.picks.get(item) else {
            return false;
        };
        let next = p.toggled(cand);
        self.set_pick(item, next)
    }

    /// Karar verilmemiş her belirsiz şarkıda en iyi tahmini seçer (verilen kararlar kalır).
    pub fn accept_all_best(&mut self) -> usize {
        let mut n = 0;
        for (it, p) in self.items.iter().zip(self.picks.iter_mut()) {
            if group_of(&it.outcome) == Group::Uncertain && *p == Pick::Undecided {
                *p = Pick::Chosen(vec![0]);
                n += 1;
            }
        }
        n
    }

    /// Listeye girecek şarkılar, kaynak sırasıyla; seçili her aday, aday sırasıyla ve
    /// aynı sürüm iki kez girmeden.
    pub fn final_tracks(&self) -> Vec<Track> {
        self.final_pairs().into_iter().map(|(_, t)| t).collect()
    }

    /// `final_tracks` ile aynı, her şarkı kaynak satırıyla birlikte.
    pub fn final_pairs(&self) -> Vec<(flowy_import::SourceTrack, Track)> {
        let mut out = vec![];
        self.each_final(|src, t| out.push((src.clone(), t.clone())));
        out
    }

    /// `final_pairs` sayısı; hiçbir şarkı kopyalanmaz (her tıklamada hesaplanır).
    pub fn final_count(&self) -> usize {
        let mut n = 0;
        self.each_final(|_, _| n += 1);
        n
    }

    /// Eklenecek, karar bekleyen ya da yeniden aranabilecek hiçbir şarkı yok.
    pub fn nothing_to_add(&self) -> bool {
        let retry = |i: &ImportItem| matches!(&i.outcome, MatchOutcome::Failed { kind, .. } if kind.retryable());
        self.final_count() == 0 && self.undecided() == 0 && !self.items.iter().any(retry)
    }

    fn each_final<'a>(&'a self, mut f: impl FnMut(&'a flowy_import::SourceTrack, &'a Track)) {
        for (it, p) in self.items.iter().zip(&self.picks) {
            match (&it.outcome, p) {
                (MatchOutcome::Matched { track, .. }, _) => f(&it.source, track),
                (o @ MatchOutcome::Uncertain { .. }, Pick::Chosen(v)) => {
                    let cands = candidates(o);
                    let mut seen: Vec<(&str, &str)> = vec![];
                    for &c in v {
                        let Some(t) = cands.get(c) else { continue };
                        let key = (t.provider.as_str(), t.id.as_str());
                        if !seen.contains(&key) {
                            seen.push(key);
                            f(&it.source, t);
                        }
                    }
                }
                _ => {}
            }
        }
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
        for it in self.items.iter() {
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
        .map(|(k, n)| format!("{} {n}", fail_kind_label(*k)))
        .collect::<Vec<_>>()
        .join(" · ")
    }

    /// Yeniden denemenin sonucunu yerine koyar: `idx[k]` dizinli şarkı `r.items[k]` olur
    /// (eski kararı sıfırlanır). Sayılar uymazsa hiçbir şey değişmez.
    pub fn merge_retry(&mut self, idx: &[usize], r: ImportResult) -> bool {
        if r.items.len() != idx.len() || idx.iter().any(|&i| i >= self.items.len()) {
            return false;
        }
        let items = Arc::make_mut(&mut self.items);
        for (&i, it) in idx.iter().zip(r.items) {
            items[i] = it;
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
        if self.kind == SourceKind::ShareFile {
            v.push(t("Bu liste bir paylaşım dosyasından açıldı. Kaydedene ya da çalana kadar Flowy hiçbir şeye bağlanmadı; şarkılar kendi YouTube Music bağlantınla çalar.").to_string());
        }
        if self.cap_warning() {
            v.push(t(SPOTIFY_CAP_WARNING).to_string());
        } else if self.truncated {
            v.push(match self.source_total {
                Some(total) => tf(
                    "Listenin ilk {n} şarkısı alındı (toplam {total}).",
                    &[("n", &self.items.len()), ("total", &total)],
                ),
                None => tn("Listenin ilk {n} şarkısı alındı.", self.items.len()),
            });
        }
        if let Some(s) = &self.stopped {
            v.push(sentence(&tf(
                "Eşleştirme erken durdu: {reason}",
                &[("reason", &t(s))],
            )));
        }
        v
    }
}

/// Spotify hız sınırı beklemesi: "Spotify bekletiyor, 30 sn…" (beklenmiyorsa boş).
pub fn wait_text(secs: Option<u64>) -> String {
    match secs {
        Some(n) if n > 0 => tf(
            "Spotify bekletiyor, {n} sn… Sonra kendiliğinden devam edecek.",
            &[("n", &n)],
        ),
        _ => String::new(),
    }
}

/// Bulunamayan satırın açıklaması.
pub fn missing_note(o: &MatchOutcome) -> String {
    match o {
        MatchOutcome::Failed { reason, kind } => {
            format!("{}: {}", fail_kind_label(*kind), t(reason))
        }
        _ => t("Bulunamadı: YouTube Music'te bulunamadı").into(),
    }
}

/// Oluşturma düğmesinin altındaki ipucu.
pub fn create_hint(r: &Review) -> String {
    let n = r.final_count();
    if r.kind == SourceKind::ShareFile {
        return tn("{n} şarkı kaydedilecek.", n);
    }
    let u = r.undecided();
    match (n, u) {
        (0, 0) => t("Eklenecek şarkı yok.").into(),
        (_, 0) => tn("{n} şarkı eklenecek.", n),
        (_, u) => tf(
            "{n} şarkı eklenecek · karar vermediğin {u} şarkı eklenmeyecek.",
            &[("n", &n), ("u", &u)],
        ),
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
    /// Liste oluşturuldu (ya da kalanlar eklendi): sonuç ekranı.
    Created,
}

impl Phase {
    /// Arayüz adımı: 0 bağlantı, 1 eşleştirme, 2 sonuçlar, 3 oluşturuldu.
    pub fn step(&self) -> i32 {
        match self {
            Phase::Empty | Phase::Inspecting | Phase::Inspected(_) | Phase::Failed(_) => 0,
            Phase::Matching { .. } => 1,
            Phase::Review | Phase::Creating => 2,
            Phase::Created => 3,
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
    /// Oluşturulan liste (sonuç ekranı ve "kalanları ekle").
    pub created: Option<CreatedList>,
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
            created: None,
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
                            rev.stopped = Some(t("yeniden deneme sonucu uyuşmadı").into());
                        }
                    }
                    Err(ImportError::Cancelled) => {}
                    Err(e) => {
                        rev.stopped = Some(
                            error_text(&e, &self.url, stage)
                                .unwrap_or_else(|| t("yeniden deneme durdu").into()),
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
        } else if self.leave_append() {
            Phase::Created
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
        self.phase = if self.leave_append() {
            Phase::Created
        } else {
            self.back_to_source()
        };
    }

    /// Ekleme akışı bırakıldı: başka bir listenin şarkıları bu listeye eklenmesin.
    /// `true`: sonuç ekranına dönülür.
    fn leave_append(&mut self) -> bool {
        match self.created.as_mut() {
            Some(c) if c.appending => {
                c.appending = false;
                self.source = None;
                self.pasted = None;
                self.url.clear();
                self.shown.clear();
                true
            }
            _ => false,
        }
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

    /// Pano açılışı için girdi hazırlar: kaynak kartı hazır, eşleştirme düğmeyle başlar.
    /// Ağa gitmez. Dönen `true`: şarkı bağlantısı var.
    pub fn prefill_clipboard(&mut self, input: ImportInput) -> bool {
        self.reset();
        if input.pasted.as_ref().is_none_or(|t| t.ids.is_empty()) {
            return false;
        }
        let count = input.pasted.as_ref().map_or(0, |t| t.ids.len() as u32);
        self.set_input(input);
        if let Some(seq) = self.begin_inspect() {
            self.inspect_done(
                seq,
                Ok(ImportSource {
                    kind: SourceKind::SpotifyTracks,
                    title: flowy_import::PASTED_TITLE.into(),
                    owner: None,
                    track_count: Some(count),
                }),
            );
        }
        true
    }

    /// Liste oluşturuldu: sonuç ekranına geçilir.
    pub fn finish_create(&mut self, created: CreatedList) {
        self.created = Some(created);
        self.review = None;
        self.phase = Phase::Created;
    }

    /// "Kalanları kopyala" basıldı: kopya bekleniyor.
    pub fn append_wait(&mut self) -> bool {
        match (&self.phase, &mut self.created) {
            (Phase::Created, Some(c)) if c.can_append() => {
                c.waiting = true;
                true
            }
            _ => false,
        }
    }

    pub fn append_waiting(&self) -> bool {
        self.phase == Phase::Created && self.created.as_ref().is_some_and(|c| c.waiting)
    }

    pub fn is_appending(&self) -> bool {
        self.created.as_ref().is_some_and(|c| c.appending)
    }

    /// Kopyalanan bağlantılar geldi: bilinenler atlanır, kalan varsa eşleştirmeye hazır
    /// (`true`), yoksa sonuç ekranı sayıları gösterir (`false`).
    pub fn append_prepare(&mut self, links: &TrackLinks) -> bool {
        let Some(c) = self.created.as_mut() else {
            return false;
        };
        let (rest, skipped) = c.known.filter_links(links);
        c.waiting = false;
        c.notice = None;
        c.pre_skipped = skipped;
        if rest.ids.is_empty() {
            c.result = Some(AppendResult { added: 0, skipped });
            return false;
        }
        c.appending = true;
        self.review = None;
        self.phase = Phase::Empty;
        self.source = None;
        let input = ImportInput {
            text: canonical_tracks(&rest),
            pasted: Some(rest),
        };
        let count = input.pasted.as_ref().map_or(0, |t| t.ids.len() as u32);
        self.set_input(input);
        if let Some(seq) = self.begin_inspect() {
            self.inspect_done(
                seq,
                Ok(ImportSource {
                    kind: SourceKind::SpotifyTracks,
                    title: flowy_import::PASTED_TITLE.into(),
                    owner: None,
                    track_count: Some(count),
                }),
            );
        }
        true
    }

    /// Ekleme bitti: sonuç ekranına dönülür.
    pub fn finish_append(&mut self, plan: AppendPlan) {
        if let Some(c) = self.created.as_mut() {
            c.appending = false;
            c.known = plan.known;
            c.result = Some(AppendResult {
                added: plan.to_add.len(),
                skipped: c.pre_skipped + plan.skipped,
            });
        }
        self.review = None;
        self.phase = Phase::Created;
    }

    /// Paylaşım dosyası okundu: şarkılar doğrudan gözden geçirmeye gelir (eşleştirme yok).
    pub fn show_share(&mut self, result: ImportResult) {
        self.review = Some(Review::new(result));
        self.phase = Phase::Review;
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

// --- Oluşturulan listeye ekleme (Spotify 100 şarkı sınırından sonra) ---

/// Aynı şarkıyı ayırt eden anahtar: normalleştirilmiş ad + ilk sanatçı.
pub fn track_key(title: &str, artist: &str) -> String {
    format!(
        "{}\u{1}{}",
        flowy_import::matching::normalize(title),
        flowy_import::matching::normalize(artist)
    )
}

fn source_key(s: &flowy_import::SourceTrack) -> String {
    track_key(&s.title, s.artists.first().map_or("", String::as_str))
}

fn list_track_key(t: &Track) -> String {
    track_key(&t.title, t.artists.first().map_or("", |a| a.name.as_str()))
}

/// Listeye zaten girmiş şarkılar: Spotify kimlikleri ve ad+sanatçı anahtarları.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    ids: std::collections::HashSet<String>,
    keys: std::collections::HashSet<String>,
    unidentified_keys: std::collections::HashSet<String>,
}

impl Known {
    pub fn from_pairs(pairs: &[(flowy_import::SourceTrack, Track)]) -> Known {
        let mut k = Known::default();
        for (s, t) in pairs {
            k.record(s, t);
        }
        k
    }

    fn record(&mut self, source: &flowy_import::SourceTrack, track: &Track) {
        let keys = [source_key(source), list_track_key(track)];
        if let Some(id) = &source.spotify_id {
            self.ids.insert(id.clone());
        } else {
            self.unidentified_keys.extend(keys.iter().cloned());
        }
        self.keys.extend(keys);
    }

    /// Kopyalanan bağlantılardan bilinen kimlikleri çıkarır; (kalan, atlanan sayısı).
    pub fn filter_links(&self, links: &TrackLinks) -> (TrackLinks, usize) {
        let mut out = links.clone();
        out.ids.retain(|id| !self.ids.contains(id));
        let skipped = links.ids.len() - out.ids.len();
        (out, skipped)
    }
}

/// Ekleme planı: eklenecekler ve atlanan tekrarlar.
#[derive(Debug, Clone, PartialEq)]
pub struct AppendPlan {
    pub to_add: Vec<Track>,
    pub skipped: usize,
    known: Known,
}

/// Daha önce listeye girmiş şarkıyı atlar. Karşılaştırma seçilen YouTube sürümüne
/// göredir: aynı kaynak şarkının iki farklı sürümü de eklenir; yalnız aynı sürümün
/// (provider + kimlik) grup içinde tekrarı elenir. Spotify kimliği bilinen şarkı kimlikle
/// ayrılır. Taraflardan birinin Spotify kimliği yoksa ad + sanatçı anahtarı kullanılır.
pub fn plan_append(
    known: &Known,
    existing: &[Track],
    pairs: &[(flowy_import::SourceTrack, Track)],
) -> AppendPlan {
    let mut keys = known.keys.clone();
    keys.extend(existing.iter().map(list_track_key));
    let mut yt: std::collections::HashSet<(String, String)> = existing
        .iter()
        .map(|t| (t.provider.clone(), t.id.clone()))
        .collect();
    let mut plan = AppendPlan {
        to_add: vec![],
        skipped: 0,
        known: known.clone(),
    };
    for (s, t) in pairs {
        let by_id = s
            .spotify_id
            .as_ref()
            .is_some_and(|id| known.ids.contains(id));
        let fallback = if s.spotify_id.is_none() || known.ids.is_empty() {
            &keys
        } else {
            &known.unidentified_keys
        };
        let by_name = fallback.contains(&source_key(s)) || fallback.contains(&list_track_key(t));
        let same_version = yt.contains(&(t.provider.clone(), t.id.clone()));
        if by_id || by_name || same_version {
            plan.skipped += 1;
            continue;
        }
        yt.insert((t.provider.clone(), t.id.clone()));
        plan.to_add.push(t.clone());
        plan.known.record(s, t);
    }
    plan
}

/// Kopyalanan metinde şarkı bağlantısı yoktu (yalnız podcast bölümü).
pub const NO_TRACKS_COPIED: &str = "Kopyalanan metinde şarkı bağlantısı yoktu (yalnız podcast bölümleri). Spotify’da şarkı listesini açıp Ctrl+A, Ctrl+C yap ve düğmeye yeniden bas.";

/// Ekleme bittiğinde gösterilen sayılar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendResult {
    pub added: usize,
    pub skipped: usize,
}

/// Az önce oluşturulan liste ve "kalanları ekle" durumu.
#[derive(Debug, Clone)]
pub struct CreatedList {
    pub id: i64,
    pub name: String,
    pub added: usize,
    pub known: Known,
    /// Sınıra takıldı: "Kalanları Spotify'dan kopyala" sunulur.
    pub offer: bool,
    /// Kullanıcı düğmeye bastı; kopya bekleniyor.
    pub waiting: bool,
    /// Kopyalanan şarkılar eşleştiriliyor / gözden geçiriliyor.
    pub appending: bool,
    /// Son kopyada şarkı bulunamadıysa sabit bilgi metni.
    pub notice: Option<&'static str>,
    /// Bilinen kimlik olduğu için baştan atlananlar.
    pub pre_skipped: usize,
    pub result: Option<AppendResult>,
}

impl CreatedList {
    pub fn new(id: i64, name: String, added: usize, known: Known, offer: bool) -> Self {
        CreatedList {
            id,
            name,
            added,
            known,
            offer,
            waiting: false,
            appending: false,
            notice: None,
            pre_skipped: 0,
            result: None,
        }
    }

    fn can_append(&self) -> bool {
        self.offer && !self.appending
    }

    /// (başlık, açıklama) metni.
    pub fn text(&self) -> (String, String) {
        let title = tf("“{name}” listesi oluşturuldu", &[("name", &self.name)]);
        let body = match self.result {
            Some(r) => tf(
                "{added} şarkı eklendi, {skipped} şarkı zaten listede olduğu için atlandı.",
                &[("added", &r.added), ("skipped", &r.skipped)],
            ),
            None if self.offer => tn(
                "{n} şarkı eklendi. Spotify bağlantısı en fazla 100 şarkı veriyor; listenin kalanı eklenemedi. Kalanları Spotify’dan kopyalarsan aynı listeye eklenir, zaten olanlar atlanır.",
                self.added,
            ),
            None => tn("{n} şarkı eklendi.", self.added),
        };
        let body = match self.notice {
            Some(n) => format!("{body}\n\n{}", t(n)),
            _ => body,
        };
        (title, body)
    }
}

/// Pano içeriği şu an kabul edilebilir mi (sessizce ezilmesin).
pub fn clipboard_allowed(open: bool, step: i32, typed: bool, append_waiting: bool) -> bool {
    if !open {
        return true;
    }
    match step {
        0 => !typed,
        3 => append_waiting,
        _ => false,
    }
}

// --- Önizleme ---

/// Önizleme düğmesine basınca yapılacak iş.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewAction {
    /// Bu adayı baştan çal (başka adaya geçiş ya da biten önizlemeyi yeniden başlatma).
    Start,
    /// Çalan önizlemeyi duraklat.
    Pause,
    /// Duraklatılmış önizlemeyi sürdür.
    Resume,
}

/// Hangi (şarkı, aday) önizleniyor ve oynatıcı çalıyor mu. Saf; test edilir.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PreviewTracker {
    current: Option<(i32, i32)>,
    playing: bool,
    stopped: bool,
}

impl PreviewTracker {
    pub fn click(&mut self, item: i32, cand: i32) -> PreviewAction {
        if self.current != Some((item, cand)) || self.stopped {
            *self = PreviewTracker {
                current: Some((item, cand)),
                playing: true,
                stopped: false,
            };
            PreviewAction::Start
        } else if self.playing {
            self.playing = false;
            PreviewAction::Pause
        } else {
            self.playing = true;
            PreviewAction::Resume
        }
    }

    /// Oynatıcı durumu geldi (yalnız bir önizleme varken anlamlı).
    pub fn player(&mut self, playing: bool, stopped: bool) {
        if self.current.is_some() {
            self.playing = playing;
            self.stopped = stopped;
        }
    }

    pub fn clear(&mut self) {
        *self = PreviewTracker::default();
    }

    /// Arayüz değerleri: (şarkı, aday, çalıyor); önizleme yoksa (-1, -1, false).
    pub fn view(&self) -> (i32, i32, bool) {
        match self.current {
            Some((i, c)) => (i, c, self.playing),
            None => (-1, -1, false),
        }
    }
}

// --- Arayüz denetleyicisi ---

/// Sonuç satırı arayüz modeli.
fn candidate_vm(t: &Track) -> ImportCandidate {
    ImportCandidate {
        selected: false,
        title: ui_text(&t.title),
        artist: ui_text(&t.artist_line()),
        duration: t.duration_ms.map(format_ms).unwrap_or_default(),
        art: Image::default(),
        art_url: row_art_url(t),
    }
}

fn row_vm(r: &Review, i: usize) -> ImportRow {
    let it = &r.items[i];
    let matched = group_of(&it.outcome) == Group::Matched;
    let cands: Vec<ImportCandidate> = candidates(&it.outcome)
        .into_iter()
        .enumerate()
        .map(|(c, t)| {
            let mut vm = candidate_vm(t);
            vm.selected = if matched { c == 0 } else { r.picks[i].has(c) };
            vm
        })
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
    export_lists: Vec<ListEntry>,
    export_pick: usize,
    /// Dosyadan okunan listelerin türü (Spotify verisi, CSV, XML, M3U, metin).
    export_kind: SourceKind,
    /// Okunan dosyadaki uyarılar (çevrilmiş, satır satır).
    file_notes: String,
    /// Kayıtlı yarım kalan listeler (en son çalışılan sıra önce).
    drafts: Vec<DraftCard>,
    /// Dosyadan aktarmanın oturum durumu: liste seçimi, sıra ve çalışan liste.
    run: FileRun,
    /// Gözden geçirme kararlarını kısa bir bekleyişten sonra taslağa yazar.
    review_timer: slint::Timer,
    export_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Bir önizleme çalındı: sonuçlardan ayrılınca kullanıcının kuyruğu geri yüklenir.
    previewing: bool,
    /// Eşleştirmede ad alanına yazılan kaynak adı; kullanıcı değiştirdiyse yeniden yazılmaz.
    auto_name: SharedString,
    preview: PreviewTracker,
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

#[cfg(target_os = "linux")]
pub fn open_file(path: &std::path::Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    if !matches!(
        ext.to_ascii_lowercase().as_str(),
        "csv" | "tsv" | "txt" | "xml" | "m3u" | "m3u8" | "zip" | "json" | "flowy-share"
    ) {
        return false;
    }
    with_ctl(|ctl| ctl.open_external(path.to_path_buf()));
    true
}

/// Bağlantıyı (varsa) doldurup aktarma penceresini açar.
pub fn show(url: &str) {
    show_input(ImportInput::from_text(url));
}

/// Paletten: ayrıştırılmış girdiyle açar (özet korunur).
pub fn show_input(input: ImportInput) {
    with_ctl(|c| c.show(input));
}

/// Pano içeriği şu an pencereye alınabilir mi (yazılmış girdi ya da sonuçlar ezilmesin).
pub fn clipboard_acceptable(ui: &AppWindow) -> bool {
    let s = ui.global::<ImportState>();
    let typed = !s.get_text().is_empty() && !s.get_spotify_copied();
    let mut waiting = false;
    CTL.with(|c| {
        if let Ok(c) = c.try_borrow()
            && let Some(c) = c.as_ref()
        {
            waiting = c.flow.append_waiting();
        }
    });
    clipboard_allowed(s.get_open(), s.get_step(), typed, waiting)
}

/// Yapıştırılan şarkılardan kurulan listenin varsayılan adı: "Spotify’dan aktarılan — 12.12.2026".
pub fn pasted_list_name(day: u32, month: u32, year: i32) -> String {
    let date = format!("{day:02}.{month:02}.{year}");
    tf("Spotify’dan aktarılan — {date}", &[("date", &date)])
}

/// Kaynak değişince yazılı ad korunur mu: boş ya da yapıştırma varsayılanıysa hayır
/// (kullanıcının kendi yazdığı ad korunur).
pub fn keeps_name_on_new_source(name: &str, paste_default: &str) -> bool {
    !name.trim().is_empty() && name != paste_default
}

fn pasted_default_name() -> SharedString {
    let (d, m, y) = super::controller::today();
    pasted_list_name(d, m, y).into()
}

pub fn show_clipboard(request: ClipboardImport, name: &str) {
    with_ctl(|c| c.show_clipboard(request, name));
}

/// Oynatıcı durumu değişti (köprü): önizleme düğmelerinin simgesi eşitlenir.
pub fn player_state(playing: bool, stopped: bool) {
    with_ctl(|c| {
        if c.previewing {
            c.preview.player(playing, stopped);
            c.render_preview();
        }
    });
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
            export_lists: Vec::new(),
            export_pick: 0,
            export_kind: SourceKind::SpotifyExport,
            file_notes: String::new(),
            drafts: Vec::new(),
            run: FileRun::default(),
            review_timer: slint::Timer::default(),
            export_cancel: None,
            previewing: false,
            auto_name: SharedString::new(),
            preview: PreviewTracker::default(),
        })
    });
    let s = ui.global::<ImportState>();
    s.on_show(|u| show(&u));
    s.on_close(|| with_ctl(|c| c.close()));
    s.on_edited(|t| with_ctl(|c| c.edited(&t)));
    s.on_pick_export(|| with_ctl(|c| c.pick_export()));
    s.on_select_export(|i| with_ctl(|c| c.select_export(i as usize)));
    s.on_toggle_export(|i| with_ctl(|c| c.toggle_export(i as usize)));
    s.on_select_all_export(|| with_ctl(|c| c.select_all_export()));
    s.on_leave_file(|| with_ctl(|c| c.leave_file()));
    s.on_skip_list(|| with_ctl(|c| c.skip_list()));
    s.on_ask_close(|| with_ctl(|c| c.ask_close()));
    s.on_name_edited(|_| with_ctl(|c| c.schedule_review_save()));
    s.on_pick_share(|| with_ctl(|c| c.pick_share()));
    s.on_pick_file(|| with_ctl(|c| c.pick_file()));
    s.on_read_list_text(|t| with_ctl(|c| c.read_list_text(&t)));
    s.on_resume_draft(|| with_ctl(|c| c.resume_draft()));
    s.on_discard_draft(|all| with_ctl(|c| c.discard_draft(all)));
    s.on_play_share(|| with_ctl(|c| c.play_share()));
    s.on_submit(|| with_ctl(|c| c.submit()));
    s.on_cancel(|| with_ctl(|c| c.cancel()));
    s.on_restart(|| with_ctl(|c| c.restart()));
    s.on_retry_failed(|| with_ctl(|c| c.retry_failed()));
    s.on_pick(|row, cand| with_ctl(|c| c.pick(row, cand)));
    s.on_accept_all(|| with_ctl(|c| c.accept_all()));
    s.on_preview(|row, cand| with_ctl(|c| c.preview(row, cand)));
    s.on_create(|name| with_ctl(|c| c.create(&name)));
    s.on_append_start(|| with_ctl(|c| c.append_start()));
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

    fn open(&mut self, from_clipboard: bool) -> Option<AppWindow> {
        let ui = self.ui()?;
        let s = ui.global::<ImportState>();
        ui.global::<AppState>().set_queue_open(false);
        if !s.get_open() {
            self.flow.reset();
            s.set_text(SharedString::new());
            s.set_name(SharedString::new());
            self.auto_name = SharedString::new();
            s.set_tab(0);
            s.set_confirm_close(false);
            s.set_open(true);
            s.set_appending(false);
            self.refresh_drafts();
            // Dinleme yalnız kullanıcı "Başlat" / "Kopyalamayı bekle" dediğinde açılır;
            // pencere açılışı yalnız algılamayı tazeler.
            if !from_clipboard {
                s.invoke_spotify_dialog(true);
            }
        }
        s.set_focus_seq(s.get_focus_seq() + 1);
        Some(ui)
    }

    fn show(&mut self, input: ImportInput) {
        let Some(ui) = self.open(false) else { return };
        let s = ui.global::<ImportState>();
        if !input.text.is_empty() && self.flow.phase.step() == 0 {
            self.clear_export();
            s.set_spotify_copied(false);
            s.set_spotify_episodes(0);
            s.set_text(input.text.as_str().into());
            if self.flow.set_input(input) == UrlChange::Link {
                self.compact_field();
                self.inspect();
            }
        }
        self.render();
    }

    fn show_clipboard(&mut self, request: ClipboardImport, name: &str) {
        if self.flow.append_waiting() {
            self.append_clipboard(request);
            return;
        }
        if self.flow.phase.step() != 0 {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        self.inspect_timer.stop();
        s.set_text(SharedString::new());
        self.clear_export();
        let episodes = request.episodes;
        self.open(true);
        let has_tracks = self.flow.prefill_clipboard(request.input);
        s.set_spotify_copied(true);
        s.set_spotify_episodes(episodes as i32);
        s.set_name(name.into());
        self.auto_name = SharedString::new();
        if has_tracks {
            self.compact_field();
        }
        self.render();
    }

    /// "Kalanları Spotify'dan kopyala": kopya beklenir (açık kullanıcı eylemi).
    fn append_start(&mut self) {
        if !self.flow.append_wait() {
            return;
        }
        if let Some(ui) = self.ui() {
            ui.global::<ImportState>().invoke_spotify_start();
        }
        self.render();
    }

    /// Kopyalanan kalan şarkılar listeye eklenmek üzere eşleştirilir.
    fn append_clipboard(&mut self, request: ClipboardImport) {
        let Some(links) = request.input.pasted else {
            // Yalnız podcast bölümü kopyalandı: eklenecek şarkı yok.
            if let Some(c) = self.flow.created.as_mut() {
                // Teklif açık kalır: yanlış kopya yüzünden yeniden denemek engellenmez.
                c.waiting = false;
                c.notice = Some(NO_TRACKS_COPIED);
            }
            self.render();
            return;
        };
        if self.flow.append_prepare(&links) {
            self.start_match();
        } else {
            self.render();
        }
    }

    /// Liste oluşturuldu. Spotify sınırına takıldıysa sonuç ekranı kalanları sunar.
    fn created(&mut self, created: CreatedList) {
        self.mark_current_done(true);
        if !self.run.queue.is_empty() {
            self.advance_batch();
            return;
        }
        if created.offer {
            self.end_preview();
            self.flow.finish_create(created);
            self.render();
        } else {
            self.flow.phase = Phase::Review;
            self.close();
        }
    }

    /// Kalan şarkıları listeye ekler; tekrarlar atlanır.
    fn append_to_list(&mut self) {
        let (Some(rev), Some(c)) = (self.flow.review.as_ref(), self.flow.created.as_ref()) else {
            return;
        };
        if rev.final_count() == 0 {
            return;
        }
        let (id, known, rev) = (c.id, c.known.clone(), rev.clone());
        if !self.flow.begin_create() {
            return;
        }
        self.render();
        let guard = CreateGuard { armed: true };
        with_pages(move |p| {
            p.store_job(move |st| {
                let pairs = rev.final_pairs();
                // Paylaşım dosyasındaki ad/sanatçı bir arkadaştan gelir, eşleşme sonucu
                // değildir: global eşleşme kayıtlarına (Şarkı ayrıntıları) yazılmaz.
                let matches = recorded_matches(Some(rev.kind), &pairs);
                let existing = st.playlist_tracks(id).unwrap_or_default();
                let plan = plan_append(&known, &existing, &pairs);
                let done = if plan.to_add.is_empty() {
                    Ok(())
                } else {
                    st.add_to_playlist(id, &plan.to_add)
                };
                match done {
                    Ok(()) => {
                        guard.disarm();
                        let _ = st.record_import_matches(&matches);
                        post_ctl(move |c| {
                            c.end_preview();
                            c.flow.finish_append(plan);
                            if let Some(ui) = c.ui() {
                                clear_rows(&ui.global::<ImportState>());
                            }
                            c.render();
                        });
                        post_pages(move |p| p.refresh_playlist_after_edit(id));
                    }
                    Err(e) => {
                        crate::warn(format!("kalan şarkılar eklenemedi: {e:#}"));
                    }
                }
            })
        });
    }

    fn clear_export(&mut self) {
        if let Some(cancel) = self.export_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.leave_files();
        self.export_kind = SourceKind::SpotifyExport;
        self.file_notes.clear();
    }

    /// "Dosyadan aktar": ZIP/JSON (Spotify verisi), CSV, XML, M3U, metin ve paylaşım dosyası.
    fn pick_export(&mut self) {
        self.pick_file();
    }

    /// "Arkadaşından gelen dosyayı aç": dosya yalnız yerelde okunur (boyut ve biçim
    /// sınırlı, arka planda); önizleme hiçbir ağ isteği yapmaz.
    fn pick_share(&mut self) {
        use flowy_import::share_file::ShareFile;
        let Some(ui) = self.ui() else { return };
        if self.flow.phase.step() != 0 || self.flow.phase == Phase::Inspecting {
            return;
        }
        self.clear_export();
        self.inspect_timer.stop();
        self.flow.reset();
        self.flow.seq += 1;
        let seq = self.flow.seq;
        self.flow.phase = Phase::Inspecting;
        ui.global::<ImportState>().set_text(SharedString::new());
        let opened = crate::window::pick_file(
            ui.window(),
            t("Paylaşım dosyasını seç"),
            t("Flowy paylaşım dosyası (*.flowy-share)"),
            "*.flowy-share",
            move |path| {
                let result = path.map(|p| ShareFile::read(&p));
                post_ctl(move |c| c.share_loaded(seq, result));
            },
        );
        if !opened {
            self.flow.phase = Phase::Failed(t("Dosya seçici açılamadı.").into());
        }
        self.render();
    }

    fn share_loaded(
        &mut self,
        seq: u64,
        result: Option<
            Result<flowy_import::share_file::ShareFile, flowy_import::share_file::ShareError>,
        >,
    ) {
        if self.flow.seq != seq || self.flow.phase != Phase::Inspecting {
            return;
        }
        match result {
            None => self.flow.phase = Phase::Empty,
            Some(Err(e)) => self.flow.phase = Phase::Failed(super::share_file::error_text(&e)),
            Some(Ok(file)) => {
                self.flow.show_share(file.to_import_result());
                if let (Some(ui), Some(rev)) = (self.ui(), &self.flow.review) {
                    let s = ui.global::<ImportState>();
                    let title = if rev.title.trim().is_empty() {
                        ui_text(t("Arkadaşımdan gelen liste"))
                    } else {
                        ui_text(&rev.title)
                    };
                    s.set_name(title.clone());
                    self.auto_name = title;
                    s.set_tab(0);
                    set_rows(&s, rev);
                }
            }
        }
        self.render();
    }

    /// "Çal": listeyi kaydetmeden çalar (kapak adresleri bu noktada eklenir).
    fn play_share(&mut self) {
        if self.flow.phase != Phase::Review {
            return;
        }
        let Some(rev) = self
            .flow
            .review
            .as_ref()
            .filter(|r| r.kind == SourceKind::ShareFile)
        else {
            return;
        };
        let mut tracks = rev.final_tracks();
        if tracks.is_empty() {
            return;
        }
        tracks
            .iter_mut()
            .for_each(flowy_import::share_file::add_cover);
        self.end_preview();
        with_pages(move |p| p.play_imported(tracks));
        self.close();
    }

    fn select_export(&mut self, index: usize) {
        let Some(list) = self.export_lists.get(index) else {
            return;
        };
        self.export_pick = index;
        let source = ImportSource {
            kind: self.export_kind,
            title: list.name.clone(),
            owner: None,
            track_count: u32::try_from(list.count).ok(),
        };
        self.flow.phase = Phase::Inspected(source.clone());
        self.flow.source = Some(source);
        if let Some(ui) = self.ui() {
            let s = ui.global::<ImportState>();
            let title = ui_text(&list.name);
            if s.get_name().trim().is_empty() || s.get_name() == self.auto_name {
                s.set_name(title.clone());
            }
            self.auto_name = title;
        }
        self.render();
    }

    fn close(&mut self) {
        if self.flow.phase == Phase::Creating {
            return;
        }
        if self.flow.phase == Phase::Review {
            // Kararlar ve ad, dosya aktarmasının taslağında kalır.
            self.save_review_state();
        }
        self.abort_running();
        self.clear_export();
        self.inspect_timer.stop();
        self.review_timer.stop();
        self.flow.reset();
        self.end_preview();
        self.auto_name = SharedString::new();
        if let Some(ui) = self.ui() {
            let s = ui.global::<ImportState>();
            s.set_open(false);
            s.invoke_spotify_dialog(false);
            s.set_spotify_copied(false);
            s.set_spotify_episodes(0);
            s.set_confirm_close(false);
            s.set_share_file(false);
            s.set_list_open(false);
            s.set_list_text(SharedString::new());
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
        self.preview.clear();
        self.render_preview();
    }

    fn render_preview(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        let (item, cand, playing) = self.preview.view();
        s.set_previewing_item(item);
        s.set_previewing_cand(cand);
        s.set_previewing_playing(playing);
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
        if change != UrlChange::Unchanged {
            self.clear_export();
        }
        if change != UrlChange::Unchanged
            && let Some(ui) = self.ui()
        {
            let s = ui.global::<ImportState>();
            if s.get_spotify_copied() {
                s.set_spotify_copied(false);
                s.set_spotify_episodes(0);
                s.set_name(SharedString::new());
            } else if !keeps_name_on_new_source(&s.get_name(), &pasted_default_name()) {
                // Yapıştırılan şarkıların tarihli adı başka bir kaynağa (ör. liste bağlantısı)
                // taşınmaz: eşleştirme başlarken kaynağın kendi adı gelir.
                s.set_name(SharedString::new());
            }
        }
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
            let state = ui.global::<ImportState>();
            let t = state.get_text();
            self.flow.set_url(&t);
        }
        // Eşleştirme hatasından sonra kaynak hâlâ geçerliyse doğrudan yeniden dener.
        if self.flow.retry_source() {
            // Çoklu aktarma hiç başlayamadıysa seçili listelerin hepsiyle başlanır.
            if self.run.queue.is_empty() && self.run.selected().len() > 1 {
                self.begin_files();
            } else {
                self.start_match();
            }
            return;
        }
        match &self.flow.phase {
            Phase::Inspected(src) if src.kind.is_file_list() => self.begin_files(),
            // Dosya açık ama hiçbir liste seçili değil.
            Phase::Empty if !self.export_lists.is_empty() => {}
            Phase::Inspected(_) => {
                self.start_match();
            }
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

    /// Ağ istemcisi ve aktarıcı; biri yoksa eşleştirme başlayamaz.
    fn client(&mut self) -> Option<(Meta, Importer)> {
        let m = meta()?;
        let i = self.importer(&m)?;
        Some((m, i))
    }

    /// Dönen `false`: başlamadı ve depoya hiçbir şey yazılmadı.
    fn start_match(&mut self) -> bool {
        let Some(seq) = self.flow.begin_match() else {
            return false;
        };
        let client = self.client();
        // Testte ağ yoktur: `tests::ONLINE` istemci varmış gibi iş gönderilen yere kadar yürütür.
        #[cfg(test)]
        let ready = client.is_some() || files::tests::ONLINE.get();
        #[cfg(not(test))]
        let ready = client.is_some();
        if !ready {
            self.flow
                .match_done(seq, Err(ImportError::Network(String::new())));
            self.render();
            return false;
        }
        let url = self.flow.url.clone();
        let mut typed_name = None;
        if let Some(ui) = self.ui() {
            let s = ui.global::<ImportState>();
            s.invoke_spotify_stop();
            let title = self
                .flow
                .source
                .as_ref()
                .map(|s| s.title.clone())
                .unwrap_or_default();
            // Yapıştırılan şarkılar: kaynak adı yerine tarihli varsayılan ad.
            let title = if title == flowy_import::PASTED_TITLE {
                pasted_default_name()
            } else {
                ui_text(&title)
            };
            // Kullanıcının yazdığı ad yeniden eşleştirmede ezilmez.
            let cur = s.get_name();
            if cur.trim().is_empty() || cur == self.auto_name {
                s.set_name(title.clone());
            } else {
                typed_name = Some(cur.to_string());
            }
            self.auto_name = title;
            s.set_tab(0);
        }
        let export = self
            .flow
            .source
            .as_ref()
            .is_some_and(|s| s.kind.is_file_list())
            .then(|| self.new_session(typed_name))
            .flatten();
        if export.is_none() {
            // Bağlantıyla aktarma: önceki dosya aktarmasının taslağı bu işe bağlanmaz.
            self.run.session = None;
        }
        let export = export.map(|s| (s.open_later(), s));
        self.render();
        if let Some((meta, importer)) = client {
            Self::run_job_inner(meta, importer, seq, url, export);
        }
        true
    }

    /// Eşleştirme işini başlatır (ilk eşleştirme ve başarısızları yeniden deneme).
    fn run_job(meta: Meta, importer: Importer, seq: u64, url: String) {
        Self::run_job_inner(meta, importer, seq, url, None);
    }

    fn run_job_inner(
        meta: Meta,
        importer: Importer,
        seq: u64,
        url: String,
        export: Option<(files::OpenReply, Arc<Session>)>,
    ) {
        meta.spawn(async move {
            let (mut rx, abort, result): (
                _,
                _,
                std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send>>,
            ) = if let Some((opened, session)) = export {
                // Taslağı taslak iş parçacığı kurar (özet, JSON). O yoksa kayıtsız yürür.
                let opened = match opened.await {
                    Ok(r) => r,
                    Err(_) => {
                        let s = session.clone();
                        tokio::task::spawn_blocking(move || s.open(&files::Drafts { off: true }))
                            .await
                            .unwrap_or(Err(files::Damaged))
                    }
                };
                let Ok(files::Opened { pending, sources }) = opened else {
                    post_ctl(move |c| c.open_failed(seq));
                    return;
                };
                // Her ~%4'te bir ve iş bitince / hatada kaydedilir.
                let every = (pending.len() / 25).max(50);
                let finished = std::sync::atomic::AtomicUsize::new(0);
                let sink: flowy_import::OutcomeSink = {
                    let session = session.clone();
                    let pending = pending.clone();
                    Arc::new(move |local, outcome| {
                        let Some(&global) = pending.get(local) else {
                            return;
                        };
                        session.record(global, outcome.clone());
                        let n = finished.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        if n.is_multiple_of(every) {
                            session.save_later();
                        }
                    })
                };
                let (rx, handle) = importer.match_tracks_with(
                    sources,
                    Duration::from_secs(600),
                    flowy_import::MatchOptions {
                        either_order: session.either_order(),
                        sink: Some(sink),
                    },
                );
                let abort = handle.abort_handle();
                let result = Box::pin(async move {
                    let joined = handle.await;
                    let out = match joined {
                        Ok(Ok(batch)) => Ok(Ok(session.finish(&pending, batch))),
                        Ok(Err(e)) => Ok(Err(e)),
                        Err(e) => Err(e),
                    };
                    // Bitti ya da hata verdi: eldekiler kaydedilir (iptalde `end` kaydetti).
                    session.save_later();
                    out
                });
                (rx, abort, result)
            } else {
                let (rx, handle) = importer.import(&url);
                (rx, handle.abort_handle(), Box::pin(handle))
            };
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
            let r = match result.await {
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
        self.apply_restore();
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
            self.abandon_run();
            self.render();
        }
    }

    fn restart(&mut self) {
        if self.flow.phase != Phase::Review {
            return;
        }
        self.end_preview();
        self.save_review_state();
        self.abandon_run();
        self.flow.restart();
        if let Some(ui) = self.ui() {
            clear_rows(&ui.global::<ImportState>());
        }
        self.refresh_drafts();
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
        let changed = match cand {
            // "Hiçbiri": yeniden tıklamak kararı geri alır.
            -2 if rev.picks.get(item) == Some(&Pick::Nothing) => {
                rev.set_pick(item, Pick::Undecided)
            }
            -2 => rev.set_pick(item, Pick::Nothing),
            // Adaylar çoklu seçimdir: tıklayınca seçilir ya da seçimi kalkar.
            c if c >= 0 => rev.toggle(item, c as usize),
            _ => false,
        };
        let pick = rev.picks.get(item).cloned();
        if changed
            && let Some(ui) = self.ui()
            && let Some(pick) = pick
        {
            let s = ui.global::<ImportState>();
            update_pick(&s.get_uncertain(), item, &pick);
            self.render_counts();
            self.schedule_review_save();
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
            if let Some(rev) = &self.flow.review {
                accept_rows(&m, rev);
            }
            self.render_counts();
            self.schedule_review_save();
        }
    }

    fn preview(&mut self, item: i32, cand: i32) {
        let t = self
            .flow
            .review
            .as_ref()
            .and_then(|r| r.track(usize::try_from(item).ok()?, usize::try_from(cand).ok()?));
        let Some(t) = t else {
            return;
        };
        match self.preview.click(item, cand) {
            PreviewAction::Start => {
                self.previewing = true;
                with_pages(|p| p.preview_track(t));
            }
            PreviewAction::Pause | PreviewAction::Resume => {
                with_pages(|p| p.toggle_preview_play());
            }
        }
        self.render_preview();
    }

    fn create(&mut self, name: &str) {
        if self.flow.is_appending() {
            self.append_to_list();
            return;
        }
        let Some(name) = super::library::clean_name(name) else {
            if let Some(ui) = self.ui() {
                ui.global::<ImportState>()
                    .set_create_error(t("Listeye bir ad ver.").into());
            }
            return;
        };
        let Some(rev) = self.flow.review.clone().filter(|r| r.final_count() > 0) else {
            return;
        };
        // Bekleyen kararlar da yazılsın: liste oluşturulamazsa taslakta kalırlar (oluşursa
        // çalışma kapanır, bu kayıt yok sayılır).
        self.save_review_state();
        if !self.flow.begin_create() {
            return;
        }
        self.render();
        let session = self.run.session.clone().filter(|_| rev.kind.is_file_list());
        // Sırada başka liste varsa her liste kendi sayfasını açmaz.
        let navigate = self.run.queue.is_empty();
        // İş çalışmadan düşerse (gönderilemedi, panik) koruma hatayı gösterir.
        let guard = CreateGuard { armed: true };
        with_pages(move |p| {
            p.store_job(move |st| {
                // Eşleşme puanları ve kayıt burada, arayüz iş parçacığının dışında hesaplanır.
                let Some(plan) = create_plan(&rev) else {
                    return;
                };
                let n = plan.tracks.len();
                let res = persist_session_import(st, &name, &plan, session.as_deref());
                match res {
                    Ok(id) => {
                        guard.disarm();
                        let made = CreatedList::new(id, name.clone(), n, plan.known, plan.offer);
                        post_ctl(move |c| c.created(made));
                        post_pages(move |p| {
                            if navigate {
                                p.open_created_playlist(id, &name, n);
                            } else {
                                // Ara liste: sayfa açılmaz ama kenar çubuğunda görünür.
                                p.reload_library_and_sidebar();
                            }
                        });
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
                .set_create_error(t(CREATE_FAILED).into());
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
        s.set_n_final(r.final_count() as i32);
        s.set_create_hint(create_hint(r).into());
    }

    fn render(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        let f = &self.flow;
        s.set_export_lists(ModelRc::new(VecModel::from(
            self.export_lists
                .iter()
                .map(|list| ui_text(&list.name))
                .collect::<Vec<_>>(),
        )));
        s.set_export_pick(self.export_pick as i32);
        s.set_step(f.phase.step());
        s.set_share_file(
            f.phase.step() >= 2
                && f.review
                    .as_ref()
                    .is_some_and(|r| r.kind == SourceKind::ShareFile),
        );
        s.set_inspecting(f.phase == Phase::Inspecting);
        s.set_creating(f.phase == Phase::Creating);
        s.set_message(match &f.phase {
            Phase::Failed(m) => m.as_str().into(),
            _ => SharedString::new(),
        });
        s.set_retry(matches!(f.phase, Phase::Failed(_)) && f.source.is_some());
        // Yapıştırılan Spotify şarkıları: liste adı eşleştirmeden önce sorulur (tarihli
        // varsayılan, düzenlenebilir). Pano yolu (`spotify-copied`) kendi ad alanını gösterir.
        let ask_name = f.phase.step() == 0
            && !f.is_appending()
            && f.pasted.is_some()
            && f.shown_source()
                .is_some_and(|src| src.kind == SourceKind::SpotifyTracks);
        s.set_ask_name(ask_name);
        if ask_name && s.get_name().trim().is_empty() {
            s.set_name(pasted_default_name());
        }
        match f.shown_source() {
            Some(src) => {
                s.set_has_source(true);
                s.set_src_title(ui_text(&src.title));
                s.set_src_kind(kind_label(src.kind).into());
                s.set_src_spotify(is_spotify(src.kind) || src.kind.is_file_list());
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
                            t(SPOTIFY_CAP_WARNING).into()
                        } else if src.kind.is_file_list() {
                            ui_text(&self.file_notes)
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
        match &f.created {
            Some(c) => {
                let (title, body) = c.text();
                s.set_created_title(ui_text(&title));
                s.set_created_body(ui_text(&body));
                s.set_created_offer(c.can_append());
                s.set_created_waiting(c.waiting);
                s.set_appending(c.appending);
            }
            None => {
                s.set_created_offer(false);
                s.set_created_waiting(false);
                s.set_appending(false);
            }
        }
        self.render_drafts();
        self.render_files();
        self.render_progress();
        if let Some(r) = &f.review {
            s.set_notes(ui_text(&r.notes().join("\n")));
            let label = self.batch_label();
            s.set_list_title(ui_text(&if label.is_empty() {
                r.title.clone()
            } else {
                format!("{label} · {}", r.title)
            }));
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

/// Satırın karar kodunu ve adaylarının seçili işaretini yerinde günceller (küçük
/// resimler korunur). Satırlar kaynak sırasındadır: ikili arama yeter.
fn update_pick(m: &ModelRc<ImportRow>, item: usize, pick: &Pick) {
    let (mut lo, mut hi) = (0, m.row_count());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let Some(r) = m.row_data(mid) else { return };
        match r.index.cmp(&(item as i32)) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return set_row_pick(m, mid, r, pick),
        }
    }
}

/// Karar bekleyen satırlara `rev` içindeki kararı yazar; her satır bir kez okunur.
fn accept_rows(m: &ModelRc<ImportRow>, rev: &Review) {
    for i in 0..m.row_count() {
        if let Some(r) = m.row_data(i)
            && r.picked == -1
            && let Some(p) = usize::try_from(r.index).ok().and_then(|x| rev.picks.get(x))
        {
            set_row_pick(m, i, r, p);
        }
    }
}

fn set_row_pick(m: &ModelRc<ImportRow>, i: usize, mut r: ImportRow, pick: &Pick) {
    r.picked = pick.code();
    for c in 0..r.cands.row_count() {
        if let Some(mut cand) = r.cands.row_data(c) {
            cand.selected = pick.has(c);
            r.cands.set_row_data(c, cand);
        }
    }
    m.set_row_data(i, r);
}

/// İçe aktarılan şarkıların eşleşme bilgisi ("Şarkı ayrıntıları"nda gösterilir): kaynak satır,
/// eşleşme puanı ve süre farkı.
/// Gözden geçirmeden listeye girecekler: şarkılar, eşleşme kayıtları, "kalanları ekle" bilgisi.
struct CreatePlan {
    known: Known,
    offer: bool,
    matches: Vec<(String, String, flowy_store::ImportMatch)>,
    tracks: Vec<Track>,
}

/// `create` ve testin ortak yolu. Paylaşım dosyasında eşleşme kaydı yoktur (ad/sanatçı bir
/// arkadaştan gelir) ve kapak adresleri burada, kaydetme onayından sonra eklenir.
fn create_plan(review: &Review) -> Option<CreatePlan> {
    let pairs = review.final_pairs();
    if pairs.is_empty() {
        return None;
    }
    let known = Known::from_pairs(&pairs);
    let offer = review.cap_warning();
    let matches = recorded_matches(Some(review.kind), &pairs);
    let mut tracks: Vec<Track> = pairs.into_iter().map(|(_, t)| t).collect();
    if review.kind == SourceKind::ShareFile {
        tracks
            .iter_mut()
            .for_each(flowy_import::share_file::add_cover);
    }
    Some(CreatePlan {
        known,
        offer,
        matches,
        tracks,
    })
}

/// Listeyi ve şarkılarını TEK işlemde yazar (hata olursa hiçbir şey kalmaz); ardından
/// (varsa) eşleşme bilgisini ekler. Eşleşme bilgisi yalnız "Şarkı ayrıntıları" içindir,
/// yazılamazsa atlanır.
fn persist_import(
    st: &flowy_store::Store,
    name: &str,
    tracks: &[Track],
    matches: &[(String, String, flowy_store::ImportMatch)],
    draft: Option<(&str, i64)>,
) -> anyhow::Result<i64> {
    // Liste ve (varsa) yarım kalan aktarma taslağının silinmesi tek işlemde: bir çökme
    // listeyi iki kez oluşturtmaz.
    let id = st.create_import_playlist(name, tracks, draft)?;
    if !matches.is_empty() {
        let _ = st.record_import_matches(matches);
    }
    Ok(id)
}

/// `create` işinin depo kısmı. Dosya aktarmasında liste bu çalışmanın numarasıyla oluşur
/// (ikinci çağrı aynı listeyi döndürür) ve çalışma bir daha taslak yazmaz.
fn persist_session_import(
    st: &flowy_store::Store,
    name: &str,
    plan: &CreatePlan,
    session: Option<&Session>,
) -> anyhow::Result<i64> {
    let draft = match session {
        Some(s) => s.for_create(st)?,
        None => None,
    };
    let draft = draft.as_ref().map(|(k, run)| (k.as_str(), *run));
    let id = persist_import(st, name, &plan.tracks, &plan.matches, draft)?;
    if let Some(s) = session {
        s.close();
    }
    Ok(id)
}

/// Kaydedilecek eşleşme bilgisi: paylaşım dosyası için hiç.
fn recorded_matches(
    kind: Option<SourceKind>,
    pairs: &[(flowy_import::SourceTrack, Track)],
) -> Vec<(String, String, flowy_store::ImportMatch)> {
    if kind == Some(SourceKind::ShareFile) {
        return Vec::new();
    }
    import_match_rows(pairs)
}

fn import_match_rows(
    pairs: &[(flowy_import::SourceTrack, Track)],
) -> Vec<(String, String, flowy_store::ImportMatch)> {
    pairs
        .iter()
        .map(|(src, t)| {
            let sc = flowy_import::matching::score(src, t);
            (
                t.provider.clone(),
                t.id.clone(),
                flowy_store::ImportMatch {
                    source_title: src.title.chars().take(200).collect(),
                    source_artists: src.artists.join(", ").chars().take(200).collect(),
                    score: sc.total.clamp(0.0, 1.0),
                    duration_gap_ms: sc.duration_gap_ms,
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_maps_only_valid_spotify_items_to_a_compact_request() {
        let track = "4aawyAB9vmqN3uQ7FjRGTy";
        let episode = "37i9dQZF1DXcBWIGoYBM5M";
        let input = format!(
            "rastgele metin https://open.spotify.com/intl-tr/track/{track}?si=private\r\nspotify:track:{track} spotify:episode:{episode} https://open.spotify.com/episode/{episode}"
        );
        let request = clipboard_import(&input).unwrap();
        assert_eq!(request.input.text, format!("spotify:track:{track}"));
        let summary = request.input.pasted.unwrap();
        assert_eq!(summary.ids, [track]);
        assert_eq!(summary.duplicates, 1);
        assert_eq!(summary.ignored, 2);
        assert_eq!(request.episodes, 1);
        let request = clipboard_import(&format!("spotify:episode:{episode}")).unwrap();
        assert_eq!(request.episodes, 1);
        assert!(request.input.text.is_empty());
        assert!(request.input.pasted.is_none());
    }

    #[test]
    fn clipboard_ignores_unrelated_or_oversize_text() {
        let id = "4aawyAB9vmqN3uQ7FjRGTy";
        for text in [
            String::new(),
            "rastgele metin".into(),
            format!("https://open.spotify.com/playlist/{id}"),
            format!("https://example.org/track/{id}"),
            format!("https://open.spotify.com.evil.example/episode/{id}"),
            format!("spotify:track:{id}{}", " ".repeat(MAX_CLIPBOARD_BYTES)),
        ] {
            assert!(clipboard_import(&text).is_none());
        }
    }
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
            spotify_id: None,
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
        assert!(r.set_pick(1, Pick::Chosen(vec![2])));
        assert_eq!(ids(&r.final_tracks()), vec!["A", "B3", "F"]);
        // Geçersiz aday ve belirsiz olmayan satır reddedilir.
        assert!(!r.set_pick(3, Pick::Chosen(vec![1])));
        assert!(!r.set_pick(3, Pick::Chosen(vec![])));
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
        assert_eq!(r.picks[1], Pick::Chosen(vec![0]));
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
        assert_eq!(Pick::Chosen(vec![1]).code(), 0);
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

    // --- Çoklu aday seçimi ---

    #[test]
    fn candidates_toggle_independently_and_never_duplicate() {
        let mut r = sample();
        // Satır 1: B1, B2, B3.
        assert!(r.toggle(1, 2));
        assert!(r.toggle(1, 0));
        assert_eq!(r.picks[1], Pick::Chosen(vec![0, 2]));
        assert!(r.picks[1].has(0) && !r.picks[1].has(1) && r.picks[1].has(2));
        // Seçimi kaldırmak diğerini bozmaz; hepsi kalkınca karar geri alınır.
        assert!(r.toggle(1, 2));
        assert_eq!(r.picks[1], Pick::Chosen(vec![0]));
        assert!(r.toggle(1, 0));
        assert_eq!(r.picks[1], Pick::Undecided);
        // Geçersiz aday ve belirsiz olmayan satır reddedilir.
        assert!(!r.toggle(1, 9));
        assert!(!r.toggle(0, 0));
        // "Hiçbiri" seçili adayları temizler; sonra yeniden seçilebilir.
        r.toggle(1, 1);
        assert!(r.set_pick(1, Pick::Nothing));
        assert!(!r.picks[1].has(1));
        assert!(r.toggle(1, 1));
        assert_eq!(r.picks[1], Pick::Chosen(vec![1]));
    }

    #[test]
    fn final_tracks_include_every_selected_candidate_in_candidate_order() {
        let mut r = sample();
        // 0 seçim: yalnız eşleşenler.
        assert_eq!(ids(&r.final_tracks()), vec!["A", "F"]);
        // 1 seçim.
        r.toggle(1, 1);
        assert_eq!(ids(&r.final_tracks()), vec!["A", "B2", "F"]);
        // 2+ seçim: tıklama sırası değil aday sırası.
        r.toggle(1, 2);
        r.toggle(1, 0);
        r.toggle(3, 0);
        assert_eq!(
            ids(&r.final_tracks()),
            vec!["A", "B1", "B2", "B3", "D1", "F"]
        );
        // Aynı sürüm iki aday olarak gelse bile bir kez girer.
        let mut dup = Review::new(result(
            vec![item("x", uncertain("X", &["X", "Y"]))],
            SourceKind::SpotifyPlaylist,
            false,
        ));
        dup.set_pick(0, Pick::Chosen(vec![0, 1, 2]));
        assert_eq!(ids(&dup.final_tracks()), vec!["X", "Y"]);
    }

    #[test]
    fn totals_count_selected_tracks() {
        let mut r = sample();
        assert_eq!(
            create_hint(&r),
            "2 şarkı eklenecek · karar vermediğin 2 şarkı eklenmeyecek."
        );
        r.toggle(1, 0);
        r.toggle(1, 1);
        r.toggle(3, 0);
        assert_eq!(r.final_tracks().len(), 5);
        assert_eq!(r.undecided(), 0);
        assert_eq!(create_hint(&r), "5 şarkı eklenecek.");
        // Bir satırın tüm seçimi kalkınca o satır yeniden "karar yok" sayılır.
        r.toggle(3, 0);
        assert_eq!(r.undecided(), 1);
    }

    #[test]
    fn rows_show_per_candidate_selection() {
        let mut r = sample();
        r.toggle(1, 1);
        r.toggle(1, 2);
        let row = row_vm(&r, 1);
        let sel: Vec<bool> = (0..row.cands.row_count())
            .map(|c| row.cands.row_data(c).unwrap().selected)
            .collect();
        assert_eq!(sel, [false, true, true]);
        // Eşleşen satırda ilk aday hep seçili görünür.
        assert!(row_vm(&r, 0).cands.row_data(0).unwrap().selected);
    }

    // --- Önizleme düğmesi ---

    #[test]
    fn preview_button_toggles_pause_and_resume() {
        let mut p = PreviewTracker::default();
        assert_eq!(p.view(), (-1, -1, false));
        assert_eq!(p.click(1, 2), PreviewAction::Start);
        assert_eq!(p.view(), (1, 2, true));
        // Çalarken tıklamak duraklatır, tekrar tıklamak sürdürür.
        assert_eq!(p.click(1, 2), PreviewAction::Pause);
        assert_eq!(p.view(), (1, 2, false));
        assert_eq!(p.click(1, 2), PreviewAction::Resume);
        assert_eq!(p.view(), (1, 2, true));
        // Oynatıcı durumu simgeyi eşitler (başka yoldan duraklatıldı).
        p.player(false, false);
        assert_eq!(p.view(), (1, 2, false));
        // Önizleme bitti (durdu): tıklamak baştan çalar.
        p.player(false, true);
        assert_eq!(p.click(1, 2), PreviewAction::Start);
        assert_eq!(p.view(), (1, 2, true));
        // Kapatınca durum temizlenir; önizleme yokken oynatıcı olayı yok sayılır.
        p.clear();
        p.player(true, false);
        assert_eq!(p.view(), (-1, -1, false));
    }

    #[test]
    fn preview_button_switches_between_candidates() {
        let mut p = PreviewTracker::default();
        assert_eq!(p.click(1, 0), PreviewAction::Start);
        p.click(1, 0); // duraklatıldı
        // Başka adaya basmak (duraklatılmış olsa bile) onu baştan çalar.
        assert_eq!(p.click(1, 1), PreviewAction::Start);
        assert_eq!(p.view(), (1, 1, true));
        assert_eq!(p.click(3, 0), PreviewAction::Start);
        assert_eq!(p.view(), (3, 0, true));
        // Eski adayın düğmesi artık çalıyor görünmez, yenisine basınca duraklar.
        assert_eq!(p.click(3, 0), PreviewAction::Pause);
    }

    #[test]
    fn restarting_review_clears_preview_before_reusing_row_indices() {
        let mut ctl = ImportCtl {
            ui: slint::Weak::default(),
            flow: Flow::default(),
            importer: None,
            abort: None,
            inspect_timer: slint::Timer::default(),
            export_lists: Vec::new(),
            export_pick: 0,
            export_kind: SourceKind::SpotifyExport,
            file_notes: String::new(),
            drafts: Vec::new(),
            run: FileRun::default(),
            review_timer: slint::Timer::default(),
            export_cancel: None,
            previewing: true,
            auto_name: SharedString::new(),
            preview: PreviewTracker::default(),
        };
        ctl.flow.phase = Phase::Review;
        assert_eq!(ctl.preview.click(0, 0), PreviewAction::Start);
        assert_eq!(ctl.preview.click(0, 0), PreviewAction::Pause);

        ctl.restart();

        assert!(!ctl.previewing);
        assert_eq!(ctl.preview.view(), (-1, -1, false));
        assert_eq!(ctl.preview.click(0, 0), PreviewAction::Start);
    }

    // --- Pano ve ekleme ---

    #[test]
    fn clipboard_prefill_reaches_matching_without_the_network() {
        let id = "4aawyAB9vmqN3uQ7FjRGTy";
        let request = clipboard_import(&format!("spotify:track:{id}")).unwrap();
        let mut f = Flow::default();
        assert!(f.prefill_clipboard(request.input));
        assert!(matches!(f.phase, Phase::Inspected(_)));
        // Birincil düğme (submit) kısa özetle yeniden ayrıştırmaz, doğrudan eşleştirir.
        f.shown = pasted_label(f.pasted.as_ref().unwrap());
        assert_eq!(f.set_url(&f.shown.clone()), UrlChange::Unchanged);
        assert!(f.begin_match().is_some());
        assert!(f.reading);
        // Yalnız podcast kopyalandıysa şarkı yok.
        let eps = clipboard_import("spotify:episode:37i9dQZF1DXcBWIGoYBM5M").unwrap();
        assert!(!f.prefill_clipboard(eps.input));
    }

    #[test]
    fn clipboard_never_overwrites_typed_input_or_results() {
        assert!(clipboard_allowed(false, 2, true, false));
        assert!(clipboard_allowed(true, 0, false, false));
        assert!(!clipboard_allowed(true, 0, true, false));
        assert!(!clipboard_allowed(true, 1, false, false));
        assert!(!clipboard_allowed(true, 2, false, false));
        // Sonuç ekranı yalnız kullanıcı "kalanları kopyala" dediyse alır.
        assert!(!clipboard_allowed(true, 3, false, false));
        assert!(clipboard_allowed(true, 3, false, true));
    }

    fn pair(
        id: Option<&str>,
        title: &str,
        artist: &str,
        yt: &str,
    ) -> (flowy_import::SourceTrack, Track) {
        let mut s = src(title);
        s.artists = vec![artist.into()];
        s.spotify_id = id.map(Into::into);
        let mut tr = t(yt, title);
        tr.artists[0].name = artist.into();
        (s, tr)
    }

    #[test]
    fn append_skips_known_ids_and_same_title_and_artist() {
        let first = [pair(Some("id1"), "Heaven", "Bryan Adams", "y1")];
        let known = Known::from_pairs(&first);
        let existing = vec![t("y1", "Heaven")];
        let batch = [
            // Aynı Spotify kimliği.
            pair(Some("id1"), "Başka ad", "Başka", "y9"),
            // Kimliği olmayan, aynı ad + sanatçı (büyük/küçük harf ve noktalama farkıyla).
            pair(None, "HEAVEN!", "bryan adams", "y2"),
            // Yeni şarkı.
            pair(Some("id3"), "Take on Me", "a-ha", "y3"),
            // Aynı sürümün grup içinde tekrarı.
            pair(Some("id4"), "Take on Me (canlı)", "a-ha", "y3"),
            // Yeni, kimliksiz.
            pair(None, "Africa", "Toto", "y4"),
        ];
        let plan = plan_append(&known, &existing, &batch);
        assert_eq!(ids(&plan.to_add), vec!["y3", "y4"]);
        assert_eq!(plan.skipped, 3);
        // Listede olan YouTube sürümü de atlanır.
        let dup = [pair(Some("id7"), "Farklı", "Sanatçı", "y1")];
        assert_eq!(plan_append(&known, &existing, &dup).skipped, 1);
        // Kimliği farklı, adı aynı iki ayrı şarkı (ör. iki albümde "Intro") atlanmaz.
        let intro = [pair(Some("id8"), "Heaven", "Bryan Adams", "y8")];
        assert_eq!(plan_append(&known, &existing, &intro).to_add.len(), 1);
    }

    #[test]
    fn append_matches_names_for_previously_unidentified_tracks_in_a_mixed_list() {
        let first = [
            pair(Some("id1"), "Intro", "Sanatçı", "y1"),
            pair(None, "Şarkı", "Sanatçı", "y2"),
        ];
        let known = Known::from_pairs(&first);
        let existing = [first[0].1.clone(), first[1].1.clone()];
        let batch = [
            pair(Some("id2"), "Şarkı", "Sanatçı", "y3"),
            pair(Some("id3"), "Intro", "Sanatçı", "y4"),
        ];
        let plan = plan_append(&known, &existing, &batch);
        assert_eq!(ids(&plan.to_add), vec!["y4"]);
        assert_eq!(plan.skipped, 1);
    }

    #[test]
    fn append_adds_every_selected_version_of_the_same_source_song() {
        let known = Known::default();
        let one = pair(Some("idA"), "Song", "Art", "v1");
        let two = (one.0.clone(), t("v2", "Song (live)"));
        let plan = plan_append(&known, &[], &[one.clone(), two]);
        assert_eq!(ids(&plan.to_add), vec!["v1", "v2"]);
        assert_eq!(plan.skipped, 0);
        // Aynı sürüm iki kez seçilmiş gibi gelirse biri atlanır.
        let plan = plan_append(&known, &[], &[one.clone(), one]);
        assert_eq!((plan.to_add.len(), plan.skipped), (1, 1));
    }

    #[test]
    fn cancel_or_restart_in_append_mode_returns_to_the_result_screen() {
        let a = "4aawyAB9vmqN3uQ7FjRGTy";
        let both = TrackLinks {
            ids: vec![a.into()],
            ..TrackLinks::default()
        };
        for restart in [false, true] {
            let mut f = Flow::default();
            f.finish_create(CreatedList::new(1, "L".into(), 5, Known::default(), true));
            f.append_wait();
            assert!(f.append_prepare(&both));
            assert!(f.begin_match().is_some());
            if restart {
                f.phase = Phase::Review;
                f.restart();
            } else {
                assert!(f.cancel());
            }
            assert_eq!(f.phase, Phase::Created);
            assert!(!f.is_appending());
            // Yeni bir bağlantı eski listeye eklenmez.
            assert!(f.source.is_none() && f.url.is_empty());
        }
    }

    #[test]
    fn podcast_only_copy_keeps_the_offer_and_explains() {
        let mut f = Flow::default();
        f.finish_create(CreatedList::new(1, "L".into(), 5, Known::default(), true));
        f.append_wait();
        let c = f.created.as_mut().unwrap();
        c.waiting = false;
        c.notice = Some(NO_TRACKS_COPIED);
        assert!(c.offer && c.result.is_none());
        assert!(c.text().1.contains("podcast"));
        assert!(f.append_wait());
    }

    #[test]
    fn copied_ids_already_in_the_list_are_dropped_before_matching() {
        let a = "4aawyAB9vmqN3uQ7FjRGTy";
        let b = "37i9dQZF1DXcBWIGoYBM5M";
        let known = Known::from_pairs(&[pair(Some(a), "X", "Y", "y1")]);
        let links = TrackLinks {
            ids: vec![a.into(), b.into()],
            ..TrackLinks::default()
        };
        let (rest, skipped) = known.filter_links(&links);
        assert_eq!((rest.ids, skipped), (vec![b.to_string()], 1));
    }

    #[test]
    fn capped_import_accepts_repeated_partial_copies_and_tracks_added_ids() {
        let a = "4aawyAB9vmqN3uQ7FjRGTy";
        let b = "37i9dQZF1DXcBWIGoYBM5M";
        let c = "2takcwOaAZWiXQijPHIx7B";
        let first = pair(Some(a), "X", "Y", "y1");
        let known = Known::from_pairs(std::slice::from_ref(&first));
        let mut f = Flow::default();
        f.finish_create(CreatedList::new(7, "Liste".into(), 100, known, true));
        assert_eq!(f.phase.step(), 3);
        let (title, body) = f.created.as_ref().unwrap().text();
        assert!(title.contains("Liste"));
        assert!(body.contains("100 şarkı eklendi") && body.contains("en fazla 100 şarkı"));
        // Pano yalnız düğmeye basılınca beklenir.
        assert!(!f.append_waiting());
        assert!(f.append_wait());
        assert!(f.append_waiting());
        // Yalnız bilinen şarkılar kopyalandı: eşleştirme yok, sonuç sayıları.
        let known_only = TrackLinks {
            ids: vec![a.into()],
            ..TrackLinks::default()
        };
        assert!(!f.append_prepare(&known_only));
        let r = f.created.as_ref().unwrap().result.unwrap();
        assert_eq!((r.added, r.skipped), (0, 1));
        assert!(f.append_wait());
        let both = TrackLinks {
            ids: vec![a.into(), b.into()],
            ..TrackLinks::default()
        };
        assert!(f.append_prepare(&both));
        assert!(f.is_appending() && f.begin_match().is_some());
        let plan = plan_append(
            &f.created.as_ref().unwrap().known,
            &[first.1],
            &[pair(Some(b), "Yeni", "Y", "y2")],
        );
        f.finish_append(plan);
        let r = f.created.as_ref().unwrap().result.unwrap();
        assert_eq!((r.added, r.skipped), (1, 1));
        assert_eq!(f.phase, Phase::Created);
        assert!(
            f.created
                .as_ref()
                .unwrap()
                .text()
                .1
                .contains("1 şarkı eklendi, 1 şarkı")
        );
        assert!(f.append_wait());
        let next_copy = TrackLinks {
            ids: vec![a.into(), b.into(), c.into()],
            ..TrackLinks::default()
        };
        assert!(f.append_prepare(&next_copy));
        assert_eq!(f.pasted.as_ref().unwrap().ids, vec![c]);
        assert_eq!(f.created.as_ref().unwrap().pre_skipped, 2);
    }

    #[test]
    fn uncapped_import_does_not_offer_the_rest() {
        let mut f = Flow::default();
        f.finish_create(CreatedList::new(1, "L".into(), 10, Known::default(), false));
        assert!(!f.append_wait());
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

    #[test]
    fn share_file_opens_straight_into_review_with_order_and_duplicates() {
        use flowy_import::share_file::ShareFile;
        let json = r#"{"format":"flowy-share","schema_version":1,"kind":"playlist","title":"Yol","entries":[
            {"video_id":"aaaaaaaaaaa","title":"Bir","artists":["Ayşe"],"duration_ms":1000},
            {"video_id":"bbbbbbbbbbb","title":"İki","artists":[]},
            {"video_id":"aaaaaaaaaaa","title":"Bir","artists":["Ayşe"],"duration_ms":1000}]}"#;
        let file = ShareFile::decode(json.as_bytes()).unwrap();
        let mut flow = Flow::default();
        flow.show_share(file.to_import_result());
        // Eşleştirme adımı yok: doğrudan gözden geçirme; ağa gerek kalmadı.
        assert_eq!(flow.phase, Phase::Review);
        assert_eq!(flow.phase.step(), 2);
        let review = flow.review.as_ref().unwrap();
        assert_eq!(review.kind, SourceKind::ShareFile);
        assert_eq!(review.count(Group::Matched), 3);
        assert_eq!(review.undecided(), 0);
        let tracks = review.final_tracks();
        let ids: Vec<_> = tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["aaaaaaaaaaa", "bbbbbbbbbbb", "aaaaaaaaaaa"]);
        // Önizleme kapak adresi (ağ isteği) taşımaz.
        assert!(tracks.iter().all(|t| t.thumbnails.is_empty()));
        assert_eq!(create_hint(review), "3 şarkı kaydedilecek.");
        assert!(review.notes()[0].contains("paylaşım dosyasından"));
        assert_eq!(
            kind_label(SourceKind::ShareFile),
            "Arkadaşının paylaşım dosyası"
        );
        // Kayıt tek işlemde başlar ve "Başa dön" bağlantı adımına çıkar.
        assert!(flow.begin_create());
        flow.create_failed();
        flow.restart();
        assert_eq!(flow.phase, Phase::Empty);
        assert!(flow.review.is_none());
    }

    #[test]
    fn share_file_save_writes_no_global_match_records_but_keeps_tracks() {
        use flowy_import::share_file::ShareFile;
        let store = flowy_store::Store::open_in_memory().unwrap();
        // Aynı kimlik için eski, gerçek bir eşleşme kaydı.
        let real = flowy_store::ImportMatch {
            source_title: "Gerçek kaynak".into(),
            source_artists: "Gerçek".into(),
            score: 0.9,
            duration_gap_ms: None,
        };
        store
            .record_import_matches(&[("ytmusic".into(), "aaaaaaaaaaa".into(), real.clone())])
            .unwrap();
        let json = r#"{"format":"flowy-share","schema_version":1,"kind":"playlist","title":"Y","entries":[{"video_id":"aaaaaaaaaaa","title":"Arkadaşın yazdığı","artists":["X"]}]}"#;
        let file = ShareFile::decode(json.as_bytes()).unwrap();
        let mut flow = Flow::default();
        flow.show_share(file.to_import_result());
        let review = flow.review.as_ref().unwrap();
        // Gerçek oluşturma yolu: `create` aynı planı kullanır.
        let plan = create_plan(review).unwrap();
        assert!(plan.matches.is_empty());
        let id = persist_import(&store, "Y", &plan.tracks, &plan.matches, None).unwrap();
        assert_eq!(store.playlist_tracks(id).unwrap().len(), 1);
        assert_eq!(store.import_match("ytmusic", "aaaaaaaaaaa"), Some(real));
    }

    /// Okunan satırları sayan model.
    struct Counting {
        rows: VecModel<ImportRow>,
        reads: std::cell::Cell<usize>,
    }
    impl Model for Counting {
        type Data = ImportRow;
        fn row_count(&self) -> usize {
            self.rows.row_count()
        }
        fn row_data(&self, i: usize) -> Option<ImportRow> {
            self.reads.set(self.reads.get() + 1);
            self.rows.row_data(i)
        }
        fn set_row_data(&self, i: usize, d: ImportRow) {
            self.rows.set_row_data(i, d);
        }
        fn model_tracker(&self) -> &dyn slint::ModelTracker {
            self.rows.model_tracker()
        }
    }

    #[test]
    fn accepting_all_and_single_picks_do_not_scan_the_list_per_row() {
        const N: usize = 20_000;
        let mut rev = Review::new(result(
            (0..N)
                .map(|i| item(&format!("s{i}"), uncertain(&format!("b{i}"), &["alt"])))
                .collect(),
            SourceKind::M3u,
            false,
        ));
        let rows = std::rc::Rc::new(Counting {
            rows: VecModel::from((0..N).map(|i| row_vm(&rev, i)).collect::<Vec<_>>()),
            reads: Default::default(),
        });
        let m = ModelRc::from(rows.clone());
        // One pick: found by its source index in a few steps.
        assert!(rev.toggle(777, 1));
        update_pick(&m, 777, &rev.picks[777]);
        assert!(rows.reads.get() <= 20, "{} reads", rows.reads.get());
        assert!(m.row_data(777).unwrap().cands.row_data(1).unwrap().selected);
        rows.reads.set(0);
        assert_eq!(rev.accept_all_best(), N - 1);
        accept_rows(&m, &rev);
        assert!(rows.reads.get() <= N, "{} reads", rows.reads.get());
        assert_eq!(m.row_data(N - 1).unwrap().picked, 0);
        // The user's own choice stays.
        assert!(!m.row_data(777).unwrap().cands.row_data(0).unwrap().selected);
        assert_eq!(rev.final_count(), N);
    }

    #[test]
    fn final_count_equals_the_final_list() {
        let mut r = sample();
        assert_eq!(r.final_count(), r.final_tracks().len());
        r.accept_all_best();
        assert_eq!(r.final_count(), r.final_tracks().len());
        assert!(r.final_count() > 0);
    }
}
