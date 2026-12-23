//! Aktarma penceresinin dosya ve liste kısmı: CSV, Apple Music XML, M3U, düz metin, Spotify
//! veri dosyası ve yapıştırılan metin liste; ayrıca yarım kalan aktarmayı sürdürme.
//!
//! Dosyalar güvenilmez veridir: ayrıştırma `flowy_import::formats` içinde yereldir, ağ yok,
//! sınırlar orada uygulanır. Burada yalnız seçim, hata/uyarı metinleri ve taslak yönetimi var.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use flowy_import::draft::{Draft, SavedPick};
use flowy_import::formats::{FileError, FileWarning, ReadFile};
use flowy_import::share_file::{ShareError, ShareFile};
use flowy_import::spotify_export::{
    ExportError, ExportOptions, PlaylistForMatching, read_spotify_export,
};
use flowy_import::{MatchOutcome, SourceKind, SourceTrack};
use flowy_store::{DraftSave, ImportDraftState, Store};
use slint::{ComponentHandle, SharedString};

use super::{ImportCtl, Phase, Pick, post_ctl, with_ctl};
use crate::i18n::{t, tf, tn};
use crate::{ImportState, pages::ui_text};

/// Aktarma pencerelerinin dosya seçicide gösterdiği türler.
const PICK_PATTERN: &str = "*.csv;*.txt;*.tsv;*.xml;*.m3u;*.m3u8;*.zip;*.json;*.flowy-share";

/// Adı olmayan listenin varsayılan adı.
pub fn fallback_list_name() -> &'static str {
    t("Aktarılan liste")
}

pub fn file_error_text(e: &FileError) -> String {
    match e {
        FileError::Cancelled => String::new(),
        FileError::Unreadable => t("Dosya okunamadı.").into(),
        FileError::TooLarge(bytes) => tf(
            "Dosya çok büyük (en fazla {mb} MB).",
            &[("mb", &(bytes / (1024 * 1024)))],
        ),
        FileError::Binary => t("Bu dosya metin değil; bir liste dosyası gibi görünmüyor.").into(),
        FileError::Empty => t("Dosya boş.").into(),
        FileError::Unrecognized => t(
            "Dosya biçimi tanınamadı. CSV (başlık satırlı), Apple Music kitaplık XML’i, M3U/M3U8, metin listesi ya da Spotify veri arşivi seç.",
        )
        .into(),
        FileError::NoTracks => t("Dosyada şarkı bulunamadı.").into(),
        FileError::Malformed => t("Dosya bozuk görünüyor; okunamadı.").into(),
        FileError::XmlForbidden => {
            t("Dosya güvenli olmayan XML öğeleri (varlık tanımı) içeriyor; açılmadı.").into()
        }
        FileError::TooComplex => t(
            "Dosya çok karmaşık ya da çok uzun (çok fazla satır, iç içe öğe ya da liste); açılmadı.",
        )
        .into(),
    }
}

pub fn spotify_export_error_text(e: &ExportError) -> String {
    match e {
        ExportError::Cancelled => String::new(),
        ExportError::NotAnExport => t("Dosya biçimi tanınamadı. CSV (başlık satırlı), Apple Music kitaplık XML’i, M3U/M3U8, metin listesi ya da Spotify veri arşivi seç.").into(),
        ExportError::TooLarge(_) => t("Dosya çok büyük; açılmadı.").into(),
        ExportError::Suspicious => t("Arşiv şüpheli biçimde sıkıştırılmış; güvenlik nedeniyle durduruldu.").into(),
        ExportError::TooManyRecords(_) => t("Arşivde çok fazla kayıt var; açılmadı.").into(),
        ExportError::Io => t("Dosya okunamadı.").into(),
    }
}

pub fn file_warning_text(w: &FileWarning) -> String {
    match w {
        FileWarning::SkippedRows(n) => tn("{n} satır şarkı adı olmadığı için atlandı.", *n),
        FileWarning::DuplicatesMerged(n) => tn("{n} tekrar eden şarkı birleştirildi.", *n),
        FileWarning::ListTruncated { name, total } => tf(
            "“{name}” listesinde {total} şarkı var; ilk {limit} şarkı alınır.",
            &[
                ("name", name),
                ("total", total),
                ("limit", &flowy_import::MAX_MATCH_TRACKS),
            ],
        ),
        FileWarning::ListsDropped(n) => tn("{n} liste, çok sayıda olduğu için alınmadı.", *n),
        FileWarning::NonAudioSkipped(n) => tn("{n} podcast, film ya da video atlandı.", *n),
        FileWarning::LibraryTruncated => {
            t("Kitaplık çok büyük; bazı liste şarkıları eksik olabilir.").into()
        }
    }
}

/// Uyarıların ilk üçü; kalanların sayısı ("+12"). Liste başına uyarı veren büyük bir
/// kitaplık liste seçimini ekrandan itmesin.
fn short_notes(warnings: &[String]) -> String {
    let mut v: Vec<String> = warnings.iter().take(3).cloned().collect();
    if warnings.len() > v.len() {
        v.push(format!("+{}", warnings.len() - 3));
    }
    v.join("\n")
}

/// Dosya ya da metinden okunan sonuç; arayüz iş parçacığına taşınır.
pub(super) enum Loaded {
    Lists {
        kind: SourceKind,
        lists: Vec<PlaylistForMatching>,
        warnings: Vec<String>,
    },
    Share(Result<ShareFile, ShareError>),
    Failed(String),
    Cancelled,
}

fn from_read(r: Result<ReadFile, FileError>) -> Loaded {
    match r {
        Ok(f) => Loaded::Lists {
            kind: f.kind,
            lists: f.lists,
            warnings: f.warnings.iter().map(file_warning_text).collect(),
        },
        Err(FileError::Cancelled) => Loaded::Cancelled,
        Err(e) => Loaded::Failed(file_error_text(&e)),
    }
}

/// Spotify veri arşivi (ZIP/JSON): beğenilenler, listeler ve dinleme geçmişi.
fn read_spotify_file(path: &std::path::Path, cancel: &AtomicBool) -> Loaded {
    match read_spotify_export(path, &ExportOptions::default(), cancel, &|_| {}) {
        Err(ExportError::Cancelled) => Loaded::Cancelled,
        Err(e) => Loaded::Failed(spotify_export_error_text(&e)),
        Ok(export) => {
            let warnings = export.summary.warnings.clone();
            let mut lists = export.playlists_for_matching();
            let liked = export.liked_for_matching();
            if !liked.is_empty() {
                lists.insert(
                    0,
                    PlaylistForMatching {
                        name: t("Beğenilen Spotify şarkıları").into(),
                        description: None,
                        tracks: liked,
                    },
                );
            }
            let mut seen = std::collections::HashSet::new();
            let tracks = export
                .listens
                .into_iter()
                .rev()
                .filter_map(|listen| {
                    let artists: Vec<_> = listen.artists.into_iter().map(|a| a.name).collect();
                    let key = (
                        listen.title.to_lowercase(),
                        artists.join(", ").to_lowercase(),
                    );
                    seen.insert(key).then_some(SourceTrack {
                        title: listen.title,
                        artists,
                        album: listen.album_name,
                        duration_ms: None,
                        isrc: None,
                        spotify_id: None,
                    })
                })
                .take(flowy_import::MAX_MATCH_TRACKS)
                .collect::<Vec<_>>();
            if !tracks.is_empty() {
                lists.push(PlaylistForMatching {
                    name: t("Spotify dinleme geçmişi").into(),
                    description: None,
                    tracks,
                });
            }
            lists.retain(|list| !list.tracks.is_empty());
            if lists.is_empty() {
                let mut text = t("Dosyada aktarılabilir şarkı bulunamadı.").to_string();
                if let Some(first) = warnings.first() {
                    text.push(' ');
                    text.push_str(first);
                    text.push('.');
                }
                return Loaded::Failed(text);
            }
            Loaded::Lists {
                kind: SourceKind::SpotifyExport,
                lists,
                warnings: vec![],
            }
        }
    }
}

/// Uzantı ve ilk baytlardan: arşiv / paylaşım dosyası / diğer biçimler.
fn load_path(path: &std::path::Path, cancel: &AtomicBool) -> Loaded {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if ext == "flowy-share" {
        return Loaded::Share(ShareFile::read(path));
    }
    let zip_magic = {
        use std::io::Read;
        let mut head = [0u8; 4];
        std::fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut head))
            .is_ok()
            && &head == b"PK\x03\x04"
    };
    if ext == "zip" || zip_magic {
        return read_spotify_file(path, cancel);
    }
    if ext == "json" {
        // Spotify veri dosyası (ör. Playlist1.json); başka bir JSON tanınmaz.
        return read_spotify_file(path, cancel);
    }
    from_read(flowy_import::formats::read_playlist_file(path, cancel))
}

/// Bir dosyadan en çok kaç liste tek seferde aktarılır (her biri kendi taslağını taşır).
pub(super) const MAX_BATCH_LISTS: usize = 25;

/// İşi depo iş parçacığında, gönderildiği sırayla çalıştırır. Taslakla ilgili her ağır iş
/// (özet, JSON, SQLite) oradadır; arayüz iş parçacığı yalnız işi gönderir.
#[cfg(not(test))]
fn on_store(job: impl FnOnce(&Store) + Send + 'static) {
    super::post_pages(move |p| p.store_job(job));
}

