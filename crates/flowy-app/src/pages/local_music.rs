//! Ayarlar → Kitaplık → Yerel dosyalar: müzik klasörleri, tarama ve klasör izleme.
//!
//! Hiçbir şey kullanıcı klasör eklemeden taranmaz. Tarama, kapak çözme ve dosya okuma ayrı
//! iş parçacıklarında yapılır; arayüze yalnız kısa aralıklarla birleştirilmiş ilerleme gider.
//! Aynı anda tek tarama çalışır, kalanlar sırada bekler. Çalan şarkıların yerel dosya yolu
//! hiçbir yere (arayüz metni, MCP, Listen Together) gönderilmez; burada yalnız klasör yolları
//! (kullanıcının kendi ekranı için) gösterilir.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use flowy_local::{
    DEBOUNCE, LocalLibrary, RootWatcher, ScanPhase, ScanProgress, ScanReport, watch_root,
};
use flowy_store::{LocalRoot, Store};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::i18n::{t, tf, tn};
use crate::{AppWindow, LocalFilesState, LocalRootRow, StoreJob};

/// Arayüze ilerleme en sık bu aralıkla gider.
const PROGRESS_EVERY: Duration = Duration::from_millis(150);
/// Açılışta var olan klasörlerin artımlı taraması için bekleme.
const STARTUP_DELAY: Duration = Duration::from_secs(8);
/// Durum satırının ekranda kalma süresi.
const NOTICE_FOR: Duration = Duration::from_secs(8);

/// Bir klasörün arayüzde gösterilen durumu (depodan okunur).
#[derive(Debug, Clone)]
struct RootInfo {
    id: String,
    name: String,
    path: String,
    available: u64,
    missing: u64,
    last_scan: Option<i64>,
    reachable: bool,
}

struct Run {
    cancel: Arc<AtomicBool>,
    progress: ScanProgress,
}

struct LocalCtl {
    ui: Weak<AppWindow>,
    store_tx: Sender<StoreJob>,
    cover_dir: PathBuf,
    /// İzleyicinin yok sayacağı yollar: uygulama veri klasörü (veritabanı, WAL, kapak önbelleği).
    ignore: Vec<PathBuf>,
    lib: Option<Arc<LocalLibrary>>,
    roots: Vec<RootInfo>,
    run: Option<(String, Run)>,
    queue: VecDeque<String>,
    errors: HashMap<String, String>,
    confirm: Option<String>,
    remove_after: HashSet<String>,
    rescan_after: HashSet<String>,
    watchers: HashMap<String, RootWatcher>,
    watch_starting: HashSet<String>,
    watch: bool,
    startup_done: bool,
    notice_timer: Timer,
}

thread_local! {
    static CTL: RefCell<Option<LocalCtl>> = const { RefCell::new(None) };
}

fn with_ctl(f: impl FnOnce(&mut LocalCtl)) {
    CTL.with(|c| match c.try_borrow_mut() {
        Ok(mut c) => {
            if let Some(c) = c.as_mut() {
                f(c)
            }
        }
        Err(_) => crate::warn("yerel dosya durumu meşgul, güncelleme atlandı"),
    });
}

fn post_ctl(f: impl FnOnce(&mut LocalCtl) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_ctl(f));
}

/// Kapak önbelleği klasörü (veri klasörünün altında).
pub fn cover_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("local-covers")
}

