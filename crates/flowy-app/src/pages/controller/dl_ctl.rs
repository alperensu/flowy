//! İndirme arayüzü: çekirdek olaylarını modellere yansıtır (yalnız etkilenen satırlar,
//! `UiBatch` ile ~4/sn), İndir düğmesi ve menüsü, "İndirilenler" listesi, ayarlar ve
//! çevrimdışı soluklaştırma. Saf mantık `pages::downloads`ta.
//!
//! Kural (controller.rs): burada `with_shell` yalnız arayüz geri çağrılarından çağrılır;
//! `on_core_event` yolunda asla.

use crate::i18n::t;
use std::collections::{BTreeSet, HashSet};
use std::time::{Duration, Instant};

use flowy_core::{AppCommand, CollectionKind, CoreEvent, DownloadState, QueueSource, track_key};
use flowy_plugin_api::Track;
use flowy_store::DOWNLOADS_QUALITY_KEY;
use slint::{ComponentHandle, Image, Model, ModelRc, TimerMode};

use super::drag_ctl::Add;
use super::{DialogCtx, MenuCtx, PagesCtl, post_pages, toast, vec_model, with_pages};
use crate::pages::downloads::{
    self, Bulk, ButtonClick, DL_ACTIVE, DlInfo, DlTracker, LibEntry, LibKind, UiBatch,
    click_action, entry_vm, row_code, row_dimmed, usage_text,
};
use crate::{
    DetailState, DownloadItem, DownloadsState, LibraryState, MenuEntry, Page, Pages, SettingsState,
    TrackRow,
};

/// Başlıktaki İndir düğmesinin hedefi: açık albüm / liste / beğenilenler.
#[derive(Debug, Clone)]
pub(super) struct DlTarget {
    pub kind: CollectionKind,
    pub id: String,
    pub title: String,
}

/// Menü eylemleri (kart 100.., liste seçici 200.., klasör 300..).
const DL_PAUSE: i32 = 400;
const DL_CANCEL: i32 = 401;
pub(super) const DL_REMOVE: i32 = 402;

/// İndirme klasörü (ses önbelleği; indirilenler orada sabitlenir).
const AUDIO_CACHE_DIR: &str = "audio-cache";
/// Not a song key: marks "the offline-ready list / used space may have changed" in the batch
/// that already merges download changes (so a burst of finished or removed downloads reloads
/// the lists once).
const OFFLINE_MARK: &str = "\0offline-ready";
const GIB: u64 = 1024 * 1024 * 1024;
/// Followed lists of other sources (YouTube Music, a connected computer) are read again this
/// often even when nothing asked for it, so songs added on another device arrive without the
/// list's page being opened.
const FOLLOW_SYNC_EVERY: Duration = Duration::from_secs(30 * 60);
/// A change event reads the YouTube Music lists again only if the last read is older.
const FOLLOW_SYNC_MIN_GAP: Duration = Duration::from_secs(60);
/// One followed YouTube Music list may take this long to read; a read that never answers
/// is given up (the list is read again at the next round).
const FOLLOW_READ_TIMEOUT: Duration = Duration::from_secs(60);
/// A background read that has not reported back after this long is considered lost: the
/// follow-up of remote lists never stops for good because of one stuck read.
const FOLLOW_BUSY_MAX: Duration = Duration::from_secs(10 * 60);
const AUTO_QUOTAS: [u64; 5] = [256 * 1024 * 1024, GIB, 2 * GIB, 5 * GIB, 10 * GIB];
/// The preset nearest to `quota` (a value saved by another build never picks the wrong chip
/// silently: it shows the closest one).
fn quota_index(quota: u64) -> i32 {
    AUTO_QUOTAS
        .iter()
        .enumerate()
        .min_by_key(|(_, v)| v.abs_diff(quota))
        .map_or(2, |(i, _)| i as i32)
}

fn quality_index(value: Option<&str>) -> i32 {
    match value {
        Some("best") => 1,
        Some("saver") => 2,
        _ => 0,
    }
}

/// Sayfa durumunda tutulan indirme alanları.
#[derive(Default)]
pub(super) struct DlState {
    pub tracker: DlTracker,
    pub batch: UiBatch,
    pub timer: slint::Timer,
    pub offline: bool,
    pub target: Option<DlTarget>,
    pub lib: Vec<LibEntry>,
    pub lib_keys: std::collections::HashMap<String, Vec<usize>>,
    pub lib_seq: u64,
    /// Periodic read of followed lists of other sources.
    pub follow_timer: slint::Timer,
    /// When the remote lists were last read, and whether a read is running.
    pub follow: FollowGate,
}

fn is_active(s: Option<DownloadState>) -> bool {
    matches!(s, Some(DownloadState::Queued | DownloadState::Downloading))
}

/// Which followed lists a sync reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FollowSync {
    /// Only a connected computer's lists (local reads of its mirrored catalog).
    Lan,
    /// Those and YouTube Music lists and albums, unless read less than a minute ago.
    All,
    /// Everything, whatever the last read (the periodic timer).
    Periodic,
}

/// Decides when the followed YouTube Music lists are read from the network: never two reads
/// at once, at most once a minute on catalog and library changes, always on the timer; a
/// read that never reports back stops blocking after [`FOLLOW_BUSY_MAX`].
#[derive(Default)]
pub(super) struct FollowGate {
    busy_since: Option<Instant>,
    last: Option<Instant>,
}

impl FollowGate {
    /// Whether this sync reads the remote lists; if so the read is marked as running.
    pub(super) fn start(&mut self, what: FollowSync, now: Instant) -> bool {
        let due = match what {
            FollowSync::Lan => false,
            FollowSync::All => self
                .last
                .is_none_or(|t| now.saturating_duration_since(t) >= FOLLOW_SYNC_MIN_GAP),
            FollowSync::Periodic => true,
        };
        let busy = self
            .busy_since
            .is_some_and(|t| now.saturating_duration_since(t) < FOLLOW_BUSY_MAX);
        if !due || busy {
            return false;
        }
        self.busy_since = Some(now);
        self.last = Some(now);
        true
    }

    /// The read started at `started` finished (a newer one is not cleared by an old one).
    pub(super) fn done(&mut self, started: Instant) {
        if self.busy_since == Some(started) {
            self.busy_since = None;
        }
    }
}

impl PagesCtl {
    /// Starts the periodic read of followed lists (once, at startup).
    pub(super) fn start_follow_timer(&self) {
        self.dl
            .follow_timer
            .start(TimerMode::Repeated, FOLLOW_SYNC_EVERY, || {
                with_pages(|p| p.sync_followed_lists(FollowSync::Periodic))
            });
    }