/// Testte iş, testin geçici deposunda hemen çalışır (depo yoksa düşer).
#[cfg(test)]
fn on_store(job: impl FnOnce(&Store) + Send + 'static) {
    if let Some(st) = tests::STORE.with(|s| s.borrow().clone()) {
        job(&st);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Dosyadaki (ya da sürdürülen aktarmadaki) bir liste.
#[derive(Clone)]
pub(super) struct ListEntry {
    pub name: String,
    pub count: usize,
    pub src: ListSrc,
}

#[derive(Clone)]
pub(super) enum ListSrc {
    /// Az önce okunan dosyadan; şarkılar bellekte.
    File(Arc<PlaylistForMatching>),
    /// Yarım kalan aktarma: şarkılar depodaki taslakta (anahtarı).
    Stored(String),
}

impl ListEntry {
    fn from_file(l: PlaylistForMatching) -> Self {
        ListEntry {
            name: l.name.clone(),
            count: l.tracks.len(),
            src: ListSrc::File(Arc::new(l)),
        }
    }
}

fn fresh_draft(kind: SourceKind, l: &PlaylistForMatching) -> Draft {
    let n = l.tracks.len().min(flowy_import::MAX_MATCH_TRACKS);
    Draft::new(kind, l.name.clone(), l.tracks[..n].to_vec())
}

/// Birlikte başlatılan listeler. Numarayı depo verir (ilk gerektiğinde, bir kez).
#[derive(Default)]
pub(super) struct Batch {
    id: AtomicI64,
    /// Taslağı yazılamayan listeler; arayüz `collect_lost` ile alır.
    lost: Mutex<Vec<usize>>,
}

impl Batch {
    fn id(&self, st: &Store) -> anyhow::Result<i64> {
        match self.id.load(Ordering::Relaxed) {
            0 => {
                let id = st.begin_import_run()?;
                self.id.store(id, Ordering::Relaxed);
                Ok(id)
            }
            id => Ok(id),
        }
    }

    /// Sırasını bekleyen listeyi taslak olarak yazar; `false`: yazılamadı.
    fn queue(&self, st: &Store, kind: SourceKind, pos: usize, e: &ListEntry) -> bool {
        let write = || -> anyhow::Result<bool> {
            let batch = self.id(st)?;
            let list = match &e.src {
                ListSrc::Stored(key) => return st.attach_import_draft(batch, pos as i64, key),
                ListSrc::File(l) => l,
            };
            let d = fresh_draft(kind, list);
            let Some(json) = d.encode() else {
                return Ok(false);
            };
            let saved = st.queue_import_draft(
                batch,
                pos as i64,
                ImportDraftState {
                    key: &d.key(),
                    kind: &format!("{kind:?}"),
                    title: &d.title,
                    total: d.total() as u32,
                    done: 0,
                    state_json: &json,
                },
            )?;
            Ok(saved == DraftSave::Saved)
        };
        write().unwrap_or_else(|e| {
            crate::warn(format!("sıradaki liste kaydedilemedi: {e:#}"));
            false
        })
    }

    fn lost(&self, pos: usize) {
        lock(&self.lost).push(pos);
        post_ctl(|c| c.collect_lost());
    }

    /// Vazgeçildi: hiç şarkısı eşleşmemiş listelerin taslakları silinir.
    fn drop_untouched(&self, st: &Store) {
        let id = self.id.load(Ordering::Relaxed);
        if id != 0 {
            let _ = st.delete_untouched_import_drafts(id);
        }
    }
}

/// Kullanıcının kararları ve yazdığı liste adı.
type Decisions = (Vec<SavedPick>, Option<String>);

/// Taslak kaydedilemedi uyarısının metni; `last_done`: en son başarılı kaydın şarkı sayısı.
pub(super) fn save_note_text(last_done: Option<usize>, total: usize) -> String {
    match last_done {
        Some(done) => tf(
            "Bu aktarma kaydedilemiyor; uygulama kapanırsa en son kayıt ({done}/{total} şarkı) kullanılır.",
            &[("done", &done), ("total", &total)],
        ),
        None => t("Bu aktarma kaydedilemiyor; uygulama kapanırsa baştan başlar.").into(),
    }
}

/// Son yazma denemesinin sonucu.
#[derive(Default, Clone, Copy)]
struct SaveResult {
    failed: bool,
    /// En son başarılı kayıttaki biten şarkı sayısı.
    last_done: Option<usize>,
    /// O kaydın içerdiği karar sürümü.
    version: u64,
}

/// `Session::save_code` değerleri; `ImportState.save-state` ile aynı.
pub(super) const SAVE_NONE: i32 = 0;
pub(super) const SAVE_PENDING: i32 = 1;
pub(super) const SAVE_OK: i32 = 2;
pub(super) const SAVE_FAILED: i32 = 3;

/// Eşleştirmeye hazır liste: taslaktaki kaynak sırası (yalnız eşleşmemişler) ve şarkıları.
#[derive(Debug)]
pub(super) struct Opened {
    pub pending: Vec<usize>,
    pub sources: Vec<SourceTrack>,
}

/// `Session::open_later` yanıtı; depo işi hiç çalışmazsa kanal kapanır.
pub(super) type OpenReply = tokio::sync::oneshot::Receiver<Result<Opened, Damaged>>;

/// Listenin kayıtlı taslağı okunamadı (bozuk ya da silinmiş).
#[derive(Debug)]
pub(super) struct Damaged;

/// Bir listenin tek aktarma çalışması. Depodaki satıra yalnız bu nesne yazar: önce satırı
/// çalışma numarasıyla üstlenir, sonra yalnız günceller. Silinen, listeye dönüşen ya da
/// yeni bir çalışmanın üstlendiği taslak böylece geri gelemez.
pub(super) struct Session {
    kind: SourceKind,
    entry: ListEntry,
    batch: Arc<Batch>,
    /// Dosyadaki sırası.
    pub pos: usize,
    /// Eşleştirmeden önce kullanıcının yazdığı ad.
    typed_name: Option<String>,
    /// Aynı listenin bu penceredeki önceki denemesi: bitenleri korunur.
    seed: Mutex<Option<Arc<Session>>>,
    draft: Mutex<Option<Draft>>,
    key: OnceLock<String>,
    run: AtomicI64,
    /// Satırı üstlendi: bundan sonra yalnız günceller.
    claimed: AtomicBool,
    /// Bitti (liste oluştu, vazgeçildi, pencere kapandı): artık yazmaz.
    closed: AtomicBool,
    save_queued: AtomicBool,
    /// Kullanıcının son değişikliğinin sürümü.
    wanted: AtomicU64,
    /// Henüz taslağa işlenmemiş kararlar (sürümüyle) ve taslaktaki sürüm.
    decisions: Mutex<Option<(u64, Decisions)>>,
    merged: AtomicU64,
    saved: Mutex<SaveResult>,
    /// Taslaktan gelen kararlar: sonuçlar ekrana gelince bir kez uygulanır.
    restore: Mutex<Option<Decisions>>,
}

impl Session {
    pub fn new(
        kind: SourceKind,
        entry: ListEntry,
        batch: Arc<Batch>,
        pos: usize,
        typed_name: Option<String>,
        seed: Option<Arc<Session>>,
    ) -> Arc<Session> {
        Arc::new(Session {
            kind,
            entry,
            batch,
            pos,
            typed_name,
            seed: Mutex::new(seed),
            draft: Mutex::new(None),
            key: OnceLock::new(),
            run: AtomicI64::new(0),
            claimed: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            save_queued: AtomicBool::new(false),
            wanted: AtomicU64::new(0),
            decisions: Mutex::new(None),
            merged: AtomicU64::new(0),
            saved: Mutex::new(SaveResult::default()),
            restore: Mutex::new(None),
        })
    }

    /// Taslağı kurar: bu penceredeki önceki deneme, depodaki yarım kalan ya da dosya;
    /// hangisinde daha çok emek varsa. Depo yoksa (`None`) aktarma kayıtsız yürür.
    pub fn open(&self, st: Option<&Store>) -> Result<Opened, Damaged> {
        let seed = lock(&self.seed).take();
        let mine = match (
            seed.and_then(|s| lock(&s.draft).as_ref().cloned()),
            &self.entry.src,
        ) {
            (Some(d), _) => Some(d),
            (None, ListSrc::File(l)) => Some(fresh_draft(self.kind, l)),
            (None, ListSrc::Stored(_)) => None,
        };
        let key = match (&mine, &self.entry.src) {
            (Some(d), _) => d.key(),
            (None, ListSrc::Stored(k)) => k.clone(),
            (None, ListSrc::File(_)) => return Err(Damaged),
        };
        let stored = st.and_then(|st| {
            let d = Draft::decode(&st.import_draft_state(&key)?);
            if d.is_none() {
                // Bozuk ya da başka sürümden kalmış.
                let _ = st.delete_import_draft(&key);
            }
            d
        });
        let mut draft = match (mine, stored) {
            (Some(m), Some(s)) if s.is_ahead_of(&m) => s,
            (Some(m), _) => m,
            (None, Some(s)) => s,
            (None, None) => return Err(Damaged),
        };
        if self.typed_name.is_some() {
            draft.name.clone_from(&self.typed_name);
        }
        let _ = self.key.set(key);
        *lock(&self.restore) = (!draft.picks.is_empty() || draft.name.is_some())
            .then(|| (draft.picks.clone(), draft.name.clone()));
        let opened = Opened {
            pending: draft.pending(),
            sources: draft.pending_sources(),
        };
        *lock(&self.draft) = Some(draft);
        // Hemen yazılır: uygulama ilk şarkılardan önce kapansa da sürdürülür.
        match st {
            Some(st) => self.write(st),
            None => {
                lock(&self.saved).failed = true;
                post_ctl(|c| c.render_save());
            }
        }
        Ok(opened)
    }

    /// `open`, depo iş parçacığında. Arayüz iş parçacığından çağrılır; böylece sonradan
    /// gönderilen "sil" ya da "vazgeç" işi her zaman bundan sonra çalışır.
    pub fn open_later(self: &Arc<Self>) -> OpenReply {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let me = self.clone();
        on_store(move |st| {
            let _ = tx.send(me.open(Some(st)));
        });
        rx
    }

    fn run_id(&self, st: &Store) -> anyhow::Result<i64> {
        match self.run.load(Ordering::Relaxed) {
            0 => {
                let id = st.begin_import_run()?;
                self.run.store(id, Ordering::Relaxed);
                Ok(id)
            }
            id => Ok(id),
        }
    }

    /// Oluşturulacak listenin taslak anahtarı ve çalışma numarası.
    pub fn for_create(&self, st: &Store) -> anyhow::Result<Option<(String, i64)>> {
        match self.key.get() {
            Some(key) => Ok(Some((key.clone(), self.run_id(st)?))),
            None => Ok(None),
        }
    }

    pub fn either_order(&self) -> bool {
        self.kind.either_order()
    }

    pub fn record(&self, index: usize, outcome: MatchOutcome) {
        if let Some(d) = lock(&self.draft).as_mut() {
            d.record(index, outcome);
        }
    }

    /// Eşleştirme sonucundaki hâl: taslaktan sonuç. Önceden biten şarkılar taslakta durur.
    pub fn finish(
        &self,
        pending: &[usize],
        batch: flowy_import::MatchBatch,
    ) -> flowy_import::ImportResult {
        let mut guard = lock(&self.draft);
        let d = guard.get_or_insert_with(|| Draft::new(self.kind, self.entry.name.clone(), vec![]));
        d.apply_batch(pending, batch.items);
        let mut r = d.to_result(batch.stopped);
        r.truncated = self.entry.count > r.items.len();
        r
    }

    /// Taslağın şu anki hâlini depoya yazar (depo iş parçacığında).
    fn write(&self, st: &Store) {
        self.save_queued.store(false, Ordering::Relaxed);
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        let Some(key) = self.key.get() else { return };
        let mut guard = lock(&self.draft);
        let Some(d) = guard.as_mut() else { return };
        if let Some((version, (picks, name))) = lock(&self.decisions).take()
            && picks.len() == d.sources.len()
        {
            d.picks = picks;
            d.name = name;
            self.merged.store(version, Ordering::Relaxed);
        }
        let version = self.merged.load(Ordering::Relaxed);
        let (json, title, total, done) = (d.encode(), d.title.clone(), d.total(), d.done());
        drop(guard);
        let saved = json.is_some_and(|json| {
            let state = ImportDraftState {
                key,
                kind: &format!("{:?}", self.kind),
                title: &title,
                total: total as u32,
                done: done as u32,
                state_json: &json,
            };
            let write = || -> anyhow::Result<DraftSave> {
                let run = self.run_id(st)?;
                if self.claimed.load(Ordering::Relaxed) {
                    st.save_import_draft(run, state)
                } else {
                    st.claim_import_draft(run, self.batch.id(st)?, self.pos as i64, state)
                }
            };
            match write() {
                Ok(s) => s == DraftSave::Saved,
                Err(e) => {
                    crate::warn(format!("yarım kalan aktarma kaydedilemedi: {e:#}"));
                    false
                }
            }
        });
        {
            let mut r = lock(&self.saved);
            r.failed = !saved;
            if saved {
                self.claimed.store(true, Ordering::Relaxed);
                r.last_done = Some(done);
                r.version = version;
            }
        }
        post_ctl(|c| c.render_save());
    }

    /// Kaydı depo iş parçacığına gönderir; bekleyen bir kayıt varsa yenisi eklenmez.
    pub fn save_later(self: &Arc<Self>) {
        if !self.save_queued.swap(true, Ordering::Relaxed) {
            let me = self.clone();
            on_store(move |st| me.write(st));
        }
    }

    /// Kullanıcı bir kararı ya da adı değiştirdi; henüz kaydedilmedi.
    fn touch(&self) {
        self.wanted.fetch_add(1, Ordering::Relaxed);
    }

    fn set_decisions(&self, d: Decisions) {
        *lock(&self.decisions) = Some((self.wanted.load(Ordering::Relaxed), d));
    }

    /// Bu çalışma artık yazmaz (liste oluşturuldu ya da yerini yenisi aldı).
    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }

    /// Son hâli yazar ve çalışmayı kapatır; ardından gelen geç kayıtlar yok sayılır.
    fn end(self: &Arc<Self>) {
        let me = self.clone();
        on_store(move |st| {
            me.write(st);
            me.close();
        });
    }

    fn note(&self) -> String {
        let r = *lock(&self.saved);
        if r.failed {
            let total = self.entry.count.min(flowy_import::MAX_MATCH_TRACKS);
            save_note_text(r.last_done, total)
        } else {
            String::new()
        }
    }

    pub fn save_code(&self) -> i32 {
        let r = *lock(&self.saved);
        if r.failed {
            SAVE_FAILED
        } else if r.last_done.is_none() || r.version != self.wanted.load(Ordering::Relaxed) {
            SAVE_PENDING
        } else {
            SAVE_OK
        }
    }
}

/// Dosyadan aktarmanın oturum durumu: liste seçimi, sıra ve çalışan liste.
#[derive(Default)]
pub(super) struct FileRun {
    /// Dosyadaki hangi listeler seçili (çoklu seçim).
    pub sel: Vec<bool>,
    /// Sırada bekleyen liste dizinleri (şu an çalışan hariç).
    pub queue: Vec<usize>,
    /// Bu çalışmadaki liste sayısı (1 ya da 0: tek liste).
    pub total: usize,
    /// Şu an eşleştirilen/gözden geçirilen listenin dizini.
    pub current: Option<usize>,
    pub batch: Option<Arc<Batch>>,
    pub session: Option<Arc<Session>>,
    /// Sırada bekleyip taslağı yazılamayan listeler.
    pub unsaved: Vec<usize>,
    /// Kullanıcı vazgeçti: dosyadan çıkınca el sürülmemiş taslaklar silinir.
    pub abandoned: bool,
    /// Seçim adımındaki bilgi (sınır, okunamayan liste); akışın hata durumu değildir.
    pub notice: String,
}

impl FileRun {
    pub fn selected(&self) -> Vec<usize> {
        self.sel
            .iter()
            .enumerate()
            .filter_map(|(i, &on)| on.then_some(i))
            .collect()
    }
}

pub(super) fn saved_pick(p: &Pick) -> SavedPick {
    match p {
        Pick::Undecided => SavedPick::Undecided,
        Pick::Nothing => SavedPick::Nothing,
        Pick::Chosen(v) => SavedPick::Chosen(v.clone()),
    }
}

fn pick_of(p: &SavedPick) -> Pick {
    match p {
        SavedPick::Undecided => Pick::Undecided,
        SavedPick::Nothing => Pick::Nothing,
        SavedPick::Chosen(v) => Pick::Chosen(v.clone()),
    }
}

/// Yarım kalan aktarmadaki bir liste (kartta aynı `batch` birlikte gösterilir).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DraftCard {
    pub key: String,
    pub kind: SourceKind,
    pub title: String,
    pub total: u32,
    pub done: u32,
    pub batch: i64,
}

