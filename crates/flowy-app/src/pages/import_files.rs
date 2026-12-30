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
        // Boru ya da aygıt dosyası açılmaz: okuma sonsuza dek bekleyebilirdi.
        let Ok((mut f, _)) = flowy_import::formats::open_regular(path) else {
            return Loaded::Failed(file_error_text(&FileError::Unreadable));
        };
        let mut head = [0u8; 4];
        f.read_exact(&mut head).is_ok() && &head == b"PK\x03\x04"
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

/// Taslak işlerinin depoya erişimi. Depo iş parçacığı bütün uygulamanındır: oraya yalnız
/// kısa SQLite işleri gider; kopyalama, özet ve JSON taslak iş parçacığında kalır.
pub(super) struct Drafts {
    /// Depoya ulaşılamıyor: aktarma kayıtsız yürür.
    pub off: bool,
}

impl Drafts {
    /// `f` depo iş parçacığında çalışır, sonucu beklenir; her çağrı kuyruğa ayrı girer, araya
    /// başka depo işleri girebilir. `None`: depo yok. Arayüz iş parçacığından çağrılmaz.
    fn run<R: Send + 'static>(&self, f: impl FnOnce(&Store) -> R + Send + 'static) -> Option<R> {
        if self.off {
            return None;
        }
        #[cfg(test)]
        return tests::run_in_store(f);
        #[cfg(not(test))]
        {
            let (tx, rx) = std::sync::mpsc::channel();
            super::post_pages(move |p| {
                p.store_job(move |st| {
                    let _ = tx.send(f(st));
                })
            });
            rx.recv().ok()
        }
    }
}

/// İşi taslak iş parçacığında, gönderildiği sırayla çalıştırır.
#[cfg(not(test))]
fn on_drafts(job: impl FnOnce(&Drafts) + Send + 'static) {
    type Job = Box<dyn FnOnce(&Drafts) + Send>;
    static QUEUE: OnceLock<std::sync::mpsc::Sender<Job>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let started = std::thread::Builder::new()
            .name("flowy-import-draft".into())
            .spawn(move || {
                for job in rx {
                    let run = std::panic::AssertUnwindSafe(|| job(&Drafts { off: false }));
                    if std::panic::catch_unwind(run).is_err() {
                        crate::warn("taslak işi durdu");
                    }
                }
            });
        if let Err(e) = started {
            crate::warn(format!("taslak iş parçacığı açılamadı: {e}"));
        }
        tx
    });
    let _ = queue.send(Box::new(job));
}