/// Arayüzü bağlar. `data_dir`: uygulama veri klasörü (veritabanı ve önbelleklerin üstü).
pub fn install(ui: &AppWindow, store_tx: &Sender<StoreJob>, data_dir: &Path) {
    let cover_dir = cover_dir(data_dir);
    crate::images::set_local_cover_dir(cover_dir.clone());
    CTL.with(|c| {
        *c.borrow_mut() = Some(LocalCtl {
            ui: ui.as_weak(),
            store_tx: store_tx.clone(),
            cover_dir,
            ignore: vec![data_dir.to_path_buf()],
            lib: None,
            roots: Vec::new(),
            run: None,
            queue: VecDeque::new(),
            errors: HashMap::new(),
            confirm: None,
            remove_after: HashSet::new(),
            rescan_after: HashSet::new(),
            watchers: HashMap::new(),
            watch_starting: HashSet::new(),
            watch: true,
            startup_done: false,
            notice_timer: Timer::default(),
        })
    });
    let s = ui.global::<LocalFilesState>();
    s.on_add_folder(|| with_ctl(|c| c.add_folder()));
    s.on_rescan(|i| with_ctl(|c| c.rescan(i)));
    s.on_rescan_all(|| with_ctl(|c| c.rescan_all()));
    s.on_cancel_scan(|i| with_ctl(|c| c.cancel_scan(i)));
    s.on_ask_remove(|i| with_ctl(|c| c.ask_remove(i)));
    s.on_confirm_remove(|i| with_ctl(|c| c.confirm_remove(i)));
    s.on_cancel_remove(|_| with_ctl(|c| c.cancel_remove()));
    s.on_set_watch(|on| with_ctl(|c| c.set_watch(on)));
    reload_prefs();
    let _ = store_tx.send(Box::new(|st: &Store| {
        let st = st.clone();
        post_ctl(move |c| c.store_ready(st));
    }));
}

/// "Klasörleri izle" ayarını depodan yeniden okur (açılış ve tercihleri sıfırlama sonrası).
pub fn reload_prefs() {
    with_ctl(|c| {
        let _ = c.store_tx.send(Box::new(|st: &Store| {
            let on = st.get::<bool>(crate::keys::LOCAL_WATCH).unwrap_or(true);
            post_ctl(move |c| c.apply_watch(on));
        }));
    });
}