/// Depodaki taslak başlıkları; türü tanınmayan (daha yeni sürüm) satır gösterilmez.
fn draft_cards(st: &Store) -> Vec<DraftCard> {
    st.import_drafts()
        .into_iter()
        .filter_map(|d| {
            Some(DraftCard {
                kind: serde_json::from_value(serde_json::Value::String(d.kind)).ok()?,
                key: d.key,
                title: d.title,
                total: d.total,
                done: d.done,
                batch: d.batch,
            })
        })
        .collect()
}

impl ImportCtl {
    /// "Dosyadan aktar": biçim içerikten tanınır.
    pub(super) fn pick_file(&mut self) {
        let Some(ui) = self.ui() else { return };
        if self.flow.phase.step() != 0 || self.flow.phase == Phase::Inspecting {
            return;
        }
        let seq = self.begin_load(&ui);
        let cancel = self.export_cancel.clone().unwrap_or_default();
        let opened = crate::window::pick_file(
            ui.window(),
            t("Aktarılacak dosyayı seç"),
            t("Liste dosyaları (CSV, XML, M3U, metin, ZIP, JSON)"),
            PICK_PATTERN,
            move |path| {
                let loaded = path.map_or(Loaded::Cancelled, |p| load_path(&p, &cancel));
                post_ctl(move |c| c.loaded(seq, loaded));
            },
        );
        if !opened {
            self.clear_export();
            self.flow.phase = Phase::Failed(t("Dosya seçici açılamadı.").into());
        }
        self.render();
    }

