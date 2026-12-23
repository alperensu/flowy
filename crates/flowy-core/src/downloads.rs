//! Explicit downloads for offline play: a persistent queue (in the store), two worker threads,
//! retries with backoff, pause / resume / cancel. A finished download is a complete, pinned
//! cache entry plus the track metadata and pinned cover images.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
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

/// Bytes per second of audio assumed for a candidate whose size is not known yet, per quality
/// (about the AAC streams' bit rates: the real size is checked before a byte is downloaded).
const EST_BYTES_PER_SEC_BEST: u64 = 16_000;
const EST_BYTES_PER_SEC_SAVER: u64 = 6_000;
/// Duration assumed for a candidate without one.
const EST_UNKNOWN_SECS: u64 = 210;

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
/// Pages of [`AUTO_BATCH`] candidates one scan looks through at most.
const AUTO_PAGES: usize = 8;
/// No new automatic download after the disk filled up (or the quota cannot be met) for this long.
/// Background downloads (automatic ones and the songs of followed lists) start only while at
/// least this much stays free on the download folder's volume; the user's own are not held.
const MIN_FREE_BYTES: u64 = 500 * 1024 * 1024;
const DISK_FULL_PAUSE: Duration = Duration::from_secs(20 * 60);
/// No new automatic download after a failure that is likely to repeat for the next song.
const AUTO_FAIL_PAUSE: Duration = Duration::from_secs(10 * 60);
/// Network facts (metered, Wi-Fi only) are asked at most this often: they are read per chunk.
const NET_TTL: Duration = Duration::from_secs(3);
/// How long a repaired copy waits for the old file to be released (× `BUSY_WAIT`).
const REPAIR_SWAP_TRIES: u32 = 24;

/// YouTube Music's provider id (its video ids have one exact shape).
const YTMUSIC: &str = "ytmusic";