    /// Downloaded collections that follow a list living elsewhere get its current songs: a
    /// connected computer's list is read from its mirrored catalog, a YouTube Music list or
    /// album from the network, in the background. The core queues what they gained (and only
    /// if the collection still follows its list), exactly as when the page is opened. Runs
    /// on catalog and library changes, when the network client becomes ready and every
    /// [`FOLLOW_SYNC_EVERY`]; no page needs to be open.
    pub(super) fn sync_followed_lists(&mut self, what: FollowSync) {
        let Some(handle) = self.handle.clone() else {
            return;
        };
        let started = Instant::now();
        let meta = self
            .meta
            .clone()
            .filter(|_| self.dl.follow.start(what, started));
        let lan = crate::pages::devices::service();
        self.store(move |st| {
            let lists = st
                .download_collections_followed_elsewhere()
                .unwrap_or_default();
            let mut remote = Vec::new();
            for (kind, id, _) in lists {
                match (kind, super::super::PlaylistRoute::parse(&id)) {
                    (
                        CollectionKind::Playlist,
                        Some(super::super::PlaylistRoute::Lan { host, view }),
                    ) => {
                        let Some(service) = &lan else { continue };
                        if let Some((tracks, complete)) = read_lan_list(service, &host, &view) {
                            handle.send(AppCommand::SyncCollectionDownload {
                                kind,
                                id,
                                tracks: lan_follow_scope(&tracks),
                                complete,
                            });
                        }
                    }
                    (CollectionKind::Playlist, Some(super::super::PlaylistRoute::Remote(_)))
                    | (CollectionKind::Album, _) => remote.push((kind, id)),
                    _ => {}
                }
            }
            let Some(meta) = meta else {
                return;
            };
            if remote.is_empty() {
                post_pages(move |p| p.dl.follow.done(started));
                return;
            }
            meta.clone().spawn(async move {
                for (kind, id) in remote {
                    let yt = meta.yt.clone();
                    let key = id.clone();
                    let read = tokio::time::timeout(
                        FOLLOW_READ_TIMEOUT,
                        crate::meta::guarded(async move {
                            if kind == CollectionKind::Album {
                                use flowy_plugin_api::MetadataProvider;
                                yt.album(&key).await.map(|a| (a.tracks, true))
                            } else {
                                yt.playlist_full(&key, flowy_store::Store::MAX_COLLECTION_TRACKS)
                                    .await
                                    .map(|f| (f.playlist.tracks, f.complete))
                            }
                        }),
                    )
                    .await;
                    // A list that cannot be read now (or in time) is read at the next round.
                    if let Ok(Ok((tracks, complete))) = read {
                        handle.send(AppCommand::SyncCollectionDownload {
                            kind,
                            id,
                            tracks,
                            complete,
                        });
                    }
                }
                post_pages(move |p| p.dl.follow.done(started));
            });
        });
    }

    /// Açılışta kayıtlı indirmeleri izleyiciye yükler (olaylar yalnız değişimi bildirir).
    pub(super) fn load_downloads(&self) {
        self.store(|st| {
            let rows: Vec<(String, DlInfo)> = st
                .downloads_list()
                .unwrap_or_default()
                .iter()
                .map(|r| {
                    (
                        track_key(&r.track),
                        DlInfo {
                            state: r.state,
                            bytes_done: r.bytes_done,
                            bytes_total: r.bytes_total,
                        },
                    )
                })
                .collect();
            let saver = st.get::<String>(DOWNLOADS_QUALITY_KEY).as_deref() == Some("saver");
            post_pages(move |p| {
                p.dl.tracker.seed(rows);
                if let Some(ui) = p.ui() {
                    ui.global::<SettingsState>()
                        .set_dl_quality(if saver { 1 } else { 0 });
                }
                p.apply_dl_models(None);
                p.refresh_dl_button();
                p.refresh_dl_settings();
                p.refresh_lib_view();
            });
        });
    }

    /// İndirme olayları ve çevrimdışı durumu (`on_core_event` içinden).
    pub(super) fn dl_core_event(&mut self, ev: &CoreEvent) {
        match ev {
            CoreEvent::DownloadChanged(u) => {
                self.dl.tracker.update(u);
                self.dl_mark(&u.key);
                if u.state == DownloadState::Done {
                    self.dl_mark(OFFLINE_MARK);
                }
            }
            CoreEvent::DownloadRemoved { key } => {
                self.dl.tracker.remove(key);
                self.dl_mark(key);
                self.dl_mark(OFFLINE_MARK);
            }
            CoreEvent::DownloadCollectionsChanged => {
                self.refresh_lib_view();
                self.dl_mark(OFFLINE_MARK);
            }
            CoreEvent::OfflineReadyChanged => self.dl_mark(OFFLINE_MARK),
            CoreEvent::OfflineChanged(off) if self.dl.offline != *off => {
                self.dl.offline = *off;
                if let Some(ui) = self.ui() {
                    ui.global::<Pages>().set_offline(*off);
                }
                self.apply_dl_models(None);
            }
            _ => {}
        }
    }

    /// Anahtar değişti: arayüz yazımı en çok 250 ms'de bir, tek geçişte.
    fn dl_mark(&mut self, key: &str) {
        if let Some(delay) = self.dl.batch.mark(key, Instant::now()) {
            self.dl.timer.start(TimerMode::SingleShot, delay, || {
                with_pages(|p| p.dl_flush())
            });
        }
    }

    fn dl_flush(&mut self) {
        let keys = self.dl.batch.flush(Instant::now());
        if keys.is_empty() {
            return;
        }
        let mut set: HashSet<String> = keys.into_iter().collect();
        let offline_changed = set.remove(OFFLINE_MARK);
        self.apply_dl_models(Some(&set));
        self.refresh_dl_button();
        self.refresh_lib_rows(&set);
        self.refresh_dl_settings();
        if offline_changed {
            self.refresh_sidebar_downloads();
            self.refresh_offline_ready();
            // Used space moves only when a download finished or was removed, not on progress.
            if self.route.0 == Page::Settings {
                self.refresh_auto_usage();
            }
        }
    }

    fn refresh_sidebar_downloads(&self) {
        self.store(|st| {
            let Some(downloads) = crate::bridge::SidebarDownloads::load(st) else {
                return;
            };
            post_pages(move |p| {
                let Some(ui) = p.ui() else { return };
                if downloads.update(&ui.global::<crate::AppState>().get_library()) {
                    crate::plakci::raf_yenile(&ui);
                }
            });
        });
    }

    pub(super) fn refresh_offline_ready(&mut self) {
        if self.route.0 == Page::Library {
            self.load_library(&self.route.1.clone());
        }
        if self.route.1 == "smart:offline-ready" {
            self.reload_detail();
        }
        if self.route.0 == Page::Home {
            self.load_home(false);
        }
    }

    /// Satırın indirme alanları: (kod, ilerleme, soluk).
    fn dl_fields(&self, key: &str) -> (i32, f32, bool) {
        // Bağlı bilgisayardan gelen şarkı: çevrimdışı kopya durumu, soluk değil (yerel ağda
        // internet gerekmez).
        if let Some((code, progress)) = self.lan_dl.get(key) {
            return (*code, *progress, false);
        }
        let st = self.dl.tracker.state(key);
        let code = row_code(st);
        let progress = if code == DL_ACTIVE {
            self.dl
                .tracker
                .get(key)
                .map(DlInfo::fraction)
                .unwrap_or(0.0)
        } else {
            0.0
        };
        (
            code,
            progress,
            row_dimmed(self.dl.offline, st) && self.route.1 != "smart:offline-ready",
        )
    }