    /// Yapıştırılan metin liste (her satır "Sanatçı - Şarkı", CSV ya da M3U metni).
    pub(super) fn read_list_text(&mut self, text: &str) {
        let Some(ui) = self.ui() else { return };
        if self.flow.phase.step() != 0 || self.flow.phase == Phase::Inspecting {
            return;
        }
        if text.trim().is_empty() {
            self.flow.phase = Phase::Failed(file_error_text(&FileError::Empty));
            self.render();
            return;
        }
        let seq = self.begin_load(&ui);
        let cancel = self.export_cancel.clone().unwrap_or_default();
        let text = text.to_owned();
        let started = std::thread::Builder::new()
            .name("flowy-list-text".into())
            .spawn(move || {
                let loaded = from_read(flowy_import::formats::read_playlist_text(&text, &cancel));
                post_ctl(move |c| c.loaded(seq, loaded));
            })
            .is_ok();
        if !started {
            self.clear_export();
            self.flow.phase = Phase::Failed(file_error_text(&FileError::Unreadable));
        }
        self.render();
    }

    /// Okuma başlarken ortak hazırlık; yeni kuşak numarasını döndürür.
    fn begin_load(&mut self, ui: &crate::AppWindow) -> u64 {
        self.clear_export();
        self.inspect_timer.stop();
        self.flow.reset();
        self.flow.seq += 1;
        let seq = self.flow.seq;
        self.flow.phase = Phase::Inspecting;
        ui.global::<ImportState>().set_text(SharedString::new());
        self.export_cancel = Some(Arc::new(AtomicBool::new(false)));
        seq
    }

    fn loaded(&mut self, seq: u64, loaded: Loaded) {
        if self.flow.seq != seq || self.flow.phase != Phase::Inspecting {
            return;
        }
        self.export_cancel = None;
        match loaded {
            Loaded::Cancelled => self.flow.phase = Phase::Empty,
            Loaded::Failed(text) => self.flow.phase = Phase::Failed(text),
            Loaded::Share(r) => self.share_loaded(seq, Some(r)),
            Loaded::Lists {
                kind,
                mut lists,
                warnings,
            } => {
                let many = lists.len() > 1;
                for (i, l) in lists.iter_mut().enumerate() {
                    if l.name.trim().is_empty() {
                        l.name = if many {
                            format!("{} {}", fallback_list_name(), i + 1)
                        } else {
                            fallback_list_name().to_owned()
                        };
                    }
                }
                if let Some(ui) = self.ui() {
                    let s = ui.global::<ImportState>();
                    s.set_list_open(false);
                    s.set_list_text(SharedString::new());
                }
                self.export_kind = kind;
                self.export_lists = lists.into_iter().map(ListEntry::from_file).collect();
                self.file_notes = short_notes(&warnings);
                // İlk liste hazır seçili: tek listeli dosya tek tıkla aktarılır.
                self.run.sel = vec![false; self.export_lists.len()];
                self.run.sel[0] = true;
                self.select_export(0);
                return;
            }
        }
        self.render();
    }

    /// Seçili listenin yeni çalışması. Aynı listenin önceki denemesi varsa bitenleri korunur
    /// ("Tekrar dene" yarım sonucu silmez).
    pub(super) fn new_session(&mut self, typed_name: Option<String>) -> Option<Arc<Session>> {
        let pos = self.export_pick;
        let entry = self.export_lists.get(pos)?.clone();
        let seed = self.run.session.take();
        if let Some(s) = &seed {
            s.close();
        }
        self.run.current = Some(pos);
        self.run.unsaved.retain(|&i| i != pos);
        let s = Session::new(
            self.export_kind,
            entry,
            self.run.batch.get_or_insert_default().clone(),
            pos,
            typed_name,
            seed.filter(|s| s.pos == pos),
        );
        self.run.session = Some(s.clone());
        Some(s)
    }

    /// Listenin kayıtlı taslağı okunamadı: seçimden çıkar, kalan listeler seçili durur.
    pub(super) fn open_failed(&mut self, seq: u64) {
        if self.flow.seq != seq || !self.flow.cancel() {
            return;
        }
        self.mark_current_done();
        self.run.session = None;
        self.run.queue.clear();
        self.run.total = 0;
        self.after_selection();
        self.run.notice =
            t("Yarım kalan aktarma okunamadı; silindi. Dosyayı yeniden seçebilirsin.").into();
        self.render();
    }

    // --- Birden çok liste ---

    /// Listeyi seçer ya da seçimini kaldırır.
    pub(super) fn toggle_export(&mut self, index: usize) {
        if self.flow.phase.step() != 0 || index >= self.export_lists.len() {
            return;
        }
        self.run.sel.resize(self.export_lists.len(), false);
        let on = self.run.sel[index];
        if !on && self.run.selected().len() >= MAX_BATCH_LISTS {
            self.run.notice = tn("Tek seferde en çok {n} liste aktarılır.", MAX_BATCH_LISTS);
            self.render();
            return;
        }
        self.run.sel[index] = !on;
        self.after_selection();
    }

    /// Seçilebilecek her şey seçili mi (sınırdan uzun dosyada: sınır kadar).
    pub(super) fn all_selected(&self) -> bool {
        let most = self.export_lists.len().min(MAX_BATCH_LISTS);
        most > 0 && self.run.selected().len() >= most
    }

    /// "Tümünü seç" / "Seçimi temizle".
    pub(super) fn select_all_export(&mut self) {
        if self.flow.phase.step() != 0 || self.export_lists.is_empty() {
            return;
        }
        let all = self.all_selected();
        self.run.sel = (0..self.export_lists.len())
            .map(|i| !all && i < MAX_BATCH_LISTS)
            .collect();
        self.after_selection();
    }

    /// Seçim değişti: kart ilk seçili listeyi gösterir; seçim boşsa kaynak kalmaz.
    fn after_selection(&mut self) {
        self.run.notice.clear();
        match self.run.selected().first() {
            Some(&i) => self.select_export(i),
            None => {
                self.flow.phase = Phase::Empty;
                self.flow.source = None;
                self.render();
            }
        }
    }

    /// Bütün listelerin şarkıları bellekte mi (sürdürülen aktarmada yalnız depodadır).
    fn lists_in_memory(&self) -> bool {
        self.export_lists
            .iter()
            .all(|e| matches!(e.src, ListSrc::File(_)))
    }

    /// "Eşleştirmeye başla" dosya listeleri için: ilk seçili liste hemen başlar, kalanlar
    /// taslak olarak sıraya yazılır (uygulama kapansa da "Sürdür" hepsini tamamlar).
    pub(super) fn begin_files(&mut self) {
        let mut sel = self.run.selected();
        sel.truncate(MAX_BATCH_LISTS);
        if sel.is_empty() {
            return;
        }
        let first = sel.remove(0);
        // Sürdürülen aktarma kendi sırasında kalır: seçilmeyen listelerinin şarkıları yalnız
        // depodaki taslaklarındadır, silinmemeli.
        let prev = if self.lists_in_memory() {
            self.run.batch.take()
        } else {
            None
        };
        self.run.total = sel.len() + 1;
        self.run.queue = sel;
        self.run.unsaved.clear();
        self.run.abandoned = false;
        self.run.notice.clear();
        if self.run.total > 1
            && let Some(ui) = self.ui()
        {
            // Her liste kendi adıyla oluşturulur.
            ui.global::<ImportState>().set_name(SharedString::new());
        }
        self.select_export(first);
        self.start_match();
        // Çalışan liste satırını kendisi üstlendi; kalanlar sıraya yazılır.
        let batch = self.run.batch.get_or_insert_default().clone();
        let kind = self.export_kind;
        for &i in &self.run.queue {
            let Some(e) = self.export_lists.get(i).cloned() else {
                continue;
            };
            let batch = batch.clone();
            // Liste başına bir iş: uzun listeler depodaki başka işleri bekletmesin.
            on_store(move |st| {
                if !batch.queue(st, kind, i, &e) {
                    batch.lost(i);
                }
            });
        }
        if let Some(prev) = prev {
            // Önceki denemeden yeniden seçilenler yeni sıraya geçti; kalanlar gereksiz.
            on_store(move |st| prev.drop_untouched(st));
        }
        self.collect_lost();
    }

    /// Sırada bekleyip yazılamayan listeleri uyarıya ekler.
    pub(super) fn collect_lost(&mut self) {
        let Some(b) = &self.run.batch else { return };
        let lost = std::mem::take(&mut *lock(&b.lost));
        for i in lost {
            if self.run.queue.contains(&i) && !self.run.unsaved.contains(&i) {
                self.run.unsaved.push(i);
            }
        }
        self.render_save();
    }

    /// Liste oluşturuldu ya da atlandı: seçimden çıkar, ikinci kez aktarılmaz.
    pub(super) fn mark_current_done(&mut self) {
        if let Some(i) = self.run.current.take()
            && let Some(on) = self.run.sel.get_mut(i)
        {
            *on = false;
        }
    }

