//! Explicit downloads for offline play: a persistent queue (in the store), two worker threads,
//! retries with backoff, pause / resume / cancel. A finished download is a complete, pinned
//! cache entry plus the track metadata and pinned cover images.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use flowy_audio::cache::{CacheKey, FileCheck, FillError, fetch_to_cache, format_of};
use flowy_audio::{RangeError, UrlRewriter, shared_client};
use flowy_plugin_api::{
    AudioCodec, AudioProvider, AudioStream, ErrorKind, Track, best_thumbnail, with_timeout,
};
use flowy_store::{
    AutoRanked, CollectionKind, DownloadRow, DownloadState, EVICT_MARGIN, ImageCache, Store,
};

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
/// The automatic sources are looked at again after this long without an event asking for it.
const SCAN_EVERY: Duration = Duration::from_secs(300);
/// Candidates read per scan (the best ones; the rest wait for the next scan).
const AUTO_BATCH: usize = 25;
/// No new automatic download after the disk filled up (or the quota cannot be met) for this long.
const DISK_FULL_PAUSE: Duration = Duration::from_secs(20 * 60);
/// No new automatic download after a failure that is likely to repeat for the next song.
const AUTO_FAIL_PAUSE: Duration = Duration::from_secs(10 * 60);
/// Network facts (metered, Wi-Fi only) are asked at most this often: they are read per chunk.
const NET_TTL: Duration = Duration::from_secs(3);
/// How long a repaired copy waits for the old file to be released (× `BUSY_WAIT`).
const REPAIR_SWAP_TRIES: u32 = 24;

/// A track id that is not empty, not oversized and free of control and blank characters.
pub(crate) fn sane_track_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && !id.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub const MSG_DISK_FULL: &str = "Disk dolu";
const MSG_UNAVAILABLE: &str = "Bu şarkı indirilemiyor";
const MSG_TOO_BIG: &str = "Bu şarkı otomatik indirme sınırından büyük";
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
    /// `track_key` of the song the job works on.
    key: String,
    /// A frequent/liked download (managed by the reconcile, not by the user's pause/resume).
    automatic: bool,
}

impl Job {
    fn new(key: String, automatic: bool) -> Arc<Job> {
        Arc::new(Job {
            stop: AtomicBool::new(false),
            reason: AtomicU8::new(STOP_NONE),
            key,
            automatic,
        })
    }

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
    /// One automatic scan at a time (it reads a lot; `auto_lock` stays free for the UI).
    reconcile_lock: Mutex<()>,
    /// Something changed that may make a new automatic download worthwhile.
    scan_dirty: AtomicBool,
    last_scan: Mutex<Option<Instant>>,
    /// No new automatic download before this moment (disk full, repeated failures).
    auto_pause_until: Mutex<Option<Instant>>,
    /// `(read at, Wi-Fi only, metered)`.
    net_cache: Mutex<Option<(Instant, bool, bool)>>,
    /// The network allowed automatic downloads at the last look (a change starts a scan).
    net_was_ok: AtomicBool,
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
        let inner = Inner::new(
            store, media, provider, rewriter, images_dir, events, backoff,
        );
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

    /// A track this manager may queue (see [`Inner::downloadable`]).
    fn downloadable(&self, t: &Track) -> bool {
        self.inner.downloadable(t)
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
        self.remove_batch(std::slice::from_ref(t));
    }

    /// Removes several downloads. The database work is one short step per song under the
    /// lock; deleting files and covers happens afterwards, once for all of them.
    fn remove_batch(&self, tracks: &[Track]) {
        let mut rows = Vec::new();
        {
            let _guard = self
                .inner
                .auto_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for t in tracks {
                if let Some(job) = self.job(&track_key(t)) {
                    job.stop(STOP_CANCEL);
                }
                let automatic = self
                    .inner
                    .store
                    .download_get(&t.provider, &t.id)
                    .is_some_and(|r| r.automatic);
                // The user removing an automatic song keeps it out until it is played again.
                let row = if automatic {
                    self.inner
                        .store
                        .auto_download_remove(t, true)
                        .ok()
                        .flatten()
                } else {
                    self.inner
                        .store
                        .download_remove(&t.provider, &t.id)
                        .ok()
                        .flatten()
                };
                rows.extend(row);
            }
        }
        self.inner.forget_files(&rows);
        for t in tracks {
            let _ = self
                .inner
                .events
                .send(CoreEvent::DownloadRemoved { key: track_key(t) });
        }
    }