    /// Yeni kurulan satırlara indirme alanlarını yazar.
    pub(super) fn decorate_rows(&self, rows: &mut [TrackRow]) {
        for r in rows.iter_mut() {
            let (dl, progress, dimmed) = self.dl_fields(&r.key);
            r.dl = dl;
            r.dl_progress = progress;
            r.dimmed = dimmed;
        }
        self.stamp_personal_rows(rows);
    }

    /// Açık şarkı modellerinde yalnız `only` anahtarlı (hepsi: `None`) ve değişmiş satırları yazar.
    pub(super) fn apply_dl_models(&self, only: Option<&HashSet<String>>) {
        let Some(ui) = self.ui() else { return };
        let upd = |m: ModelRc<TrackRow>| {
            for i in 0..m.row_count() {
                let Some(mut r) = m.row_data(i) else { continue };
                if only.is_some_and(|s| !s.contains(r.key.as_str())) {
                    continue;
                }
                let (dl, progress, dimmed) = self.dl_fields(&r.key);
                if r.dl != dl || r.dimmed != dimmed || (r.dl_progress - progress).abs() > 0.001 {
                    r.dl = dl;
                    r.dl_progress = progress;
                    r.dimmed = dimmed;
                    m.set_row_data(i, r);
                }
            }
        };
        upd(ui.global::<crate::SearchState>().get_tracks());
        upd(ui.global::<DetailState>().get_tracks());
        self.artist_track_models(&ui).into_iter().for_each(upd);
        self.artist_refresh_downloads();
    }

    // --- Başlıktaki İndir düğmesi ---

    /// Detay sayfası için hedefi kurar (albüm, liste, beğenilenler; sanatçıda yok).
    pub(super) fn set_dl_target(&mut self, page: Page, id: &str, title: &str) {
        self.dl.target = dl_target_for(page, id, title);
        self.refresh_dl_button();
    }

    pub(super) fn clear_dl_target(&mut self) {
        self.dl.target = None;
        self.refresh_dl_button();
    }

    /// İndirme düğmesinin ilgilendiği şarkılar: bağlı bilgisayarın listesinde yalnız
    /// indirilebilir (YouTube Music kimlikli) olanlar; bilgisayarın yerel dosyaları düğmeyi
    /// "indirildi"ye ulaştırmaz ve hiç indirilecek şarkısı olmayan liste düğme göstermez.
    fn dl_scope(&self, tracks: &[Track]) -> Vec<Track> {
        dl_scope_tracks(self.dl.target.as_ref(), tracks)
    }

    fn detail_tracks(&self) -> Vec<Track> {
        self.lists.get("detail").cloned().unwrap_or_default()
    }

    pub(super) fn refresh_dl_button(&self) {
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DetailState>();
        let tracks = self.dl_scope(self.lists.get("detail").map(Vec::as_slice).unwrap_or(&[]));
        let visible = self.dl.target.is_some()
            && matches!(self.route.0, Page::Album | Page::Playlist)
            && !tracks.is_empty();
        if d.get_dl_visible() != visible {
            d.set_dl_visible(visible);
        }
        if !visible {
            return;
        }
        let keys: Vec<String> = tracks.iter().map(track_key).collect();
        let vm = self.dl.tracker.button(keys.iter().map(String::as_str));
        if d.get_dl_state() != vm.state.index() {
            d.set_dl_state(vm.state.index());
        }
        if d.get_dl_label().as_str() != vm.label {
            d.set_dl_label(vm.label.as_str().into());
        }
        if (d.get_dl_progress() - vm.progress).abs() > 0.001 {
            d.set_dl_progress(vm.progress);
        }
    }

    /// İndir düğmesine basıldı (`x`, `y`: iniyorken menünün açılacağı yer).
    pub(super) fn dl_click(&mut self, x: f32, y: f32) {
        let Some(target) = self.dl.target.clone() else {
            return;
        };
        let tracks = self.dl_scope(&self.detail_tracks());
        self.dl_click_on(target, tracks, x, y);
    }

    /// Bir koleksiyonun İndir düğmesi: boşta indirir, duraklamışta sürdürür, iniyorken menü açar.
    pub(super) fn dl_click_on(&mut self, target: DlTarget, tracks: Vec<Track>, x: f32, y: f32) {
        let keys: Vec<String> = tracks.iter().map(track_key).collect();
        let vm = self.dl.tracker.button(keys.iter().map(String::as_str));
        match click_action(vm.state) {
            // Büyük bağlı-bilgisayar listeleri ve birleşik Beğenilenler önce onay ister
            // (`apply_add`); kabul edilirse aynı komut gider.
            ButtonClick::Download => self.apply_add(Add::Download(target), tracks),
            ButtonClick::Resume | ButtonClick::Retry => {
                for t in &tracks {
                    if matches!(
                        self.dl.tracker.state(&track_key(t)),
                        Some(DownloadState::Paused | DownloadState::Failed)
                    ) {
                        self.send_quiet(AppCommand::ResumeDownloads(Some(t.clone())));
                    }
                }
            }
            ButtonClick::Menu => {
                let e =
                    |label: &str, action: i32, icon: &str, group: i32, danger: bool| MenuEntry {
                        label: label.into(),
                        action,
                        enabled: true,
                        icon: icon.into(),
                        group,
                        danger,
                        ..Default::default()
                    };
                let mut entries = Vec::new();
                if vm.state == downloads::ButtonState::Active {
                    entries.push(e(t("Duraklat"), DL_PAUSE, "pause", 0, false));
                    entries.push(e(t("İptal"), DL_CANCEL, "x", 0, false));
                }
                entries.push(e(
                    t("İndirilenlerden kaldır"),
                    DL_REMOVE,
                    "trash-2",
                    1,
                    true,
                ));
                let title = target.title.clone();
                self.open_menu(MenuCtx::Download { target, tracks }, title, entries, x, y);
            }
        }
    }