/// Çalma sırasında dosya bulunamayınca ya da taramadan sonra: kayıp dosya kimlikleri.
pub fn missing_ids(st: &Store) -> HashSet<String> {
    st.local_unavailable_ids()
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

// ---- Saf yardımcılar (testli) ----------------------------------------------------------

/// Tarama ilerlemesi: (0..1 oran, negatif: belirsiz) ve Türkçe metin.
pub fn progress_view(p: &ScanProgress) -> (f32, String) {
    match p.phase {
        ScanPhase::Walking => (
            -1.0,
            tn("Klasör geziliyor… {n} dosya bulundu", p.files_seen as usize),
        ),
        ScanPhase::Reading => {
            let ratio = if p.to_parse == 0 {
                1.0
            } else {
                (p.parsed as f32 / p.to_parse as f32).clamp(0.0, 1.0)
            };
            let mut text = tf(
                "Okunuyor: {done} / {total}",
                &[("done", &p.parsed), ("total", &p.to_parse)],
            );
            if p.errors > 0 {
                text.push_str(" · ");
                text.push_str(&tn("{n} hata", p.errors as usize));
            }
            (ratio, text)
        }
        ScanPhase::Finishing => (1.0, t("Kaydediliyor…").to_string()),
    }
}

/// Tarama bitince gösterilen kısa özet.
pub fn report_line(name: &str, r: &ScanReport) -> String {
    if r.cancelled {
        return tf("{name}: tarama durduruldu", &[("name", &name)]);
    }
    if r.incomplete_walk {
        return tf(
            "{name}: bazı klasörler okunamadı; kayıp dosya kontrolü atlandı",
            &[("name", &name)],
        );
    }
    let mut parts = vec![tn("{n} yeni", r.added as usize)];
    if r.updated > 0 {
        parts.push(tn("{n} güncellendi", r.updated as usize));
    }
    if r.missing > 0 {
        parts.push(tn("{n} dosya bulunamadı", r.missing as usize));
    }
    if r.errors > 0 {
        parts.push(tn("{n} hata", r.errors as usize));
    }
    format!("{name}: {}", parts.join(" · "))
}

/// "128 şarkı" ya da "128 şarkı, 3 dosya bulunamadı".
pub fn count_text(available: u64, missing: u64) -> String {
    let base = tn("{n} şarkı", available as usize);
    if missing == 0 {
        base
    } else {
        format!("{base}, {}", tn("{n} dosya bulunamadı", missing as usize))
    }
}

fn scanned_text(last: Option<i64>) -> String {
    match last {
        Some(secs) => tf(
            "Son tarama: {when}",
            &[(
                "when",
                &flowy_store::format_local(
                    secs.saturating_mul(1000),
                    flowy_store::local_utc_offset_min(),
                ),
            )],
        ),
        None => t("Henüz taranmadı").to_string(),
    }
}

fn read_info(store: &Store, root: LocalRoot) -> RootInfo {
    let (available, missing) = store.local_root_counts(&root.id).unwrap_or((0, 0));
    RootInfo {
        reachable: flowy_local::saf::root_reachable(&root.path),
        id: root.id,
        name: root.display_name,
        path: root.path,
        available,
        missing,
        last_scan: root.last_complete_scan_at,
    }
}

impl LocalCtl {
    fn ui(&self) -> Option<AppWindow> {
        self.ui.upgrade()
    }

    fn store_ready(&mut self, store: Store) {
        let lib = Arc::new(LocalLibrary::new(store, self.cover_dir.clone()));
        self.lib = Some(lib);
        self.refresh_roots();
    }

    // ---- Görünüm ----------------------------------------------------------------------

    fn publish(&self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<LocalFilesState>();
        let total: u64 = self.roots.iter().map(|r| r.available).sum();
        s.set_track_count(total.min(i32::MAX as u64) as i32);
        let rows: Vec<LocalRootRow> = self.roots.iter().map(|r| self.row(r)).collect();
        s.set_roots(ModelRc::new(VecModel::from(rows)));
    }

    fn row(&self, r: &RootInfo) -> LocalRootRow {
        let running = self.run.as_ref().filter(|(id, _)| *id == r.id);
        let queued = self.queue.contains(&r.id);
        let (state, state_text, progress, progress_text) = if let Some((_, run)) = running {
            let (ratio, text) = progress_view(&run.progress);
            (
                1,
                t("Taranıyor").to_string(),
                ratio,
                if self.remove_after.contains(&r.id) {
                    t("Durduruluyor…").to_string()
                } else {
                    text
                },
            )
        } else if queued {
            (
                1,
                t("Sırada").to_string(),
                -1.0,
                t("Sırada bekliyor…").to_string(),
            )
        } else if !r.reachable {
            (
                2,
                t("Klasöre ulaşılamıyor (sürücü bağlı değil ya da klasör taşınmış olabilir)")
                    .to_string(),
                0.0,
                String::new(),
            )
        } else if let Some(e) = self.errors.get(&r.id) {
            (3, e.clone(), 0.0, String::new())
        } else {
            (0, String::new(), 0.0, String::new())
        };
        LocalRootRow {
            id: r.id.as_str().into(),
            name: crate::pages::ui_text(&r.name),
            path: crate::pages::ui_text(&r.path),
            count: count_text(r.available, r.missing).into(),
            scanned: scanned_text(r.last_scan).into(),
            state,
            state_text: crate::pages::ui_text(&state_text),
            progress,
            progress_text: progress_text.into(),
            confirm: self.confirm.as_deref() == Some(r.id.as_str()),
        }
    }

    fn notice(&mut self, text: String, error: bool) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<LocalFilesState>();
        s.set_notice(crate::pages::ui_text(&text));
        s.set_notice_error(error);
        let weak = self.ui.clone();
        self.notice_timer
            .start(TimerMode::SingleShot, NOTICE_FOR, move || {
                if let Some(ui) = weak.upgrade() {
                    ui.global::<LocalFilesState>()
                        .set_notice(SharedString::new());
                }
            });
    }

    fn root_at(&self, index: i32) -> Option<RootInfo> {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.roots.get(i))
            .cloned()
    }

    // ---- Klasör listesi ---------------------------------------------------------------

    /// Klasör listesini ve sayıları depo iş parçacığında okur, sonra arayüze yansıtır.
    fn refresh_roots(&mut self) {
        let Some(lib) = self.lib.clone() else { return };
        let _ = self.store_tx.send(Box::new(move |st: &Store| {
            let roots: Vec<RootInfo> = lib
                .roots()
                .unwrap_or_default()
                .into_iter()
                .map(|r| read_info(st, r))
                .collect();
            post_ctl(move |c| c.roots_loaded(roots));
        }));
    }

    fn roots_loaded(&mut self, roots: Vec<RootInfo>) {
        let ids: HashSet<&str> = roots.iter().map(|r| r.id.as_str()).collect();
        self.errors.retain(|id, _| ids.contains(id.as_str()));
        self.queue.retain(|id| ids.contains(id.as_str()));
        self.watchers.retain(|id, _| ids.contains(id.as_str()));
        if self.confirm.as_deref().is_some_and(|id| !ids.contains(id)) {
            self.confirm = None;
        }
        self.roots = roots;
        self.publish();
        self.sync_watchers();
        if !self.startup_done {
            self.startup_done = true;
            if !self.roots.is_empty() {
                // Kapalıyken eklenen/silinen dosyalar için artımlı tarama; arayüz açılışını
                // yavaşlatmasın diye gecikmeli.
                Timer::single_shot(STARTUP_DELAY, || {
                    with_ctl(|c| {
                        let ids: Vec<String> = c
                            .roots
                            .iter()
                            .filter(|r| r.reachable)
                            .map(|r| r.id.clone())
                            .collect();
                        for id in ids {
                            c.enqueue(id);
                        }
                    })
                });
            }
        }
    }

    // ---- Ekleme -----------------------------------------------------------------------

    fn add_folder(&mut self) {
        let Some(ui) = self.ui() else { return };
        let s = ui.global::<LocalFilesState>();
        if s.get_picking() {
            return;
        }
        if self.lib.is_none() {
            self.notice(
                t("Yerel kitaplık hazırlanıyor, birazdan tekrar dene").into(),
                true,
            );
            return;
        }
        s.set_picking(true);
        let opened =
            crate::window::pick_folder(ui.window(), t("Müzik klasörünü seç"), |path| {
                post_ctl(move |c| c.folder_picked(path))
            });
        if !opened {
            s.set_picking(false);
            self.notice(t("Klasör seçici açılamadı").into(), true);
        }
    }

    fn folder_picked(&mut self, path: Option<PathBuf>) {
        if let Some(ui) = self.ui() {
            ui.global::<LocalFilesState>().set_picking(false);
        }
        let (Some(path), Some(lib)) = (path, self.lib.clone()) else {
            return;
        };
        // Klasör kimliği ve yol denetimi dosya sistemine dokunur: arayüz iş parçacığında değil.
        std::thread::spawn(move || {
            let res = lib.add_root(&path, None).map_err(|e| format!("{e:#}"));
            post_ctl(move |c| c.folder_added(res));
        });
    }

    fn folder_added(&mut self, res: Result<LocalRoot, String>) {
        match res {
            Ok(root) => {
                let name = root.display_name.clone();
                self.notice(tf("“{name}” eklendi, taranıyor", &[("name", &name)]), false);
                self.refresh_roots();
                self.enqueue(root.id);
            }
            Err(why) => self.notice(tf("Klasör eklenemedi: {why}", &[("why", &why)]), true),
        }
    }

    // ---- Tarama -----------------------------------------------------------------------

    fn rescan(&mut self, index: i32) {
        if let Some(r) = self.root_at(index) {
            self.enqueue(r.id);
        }
    }

    fn rescan_all(&mut self) {
        let ids: Vec<String> = self.roots.iter().map(|r| r.id.clone()).collect();
        for id in ids {
            self.enqueue(id);
        }
    }

    /// Taramayı sıraya koyar (zaten çalışıyor ya da sıradaysa yinelenmez).
    fn enqueue(&mut self, id: String) {
        if self.run.as_ref().is_some_and(|(r, _)| *r == id) {
            self.rescan_after.insert(id);
            return;
        }
        if !self.queue.contains(&id) {
            self.queue.push_back(id);
        }
        self.errors.clear();
        self.pump();
    }

    fn pump(&mut self) {
        if self.run.is_some() {
            self.publish();
            return;
        }
        let Some(lib) = self.lib.clone() else { return };
        let Some(id) = self.queue.pop_front() else {
            self.publish();
            return;
        };
        let opts = lib.scan_options();
        let slot: Arc<Mutex<Option<ScanProgress>>> = Arc::new(Mutex::new(None));
        let pending = Arc::new(AtomicBool::new(false));
        self.run = Some((
            id.clone(),
            Run {
                cancel: opts.cancel.clone(),
                progress: ScanProgress::default(),
            },
        ));
        self.publish();
        std::thread::Builder::new()
            .name("flowy-local-scan".into())
            .spawn({
                let id = id.clone();
                move || {
                    let mut last = Instant::now() - PROGRESS_EVERY;
                    let mut phase = None;
                    let res = lib.scan(&id, &opts, &mut |p: &ScanProgress| {
                        let changed = phase != Some(p.phase);
                        if !changed && last.elapsed() < PROGRESS_EVERY {
                            return;
                        }
                        phase = Some(p.phase);
                        last = Instant::now();
                        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(*p);
                        // Okunmamış bir güncelleme varken ikincisi kuyruğa girmez.
                        if !pending.swap(true, Ordering::AcqRel) {
                            let (slot, pending, id) = (slot.clone(), pending.clone(), id.clone());
                            post_ctl(move |c| c.progress_tick(&id, &slot, &pending));
                        }
                    });
                    let res = res.map_err(|e| format!("{e:#}"));
                    post_ctl(move |c| c.scan_done(id, res));
                }
            })
            .map_err(|e| crate::warn(format!("tarama iş parçacığı açılamadı: {e}")))
            .ok();
    }

    fn progress_tick(
        &mut self,
        id: &str,
        slot: &Mutex<Option<ScanProgress>>,
        pending: &AtomicBool,
    ) {
        pending.store(false, Ordering::Release);
        let p = *slot.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(p), Some((rid, run))) = (p, self.run.as_mut())
            && rid == id
        {
            run.progress = p;
            self.publish();
        }
    }

    fn scan_done(&mut self, id: String, res: Result<ScanReport, String>) {
        if self.run.as_ref().is_some_and(|(r, _)| *r == id) {
            self.run = None;
        }
        let name = self
            .roots
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.name.clone())
            .unwrap_or_default();
        match &res {
            Ok(report) if !self.remove_after.contains(&id) => {
                self.notice(report_line(&name, report), false);
            }
            Ok(_) => {}
            Err(why) => {
                self.errors.insert(
                    id.clone(),
                    tf("Tarama tamamlanamadı: {why}", &[("why", why)]),
                );
            }
        }
        if self.remove_after.remove(&id) {
            self.remove_root(id.clone());
        } else if self.rescan_after.remove(&id) && res.is_ok() {
            self.queue.push_back(id.clone());
        }
        self.refresh_roots();
        crate::pages::controller::post_pages(|p| p.local_library_changed());
        self.pump();
    }

    fn cancel_scan(&mut self, index: i32) {
        let Some(r) = self.root_at(index) else { return };
        if let Some((rid, run)) = &self.run
            && *rid == r.id
        {
            run.cancel.store(true, Ordering::Release);
            self.rescan_after.remove(&r.id);
        }
        self.queue.retain(|id| *id != r.id);
        self.publish();
    }

    // ---- Kaldırma ---------------------------------------------------------------------

    fn ask_remove(&mut self, index: i32) {
        self.confirm = self.root_at(index).map(|r| r.id);
        self.publish();
    }

    fn cancel_remove(&mut self) {
        self.confirm = None;
        self.publish();
    }

    fn confirm_remove(&mut self, index: i32) {
        let Some(r) = self.root_at(index) else { return };
        self.confirm = None;
        self.queue.retain(|id| *id != r.id);
        self.rescan_after.remove(&r.id);
        if let Some((rid, run)) = &self.run
            && *rid == r.id
        {
            // Çalışan tarama durunca kaldırılır.
            run.cancel.store(true, Ordering::Release);
            self.remove_after.insert(r.id);
            self.publish();
            return;
        }
        self.remove_root(r.id);
    }

    fn remove_root(&mut self, id: String) {
        let Some(lib) = self.lib.clone() else { return };
        self.watchers.remove(&id);
        let name = self
            .roots
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.name.clone())
            .unwrap_or_default();
        let _ = self.store_tx.send(Box::new(move |_: &Store| {
            let res = lib.remove_root(&id).map_err(|e| format!("{e:#}"));
            post_ctl(move |c| {
                match res {
                    Ok(_) => c.notice(
                        tf(
                            "“{name}” kitaplıktan kaldırıldı; dosyalar ve çalma listeleri korundu",
                            &[("name", &name)],
                        ),
                        false,
                    ),
                    Err(why) => c.notice(tf("Klasör kaldırılamadı: {why}", &[("why", &why)]), true),
                }
                c.refresh_roots();
                // Yayınlanan klasörse paylaşılan katalog ve akışlar hemen güncellenir.
                crate::pages::devices::library_scope_changed();
                crate::pages::controller::post_pages(|p| p.local_library_changed());
            });
        }));
    }

    // ---- Klasör izleme ----------------------------------------------------------------

    fn set_watch(&mut self, on: bool) {
        self.apply_watch(on);
        let _ = self.store_tx.send(Box::new(move |st: &Store| {
            if let Err(e) = st.set(crate::keys::LOCAL_WATCH, &on) {
                crate::warn(format!("klasör izleme ayarı kaydedilemedi: {e:#}"));
            }
        }));
    }

    fn apply_watch(&mut self, on: bool) {
        self.watch = on;
        if let Some(ui) = self.ui() {
            ui.global::<LocalFilesState>().set_watch(on);
        }
        if !on {
            self.watchers.clear();
        }
        self.sync_watchers();
    }

    /// Her erişilebilir klasör için bir izleyici kurar (izleme kapalıysa hiçbiri).
    fn sync_watchers(&mut self) {
        if !self.watch {
            return;
        }
        for r in &self.roots {
            // SAF kökleri (content://) izlenemez; tarama elle yapılır.
            if !r.reachable
                || flowy_local::saf::is_saf(&r.path)
                || self.watchers.contains_key(&r.id)
                || !self.watch_starting.insert(r.id.clone())
            {
                continue;
            }
            let (id, path, ignore) = (r.id.clone(), PathBuf::from(&r.path), self.ignore.clone());
            // Kurulum dosya sistemine dokunur: arayüz iş parçacığında yapılmaz.
            std::thread::spawn(move || {
                let fire = id.clone();
                let watcher = watch_root(&path, DEBOUNCE, &ignore, move || {
                    let id = fire.clone();
                    post_ctl(move |c| c.watch_fired(id));
                });
                post_ctl(move |c| c.watcher_ready(id, watcher.ok()));
            });
        }
    }

    fn watcher_ready(&mut self, id: String, watcher: Option<RootWatcher>) {
        self.watch_starting.remove(&id);
        let still = self.watch && self.roots.iter().any(|r| r.id == id);
        if let (true, Some(w)) = (still, watcher) {
            self.watchers.insert(id, w);
        }
    }

    fn watch_fired(&mut self, id: String) {
        if self.watch && self.roots.iter().any(|r| r.id == id) {
            self.enqueue(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_phases_have_distinct_views() {
        let walking = ScanProgress {
            phase: ScanPhase::Walking,
            files_seen: 12,
            ..Default::default()
        };
        let (ratio, text) = progress_view(&walking);
        assert!(ratio < 0.0, "yürüme sırasında oran belirsiz");
        assert!(text.contains("12"));
        let reading = ScanProgress {
            phase: ScanPhase::Reading,
            files_seen: 40,
            parsed: 10,
            to_parse: 40,
            errors: 2,
        };
        let (ratio, text) = progress_view(&reading);
        assert!((ratio - 0.25).abs() < 1e-6);
        assert!(text.contains("10") && text.contains("40") && text.contains('2'));
        let done = ScanProgress {
            phase: ScanPhase::Finishing,
            ..reading
        };
        assert_eq!(progress_view(&done).0, 1.0);
        // Okunacak dosya yokken çubuk dolu görünür, sıfıra bölünmez.
        let none = ScanProgress {
            phase: ScanPhase::Reading,
            ..Default::default()
        };
        assert_eq!(progress_view(&none).0, 1.0);
    }

    #[test]
    fn counts_and_report_lines() {
        assert_eq!(count_text(128, 0), "128 şarkı");
        assert_eq!(count_text(128, 3), "128 şarkı, 3 dosya bulunamadı");
        let r = ScanReport {
            added: 5,
            updated: 1,
            ..Default::default()
        };
        assert_eq!(report_line("Müzik", &r), "Müzik: 5 yeni · 1 güncellendi");
        let r = ScanReport {
            cancelled: true,
            ..Default::default()
        };
        assert_eq!(report_line("Müzik", &r), "Müzik: tarama durduruldu");
    }
}