    /// Removes a downloaded collection (and with it the list's automatic follow-up); its
    /// tracks that belong to no other downloaded collection are removed too.
    pub fn remove_collection(&self, kind: CollectionKind, id: &str) {
        let Ok(orphans) = self.inner.store.download_collection_remove(kind, id) else {
            return;
        };
        let tracks: Vec<Track> = orphans
            .into_iter()
            .filter_map(|(p, tid)| self.inner.store.download_get(&p, &tid))
            .map(|r| r.track)
            .collect();
        self.remove_batch(&tracks);
        // Tracks shared with another collection stay, so no per-track event may follow.
        let _ = self
            .inner
            .events
            .send(CoreEvent::DownloadCollectionsChanged);
    }

    /// A list opened from the network: when its downloaded collection follows the list, the
    /// songs it gained are downloaded too (the same rules as any collection download).
    pub fn sync_collection(&self, kind: CollectionKind, id: &str, tracks: &[Track]) {
        let online: Vec<Track> = tracks
            .iter()
            .filter(|t| self.downloadable(t))
            .cloned()
            .collect();
        let added = {
            let _guard = self
                .inner
                .auto_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.inner
                .store
                .download_collection_sync(kind, id, &online)
                .unwrap_or_default()
        };
        if added.is_empty() {
            return;
        }
        for t in &added {
            self.emit_row(&t.provider, &t.id);
        }
        let _ = self
            .inner
            .events
            .send(CoreEvent::DownloadCollectionsChanged);
        self.notify();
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
                // Automatic downloads are not the user's queue: they are left running.
                for job in self.jobs().into_iter().filter(|j| !j.automatic) {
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

    /// Something changed (a play, a like, a setting, a list): look at the automatic sources
    /// again soon.
    pub fn reconcile(&self) {
        *self
            .inner
            .net_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.inner.scan_dirty.store(true, Ordering::SeqCst);
        self.notify();
    }

    /// Deletes every automatic download (the user's own stay) and keeps the songs that are
    /// eligible now from coming back until they are played again.
    pub fn clear_automatic(&self) {
        let rows = {
            let _guard = self
                .inner
                .auto_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let _ = self.inner.store.auto_download_suppress_eligible();
            let mut rows = Vec::new();
            for row in self.inner.store.auto_downloads_all().unwrap_or_default() {
                if let Some(job) = self.job(&track_key(&row.track)) {
                    job.stop(STOP_CANCEL);
                }
                // A repair of this very file has nothing left to repair.
                for job in self
                    .inner
                    .repair_jobs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .filter(|j| j.key == track_key(&row.track))
                {
                    job.stop(STOP_CANCEL);
                }
                rows.extend(
                    self.inner
                        .store
                        .auto_download_remove(&row.track, true)
                        .ok()
                        .flatten(),
                );
            }
            rows
        };
        // One pass over the files and covers for all of them, outside the lock.
        self.inner.forget_files(&rows);
        for row in &rows {
            let _ = self.inner.events.send(CoreEvent::DownloadRemoved {
                key: track_key(&row.track),
            });
        }
        let _ = self
            .inner
            .events
            .send(CoreEvent::DownloadCollectionsChanged);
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
    fn new(
        store: Store,
        media: Arc<MediaCache>,
        provider: Arc<dyn AudioProvider>,
        rewriter: Arc<dyn UrlRewriter>,
        images_dir: Option<PathBuf>,
        events: Sender<CoreEvent>,
        backoff: Vec<Duration>,
    ) -> Arc<Inner> {
        let _ = store.downloads_requeue_running();
        Arc::new(Inner {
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
            reconcile_lock: Mutex::new(()),
            scan_dirty: AtomicBool::new(true),
            last_scan: Mutex::new(None),
            auto_pause_until: Mutex::new(None),
            net_cache: Mutex::new(None),
            net_was_ok: AtomicBool::new(false),
            backoff,
            repairs: Mutex::new(VecDeque::new()),
        })
    }

    /// A track this manager may queue: online, of the provider it downloads from and with a
    /// sane id (the provider itself checks the id's exact shape before any request).
    fn downloadable(&self, t: &Track) -> bool {
        !crate::local::is_local(t) && t.provider == self.provider.id() && sane_track_id(&t.id)
    }

    /// Deletes an automatic download: the row first (conditional: a song the user made manual
    /// meanwhile stays), then its files and covers. `suppress` keeps the song out of the
    /// candidates until it is played again.
    fn remove_auto(&self, track: &Track, suppress: bool) -> Option<DownloadRow> {
        let row = self.store.auto_download_remove(track, suppress).ok()??;
        self.forget_files(std::slice::from_ref(&row));
        let _ = self.events.send(CoreEvent::DownloadRemoved {
            key: track_key(track),
        });
        Some(row)
    }

    /// Whether `row`'s file is open right now (playing, prefetching): it must not be evicted.
    fn in_use(&self, row: &DownloadRow, active: &HashSet<String>) -> bool {
        row.stem.as_ref().is_some_and(|s| active.contains(s))
    }

    fn active_stems(&self) -> HashSet<String> {
        self.media
            .audio_cache()
            .active_stems()
            .into_iter()
            .collect()
    }

    /// Brings the finished automatic downloads back under the quota, least played first.
    /// `protect` (the song that was just finished) is evicted last, and only when it alone is
    /// larger than the whole quota. Never touches a file that is open.
    fn enforce_auto_quota(&self, protect: Option<&Track>) {
        let quota = self.store.auto_quota();
        let mut used = self.store.auto_download_usage();
        if used <= quota {
            return;
        }
        let active = self.active_stems();
        let ranked = self.store.auto_download_ranked().unwrap_or_default();
        let is_protected = |r: &AutoRanked| {
            protect.is_some_and(|p| p.provider == r.row.track.provider && p.id == r.row.track.id)
        };
        // A file that cannot fit even alone goes first (and is not tried again): it must not
        // push every other song out before it is judged.
        if let Some(r) = ranked
            .iter()
            .find(|r| is_protected(r) && r.row.bytes_done > quota)
            && self.remove_auto(&r.row.track, true).is_some()
        {
            used = used.saturating_sub(r.row.bytes_done);
        }
        for r in ranked.iter().filter(|r| !is_protected(r)) {
            if used <= quota {
                break;
            }
            if self.in_use(&r.row, &active) {
                continue;
            }
            if self.remove_auto(&r.row.track, false).is_some() {
                used = used.saturating_sub(r.row.bytes_done);
            }
        }
    }

    /// Makes room for a new automatic download of a song played `plays` times: nothing to do
    /// while the quota has room. When it is full, only songs played at least [`EVICT_MARGIN`]
    /// times fewer are evicted (least played first, never an open file), and only if that
    /// frees enough: the new song is queued BEFORE anything is downloaded, so a full quota
    /// never makes a download that is deleted again at once.
    fn make_room(&self, plays: u32) -> bool {
        let quota = self.store.auto_quota();
        if quota == 0 {
            return false;
        }
        let used = self.store.auto_download_committed();
        if used < quota {
            return true;
        }
        let active = self.active_stems();
        let mut freed = 0u64;
        let mut victims = Vec::new();
        for r in self.store.auto_download_ranked().unwrap_or_default() {
            if r.plays.saturating_add(EVICT_MARGIN) > plays {
                break; // worst first: every later song is played at least as often
            }
            if self.in_use(&r.row, &active) {
                continue;
            }
            freed = freed.saturating_add(r.row.bytes_done);
            victims.push(r.row.track);
            if used.saturating_sub(freed) < quota {
                break;
            }
        }
        if used.saturating_sub(freed) >= quota {
            return false;
        }
        for v in &victims {
            self.remove_auto(v, false);
        }
        true
    }

    /// Network facts, read at most every [`NET_TTL`]: `(Wi-Fi only, metered)`.
    fn net_state(&self) -> (bool, bool) {
        let mut cache = self.net_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, wifi_only, metered)) = *cache
            && at.elapsed() < NET_TTL
        {
            return (wifi_only, metered);
        }
        let wifi_only = self
            .store
            .get(flowy_store::WIFI_ONLY_KEY)
            .unwrap_or(cfg!(target_os = "android"));
        let metered = crate::network::metered();
        *cache = Some((Instant::now(), wifi_only, metered));
        (wifi_only, metered)
    }

    fn network_allowed(&self, automatic: bool) -> bool {
        let (wifi_only, metered) = self.net_state();
        crate::network::downloads_allowed(automatic, wifi_only, metered)
    }

    /// No new automatic download is queued right now (the disk is full, or the last ones failed).
    fn auto_paused(&self) -> bool {
        self.auto_pause_until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|t| Instant::now() < t)
    }

