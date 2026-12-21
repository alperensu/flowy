//! Explicit downloads for offline play: a persistent queue (in the store), two worker threads,
//! retries with backoff, pause / resume / cancel. A finished download is a complete, pinned
//! cache entry plus the track metadata and pinned cover images.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crossbeam_channel::Sender;
use flowy_audio::cache::{CacheKey, FileCheck, FillError, fetch_to_cache, format_of};
use flowy_audio::{RangeError, UrlRewriter, shared_client};
use flowy_plugin_api::{
    AudioCodec, AudioProvider, AudioStream, ErrorKind, Track, best_thumbnail, with_timeout,
};
use flowy_store::{CollectionKind, DownloadRow, DownloadState, ImageCache, Store};

use crate::media::{DownloadQuality, MediaCache, REPAIR_SUFFIX};
use crate::queue::track_key;
use crate::state::{CoreEvent, DownloadUpdate};

/// Downloads running at the same time.
pub const DOWNLOAD_CONCURRENCY: usize = 2;
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(20);
/// Delay before each retry of a failed attempt.
const BACKOFF: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(6),
    Duration::from_secs(15),
];
/// Cover sizes the UI asks for (row art, now-playing cover, large art) and the background.
const PIN_SIZES: [u32; 3] = [72, 128, 800];
const BACKGROUND_SOURCE_PX: u32 = 400;
const IDLE_WAKE: Duration = Duration::from_secs(30);
const BUSY_WAIT: Duration = Duration::from_secs(5);
/// How long a repaired copy waits for the old file to be released (× `BUSY_WAIT`).
const REPAIR_SWAP_TRIES: u32 = 24;

/// A track id that is not empty, not oversized and free of control and blank characters.
pub(crate) fn sane_track_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub const MSG_DISK_FULL: &str = "Disk dolu";
const MSG_UNAVAILABLE: &str = "Bu şarkı indirilemiyor";
const MSG_NETWORK: &str = "İndirilemedi, bağlantını kontrol et";
const MSG_DISK: &str = "İndirme diske yazılamadı";

const STOP_NONE: u8 = 0;
const STOP_PAUSE: u8 = 1;
const STOP_CANCEL: u8 = 2;
const STOP_SHUTDOWN: u8 = 3;
/// Held (game mode): the job goes back to the queue and starts again on release.
const STOP_HOLD: u8 = 4;

struct Job {
    stop: AtomicBool,
    reason: AtomicU8,
}