    /// Başlık menüsü eylemi: koleksiyonun şarkıları üzerinde tek tek (`None` tüm indirmeleri
    /// etkilerdi).
    pub(super) fn dl_menu_action(&mut self, target: DlTarget, tracks: Vec<Track>, action: i32) {
        match action {
            DL_PAUSE => {
                for t in &tracks {
                    if is_active(self.dl.tracker.state(&track_key(t))) {
                        self.send_quiet(AppCommand::PauseDownloads(Some(t.clone())));
                    }
                }
            }
            DL_CANCEL => {
                for t in &tracks {
                    if matches!(
                        self.dl.tracker.state(&track_key(t)),
                        Some(s) if s != DownloadState::Done
                    ) {
                        self.send_quiet(AppCommand::CancelDownload(t.clone()));
                    }
                }
            }
            DL_REMOVE => {
                let (kind, id) = (target.kind, target.id);
                self.store(move |st| {
                    let exists = st.download_collection_exists(kind, &id);
                    post_pages(move |p| {
                        if exists {
                            p.send_quiet(AppCommand::RemoveCollectionDownload { kind, id });
                        } else {
                            // Şarkılar tek tek indirilmişti: koleksiyon kaydı yok.
                            for t in &tracks {
                                if p.dl.tracker.get(&track_key(t)).is_some() {
                                    p.send_quiet(AppCommand::RemoveDownload(t.clone()));
                                }
                            }
                        }
                        toast(t("İndirilenlerden kaldırıldı"));
                    });
                });
            }
            _ => {}
        }
    }

    // --- Kütüphane → İndirilenler ---

    /// Kayıtlı koleksiyonları ve tek başına şarkıları okur, listeyi kurar.
    pub(super) fn load_downloads_list(&mut self) {
        self.dl.lib_seq += 1;
        let seq = self.dl.lib_seq;
        if let Some(ui) = self.ui() {
            let d = ui.global::<DownloadsState>();
            if d.get_items().row_count() == 0 {
                d.set_status(0);
            }
        }
        self.store(move |st| {
            let rows = st.downloads_list().unwrap_or_default();
            let colls = st.download_collections().unwrap_or_default();
            let members = st.download_memberships().unwrap_or_default();
            let entries = downloads::build_library(&rows, &colls, &members);
            post_pages(move |p| {
                if seq == p.dl.lib_seq {
                    p.show_downloads_list(entries);
                }
            });
        });
    }

    fn show_downloads_list(&mut self, entries: Vec<LibEntry>) {
        let Some(ui) = self.ui() else { return };
        let items: Vec<DownloadItem> = entries.iter().map(|e| self.download_item(e)).collect();
        let mut keys: std::collections::HashMap<String, Vec<usize>> =
            std::collections::HashMap::new();
        for (i, e) in entries.iter().enumerate() {
            for k in &e.members {
                keys.entry(k.clone()).or_default().push(i);
            }
        }
        let d = ui.global::<DownloadsState>();
        d.set_status(if items.is_empty() { 3 } else { 1 });
        let ids = |v: &mut dyn Iterator<Item = DownloadItem>| -> Vec<String> {
            v.map(|r| format!("{}:{}", r.kind, r.id)).collect()
        };
        let shown = d.get_items();
        let old = ids(&mut shown.iter());
        let new = ids(&mut items.iter().cloned());
        if crate::pages::row_sync::sync(&shown, old, items.clone(), new).is_none() {
            d.set_items(vec_model(items));
        }
        self.dl.lib = entries;
        self.dl.lib_keys = keys;
        self.refresh_lib_header();
    }

    fn download_item(&self, e: &LibEntry) -> DownloadItem {
        let vm = entry_vm(e, &self.dl.tracker);
        DownloadItem {
            kind: e.kind_name().into(),
            id: e.id.as_str().into(),
            title: crate::pages::ui_text(&e.title),
            subtitle: crate::pages::ui_text(&vm.subtitle),
            state: vm.state.index(),
            progress: vm.progress,
            art: Image::default(),
            art_url: e
                .cover
                .as_ref()
                .map(crate::pages::row_art_url)
                .unwrap_or_default(),
        }
    }

    /// Toplam boyut ve "Tümünü duraklat/sürdür" (liste açıkken).
    fn refresh_lib_header(&self) {
        let Some(ui) = self.ui() else { return };
        let d = ui.global::<DownloadsState>();
        let (n, bytes) = self.dl.tracker.done_totals();
        let text = usage_text(n, bytes);
        if d.get_total_text().as_str() != text {
            d.set_total_text(text.into());
        }
        let bulk = match self.dl.tracker.bulk() {
            Bulk::None => 0,
            Bulk::Pause => 1,
            Bulk::Resume => 2,
        };
        if d.get_bulk() != bulk {
            d.set_bulk(bulk);
        }
    }

    fn lib_view_open(&self) -> bool {
        self.route.0 == Page::Library
            && self.ui().is_some_and(|ui| {
                let l = ui.global::<LibraryState>();
                l.get_filter() == 4 && !l.get_in_folder()
            })
    }

    fn refresh_lib_view(&mut self) {
        if self.lib_view_open() {
            self.load_downloads_list();
        }
    }

    /// Etkilenen liste satırlarını günceller; listede olmayan/kaybolan şarkı varsa yeniden yükler.
    fn refresh_lib_rows(&mut self, keys: &HashSet<String>) {
        if !self.lib_view_open() {
            return;
        }
        let mut rows = BTreeSet::new();
        let mut reload = false;
        for k in keys {
            let tracked = self.dl.tracker.get(k).is_some();
            match self.dl.lib_keys.get(k) {
                Some(v) => {
                    reload |= !tracked;
                    rows.extend(v.iter().copied());
                }
                None => reload |= tracked,
            }
        }
        if reload {
            self.load_downloads_list();
            return;
        }
        let Some(ui) = self.ui() else { return };
        let m = ui.global::<DownloadsState>().get_items();
        for i in rows {
            let (Some(e), Some(mut item)) = (self.dl.lib.get(i), m.row_data(i)) else {
                continue;
            };
            let vm = entry_vm(e, &self.dl.tracker);
            if item.state != vm.state.index()
                || item.subtitle.as_str() != vm.subtitle
                || (item.progress - vm.progress).abs() > 0.001
            {
                item.state = vm.state.index();
                item.subtitle = crate::pages::ui_text(&vm.subtitle);
                item.progress = vm.progress;
                m.set_row_data(i, item);
            }
        }
        self.refresh_lib_header();
    }

    /// Satıra basıldı: koleksiyon sayfası ya da şarkıyı çal.
    pub(super) fn downloads_open(&mut self, i: i32) {
        let Some(e) = usize::try_from(i)
            .ok()
            .and_then(|i| self.dl.lib.get(i))
            .cloned()
        else {
            return;
        };
        match e.kind {
            LibKind::Collection(CollectionKind::Album) => self.navigate(Page::Album, &e.id),
            LibKind::Collection(CollectionKind::Playlist) => self.navigate(Page::Playlist, &e.id),
            LibKind::Collection(CollectionKind::Automatic) => self.navigate(Page::Playlist, &e.id),
            LibKind::Collection(CollectionKind::Liked) => {
                self.navigate(Page::Playlist, super::super::LIKED_ROUTE)
            }
            LibKind::Track => {
                let songs: Vec<&LibEntry> = self
                    .dl
                    .lib
                    .iter()
                    .filter(|x| x.kind == LibKind::Track)
                    .collect();
                let start = songs.iter().position(|x| x.id == e.id).unwrap_or(0);
                let tracks: Vec<Track> = songs.iter().filter_map(|x| x.track.clone()).collect();
                if !tracks.is_empty() {
                    self.send(AppCommand::PlayContext {
                        tracks,
                        start,
                        source: QueueSource::Search,
                    });
                }
            }
        }
    }

