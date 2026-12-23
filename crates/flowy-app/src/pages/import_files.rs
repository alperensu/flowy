//! Aktarma penceresinin dosya ve liste kısmı: CSV, Apple Music XML, M3U, düz metin, Spotify
//! veri dosyası ve yapıştırılan metin liste; ayrıca yarım kalan aktarmayı sürdürme.
//!
//! Dosyalar güvenilmez veridir: ayrıştırma `flowy_import::formats` içinde yereldir, ağ yok,
//! sınırlar orada uygulanır. Burada yalnız seçim, hata/uyarı metinleri ve taslak yönetimi var.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use flowy_import::draft::{Draft, SavedPick};
use flowy_import::formats::{FileError, FileWarning, ReadFile};
use flowy_import::share_file::{ShareError, ShareFile};
use flowy_import::spotify_export::{
    ExportError, ExportOptions, PlaylistForMatching, read_spotify_export,
};
use flowy_import::{SourceKind, SourceTrack};
use slint::{ComponentHandle, SharedString};

use super::{ImportCtl, Phase, Pick, post_ctl, post_pages, with_ctl};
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

/// Eşleştirme işine verilen dosya listesi ve taslak.
pub(super) struct ExportJob {
    pub kind: SourceKind,
    pub draft: Arc<Mutex<Draft>>,
    /// Taslaktaki kaynak sırası (yalnız eşleşmemiş olanlar).
    pub pending: Vec<usize>,
    pub truncated: bool,
    /// Taslağı kuşağıyla birlikte yazan yardımcı.
    pub saver: DraftSaver,
}

/// Bir dosyadan en çok kaç liste tek seferde aktarılır (her biri kendi taslağını taşır).
pub(super) const MAX_BATCH_LISTS: usize = 25;

/// Eşleştirme işinin "kuşağı": her yeni iş öncekinden büyük bir sayı alır (saat). Depo,
/// kendinden eski bir işin geç gelen yazımını reddeder; böylece iptal edilen işin son
/// kaydı yeni denemenin ilerlemesini ezmez, tamamlanmış taslağı da geri getirmez.
pub(super) fn next_generation() -> i64 {
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as i64);
    let mut prev = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(prev + 1);
        match LAST.compare_exchange(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(p) => prev = p,
        }
    }
}

/// Taslağı oluştururken kullanılacak (anahtar, kuşak): yalnız dosya listelerinde. Bağlantıyla
/// yapılan bir aktarma, daha önce yarım bırakılmış bir dosya taslağını silmemeli.
pub(super) fn draft_for_create(
    kind: SourceKind,
    key: Option<&str>,
    generation: i64,
) -> Option<(String, i64)> {
    if !kind.is_file_list() {
        return None;
    }
    key.map(|k| (k.to_owned(), generation))
}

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

/// Taslağı depoya yazan küçük yardımcı; her iş parçacığından çağrılabilir.
#[derive(Clone)]
pub(super) struct DraftSaver {
    pub draft: Arc<Mutex<Draft>>,
    /// İşin kuşağı (bkz. [`next_generation`]).
    pub generation: i64,
    /// En son başarıyla yazılan şarkı sayısı; `usize::MAX`: hiç yazılmadı.
    pub last_done: Arc<AtomicUsize>,
}

impl DraftSaver {
    pub fn new(draft: Arc<Mutex<Draft>>, generation: i64) -> Self {
        DraftSaver {
            draft,
            generation,
            last_done: Arc::new(AtomicUsize::new(usize::MAX)),
        }
    }

    fn last(&self) -> Option<usize> {
        match self.last_done.load(Ordering::Relaxed) {
            usize::MAX => None,
            n => Some(n),
        }
    }