/// Testte iş hemen çalışır; `tests::HELD` doluyken bekletilir.
#[cfg(test)]
fn on_drafts(job: impl FnOnce(&Drafts) + Send + 'static) {
    let held = tests::HELD.with(|h| h.borrow().is_some());
    if held {
        tests::HELD.with(|h| h.borrow_mut().as_mut().unwrap().push(Box::new(job)));
    } else {
        job(&Drafts { off: false });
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
    /// Şarkılar depodaki taslakta (anahtarı): sürdürülen ya da güvenle yazılmış liste.
    Stored(String),
    /// Aktarıldı ya da eklenecek şarkısı yoktu: verisi bırakıldı, yeniden seçilemez.
    Done,
}

impl ListSrc {
    fn same(&self, other: &ListSrc) -> bool {
        match (self, other) {
            (ListSrc::File(a), ListSrc::File(b)) => Arc::ptr_eq(a, b),
            (ListSrc::Stored(a), ListSrc::Stored(b)) => a == b,
            _ => false,
        }
    }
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

/// Taslağın JSON'u (uzun listede ağır iş): depo ve arayüz iş parçacığında çağrılmaz.
fn encode(d: &Draft) -> Option<String> {
    #[cfg(test)]
    tests::count_encode();
    d.encode()
}

/// Birlikte başlatılan listeler. Numarayı depo verir (ilk gerektiğinde, bir kez).
#[derive(Default)]
pub(super) struct Batch {
    id: AtomicI64,
    /// Yazılan (anahtarıyla) ve yazılamayan listeler; arayüz `collect_queued` ile alır.
    queued: Mutex<Vec<(ListSrc, Option<String>)>>,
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

    /// Sırasını bekleyen listeyi taslak olarak yazar.
    fn queue(self: &Arc<Self>, db: &Drafts, kind: SourceKind, pos: usize, src: ListSrc) {
        let me = self.clone();
        let written = match &src {
            ListSrc::Done => return,
            ListSrc::Stored(key) => {
                let key = key.clone();
                db.run(move |st| {
                    let ok = st.attach_import_draft(me.id(st)?, pos as i64, &key)?;
                    anyhow::Ok(ok.then_some(key))
                })
            }
            ListSrc::File(l) => {
                let d = fresh_draft(kind, l);
                let (key, json) = (d.key(), encode(&d));
                let (title, total) = (d.title, d.sources.len() as u32);
                json.and_then(|json| {
                    db.run(move |st| {
                        let state = ImportDraftState {
                            key: &key,
                            kind: &format!("{kind:?}"),
                            title: &title,
                            total,
                            done: 0,
                            state_json: &json,
                        };
                        let saved = st.queue_import_draft(me.id(st)?, pos as i64, state)?;
                        Ok((saved == DraftSave::Saved).then_some(key))
                    })
                })
            }
        };
        let key = match written {
            Some(Ok(key)) => key,
            Some(Err(e)) => {
                crate::warn(format!("sıradaki liste kaydedilemedi: {e:#}"));
                None
            }
            None => None,
        };
        self.report(src, key);
    }

    fn report(&self, src: ListSrc, key: Option<String>) {
        lock(&self.queued).push((src, key));
        post_ctl(|c| c.collect_queued());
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
    /// Taslağın bu hâli için yapılacak iş kalmadı (yazıldı ya da hiç sığmaz): taslak
    /// değişmedikçe yeniden JSON yapılmaz.
    settled: Option<u64>,
}

/// Taslağa işlenmeyi bekleyen kararlar. "Kayıt sırada" bayrağı aynı kilittedir: kararı koyan
/// ile alan birbirini kaçıramaz.
#[derive(Default)]
struct Pending {
    queued: bool,
    /// Kararların sürümü ve kendisi.
    latest: Option<(u64, Decisions)>,
}

/// `Session::save_code` değerleri; `ImportState.save-state` ile aynı.
pub(super) const SAVE_NONE: i32 = 0;
pub(super) const SAVE_PENDING: i32 = 1;
pub(super) const SAVE_OK: i32 = 2;
pub(super) const SAVE_FAILED: i32 = 3;
/// Eklenecek şarkı yok: taslak saklanmaz.
pub(super) const SAVE_EMPTY: i32 = 4;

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
    name: String,
    count: usize,
    /// Taslak ilk kez yazılınca bırakılır (şarkılar artık depoda ve `draft` içinde).
    src: Mutex<Option<ListSrc>>,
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
    /// Depo yazımı reddetti (satır başkasının ya da silinmiş): bir daha denenmez.
    refused: AtomicBool,
    /// Bitti (liste oluştu, vazgeçildi, pencere kapandı): artık yazmaz.
    closed: AtomicBool,
    /// Taslağın içeriği her değiştiğinde artar.
    changes: AtomicU64,
    /// Kullanıcının son değişikliğinin sürümü.
    wanted: AtomicU64,
    decisions: Mutex<Pending>,
    /// Taslağa işlenmiş son karar sürümü.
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
            name: entry.name,
            count: entry.count,
            src: Mutex::new(Some(entry.src)),
            batch,
            pos,
            typed_name,
            seed: Mutex::new(seed),
            draft: Mutex::new(None),
            key: OnceLock::new(),
            run: AtomicI64::new(0),
            claimed: AtomicBool::new(false),
            refused: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            changes: AtomicU64::new(0),
            wanted: AtomicU64::new(0),
            decisions: Mutex::default(),
            merged: AtomicU64::new(0),
            saved: Mutex::new(SaveResult::default()),
            restore: Mutex::new(None),
        })
    }

    /// Taslağı kurar: bu penceredeki önceki deneme, depodaki yarım kalan ya da dosya;
    /// hangisinde daha çok emek varsa. Depo yoksa aktarma kayıtsız yürür.
    pub fn open(self: &Arc<Self>, db: &Drafts) -> Result<Opened, Damaged> {
        let seed = lock(&self.seed).take();
        let seed = seed.and_then(|s| lock(&s.draft).as_ref().cloned());
        let src = lock(&self.src).clone();
        let (key, mine) = match (seed, src) {
            (Some(d), _) => (d.key(), Some(d)),
            (None, Some(ListSrc::File(l))) => {
                let d = fresh_draft(self.kind, &l);
                (d.key(), Some(d))
            }
            (None, Some(ListSrc::Stored(k))) => (k, None),
            (None, Some(ListSrc::Done) | None) => return Err(Damaged),
        };
        let k = key.clone();
        let json = db.run(move |st| st.import_draft_state(&k)).flatten();
        let stored = json.and_then(|json| {
            let d = Draft::decode(&json);
            if d.is_none() {
                // Bozuk ya da başka sürümden kalmış.
                let k = key.clone();
                db.run(move |st| st.delete_import_draft(&k).is_ok());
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
        self.write(db);
        Ok(opened)
    }

    /// `open`, taslak iş parçacığında. Arayüz iş parçacığından çağrılır; böylece sonradan
    /// gönderilen "sil" ya da "vazgeç" işi her zaman bundan sonra çalışır.
    pub fn open_later(self: &Arc<Self>) -> OpenReply {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let me = self.clone();
        on_drafts(move |db| {
            let _ = tx.send(me.open(db));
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
            self.changes.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Eşleştirme sonucundaki hâl: taslaktan sonuç. Önceden biten şarkılar taslakta durur.
    pub fn finish(
        &self,
        pending: &[usize],
        batch: flowy_import::MatchBatch,
    ) -> flowy_import::ImportResult {
        let mut guard = lock(&self.draft);
        let d = guard.get_or_insert_with(|| Draft::new(self.kind, self.name.clone(), vec![]));
        d.apply_batch(pending, batch.items);
        self.changes.fetch_add(1, Ordering::Relaxed);
        let mut r = d.to_result(batch.stopped);
        r.truncated = self.count > r.items.len();
        r
    }

    /// Taslağın şu anki hâlini kaydeder (taslak iş parçacığında; depoya yalnız hazır JSON
    /// gider). Satır en çok bir kez üstlenilir: reddedilen çalışma bir daha yazmaz, yer
    /// olmadığı için yazılamayan ise çalışma kapanana kadar yeniden dener.
    fn write(self: &Arc<Self>, db: &Drafts) {
        let latest = {
            let mut p = lock(&self.decisions);
            p.queued = false;
            if self.closed.load(Ordering::Relaxed) || self.key.get().is_none() {
                return;
            }
            p.latest.take()
        };
        let mut guard = lock(&self.draft);
        let (Some(key), Some(d)) = (self.key.get().cloned(), guard.as_mut()) else {
            return;
        };
        if let Some((version, (picks, name))) = latest
            && picks.len() == d.sources.len()
        {
            if d.picks != picks || d.name != name {
                d.picks = picks;
                d.name = name;
                self.changes.fetch_add(1, Ordering::Relaxed);
            }
            self.merged.store(version, Ordering::Relaxed);
        }
        let version = self.merged.load(Ordering::Relaxed);
        let stamp = self.changes.load(Ordering::Relaxed);
        if self.refused.load(Ordering::Relaxed) || lock(&self.saved).settled == Some(stamp) {
            // Yeni bir şey yok (ya da yazma hakkı yok): yalnız karar sürümü ilerler.
            lock(&self.saved).version = version;
            post_ctl(|c| c.render_save());
            return;
        }
        let (json, title, total, done) = (encode(d), d.title.clone(), d.total(), d.done());
        drop(guard);
        let fits = json.is_some();
        let me = self.clone();
        let result = json.and_then(|json| {
            db.run(move |st| {
                // Liste bu arada oluşturulduysa çalışma aynı depo işinde kapandı.
                if me.closed.load(Ordering::Relaxed) {
                    return Ok(DraftSave::Refused);
                }
                let run = me.run_id(st)?;
                let state = ImportDraftState {
                    key: &key,
                    kind: &format!("{:?}", me.kind),
                    title: &title,
                    total: total as u32,
                    done: done as u32,
                    state_json: &json,
                };
                if me.claimed.load(Ordering::Relaxed) {
                    st.save_import_draft(run, state)
                } else {
                    st.claim_import_draft(run, me.batch.id(st)?, me.pos as i64, state)
                }
            })
        });
        let saved = matches!(result, Some(Ok(DraftSave::Saved)));
        match result {
            Some(Ok(DraftSave::Refused)) => self.refused.store(true, Ordering::Relaxed),
            Some(Err(e)) => crate::warn(format!("yarım kalan aktarma kaydedilemedi: {e:#}")),
            _ => {}
        }
        {
            let mut r = lock(&self.saved);
            r.failed = !saved;
            if saved || !fits {
                r.settled = Some(stamp);
            }
            if saved {
                r.last_done = Some(done);
                r.version = version;
            }
        }
        if saved && !self.claimed.swap(true, Ordering::Relaxed) {
            let src = lock(&self.src).take();
            if let (Some(src), Some(key)) = (src, self.key.get()) {
                self.batch.report(src, Some(key.clone()));
            }
        }
        post_ctl(|c| c.render_save());
    }

    /// Kaydı taslak iş parçacığına gönderir; bekleyen bir kayıt varsa yenisi eklenmez.
    pub fn save_later(self: &Arc<Self>) {
        if !std::mem::replace(&mut lock(&self.decisions).queued, true) {
            let me = self.clone();
            on_drafts(move |db| me.write(db));
        }
    }

    /// Kullanıcı bir kararı ya da adı değiştirdi; henüz kaydedilmedi.
    fn touch(&self) {
        self.wanted.fetch_add(1, Ordering::Relaxed);
    }

    fn set_decisions(&self, d: Decisions) {
        lock(&self.decisions).latest = Some((self.wanted.load(Ordering::Relaxed), d));
    }

    /// Bu çalışma artık yazmaz (liste oluşturuldu ya da yerini yenisi aldı).
    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }

    /// Çalışmayı kapatır; ardından gelen geç kayıtlar yok sayılır. Önce son hâl yazılır ya da
    /// (`discard`) saklanacak bir şey olmadığı için taslak silinir.
    fn end(self: &Arc<Self>, discard: bool) {
        let me = self.clone();
        on_drafts(move |db| {
            if discard {
                me.close();
                if let Some(key) = me.key.get().cloned() {
                    db.run(move |st| st.delete_import_draft(&key).is_ok());
                }
            } else {
                me.write(db);
                me.close();
            }
        });
    }

    fn note(&self) -> String {
        let r = *lock(&self.saved);
        if r.failed {
            let total = self.count.min(flowy_import::MAX_MATCH_TRACKS);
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
    /// Yarım kalan bir aktarma sürdürülüyor: bekleyen listeleri yalnız "Sil" siler.
    pub resumed: bool,
    /// Yeni aktarmadan vazgeçildi: dosyadan çıkınca el sürülmemiş taslaklar silinir (o ana
    /// kadar şarkılar yalnız orada olabilir, seçim ekranda durur).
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
    #[cfg(target_os = "linux")]
    pub(super) fn open_external(&mut self, path: std::path::PathBuf) {
        let Some(ui) = self.open(false) else { return };
        if self.flow.phase != Phase::Empty || !ui.global::<ImportState>().get_text().is_empty() {
            return;
        }
        let seq = self.begin_load(&ui);
        let cancel = self.export_cancel.clone().unwrap_or_default();
        let started = std::thread::Builder::new()
            .name("flowy-import-file".into())
            .spawn(move || {
                let loaded = if path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                    load_path(&path, &cancel)
                } else {
                    Loaded::Failed(file_error_text(&FileError::Unreadable))
                };
                post_ctl(move |c| c.loaded(seq, loaded));
            });
        if started.is_err() {
            self.clear_export();
            self.flow.phase = Phase::Failed(file_error_text(&FileError::Unreadable));
        }
        self.render();
    }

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
        self.run.abandoned = false;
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

    /// Listenin kayıtlı taslağı okunamadı (ve silindi): liste ekrandan kalkar, kalanlar seçili
    /// durur. Başka liste yoksa temiz ilk adıma dönülür.
    pub(super) fn open_failed(&mut self, seq: u64) {
        if self.flow.seq != seq || !self.flow.cancel() {
            return;
        }
        if let Some(i) = self.run.current.take().filter(|&i| i < self.run.sel.len()) {
            self.export_lists.remove(i);
            self.run.sel.remove(i);
        }
        self.run.session = None;
        self.run.queue.clear();
        self.run.unsaved.clear();
        self.run.total = 0;
        let text = t("Yarım kalan aktarma okunamadı; silindi. Dosyayı yeniden seçebilirsin.");
        if self.export_lists.is_empty() {
            self.leave_file_state();
            self.flow.phase = Phase::Failed(text.into());
        } else {
            self.after_selection();
            self.run.notice = text.into();
        }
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
        if self.is_done(index) {
            self.run.notice =
                t("Bu liste tamamlandı; yeniden aktarmak için dosyayı yeniden seç.").into();
            self.render();
            return;
        }
        if !on && self.run.selected().len() >= MAX_BATCH_LISTS {
            self.run.notice = tn("Tek seferde en çok {n} liste aktarılır.", MAX_BATCH_LISTS);
            self.render();
            return;
        }
        self.run.sel[index] = !on;
        self.after_selection();
    }

    fn is_done(&self, index: usize) -> bool {
        matches!(
            self.export_lists.get(index).map(|e| &e.src),
            Some(ListSrc::Done)
        )
    }

    /// Seçilebilecek her şey seçili mi (sınırdan uzun dosyada: sınır kadar).
    pub(super) fn all_selected(&self) -> bool {
        let open = (0..self.export_lists.len()).filter(|&i| !self.is_done(i));
        let most = open.take(MAX_BATCH_LISTS).count();
        most > 0 && self.run.selected().len() >= most
    }

    /// "Tümünü seç" / "Seçimi temizle".
    pub(super) fn select_all_export(&mut self) {
        if self.flow.phase.step() != 0 || self.export_lists.is_empty() {
            return;
        }
        let all = self.all_selected();
        let mut left = if all { 0 } else { MAX_BATCH_LISTS };
        self.run.sel = (0..self.export_lists.len())
            .map(|i| {
                let on = left > 0 && !self.is_done(i);
                left -= usize::from(on);
                on
            })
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

    /// "Eşleştirmeye başla" dosya listeleri için: ilk seçili liste hemen başlar, kalanlar
    /// taslak olarak sıraya yazılır (uygulama kapansa da "Sürdür" hepsini tamamlar).
    pub(super) fn begin_files(&mut self) {
        let mut sel = self.run.selected();
        sel.truncate(MAX_BATCH_LISTS);
        if sel.is_empty() {
            return;
        }
        let first = sel.remove(0);
        self.run.total = sel.len() + 1;
        self.run.queue = sel;
        self.run.unsaved.clear();
        self.run.notice.clear();
        if self.run.total > 1
            && let Some(ui) = self.ui()
        {
            // Her liste kendi adıyla oluşturulur.
            ui.global::<ImportState>().set_name(SharedString::new());
        }
        self.select_export(first);
        if !self.start_match() {
            // Başlayamadı: hiçbir liste yazılmaz, seçim ekranda durur.
            self.run.queue.clear();
            self.run.total = 0;
            return;
        }
        // Çalışan liste satırını kendisi üstlendi; kalanlar sıraya yazılır.
        let batch = self.run.batch.get_or_insert_default().clone();
        let kind = self.export_kind;
        for &i in &self.run.queue {
            if let Some(src) = self.export_lists.get(i).map(|e| e.src.clone()) {
                let batch = batch.clone();
                on_drafts(move |db| batch.queue(db, kind, i, src));
            }
        }
        self.collect_queued();
    }

    /// Taslağı yazılan listelerin şarkıları bellekten bırakılır; yazılamayanlar uyarıya girer.
    pub(super) fn collect_queued(&mut self) {
        let Some(b) = &self.run.batch else { return };
        let queued = std::mem::take(&mut *lock(&b.queued));
        for (src, key) in queued {
            let Some(i) = self.export_lists.iter().position(|e| e.src.same(&src)) else {
                continue;
            };
            match key {
                Some(key) => self.export_lists[i].src = ListSrc::Stored(key),
                None if self.run.queue.contains(&i) && !self.run.unsaved.contains(&i) => {
                    self.run.unsaved.push(i)
                }
                None => {}
            }
        }
        self.render_save();
    }

    /// Liste oluşturuldu ya da atlandı: seçimden çıkar, ikinci kez aktarılmaz. `release`:
    /// geriye saklanacak bir şey kalmadı, verisi de bırakılır.
    pub(super) fn mark_current_done(&mut self, release: bool) {
        let Some(i) = self.run.current.take() else {
            return;
        };
        if let Some(on) = self.run.sel.get_mut(i) {
            *on = false;
        }
        if release && let Some(e) = self.export_lists.get_mut(i) {
            e.src = ListSrc::Done;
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
        self.save_review_state();
        let empty = self.nothing_to_add();
        self.end_session();
        self.mark_current_done(empty);
        if self.run.queue.is_empty() {
            self.close();
        } else {
            self.advance_batch();
        }
    }

    /// Gözden geçirilen listede eklenecek ya da karar bekleyen şarkı yok.
    fn nothing_to_add(&self) -> bool {
        self.flow.phase == Phase::Review
            && self
                .flow
                .review
                .as_ref()
                .is_some_and(|r| r.nothing_to_add())
    }

    /// Çalışan listeyi bırakır: son hâli kaydedilir; eklenecek şarkısı yoksa taslağı silinir.
    fn end_session(&self) {
        if let Some(s) = &self.run.session {
            s.end(self.nothing_to_add());
        }
    }

    /// "İptal" / "Başa dön": ilerleme kaydedilir, seçim ekranda durur. Yeni aktarmanın hiç
    /// başlanmamış listeleri dosyadan çıkınca silinir; sürdürülen aktarmanınkiler kalır.
    pub(super) fn abandon_run(&mut self) {
        if self.run.session.is_none() {
            return;
        }
        self.end_session();
        self.run.queue.clear();
        self.run.total = 0;
        self.run.unsaved.clear();
        self.run.abandoned = !self.run.resumed;
    }

    /// Dosyadan çıkılıyor (kapatma, yeni kaynak): çalışan liste son hâliyle kaydedilir; yeni
    /// aktarmada kullanıcının bıraktığı el sürülmemiş listelerin taslakları silinir.
    pub(super) fn leave_files(&mut self) {
        self.end_session();
        let run = std::mem::take(&mut self.run);
        let lists = std::mem::take(&mut self.export_lists);
        if run.abandoned {
            if let Some(b) = run.batch {
                on_drafts(move |db| {
                    db.run(move |st| b.drop_untouched(st));
                });
            }
        } else if !run.resumed {
            let dropped: Vec<String> = lists
                .into_iter()
                .zip(run.sel)
                .filter_map(|(e, on)| match e.src {
                    ListSrc::Stored(key) if !on => Some(key),
                    _ => None,
                })
                .collect();
            if !dropped.is_empty() {
                on_drafts(move |db| {
                    db.run(move |st| {
                        for key in &dropped {
                            let _ = st.delete_untouched_import_draft(key);
                        }
                    });
                });
            }
        }
    }

    /// "Bağlantıyla aktar": dosya bırakılır, bağlantı alanına dönülür.
    pub(super) fn leave_file(&mut self) {
        if self.flow.phase.step() != 0 || self.export_lists.is_empty() {
            return;
        }
        self.leave_file_state();
        self.render();
    }

    fn leave_file_state(&mut self) {
        self.clear_export();
        self.flow.reset();
        if let Some(ui) = self.ui() {
            ui.global::<ImportState>().set_name(SharedString::new());
        }
        self.auto_name = SharedString::new();
        self.refresh_drafts();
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
            Some(_) if self.nothing_to_add() => SAVE_EMPTY,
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
        on_drafts(|db| {
            let cards = db.run(|st| {
                let _ = st.prune_import_drafts();
                draft_cards(st)
            });
            let Some(cards) = cards else { return };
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

    fn other_imports(&self) -> usize {
        self.drafts
            .iter()
            .map(|d| d.batch)
            .collect::<std::collections::HashSet<_>>()
            .len()
            .saturating_sub(1)
    }

    pub(super) fn render_drafts(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        let group = self.shown_drafts();
        s.set_draft_count(group.len() as i32);
        // Kartta görünmeyen başka yarım kalan aktarmalar: sayısı ve "Hepsini sil".
        let others = self.other_imports();
        s.set_draft_others(ui_text(&if others > 0 {
            tn("{n} yarım kalan aktarma daha var.", others)
        } else {
            String::new()
        }));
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
        self.run.resumed = true;
        // Sürdür açık bir kullanıcı eylemidir: eşleştirme hemen devam eder.
        self.begin_files();
    }

    /// "Sil": kartta gösterilen aktarmanın taslaklarını kaldırır; `all` ("Hepsini sil"): bütün
    /// yarım kalan aktarmalarınkini.
    pub(super) fn discard_draft(&mut self, all: bool) {
        let n = if all {
            self.drafts.len()
        } else {
            self.shown_drafts().len()
        };
        let gone: Vec<DraftCard> = self.drafts.drain(..n).collect();
        self.render_drafts();
        on_drafts(move |db| {
            db.run(move |st| {
                for d in &gone {
                    let _ = st.delete_import_draft(&d.key);
                }
            });
        });
        self.refresh_drafts();
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use flowy_import::{ImportItem, MatchBatch, MatchOutcome};
    use flowy_plugin_api::Track;
    use std::cell::{Cell, RefCell};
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
        /// Testin geçici deposu (yoksa depoya ulaşılamıyor demektir).
        static STORE: RefCell<Option<Rc<Store>>> = const { RefCell::new(None) };
        /// Depo işi çalışıyor: bu sırada JSON yapılmamalı.
        static IN_STORE: Cell<bool> = const { Cell::new(false) };
        static STORE_JOBS: Cell<usize> = const { Cell::new(0) };
        static ENCODED: Cell<usize> = const { Cell::new(0) };
        /// Ağ istemcisi varmış gibi davran.
        pub(in super::super) static ONLINE: Cell<bool> = const { Cell::new(true) };
        /// Doluysa taslak işleri çalışmaz, burada bekler.
        pub(super) static HELD: RefCell<Option<Vec<Job>>> =
            const { RefCell::new(None) };
    }

    type Job = Box<dyn FnOnce(&Drafts)>;
    const DB: Drafts = Drafts { off: false };

    pub(super) fn run_in_store<R>(f: impl FnOnce(&Store) -> R) -> Option<R> {
        let st = STORE.with(|s| s.borrow().clone())?;
        STORE_JOBS.set(STORE_JOBS.get() + 1);
        IN_STORE.set(true);
        let r = f(&st);
        IN_STORE.set(false);
        Some(r)
    }

    pub(super) fn count_encode() {
        assert!(!IN_STORE.get(), "JSON on the shared store thread");
        ENCODED.set(ENCODED.get() + 1);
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
            s.write(&DB);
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
        c.discard_draft(false);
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
        assert_eq!(again.open(&DB).unwrap().pending, [2]);
        // The replaced run may not write any more, and its number is older anyway.
        first.closed.store(false, Ordering::Relaxed);
        first.write(&DB);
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
    fn cancelling_a_new_batch_leaves_no_untouched_drafts() {
        let st = use_store();
        let mut c = with_lists(10);
        c.run.sel = vec![true; 10];
        c.begin_files();
        assert_eq!(st.import_drafts().len(), 10);
        c.cancel();
        assert_eq!(c.run.selected().len(), 10, "the selection stays on screen");
        // Started again with fewer lists and interrupted: the list left out is dropped, the
        // ticked ones wait for "Sürdür".
        c.toggle_export(9);
        c.begin_files();
        session(&c).record(0, matched(0));
        c.close();
        assert_eq!(st.import_drafts().len(), 9);
        assert!(!titles(&st).contains(&"Liste 9".to_owned()));
        c.drafts = drafts_of(&st);
        c.discard_draft(false);
        // Cancelled after one song and left: only that list is kept.
        let mut c = with_lists(10);
        c.run.sel = vec![true; 10];
        c.begin_files();
        session(&c).record(0, matched(0));
        c.cancel();
        c.close();
        assert_eq!(titles(&st), ["Liste 0"]);
    }

    #[test]
    fn cancelling_a_continued_batch_never_deletes_its_waiting_lists() {
        let st = use_store();
        let mut c = with_lists(3);
        c.run.sel = vec![true; 3];
        c.begin_files();
        c.close();
        let mut c = ctl();
        c.drafts = drafts_of(&st);
        c.resume_draft();
        c.cancel();
        c.toggle_export(0);
        c.close();
        assert_eq!(titles(&st).len(), 3);
        // Only an explicit "Hepsini sil" removes them.
        let mut c = ctl();
        c.drafts = drafts_of(&st);
        c.discard_draft(false);
        assert!(st.import_drafts().is_empty());
    }

    #[test]
    fn older_unfinished_imports_are_counted_and_deleted_together() {
        let st = use_store();
        for i in 0..5 {
            let mut c = with_lists(i + 1);
            c.run.sel = vec![false; i + 1];
            c.run.sel[i] = true;
            c.begin_files();
            c.close();
        }
        let mut c = ctl();
        c.drafts = drafts_of(&st);
        assert_eq!(c.shown_drafts().len(), 1);
        assert_eq!(c.other_imports(), 4);
        // "Sil" removes the one shown, "Hepsini sil" every one.
        c.discard_draft(false);
        assert_eq!((st.import_drafts().len(), c.other_imports()), (4, 3));
        c.discard_draft(true);
        assert!(st.import_drafts().is_empty());
        assert_eq!(c.other_imports(), 0);
    }

    #[test]
    fn a_damaged_draft_disappears_and_leaves_a_clean_step() {
        let st = use_store();
        let damaged = |c: &mut ImportCtl| {
            assert!(session(c).open(&DB).is_err());
            c.open_failed(c.flow.seq);
        };
        let mut c = with_lists(2);
        c.run.sel = vec![true, true];
        c.begin_files();
        c.close();
        // In a batch the damaged list goes, the other one stays ready.
        let mut c = ctl();
        c.drafts = drafts_of(&st);
        st.delete_import_draft(&c.drafts[0].key).unwrap();
        c.resume_draft();
        damaged(&mut c);
        assert_eq!(c.export_lists.len(), 1);
        assert_eq!(c.run.selected(), [0]);
        assert_eq!(c.flow.source.as_ref().unwrap().title, "Liste 1");
        assert!(!c.run.notice.is_empty());
        c.begin_files();
        assert_eq!(c.save_state(), SAVE_OK);
        c.close();
        // Alone: no empty file panel, the first step with the message.
        let mut c = ctl();
        c.drafts = drafts_of(&st);
        st.delete_import_draft(&c.drafts[0].key).unwrap();
        c.resume_draft();
        damaged(&mut c);
        assert!(c.export_lists.is_empty() && c.flow.source.is_none());
        assert!(matches!(c.flow.phase, Phase::Failed(_)));
    }

    #[test]
    fn a_refused_draft_is_never_inserted_again_and_a_full_store_is_retried() {
        let st = use_store();
        let mut c = with_lists(1);
        c.begin_files();
        // Another process holds the row with more progress when this run claims it.
        let key = st.import_drafts()[0].key.clone();
        let other = st.begin_import_run().unwrap() + 100;
        let state = |done| ImportDraftState {
            key: &key,
            kind: "M3u",
            title: "Liste 0",
            total: 3,
            done,
            state_json: "{}",
        };
        let s = session(&c);
        s.claimed.store(false, Ordering::Relaxed);
        st.claim_import_draft(other, other, 0, state(2)).unwrap();
        s.record(0, matched(0));
        s.write(&DB);
        assert_eq!(s.save_code(), SAVE_FAILED);
        // That process finishes: this run must not bring the draft back.
        st.delete_import_draft(&key).unwrap();
        s.record(1, matched(1));
        s.save_later();
        assert!(st.import_drafts().is_empty());
        // No room at first, room later: the same run may still save its list ...
        let big = "x".repeat(24 * 1024 * 1024);
        for i in 0..4 {
            let k = format!("b{i}");
            let d = ImportDraftState {
                key: &k,
                state_json: &big,
                ..state(1)
            };
            st.claim_import_draft(other + 1, other + 1, i, d).unwrap();
        }
        let mut c = with_lists(1);
        c.begin_files();
        assert_eq!(c.save_state(), SAVE_FAILED);
        st.delete_import_draft("b0").unwrap();
        session(&c).save_later();
        assert_eq!(c.save_state(), SAVE_OK);
        // ... but not once it is closed.
        st.delete_import_draft(&key).unwrap();
        session(&c).claimed.store(false, Ordering::Relaxed);
        session(&c).close();
        session(&c).save_later();
        assert_eq!(st.import_drafts().len(), 3);
    }

    #[test]
    fn without_a_network_client_nothing_is_written() {
        let st = use_store();
        ONLINE.set(false);
        let mut c = with_lists(10);
        c.run.sel = vec![true; 10];
        c.begin_files();
        assert!(matches!(c.flow.phase, Phase::Failed(_)));
        assert!(st.import_drafts().is_empty() && c.run.session.is_none());
        // "Tekrar dene" starts all of them once the client is there.
        ONLINE.set(true);
        c.submit();
        assert_eq!((c.run.total, st.import_drafts().len()), (10, 10));
    }

    #[test]
    fn the_store_thread_gets_short_jobs_and_unchanged_drafts_are_not_encoded_again() {
        // `count_encode` fails the test if JSON is made inside a store job.
        let _st = use_store();
        let mut c = with_lists(5);
        c.run.sel = vec![true; 5];
        let jobs = STORE_JOBS.get();
        c.begin_files();
        // One store job per waiting list, not one for all: other jobs get in between.
        assert!(STORE_JOBS.get() - jobs >= 6);
        matched_all(&mut c, (0..3).map(matched).collect());
        c.save_review_state();
        let (encoded, s) = (ENCODED.get(), session(&c));
        for _ in 0..3 {
            s.touch();
            assert_eq!(c.save_state(), SAVE_PENDING);
            c.save_review_state();
            assert_eq!(c.save_state(), SAVE_OK);
        }
        assert_eq!(ENCODED.get(), encoded);
        s.touch();
        c.flow.review.as_mut().unwrap().picks[0] = Pick::Nothing;
        c.save_review_state();
        assert_eq!(ENCODED.get(), encoded + 1);
    }

    #[test]
    fn a_decision_made_while_a_save_starts_is_never_left_behind() {
        let _st = use_store();
        let mut c = with_lists(1);
        c.begin_files();
        let s = session(&c);
        HELD.with(|h| *h.borrow_mut() = Some(vec![]));
        let decide = |name: &str| {
            s.touch();
            s.set_decisions((vec![SavedPick::Undecided; 3], Some(name.into())));
            s.save_later();
        };
        decide("a");
        decide("b");
        let jobs = HELD.with(|h| h.borrow_mut().replace(vec![])).unwrap();
        assert_eq!(jobs.len(), 1, "one job carries both");
        for j in jobs {
            j(&DB);
        }
        assert_eq!(s.save_code(), SAVE_OK);
        // The flag was given back with the decision: the next one gets its own job.
        decide("c");
        let jobs = HELD.with(|h| h.borrow_mut().take()).unwrap();
        assert_eq!(jobs.len(), 1);
        assert!(lock(&s.decisions).queued && lock(&s.decisions).latest.is_some());
        for j in jobs {
            j(&DB);
        }
        assert!(!lock(&s.decisions).queued && lock(&s.decisions).latest.is_none());
        assert_eq!(s.save_code(), SAVE_OK);
    }

    #[test]
    fn a_list_with_nothing_to_add_leaves_no_draft_and_the_dialog_knows() {
        let st = use_store();
        for leave in [ImportCtl::close as fn(&mut ImportCtl), ImportCtl::restart] {
            let mut c = with_lists(1);
            c.begin_files();
            matched_all(&mut c, vec![MatchOutcome::NotFound; 3]);
            assert_eq!(c.save_state(), SAVE_EMPTY);
            leave(&mut c);
            assert!(st.import_drafts().is_empty());
        }
        // Songs that only failed (network) can still be found later: that draft stays.
        let mut c = with_lists(1);
        c.begin_files();
        matched_all(&mut c, vec![MatchOutcome::NotFound; 2]);
        assert_eq!(c.save_state(), SAVE_OK);
        c.close();
        assert_eq!(titles(&st), ["Liste 0"]);
    }

    #[test]
    fn finished_and_stored_lists_release_their_songs() {
        let st = use_store();
        let mut c = with_lists(4);
        let weak: Vec<_> = c
            .export_lists
            .iter()
            .map(|e| match &e.src {
                ListSrc::File(l) => Arc::downgrade(l),
                _ => unreachable!(),
            })
            .collect();
        c.run.sel = vec![true, true, true, false];
        c.begin_files();
        let held: Vec<bool> = weak.iter().map(|w| w.upgrade().is_some()).collect();
        assert_eq!(held, [false, false, false, true]);
        // A finished list cannot be ticked again (its songs are gone); the others can.
        matched_all(&mut c, (0..3).map(matched).collect());
        create(&st, &mut c);
        c.cancel();
        c.toggle_export(0);
        assert!(!c.run.sel[0] && !c.run.notice.is_empty());
        c.select_all_export();
        assert_eq!(c.run.selected(), [1, 2, 3]);
        assert!(c.all_selected());
        c.begin_files();
        assert_eq!(c.save_state(), SAVE_OK);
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
        s.open(&DB).unwrap();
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
        let _st = use_store();
        let mut c = with_lists(1);
        c.begin_files();
        assert_eq!(c.save_state(), SAVE_OK);
        assert!(c.save_note().is_empty());
        matched_all(&mut c, (0..3).map(matched).collect());
        // A decision that is not written yet is not "saved".
        session(&c).touch();
        assert_eq!(c.save_state(), SAVE_PENDING);
        // An older save that runs meanwhile does not contain it either.
        session(&c).write(&DB);
        assert_eq!(c.save_state(), SAVE_PENDING);
        c.save_review_state();
        assert_eq!(c.save_state(), SAVE_OK);
        // The draft grows beyond the limit during the review: the user sees it, and the
        // note names the last good checkpoint.
        if let Some(d) = lock(&session(&c).draft).as_mut() {
            d.title = "x".repeat(flowy_import::draft::MAX_DRAFT_BYTES + 1);
        }
        session(&c).changes.fetch_add(1, Ordering::Relaxed);
        c.save_review_state();
        assert_eq!(c.save_state(), SAVE_FAILED);
        assert!(c.save_note().contains("3/3"), "{}", c.save_note());
        assert_ne!(save_note_text(None, 10), save_note_text(Some(4), 10));
        // Without a store nothing is claimed.
        let mut c = with_lists(1);
        let s = c.new_session(None).unwrap();
        assert_eq!(s.open(&Drafts { off: true }).unwrap().pending, [0, 1, 2]);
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
        // The draft jobs are held back: whatever happens here happens on the UI thread.
        let _st = use_store();
        HELD.with(|h| *h.borrow_mut() = Some(vec![]));
        let encoded = ENCODED.get();
        let mut c = ctl();
        c.export_lists = vec![ListEntry::from_file(named("L", 50_000))];
        c.run.sel = vec![true];
        c.select_export(0);
        c.begin_files();
        let s = session(&c);
        assert!(lock(&s.draft).is_none() && s.key.get().is_none());
        s.open(&DB).unwrap();
        assert_eq!(ENCODED.replace(encoded), encoded + 1);
        matched_all(&mut c, (0..50_000).map(matched).collect());
        c.save_review_state();
        // The decisions wait for the draft thread; the draft was not touched.
        assert!(lock(&s.decisions).latest.is_some());
        assert_eq!(ENCODED.get(), encoded);
        assert!(lock(&s.draft).as_ref().unwrap().picks.is_empty());
    }

    #[test]
    fn many_warnings_do_not_push_the_lists_away() {
        let w: Vec<String> = (0..15).map(|i| format!("u{i}")).collect();
        assert_eq!(short_notes(&w), "u0\nu1\nu2\n+12");
        assert_eq!(short_notes(&w[..2]), "u0\nu1");
    }
}