    /// Satırı indirilenlerden kaldırır.
    pub(super) fn downloads_remove(&mut self, i: i32) {
        let Some(e) = usize::try_from(i)
            .ok()
            .and_then(|i| self.dl.lib.get(i))
            .cloned()
        else {
            return;
        };
        match (e.kind, e.track) {
            (LibKind::Collection(kind), _) => {
                self.send(AppCommand::RemoveCollectionDownload { kind, id: e.id });
            }
            (LibKind::Track, Some(t)) => self.send(AppCommand::RemoveDownload(t)),
            _ => {}
        }
        toast(t("İndirilenlerden kaldırıldı"));
    }

    /// "Tümünü duraklat / sürdür".
    pub(super) fn downloads_toggle_all(&mut self) {
        match self.dl.tracker.bulk() {
            Bulk::Pause => self.send(AppCommand::PauseDownloads(None)),
            Bulk::Resume => {
                self.send(AppCommand::ResumeDownloads(None));
                // What followed lists elsewhere gained meanwhile was not taken.
                self.sync_followed_lists(FollowSync::Periodic);
            }
            Bulk::None => {}
        }
    }

    // --- Ayarlar → İndirmeler ---

    pub(super) fn refresh_dl_settings(&self) {
        if self.route.0 != Page::Settings {
            return;
        }
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<SettingsState>();
        let (n, bytes) = self.dl.tracker.done_totals();
        let text = usage_text(n, bytes);
        if s.get_dl_usage_text().as_str() != text {
            s.set_dl_usage_text(text.into());
        }
        if let Some(dir) = self.downloads_dir() {
            let d = dir.display().to_string();
            if s.get_dl_folder().as_str() != d {
                s.set_dl_folder(d.into());
            }
        }
    }

    fn downloads_dir(&self) -> Option<std::path::PathBuf> {
        self.images_dir.parent().map(|p| p.join(AUDIO_CACHE_DIR))
    }

    /// Only the "Kullanılan" figure of the automatic downloads (the switches the user may be
    /// touching right now are left alone).
    fn refresh_auto_usage(&self) {
        self.store(|st| {
            let usage = super::super::settings::format_bytes(st.auto_download_usage());
            post_pages(move |p| {
                if let Some(ui) = p.ui() {
                    ui.global::<SettingsState>().set_auto_usage(usage.into());
                }
            });
        });
    }

    pub(super) fn load_auto_download_settings(&self) {
        self.store(|st| {
            let frequent = st.auto_frequent_enabled();
            let liked = st.get(flowy_store::AUTO_LIKED_KEY).unwrap_or(false);
            let wifi = st
                .get(flowy_store::WIFI_ONLY_KEY)
                .unwrap_or(cfg!(target_os = "android"));
            let quota = st.auto_quota();
            let wifi_quality =
                quality_index(st.get::<String>(flowy_store::WIFI_QUALITY_KEY).as_deref());
            let mobile_quality =
                quality_index(st.get::<String>(flowy_store::MOBILE_QUALITY_KEY).as_deref());
            let usage = super::super::settings::format_bytes(st.auto_download_usage());
            post_pages(move |p| {
                if let Some(ui) = p.ui() {
                    let s = ui.global::<SettingsState>();
                    s.set_auto_frequent(frequent);
                    s.set_auto_liked(liked);
                    s.set_wifi_only(wifi);
                    s.set_auto_quota_index(quota_index(quota));
                    // Only Android can tell a metered network from an unmetered one.
                    s.set_net_aware(cfg!(target_os = "android"));
                    s.set_wifi_quality(wifi_quality);
                    s.set_mobile_quality(mobile_quality);
                    s.set_auto_usage(usage.into());
                }
            });
        });
    }

    pub(super) fn set_auto_download_setting(&self, key: &'static str, value: bool) {
        let handle = self.handle.clone();
        self.store(move |st| {
            if st.set(key, &value).is_ok() {
                // Switching a source on forgets what the user removed from THAT source only.
                if value {
                    let source = match key {
                        flowy_store::AUTO_FREQUENT_KEY => Some(flowy_store::AutoSource::Frequent),
                        flowy_store::AUTO_LIKED_KEY => Some(flowy_store::AutoSource::Liked),
                        _ => None,
                    };
                    if let Some(source) = source {
                        let _ = st.auto_download_reset_skips(source);
                    }
                }
                if let Some(h) = handle {
                    h.send(AppCommand::ReconcileAutoDownloads);
                }
            }
            post_pages(|p| p.load_auto_download_settings());
        });
    }

    pub(super) fn set_auto_quota(&self, index: i32) {
        let Some(&quota) = AUTO_QUOTAS.get(index as usize) else {
            return;
        };
        let handle = self.handle.clone();
        self.store(move |st| {
            if st.set(flowy_store::AUTO_QUOTA_KEY, &quota).is_ok()
                && let Some(h) = handle
            {
                h.send(AppCommand::ReconcileAutoDownloads);
            }
            post_pages(|p| p.load_auto_download_settings());
        });
    }

    pub(super) fn set_network_quality(&self, key: &'static str, index: i32) {
        let value = match index {
            1 => "best",
            2 => "saver",
            _ => "auto",
        };
        let handle = self.handle.clone();
        self.store(move |st| {
            save_then_refresh(st, key, value, || {
                if let Some(h) = handle {
                    h.send(AppCommand::RefreshStreamQuality);
                }
            });
            post_pages(|p| p.load_auto_download_settings());
        });
    }

    pub(super) fn set_dl_quality(&mut self, i: i32) {
        let saver = i == 1;
        if let Some(ui) = self.ui() {
            ui.global::<SettingsState>().set_dl_quality(i.clamp(0, 1));
        }
        self.persist(
            DOWNLOADS_QUALITY_KEY,
            if saver { "saver" } else { "best" }.to_string(),
        );
    }

    pub(super) fn open_downloads_folder(&self) {
        let opened = self
            .downloads_dir()
            .is_some_and(|d| crate::window::open_folder(&d));
        if !opened {
            toast(t("İndirme klasörü açılamadı"));
        }
    }

    pub(super) fn confirm_delete_downloads(&mut self) {
        if !self.dl.tracker.is_empty() {
            self.open_delete_downloads_dialog();
            return;
        }
        // Şarkısı kalmamış koleksiyon kayıtları da silinecek içeriktir.
        self.store(|st| {
            let any = st.download_collections().is_ok_and(|c| !c.is_empty());
            post_pages(move |p| {
                if any {
                    p.open_delete_downloads_dialog();
                } else {
                    toast(t("Silinecek indirme yok"));
                }
            });
        });
    }