    /// Taslağın şu anki hâlini depoya gönderir. Yazılamazsa (çok büyük, depo hatası)
    /// ekranda görünür bir uyarı çıkar ve en son geçerli kayıt belirtilir.
    pub fn save(&self) {
        let generation = self.generation;
        let total = self.draft.lock().unwrap_or_else(|e| e.into_inner()).total();
        let (key, kind, title, done, json) = {
            let d = self.draft.lock().unwrap_or_else(|e| e.into_inner());
            let Some(json) = d.encode() else {
                let note = save_note_text(self.last(), total);
                post_ctl(move |c| c.set_save_note(generation, note));
                return;
            };
            (
                d.key(),
                format!("{:?}", d.kind),
                d.title.clone(),
                d.done(),
                json,
            )
        };
        let me = self.clone();
        post_pages(move |p| {
            p.store_job(move |st| {
                match st.save_import_draft(
                    &key,
                    generation,
                    &kind,
                    &title,
                    total as u32,
                    done as u32,
                    &json,
                ) {
                    Ok(true) => {
                        me.last_done.store(done, Ordering::Relaxed);
                        post_ctl(move |c| c.set_save_note(generation, String::new()));
                    }
                    // Daha yeni bir iş ya da oluşturulmuş/silinmiş taslak: yazılmaz, uyarı yok.
                    Ok(false) => {}
                    Err(e) => {
                        crate::warn(format!("yarım kalan aktarma kaydedilemedi: {e:#}"));
                        let note = save_note_text(me.last(), total);
                        post_ctl(move |c| c.set_save_note(generation, note));
                    }
                }
            })
        });
    }
}