/// A track id that may name a file and a request: ASCII letters, digits, `-` and `_` only, at
/// most 64 characters, and for YouTube Music exactly an 11-character video id. Checked before
/// anything is queued (the provider checks the id again before any request).
pub(crate) fn sane_track_id(provider: &str, id: &str) -> bool {
    let shape = !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    shape && (provider != YTMUSIC || id.len() == 11)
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
/// An automatic download turned out not to fit the quota once its size was known.
const STOP_NOROOM: u8 = 5;

struct Job {
    stop: AtomicBool,
    reason: AtomicU8,
    /// `track_key` of the song the job works on.
    key: String,
    /// The row's run when the job claimed it: every write is conditional on it, so a job that
    /// outlived its row (removed and queued again) changes nothing.
    run: i64,
    /// A frequent/liked download when claimed (managed by the reconcile, not by the user's
    /// pause/resume). Outcomes read the row again: it may have become the user's meanwhile.
    automatic: bool,
}

impl Job {
    fn new(key: String, run: i64, automatic: bool) -> Arc<Job> {
        Arc::new(Job {
            stop: AtomicBool::new(false),
            reason: AtomicU8::new(STOP_NONE),
            key,
            run,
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
    /// [`MIN_FREE_BYTES`] (a test may raise it to stand for a full disk).
    min_free: AtomicU64,
    /// One automatic scan at a time (it reads a lot; `auto_lock` stays free for the UI).
    reconcile_lock: Mutex<()>,
    /// Something changed that may make a new automatic download worthwhile.
    scan_dirty: AtomicBool,
    last_scan: Mutex<Option<Instant>>,
    /// No new automatic download before this moment (repeated failures).
    auto_pause_until: Mutex<Option<Instant>>,
    /// The disk filled up: no automatic download and no song of a followed list starts before
    /// this moment (the user's own downloads still may: they fail visibly).
    disk_pause_until: Mutex<Option<Instant>>,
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
    /// An automatic download that does not fit the quota at its real size, or is no longer
    /// eligible: dropped without a trace (no failure, no eviction).
    NoRoom,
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
        listen_network(&inner);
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
        self.remove_batch(std::slice::from_ref(t), true);
    }

    /// Removes several downloads: one transaction under the lock; files and covers are
    /// deleted afterwards, once for all of them. `by_user`: the user removed these songs
    /// themselves, so each is marked and no automatic source brings it back (not so for the
    /// songs of a removed collection).
    fn remove_batch(&self, tracks: &[Track], by_user: bool) {
        let keys: HashSet<String> = tracks.iter().map(track_key).collect();
        let rows = {
            let _guard = self
                .inner
                .auto_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for job in self.jobs().into_iter().filter(|j| keys.contains(&j.key)) {
                job.stop(STOP_CANCEL);
            }
            // A repair of a removed file has nothing left to repair.
            for job in self
                .inner
                .repair_jobs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter(|j| keys.contains(&j.key))
            {
                job.stop(STOP_CANCEL);
            }
            self.inner
                .store
                .downloads_remove(tracks, by_user)
                .unwrap_or_default()
        };
        self.inner.forget_files(&rows);
        for t in tracks {
            let _ = self
                .inner
                .events
                .send(CoreEvent::DownloadRemoved { key: track_key(t) });
        }
    }

    /// Removes a downloaded collection (and with it the list's automatic follow-up); its
    /// tracks that belong to no other downloaded collection are removed too, and with the liked
    /// songs the automatic downloads a computer's likes brought. The record goes
    /// under the same lock the follow-up takes, so a scan running at this moment cannot
    /// record the collection again.
    pub fn remove_collection(&self, kind: CollectionKind, id: &str) {
        let orphans = {
            let _guard = self
                .inner
                .auto_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Ok(orphans) = self.inner.store.download_collection_remove(kind, id) else {
                return;
            };
            orphans
        };
        // Only the song keys are needed: no read of every row.
        let mut tracks: Vec<Track> = orphans
            .into_iter()
            .map(|(provider, id)| Track {
                provider,
                id,
                title: String::new(),
                artists: Vec::new(),
                album: None,
                duration_ms: None,
                thumbnails: Vec::new(),
                explicit: false,
                view_count: None,
            })
            .collect();
        if kind == CollectionKind::Liked {
            tracks.extend(
                self.inner
                    .store
                    .auto_downloads_of_computer_likes()
                    .unwrap_or_default(),
            );
        }
        self.remove_batch(&tracks, false);
        // Tracks shared with another collection stay, so no per-track event may follow.
        let _ = self
            .inner
            .events
            .send(CoreEvent::DownloadCollectionsChanged);
    }

    /// A followed list read from its source (a YouTube Music list or album, a connected
    /// computer's list): the songs it gained are downloaded too (the same rules as any
    /// collection download). `complete`: `tracks` is the whole list (members that left it stop
    /// counting). Lists that were never downloaded or do not follow are ignored.
    pub fn sync_collection(
        &self,
        kind: CollectionKind,
        id: &str,
        tracks: &[Track],
        complete: bool,
    ) {
        let online: Vec<Track> = tracks
            .iter()
            .filter(|t| self.downloadable(t))
            .cloned()
            .collect();
        // An incomplete read can only add songs; with nothing to add it changes nothing. An
        // empty read is never taken as the whole list (it would drop every member).
        if online.is_empty() {
            return;
        }
        let added = {
            let _guard = self
                .inner
                .auto_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.inner
                .store
                .download_collection_sync(kind, id, &online, complete)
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
                // Under the lock a scan queues songs with: none slips in behind this.
                let paused = {
                    let _guard = self
                        .inner
                        .auto_lock
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    st.download_pause_all().unwrap_or_default()
                };
                for t in paused {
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
                // Followed lists go on, too.
                let _ = st.download_resume_lists();
                self.inner.scan_dirty.store(true, Ordering::SeqCst);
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
            min_free: AtomicU64::new(MIN_FREE_BYTES),
            reconcile_lock: Mutex::new(()),
            scan_dirty: AtomicBool::new(true),
            last_scan: Mutex::new(None),
            auto_pause_until: Mutex::new(None),
            disk_pause_until: Mutex::new(None),
            net_cache: Mutex::new(None),
            net_was_ok: AtomicBool::new(false),
            backoff,
            repairs: Mutex::new(VecDeque::new()),
        })
    }

    /// A track this manager may queue: online, of the provider it downloads from and with a
    /// sane id (the provider itself checks the id's exact shape before any request).
    fn downloadable(&self, t: &Track) -> bool {
        !crate::local::is_local(t)
            && t.provider == self.provider.id()
            && sane_track_id(&t.provider, &t.id)
    }

    /// Deletes an automatic download that never finished (refused, failed, no longer
    /// eligible): the row first (conditional: a song the user made manual meanwhile stays),
    /// then its partial files. `suppress` keeps the song out of the candidates until it is
    /// played again.
    fn remove_auto(&self, track: &Track, suppress: bool) -> Option<DownloadRow> {
        let row = self.store.auto_download_remove(track, suppress).ok()??;
        self.forget_files(std::slice::from_ref(&row));
        let _ = self.events.send(CoreEvent::DownloadRemoved {
            key: track_key(track),
        });
        Some(row)
    }

    /// Evicts a finished automatic download. The file goes first, atomically with the check
    /// that nothing has it open (a playback opening it at this moment either opens it first,
    /// and the eviction is refused, or finds it gone and streams); only then the row. So the
    /// database never lists a file that is gone, nor forgets one that is still on disk. Under
    /// the lock: a song the user made his own meanwhile is not touched. True if evicted.
    fn evict(&self, row: &DownloadRow) -> bool {
        {
            let _guard = self.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
            let current = self.store.download_get(&row.track.provider, &row.track.id);
            if !current.is_some_and(|c| {
                c.automatic && c.state == DownloadState::Done && c.stem == row.stem
            }) {
                return false;
            }
            if let Some(stem) = &row.stem
                && !self.media.evict_file(stem)
            {
                return false;
            }
            if self
                .store
                .auto_download_remove(&row.track, false)
                .ok()
                .flatten()
                .is_none()
            {
                return false;
            }
        }
        // Covers no other download needs (the audio file is already gone).
        self.forget_files(std::slice::from_ref(row));
        let _ = self.events.send(CoreEvent::DownloadRemoved {
            key: track_key(&row.track),
        });
        true
    }

    /// The automatic quota as it is now (one read for a whole decision).
    fn quota_view(&self) -> QuotaView {
        QuotaView {
            quota: self.store.auto_quota(),
            used: self.store.auto_download_usage(),
            ranked: self.store.auto_download_ranked().unwrap_or_default(),
            active: self
                .media
                .audio_cache()
                .active_stems()
                .into_iter()
                .collect(),
        }
    }

    /// The size the quota assumes for `t`: the one learned from its stream or file, else an
    /// estimate from its duration (checked against the real size before any audio is fetched).
    fn auto_need(&self, t: &Track) -> u64 {
        let q = self.media.download_quality();
        self.store
            .auto_size(t, quality_key(q))
            .unwrap_or_else(|| estimate_bytes(t, q))
    }

    fn learn_size(&self, t: &Track, bytes: u64) {
        let q = self.media.download_quality();
        let _ = self.store.auto_size_learn(t, quality_key(q), bytes);
    }

    /// Whether `bytes` more for `t` fit the quota right now (see [`QuotaView::plan`]).
    fn admits(&self, t: &Track, bytes: u64) -> bool {
        let plays = self.store.auto_download_plays(t);
        self.quota_view().plan(t, plays, bytes).is_some()
    }

    /// Brings the finished automatic downloads back under the quota (it was lowered, or a
    /// repaired copy is larger), least played first; never a file that is open. A song evicted
    /// here cannot come straight back: the eviction stops as soon as the rest fits, so the last
    /// one evicted no longer fits, and the others may only return into room that is free.
    fn enforce_auto_quota(&self) {
        // An automatic download that is finishing settles the quota itself (`settle_auto`):
        // its new row must not make an older song of the same rank go first.
        if self
            .auto_running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            return;
        }
        let view = self.quota_view();
        let mut used = view.used;
        if used <= view.quota {
            return;
        }
        for r in &view.ranked {
            if used <= view.quota {
                break;
            }
            if in_use(&r.row, &view.active) {
                continue;
            }
            if self.evict(&r.row) {
                used = used.saturating_sub(r.row.bytes_done);
            }
        }
    }

    /// An automatic download just finished with `bytes`: it stays only if the quota admits it
    /// now, at its real size, with the evictions the admission planned (songs played at least
    /// [`EVICT_MARGIN`] times fewer, never an open file). Otherwise the new song goes, never
    /// an older one of the same rank: equal songs can never push each other out in turn.
    fn settle_auto(&self, track: &Track, bytes: u64) {
        self.learn_size(track, bytes);
        let plays = self.store.auto_download_plays(track);
        let view = self.quota_view();
        if let Some(victims) = view.plan(track, plays, bytes) {
            // All of them or none: a victim opened since the plan keeps everyone in place
            // (no song is evicted for room that cannot be made).
            let active: HashSet<String> = self
                .media
                .audio_cache()
                .active_stems()
                .into_iter()
                .collect();
            if !victims.iter().any(|v| in_use(v, &active)) {
                for v in &victims {
                    // One opened in this very moment: the new song stays anyway and the small
                    // excess goes at the next scan (`enforce_auto_quota`), the least played
                    // first, so no victim already gone was evicted for nothing.
                    self.evict(v);
                }
                return;
            }
        }
        if let Some(row) = self.store.download_get(&track.provider, &track.id)
            && row.automatic
        {
            self.evict(&row);
        }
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
        self.disk_paused()
            || self
                .auto_pause_until
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|t| Instant::now() < t)
    }

    /// The disk filled up a short while ago: background downloads (automatic ones and the
    /// songs followed lists queued) wait.
    fn disk_paused(&self) -> bool {
        self.disk_pause_until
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

    /// Whether a background download may start: the download folder's volume keeps at least
    /// [`MIN_FREE_BYTES`] free (unknown free space holds nothing back).
    fn room_on_disk(&self) -> bool {
        let need = self.min_free.load(Ordering::SeqCst);
        crate::disk::free_bytes(self.media.audio_cache().dir()).is_none_or(|free| free >= need)
    }

    /// The disk is full: background downloads rest for [`DISK_FULL_PAUSE`]; the stream cache
    /// is the one thing that may give space back.
    fn pause_disk_full(&self) {
        *self
            .disk_pause_until
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now() + DISK_FULL_PAUSE);
        self.media.enforce_limit();
    }

    /// An automatic download that failed leaves no red row in the user's list: it is removed
    /// (a song that cannot be downloaded stays out until it is played again) and, when the
    /// cause will hit the next song too, the automatic queue rests for a while.
    fn fail_auto(&self, track: &Track, msg: &'static str) {
        match msg {
            MSG_DISK_FULL => {
                self.remove_auto(track, false);
                self.pause_disk_full();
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

    /// Downloads the songs that lists which follow themselves gained (ordinary downloads). The
    /// list is read without the lock; the store checks again, inside the transaction that
    /// queues them, that the collection still follows its list and still holds each song.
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
        self.enforce_auto_quota();
        if !self.store.auto_sources_enabled() {
            // Finished files stay; a request that has not started is dropped.
            let _ = self.store.auto_download_drop_queued();
            return false;
        }
        // A request whose source was switched off (or that the user removed) is dropped too.
        let _ = self.store.auto_download_drop_ineligible();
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
        // Best first; a song is queued only if it fits at its known (or estimated) size. A
        // song that would be evicted again at once is never queued, and nothing is evicted
        // before the new file is complete. Songs that do not fit are passed over page after
        // page (up to AUTO_PAGES), so a top that never fits cannot hide one that does.
        let view = self.quota_view();
        for page in 0..AUTO_PAGES {
            let Ok(candidates) = self.store.auto_download_candidates_from(
                self.provider.id(),
                page * AUTO_BATCH,
                AUTO_BATCH,
            ) else {
                return false;
            };
            let last_page = candidates.len() < AUTO_BATCH;
            for c in candidates {
                if !self.downloadable(&c.track) {
                    continue;
                }
                let need = self.auto_need(&c.track);
                if view.plan(&c.track, c.plays, need).is_none() {
                    continue;
                }
                let _guard = self.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
                if self.store.auto_download_pending() {
                    return false;
                }
                if self.store.auto_download_enqueue(&c.track).unwrap_or(false) {
                    self.emit_current(&c.track);
                    return true;
                }
            }
            if last_page {
                break;
            }
        }
        false
    }

    /// The first queued repair the network and the disk allow right now. An automatic file may
    /// not repair on mobile data, which must not hold the user's own downloads back; an
    /// automatic or followed file (a background download like any other: the repaired copy is
    /// a new download while the old one stays) waits while the disk is nearly full or was
    /// just reported full. A manual repair is held back by neither.
    fn take_repair(&self) -> Option<Track> {
        let mut q = self.repairs.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            return None;
        }
        // Asked once per round (a file system call), and only when a repair is queued.
        let background_ok = self.room_on_disk() && !self.disk_paused();
        let idx = q.iter().position(|t| {
            let row = self.store.download_get(&t.provider, &t.id);
            let automatic = row.as_ref().is_some_and(|r| r.automatic);
            let background = automatic || row.as_ref().is_some_and(|r| r.followed);
            self.network_allowed(automatic) && (!background || background_ok)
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
        // One read of the cache index, however many rows (partial files of unfinished rows),
        // looked up by track.
        let mut partial: HashMap<(String, String), Vec<String>> = HashMap::new();
        if rows.iter().any(|r| r.stem.is_none()) {
            for r in self.store.audio_cache_all().unwrap_or_default() {
                if !r.complete {
                    partial
                        .entry((r.provider, r.track_id))
                        .or_default()
                        .push(r.stem);
                }
            }
        }
        for row in rows {
            if let Some(stem) = &row.stem {
                self.media.drop_file(stem);
            } else if let Some(stems) =
                partial.get(&(row.track.provider.clone(), row.track.id.clone()))
            {
                // Not finished (paused, failed, queued): the partial file and its map go too.
                // A running worker's cancel path would do this, a paused one never reaches it.
                // A complete copy of the same track (ordinary stream cache, maybe another
                // format) is not this download's: it stays.
                for stem in stems {
                    self.media.drop_file(stem);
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

/// A network change (Wi-Fi came back, mobile data ended) wakes the workers at once instead of
/// after `IDLE_WAKE`, with the network facts read again.
fn listen_network(inner: &Arc<Inner>) {
    let weak = Arc::downgrade(inner);
    crate::network::on_change(Box::new(move || {
        let Some(inner) = weak.upgrade() else {
            return false;
        };
        *inner.net_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
        inner.scan_dirty.store(true, Ordering::SeqCst);
        inner.notify_workers();
        true
    }));
}

/// What the automatic quota holds at one moment.
struct QuotaView {
    quota: u64,
    /// Bytes of the finished automatic downloads.
    used: u64,
    /// The finished automatic downloads, worst first (the eviction order).
    ranked: Vec<AutoRanked>,
    /// Cache files open right now (never evicted).
    active: HashSet<String>,
}

impl QuotaView {
    /// The finished automatic downloads that would have to go so that `need` bytes for `track`
    /// (played `plays` times in the past 30 days) fit: empty when there is room. `None` when it
    /// cannot fit: larger than the whole quota, or not enough songs played at least
    /// [`EVICT_MARGIN`] times fewer (worst first, never an open file) to make room. Admission
    /// and eviction use this one rule, so a song admitted here is never the one evicted next.
    fn plan(&self, track: &Track, plays: u32, need: u64) -> Option<Vec<DownloadRow>> {
        if self.quota == 0 || need > self.quota {
            return None;
        }
        let own = self
            .ranked
            .iter()
            .find(|r| same_track(&r.row.track, track))
            .map_or(0, |r| r.row.bytes_done);
        let used = self.used.saturating_sub(own);
        if used.saturating_add(need) <= self.quota {
            return Some(Vec::new());
        }
        let mut freed = 0u64;
        let mut victims = Vec::new();
        for r in &self.ranked {
            if same_track(&r.row.track, track) {
                continue;
            }
            if r.plays.saturating_add(EVICT_MARGIN) > plays {
                break; // worst first: every later song is played at least as often
            }
            if in_use(&r.row, &self.active) {
                continue;
            }
            freed = freed.saturating_add(r.row.bytes_done);
            victims.push(r.row.clone());
            if used.saturating_sub(freed).saturating_add(need) <= self.quota {
                return Some(victims);
            }
        }
        None
    }
}

fn same_track(a: &Track, b: &Track) -> bool {
    a.provider == b.provider && a.id == b.id
}

/// Whether `row`'s file is open right now (playing, prefetching): it must not be evicted.
fn in_use(row: &DownloadRow, active: &HashSet<String>) -> bool {
    row.stem.as_ref().is_some_and(|s| active.contains(s))
}

fn quality_key(q: DownloadQuality) -> &'static str {
    match q {
        DownloadQuality::Best => "best",
        DownloadQuality::Saver => "saver",
    }
}

/// The size assumed for `t` before its stream is known (duration × a typical bit rate).
fn estimate_bytes(t: &Track, q: DownloadQuality) -> u64 {
    let secs = t
        .duration_ms
        .map_or(EST_UNKNOWN_SECS, |ms| (ms / 1000).max(1));
    let rate = match q {
        DownloadQuality::Best => EST_BYTES_PER_SEC_BEST,
        DownloadQuality::Saver => EST_BYTES_PER_SEC_SAVER,
    };
    secs.saturating_mul(rate)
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
        if !work_once(&inner, &rt) {
            inner.idle_wait();
        }
    }
}

/// One round of a worker: the automatic scan, then at most one repair or one download. False
/// when there was nothing to do (the caller sleeps).
fn work_once(inner: &Inner, rt: &tokio::runtime::Runtime) -> bool {
    inner.reconcile_auto();
    if inner.held.load(Ordering::SeqCst) || !inner.network_allowed(false) {
        return false;
    }
    if let Some(t) = inner.take_repair() {
        let job = Job::new(track_key(&t), 0, false);
        inner
            .repair_jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(job.clone());
        inner.arm_hold(&job);
        let finished = run_repair(inner, rt, &t, &job);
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
        return true;
    }
    // Asked before the lock (a file system call); a song started right after it is checked
    // again at its next claim.
    let room = inner.room_on_disk();
    let guard = inner.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
    let allow_auto = room
        && inner.network_allowed(true)
        && !inner.auto_paused()
        && inner
            .auto_running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none();
    // Songs a followed list queued wait while the disk is (nearly) full, like automatic ones.
    let allow_followed = room && !inner.disk_paused();
    let Some(claim) = inner.store.download_claim(allow_auto, allow_followed) else {
        return false;
    };
    let track = claim.track;
    let key = track_key(&track);
    let job = Job::new(key.clone(), claim.run, claim.automatic);
    // A job of an earlier run of this song may still be winding down: it is replaced here
    // and, being stale, removes only its own entry later.
    inner
        .running
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.clone(), job.clone());
    if claim.automatic {
        *inner.auto_running.lock().unwrap_or_else(|e| e.into_inner()) = Some(key.clone());
    }
    drop(guard);
    inner.arm_hold(&job);
    inner.emit_current(&track);
    run_job(inner, rt, &track, &job);
    {
        let mut running = inner.running.lock().unwrap_or_else(|e| e.into_inner());
        if running.get(&key).is_some_and(|j| Arc::ptr_eq(j, &job)) {
            running.remove(&key);
        }
    }
    if claim.automatic {
        let mut slot = inner.auto_running.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_deref() == Some(key.as_str()) {
            *slot = None;
        }
        drop(slot);
        // The next automatic song is looked at as soon as this one is out of the way.
        inner.scan_dirty.store(true, Ordering::SeqCst);
    } else if claim.followed {
        // The liked collection queues its new songs in portions: this one made room.
        inner.scan_dirty.store(true, Ordering::SeqCst);
    }
    true
}

/// Whether `job` still owns its row (not removed, not claimed again since).
fn owns(inner: &Inner, track: &Track, job: &Job) -> bool {
    inner.store.download_run(&track.provider, &track.id) == Some(job.run)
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
    settle(inner, track, job, outcome);
}

/// What the end of a job leaves behind (see [`run_job`]).
fn settle(inner: &Inner, track: &Track, job: &Job, outcome: Attempt) {
    let (p, id) = (&track.provider, &track.id);
    let run = job.run;
    match outcome {
        Attempt::Done | Attempt::Busy => {}
        Attempt::NoRoom => drop_auto(inner, track, job),
        Attempt::Stopped => match job.reason.load(Ordering::SeqCst) {
            STOP_PAUSE => {
                let _ = inner
                    .store
                    .download_set_state_run(p, id, run, DownloadState::Paused, None);
                inner.emit_current(track);
            }
            STOP_SHUTDOWN => {
                let _ = inner
                    .store
                    .download_set_state_run(p, id, run, DownloadState::Queued, None);
            }
            STOP_HOLD => {
                let _ = inner
                    .store
                    .download_set_state_run(p, id, run, DownloadState::Queued, None);
                inner.emit_current(track);
            }
            STOP_NOROOM => drop_auto(inner, track, job),
            // Cancel: the row is already gone; drop the partial file once it is released.
            _ => drop_partial(inner, track),
        },
        Attempt::Fail(msg) | Attempt::Retry(msg) => {
            // The row as it is now: an automatic song may have become the user's meanwhile,
            // and a stale job (the song was removed and queued again) reports nothing.
            if !owns(inner, track, job) {
                return;
            }
            let row = inner.store.download_get(p, id);
            if row.as_ref().is_some_and(|r| r.automatic) {
                inner.fail_auto(track, msg);
            } else if msg == MSG_DISK_FULL && row.as_ref().is_some_and(|r| r.followed) {
                // A followed list's song waits in the queue until the disk has room again;
                // the other songs of the list wait too, instead of failing one after another.
                let _ = inner
                    .store
                    .download_set_state_run(p, id, run, DownloadState::Queued, None);
                inner.pause_disk_full();
                inner.emit_current(track);
            } else {
                if msg == MSG_DISK_FULL {
                    inner.pause_disk_full();
                }
                let _ = inner.store.download_set_state_run(
                    p,
                    id,
                    run,
                    DownloadState::Failed,
                    Some(msg),
                );
                inner.emit_current(track);
            }
        }
    }
}

/// An automatic download the quota cannot take at its real size (or that is no longer
/// eligible): its row and partial file go, nothing else is touched. Its size is remembered,
/// so it is not queued again while it would not fit.
fn drop_auto(inner: &Inner, track: &Track, job: &Job) {
    if !owns(inner, track, job) {
        return;
    }
    if inner
        .store
        .download_get(&track.provider, &track.id)
        .is_some_and(|r| r.automatic)
    {
        inner.remove_auto(track, false);
    } else {
        // Became the user's own meanwhile: it is downloaded after all.
        let _ = inner.store.download_set_state_run(
            &track.provider,
            &track.id,
            job.run,
            DownloadState::Queued,
            None,
        );
        inner.emit_current(track);
    }
    drop_partial(inner, track);
}

/// Deletes the partial file of a song whose download is gone. Checked under the lock: a
/// download queued again at this very moment owns the partial file and must not lose it.
fn drop_partial(inner: &Inner, track: &Track) {
    let (p, id) = (&track.provider, &track.id);
    let _guard = inner.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
    if inner.store.download_get(p, id).is_some() {
        return;
    }
    // Only an unfinished file: a complete copy (played before) stays in the cache like any
    // other and is evicted by the cache's own rules.
    if let Some(hit) = inner.store.audio_cache_all().ok().and_then(|all| {
        all.into_iter()
            .find(|r| &r.provider == p && &r.track_id == id && !r.complete)
    }) {
        inner.media.drop_file(&hit.stem);
    }
}

fn attempt_once(inner: &Inner, rt: &tokio::runtime::Runtime, track: &Track, job: &Job) -> Attempt {
    if job.stop.load(Ordering::SeqCst) {
        return Attempt::Stopped;
    }
    // A row queued by an older version with an id this one would refuse is not fetched.
    if !inner.downloadable(track) {
        return Attempt::Fail(MSG_UNAVAILABLE);
    }
    let (p, id) = (&track.provider, &track.id);
    let automatic = inner.store.download_get(p, id).is_some_and(|r| r.automatic);
    if !inner.network_allowed(automatic) {
        job.stop_if_running(STOP_HOLD);
        return Attempt::Stopped;
    }
    // A source switched off, an unlike or a removal since it was queued: not downloaded.
    if automatic && !inner.store.auto_download_eligible(track) {
        return Attempt::NoRoom;
    }
    // Already cached completely (e.g. played to the end before): just pin it.
    if let Some(hit) = inner.media.lookup(track) {
        if automatic && !inner.admits(track, hit.bytes) {
            inner.learn_size(track, hit.bytes);
            return Attempt::NoRoom;
        }
        return finish(inner, track, job, &hit.key, hit.bytes);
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
    // The real size, before a byte is downloaded: an automatic song that does not fit (with
    // the evictions the quota allows) is not downloaded, and nothing is evicted for it yet.
    if automatic && let Some(len) = stream.content_length {
        inner.learn_size(track, len);
        if !inner.admits(track, len) {
            return Attempt::NoRoom;
        }
    }
    let mut size_checked = !automatic || stream.content_length.is_some();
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
            // The size was not announced: judged as soon as the transfer tells it.
            if !size_checked {
                size_checked = true;
                inner.learn_size(track, total);
                if !inner.admits(track, total) {
                    job.stop_if_running(STOP_NOROOM);
                }
            }
            let _ = inner
                .store
                .download_progress_run(p, id, job.run, done, Some(total));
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
            finish(inner, track, job, &key, total)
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
    let background = row.automatic || row.followed;
    // The disk may have filled while the stream was resolved: a background repair does not
    // start its copy then (the old file stays).
    if background && (!inner.room_on_disk() || inner.disk_paused()) {
        // Not given up: the repair goes back to the queue (like one cut short by a hold) and
        // is taken again, once, when the disk has room.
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
        other => {
            drop(entry);
            inner.media.discard(&stem);
            if background && matches!(&other, Err(e) if e.is_disk_full()) {
                inner.pause_disk_full();
                job.stop_if_running(STOP_HOLD);
            }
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
                drop(guard);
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

fn finish(inner: &Inner, track: &Track, job: &Job, key: &CacheKey, bytes: u64) -> Attempt {
    let stem = key.stem();
    let automatic = {
        let _guard = inner.auto_lock.lock().unwrap_or_else(|e| e.into_inner());
        match inner
            .store
            .download_finish_run(&track.provider, &track.id, job.run, &stem, bytes)
        {
            Ok(true) => {}
            // Removed (or claimed again) while finishing.
            Ok(false) => return Attempt::Stopped,
            Err(_) => return Attempt::Fail(MSG_DISK),
        }
        inner
            .store
            .download_get(&track.provider, &track.id)
            .is_some_and(|r| r.automatic)
    };
    // An automatic song stays only if the quota admits it at its real size (files are
    // deleted outside the lock).
    if automatic {
        inner.settle_auto(track, bytes);
        if inner
            .store
            .download_get(&track.provider, &track.id)
            .is_none()
        {
            return Attempt::Done;
        }
    }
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

    #[test]
    fn track_ids_are_checked_before_anything_is_queued() {
        // N16: the exact shape, not only "no blanks".
        assert!(sane_track_id("ytmusic", "dQw4w9WgXcQ"));
        assert!(!sane_track_id("ytmusic", "dQw4w9WgXc"));
        assert!(!sane_track_id("ytmusic", "../../etc/pa"));
        assert!(!sane_track_id("ytmusic", "dQw4w9WgX/Q"));
        assert!(sane_track_id("fake", "liked07"));
        assert!(!sane_track_id("fake", "a b"));
        assert!(!sane_track_id("fake", "a%2e"));
        assert!(!sane_track_id("fake", ""));
        assert!(!sane_track_id("fake", &"a".repeat(65)));
    }

    /// A provider that answers each song with a stream (served by a local server) or an
    /// error, and counts the requests.
    struct Fake {
        id: &'static str,
        kind: ErrorKind,
        streams: Mutex<HashMap<String, AudioStream>>,
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl AudioProvider for Fake {
        fn id(&self) -> &str {
            self.id
        }
        async fn resolve_streams(&self, t: &Track) -> ProviderResult<Vec<AudioStream>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let streams = self.streams.lock().unwrap();
            let found = streams.get(&t.id).or_else(|| streams.get("*")).cloned();
            match found {
                Some(s) => Ok(vec![s]),
                None => Err(ProviderError::new(self.kind, "stub")),
            }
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
        provider: Arc<Fake>,
        events: crossbeam_channel::Receiver<CoreEvent>,
        rt: tokio::runtime::Runtime,
        _dir: tempfile::TempDir,
    }

    /// An `Inner` without worker threads: the tests drive it step by step.
    fn rig() -> Rig {
        rig_with(Store::open_in_memory().unwrap(), "fake")
    }

    fn rig_with(store: Store, provider: &'static str) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let media = MediaCache::open(dir.path().to_path_buf(), store.clone()).unwrap();
        let provider = Arc::new(Fake {
            id: provider,
            kind: ErrorKind::Network,
            streams: Mutex::new(HashMap::new()),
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
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        Rig {
            inner,
            store,
            provider,
            events,
            rt,
            _dir: dir,
        }
    }

    impl Rig {
        fn calls(&self) -> usize {
            self.provider.calls.load(Ordering::SeqCst)
        }

        /// What a worker does, round after round, until it finds nothing more to do.
        fn drain(&self) {
            for _ in 0..50 {
                self.inner.scan_dirty.store(true, Ordering::SeqCst);
                if !work_once(&self.inner, &self.rt) {
                    return;
                }
            }
            panic!("the workers never ran out of work");
        }

        fn removed_events(&self) -> usize {
            self.events
                .try_iter()
                .filter(|e| matches!(e, CoreEvent::DownloadRemoved { .. }))
                .count()
        }

        /// Serves `len` bytes for `id`, with the size announced in the stream or not.
        fn serve(&self, id: &str, len: usize, announce: bool) {
            let mut body: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            body[4..8].copy_from_slice(b"ftyp");
            let base = serve(body);
            self.provider.streams.lock().unwrap().insert(
                id.into(),
                AudioStream {
                    url: format!("{base}/{id}.m4a?itag=140"),
                    codec: AudioCodec::Aac,
                    bitrate: 128_000,
                    content_length: announce.then_some(len as u64),
                    expires_at: None,
                    loudness_db: None,
                    headers: Vec::new(),
                },
            );
        }
    }

    /// A range server for one body (runs until the test process ends).
    fn serve(body: Vec<u8>) -> String {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let addr = server.server_addr().to_ip().unwrap();
        std::thread::spawn(move || {
            for rq in server.incoming_requests() {
                let total = body.len();
                let (a, b) = rq
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Range"))
                    .and_then(|h| {
                        let r = h.value.as_str().strip_prefix("bytes=")?.to_string();
                        let (a, b) = r.split_once('-')?;
                        Some((
                            a.parse::<usize>().ok()?,
                            b.parse::<usize>().unwrap_or(total - 1).min(total - 1),
                        ))
                    })
                    .unwrap_or((0, total - 1));
                let cr = format!("bytes {a}-{b}/{total}");
                let _ = rq.respond(
                    tiny_http::Response::from_data(body[a..=b].to_vec())
                        .with_status_code(206)
                        .with_header(
                            tiny_http::Header::from_bytes(&b"Content-Range"[..], cr.as_bytes())
                                .unwrap(),
                        ),
                );
            }
        });
        format!("http://{addr}")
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

    fn play(r: &Rig, id: &str, n: usize) {
        for i in 0..n {
            r.store.record_play(&track(id), now() - i as i64).unwrap();
        }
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
        play(r, id, plays);
    }

    fn has(r: &Rig, id: &str) -> bool {
        r.store.download_get("fake", id).is_some()
    }

    // ---- N1: the quota admits by real size and never loops ------------------------------

    #[test]
    fn equal_songs_at_a_partly_full_quota_never_push_each_other_out() {
        // The reviewer's case: quota 100 kB, A finished (60 kB), B liked like A and played as
        // often, 60 kB. B's estimate is small (1 s of audio), so it is queued once; its real
        // size is read and it is refused before a byte is fetched or anything is evicted.
        let r = rig();
        r.store.set(AUTO_QUOTA_KEY, &100_000u64).unwrap();
        r.store.set(AUTO_LIKED_KEY, &true).unwrap();
        finished(&r, "a", true, 60_000, 0);
        r.store.like(&track("a")).unwrap();
        let mut b = track("b");
        b.duration_ms = Some(1000);
        r.store.like(&b).unwrap();
        r.serve("b", 60_000, true);
        r.drain();
        assert_eq!(r.calls(), 1, "one look at B's size");
        assert!(has(&r, "a") && !has(&r, "b"));
        assert_eq!(r.removed_events(), 1, "only B's own queued row went");
        // The later rounds really judge B again: nothing rests and B is still a candidate,
        // refused by its learned size alone.
        assert!(!r.inner.auto_paused() && !r.inner.disk_paused());
        assert_eq!(r.store.auto_size(&b, "best"), Some(60_000));
        assert!(
            r.store
                .auto_download_candidates("fake", 10)
                .unwrap()
                .iter()
                .any(|c| c.track.id == "b")
        );
        // Many more rounds at the same state: nothing is queued, asked, fetched or evicted.
        for _ in 0..20 {
            r.drain();
        }
        assert_eq!(r.calls(), 1);
        assert_eq!(r.removed_events(), 0);
        assert!(has(&r, "a"));
        assert!(!r.store.auto_download_pending());
        assert_eq!(r.store.auto_download_usage(), 60_000);
    }

    #[test]
    fn an_unannounced_size_is_judged_from_the_transfer_and_not_tried_again() {
        let r = rig();
        r.store.set(AUTO_QUOTA_KEY, &100_000u64).unwrap();
        r.store.set(AUTO_FREQUENT_KEY, &true).unwrap();
        finished(&r, "a", true, 50_000, 3);
        let mut b = track("b");
        b.duration_ms = Some(1000);
        for i in 0..3 {
            r.store.record_play(&b, now() - i).unwrap();
        }
        r.serve("b", 60_000, false);
        r.drain();
        let calls = r.calls();
        assert!(calls >= 1);
        assert!(!has(&r, "b") && has(&r, "a"));
        assert_eq!(r.store.auto_size(&track("b"), "best"), Some(60_000));
        assert!(!r.inner.auto_paused() && !r.inner.disk_paused());
        assert!(
            r.store
                .auto_download_candidates("fake", 10)
                .unwrap()
                .iter()
                .any(|c| c.track.id == "b")
        );
        let _ = r.removed_events();
        for _ in 0..20 {
            r.drain();
        }
        assert_eq!(r.calls(), calls);
        assert_eq!(r.removed_events(), 0);
        assert!(has(&r, "a"));
        assert_eq!(r.store.auto_download_usage(), 50_000);
    }

    #[test]
    fn a_song_larger_than_the_quota_is_asked_for_once_and_evicts_nothing() {
        let r = rig();
        r.store.set(AUTO_QUOTA_KEY, &100_000u64).unwrap();
        r.store.set(AUTO_FREQUENT_KEY, &true).unwrap();
        finished(&r, "small", true, 10_000, 0);
        let mut huge = track("huge");
        huge.duration_ms = Some(1000);
        for i in 0..9 {
            r.store.record_play(&huge, now() - i).unwrap();
        }
        r.serve("huge", 200_000, true);
        r.drain();
        assert_eq!(r.calls(), 1);
        assert!(has(&r, "small") && !has(&r, "huge"));
        assert_eq!(r.removed_events(), 1);
        assert!(!r.inner.auto_paused());
        assert!(
            r.store
                .auto_download_candidates("fake", 10)
                .unwrap()
                .iter()
                .any(|c| c.track.id == "huge")
        );
        for _ in 0..20 {
            r.drain();
        }
        assert_eq!(r.calls(), 1);
        assert_eq!(r.removed_events(), 0);
        assert!(has(&r, "small"));
    }

    #[test]
    fn a_failing_candidate_evicts_nothing() {
        // Nothing is evicted before the new file is complete: a song that cannot be fetched
        // costs the quota nothing.
        let r = rig();
        r.store.set(AUTO_QUOTA_KEY, &1200u64).unwrap();
        r.store.set(AUTO_FREQUENT_KEY, &true).unwrap();
        finished(&r, "never", true, 600, 0);
        finished(&r, "often", true, 600, 5);
        r.store.auto_size_learn(&track("hot"), "best", 600).unwrap();
        play(&r, "hot", 3);
        r.drain();
        assert!(r.calls() >= 1);
        assert!(has(&r, "never") && has(&r, "often") && !has(&r, "hot"));
        assert_eq!(r.store.auto_download_usage(), 1200);
    }

    #[test]
    fn a_clearly_more_played_song_replaces_the_least_played_once_it_is_complete() {
        let r = rig();
        // Exactly full: two songs of 600 B in a quota of 1200 B.
        r.store.set(AUTO_QUOTA_KEY, &1200u64).unwrap();
        r.store.set(AUTO_LIKED_KEY, &true).unwrap();
        r.store.set(AUTO_FREQUENT_KEY, &true).unwrap();
        finished(&r, "often", true, 600, 5);
        finished(&r, "never", true, 600, 0);
        // Fifty liked songs nobody plays, with known sizes: none of them may start.
        for i in 0..50 {
            let t = track(&format!("liked{i:02}"));
            r.store.like(&t).unwrap();
            r.store.auto_size_learn(&t, "best", 600).unwrap();
        }
        r.drain();
        assert_eq!(r.calls(), 0);
        assert!(has(&r, "often") && has(&r, "never"));
        // One play more than the worst is still not enough (the margin).
        r.store.record_play(&track("liked07"), now()).unwrap();
        r.drain();
        assert_eq!(r.calls(), 0);
        // A song played three times beats the worst by the margin: it is downloaded, and only
        // then the worst one makes room; the other keeps its place.
        r.store.auto_size_learn(&track("hot"), "best", 600).unwrap();
        play(&r, "hot", 3);
        r.serve("hot", 600, true);
        r.drain();
        assert!(has(&r, "hot") && has(&r, "often") && !has(&r, "never"));
        assert_eq!(
            r.store.download_get("fake", "hot").unwrap().state,
            DownloadState::Done
        );
        assert!(r.store.auto_download_usage() <= 1200);
        // And it settles: more rounds change nothing.
        let calls = r.calls();
        let _ = r.removed_events();
        for _ in 0..10 {
            r.drain();
        }
        assert_eq!(r.calls(), calls);
        assert_eq!(r.removed_events(), 0);
    }

    #[test]
    fn eviction_spares_open_files_manual_downloads_and_deletes_the_file_first() {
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
        r.inner.enforce_auto_quota();
        assert!(has(&r, "open"), "an open file is never evicted");
        assert!(r.store.audio_cache_get(&stem("open")).is_some());
        assert!(!has(&r, "mid"));
        assert!(r.store.audio_cache_get(&stem("mid")).is_none());
        assert!(has(&r, "top"));
        assert!(has(&r, "manual"));
        assert!(r.store.audio_cache_get(&stem("manual")).unwrap().pinned);
        // N7: a file opened after the plan was made is not evicted, and its row stays with it
        // (the database never lists a file that is gone, nor drops one that is still there).
        let row = r.store.download_get("fake", "top").unwrap();
        let held = r
            .inner
            .media
            .audio_cache()
            .entry(&CacheKey::new("fake", "top", "m4a"));
        assert!(!r.inner.evict(&row));
        assert!(has(&r, "top"));
        assert!(r.store.audio_cache_get(&stem("top")).is_some());
        drop(held);
        drop(entry);
        // Released and over the quota again: the least played goes, never "manual".
        finished(&r, "extra", true, 600, 1);
        r.inner.enforce_auto_quota();
        assert!(!has(&r, "open") && has(&r, "extra") && has(&r, "top") && has(&r, "manual"));
    }

    #[test]
    fn an_automatic_failure_leaves_no_failed_row_and_rests_the_queue() {
        let r = rig();
        r.store.set(AUTO_LIKED_KEY, &true).unwrap();
        for i in 0..5 {
            let t = track(&format!("l{i}"));
            r.store.like(&t).unwrap();
            r.store.auto_size_learn(&t, "best", 10).unwrap();
        }
        r.drain();
        // 1 try + 3 retries, then the row is gone: no red "failed" entry for the user.
        assert_eq!(r.calls(), 4);
        assert!(r.store.downloads_list().unwrap().is_empty());
        assert!(r.inner.auto_paused());
        // The next four candidates are not tried while the queue rests.
        r.drain();
        assert!(r.store.downloads_list().unwrap().is_empty());
        assert_eq!(r.calls(), 4);
    }

    #[test]
    fn a_full_disk_removes_the_automatic_row_and_pauses_background_downloads() {
        let r = rig();
        r.store.set(AUTO_LIKED_KEY, &true).unwrap();
        for id in ["a", "b"] {
            r.store.like(&track(id)).unwrap();
            r.store.auto_size_learn(&track(id), "best", 10).unwrap();
        }
        r.store.auto_download_enqueue(&track("a")).unwrap();
        r.store.download_claim_network(true).unwrap();
        r.inner.fail_auto(&track("a"), MSG_DISK_FULL);
        assert!(!has(&r, "a"));
        assert!(r.inner.auto_paused() && r.inner.disk_paused());
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        assert!(!r.inner.reconcile_auto());
        assert!(r.store.downloads_list().unwrap().is_empty());
        // The pause ends: the next scan picks up again.
        *r.inner.disk_pause_until.lock().unwrap() = Some(Instant::now() - Duration::from_secs(1));
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        assert!(r.inner.reconcile_auto());
        // A song that cannot be downloaded at all stays out until it is played again.
        r.inner.fail_auto(&track("a"), MSG_UNAVAILABLE);
        assert!(!r.store.auto_download_enqueue(&track("a")).unwrap());
    }

    #[test]
    fn songs_of_a_followed_list_wait_while_the_disk_is_full() {
        // N2: a followed list's songs are ordinary downloads (no quota) but rest with the
        // automatic ones when the disk is full, instead of failing one after another.
        let r = rig();
        let n = r.store.create_playlist("Liste", None).unwrap();
        r.store.set_playlist_auto_download(n, true).unwrap();
        let songs: Vec<Track> = (0..20).map(|i| track(&format!("s{i:02}"))).collect();
        r.store.add_to_playlist(n, &songs).unwrap();
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        r.inner.reconcile_auto();
        let row = r.store.download_get("fake", "s00").unwrap();
        assert!(row.followed && !row.automatic);
        // The first one hits a full disk: it goes back to the queue and the list rests.
        let c = r.store.download_claim(false, true).unwrap();
        let job = Job::new(track_key(&c.track), c.run, false);
        settle(&r.inner, &c.track, &job, Attempt::Fail(MSG_DISK_FULL));
        assert!(r.inner.disk_paused());
        assert_eq!(
            r.store.download_get("fake", &c.track.id).unwrap().state,
            DownloadState::Queued
        );
        // While paused no worker round starts any of them: not one request.
        r.drain();
        assert_eq!(r.calls(), 0);
        assert!(
            r.store
                .downloads_list()
                .unwrap()
                .iter()
                .all(|d| d.state == DownloadState::Queued)
        );
        // The user's own download still runs (and fails visibly on its own).
        r.store.download_enqueue(&track("mine")).unwrap();
        r.drain();
        assert_eq!(r.calls(), 4);
        assert_eq!(
            r.store.download_get("fake", "mine").unwrap().state,
            DownloadState::Failed
        );
    }

    #[test]
    fn a_stale_job_never_reports_on_a_song_queued_again() {
        // N8: the song was removed and queued again (a new run) while the old job wound down;
        // the old job's failure must not touch the new row.
        let r = rig();
        r.store.set(AUTO_LIKED_KEY, &true).unwrap();
        r.store.like(&track("x")).unwrap();
        assert!(r.store.auto_download_enqueue(&track("x")).unwrap());
        let old = r.store.download_claim(true, true).unwrap();
        let old_job = Job::new(track_key(&old.track), old.run, true);
        // The user downloads it himself meanwhile, then removes it and queues it again.
        r.store.download_enqueue(&track("x")).unwrap();
        r.store.download_remove("fake", "x").unwrap();
        r.store.download_enqueue(&track("x")).unwrap();
        let new = r.store.download_claim(true, true).unwrap();
        assert_ne!(new.run, old.run);
        settle(&r.inner, &old.track, &old_job, Attempt::Fail(MSG_NETWORK));
        let row = r.store.download_get("fake", "x").unwrap();
        assert_eq!(row.state, DownloadState::Downloading);
        assert!(!row.automatic);
        assert!(!r.inner.auto_paused());
        // An automatic job whose row became the user's meanwhile reports as the user's: a
        // visible failure, not a row stuck in "downloading".
        r.store.like(&track("y")).unwrap();
        r.store.auto_download_enqueue(&track("y")).unwrap();
        let c = loop {
            let c = r.store.download_claim(true, true).unwrap();
            if c.track.id == "y" {
                break c;
            }
        };
        let job = Job::new(track_key(&c.track), c.run, true);
        r.store.download_enqueue(&track("y")).unwrap();
        settle(&r.inner, &c.track, &job, Attempt::Fail(MSG_NETWORK));
        let row = r.store.download_get("fake", "y").unwrap();
        assert_eq!(row.state, DownloadState::Failed);
        assert!(!row.automatic);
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

    /// M3: the repair of an automatic or followed file is a background download: it waits for
    /// free disk space and for the disk-full rest; the user's own repair does not.
    #[test]
    fn background_repairs_wait_for_disk_space_but_a_manual_repair_does_not() {
        let r = rig();
        finished(&r, "auto", true, 10, 0);
        finished(&r, "mine", false, 10, 0);
        let n = r.store.create_playlist("Liste", None).unwrap();
        r.store.set_playlist_auto_download(n, true).unwrap();
        r.store.add_to_playlist(n, &[track("fol")]).unwrap();
        // The followed song is queued by the reconcile pass; the disk floor keeps it unstarted.
        r.inner.min_free.store(u64::MAX, Ordering::SeqCst);
        r.drain();
        assert!(r.store.download_get("fake", "fol").unwrap().followed);
        let stem = stem("fol");
        r.store
            .audio_cache_register(&stem, "fake", "fol", "m4a", 10, None)
            .unwrap();
        r.store.audio_cache_complete(&stem, 10).unwrap();
        assert!(r.store.download_finish("fake", "fol", &stem, 10).unwrap());
        let queue = |ids: &[&str]| {
            let mut q = r.inner.repairs.lock().unwrap();
            q.clear();
            for id in ids {
                q.push_back(track(id));
            }
        };
        // Below the free-space floor: only the manual repair is taken; the others stay queued.
        queue(&["auto", "fol", "mine"]);
        assert_eq!(r.inner.take_repair().map(|t| t.id), Some("mine".into()));
        assert!(r.inner.take_repair().is_none());
        assert_eq!(r.inner.repairs.lock().unwrap().len(), 2);
        // Room again, but the disk was just reported full: they still wait.
        r.inner.min_free.store(0, Ordering::SeqCst);
        *r.inner.disk_pause_until.lock().unwrap() = Some(Instant::now() + Duration::from_secs(60));
        assert!(r.inner.take_repair().is_none());
        assert_eq!(r.inner.repairs.lock().unwrap().len(), 2);
        // The rest is over: they go in queue order.
        *r.inner.disk_pause_until.lock().unwrap() = None;
        assert_eq!(r.inner.take_repair().map(|t| t.id), Some("auto".into()));
        assert_eq!(r.inner.take_repair().map(|t| t.id), Some("fol".into()));
    }

    /// Y7: a background repair stopped by the second disk check is kept and runs once, when the
    /// disk has room again; a manual repair never waits for the disk.
    #[test]
    fn a_background_repair_stopped_by_the_second_disk_check_is_kept_and_runs_when_space_returns() {
        let r = rig();
        finished(&r, "auto", true, 10, 0);
        finished(&r, "mine", false, 10, 0);
        r.serve("auto", 4096, true);
        r.serve("mine", 4096, true);
        let queue = |id: &str| r.inner.repairs.lock().unwrap().push_back(track(id));
        queue("auto");
        let t = r.inner.take_repair().expect("room: the repair starts");
        // The disk fills while the stream is resolved: the second check stops it.
        r.inner.min_free.store(u64::MAX, Ordering::SeqCst);
        let job = Job::new(track_key(&t), 0, false);
        let finished_ok = run_repair(&r.inner, &r.rt, &t, &job);
        assert!(!finished_ok);
        assert!(requeue_repair(
            job.reason.load(Ordering::SeqCst),
            finished_ok
        ));
        // The worker puts it back at the front; it waits while there is no room ...
        r.inner.repairs.lock().unwrap().push_front(t.clone());
        assert!(r.inner.take_repair().is_none());
        assert_eq!(r.inner.repairs.lock().unwrap().len(), 1);
        // ... a manual repair queued behind it does not wait ...
        queue("mine");
        assert_eq!(r.inner.take_repair().map(|t| t.id), Some("mine".into()));
        // ... and when the space returns it is taken, once.
        r.inner.min_free.store(0, Ordering::SeqCst);
        assert_eq!(r.inner.take_repair().map(|t| t.id), Some("auto".into()));
        assert!(r.inner.take_repair().is_none());
    }

    #[test]
    fn the_network_is_cached_per_chunk_but_a_reported_change_is_seen_at_once() {
        let r = rig();
        crate::network::TEST_METERED.with(|m| m.set(Some(true)));
        *r.inner.net_cache.lock().unwrap() = None;
        assert!(!r.inner.network_allowed(true));
        // The answer changed, the cached one is still used (read per chunk by the downloader).
        crate::network::TEST_METERED.with(|m| m.set(Some(false)));
        assert!(!r.inner.network_allowed(true));
        // N15: the platform reports the change: the cache is forgotten, a scan is due and the
        // waiting workers are woken.
        listen_network(&r.inner);
        r.inner.scan_dirty.store(false, Ordering::SeqCst);
        *r.inner.wake_flag.lock().unwrap() = false;
        crate::network::notify_changed();
        assert!(r.inner.network_allowed(true));
        assert!(r.inner.scan_dirty.load(Ordering::SeqCst));
        assert!(*r.inner.wake_flag.lock().unwrap());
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
        assert!(
            r.store
                .auto_download_candidates("fake", 50)
                .unwrap()
                .is_empty()
        );
        assert_eq!(r.removed_events(), 5);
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
        assert!(row.followed);
        // The user removes it: no automatic source brings it back (N6).
        dm.remove(&track("c"));
        r.store.set(AUTO_FREQUENT_KEY, &true).unwrap();
        play(&r, "c", 9);
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        r.inner.reconcile_auto();
        assert!(r.store.download_get("fake", "c").is_none());
        // Removing the playlist's download turns the follow-up off.
        dm.remove_collection(CollectionKind::Playlist, &format!("local:{n}"));
        assert!(!r.store.playlist_auto_download(n));
        r.store.add_to_playlist(n, &[track("d")]).unwrap();
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        r.inner.reconcile_auto();
        assert!(r.store.download_get("fake", "d").is_none());
    }

    #[test]
    fn pausing_everything_stops_the_followed_likes_until_they_are_resumed() {
        let r = rig();
        let dm = DownloadManager {
            inner: r.inner.clone(),
        };
        for i in 0..180 {
            r.store.like(&track(&format!("song{i:03}"))).unwrap();
        }
        r.store
            .download_collection_add(CollectionKind::Liked, "liked", "Beğenilenler", &[])
            .unwrap();
        let scan = || {
            r.inner.scan_dirty.store(true, Ordering::SeqCst);
            r.inner.reconcile_auto();
        };
        let count = |state: DownloadState| {
            let rows = r.store.downloads_list().unwrap();
            rows.iter().filter(|d| d.state == state).count()
        };
        scan();
        assert_eq!(count(DownloadState::Queued), 50);
        dm.pause(None);
        r.drain();
        assert_eq!(
            (
                count(DownloadState::Queued),
                count(DownloadState::Paused),
                r.calls()
            ),
            (0, 50, 0),
            "nothing new is queued behind a paused portion"
        );
        // The songs that were done before leave no room either.
        dm.resume(None);
        let done = |id: &str| {
            r.store
                .download_set_state("fake", id, DownloadState::Done, None)
                .unwrap();
        };
        for i in 0..20 {
            done(&format!("song{i:03}"));
        }
        dm.pause(None);
        r.drain();
        assert_eq!(count(DownloadState::Queued), 0);
        assert_eq!(count(DownloadState::Paused), 30);
        // One song resumed by itself: only that one.
        dm.resume(Some(&track("song030")));
        scan();
        assert_eq!(count(DownloadState::Queued), 1);
        // Everything resumed: the list goes on.
        dm.resume(None);
        scan();
        assert_eq!(count(DownloadState::Queued), 50);
        // One song paused by itself holds its own place only.
        dm.pause(Some(&track("song040")));
        done("song041");
        scan();
        assert_eq!(count(DownloadState::Queued), 49);
        assert_eq!(count(DownloadState::Paused), 1);
    }

    fn song(n: usize) -> Track {
        Track {
            provider: YTMUSIC.into(),
            duration_ms: Some(1000),
            ..track(&format!("song{n:07}"))
        }
    }

    /// The phone reads a paired computer's likes.
    fn computer_likes(r: &Rig, songs: std::ops::Range<usize>) {
        let host = "11111111-1111-4111-8111-111111111111";
        r.store
            .lan_host_put(&flowy_store::LanHostRecord {
                host_id: host.into(),
                label: "PC".into(),
                address: "127.0.0.1".into(),
                port: 1,
                fingerprint: "f".into(),
                device_id: "d".into(),
                paired_at: 1,
                active_snapshot: None,
                catalog_revision: 0,
                refreshed_at: None,
                stale: false,
            })
            .unwrap();
        let snap = r.store.lan_mirror_begin(host).unwrap();
        for n in songs {
            let entry = flowy_store::LanEntry::Ref {
                provider: YTMUSIC.into(),
                id: song(n).id,
                title: "t".into(),
                artists: vec![],
                album: None,
                duration_ms: Some(1000),
            };
            r.store
                .lan_mirror_put_like(
                    host,
                    snap,
                    n as i64,
                    &serde_json::to_string(&entry).unwrap(),
                )
                .unwrap();
        }
        r.store.lan_mirror_activate(host, snap, 1, "d").unwrap();
    }

    /// A phone whose own likes are all downloaded and followed; the computer's are to come.
    fn phone_of_a_computer() -> (Rig, DownloadManager) {
        let store = Store::open_in_memory().unwrap().with_phone(true);
        let r = rig_with(store, YTMUSIC);
        r.store.set(AUTO_QUOTA_KEY, &160_000u64).unwrap(); // ten songs
        r.serve("*", 16_000, true);
        r.store
            .download_collection_add(CollectionKind::Liked, "liked", "Beğenilenler", &[])
            .unwrap();
        computer_likes(&r, 0..30);
        let dm = DownloadManager {
            inner: r.inner.clone(),
        };
        (r, dm)
    }

    fn states(r: &Rig) -> Vec<DownloadState> {
        let rows = r.store.downloads_list().unwrap();
        rows.iter().map(|d| d.state).collect()
    }

    #[test]
    fn pausing_everything_stops_a_computers_likes_until_they_are_resumed() {
        // Waiting, running, and paused by its own list: each time nothing else starts, a restart
        // changes nothing, and "resume all" goes on with it.
        for case in ["waiting", "running", "by itself"] {
            let (r, dm) = phone_of_a_computer();
            r.inner.scan_dirty.store(true, Ordering::SeqCst);
            assert!(r.inner.reconcile_auto());
            let first = r.store.downloads_list().unwrap()[0].track.clone();
            match case {
                "running" => {
                    let claim = r.store.download_claim(true, true).unwrap();
                    let job = Job::new(track_key(&claim.track), claim.run, true);
                    let running = r.inner.running.lock();
                    running.unwrap().insert(job.key.clone(), job.clone());
                    dm.pause(None);
                    assert_eq!(job.reason.load(Ordering::SeqCst), STOP_PAUSE);
                    // The app ends before the job could write that down.
                }
                "waiting" => dm.pause(None),
                _ => dm.pause(Some(&first)),
            }
            let again = rig_with(r.store.clone(), YTMUSIC);
            again.serve("*", 16_000, true);
            again.drain();
            assert_eq!(states(&again), [DownloadState::Paused], "{case}");
            assert_eq!(again.calls(), 0, "{case}");
            DownloadManager {
                inner: again.inner.clone(),
            }
            .resume(None);
            again.drain();
            assert_eq!(states(&again), [DownloadState::Done; 10], "{case}");
        }
    }

    #[test]
    fn a_paused_song_that_is_removed_does_not_stop_the_others_for_good() {
        let (r, dm) = phone_of_a_computer();
        r.inner.scan_dirty.store(true, Ordering::SeqCst);
        assert!(r.inner.reconcile_auto());
        dm.pause(None);
        dm.remove(&r.store.downloads_list().unwrap()[0].track);
        r.drain();
        assert_eq!(states(&r), [DownloadState::Done; 10]);
    }

    #[test]
    fn a_followed_remote_list_waits_while_everything_is_paused() {
        let r = rig();
        let dm = DownloadManager {
            inner: r.inner.clone(),
        };
        let list = |n: usize| -> Vec<Track> { (0..n).map(|i| track(&format!("r{i}"))).collect() };
        dm.download_collection(CollectionKind::Playlist, "PLremote", "Uzak", &list(2));
        dm.pause(None);
        dm.sync_collection(CollectionKind::Playlist, "PLremote", &list(3), true);
        assert_eq!(states(&r), [DownloadState::Paused; 2]);
        dm.resume(None);
        dm.sync_collection(CollectionKind::Playlist, "PLremote", &list(3), true);
        assert_eq!(states(&r), [DownloadState::Queued; 3]);
    }

    #[test]
    fn removing_the_liked_list_keeps_what_another_source_brought() {
        let (r, dm) = phone_of_a_computer();
        r.store.set(AUTO_FREQUENT_KEY, &true).unwrap();
        for i in 0..3 {
            r.store.record_play(&song(7), now() - i).unwrap();
        }
        r.drain();
        assert_eq!(states(&r), [DownloadState::Done; 10]);
        // Not played often any more (or the source is off): the file is still not the list's.
        r.store.set(AUTO_FREQUENT_KEY, &false).unwrap();
        dm.remove_collection(CollectionKind::Liked, "liked");
        let left = r.store.downloads_list().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].track.id, song(7).id);
    }

    #[test]
    fn a_computers_library_comes_to_a_followed_phone_within_the_quota_only() {
        // 40 likes downloaded and followed long before; then the phone shows the 4000 of a
        // computer. They must not fill it.
        let store = Store::open_in_memory().unwrap().with_phone(true);
        let r = rig_with(store, YTMUSIC);
        r.store.set(AUTO_QUOTA_KEY, &160_000u64).unwrap(); // ten songs
        r.serve("*", 16_000, true);
        let own: Vec<Track> = (0..40).map(song).collect();
        for t in &own {
            r.store.like(t).unwrap();
        }
        r.store
            .download_collection_add(CollectionKind::Liked, "liked", "Beğenilenler", &own)
            .unwrap();
        computer_likes(&r, 20..4020);
        let work = || {
            for _ in 0..4100 {
                r.inner.scan_dirty.store(true, Ordering::SeqCst);
                if !work_once(&r.inner, &r.rt) {
                    return;
                }
            }
            panic!("the computer's library is downloaded without an end");
        };
        let rows = |automatic: bool| {
            let rows = r.store.downloads_list().unwrap();
            assert!(
                rows.iter().all(|d| d.state == DownloadState::Done),
                "a full quota is no failure and leaves nothing waiting"
            );
            rows.iter().filter(|d| d.automatic == automatic).count()
        };
        work();
        assert_eq!((rows(false), rows(true)), (40, 10));
        assert_eq!(r.store.auto_download_usage(), 160_000);
        assert_eq!(r.calls(), 50);
        // The phone's own new like is not held back by the full quota.
        r.store.like(&song(9000)).unwrap();
        work();
        assert_eq!((rows(false), rows(true)), (41, 10));
        // More quota, more songs.
        r.store.set(AUTO_QUOTA_KEY, &192_000u64).unwrap();
        work();
        assert_eq!((rows(false), rows(true)), (41, 12));
        // Without the downloaded list its songs go, whoever liked them.
        let dm = DownloadManager {
            inner: r.inner.clone(),
        };
        dm.remove_collection(CollectionKind::Liked, "liked");
        work();
        assert_eq!((rows(false), rows(true)), (0, 0));
    }

    #[test]
    fn a_followed_remote_list_gains_songs_without_its_page() {
        // N3 (core side): the app reads a followed YouTube Music or computer list in the
        // background and hands its songs over; the new ones are queued, a complete read drops
        // members that left.
        let r = rig();
        let dm = DownloadManager {
            inner: r.inner.clone(),
        };
        dm.download_collection(
            CollectionKind::Playlist,
            "PLremote",
            "Uzak",
            &[track("r1"), track("r2")],
        );
        assert_eq!(
            r.store.download_collections_followed_elsewhere().unwrap(),
            [(
                CollectionKind::Playlist,
                "PLremote".to_string(),
                "Uzak".to_string()
            )]
        );
        dm.sync_collection(
            CollectionKind::Playlist,
            "PLremote",
            &[track("r2"), track("r3")],
            true,
        );
        assert!(
            r.store
                .download_get("fake", "r3")
                .is_some_and(|d| d.followed)
        );
        let members: Vec<_> = r
            .store
            .download_memberships()
            .unwrap()
            .into_iter()
            .map(|m| m.3)
            .collect();
        assert_eq!(members, ["r2", "r3"]);
    }

    // ---- third review round ------------------------------------------------------------

    #[test]
    fn a_top_that_never_fits_does_not_hide_a_song_that_does() {
        // Y1: thirty songs above it are each larger than the quota; the one that fits is found
        // on a later page.
        let r = rig();
        r.store.set(AUTO_QUOTA_KEY, &10_000u64).unwrap();
        r.store.set(AUTO_FREQUENT_KEY, &true).unwrap();
        for i in 0..30 {
            let t = track(&format!("big{i:02}"));
            r.store.auto_size_learn(&t, "best", 50_000).unwrap();
            play(&r, &t.id, 9);
        }
        r.store
            .auto_size_learn(&track("fits"), "best", 600)
            .unwrap();
        play(&r, "fits", 3);
        r.serve("fits", 600, true);
        r.drain();
        assert_eq!(r.calls(), 1, "only the song that fits is asked for");
        assert_eq!(
            r.store.download_get("fake", "fits").map(|d| d.state),
            Some(DownloadState::Done)
        );
    }

    #[test]
    fn removing_a_collection_does_not_ban_its_songs() {
        // Y2: only a song the user removes by itself is kept out of automatic sources.
        let r = rig();
        let dm = DownloadManager {
            inner: r.inner.clone(),
        };
        dm.download_collection(
            CollectionKind::Album,
            "MPREb",
            "Albüm",
            &[track("a1"), track("a2")],
        );
        dm.remove_collection(CollectionKind::Album, "MPREb");
        assert!(!has(&r, "a1"));
        assert!(!r.store.download_removed_by_user("fake", "a1"));
        r.store.set(AUTO_FREQUENT_KEY, &true).unwrap();
        play(&r, "a1", 3);
        assert!(
            r.store
                .auto_download_candidates("fake", 10)
                .unwrap()
                .iter()
                .any(|c| c.track.id == "a1")
        );
        // A single removal still marks it.
        dm.download_collection(CollectionKind::Album, "MPREb", "Albüm", &[track("a2")]);
        dm.remove(&track("a2"));
        assert!(r.store.download_removed_by_user("fake", "a2"));
    }

    #[test]
    fn background_downloads_wait_while_the_disk_is_nearly_full() {
        // N2 / Y3: below the free-space floor no followed or automatic song starts; the user's
        // own download does.
        let r = rig();
        r.inner.min_free.store(u64::MAX, Ordering::SeqCst);
        let n = r.store.create_playlist("Liste", None).unwrap();
        r.store.set_playlist_auto_download(n, true).unwrap();
        r.store
            .add_to_playlist(n, &[track("f1"), track("f2")])
            .unwrap();
        r.store.set(AUTO_LIKED_KEY, &true).unwrap();
        r.store.like(&track("l1")).unwrap();
        r.store.auto_size_learn(&track("l1"), "best", 10).unwrap();
        r.drain();
        assert_eq!(r.calls(), 0, "nothing in the background starts");
        assert!(
            r.store
                .download_get("fake", "f1")
                .is_some_and(|d| d.followed)
        );
        r.store.download_enqueue(&track("mine")).unwrap();
        r.drain();
        assert_eq!(r.calls(), 4, "the user's own download is not held");
        // Room again: the followed songs start.
        r.inner.min_free.store(0, Ordering::SeqCst);
        r.drain();
        assert!(r.calls() > 4);
        assert!(
            r.store
                .download_get("fake", "f1")
                .is_some_and(|d| d.state == DownloadState::Failed)
        );
        // The real check answers for a real folder.
        assert!(crate::disk::free_bytes(r._dir.path()).is_some());
    }

    #[test]
    fn an_empty_complete_read_drops_no_member() {
        // Y4: an album page that came back without tracks is not "the album is empty now".
        let r = rig();
        let dm = DownloadManager {
            inner: r.inner.clone(),
        };
        dm.download_collection(
            CollectionKind::Album,
            "MPREb",
            "Albüm",
            &[track("a1"), track("a2")],
        );
        dm.sync_collection(CollectionKind::Album, "MPREb", &[], true);
        assert_eq!(r.store.download_memberships().unwrap().len(), 2);
    }

    #[test]
    fn a_victim_opened_after_the_plan_keeps_every_song_in_place() {
        // Y5: the planned victim started playing while the new song downloaded: no song is
        // evicted for room that cannot be made; the new one goes.
        let r = rig();
        r.store.set(AUTO_QUOTA_KEY, &1200u64).unwrap();
        finished(&r, "never", true, 600, 0);
        finished(&r, "often", true, 600, 5);
        finished(&r, "hot", true, 600, 3);
        let held = r
            .inner
            .media
            .audio_cache()
            .entry(&CacheKey::new("fake", "never", "m4a"));
        r.inner.settle_auto(&track("hot"), 600);
        assert!(has(&r, "never") && has(&r, "often") && !has(&r, "hot"));
        drop(held);
        // Not open: the victim goes and the new song stays.
        finished(&r, "hot", true, 600, 0);
        r.inner.settle_auto(&track("hot"), 600);
        assert!(!has(&r, "never") && has(&r, "often") && has(&r, "hot"));
    }

    #[test]
    fn the_quota_is_not_enforced_while_an_automatic_song_is_finishing() {
        // Y6: its own settling decides; an older song of the same rank is not evicted first.
        let r = rig();
        r.store.set(AUTO_QUOTA_KEY, &1200u64).unwrap();
        finished(&r, "old", true, 600, 0);
        finished(&r, "older", true, 600, 0);
        finished(&r, "new", true, 600, 0);
        *r.inner.auto_running.lock().unwrap() = Some(track_key(&track("new")));
        r.inner.enforce_auto_quota();
        assert!(has(&r, "old") && has(&r, "older") && has(&r, "new"));
        r.inner.settle_auto(&track("new"), 600);
        assert!(has(&r, "old") && has(&r, "older") && !has(&r, "new"));
    }

    #[test]
    fn a_refused_song_keeps_the_copy_it_had_in_the_cache() {
        // Y7: only an unfinished download file is dropped, never a complete cached copy.
        let r = rig();
        let stem = stem("x");
        r.store
            .audio_cache_register(&stem, "fake", "x", "m4a", 10, None)
            .unwrap();
        r.store.audio_cache_complete(&stem, 10).unwrap();
        let part = CacheKey::new("fake", "y", "m4a").stem();
        r.store
            .audio_cache_register(&part, "fake", "y", "m4a", 10, None)
            .unwrap();
        drop_partial(&r.inner, &track("x"));
        drop_partial(&r.inner, &track("y"));
        assert!(r.store.audio_cache_get(&stem).is_some());
        assert!(r.store.audio_cache_get(&part).is_none());
    }

    #[test]
    fn a_row_with_an_id_this_version_refuses_is_never_fetched() {
        // Y10: a row an older version queued is checked again when it is taken.
        let r = rig();
        r.store.download_enqueue(&track("a b")).unwrap();
        r.drain();
        assert_eq!(r.calls(), 0);
        assert_eq!(
            r.store.download_get("fake", "a b").map(|d| d.state),
            Some(DownloadState::Failed)
        );
    }
}