    fn open_delete_downloads_dialog(&mut self) {
        self.open_dialog(
            DialogCtx::DeleteDownloads,
            t("İndirilenleri sil"),
            t("Bütün indirilen şarkılar ve koleksiyonlar bu bilgisayardan silinir. Kütüphanen ve listelerin silinmez."),
            false,
            "",
            t("Sil"),
            true,
        );
    }

    /// Tüm indirmeleri kaldırır: koleksiyonlar (şarkılarıyla) ve tek başına kalanlar.
    pub(super) fn delete_all_downloads(&self) {
        let Some(h) = self.handle.clone() else {
            toast(t("Oynatıcı henüz hazır değil"));
            return;
        };
        // Silme komutları çekirdeğe gider: çalışan indirme durur, dosyalar ve kapaklar temizlenir.
        self.store(move |st| {
            for c in st.download_collections().unwrap_or_default() {
                h.send(AppCommand::RemoveCollectionDownload {
                    kind: c.kind,
                    id: c.id,
                });
            }
            for r in st.downloads_list().unwrap_or_default() {
                h.send(AppCommand::RemoveDownload(r.track));
            }
            toast(t("İndirilenler siliniyor"));
        });
    }
}

/// Kütüphane listesindeki kapaklar gelince (`apply_art`) modele yazar.
pub(super) fn fill_download_art(ui: &crate::AppWindow, url: &str, img: &Image) {
    let m: ModelRc<DownloadItem> = ui.global::<DownloadsState>().get_items();
    for i in 0..m.row_count() {
        if let Some(mut r) = m.row_data(i)
            && r.art_url.as_str() == url
        {
            r.art = img.clone();
            m.set_row_data(i, r);
        }
    }
}

/// Sayfa kapanınca kapakları bırakır.
pub(super) fn strip_download_art(ui: &crate::AppWindow) {
    let m: ModelRc<DownloadItem> = ui.global::<DownloadsState>().get_items();
    for i in 0..m.row_count() {
        if let Some(mut r) = m.row_data(i)
            && r.art.size().width > 0
        {
            r.art = Image::default();
            m.set_row_data(i, r);
        }
    }
}

/// Detay sayfasının indirme hedefi (albüm, liste, beğenilenler, bağlı bilgisayarın listesi);
/// sanatçıda, akıllı listelerde ve bilgisayarın "tüm şarkılar"ında düğme yoktur.
pub(super) fn dl_target_for(page: Page, id: &str, title: &str) -> Option<DlTarget> {
    use super::super::{LanView, PlaylistRoute};
    match (page, PlaylistRoute::parse(id)) {
        (Page::Album, _) => Some(DlTarget {
            kind: CollectionKind::Album,
            id: id.to_string(),
            title: title.to_string(),
        }),
        (Page::Playlist, Some(PlaylistRoute::Liked)) => Some(DlTarget {
            kind: CollectionKind::Liked,
            id: super::super::LIKED_ROUTE.to_string(),
            title: title.to_string(),
        }),
        (Page::Playlist, Some(PlaylistRoute::Automatic(_))) => Some(DlTarget {
            kind: CollectionKind::Automatic,
            id: id.to_string(),
            title: title.to_string(),
        }),
        // Bağlı bilgisayarın listesi: YouTube Music kimlikli şarkıları telefona indirilir
        // (bilgisayarın yerel dosyaları kendi çevrimdışı kopyasıyla ayrı yönetilir).
        (
            Page::Playlist,
            Some(PlaylistRoute::Lan {
                view: LanView::Playlist(_) | LanView::Likes,
                ..
            }),
        ) => Some(DlTarget {
            kind: CollectionKind::Playlist,
            id: id.to_string(),
            title: title.to_string(),
        }),
        (
            Page::Playlist,
            Some(PlaylistRoute::Smart(_) | PlaylistRoute::LocalLibrary | PlaylistRoute::Lan { .. }),
        ) => None,
        (Page::Playlist, Some(_)) => Some(DlTarget {
            kind: CollectionKind::Playlist,
            id: id.to_string(),
            title: title.to_string(),
        }),
        _ => None,
    }
}

/// A connected computer's list from its mirrored catalog: its tracks and whether they are the
/// whole list (a catalog whose last refresh failed may be behind, so nothing is dropped from
/// the collection on its basis). `None`: the computer or the list is gone.
fn read_lan_list(
    service: &crate::lan_service::LanService,
    host: &str,
    view: &super::super::LanView,
) -> Option<(Vec<Track>, bool)> {
    let rx = service.receiver();
    let rec = rx.store().lan_host(host).ok()??;
    let tracks = match view {
        super::super::LanView::Likes => rx.liked_tracks(host).ok()?,
        super::super::LanView::Playlist(id) => {
            if !rx
                .playlists(host)
                .ok()?
                .iter()
                .any(|p| &p.playlist_id == id)
            {
                return None;
            }
            rx.playlist_tracks(host, id).ok()?
        }
        super::super::LanView::All => return None,
    };
    Some((tracks, !rec.stale && rec.refreshed_at.is_some()))
}

/// Saves a stream quality and only then asks the core to use it: the core reads the stored
/// value on this command, and a URL resolved or preloaded under the old quality must not play
/// the next song. A value that could not be saved sends nothing.
fn save_then_refresh(st: &flowy_store::Store, key: &str, value: &str, refresh: impl FnOnce()) {
    match st.set(key, &value) {
        Ok(()) => refresh(),
        Err(e) => crate::warn(format!("ayar kaydedilemedi ({key}): {e:#}")),
    }
}

/// The songs of a computer's list the phone downloads (the download button's rule).
fn lan_follow_scope(tracks: &[Track]) -> Vec<Track> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    tracks
        .iter()
        .filter(|t| is_downloadable(t) && seen.insert((t.provider.clone(), t.id.clone())))
        .cloned()
        .collect()
}

/// Koleksiyon indirmesine girebilen şarkı: yalnız YouTube Music ve geçerli 11 karakterlik
/// video kimliği (boşluklu, yol ya da URL benzeri kimlikler ve başka sağlayıcılar değil).
pub(super) fn is_downloadable(t: &Track) -> bool {
    t.provider == flowy_ytmusic::PROVIDER_ID && flowy_ytmusic::is_valid_video_id(&t.id)
}

/// Birleşik Beğenilenler kartının indirme kapsamı (`dl_scope_tracks` ile aynı kural).
pub(super) fn dl_scope_for_liked(tracks: &[Track]) -> Vec<Track> {
    let target = DlTarget {
        kind: CollectionKind::Liked,
        id: super::super::LIKED_ROUTE.to_string(),
        title: String::new(),
    };
    dl_scope_tracks(Some(&target), tracks)
}

/// Tek şarkı indirmesi engellenir mi: yalnız Android'de ve çekirdeğin indirebileceği türden
/// değilse (yerel/bilgisayar dosyaları kendi yolunu izler; diğeri YouTube Music + geçerli
/// kimlik olmalı). Masaüstü aynen.
pub(super) fn track_download_blocked(t: &Track) -> bool {
    track_download_blocked_for(t, cfg!(target_os = "android"))
}