/// Dosyadan aktarmanın oturum durumu: liste seçimi, sıra, kuşak, geri yüklenecek kararlar.
#[derive(Default)]
pub(super) struct FileRun {
    /// Dosyadaki hangi listeler seçili (çoklu seçim).
    pub sel: Vec<bool>,
    /// Sırada bekleyen liste dizinleri (şu an çalışan hariç).
    pub queue: Vec<usize>,
    /// Bu çalışmadaki liste sayısı (1 ya da 0: tek liste).
    pub total: usize,
    /// Oluşturulmuş liste sayısı.
    pub made: usize,
    /// Şu an eşleştirilen/gözden geçirilen listenin dizini.
    pub current: Option<usize>,
    /// Şu anki işin kuşağı.
    pub generation: i64,
    /// Sürdürülen taslaktaki kullanıcı kararları ve ad: sonuçlar gelince uygulanır.
    pub restore: Option<(Vec<SavedPick>, Option<String>)>,
    /// Kaydedilemiyor uyarısı (boşsa yok).
    pub save_note: String,
    pub saver: Option<DraftSaver>,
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

/// Yarım kalan aktarma kartı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DraftCard {
    pub key: String,
    pub title: String,
    pub total: u32,
    pub done: u32,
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
        self.resume = None;
        self.draft_key = None;
        self.run = FileRun::default();
        self.file_notes.clear();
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
                self.export_lists = lists;
                self.file_notes = warnings.join("\n");
                // İlk liste hazır seçili: tek listeli dosya tek tıkla aktarılır.
                self.run.sel = vec![false; self.export_lists.len()];
                self.run.sel[0] = true;
                self.select_export(0);
                return;
            }
        }
        self.render();
    }

    /// Eşleştirmeye hazır dosya listesi + taslak. Sürdürülen taslak varsa o kullanılır.
    pub(super) fn export_job(&mut self, list: PlaylistForMatching) -> ExportJob {
        let kind = self.export_kind;
        let mut tracks = list.tracks;
        let truncated = tracks.len() > flowy_import::MAX_MATCH_TRACKS;
        tracks.truncate(flowy_import::MAX_MATCH_TRACKS);
        let fresh = Draft::new(kind, list.name, tracks);
        let key = fresh.key();
        // Sürdürülen taslak ya da aynı listenin önceki denemesi: biten şarkılar korunur,
        // yalnız eşleşmemişler yeniden aranır ("Tekrar dene" yarım sonucu silmez).
        let draft = match self.resume.take().filter(|d| d.key() == key) {
            Some(d) => d,
            None => match self
                .active_draft
                .as_ref()
                .map(|a| a.lock().unwrap_or_else(|e| e.into_inner()).clone())
            {
                Some(d) if d.key() == key => d,
                _ => fresh,
            },
        };
        // Kullanıcının kayıtlı kararları ve adı, sonuçlar gelince geri konur.
        self.run.restore = (!draft.picks.is_empty() || draft.name.is_some())
            .then(|| (draft.picks.clone(), draft.name.clone()));
        self.draft_key = Some(draft.key());
        // Her iş yeni bir kuşak alır: eski işin geç yazımları depoda reddedilir.
        self.run.generation = next_generation();
        self.run.save_note.clear();
        let pending = draft.pending();
        let draft = Arc::new(Mutex::new(draft));
        self.active_draft = Some(draft.clone());
        let saver = DraftSaver::new(draft.clone(), self.run.generation);
        self.run.saver = Some(saver.clone());
        ExportJob {
            kind,
            draft,
            pending,
            truncated,
            saver,
        }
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
            self.flow.phase = Phase::Failed(tn(
                "Tek seferde en çok {n} liste aktarılır.",
                MAX_BATCH_LISTS,
            ));
            self.render();
            return;
        }
        self.run.sel[index] = !on;
        self.after_selection();
    }

    /// "Tümünü seç" / "Seçimi temizle".
    pub(super) fn select_all_export(&mut self) {
        if self.flow.phase.step() != 0 || self.export_lists.is_empty() {
            return;
        }
        let n = self.export_lists.len();
        self.run.sel.resize(n, false);
        let all = self.run.selected().len() == n;
        for (i, on) in self.run.sel.iter_mut().enumerate() {
            *on = !all && i < MAX_BATCH_LISTS;
        }
        self.after_selection();
    }

    /// Seçim değişti: kart ilk seçili listeyi gösterir.
    fn after_selection(&mut self) {
        if matches!(self.flow.phase, Phase::Failed(_)) {
            self.flow.phase = Phase::Empty;
        }
        let first = self.run.selected().first().copied();
        match first {
            Some(i) => self.select_export(i),
            None => self.render(),
        }
    }

    /// "Eşleştirmeye başla" dosya listeleri için: seçili listeler sıraya konur; ilki hemen
    /// başlar, kalanlar kendi taslaklarıyla beklerken kaydedilir (uygulama kapansa da
    /// her biri "Sürdür" ile devam eder).
    pub(super) fn begin_files(&mut self) {
        let mut sel = self.run.selected();
        if sel.is_empty() {
            return;
        }
        let first = sel.remove(0);
        self.run.current = Some(first);
        self.run.total = sel.len() + 1;
        self.run.made = 0;
        self.run.queue = sel;
        if !self.run.queue.is_empty() {
            let waiting: Vec<(String, Vec<SourceTrack>)> = self
                .run
                .queue
                .iter()
                .filter_map(|&i| self.export_lists.get(i))
                .map(|l| {
                    let mut t = l.tracks.clone();
                    t.truncate(flowy_import::MAX_MATCH_TRACKS);
                    (l.name.clone(), t)
                })
                .collect();
            let kind = self.export_kind;
            let generation = next_generation();
            post_pages(move |p| {
                p.store_job(move |st| {
                    for (name, tracks) in waiting {
                        let draft = Draft::new(kind, name, tracks);
                        if let Some(json) = draft.encode() {
                            let _ = st.save_import_draft(
                                &draft.key(),
                                generation,
                                &format!("{:?}", draft.kind),
                                &draft.title,
                                draft.total() as u32,
                                0,
                                &json,
                            );
                        }
                    }
                })
            });
        }
        self.select_export(first);
        self.start_match();
    }

    /// Oluşturulan liste seçimden çıkar: "Başa dön"den sonra aynı liste ikinci kez aktarılmaz.
    pub(super) fn mark_current_made(&mut self) {
        if let Some(i) = self.run.current
            && let Some(on) = self.run.sel.get_mut(i)
        {
            *on = false;
        }
    }

    /// Bir liste oluştu ve sırada başkası var: sonuç ekranı beklenmez, sıradaki başlar.
    pub(super) fn advance_batch(&mut self) {
        if self.run.queue.is_empty() {
            return;
        }
        let next = self.run.queue.remove(0);
        self.run.current = Some(next);
        self.end_preview();
        self.flow.reset();
        self.draft_key = None;
        self.resume = None;
        self.active_draft = None;
        self.run.restore = None;
        self.run.saver = None;
        self.run.save_note.clear();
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

    /// "Liste 2/5" (tek listede boş).
    pub(super) fn batch_label(&self) -> String {
        if self.run.total > 1 {
            tf(
                "Liste {n}/{total}",
                &[("n", &(self.run.made + 1)), ("total", &self.run.total)],
            )
        } else {
            String::new()
        }
    }

    // --- Taslakta kullanıcı kararları ve görünür kayıt durumu ---

    pub(super) fn set_save_note(&mut self, generation: i64, note: String) {
        if self.run.generation == generation {
            self.run.save_note = note;
            if let Some(ui) = self.ui() {
                ui.global::<ImportState>()
                    .set_save_note(ui_text(&self.run.save_note));
            }
        }
    }

    /// Gözden geçirme kararları ya da ad değişti: kısa bir bekleyişten sonra taslağa yazılır.
    pub(super) fn schedule_review_save(&mut self) {
        if self.draft_key.is_none() || self.flow.phase != Phase::Review {
            return;
        }
        self.review_timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(700),
            || with_ctl(|c| c.save_review_state()),
        );
    }

    /// Kullanıcı kararlarını ve yeni liste adını taslağa yazar (uygulama kapansa da kalır).
    pub(super) fn save_review_state(&mut self) {
        self.review_timer.stop();
        let (Some(saver), Some(rev)) = (self.run.saver.clone(), self.flow.review.as_ref()) else {
            return;
        };
        if self.draft_key.is_none() || !rev.kind.is_file_list() {
            return;
        }
        let name = self
            .ui()
            .map(|ui| ui.global::<ImportState>().get_name().to_string())
            .filter(|n| !n.trim().is_empty());
        {
            let mut d = saver.draft.lock().unwrap_or_else(|e| e.into_inner());
            if d.sources.len() != rev.picks.len() {
                return;
            }
            d.picks = rev.picks.iter().map(saved_pick).collect();
            d.name = name;
        }
        saver.save();
    }

    /// Sürdürülen taslağın kararlarını ve adını yeni sonuç ekranına koyar.
    pub(super) fn apply_restore(&mut self) {
        let Some((picks, name)) = self.run.restore.take() else {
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
        let sel = (0..self.export_lists.len())
            .map(|i| self.run.sel.get(i).copied().unwrap_or(false))
            .collect::<Vec<_>>();
        s.set_export_selected(sel.iter().filter(|&&on| on).count() as i32);
        s.set_export_sel(slint::ModelRc::new(slint::VecModel::from(sel)));
        s.set_batch_label(ui_text(&self.batch_label()));
        let picked = s.get_export_selected();
        if picked > 1 && self.flow.phase.step() == 0 {
            s.set_src_meta(ui_text(&tn("{n} liste seçildi", picked as usize)));
        }
        s.set_save_note(ui_text(&self.run.save_note));
        s.set_draft_saved(self.draft_key.is_some() && self.flow.phase.step() >= 1);
    }

    // --- Yarım kalan aktarma ---

    /// Kayıtlı taslakları okur (eskileri temizler) ve kartı günceller.
    pub(super) fn refresh_drafts(&self) {
        post_pages(|p| {
            p.store_job(|st| {
                let _ = st.prune_import_drafts();
                let cards: Vec<DraftCard> = st
                    .import_drafts()
                    .into_iter()
                    .map(|d| DraftCard {
                        key: d.key,
                        title: d.title,
                        total: d.total,
                        done: d.done,
                    })
                    .collect();
                post_ctl(move |c| {
                    c.drafts = cards;
                    c.render_drafts();
                });
            })
        });
    }

    pub(super) fn render_drafts(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<ImportState>();
        match self.drafts.first() {
            Some(d) => {
                s.set_has_draft(true);
                s.set_draft_title(ui_text(&d.title));
                s.set_draft_meta(ui_text(&format!(
                    "{} · {}",
                    tn("{n} şarkı", d.total as usize),
                    tf("{done} tanesi tamamlandı", &[("done", &d.done)])
                )));
            }
            None => {
                s.set_has_draft(false);
                s.set_draft_title(SharedString::new());
                s.set_draft_meta(SharedString::new());
            }
        }
    }

    /// "Sürdür": taslak okunur, eşleşmemiş şarkılardan devam edilir.
    pub(super) fn resume_draft(&mut self) {
        let Some(card) = self.drafts.first().cloned() else {
            return;
        };
        if self.flow.phase.step() != 0 || self.flow.phase == Phase::Inspecting {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let seq = self.begin_load(&ui);
        self.export_cancel = None;
        self.render();
        let key = card.key.clone();
        post_pages(move |p| {
            p.store_job(move |st| {
                let draft = st
                    .import_draft_state(&key)
                    .and_then(|json| Draft::decode(&json));
                if draft.is_none() {
                    // Bozuk ya da başka sürümden kalmış: sessizce silinir.
                    let _ = st.delete_import_draft(&key);
                }
                post_ctl(move |c| c.draft_loaded(seq, draft));
            })
        });
    }

    fn draft_loaded(&mut self, seq: u64, draft: Option<Draft>) {
        if self.flow.seq != seq || self.flow.phase != Phase::Inspecting {
            return;
        }
        let Some(draft) = draft else {
            self.flow.phase = Phase::Failed(
                t("Yarım kalan aktarma okunamadı; silindi. Dosyayı yeniden seçebilirsin.").into(),
            );
            self.refresh_drafts();
            self.render();
            return;
        };
        self.export_kind = draft.kind;
        self.export_lists = vec![PlaylistForMatching {
            name: draft.title.clone(),
            description: None,
            tracks: draft.sources.clone(),
        }];
        self.draft_key = Some(draft.key());
        self.resume = Some(draft);
        self.run.sel = vec![true];
        self.select_export(0);
        // Sürdür açık bir kullanıcı eylemidir: eşleştirme hemen devam eder.
        self.start_match();
    }

    /// "Sil": en yeni taslağı kaldırır.
    pub(super) fn discard_draft(&mut self) {
        let Some(card) = self.drafts.first().cloned() else {
            return;
        };
        self.drafts.remove(0);
        self.render_drafts();
        post_pages(move |p| {
            p.store_job(move |st| {
                let _ = st.delete_import_draft(&card.key);
            })
        });
        self.refresh_drafts();
    }

    /// Liste oluşturuldu: taslak zaten aynı işlemde silindi; kart yenilenir.
    pub(super) fn draft_consumed(&mut self) {
        self.draft_key = None;
        self.resume = None;
        self.refresh_drafts();
    }
}

/// Eşleştirme sonucundaki hâl: taslaktan sonuç. Önceden biten şarkılar taslakta durur.
pub(super) fn finish_result(
    job: &ExportJob,
    pending: &[usize],
    batch: flowy_import::MatchBatch,
) -> flowy_import::ImportResult {
    let mut d = job.draft.lock().unwrap_or_else(|e| e.into_inner());
    d.apply_batch(pending, batch.items);
    let mut r = d.to_result(batch.stopped);
    r.truncated = job.truncated;
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_import::{ImportItem, MatchBatch, MatchOutcome};
    use flowy_plugin_api::Track;
    use std::io::Write;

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

    #[test]
    fn resumed_result_has_each_song_once_and_keeps_earlier_matches() {
        let mut d = Draft::new(SourceKind::M3u, "L".into(), (0..6).map(src).collect());
        for i in 0..3 {
            d.record(i, matched(i));
        }
        let pending = d.pending();
        assert_eq!(pending, [3, 4, 5]);
        let draft = Arc::new(Mutex::new(d));
        let job = ExportJob {
            kind: SourceKind::M3u,
            saver: DraftSaver::new(draft.clone(), 1),
            draft,
            pending: pending.clone(),
            truncated: false,
        };
        let batch = MatchBatch {
            items: pending
                .iter()
                .map(|&i| ImportItem {
                    source: src(i),
                    outcome: matched(i),
                })
                .collect(),
            stopped: None,
        };
        let r = finish_result(&job, &pending, batch);
        assert_eq!(r.items.len(), 6);
        let ids: Vec<_> = r
            .items
            .iter()
            .map(|i| i.outcome.track().unwrap().id.clone())
            .collect();
        assert_eq!(ids, ["yt0", "yt1", "yt2", "yt3", "yt4", "yt5"]);
        assert_eq!(r.kind, SourceKind::M3u);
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
            resume: None,
            draft_key: None,
            active_draft: None,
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

    fn with_lists(n: usize) -> ImportCtl {
        let mut c = ctl();
        c.export_lists = (0..n).map(|i| named(&format!("Liste {i}"), 3)).collect();
        c.run.sel = vec![false; n];
        c.run.sel[0] = true;
        c
    }

    #[test]
    fn a_link_import_never_deletes_an_old_file_draft() {
        // The draft belongs to the run that made it. A key left over from an abandoned file
        // import must not reach the creation of a list that came from a link.
        assert_eq!(
            draft_for_create(SourceKind::SpotifyTracks, Some("old"), 5),
            None
        );
        assert_eq!(
            draft_for_create(SourceKind::SpotifyPlaylist, Some("old"), 5),
            None
        );
        assert_eq!(
            draft_for_create(SourceKind::M3u, Some("k"), 5),
            Some(("k".to_owned(), 5))
        );
        assert_eq!(draft_for_create(SourceKind::M3u, None, 5), None);
        // And the key does not survive leaving the file: closing / a new source clears it.
        let mut c = ctl();
        let _ = c.export_job(list(3));
        assert!(c.draft_key.is_some());
        c.clear_export();
        assert!(c.draft_key.is_none() && c.active_draft.is_none());
    }

    #[test]
    fn every_job_gets_a_newer_generation() {
        let mut c = ctl();
        let a = c.export_job(list(3));
        let g1 = c.run.generation;
        let b = c.export_job(list(3));
        assert!(c.run.generation > g1);
        assert_eq!(a.saver.generation, g1);
        assert_eq!(b.saver.generation, c.run.generation);
        let x = next_generation();
        assert!(next_generation() > x);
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
        // "Tümünü seç" respects the per-run cap.
        let mut big = with_lists(MAX_BATCH_LISTS + 5);
        big.select_all_export();
        assert_eq!(big.run.selected().len(), MAX_BATCH_LISTS);
        // Ticking one more beyond the cap is refused with a message.
        big.toggle_export(MAX_BATCH_LISTS + 1);
        assert_eq!(big.run.selected().len(), MAX_BATCH_LISTS);
        assert!(matches!(big.flow.phase, Phase::Failed(_)));
    }

    #[test]
    fn a_batch_runs_the_ticked_lists_in_order_each_with_its_own_draft() {
        let mut c = with_lists(4);
        c.run.sel = vec![true, false, true, true];
        c.begin_files();
        assert_eq!((c.run.total, c.run.current), (3, Some(0)));
        assert_eq!(c.run.queue, [2, 3]);
        assert_eq!(c.batch_label(), "Liste 1/3");
        // The first list was created: it leaves the selection and the next one starts.
        c.mark_current_made();
        c.run.made += 1;
        c.advance_batch();
        assert_eq!(c.run.current, Some(2));
        assert_eq!(c.run.queue, [3]);
        assert_eq!(c.run.selected(), [2, 3]);
        assert_eq!(c.export_pick, 2);
        assert_eq!(c.batch_label(), "Liste 2/3");
        // Every list of the batch gets its own draft key and generation.
        let j2 = c.export_job(named("Liste 2", 3));
        let k2 = c.draft_key.clone();
        c.mark_current_made();
        c.run.made += 1;
        c.advance_batch();
        let j3 = c.export_job(named("Liste 3", 3));
        assert_ne!(k2, c.draft_key);
        assert!(j3.saver.generation > j2.saver.generation);
        assert!(c.run.queue.is_empty());
    }

    #[test]
    fn review_decisions_and_the_typed_name_come_back_after_a_restart() {
        use flowy_import::{ImportItem, ImportResult};
        let items: Vec<ImportItem> = (0..3)
            .map(|i| ImportItem {
                source: src(i),
                outcome: MatchOutcome::Uncertain {
                    best: yt(i),
                    confidence: 0.5,
                    alternatives: vec![yt(i + 10)],
                },
            })
            .collect();
        let mut c = ctl();
        c.flow.review = Some(super::super::Review::new(ImportResult {
            title: "L".into(),
            kind: SourceKind::M3u,
            source_total: Some(3),
            truncated: false,
            items,
            stopped: None,
        }));
        c.run.restore = Some((
            vec![
                SavedPick::Chosen(vec![0, 1]),
                SavedPick::Nothing,
                SavedPick::Undecided,
            ],
            Some("Benim adım".into()),
        ));
        c.apply_restore();
        let rev = c.flow.review.as_ref().unwrap();
        assert_eq!(rev.picks[0], Pick::Chosen(vec![0, 1]));
        assert_eq!(rev.picks[1], Pick::Nothing);
        assert_eq!(rev.picks[2], Pick::Undecided);
        assert!(c.run.restore.is_none(), "applied once");
        // The other direction: what the review holds is what the draft stores.
        assert_eq!(saved_pick(&rev.picks[0]), SavedPick::Chosen(vec![0, 1]));
        // A resumed draft hands its decisions to the next job.
        let mut d = Draft::new(SourceKind::M3u, "L".into(), (0..3).map(src).collect());
        d.picks = vec![SavedPick::Nothing; 3];
        d.name = Some("Ad".into());
        let mut c2 = ctl();
        c2.resume = Some(d);
        let _ = c2.export_job(list(3));
        let _ = c2;
    }

    #[test]
    fn a_save_that_cannot_be_written_is_visible_and_names_the_last_good_checkpoint() {
        let none = save_note_text(None, 10);
        let some = save_note_text(Some(4), 10);
        assert_ne!(none, some);
        assert!(some.contains("4/10"), "{some}");
        let mut c = ctl();
        c.run.generation = 7;
        c.set_save_note(6, "eski iş".into());
        assert!(c.run.save_note.is_empty(), "another run's note is ignored");
        c.set_save_note(7, some.clone());
        assert_eq!(c.run.save_note, some);
    }

    fn list(n: usize) -> PlaylistForMatching {
        PlaylistForMatching {
            name: "L".into(),
            description: None,
            tracks: (0..n).map(src).collect(),
        }
    }

    #[test]
    fn retry_and_resume_keep_finished_songs_and_never_duplicate() {
        let mut c = ctl();
        let first = c.export_job(list(5));
        assert_eq!(first.pending, [0, 1, 2, 3, 4]);
        {
            let mut d = first.draft.lock().unwrap();
            d.record(0, matched(0));
            d.record(1, matched(1));
        }
        // "Tekrar dene" on the same list: finished songs stay, only the rest is searched.
        let again = c.export_job(list(5));
        assert_eq!(again.pending, [2, 3, 4]);
        assert_eq!(
            c.draft_key.as_deref(),
            Some(again.draft.lock().unwrap().key().as_str())
        );
        // A different list starts from scratch.
        let other = c.export_job(list(6));
        assert_eq!(other.pending.len(), 6);

        // After a restart only the stored JSON is left: resume uses it, same key.
        let mut stored = Draft::new(SourceKind::M3u, "L".into(), (0..5).map(src).collect());
        stored.record(0, matched(0));
        stored.record(3, matched(3));
        let json = stored.encode().unwrap();
        let mut c2 = ctl();
        c2.resume = Draft::decode(&json);
        let job = c2.export_job(list(5));
        assert_eq!(job.pending, [1, 2, 4]);
        assert!(c2.resume.is_none(), "the resumed draft is used once");
    }
}
