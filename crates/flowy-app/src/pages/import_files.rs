//! Aktarma penceresinin dosya ve liste kısmı: CSV, Apple Music XML, M3U, düz metin, Spotify
//! veri dosyası ve yapıştırılan metin liste; ayrıca yarım kalan aktarmayı sürdürme.
//!
//! Dosyalar güvenilmez veridir: ayrıştırma `flowy_import::formats` içinde yereldir, ağ yok,
//! sınırlar orada uygulanır. Burada yalnız seçim, hata/uyarı metinleri ve taslak yönetimi var.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use flowy_import::draft::Draft;
use flowy_import::formats::{FileError, FileWarning, ReadFile};
use flowy_import::share_file::{ShareError, ShareFile};
use flowy_import::spotify_export::{
    ExportError, ExportOptions, PlaylistForMatching, read_spotify_export,
};
use flowy_import::{SourceKind, SourceTrack};
use slint::{ComponentHandle, SharedString};

use super::{ImportCtl, Phase, post_ctl, post_pages};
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
}

/// Taslağı depoya yazan küçük yardımcı; her iş parçacığından çağrılabilir.
#[derive(Clone)]
pub(super) struct DraftSaver {
    pub draft: Arc<Mutex<Draft>>,
}

impl DraftSaver {
    /// Taslağın şu anki hâlini depoya gönderir (boyut sınırını aşarsa yazılmaz).
    pub fn save(&self) {
        let (key, kind, title, total, done, json) = {
            let d = self.draft.lock().unwrap_or_else(|e| e.into_inner());
            let Some(json) = d.encode() else { return };
            (
                d.key(),
                format!("{:?}", d.kind),
                d.title.clone(),
                d.total() as u32,
                d.done() as u32,
                json,
            )
        };
        post_pages(move |p| {
            p.store_job(move |st| {
                if let Err(e) = st.save_import_draft(&key, &kind, &title, total, done, &json) {
                    crate::warn(format!("yarım kalan aktarma kaydedilemedi: {e:#}"));
                }
            })
        });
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
        self.draft_key = Some(draft.key());
        let pending = draft.pending();
        let draft = Arc::new(Mutex::new(draft));
        self.active_draft = Some(draft.clone());
        ExportJob {
            kind,
            draft,
            pending,
            truncated,
        }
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
        let job = ExportJob {
            kind: SourceKind::M3u,
            draft: Arc::new(Mutex::new(d)),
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
            export_cancel: None,
            previewing: false,
            auto_name: SharedString::new(),
            preview: super::super::PreviewTracker::default(),
        }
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