    /// Bu liste bitti ve sırada başkası var: sonuç ekranı beklenmez, sıradaki başlar.
    pub(super) fn advance_batch(&mut self) {
        if self.run.queue.is_empty() {
            return;
        }
        let next = self.run.queue.remove(0);
        self.end_preview();
        self.review_timer.stop();
        self.flow.reset();
        self.run.session = None;
        if let Some(ui) = self.ui() {
            let s = ui.global::<ImportState>();
            // Sıradaki liste kendi adıyla gelir (öncekinde düzenlenen ad taşınmaz).
            s.set_name(SharedString::new());
            self.auto_name = SharedString::new();
            super::clear_rows(&s);
        }
        self.select_export(next);
        self.start_match();
    }

    /// "Bu listeyi atla": sıradaki listeye geçilir. Eklenecek ya da karar bekleyen şarkısı
    /// olmayan listenin taslağı silinir; diğerininki "Sürdür" için kalır.
    pub(super) fn skip_list(&mut self) {
        if self.flow.phase != Phase::Review || self.run.total <= 1 {
            return;
        }
        let empty = self
            .flow
            .review
            .as_ref()
            .is_none_or(|r| r.final_count() == 0 && r.undecided() == 0);
        self.save_review_state();
        if let Some(s) = self.run.session.clone() {
            s.end();
            if empty {
                on_store(move |st| {
                    if let Some(key) = s.key.get() {
                        let _ = st.delete_import_draft(key);
                    }
                });
            }
        }
        self.mark_current_done();
        if self.run.queue.is_empty() {
            self.close();
        } else {
            self.advance_batch();
        }
    }

    /// "İptal" / "Başa dön": ilerleme kaydedilir, hiç başlanmamış listelerin taslakları
    /// kalmaz; seçim ekranda durur. Sürdürülen bir aktarmada başlanmamış listelerin
    /// şarkıları yalnız depodadır: onlar dosyadan çıkınca silinir.
    pub(super) fn abandon_run(&mut self) {
        let Some(s) = &self.run.session else { return };
        s.end();
        self.run.queue.clear();
        self.run.total = 0;
        self.run.unsaved.clear();
        self.run.abandoned = true;
        if self.lists_in_memory() {
            self.drop_untouched();
        }
    }

    fn drop_untouched(&self) {
        if let Some(b) = self.run.batch.clone() {
            on_store(move |st| b.drop_untouched(st));
        }
    }

    /// Dosyadan çıkılıyor (kapatma, yeni kaynak): çalışan liste son hâliyle kaydedilir.
    pub(super) fn leave_files(&mut self) {
        if let Some(s) = &self.run.session {
            s.end();
        }
        if self.run.abandoned {
            self.drop_untouched();
        }
        self.run = FileRun::default();
        self.export_lists.clear();
    }

    /// "Bağlantıyla aktar": dosya bırakılır, bağlantı alanına dönülür.
    pub(super) fn leave_file(&mut self) {
        if self.flow.phase.step() != 0 || self.export_lists.is_empty() {
            return;
        }
        self.clear_export();
        self.flow.reset();
        if let Some(ui) = self.ui() {
            ui.global::<ImportState>().set_name(SharedString::new());
        }
        self.auto_name = SharedString::new();
        self.refresh_drafts();
        self.render();
    }

    /// "Liste 2/5" (tek listede boş).
    pub(super) fn batch_label(&self) -> String {
        if self.run.total > 1 {
            tf(
                "Liste {n}/{total}",
                &[
                    ("n", &(self.run.total - self.run.queue.len())),
                    ("total", &self.run.total),
                ],
            )
        } else {
            String::new()
        }
    }

    // --- Taslakta kullanıcı kararları ve görünür kayıt durumu ---

    /// Kayıt uyarısı (boşsa yok): çalışan liste ve sırada bekleyip yazılamayanlar.
    pub(super) fn save_note(&self) -> String {
        let mut notes = Vec::new();
        if let Some(s) = &self.run.session {
            notes.push(s.note());
        }
        if !self.run.unsaved.is_empty() {
            notes.push(tn(
                "{n} liste kaydedilemedi; uygulama kapanırsa bu listeleri dosyadan yeniden seçmen gerekir.",
                self.run.unsaved.len(),
            ));
        }
        notes.retain(|n| !n.is_empty());
        notes.join("\n")
    }

    /// Kapatma penceresinin dayandığı durum: "kaydedildi" yalnız her şey yazıldıysa.
    pub(super) fn save_state(&self) -> i32 {
        match &self.run.session {
            None => SAVE_NONE,
            Some(_) if !self.run.unsaved.is_empty() => SAVE_FAILED,
            Some(s) => s.save_code(),
        }
    }

    pub(super) fn render_save(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        s.set_save_note(ui_text(&self.save_note()));
        s.set_save_state(self.save_state());
    }