fn track_download_blocked_for(t: &Track, android: bool) -> bool {
    android && !flowy_core::is_local(t) && !is_downloadable(t)
}

/// İndirme düğmesinin ilgilendiği şarkılar. Android'de her hedefte (birleşik Beğenilenler
/// dahil) ve bağlı bilgisayarın listelerinde yalnız indirilebilir olanlar (`is_downloadable`)
/// sayılır ve `(sağlayıcı, kimlik)` ile tekrarsızlaştırılır: bilgisayarın yerel dosyaları
/// düğmeyi "indirildi"ye ulaştırmaz, indirilecek şarkısı olmayan liste düğme göstermez.
/// Masaüstünde diğer hedefler aynen kalır.
pub(super) fn dl_scope_tracks(target: Option<&DlTarget>, tracks: &[Track]) -> Vec<Track> {
    dl_scope_for(target, tracks, cfg!(target_os = "android"))
}

fn dl_scope_for(target: Option<&DlTarget>, tracks: &[Track], android: bool) -> Vec<Track> {
    let lan = target.is_some_and(|t| t.id.starts_with(super::super::LAN_PREFIX));
    if !android && !lan {
        return tracks.to_vec();
    }
    let mut seen: HashSet<(String, String)> = HashSet::new();
    tracks
        .iter()
        .filter(|t| is_downloadable(t) && seen.insert((t.provider.clone(), t.id.clone())))
        .cloned()
        .collect()
}

/// Bir koleksiyon indirmesinin bırakma/tıklama anındaki kararı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DownloadPlan {
    /// Çekirdeğin koleksiyon tavanını (`Store::MAX_COLLECTION_TRACKS`) aşıyor: onay penceresi
    /// açılmadan reddedilir.
    TooLarge,
    /// Büyük indirme: önce onay istenir.
    Confirm,
    /// Doğrudan başlar.
    Go,
}

/// `n` şarkılık (kapsam süzülmüş) indirmenin kararı: tavan onaydan ÖNCE denetlenir, aksi hâlde
/// kullanıcı onayladığı indirmenin çekirdekte reddedildiğini görürdü.
pub(super) fn download_plan(target: &DlTarget, n: usize) -> DownloadPlan {
    download_plan_for(target, n, cfg!(target_os = "android"))
}

fn download_plan_for(target: &DlTarget, n: usize, android: bool) -> DownloadPlan {
    if n > flowy_store::Store::MAX_COLLECTION_TRACKS {
        DownloadPlan::TooLarge
    } else if big_download_for(target, n, android) {
        DownloadPlan::Confirm
    } else {
        DownloadPlan::Go
    }
}

/// Tek tıkla indirilecek şarkı sayısı `PagesCtl::BIG_ADD`'i aşıyorsa onay istenir: bağlı
/// bilgisayarın listeleri ve (Android'de) birleşik Beğenilenler.
fn big_download_for(target: &DlTarget, n: usize, android: bool) -> bool {
    n > PagesCtl::BIG_ADD
        && (target.id.starts_with(super::super::LAN_PREFIX)
            || (android && target.kind == CollectionKind::Liked))
}

#[cfg(test)]
mod lan_dl_tests {
    use super::*;
    use crate::pages::{LanView, PlaylistRoute};

    const HOST: &str = "11111111-1111-4111-8111-111111111111";
    const LIST: &str = "22222222-2222-4222-8222-222222222222";

    fn route(view: LanView) -> String {
        view.route_id(HOST)
    }

    #[test]
    fn followed_remote_lists_are_read_on_changes_at_most_once_a_minute_and_never_stall() {
        // N3 + Y8: when a catalog/library change, the LAN or the timer reads the followed
        // YouTube Music lists.
        let t0 = Instant::now();
        let mut g = FollowGate::default();
        assert!(
            !g.start(FollowSync::Lan, t0),
            "a LAN change reads only LAN lists"
        );
        assert!(
            g.start(FollowSync::All, t0),
            "the first library change reads them"
        );
        // Running: nothing starts a second read, not even the timer.
        assert!(!g.start(FollowSync::Periodic, t0 + Duration::from_secs(120)));
        g.done(t0);
        // Another change within the minute waits; after it, it reads.
        assert!(!g.start(FollowSync::All, t0 + Duration::from_secs(30)));
        assert!(g.start(FollowSync::All, t0 + Duration::from_secs(61)));
        let second = t0 + Duration::from_secs(61);
        // A read that never reports back stops blocking after FOLLOW_BUSY_MAX.
        assert!(!g.start(FollowSync::Periodic, second + Duration::from_secs(300)));
        let late = second + FOLLOW_BUSY_MAX + Duration::from_secs(1);
        assert!(g.start(FollowSync::Periodic, late));
        // The lost read finishing late does not clear the newer one.
        g.done(second);
        assert!(!g.start(FollowSync::Periodic, late + Duration::from_secs(1)));
        g.done(late);
        assert!(g.start(FollowSync::Periodic, late + Duration::from_secs(2)));
    }

    #[test]
    fn a_quality_is_saved_before_the_core_is_told_to_use_it() {
        // N13: at the moment the refresh is sent, the store already holds the new value.
        let st = flowy_store::Store::open_in_memory().unwrap();
        let key = flowy_store::DOWNLOADS_QUALITY_KEY;
        let mut seen = None;
        save_then_refresh(&st, key, "saver", || {
            seen = st.get::<String>(key);
        });
        assert_eq!(seen.as_deref(), Some("saver"));
    }