    fn pause_auto(&self, d: Duration) {
        *self
            .auto_pause_until
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + d);
    }

    /// An automatic download that failed leaves no red row in the user's list: it is removed
    /// (a song that cannot be downloaded stays out until it is played again) and, when the
    /// cause will hit the next song too, the automatic queue rests for a while.
    fn fail_auto(&self, track: &Track, msg: &'static str) {
        match msg {
            MSG_DISK_FULL => {
                self.remove_auto(track, false);
                self.pause_auto(DISK_FULL_PAUSE);
                // The stream cache is the one thing that may give space back.
                self.media.enforce_limit();
            }
            MSG_UNAVAILABLE | MSG_TOO_BIG => {
                self.remove_auto(track, true);
            }
            _ => {
                self.remove_auto(track, false);
                self.pause_auto(AUTO_FAIL_PAUSE);
            }
        }
    }

    /// Downloads the songs that lists which follow themselves gained (ordinary downloads).
    fn sync_auto_collections(&self) {
        let Ok(pending) = self.store.auto_collections_pending(self.provider.id()) else {
            return;
        };
        for p in pending {
            let tracks: Vec<Track> = p
                .tracks
                .into_iter()
                .filter(|t| self.downloadable(t))
                .collect();
            if tracks.is_empty() {
                continue;
            }
            let added = {
                let _guard = self.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
                self.store
                    .download_collection_extend(p.kind, &p.id, &p.title, &tracks)
                    .unwrap_or_default()
            };
            for t in &added {
                self.emit_current(t);
            }
            if !added.is_empty() {
                let _ = self.events.send(CoreEvent::DownloadCollectionsChanged);
                self.notify_workers();
            }
        }
    }

    fn notify_workers(&self) {
        *self.wake_flag.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.wake.notify_all();
    }

    /// Looks at the automatic sources and queues at most one song. Cheap when nothing
    /// changed: it runs only after an event (`scan_dirty`), when the network became usable, or
    /// every [`SCAN_EVERY`].
    fn reconcile_auto(&self) -> bool {
        let net_ok = self.network_allowed(true);
        if net_ok != self.net_was_ok.swap(net_ok, Ordering::SeqCst) && net_ok {
            self.scan_dirty.store(true, Ordering::SeqCst);
        }
        let due = self.scan_dirty.swap(false, Ordering::SeqCst)
            || self
                .last_scan
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none_or(|t| t.elapsed() >= SCAN_EVERY);
        if !due || self.shutdown.load(Ordering::SeqCst) {
            return false;
        }
        let Ok(_scan) = self.reconcile_lock.try_lock() else {
            // Another worker is scanning right now; ask for one more round afterwards.
            self.scan_dirty.store(true, Ordering::SeqCst);
            return false;
        };
        *self.last_scan.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.sync_auto_collections();
        self.enforce_auto_quota(None);
        if !self.store.auto_sources_enabled() {
            // Finished files stay; a request that has not started is dropped.
            let _ = self.store.auto_download_drop_queued();
            return false;
        }
        if !net_ok
            || self.auto_paused()
            || self.store.auto_download_pending()
            || self
                .auto_running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
        {
            return false;
        }
        let Ok(candidates) = self.store.auto_download_candidates(AUTO_BATCH) else {
            return false;
        };
        // Best first: if the best downloadable one cannot get a place, none after it can.
        let Some(c) = candidates.into_iter().find(|c| self.downloadable(&c.track)) else {
            return false;
        };
        if !self.make_room(c.plays) {
            return false;
        }
        let _guard = self.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.store.auto_download_pending() {
            return false;
        }
        if self.store.auto_download_enqueue(&c.track).unwrap_or(false) {
            self.emit_current(&c.track);
            return true;
        }
        false
    }

    /// The first queued repair the network allows right now (an automatic file may not repair
    /// on mobile data, which must not hold the user's own downloads back).
    fn take_repair(&self) -> Option<Track> {
        let mut q = self.repairs.lock().unwrap_or_else(|e| e.into_inner());
        let idx = q.iter().position(|t| {
            let automatic = self
                .store
                .download_get(&t.provider, &t.id)
                .is_some_and(|r| r.automatic);
            self.network_allowed(automatic)
        })?;
        q.remove(idx)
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

    /// Unpins and deletes what removed downloads kept on disk. The rows are already gone from
    /// the database; the covers other downloads still need are worked out once for all rows.
    fn forget_files(&self, rows: &[DownloadRow]) {
        if rows.is_empty() {
            return;
        }
        // One read of the cache index, however many rows (partial files of unfinished rows).
        let partial: Vec<_> = if rows.iter().any(|r| r.stem.is_none()) {
            self.store.audio_cache_all().unwrap_or_default()
        } else {
            Vec::new()
        };
        for row in rows {
            if let Some(stem) = &row.stem {
                self.media.drop_file(stem);
            } else {
                // Not finished (paused, failed, queued): the partial file and its map go too.
                // A running worker's cancel path would do this, a paused one never reaches it.
                // A complete copy of the same track (ordinary stream cache, maybe another
                // format) is not this download's: it stays.
                for r in &partial {
                    if r.provider == row.track.provider && r.track_id == row.track.id && !r.complete
                    {
                        self.media.drop_file(&r.stem);
                    }
                }
            }
        }
        if let Some(images) = &self.images {
            let shared: HashSet<_> = self
                .store
                .downloads_list()
                .unwrap_or_default()
                .into_iter()
                .filter(|r| r.state == DownloadState::Done)
                .flat_map(|r| self.covers(&r.track))
                .collect();
            for row in rows {
                for (url, px) in self.covers(&row.track) {
                    if !shared.contains(&(url.clone(), px)) {
                        images.unpin(&url, px);
                    }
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
        if let Some(t) = inner.take_repair() {
            let job = Job::new(track_key(&t), false);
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
                && !inner.auto_paused()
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
        let automatic = inner
            .store
            .download_get(&track.provider, &track.id)
            .is_some_and(|r| r.automatic);
        let job = Job::new(key.clone(), automatic);
        inner
            .running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), job.clone());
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
            // The next automatic song is looked at as soon as this one is out of the way.
            inner.scan_dirty.store(true, Ordering::SeqCst);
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
                // Checked under the lock: a download queued again at this very moment owns the
                // partial file and must not lose it.
                let _guard = inner.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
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
            if job.automatic {
                inner.fail_auto(track, msg);
            } else {
                let _ = inner
                    .store
                    .download_set_state(p, id, DownloadState::Failed, Some(msg));
                inner.emit_current(track);
            }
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
    // A song that cannot fit the automatic quota even alone is never downloaded.
    if automatic
        && stream
            .content_length
            .is_some_and(|len| len > inner.store.auto_quota())
    {
        return Attempt::Fail(MSG_TOO_BIG);
    }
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
            drop(_guard);
            inner.enforce_auto_quota(Some(track));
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
                drop(guard);
                inner.enforce_auto_quota(Some(track));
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
    let stem = key.stem();
    {
        let _guard = inner.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
        match inner
            .store
            .download_finish(&track.provider, &track.id, &stem, bytes)
        {
            Ok(true) => {}
            // Removed while finishing: the file stays as ordinary cache.
            Ok(false) => return Attempt::Stopped,
            Err(_) => return Attempt::Fail(MSG_DISK),
        }
    }
    // Files are deleted outside the lock.
    inner.enforce_auto_quota(Some(track));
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
    use flowy_audio::NoRewrite;
    use flowy_plugin_api::{ArtistRef, ProviderError, ProviderResult};
    use flowy_store::{AUTO_FREQUENT_KEY, AUTO_LIKED_KEY, AUTO_QUOTA_KEY};
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn only_an_unfinished_repair_is_requeued_after_a_hold() {
        assert!(requeue_repair(STOP_HOLD, false));
        // The hold came after the swap: the repaired file is already in place.
        assert!(!requeue_repair(STOP_HOLD, true));
        assert!(!requeue_repair(STOP_NONE, false));
        assert!(!requeue_repair(STOP_SHUTDOWN, false));
    }

    /// A provider that always fails with `kind` and counts the requests.
    struct Failing {
        kind: ErrorKind,
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl AudioProvider for Failing {
        fn id(&self) -> &str {
            "fake"
        }
        async fn resolve_streams(&self, _t: &Track) -> ProviderResult<Vec<AudioStream>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(ProviderError::new(self.kind, "stub"))
        }
    }

    fn track(id: &str) -> Track {
        Track {
            provider: "fake".into(),
            id: id.into(),
            title: id.into(),
            artists: vec![ArtistRef {
                id: None,
                name: "A".into(),
            }],
            album: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        }
    }

    struct Rig {
        inner: Arc<Inner>,
        store: Store,
        provider: Arc<Failing>,
        events: crossbeam_channel::Receiver<CoreEvent>,
        _dir: tempfile::TempDir,
    }

    /// An `Inner` without worker threads: the tests drive it step by step.
    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let media = MediaCache::open(dir.path().to_path_buf(), store.clone()).unwrap();
        let provider = Arc::new(Failing {
            kind: ErrorKind::Network,
            calls: AtomicUsize::new(0),
        });
        let (tx, events) = crossbeam_channel::unbounded();
        let inner = Inner::new(
            store.clone(),
            media,
            provider.clone(),
            Arc::new(NoRewrite),
            None,
            tx,
            vec![Duration::from_millis(5); 3],
        );
        Rig {
            inner,
            store,
            provider,
            events,
            _dir: dir,
        }
    }

    fn now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    fn stem(id: &str) -> String {
        CacheKey::new("fake", id, "m4a").stem()
    }

    /// A finished download of `bytes`, played `plays` times this month.
    fn finished(r: &Rig, id: &str, automatic: bool, bytes: u64, plays: usize) {
        let t = track(id);
        if automatic {
            assert!(r.store.auto_download_enqueue(&t).unwrap());
        } else {
            r.store.download_enqueue(&t).unwrap();
        }
        let stem = stem(id);
        r.store
            .audio_cache_register(&stem, "fake", id, "m4a", bytes, None)
            .unwrap();
        r.store.audio_cache_complete(&stem, bytes).unwrap();
        assert!(r.store.download_finish("fake", id, &stem, bytes).unwrap());
        for i in 0..plays {
            r.store.record_play(&t, now() - i as i64).unwrap();
        }
    }

    fn has(r: &Rig, id: &str) -> bool {
        r.store.download_get("fake", id).is_some()
    }

    #[test]
    fn a_full_quota_queues_nothing_unless_the_song_is_played_clearly_more() {
        let r = rig();
        // Exactly full: two songs of 600 B in a quota of 1200 B.
        r.store.set(AUTO_QUOTA_KEY, &1200u64).unwrap();
        r.store.set(AUTO_LIKED_KEY, &true).unwrap();
        r.store.set(AUTO_FREQUENT_KEY, &true).unwrap();
        finished(&r, "often", true, 600, 5);
        finished(&r, "never", true, 600, 0);
        // Fifty liked songs nobody plays: none of them may start (they would be evicted again
        // the moment they finish).
        for i in 0..50 {
            r.store.like(&track(&format!("liked{i:02}"))).unwrap();
        }
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        assert!(!r.inner.reconcile_auto());
        assert_eq!(r.provider.calls.load(Ordering::SeqCst), 0);
        assert!(has(&r, "often") && has(&r, "never"));
        assert!(!r.store.auto_download_pending());
        // One play more than the worst is still not enough (the margin).
        r.store.record_play(&track("liked07"), now()).unwrap();
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        assert!(!r.inner.reconcile_auto());
        assert!(has(&r, "never"));
        // A song played three times beats the worst by the margin: it is queued first, the
        // worst one makes room, and the other keeps its place.
        for i in 0..3 {
            r.store.record_play(&track("hot"), now() - i).unwrap();
        }
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        assert!(r.inner.reconcile_auto());
        assert!(has(&r, "hot") && has(&r, "often"));
        assert!(!has(&r, "never"));
        // At most one automatic request at a time.
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        assert!(!r.inner.reconcile_auto());
        assert!(r.store.auto_download_usage() <= 1200);
    }

    #[test]
    fn eviction_spares_open_files_manual_downloads_and_the_song_just_finished() {
        let r = rig();
        r.store.set(AUTO_QUOTA_KEY, &1300u64).unwrap();
        finished(&r, "manual", false, 5000, 0);
        finished(&r, "open", true, 600, 0);
        finished(&r, "mid", true, 600, 2);
        finished(&r, "top", true, 600, 9);
        // The worst song is being played (its cache file has a live handle).
        let entry = r
            .inner
            .media
            .audio_cache()
            .entry(&CacheKey::new("fake", "open", "m4a"));
        // 1800 B used, quota 1300: the worst song is open, so the next one goes.
        r.inner.enforce_auto_quota(None);
        assert!(has(&r, "open"), "an open file is never evicted");
        assert!(!has(&r, "mid"));
        assert!(has(&r, "top"));
        assert!(has(&r, "manual"));
        assert!(r.store.audio_cache_get(&stem("manual")).unwrap().pinned);
        drop(entry);
        // Released and over the quota again: the least played goes, never "manual".
        finished(&r, "extra", true, 600, 1);
        r.inner.enforce_auto_quota(None);
        assert!(!has(&r, "open") && has(&r, "extra") && has(&r, "top") && has(&r, "manual"));
        // A song larger than the whole quota is not kept even when it was just finished.
        finished(&r, "huge", true, 5000, 0);
        r.inner.enforce_auto_quota(Some(&track("huge")));
        assert!(!has(&r, "huge"));
        assert!(has(&r, "top"));
    }

    #[test]
    fn an_automatic_failure_leaves_no_failed_row_and_rests_the_queue() {
        let r = rig();
        r.store.set(AUTO_LIKED_KEY, &true).unwrap();
        for i in 0..5 {
            r.store.like(&track(&format!("l{i}"))).unwrap();
        }
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        assert!(r.inner.reconcile_auto());
        // Run the job the way a worker does.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let t = r.store.download_claim_network(true).unwrap();
        let job = Job::new(track_key(&t), true);
        run_job(&r.inner, &rt, &t, &job);
        // 1 try + 3 retries, then the row is gone: no red "failed" entry for the user.
        assert_eq!(r.provider.calls.load(Ordering::SeqCst), 4);
        assert!(r.store.downloads_list().unwrap().is_empty());
        assert!(r.inner.auto_paused());
        // The next four candidates are not tried while the queue rests.
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        assert!(!r.inner.reconcile_auto());
        assert!(r.store.downloads_list().unwrap().is_empty());
        assert_eq!(r.provider.calls.load(Ordering::SeqCst), 4);
        drop(r.events);
    }

    #[test]
    fn a_full_disk_removes_the_automatic_row_and_pauses_new_ones() {
        let r = rig();
        r.store.set(AUTO_LIKED_KEY, &true).unwrap();
        r.store.like(&track("a")).unwrap();
        r.store.like(&track("b")).unwrap();
        r.store.auto_download_enqueue(&track("a")).unwrap();
        r.store.download_claim_network(true).unwrap();
        r.inner.fail_auto(&track("a"), MSG_DISK_FULL);
        assert!(!has(&r, "a"));
        assert!(r.inner.auto_paused());
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        assert!(!r.inner.reconcile_auto());
        assert!(r.store.downloads_list().unwrap().is_empty());
        // The pause ends: the next scan picks up again.
        *r.inner.auto_pause_until.lock().unwrap() = Some(Instant::now() - Duration::from_secs(1));
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        assert!(r.inner.reconcile_auto());
        // A song that cannot be downloaded at all stays out until it is played again.
        r.inner.fail_auto(&track("a"), MSG_UNAVAILABLE);
        assert!(!r.store.auto_download_enqueue(&track("a")).unwrap());
    }

    #[test]
    fn an_automatic_file_waiting_for_wifi_does_not_hold_back_a_manual_repair() {
        let r = rig();
        r.store.set(flowy_store::WIFI_ONLY_KEY, &false).unwrap();
        finished(&r, "auto", true, 10, 0);
        finished(&r, "mine", false, 10, 0);
        // On mobile data the user's own downloads are allowed (Wi-Fi only is off), the
        // automatic ones are not.
        crate::network::TEST_METERED.with(|m| m.set(Some(true)));
        *r.inner.net_cache.lock().unwrap() = None;
        assert!(!r.inner.network_allowed(true));
        assert!(r.inner.network_allowed(false));
        {
            let mut q = r.inner.repairs.lock().unwrap();
            q.push_back(track("auto"));
            q.push_back(track("mine"));
        }
        let picked = r.inner.take_repair();
        crate::network::TEST_METERED.with(|m| m.set(None));
        assert_eq!(picked.map(|t| t.id), Some("mine".to_string()));
        // The automatic repair waits for Wi-Fi in the queue, it is not dropped.
        assert_eq!(r.inner.repairs.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_network_is_not_asked_again_for_every_chunk() {
        let r = rig();
        crate::network::TEST_METERED.with(|m| m.set(Some(true)));
        *r.inner.net_cache.lock().unwrap() = None;
        assert!(!r.inner.network_allowed(true));
        // The answer changed, the cached one is still used (read per chunk by the downloader).
        crate::network::TEST_METERED.with(|m| m.set(Some(false)));
        assert!(!r.inner.network_allowed(true));
        // A settings change (reconcile) forgets it.
        *r.inner.net_cache.lock().unwrap() = None;
        assert!(r.inner.network_allowed(true));
        crate::network::TEST_METERED.with(|m| m.set(None));
    }

    #[test]
    fn clearing_automatic_downloads_keeps_the_users_own_and_suppresses_eligible_songs() {
        let r = rig();
        r.store.set(AUTO_LIKED_KEY, &true).unwrap();
        for i in 0..5 {
            r.store.like(&track(&format!("auto{i}"))).unwrap();
            finished(&r, &format!("auto{i}"), true, 10, 0);
        }
        finished(&r, "mine", false, 10, 0);
        r.store.like(&track("more")).unwrap();
        let dm = DownloadManager {
            inner: r.inner.clone(),
        };
        dm.clear_automatic();
        let left: Vec<_> = r
            .store
            .downloads_list()
            .unwrap()
            .into_iter()
            .map(|d| d.track.id)
            .collect();
        assert_eq!(left, ["mine"]);
        assert!(r.store.audio_cache_get(&stem("mine")).unwrap().pinned);
        // Nothing eligible comes back by itself (until played again / the setting changes).
        assert!(r.store.auto_download_candidates(50).unwrap().is_empty());
        let removed = r
            .events
            .try_iter()
            .filter(|e| matches!(e, CoreEvent::DownloadRemoved { .. }))
            .count();
        assert_eq!(removed, 5);
    }

    #[test]
    fn a_downloaded_playlist_picks_up_songs_added_later() {
        let r = rig();
        let n = r.store.create_playlist("Liste", None).unwrap();
        r.store
            .add_to_playlist(n, &[track("a"), track("b")])
            .unwrap();
        let dm = DownloadManager {
            inner: r.inner.clone(),
        };
        let tracks = r.store.playlist_tracks(n).unwrap();
        dm.download_collection(
            CollectionKind::Playlist,
            &format!("local:{n}"),
            "Liste",
            &tracks,
        );
        assert!(r.store.playlist_auto_download(n));
        // A song added later, here or by another device through the account.
        r.store.add_to_playlist(n, &[track("c")]).unwrap();
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        r.inner.reconcile_auto();
        let row = r.store.download_get("fake", "c").expect("queued");
        assert!(!row.automatic, "a playlist song is an ordinary download");
        // Removing the playlist's download turns the follow-up off.
        dm.remove_collection(CollectionKind::Playlist, &format!("local:{n}"));
        assert!(!r.store.playlist_auto_download(n));
        r.store.add_to_playlist(n, &[track("d")]).unwrap();
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        r.inner.reconcile_auto();
        assert!(r.store.download_get("fake", "d").is_none());
    }
}