impl Job {
    fn stop(&self, reason: u8) {
        self.reason.store(reason, Ordering::SeqCst);
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Stops the job unless it is already stopping for another reason (a user pause or a
    /// cancel must not turn into a hold).
    fn stop_if_running(&self, reason: u8) {
        if self
            .reason
            .compare_exchange(STOP_NONE, reason, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.stop.store(true, Ordering::SeqCst);
        }
    }
}

/// The `(url, size)` pairs the UI requests from the image cache for a track (`None` size =
/// blurred background). Pinned covers must use exactly these keys to be found offline.
pub type CoverUrls = Arc<dyn Fn(&Track) -> Vec<(String, Option<u32>)> + Send + Sync>;

/// Default cover keys: the best thumbnail for each size the UI uses.
fn default_cover_urls(t: &Track) -> Vec<(String, Option<u32>)> {
    let mut v: Vec<(String, Option<u32>)> = PIN_SIZES
        .iter()
        .filter_map(|&px| best_thumbnail(&t.thumbnails, px).map(|th| (th.url.clone(), Some(px))))
        .collect();
    if let Some(th) = best_thumbnail(&t.thumbnails, BACKGROUND_SOURCE_PX) {
        v.push((th.url.clone(), None));
    }
    v
}

struct Inner {
    cover_urls: Mutex<Option<CoverUrls>>,
    store: Store,
    media: Arc<MediaCache>,
    provider: Arc<dyn AudioProvider>,
    rewriter: Arc<dyn UrlRewriter>,
    images: Option<ImageCache>,
    events: Sender<CoreEvent>,
    running: Mutex<HashMap<String, Arc<Job>>>,
    wake: Condvar,
    wake_flag: Mutex<bool>,
    shutdown: AtomicBool,
    /// While set no download or repair starts; in-memory only (never persisted).
    held: AtomicBool,
    /// Repairs in flight (they are not rows in `running`): a hold stops them too.
    repair_jobs: Mutex<Vec<Arc<Job>>>,
    auto_lock: Mutex<()>,
    auto_running: Mutex<Option<String>>,
    backoff: Vec<Duration>,
    /// Finished downloads whose file looks broken: a fresh copy replaces it once complete.
    repairs: Mutex<VecDeque<Track>>,
}

/// Handle to the download workers; cheap to clone.
#[derive(Clone)]
pub struct DownloadManager {
    inner: Arc<Inner>,
}

/// What a single attempt ended with.
enum Attempt {
    Done,
    Stopped,
    Retry(&'static str),
    Fail(&'static str),
    /// The file is busy (a corrupt copy is still open): wait without using up a retry.
    Busy,
}

impl DownloadManager {
    /// Starts the workers. Downloads interrupted by a quit are queued again.
    pub fn start(
        store: Store,
        media: Arc<MediaCache>,
        provider: Arc<dyn AudioProvider>,
        rewriter: Arc<dyn UrlRewriter>,
        images_dir: Option<PathBuf>,
        events: Sender<CoreEvent>,
    ) -> DownloadManager {
        Self::start_with_backoff(
            store,
            media,
            provider,
            rewriter,
            images_dir,
            events,
            BACKOFF.to_vec(),
        )
    }

    #[doc(hidden)]
    pub fn start_with_backoff(
        store: Store,
        media: Arc<MediaCache>,
        provider: Arc<dyn AudioProvider>,
        rewriter: Arc<dyn UrlRewriter>,
        images_dir: Option<PathBuf>,
        events: Sender<CoreEvent>,
        backoff: Vec<Duration>,
    ) -> DownloadManager {
        let _ = store.downloads_requeue_running();
        let inner = Arc::new(Inner {
            cover_urls: Mutex::new(None),
            store,
            media,
            provider,
            rewriter,
            images: images_dir.map(|d| ImageCache::new(d, 8 * 1024 * 1024)),
            events,
            running: Mutex::new(HashMap::new()),
            wake: Condvar::new(),
            wake_flag: Mutex::new(false),
            shutdown: AtomicBool::new(false),
            held: AtomicBool::new(false),
            repair_jobs: Mutex::new(Vec::new()),
            auto_lock: Mutex::new(()),
            auto_running: Mutex::new(None),
            backoff,
            repairs: Mutex::new(VecDeque::new()),
        });
        // A finished download whose file turned out lost or corrupt is downloaded again.
        let weak = Arc::downgrade(&inner);
        inner.media.set_requeue_hook(Box::new(move |provider, id| {
            if let Some(inner) = weak.upgrade() {
                if let Some(r) = inner.store.download_get(provider, id) {
                    inner.emit(&r);
                }
                *inner.wake_flag.lock().unwrap_or_else(|e| e.into_inner()) = true;
                inner.wake.notify_all();
            }
        }));
        let weak = Arc::downgrade(&inner);
        inner.media.set_repair_hook(Box::new(move |provider, id| {
            if let Some(inner) = weak.upgrade()
                && let Some(r) = inner.store.download_get(provider, id)
            {
                let mut q = inner.repairs.lock().unwrap_or_else(|e| e.into_inner());
                if !q.iter().any(|t| track_key(t) == track_key(&r.track)) {
                    q.push_back(r.track);
                }
                drop(q);
                *inner.wake_flag.lock().unwrap_or_else(|e| e.into_inner()) = true;
                inner.wake.notify_all();
            }
        }));
        for i in 0..DOWNLOAD_CONCURRENCY {
            let inner = inner.clone();
            let _ = std::thread::Builder::new()
                .name(format!("flowy-download-{i}"))
                .spawn(move || worker(inner));
        }
        DownloadManager { inner }
    }

    /// Sets how cover image keys are derived (the app passes its own URL helpers).
    pub fn set_cover_urls(&self, f: CoverUrls) {
        *self
            .inner
            .cover_urls
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    fn notify(&self) {
        *self
            .inner
            .wake_flag
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = true;
        self.inner.wake.notify_all();
    }

    fn emit_row(&self, provider: &str, id: &str) {
        if let Some(r) = self.inner.store.download_get(provider, id) {
            self.inner.emit(&r);
        }
    }

    pub fn download_track(&self, t: &Track) {
        if crate::local::is_local(t) {
            self.inner
                .toast("Yerel şarkılar zaten bu cihazda, indirilmez");
            return;
        }
        if !self.downloadable(t) {
            self.inner.toast(MSG_UNAVAILABLE);
            return;
        }
        let _guard = self
            .inner
            .auto_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match self.inner.store.download_enqueue(t) {
            Ok(_) => {
                self.emit_row(&t.provider, &t.id);
                self.notify();
            }
            Err(_) => self.inner.toast("İndirme kuyruğa eklenemedi"),
        }
    }

    /// A track this manager may queue: online, of the provider it downloads from and with a
    /// sane id (the provider itself checks the id's exact shape before any request).
    fn downloadable(&self, t: &Track) -> bool {
        !crate::local::is_local(t) && t.provider == self.inner.provider.id() && sane_track_id(&t.id)
    }

    pub fn download_collection(
        &self,
        kind: CollectionKind,
        id: &str,
        title: &str,
        tracks: &[Track],
    ) {
        // Local files are already on this device and a track the provider cannot resolve (a
        // foreign provider, a malformed id) is never queued: only valid online tracks are
        // downloaded, once each.
        let mut seen = std::collections::HashSet::new();
        let online: Vec<Track> = tracks
            .iter()
            .filter(|t| self.downloadable(t) && seen.insert(track_key(t)))
            .cloned()
            .collect();
        let tracks = &online[..];
        if tracks.is_empty() {
            return; // an all-local list leaves no empty collection behind
        }
        if tracks.len() > Store::MAX_COLLECTION_TRACKS {
            self.inner
                .toast("Koleksiyon çok büyük; en çok 5000 şarkı indirilebilir");
            return;
        }
        let _guard = self
            .inner
            .auto_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self
            .inner
            .store
            .download_collection_add(kind, id, title, tracks)
            .is_err()
        {
            self.inner.toast("İndirme kuyruğa eklenemedi");
            return;
        }
        for t in tracks {
            self.emit_row(&t.provider, &t.id);
        }
        let _ = self
            .inner
            .events
            .send(CoreEvent::DownloadCollectionsChanged);
        self.notify();
    }

    /// Removes a download (running or finished): stops it, unpins and deletes its file.
    pub fn remove(&self, t: &Track) {
        let _guard = self
            .inner
            .auto_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = track_key(t);
        if let Some(job) = self.job(&key) {
            job.stop(STOP_CANCEL);
        }
        let row = if self
            .inner
            .store
            .download_get(&t.provider, &t.id)
            .is_some_and(|r| r.automatic)
        {
            self.inner.store.auto_download_remove(t).ok().flatten()
        } else {
            self.inner
                .store
                .download_remove(&t.provider, &t.id)
                .ok()
                .flatten()
        };
        if let Some(row) = row {
            self.inner.forget_files(&row);
        }
        let _ = self.inner.events.send(CoreEvent::DownloadRemoved { key });
    }

    /// Removes a downloaded collection; its tracks that belong to no other downloaded
    /// collection are removed too.
    pub fn remove_collection(&self, kind: CollectionKind, id: &str) {
        let Ok(orphans) = self.inner.store.download_collection_remove(kind, id) else {
            return;
        };
        for (p, tid) in orphans {
            if let Some(r) = self.inner.store.download_get(&p, &tid) {
                self.remove(&r.track);
            }
        }
        // Tracks shared with another collection stay, so no per-track event may follow.
        let _ = self
            .inner
            .events
            .send(CoreEvent::DownloadCollectionsChanged);
    }

    /// Pauses one download, or all of them (`None`).
    pub fn pause(&self, t: Option<&Track>) {
        let st = &self.inner.store;
        match t {
            Some(t) => {
                if let Some(job) = self.job(&track_key(t)) {
                    job.stop(STOP_PAUSE);
                } else if st
                    .download_get(&t.provider, &t.id)
                    .is_some_and(|r| r.state == DownloadState::Queued)
                {
                    let _ = st.download_set_state(&t.provider, &t.id, DownloadState::Paused, None);
                    self.emit_row(&t.provider, &t.id);
                }
            }
            None => {
                for t in st
                    .download_move_all(DownloadState::Queued, DownloadState::Paused)
                    .unwrap_or_default()
                {
                    self.emit_row(&t.provider, &t.id);
                }
                for job in self.jobs() {
                    job.stop(STOP_PAUSE);
                }
            }
        }
    }

    /// Resumes (or retries) one download, or all paused and failed ones (`None`).
    pub fn resume(&self, t: Option<&Track>) {
        let st = &self.inner.store;
        let tracks = match t {
            Some(t) => st
                .download_get(&t.provider, &t.id)
                .filter(|r| matches!(r.state, DownloadState::Paused | DownloadState::Failed))
                .map(|r| vec![r.track])
                .unwrap_or_default(),
            None => {
                let mut v = st
                    .download_move_all(DownloadState::Paused, DownloadState::Queued)
                    .unwrap_or_default();
                v.extend(
                    st.download_move_all(DownloadState::Failed, DownloadState::Queued)
                        .unwrap_or_default(),
                );
                v
            }
        };
        for t in &tracks {
            let _ = st.download_set_state(&t.provider, &t.id, DownloadState::Queued, None);
            self.emit_row(&t.provider, &t.id);
        }
        self.notify();
    }

    /// Cancels a download that is not finished (same as removing it).
    pub fn cancel(&self, t: &Track) {
        if self
            .inner
            .store
            .download_get(&t.provider, &t.id)
            .is_some_and(|r| r.state != DownloadState::Done)
        {
            self.remove(t);
        }
    }

    /// Holds (`true`) or releases all download work. Unlike [`Self::pause`] nothing the user
    /// sees as paused changes: running downloads go back to the queue (and keep their
    /// progress), nothing new starts, and on release the queue simply continues. Rows the
    /// user paused or that failed stay as they were. Not persisted: a restart releases it.
    pub fn hold(&self, on: bool) {
        if self.inner.held.swap(on, Ordering::SeqCst) == on {
            return;
        }
        if on {
            for job in self.jobs() {
                job.stop_if_running(STOP_HOLD);
            }
            for job in self
                .inner
                .repair_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
            {
                job.stop_if_running(STOP_HOLD);
            }
        }
        self.notify();
    }

    /// Whether downloads are held (see [`Self::hold`]).
    pub fn held(&self) -> bool {
        self.inner.held.load(Ordering::SeqCst)
    }

    /// Stops the workers (running downloads resume at the next start).
    pub fn shutdown(&self) {
        self.inner.shutdown.store(true, Ordering::SeqCst);
        for job in self.jobs() {
            job.stop(STOP_SHUTDOWN);
        }
        for job in self
            .inner
            .repair_jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            job.stop(STOP_SHUTDOWN);
        }
        self.notify();
    }

    pub fn reconcile(&self) {
        self.notify();
    }

    pub fn clear_automatic(&self) {
        let _guard = self
            .inner
            .auto_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ = self.inner.store.auto_download_suppress_candidates();
        for row in self
            .inner
            .store
            .downloads_list()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.automatic)
        {
            if let Some(job) = self.job(&track_key(&row.track)) {
                job.stop(STOP_CANCEL);
            }
            self.inner.remove_auto(&row.track);
        }
        self.notify();
    }

    fn job(&self, key: &str) -> Option<Arc<Job>> {
        self.inner
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }

    fn jobs(&self) -> Vec<Arc<Job>> {
        self.inner
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }
}

impl Inner {
    fn remove_auto(&self, track: &Track) {
        if let Ok(Some(row)) = self.store.auto_download_remove(track) {
            self.forget_files(&row);
            let _ = self.events.send(CoreEvent::DownloadRemoved {
                key: track_key(track),
            });
        }
    }

    fn enforce_auto_quota(&self) {
        let quota = self.store.auto_quota();
        let mut used = self.store.auto_download_usage();
        if used <= quota {
            return;
        }
        for row in self
            .store
            .auto_download_eviction_order()
            .unwrap_or_default()
        {
            if used <= quota {
                break;
            }
            self.remove_auto(&row.track);
            used = self.store.auto_download_usage();
        }
    }

    fn network_allowed(&self, automatic: bool) -> bool {
        crate::network::downloads_allowed(
            automatic,
            self.store
                .get(flowy_store::WIFI_ONLY_KEY)
                .unwrap_or(cfg!(target_os = "android")),
            crate::network::metered(),
        )
    }

    fn reconcile_auto(&self) -> bool {
        let _guard = self.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.enforce_auto_quota();
        let Ok(candidates) = self.store.auto_download_candidates() else {
            return false;
        };
        // A disabled source never starts a new job; finished files are retained.
        for row in self.store.downloads_list().unwrap_or_default() {
            if row.automatic
                && row.state == DownloadState::Queued
                && !candidates
                    .iter()
                    .any(|t| t.provider == row.track.provider && t.id == row.track.id)
            {
                self.remove_auto(&row.track);
            }
        }
        if !self.network_allowed(true)
            || self.store.auto_download_pending()
            || self
                .auto_running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
        {
            return false;
        }
        for t in candidates {
            if t.provider == self.provider.id()
                && sane_track_id(&t.id)
                && self.store.auto_download_enqueue(&t).unwrap_or(false)
            {
                self.emit_current(&t);
                return true;
            }
        }
        false
    }

    /// Closes the race between the worker's `held` check and a job's registration: the job is
    /// already visible to `hold(true)` when this runs, so either that call stops it or this
    /// sees the flag it set first.
    fn arm_hold(&self, job: &Job) {
        if self.held.load(Ordering::SeqCst) {
            job.stop_if_running(STOP_HOLD);
        }
    }

    /// Sleeps until woken (new work, hold change, shutdown) or `IDLE_WAKE` passes.
    fn idle_wait(&self) {
        let mut flag = self.wake_flag.lock().unwrap_or_else(|e| e.into_inner());
        if !*flag {
            flag = self
                .wake
                .wait_timeout(flag, IDLE_WAKE)
                .map(|(g, _)| g)
                .unwrap_or_else(|e| e.into_inner().0);
        }
        *flag = false;
    }

    fn toast(&self, msg: &str) {
        let _ = self.events.send(CoreEvent::Toast(msg.to_string()));
    }

    fn covers(&self, t: &Track) -> Vec<(String, Option<u32>)> {
        let f = self
            .cover_urls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match f {
            Some(f) => f(t),
            None => default_cover_urls(t),
        }
    }

    fn emit(&self, r: &DownloadRow) {
        let _ = self.events.send(CoreEvent::DownloadChanged(DownloadUpdate {
            key: track_key(&r.track),
            track: r.track.clone(),
            state: r.state,
            bytes_done: r.bytes_done,
            bytes_total: r.bytes_total,
            error: r.error.clone(),
        }));
    }

    fn emit_current(&self, t: &Track) {
        if let Some(r) = self.store.download_get(&t.provider, &t.id) {
            self.emit(&r);
        }
    }

    /// Unpins and deletes what a removed download kept on disk.
    fn forget_files(&self, row: &DownloadRow) {
        if let Some(stem) = &row.stem {
            self.media.drop_file(stem);
        } else if let Ok(all) = self.store.audio_cache_all() {
            // Not finished (paused, failed, queued): the partial file and its map go too.
            // A running worker's cancel path would do this, a paused one never reaches it.
            // A complete copy of the same track (ordinary stream cache, maybe another format)
            // is not this download's: it stays.
            for r in all {
                if r.provider == row.track.provider && r.track_id == row.track.id && !r.complete {
                    self.media.drop_file(&r.stem);
                }
            }
        }
        if let Some(images) = &self.images {
            let shared: std::collections::HashSet<_> = self
                .store
                .downloads_list()
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.state == DownloadState::Done)
                .flat_map(|r| self.covers(&r.track))
                .collect();
            for (url, px) in self.covers(&row.track) {
                if !shared.contains(&(url.clone(), px)) {
                    images.unpin(&url, px);
                }
            }
        }
    }

    /// Waits up to `d`, returning early (true) when the job was stopped.
    fn sleep_or_stop(&self, job: &Job, d: Duration) -> bool {
        let end = std::time::Instant::now() + d;
        while std::time::Instant::now() < end {
            if job.stop.load(Ordering::SeqCst) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        job.stop.load(Ordering::SeqCst)
    }
}

/// Best: the highest-bitrate AAC stream; saver: the lowest.
fn pick(streams: Vec<AudioStream>, q: DownloadQuality) -> Option<AudioStream> {
    let aac = streams.into_iter().filter(|s| s.codec == AudioCodec::Aac);
    match q {
        DownloadQuality::Best => aac.max_by_key(|s| s.bitrate),
        DownloadQuality::Saver => aac.min_by_key(|s| s.bitrate),
    }
}

fn worker(inner: Arc<Inner>) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    while !inner.shutdown.load(Ordering::SeqCst) {
        inner.reconcile_auto();
        if inner.held.load(Ordering::SeqCst) || !inner.network_allowed(false) {
            inner.idle_wait();
            continue;
        }
        let repair = inner
            .repairs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front();
        if let Some(t) = repair {
            let automatic = inner
                .store
                .download_get(&t.provider, &t.id)
                .is_some_and(|r| r.automatic);
            if !inner.network_allowed(automatic) {
                inner
                    .repairs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_back(t);
                inner.idle_wait();
                continue;
            }
            let job = Arc::new(Job {
                stop: AtomicBool::new(false),
                reason: AtomicU8::new(STOP_NONE),
            });
            inner
                .repair_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(job.clone());
            inner.arm_hold(&job);
            let finished = run_repair(&inner, &rt, &t, &job);
            inner
                .repair_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|j| !Arc::ptr_eq(j, &job));
            if requeue_repair(job.reason.load(Ordering::SeqCst), finished) {
                // Held mid-repair: the partial copy is gone, the repair starts again on release.
                inner
                    .repairs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_front(t);
            }
            continue;
        }
        let guard = inner.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(track) = inner.store.download_claim_network(
            inner.network_allowed(true)
                && inner
                    .auto_running
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_none(),
        ) else {
            drop(guard);
            inner.idle_wait();
            continue;
        };
        let key = track_key(&track);
        let job = Arc::new(Job {
            stop: AtomicBool::new(false),
            reason: AtomicU8::new(STOP_NONE),
        });
        inner
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), job.clone());
        let automatic = inner
            .store
            .download_get(&track.provider, &track.id)
            .is_some_and(|r| r.automatic);
        if automatic {
            *inner.auto_running.lock().unwrap_or_else(|e| e.into_inner()) = Some(key.clone());
        }
        drop(guard);
        inner.arm_hold(&job);
        inner.emit_current(&track);
        run_job(&inner, &rt, &track, &job);
        inner
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        if automatic {
            *inner.auto_running.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}

fn run_job(inner: &Inner, rt: &tokio::runtime::Runtime, track: &Track, job: &Job) {
    let mut attempt = 0;
    let done_bytes = || {
        inner
            .store
            .download_get(&track.provider, &track.id)
            .map_or(0, |r| r.bytes_done)
    };
    let outcome = loop {
        let before = done_bytes();
        match attempt_once(inner, rt, track, job) {
            Attempt::Retry(msg) if attempt < inner.backoff.len() => {
                // An attempt that got further than the last one starts the retry count over.
                if done_bytes() > before {
                    attempt = 0;
                }
                if inner.sleep_or_stop(job, inner.backoff[attempt]) {
                    break Attempt::Stopped;
                }
                attempt += 1;
                let _ = msg;
            }
            Attempt::Busy => {
                if inner.sleep_or_stop(job, BUSY_WAIT) {
                    break Attempt::Stopped;
                }
            }
            Attempt::Retry(msg) => break Attempt::Fail(msg),
            other => break other,
        }
    };
    let (p, id) = (&track.provider, &track.id);
    match outcome {
        Attempt::Done | Attempt::Busy => {}
        Attempt::Stopped => match job.reason.load(Ordering::SeqCst) {
            STOP_PAUSE => {
                let _ = inner
                    .store
                    .download_set_state(p, id, DownloadState::Paused, None);
                inner.emit_current(track);
            }
            STOP_SHUTDOWN => {
                let _ = inner
                    .store
                    .download_set_state(p, id, DownloadState::Queued, None);
            }
            STOP_HOLD => {
                let _ = inner
                    .store
                    .download_set_state(p, id, DownloadState::Queued, None);
                inner.emit_current(track);
            }
            // Cancel: the row is already gone; drop the partial file once it is released.
            _ => {
                if inner.store.download_get(p, id).is_some() {
                    return;
                }
                if let Some(hit) = inner.store.audio_cache_find(p, id).or_else(|| {
                    inner
                        .store
                        .audio_cache_all()
                        .ok()?
                        .into_iter()
                        .find(|r| &r.provider == p && &r.track_id == id && !r.complete)
                }) {
                    inner.media.drop_file(&hit.stem);
                }
            }
        },
        Attempt::Fail(msg) | Attempt::Retry(msg) => {
            let _ = inner
                .store
                .download_set_state(p, id, DownloadState::Failed, Some(msg));
            inner.emit_current(track);
        }
    }
}

fn attempt_once(inner: &Inner, rt: &tokio::runtime::Runtime, track: &Track, job: &Job) -> Attempt {
    if job.stop.load(Ordering::SeqCst) {
        return Attempt::Stopped;
    }
    let (p, id) = (&track.provider, &track.id);
    let automatic = inner.store.download_get(p, id).is_some_and(|r| r.automatic);
    if !inner.network_allowed(automatic) {
        job.stop_if_running(STOP_HOLD);
        return Attempt::Stopped;
    }
    // Already cached completely (e.g. played to the end before): just pin it.
    if let Some(hit) = inner.media.lookup(track) {
        return finish(inner, track, &hit.key, hit.bytes);
    }
    let provider = inner.provider.clone();
    let t2 = track.clone();
    let resolved = rt.block_on(async move {
        match tokio::spawn(async move {
            with_timeout(RESOLVE_TIMEOUT, provider.resolve_streams(&t2)).await
        })
        .await
        {
            Ok(r) => r.map_err(|e| e.kind),
            Err(_) => Err(ErrorKind::Internal),
        }
    });
    let streams = match resolved {
        Ok(s) => s,
        Err(ErrorKind::NotFound | ErrorKind::Unavailable | ErrorKind::Auth) => {
            return Attempt::Fail(MSG_UNAVAILABLE);
        }
        Err(_) => return Attempt::Retry(MSG_NETWORK),
    };
    let Some(stream) = pick(streams, inner.media.download_quality()) else {
        return Attempt::Fail(MSG_UNAVAILABLE);
    };
    if !inner.network_allowed(automatic) {
        job.stop_if_running(STOP_HOLD);
        return Attempt::Stopped;
    }
    let _ = inner.store.remember_cache_track(track);
    let key = CacheKey::new(p, id, &format_of(&stream.url));
    if inner.media.bad_still_open(&key.stem()) {
        // A corrupt file is still open (playing): try again once it is released.
        return Attempt::Busy;
    }
    let entry = inner.media.audio_cache().entry(&key);
    entry.set_loudness(stream.loudness_db);
    let mut last_emit = std::time::Instant::now() - Duration::from_secs(1);
    let res = fetch_to_cache(
        shared_client(),
        &stream,
        inner.rewriter.clone(),
        &entry,
        &job.stop,
        &mut |done, total| {
            if !inner.network_allowed(automatic) {
                job.stop_if_running(STOP_HOLD);
            }
            let _ = inner.store.download_progress(p, id, done, Some(total));
            if last_emit.elapsed() >= Duration::from_millis(250) || done == total {
                last_emit = std::time::Instant::now();
                inner.emit_current(track);
            }
        },
    );
    match res {
        Ok(_) if job.stop.load(Ordering::SeqCst) => Attempt::Stopped,
        Ok(total) => {
            drop(entry);
            finish(inner, track, &key, total)
        }
        Err(FillError::Cancelled) => Attempt::Stopped,
        Err(e) if e.is_disk_full() => Attempt::Fail(MSG_DISK_FULL),
        Err(FillError::Disk(_)) => Attempt::Fail(MSG_DISK),
        Err(FillError::Range(RangeError::Http(c))) if (400..500).contains(&c) && c != 429 => {
            // A rejected URL (e.g. 400 from a stale node): resolve again.
            Attempt::Retry(MSG_NETWORK)
        }
        Err(FillError::Range(_)) => Attempt::Retry(MSG_NETWORK),
    }
}

/// Downloads a fresh copy of a finished download whose file looks broken. The old file stays
/// pinned and in place until the new one is complete and checks valid; then one rename (same
/// format) or a re-pin (other format) swaps them. A failure leaves everything as it was.
/// A repair goes back to the queue only when a hold cut it short. One that had already been
/// swapped in (the hold arrived while the finished file was being renamed) is done: the whole
/// file must not be downloaded a second time.
fn requeue_repair(reason: u8, finished: bool) -> bool {
    reason == STOP_HOLD && !finished
}

/// Returns `true` when the repaired copy was swapped in (nothing is left to redo).
fn run_repair(inner: &Inner, rt: &tokio::runtime::Runtime, track: &Track, job: &Job) -> bool {
    let (p, id) = (&track.provider, &track.id);
    let Some(row) = inner.store.download_get(p, id) else {
        return false;
    };
    if !inner.network_allowed(row.automatic) {
        job.stop_if_running(STOP_HOLD);
        return false;
    }
    let (DownloadState::Done, Some(old)) = (row.state, row.stem.clone()) else {
        return false;
    };
    let provider = inner.provider.clone();
    let t2 = track.clone();
    let resolved = rt.block_on(async move {
        tokio::spawn(
            async move { with_timeout(RESOLVE_TIMEOUT, provider.resolve_streams(&t2)).await },
        )
        .await
        .ok()
        .and_then(Result::ok)
    });
    let Some(stream) = resolved.and_then(|s| pick(s, inner.media.download_quality())) else {
        return false;
    };
    if !inner.network_allowed(row.automatic) {
        job.stop_if_running(STOP_HOLD);
        return false;
    }
    let format = format_of(&stream.url);
    let fresh = CacheKey::new(p, id, &format);
    let same = fresh.stem() == old;
    let key = if same {
        CacheKey::new(p, id, &format!("{format}{REPAIR_SUFFIX}"))
    } else {
        fresh
    };
    let stem = key.stem();
    let entry = inner.media.audio_cache().entry(&key);
    entry.set_loudness(stream.loudness_db);
    let total = match fetch_to_cache(
        shared_client(),
        &stream,
        inner.rewriter.clone(),
        &entry,
        &job.stop,
        &mut |_, _| {
            if !inner.network_allowed(row.automatic) {
                job.stop_if_running(STOP_HOLD);
            }
        },
    ) {
        Ok(t) if inner.media.audio_cache().check_complete(&stem, t) == FileCheck::Valid => t,
        _ => {
            drop(entry);
            inner.media.discard(&stem);
            return false;
        }
    };
    let _guard = inner.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
    if job.stop.load(Ordering::SeqCst)
        || !inner.store.download_get(p, id).is_some_and(|r| {
            r.state == DownloadState::Done && r.stem.as_deref() == Some(old.as_str())
        })
    {
        drop(entry);
        inner.media.discard(&stem);
        return false;
    }
    if !same {
        // The open entry keeps the new copy out of eviction until it is pinned.
        let pinned = matches!(inner.store.download_finish(p, id, &stem, total), Ok(true));
        drop(entry);
        if pinned {
            inner.media.drop_replaced(&old);
            inner.emit_current(track);
            inner.enforce_auto_quota();
        } else {
            inner.media.discard(&stem);
        }
        return pinned;
    }
    drop(_guard);
    // The open entry keeps the copy out of eviction until the rename.
    for _ in 0..REPAIR_SWAP_TRIES {
        let guard = inner.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
        if job.stop.load(Ordering::SeqCst)
            || !inner.store.download_get(p, id).is_some_and(|r| {
                r.state == DownloadState::Done && r.stem.as_deref() == Some(old.as_str())
            })
        {
            break;
        }
        match inner.media.finish_repair(&stem, &old, total) {
            Ok(()) => {
                let _ = inner.store.download_finish(p, id, &old, total);
                inner.emit_current(track);
                inner.enforce_auto_quota();
                return true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if inner.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                drop(guard);
                std::thread::sleep(BUSY_WAIT);
            }
            Err(_) => break,
        }
    }
    drop(entry);
    inner.media.discard(&stem);
    false
}

fn finish(inner: &Inner, track: &Track, key: &CacheKey, bytes: u64) -> Attempt {
    let _guard = inner.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
    let stem = key.stem();
    match inner
        .store
        .download_finish(&track.provider, &track.id, &stem, bytes)
    {
        Ok(true) => {}
        // Removed while finishing: the file stays as ordinary cache.
        Ok(false) => return Attempt::Stopped,
        Err(_) => return Attempt::Fail(MSG_DISK),
    }
    inner.enforce_auto_quota();
    drop(_guard);
    // Covers for offline display (best effort: a missing cover never fails the download).
    if let Some(images) = &inner.images {
        for (url, px) in inner.covers(track) {
            if inner
                .store
                .download_get(&track.provider, &track.id)
                .is_none()
            {
                break;
            }
            let _ = images.pin(&url, px);
        }
    }
    inner.emit_current(track);
    Attempt::Done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unfinished_repair_is_requeued_after_a_hold() {
        assert!(requeue_repair(STOP_HOLD, false));
        // The hold came after the swap: the repaired file is already in place.
        assert!(!requeue_repair(STOP_HOLD, true));
        assert!(!requeue_repair(STOP_NONE, false));
        assert!(!requeue_repair(STOP_SHUTDOWN, false));
    }
}