    #[test]
    fn a_followed_computer_list_hands_over_only_downloadable_songs_once() {
        // N3: what the background follow-up of a LAN list passes to the core.
        let t = |provider: &str, id: &str| Track {
            provider: provider.into(),
            id: id.into(),
            title: id.into(),
            artists: Vec::new(),
            album: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        };
        let yt = flowy_ytmusic::PROVIDER_ID;
        let picked = lan_follow_scope(&[
            t(yt, "dQw4w9WgXcQ"),
            t("local", "C:/müzik/a.mp3"),
            t(yt, "../../etc/pa"),
            t(yt, "dQw4w9WgXcQ"),
            t(yt, "9bZkp7q19f0"),
        ]);
        let ids: Vec<&str> = picked.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["dQw4w9WgXcQ", "9bZkp7q19f0"]);
    }

    #[test]
    fn mirrored_playlist_and_likes_get_a_download_target() {
        for v in [LanView::Playlist(LIST.into()), LanView::Likes] {
            let id = route(v);
            assert!(matches!(
                PlaylistRoute::parse(&id),
                Some(PlaylistRoute::Lan { .. })
            ));
            let t = dl_target_for(Page::Playlist, &id, "Liste").expect("indirme hedefi");
            assert_eq!(t.kind, CollectionKind::Playlist);
            assert_eq!(t.id, id);
        }
        // Bilgisayarın "tüm şarkılar"ı yalnız yerel dosya: düğme yok.
        assert!(dl_target_for(Page::Playlist, &route(LanView::All), "x").is_none());
        // Mevcut davranış değişmez.
        assert!(
            dl_target_for(Page::Playlist, "liked", "x")
                .is_some_and(|t| t.kind == CollectionKind::Liked)
        );
        assert!(dl_target_for(Page::Playlist, "local:3", "x").is_some());
        assert!(dl_target_for(Page::Artist, "UC1", "x").is_none());
    }

    fn track(provider: &str, id: &str) -> Track {
        Track {
            provider: provider.into(),
            id: id.into(),
            title: "T".into(),
            artists: Vec::new(),
            album: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn mirrored_list_button_counts_only_downloadable_tracks() {
        let target = dl_target_for(Page::Playlist, &route(LanView::Playlist(LIST.into())), "x");
        let mixed = vec![
            track("ytmusic", "dQw4w9WgXcQ"),
            track(flowy_store::LAN_PROVIDER, "h_t"),
        ];
        let scoped = dl_scope_tracks(target.as_ref(), &mixed);
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].provider, "ytmusic");
        // Yalnız bilgisayar dosyaları olan liste düğme göstermez (boş kapsam).
        let only_files = vec![track(flowy_store::LAN_PROVIDER, "h_t")];
        assert!(dl_scope_tracks(target.as_ref(), &only_files).is_empty());
        // Masaüstünde diğer hedefler aynen: kapsam daraltılmaz.
        let own = dl_target_for(Page::Playlist, "local:3", "x");
        assert_eq!(dl_scope_for(own.as_ref(), &mixed, false).len(), 2);
    }

    #[test]
    fn android_scope_filters_every_target_including_merged_liked() {
        let liked = dl_target_for(Page::Playlist, "liked", "x");
        let list = vec![
            track("ytmusic", "dQw4w9WgXcQ"),
            track("ytmusic", "dQw4w9WgXcQ"),  // tekrar
            track("ytmusic", "dQw4w9WgXcQ "), // boşluklu kimlik
            track("ytmusic", "../../x"),
            track("spotify", "dQw4w9WgXcQ"),
            track(flowy_store::LAN_PROVIDER, "h_t"),
            track("ytmusic", "9bZkp7q19f0"),
        ];
        let scoped = dl_scope_for(liked.as_ref(), &list, true);
        let ids: Vec<&str> = scoped.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["dQw4w9WgXcQ", "9bZkp7q19f0"]);
        // Yalnız bilgisayar dosyaları olan birleşik Beğenilenler: düğme çıkmaz (boş kapsam).
        let only_files = vec![track(flowy_store::LAN_PROVIDER, "h_t")];
        assert!(dl_scope_for(liked.as_ref(), &only_files, true).is_empty());
        // Yerel liste de Android'de aynı kuralı izler; masaüstünde değişmez.
        let own = dl_target_for(Page::Playlist, "local:3", "x");
        assert_eq!(dl_scope_for(own.as_ref(), &list, true).len(), 2);
        assert_eq!(dl_scope_for(own.as_ref(), &list, false).len(), list.len());
        // Bağlı bilgisayar listesi her platformda süzülür.
        let lan = dl_target_for(Page::Playlist, &route(LanView::Likes), "x");
        assert_eq!(dl_scope_for(lan.as_ref(), &list, false).len(), 2);
    }

    #[test]
    fn liked_card_scope_uses_the_same_downloadable_rule() {
        let list = vec![
            track("ytmusic", "dQw4w9WgXcQ"),
            track("ytmusic", "dQw4w9WgXcQ"),
            track("spotify", "abc"),
            track(flowy_store::LAN_PROVIDER, "h_t"),
        ];
        // Masaüstünde birleşik liste yok ve kapsam daraltılmaz; Android kuralı saf işlevde.
        assert_eq!(
            dl_scope_for_liked(&list).len(),
            if cfg!(target_os = "android") { 1 } else { 4 }
        );
    }

    #[test]
    fn single_download_is_blocked_for_invalid_mirror_entries_on_android_only() {
        let ok = track("ytmusic", "dQw4w9WgXcQ");
        let other = track("spotify", "abc");
        let bad = track("ytmusic", "dQw4w9WgXcQ ");
        let file = track(flowy_store::LAN_PROVIDER, "h_t");
        assert!(!track_download_blocked_for(&ok, true));
        assert!(track_download_blocked_for(&other, true));
        assert!(track_download_blocked_for(&bad, true));
        // Bilgisayarın dosyası kendi çevrimdışı yolunu izler; engellenmez.
        assert!(!track_download_blocked_for(&file, true));
        // Masaüstü değişmez.
        assert!(!track_download_blocked_for(&other, false));
        assert!(!track_download_blocked_for(&bad, false));
    }

    #[test]
    fn big_collection_download_asks_to_confirm_only_for_mirrored_lists_and_android_liked() {
        let big = PagesCtl::BIG_ADD + 1;
        let lan =
            dl_target_for(Page::Playlist, &route(LanView::Playlist(LIST.into())), "x").unwrap();
        let liked = dl_target_for(Page::Playlist, "liked", "x").unwrap();
        let own = dl_target_for(Page::Playlist, "local:3", "x").unwrap();
        assert!(big_download_for(&lan, big, false));
        assert!(!big_download_for(&lan, PagesCtl::BIG_ADD, false));
        assert!(big_download_for(&liked, big, true));
        assert!(!big_download_for(&liked, big, false)); // masaüstü aynen
        assert!(!big_download_for(&own, big, true));
        assert!(!big_download_for(&own, big, false));
    }

    #[test]
    fn oversized_download_is_refused_before_any_confirmation() {
        use DownloadPlan::*;
        let cap = flowy_store::Store::MAX_COLLECTION_TRACKS;
        assert_eq!(cap, 5_000, "toast metni 5000 der");
        let lan =
            dl_target_for(Page::Playlist, &route(LanView::Playlist(LIST.into())), "x").unwrap();
        let liked = dl_target_for(Page::Playlist, "liked", "x").unwrap();
        let own = dl_target_for(Page::Playlist, "local:3", "x").unwrap();
        // Tavanı aşan: onaylı hedeflerde de onay penceresi açılmadan reddedilir.
        assert_eq!(download_plan_for(&lan, cap + 1, false), TooLarge);
        assert_eq!(download_plan_for(&liked, cap + 1, true), TooLarge);
        assert_eq!(download_plan_for(&own, cap + 1, false), TooLarge);
        // Tavanın tam üstü değil: onaylı hedef onay ister, diğerleri doğrudan başlar.
        assert_eq!(download_plan_for(&lan, cap, false), Confirm);
        assert_eq!(download_plan_for(&liked, cap, true), Confirm);
        assert_eq!(download_plan_for(&liked, cap, false), Go);
        assert_eq!(download_plan_for(&own, cap, true), Go);
        assert_eq!(download_plan_for(&lan, 10, false), Go);
    }
}