    /// Gözden geçirme kararları ya da ad değişti: kısa bir bekleyişten sonra taslağa yazılır.
    pub(super) fn schedule_review_save(&mut self) {
        if self.flow.phase != Phase::Review {
            return;
        }
        let Some(s) = &self.run.session else { return };
        s.touch();
        self.render_save();
        self.review_timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(700),
            || with_ctl(|c| c.save_review_state()),
        );
    }

    /// Kullanıcı kararlarını ve yeni liste adını taslağa yazar (uygulama kapansa da kalır).
    /// Burada yalnız kararlar kopyalanır; taslak depo iş parçacığında yazılır.
    pub(super) fn save_review_state(&mut self) {
        self.review_timer.stop();
        let (Some(s), Some(rev)) = (&self.run.session, self.flow.review.as_ref()) else {
            return;
        };
        let name = self
            .ui()
            .map(|ui| ui.global::<ImportState>().get_name().to_string())
            .filter(|n| !n.trim().is_empty());
        s.set_decisions((rev.picks.iter().map(saved_pick).collect(), name));
        s.save_later();
    }

    /// Sonuç adımında X: bekleyen kararlar hemen kaydedilir, onay gerçek durumu gösterir.
    pub(super) fn ask_close(&mut self) {
        if self.flow.phase != Phase::Review {
            return;
        }
        self.save_review_state();
        self.render_save();
        if let Some(ui) = self.ui() {
            ui.global::<ImportState>().set_confirm_close(true);
        }
    }

    /// Taslaktan gelen kararları ve adı yeni sonuç ekranına koyar.
    pub(super) fn apply_restore(&mut self) {
        let restore = self
            .run
            .session
            .as_ref()
            .and_then(|s| lock(&s.restore).take());
        let Some((picks, name)) = restore else {
            return;
        };
        if let Some(rev) = self.flow.review.as_mut() {
            for (i, p) in picks.iter().enumerate() {
                rev.set_pick(i, pick_of(p));
            }
        }
        if let (Some(name), Some(ui)) = (name, self.ui()) {
            let s = ui.global::<ImportState>();
            self.auto_name = ui_text(&name);
            s.set_name(ui_text(&name));
        }
    }

    /// Dosya aktarmasına özgü alanları arayüze yazar.
    pub(super) fn render_files(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        let n = self.export_lists.len();
        let sel = (0..n)
            .map(|i| self.run.sel.get(i).copied().unwrap_or(false))
            .collect::<Vec<_>>();
        let picked = sel.iter().filter(|&&on| on).count();
        s.set_export_selected(picked as i32);
        s.set_export_all(self.all_selected());
        s.set_export_sel(slint::ModelRc::new(slint::VecModel::from(sel)));
        s.set_batch_label(ui_text(&self.batch_label()));
        // Dosya başlığı: türü ve kaç listenin seçildiği (tek listede adı ve şarkı sayısı).
        s.set_file_title(super::kind_label(self.export_kind).into());
        s.set_file_meta(ui_text(&match self.export_lists.as_slice() {
            [] => String::new(),
            [one] => format!("{} · {}", one.name, tn("{n} şarkı", one.count)),
            _ => tf(
                "{total} listeden {n} tanesi seçili",
                &[("total", &n), ("n", &picked)],
            ),
        }));
        if !self.run.notice.is_empty() && self.flow.phase.step() == 0 {
            s.set_message(ui_text(&self.run.notice));
        }
        self.render_save();
    }

    // --- Yarım kalan aktarma ---

    /// Kayıtlı taslakları okur (eskileri temizler) ve kartı günceller.
    pub(super) fn refresh_drafts(&self) {
        on_store(|st| {
            let _ = st.prune_import_drafts();
            let cards = draft_cards(st);
            post_ctl(move |c| {
                c.drafts = cards;
                c.render_drafts();
            });
        });
    }

    /// Kartta gösterilen aktarma: en son çalışılan sıradaki listelerin hepsi.
    fn shown_drafts(&self) -> &[DraftCard] {
        let Some(first) = self.drafts.first() else {
            return &[];
        };
        let same = self.drafts.iter().take_while(|d| d.batch == first.batch);
        &self.drafts[..same.count()]
    }

    pub(super) fn render_drafts(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        let group = self.shown_drafts();
        s.set_draft_count(group.len() as i32);
        let Some(d) = group.first() else {
            s.set_draft_title(SharedString::new());
            s.set_draft_meta(SharedString::new());
            return;
        };
        let mut meta = format!(
            "{} · {}",
            tn("{n} şarkı", d.total as usize),
            tf("{done} tanesi tamamlandı", &[("done", &d.done)])
        );
        if group.len() > 1 {
            meta.push_str(" · ");
            meta.push_str(&tn("sırada {n} liste daha", group.len() - 1));
        }
        s.set_draft_title(ui_text(&d.title));
        s.set_draft_meta(ui_text(&meta));
    }

    /// "Sürdür": yarım kalan sıradaki listelerin hepsi, eşleşmemiş şarkılardan devam eder.
    pub(super) fn resume_draft(&mut self) {
        if self.flow.phase.step() != 0 || self.flow.phase == Phase::Inspecting {
            return;
        }
        let group = self.shown_drafts().to_vec();
        let Some(kind) = group.first().map(|d| d.kind) else {
            return;
        };
        self.clear_export();
        self.inspect_timer.stop();
        self.flow.reset();
        if let Some(ui) = self.ui() {
            let s = ui.global::<ImportState>();
            s.set_text(SharedString::new());
            s.set_name(SharedString::new());
            s.set_list_open(false);
        }
        self.export_kind = kind;
        self.export_lists = group
            .into_iter()
            .map(|d| ListEntry {
                name: d.title,
                count: d.total as usize,
                src: ListSrc::Stored(d.key),
            })
            .collect();
        self.run.sel = vec![true; self.export_lists.len()];
        // Sürdür açık bir kullanıcı eylemidir: eşleştirme hemen devam eder.
        self.begin_files();
    }

    /// "Sil" / "Hepsini sil": kartta gösterilen aktarmanın taslaklarını kaldırır.
    pub(super) fn discard_draft(&mut self) {
        let gone = self.shown_drafts().to_vec();
        self.drafts.drain(..gone.len());
        self.render_drafts();
        on_store(move |st| {
            for d in &gone {
                let _ = st.delete_import_draft(&d.key);
            }
        });
        self.refresh_drafts();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_import::{ImportItem, MatchBatch, MatchOutcome};
    use flowy_plugin_api::Track;
    use std::cell::RefCell;
    use std::io::Write;
    use std::rc::Rc;

    fn tmp(name: &str, bytes: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(name);
        std::fs::File::create(&p).unwrap().write_all(bytes).unwrap();
        (dir, p)
    }

    fn lists(l: Loaded) -> (SourceKind, Vec<PlaylistForMatching>, Vec<String>) {
        match l {
            Loaded::Lists {
                kind,
                lists,
                warnings,
            } => (kind, lists, warnings),
            Loaded::Failed(m) => panic!("failed: {m}"),
            _ => panic!("not lists"),
        }
    }

    fn failed(l: Loaded) -> String {
        match l {
            Loaded::Failed(m) => m,
            _ => panic!("expected failure"),
        }
    }

    #[test]
    fn files_are_routed_by_content_not_only_by_extension() {
        let cancel = AtomicBool::new(false);
        let (_d, p) = tmp("liste.csv", b"Track Name,Artist Name(s)\nSong,Band\n");
        let (kind, l, _) = lists(load_path(&p, &cancel));
        assert_eq!(kind, SourceKind::CsvFile);
        assert_eq!(l[0].tracks[0].title, "Song");
        // An Android copy without extension.
        let (_d, p) = tmp("document", b"#EXTM3U\n#EXTINF:10,A - B\nx.mp3\n");
        assert_eq!(lists(load_path(&p, &cancel)).0, SourceKind::M3u);
        let (_d, p) = tmp("notes.txt", b"Band - Song\nBand2 - Song2\n");
        assert_eq!(lists(load_path(&p, &cancel)).0, SourceKind::PlainText);
        // Share files go to their own reader (and are validated there).
        let (_d, p) = tmp("x.flowy-share", b"not a share file");
        assert!(matches!(load_path(&p, &cancel), Loaded::Share(Err(_))));
        // A JSON that is no Spotify export, and a broken archive, give calm errors.
        let (_d, p) = tmp("data.json", b"{\"a\":1}");
        assert!(!failed(load_path(&p, &cancel)).is_empty());
        let (_d, p) = tmp("a.zip", b"PK\x03\x04garbage");
        assert!(!failed(load_path(&p, &cancel)).is_empty());
        // Missing file.
        let missing = std::path::Path::new("Z:/does/not/exist.csv");
        assert_eq!(
            failed(load_path(missing, &cancel)),
            file_error_text(&FileError::Unreadable)
        );
    }

    #[test]
    fn every_error_and_warning_has_text() {
        for e in [
            FileError::Unreadable,
            FileError::TooLarge(16 * 1024 * 1024),
            FileError::Binary,
            FileError::Empty,
            FileError::Unrecognized,
            FileError::NoTracks,
            FileError::Malformed,
            FileError::XmlForbidden,
            FileError::TooComplex,
        ] {
            assert!(!file_error_text(&e).is_empty(), "{e:?}");
        }
        assert!(file_error_text(&FileError::Cancelled).is_empty());
        assert!(file_error_text(&FileError::TooLarge(16 * 1024 * 1024)).contains("16"));
        for w in [
            FileWarning::SkippedRows(3),
            FileWarning::DuplicatesMerged(2),
            FileWarning::ListTruncated {
                name: "L".into(),
                total: 60_000,
            },
            FileWarning::ListsDropped(5),
            FileWarning::NonAudioSkipped(1),
            FileWarning::LibraryTruncated,
        ] {
            let text = file_warning_text(&w);
            assert!(!text.is_empty() && !text.contains('{'), "{w:?}: {text}");
        }
    }

    fn src(i: usize) -> SourceTrack {
        SourceTrack {
            title: format!("Song {i}"),
            artists: vec![format!("Artist {i}")],
            album: None,
            duration_ms: None,
            isrc: None,
            spotify_id: None,
        }
    }

    fn yt(i: usize) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: format!("yt{i}"),
            title: format!("Song {i}"),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn matched(i: usize) -> MatchOutcome {
        MatchOutcome::Matched {
            track: yt(i),
            confidence: 0.95,
        }
    }

    thread_local! {
        /// Testin geçici deposu: `on_store` işleri burada hemen çalışır.
        pub(in super::super) static STORE: RefCell<Option<Rc<Store>>> = const { RefCell::new(None) };
    }

    fn use_store() -> Rc<Store> {
        let st = Rc::new(Store::open_in_memory().unwrap());
        STORE.with(|s| *s.borrow_mut() = Some(st.clone()));
        st
    }

    fn ctl() -> ImportCtl {
        ImportCtl {
            ui: slint::Weak::default(),
            flow: super::super::Flow::default(),
            importer: None,
            abort: None,
            inspect_timer: slint::Timer::default(),
            export_lists: Vec::new(),
            export_pick: 0,
            export_kind: SourceKind::M3u,
            file_notes: String::new(),
            drafts: Vec::new(),
            run: FileRun::default(),
            review_timer: slint::Timer::default(),
            export_cancel: None,
            previewing: false,
            auto_name: SharedString::new(),
            preview: super::super::PreviewTracker::default(),
        }
    }

    fn named(name: &str, n: usize) -> PlaylistForMatching {
        PlaylistForMatching {
            name: name.into(),
            description: None,
            tracks: (0..n).map(src).collect(),
        }
    }

    /// `n` listeli dosya okunmuş, ilki seçili.
    fn with_lists(n: usize) -> ImportCtl {
        let mut c = ctl();
        c.export_lists = (0..n)
            .map(|i| ListEntry::from_file(named(&format!("Liste {i}"), 3)))
            .collect();
        c.run.sel = vec![false; n];
        c.run.sel[0] = true;
        c.select_export(0);
        c
    }

    fn session(c: &ImportCtl) -> Arc<Session> {
        c.run.session.clone().expect("çalışan liste")
    }

    /// Çalışan listenin eşleştirmesi bitti: `outcomes[i]` kaynak `i` sonucudur.
    fn matched_all(c: &mut ImportCtl, outcomes: Vec<MatchOutcome>) {
        let s = session(c);
        for (i, o) in outcomes.into_iter().enumerate() {
            s.record(i, o);
        }
        let r = s.finish(
            &[],
            MatchBatch {
                items: vec![],
                stopped: None,
            },
        );
        s.save_later();
        c.flow.review = Some(super::super::Review::new(r));
        c.flow.phase = Phase::Review;
        c.apply_restore();
    }

    /// "Listeyi oluştur" depo işinin aynısı.
    fn create(st: &Store, c: &mut ImportCtl) -> i64 {
        let rev = c.flow.review.clone().unwrap();
        let plan = super::super::create_plan(&rev).unwrap();
        let s = session(c);
        let id = super::super::persist_session_import(st, &rev.title, &plan, Some(&s)).unwrap();
        c.created(super::super::CreatedList::new(
            id,
            rev.title.clone(),
            plan.tracks.len(),
            plan.known,
            false,
        ));
        id
    }

    fn titles(st: &Store) -> Vec<String> {
        st.import_drafts().into_iter().map(|d| d.title).collect()
    }

    fn drafts_of(st: &Store) -> Vec<DraftCard> {
        draft_cards(st)
    }

    #[test]
    fn a_link_import_never_touches_an_old_file_draft() {
        let st = use_store();
        let mut c = with_lists(1);
        c.begin_files();
        assert_eq!(titles(&st), ["Liste 0"]);
        // Leaving the file drops the session; a link import has none to create with.
        c.clear_export();
        assert!(c.run.session.is_none() && c.export_lists.is_empty());
        assert_eq!(c.save_state(), SAVE_NONE);
        assert_eq!(titles(&st), ["Liste 0"], "the interrupted import stays");
    }

    #[test]
    fn importing_the_same_file_again_makes_a_new_list_but_one_run_makes_one() {
        let st = use_store();
        let mut ids = vec![];
        for _ in 0..2 {
            let mut c = with_lists(1);
            c.begin_files();
            matched_all(&mut c, (0..3).map(matched).collect());
            let (s, rev) = (session(&c), c.flow.review.clone().unwrap());
            let plan = super::super::create_plan(&rev).unwrap();
            let make =
                || super::super::persist_session_import(&st, "Liste 0", &plan, Some(&s)).unwrap();
            let id = make();
            assert_eq!(make(), id, "double creation in one run");
            ids.push(id);
            assert!(st.import_drafts().is_empty());
            // A late save of the finished run does not bring its draft back.
            s.closed.store(false, Ordering::Relaxed);
            s.write(&st);
            assert!(st.import_drafts().is_empty());
        }
        assert_ne!(ids[0], ids[1]);
        assert_eq!(st.playlists().unwrap().len(), 2);
    }

    #[test]
    fn a_cancelled_run_never_brings_back_a_deleted_draft() {
        let st = use_store();
        let mut c = with_lists(1);
        c.begin_files();
        let s = session(&c);
        s.record(0, matched(0));
        c.flow.phase = Phase::Matching { done: 1, total: 3 };
        c.cancel();
        // The progress was kept, then the user deletes it ("Sil").
        c.drafts = drafts_of(&st);
        assert_eq!(c.drafts[0].done, 1);
        c.discard_draft();
        assert!(st.import_drafts().is_empty());
        // Whatever the old run still does, nothing comes back.
        s.record(1, matched(1));
        s.save_later();
        s.closed.store(false, Ordering::Relaxed);
        s.save_later();
        assert!(st.import_drafts().is_empty());
    }

    #[test]
    fn retry_and_resume_keep_finished_songs_and_never_duplicate() {
        let st = use_store();
        let mut c = with_lists(1);
        c.begin_files();
        let first = session(&c);
        first.record(0, matched(0));
        first.record(1, matched(1));
        // "Tekrar dene" on the same list: finished songs stay, only the rest is searched.
        c.flow.phase = Phase::Inspected(c.flow.source.clone().unwrap());
        let again = c.new_session(None).unwrap();
        assert_eq!(again.open(Some(&st)).unwrap().pending, [2]);
        // The replaced run may not write any more, and its number is older anyway.
        first.closed.store(false, Ordering::Relaxed);
        first.write(&st);
        assert_eq!(first.save_code(), SAVE_FAILED);
        // After a restart only the stored state is left; reading the same file again
        // continues from it instead of overwriting it.
        let mut c2 = with_lists(1);
        c2.begin_files();
        assert_eq!(st.import_drafts()[0].done, 2);
        let s2 = session(&c2);
        s2.record(2, matched(2));
        let r = s2.finish(
            &[],
            MatchBatch {
                items: vec![],
                stopped: None,
            },
        );
        let ids: Vec<_> = r
            .items
            .iter()
            .map(|i| i.outcome.track().unwrap().id.clone())
            .collect();
        assert_eq!(ids, ["yt0", "yt1", "yt2"]);
        assert!(!r.truncated);
    }

    #[test]
    fn a_finished_batch_is_applied_over_the_pending_songs_only() {
        let st = use_store();
        let mut c = with_lists(1);
        c.begin_files();
        let s = session(&c);
        s.record(1, matched(1));
        let r = s.finish(
            &[0, 2],
            MatchBatch {
                items: [0, 2]
                    .map(|i| ImportItem {
                        source: src(i),
                        outcome: matched(i),
                    })
                    .to_vec(),
                stopped: None,
            },
        );
        assert_eq!(r.items.len(), 3);
        assert!(r.items.iter().all(|i| i.outcome.track().is_some()));
        s.save_later();
        assert_eq!(st.import_drafts()[0].done, 3);
    }

    #[test]
    fn several_lists_can_be_ticked_and_are_capped() {
        let mut c = with_lists(3);
        assert_eq!(c.run.selected(), [0]);
        c.toggle_export(2);
        assert_eq!(c.run.selected(), [0, 2]);
        c.toggle_export(0);
        assert_eq!(c.run.selected(), [2]);
        c.select_all_export();
        assert_eq!(c.run.selected(), [0, 1, 2]);
        c.select_all_export();
        assert!(c.run.selected().is_empty());
        // More lists than the cap: the same button selects the cap and then clears it.
        let mut big = with_lists(MAX_BATCH_LISTS + 15);
        big.select_all_export();
        assert_eq!(big.run.selected().len(), MAX_BATCH_LISTS);
        assert!(big.all_selected());
        // Ticking one more is refused with a message; the source is still ready to start.
        big.toggle_export(MAX_BATCH_LISTS + 1);
        assert_eq!(big.run.selected().len(), MAX_BATCH_LISTS);
        assert!(!big.run.notice.is_empty());
        assert!(matches!(big.flow.phase, Phase::Inspected(_)));
        big.select_all_export();
        assert!(big.run.selected().is_empty());
        assert!(!big.all_selected() && big.run.notice.is_empty());
    }

    #[test]
    fn no_ticked_list_means_no_source() {
        let mut c = with_lists(2);
        assert!(c.flow.shown_source().is_some());
        c.toggle_export(0);
        assert!(c.flow.source.is_none() && c.flow.shown_source().is_none());
        // Starting does nothing (and does not try to read an empty link).
        c.submit();
        assert_eq!(c.flow.phase, Phase::Empty);
        c.toggle_export(1);
        assert_eq!(c.flow.shown_source().unwrap().title, "Liste 1");
    }

    #[test]
    fn a_batch_runs_the_ticked_lists_in_order_and_saves_the_waiting_ones() {
        let st = use_store();
        let mut c = with_lists(4);
        c.run.sel = vec![true, false, true, true];
        c.begin_files();
        assert_eq!((c.run.total, c.run.current), (3, Some(0)));
        assert_eq!(c.run.queue, [2, 3]);
        assert_eq!(c.batch_label(), "Liste 1/3");
        assert_eq!(titles(&st), ["Liste 0", "Liste 2", "Liste 3"]);
        let batch = st.import_drafts()[0].batch;
        assert!(st.import_drafts().iter().all(|d| d.batch == batch));
        // The first list is created: the next one starts, nothing is left of the first.
        matched_all(&mut c, (0..3).map(matched).collect());
        create(&st, &mut c);
        assert_eq!((c.run.current, c.export_pick), (Some(2), 2));
        assert_eq!(c.run.selected(), [2, 3]);
        assert_eq!(c.batch_label(), "Liste 2/3");
        assert_eq!(titles(&st), ["Liste 2", "Liste 3"]);
        matched_all(&mut c, (0..3).map(matched).collect());
        create(&st, &mut c);
        matched_all(&mut c, (0..3).map(matched).collect());
        create(&st, &mut c);
        assert!(st.import_drafts().is_empty());
        assert_eq!(st.playlists().unwrap().len(), 3);
        assert!(c.export_lists.is_empty(), "the window closed");
    }

    #[test]
    fn starting_a_batch_keeps_the_progress_a_list_already_has() {
        let st = use_store();
        // An earlier import of "Liste 1" stopped after two songs.
        let mut old = with_lists(2);
        old.run.sel = vec![false, true];
        old.begin_files();
        session(&old).record(0, matched(0));
        session(&old).record(1, matched(1));
        old.close();
        assert_eq!(st.import_drafts()[0].done, 2);
        // The same file again, both lists: the waiting one keeps its two songs.
        let mut c = with_lists(2);
        c.run.sel = vec![true, true];
        c.begin_files();
        let d = st.import_drafts();
        assert_eq!(
            d.iter()
                .map(|d| (d.title.as_str(), d.done))
                .collect::<Vec<_>>(),
            [("Liste 0", 0), ("Liste 1", 2)]
        );
        // And it continues from them when its turn comes.
        matched_all(&mut c, (0..3).map(matched).collect());
        create(&st, &mut c);
        assert_eq!(lock(&session(&c).draft).as_ref().unwrap().pending(), [2]);
    }

    #[test]
    fn an_interrupted_batch_continues_as_a_whole_after_a_restart() {
        let st = use_store();
        let mut c = with_lists(4);
        c.run.sel = vec![true; 4];
        c.begin_files();
        matched_all(&mut c, (0..3).map(matched).collect());
        create(&st, &mut c);
        // The window is closed during the second list.
        session(&c).record(0, matched(0));
        c.close();
        assert_eq!(titles(&st), ["Liste 1", "Liste 2", "Liste 3"]);
        // A new start of the app: one card for all three, one click continues.
        let mut c = ctl();
        c.drafts = drafts_of(&st);
        assert_eq!(c.shown_drafts().len(), 3);
        c.resume_draft();
        assert_eq!(c.batch_label(), "Liste 1/3");
        for i in 1..4 {
            assert_eq!(c.flow.source.as_ref().unwrap().title, format!("Liste {i}"));
            let done = lock(&session(&c).draft).as_ref().unwrap().done();
            assert_eq!(done, usize::from(i == 1), "Liste {i}");
            matched_all(&mut c, (0..3).map(matched).collect());
            create(&st, &mut c);
        }
        assert!(st.import_drafts().is_empty());
        assert_eq!(st.playlists().unwrap().len(), 4);
    }

    #[test]
    fn a_list_without_matches_can_be_skipped() {
        let st = use_store();
        let mut c = with_lists(3);
        c.run.sel = vec![true; 3];
        c.begin_files();
        matched_all(&mut c, vec![MatchOutcome::NotFound; 3]);
        assert_eq!(c.flow.review.as_ref().unwrap().final_count(), 0);
        c.skip_list();
        // Nothing to keep of it; the next list runs.
        assert_eq!(c.run.current, Some(1));
        assert_eq!(titles(&st), ["Liste 1", "Liste 2"]);
        // A skipped list that has matches keeps its work for later.
        matched_all(&mut c, (0..3).map(matched).collect());
        c.skip_list();
        assert_eq!(c.run.current, Some(2));
        assert_eq!(titles(&st), ["Liste 1", "Liste 2"]);
        // Skipping the last one closes the window.
        matched_all(&mut c, vec![MatchOutcome::NotFound; 3]);
        c.skip_list();
        assert!(c.export_lists.is_empty());
        assert_eq!(titles(&st), ["Liste 1"]);
        assert_eq!(st.import_drafts()[0].done, 3);
    }

    #[test]
    fn cancelling_leaves_no_untouched_drafts() {
        let st = use_store();
        let mut c = with_lists(10);
        c.run.sel = vec![true; 10];
        c.begin_files();
        assert_eq!(st.import_drafts().len(), 10);
        c.flow.phase = Phase::Matching { done: 0, total: 3 };
        c.cancel();
        assert!(st.import_drafts().is_empty());
        assert_eq!(c.run.selected().len(), 10, "the selection stays on screen");
        // Started again and cancelled after one song: only that list is kept.
        c.begin_files();
        session(&c).record(0, matched(0));
        c.flow.phase = Phase::Matching { done: 1, total: 3 };
        c.cancel();
        c.close();
        assert_eq!(titles(&st), ["Liste 0"]);
        // A continued batch: its waiting lists live only in the store, so they can still be
        // started after "İptal" and go when the window closes.
        let mut c = with_lists(3);
        c.run.sel = vec![false, true, true];
        c.begin_files();
        c.close();
        let mut c = ctl();
        c.drafts = drafts_of(&st);
        assert_eq!(c.shown_drafts().len(), 2);
        c.resume_draft();
        c.flow.phase = Phase::Matching { done: 0, total: 3 };
        c.cancel();
        c.toggle_export(0);
        c.begin_files();
        assert_eq!(session(&c).save_code(), SAVE_OK);
        assert_eq!(c.flow.source.as_ref().unwrap().title, "Liste 2");
        c.flow.phase = Phase::Matching { done: 0, total: 3 };
        c.cancel();
        c.close();
        assert_eq!(titles(&st), ["Liste 0"]);
    }

    #[test]
    fn a_deleted_or_damaged_draft_is_reported_and_the_others_stay_selected() {
        let st = use_store();
        let mut c = with_lists(2);
        c.run.sel = vec![true, true];
        c.begin_files();
        c.close();
        let mut c = ctl();
        c.drafts = drafts_of(&st);
        st.delete_import_draft(&c.drafts[0].key).unwrap();
        c.resume_draft();
        assert!(session(&c).open(Some(&st)).is_err());
        c.flow.phase = Phase::Matching { done: 0, total: 3 };
        c.open_failed(c.flow.seq);
        assert!(!c.run.notice.is_empty());
        assert_eq!(c.run.selected(), [1]);
        assert_eq!(titles(&st), ["Liste 1"]);
    }

    #[test]
    fn review_decisions_and_the_typed_name_come_back_after_a_restart() {
        let st = use_store();
        let uncertain = |i| MatchOutcome::Uncertain {
            best: yt(i),
            confidence: 0.5,
            alternatives: vec![yt(i + 10)],
        };
        let mut c = with_lists(1);
        // The name typed before matching is in the draft from the start.
        c.flow.phase = Phase::Inspected(c.flow.source.clone().unwrap());
        let s = c.new_session(Some("Benim adım".into())).unwrap();
        s.open(Some(&st)).unwrap();
        let stored = |st: &Store| {
            Draft::decode(&st.import_draft_state(&st.import_drafts()[0].key).unwrap()).unwrap()
        };
        assert_eq!(stored(&st).name.as_deref(), Some("Benim adım"));
        matched_all(&mut c, (0..3).map(uncertain).collect());
        let rev = c.flow.review.as_mut().unwrap();
        assert!(rev.set_pick(0, Pick::Chosen(vec![0, 1])));
        assert!(rev.set_pick(1, Pick::Nothing));
        c.save_review_state();
        assert_eq!(
            stored(&st).picks,
            [
                SavedPick::Chosen(vec![0, 1]),
                SavedPick::Nothing,
                SavedPick::Undecided
            ]
        );
        c.close();
        // After a restart the review shows them again.
        let mut c = ctl();
        c.drafts = drafts_of(&st);
        c.resume_draft();
        matched_all(&mut c, vec![]);
        let rev = c.flow.review.as_ref().unwrap();
        assert_eq!(rev.picks[0], Pick::Chosen(vec![0, 1]));
        assert_eq!(rev.picks[1], Pick::Nothing);
        assert_eq!(rev.picks[2], Pick::Undecided);
        assert!(lock(&session(&c).restore).is_none(), "applied once");
    }

    #[test]
    fn the_save_state_says_saved_only_when_everything_was_written() {
        let st = use_store();
        let mut c = with_lists(1);
        c.begin_files();
        assert_eq!(c.save_state(), SAVE_OK);
        assert!(c.save_note().is_empty());
        matched_all(&mut c, (0..3).map(matched).collect());
        // A decision that is not written yet is not "saved".
        session(&c).touch();
        assert_eq!(c.save_state(), SAVE_PENDING);
        // An older save that runs meanwhile does not contain it either.
        session(&c).write(&st);
        assert_eq!(c.save_state(), SAVE_PENDING);
        c.save_review_state();
        assert_eq!(c.save_state(), SAVE_OK);
        // The draft grows beyond the limit during the review: the user sees it, and the
        // note names the last good checkpoint.
        if let Some(d) = lock(&session(&c).draft).as_mut() {
            d.title = "x".repeat(flowy_import::draft::MAX_DRAFT_BYTES + 1);
        }
        c.save_review_state();
        assert_eq!(c.save_state(), SAVE_FAILED);
        assert!(c.save_note().contains("3/3"), "{}", c.save_note());
        assert_ne!(save_note_text(None, 10), save_note_text(Some(4), 10));
        // Without a store nothing is claimed.
        let mut c = with_lists(1);
        let s = c.new_session(None).unwrap();
        assert_eq!(s.open(None).unwrap().pending, [0, 1, 2]);
        assert_eq!(c.save_state(), SAVE_FAILED);
        assert!(!c.save_note().is_empty());
    }

    #[test]
    fn waiting_lists_that_do_not_fit_are_reported_and_the_saved_ones_stay() {
        let st = use_store();
        let mut c = ctl();
        // 8 lists of about 14 MiB: more than the store keeps in all.
        c.export_lists = (0..8)
            .map(|i| {
                let mut l = named(&format!("Büyük {i}"), 1);
                l.tracks = (0..15)
                    .map(|k| SourceTrack {
                        title: format!("{k}{}", "x".repeat(950_000)),
                        ..src(k)
                    })
                    .collect();
                ListEntry::from_file(l)
            })
            .collect();
        c.run.sel = vec![true; 8];
        c.select_export(0);
        c.begin_files();
        let saved = st.import_drafts().len();
        assert!((2..8).contains(&saved), "{saved}");
        assert_eq!(c.run.unsaved.len(), 8 - saved);
        assert_eq!(c.save_state(), SAVE_FAILED);
        assert!(!c.save_note().is_empty());
        assert!(titles(&st).contains(&"Büyük 0".to_owned()));
    }

    #[test]
    fn large_lists_do_no_serializing_or_hashing_on_the_calling_thread() {
        // Without a store nothing runs behind `on_store`: whatever happens here happens on
        // the UI thread. The draft (hash, JSON) must not exist after these calls.
        STORE.with(|s| *s.borrow_mut() = None);
        let mut c = ctl();
        c.export_lists = vec![ListEntry::from_file(named("L", 50_000))];
        c.run.sel = vec![true];
        c.select_export(0);
        c.begin_files();
        let s = session(&c);
        assert!(lock(&s.draft).is_none() && s.key.get().is_none());
        s.open(None).unwrap();
        matched_all(&mut c, (0..50_000).map(matched).collect());
        c.save_review_state();
        // The decisions wait for the store thread; the draft was not touched.
        assert!(lock(&s.decisions).is_some());
        assert!(lock(&s.draft).as_ref().unwrap().picks.is_empty());
    }

    #[test]
    fn many_warnings_do_not_push_the_lists_away() {
        let w: Vec<String> = (0..15).map(|i| format!("u{i}")).collect();
        assert_eq!(short_notes(&w), "u0\nu1\nu2\n+12");
        assert_eq!(short_notes(&w[..2]), "u0\nu1");
    }
}
