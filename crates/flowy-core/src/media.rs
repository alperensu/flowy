//! Audio cache bookkeeping: connects the disk cache (`flowy_audio::AudioCache`) with its index
//! in the store, applies the size cap and answers "is this track playable offline?".

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use flowy_audio::cache::{AudioCache, CacheKey, CacheListener, FileCheck};
use flowy_plugin_api::{AudioCodec, AudioStream, Track};
use flowy_store::{
    CACHE_MAX_BYTES_DEFAULT, CACHE_MAX_BYTES_KEY, CACHE_PREFETCH_KEY, CacheUsage,
    DOWNLOADS_QUALITY_KEY, DownloadState, Store,
};

/// `cache.prefetch` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefetchMode {
    Off,
    Next,
    Next2,
}

impl PrefetchMode {
    pub fn parse(s: &str) -> PrefetchMode {
        match s {
            "off" => PrefetchMode::Off,
            "next2" => PrefetchMode::Next2,
            _ => PrefetchMode::Next,
        }
    }

    /// How many upcoming tracks are prefetched.
    pub fn count(self) -> usize {
        match self {
            PrefetchMode::Off => 0,
            PrefetchMode::Next => 1,
            PrefetchMode::Next2 => 2,
        }
    }
}

/// `downloads.quality` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadQuality {
    Best,
    Saver,
}

/// A complete cached file of a track.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheHit {
    pub key: CacheKey,
    pub bytes: u64,
    pub loudness_db: Option<f32>,
}

impl CacheHit {
    /// Stream description for the engine; the URL is never used for a complete entry.
    pub fn stream(&self) -> AudioStream {
        AudioStream {
            url: String::new(),
            codec: AudioCodec::Aac,
            bitrate: 0,
            content_length: Some(self.bytes),
            expires_at: None,
            loudness_db: self.loudness_db,
            headers: Vec::new(),
        }
    }
}

/// Called with `(provider, track_id)` after a cache file became complete (played tracks,
/// prefetch and downloads alike).
pub(crate) type CompleteHook = Box<dyn Fn(&str, &str) + Send + Sync>;

struct IndexListener {
    store: Store,
    cache: OnceLock<Weak<AudioCache>>,
    complete_hook: Arc<OnceLock<CompleteHook>>,
}

impl CacheListener for IndexListener {
    fn created(&self, key: &CacheKey, total: u64, loudness_db: Option<f32>) {
        // The full length is reserved in the index as soon as a file starts, so partial files
        // count against the cap and older ones give way now, not only when a file completes.
        let _ = self.store.audio_cache_register(
            &key.stem(),
            &key.provider,
            &key.track_id,
            &key.format,
            total,
            loudness_db,
        );
        if let Some(cache) = self.cache.get().and_then(Weak::upgrade) {
            evict(&self.store, &cache);
        }
    }

    fn completed(&self, key: &CacheKey, total: u64) {
        let stem = key.stem();
        if !self
            .store
            .audio_cache_complete(&stem, total)
            .unwrap_or(false)
        {
            // Registered rows only: an unknown file would never be evicted.
            let _ = self.store.audio_cache_register(
                &stem,
                &key.provider,
                &key.track_id,
                &key.format,
                total,
                None,
            );
            let _ = self.store.audio_cache_complete(&stem, total);
        }
        if let Some(cache) = self.cache.get().and_then(Weak::upgrade) {
            evict(&self.store, &cache);
        }
        if let Some(hook) = self.complete_hook.get() {
            hook(&key.provider, &key.track_id);
        }
    }
}

fn max_bytes(store: &Store) -> u64 {
    store
        .get::<u64>(CACHE_MAX_BYTES_KEY)
        .unwrap_or(CACHE_MAX_BYTES_DEFAULT)
}

/// Abandoned partial files (not open, not pinned, no pending download) kept at most.
pub const MAX_IDLE_PARTIALS: usize = 8;

/// Deletes the least valuable unpinned files until the cap holds (partial files count with
/// their full length), then the least valuable idle partial files beyond
/// [`MAX_IDLE_PARTIALS`].
fn evict(store: &Store, cache: &AudioCache) {
    let keep = cache.active_stems();
    for stem in store.audio_cache_evict_plan(max_bytes(store), &keep) {
        if cache.remove(&stem) {
            let _ = store.audio_cache_remove(&stem);
        }
    }
    let Ok(rows) = store.audio_cache_all() else {
        return;
    };
    let partial: HashSet<&str> = rows
        .iter()
        .filter(|r| !r.complete)
        .map(|r| r.stem.as_str())
        .collect();
    // Evictable stems, least valuable first; open entries are not in the plan's result.
    let idle: Vec<String> = store
        .audio_cache_evict_plan(0, &keep)
        .into_iter()
        .filter(|s| partial.contains(s.as_str()))
        .collect();
    let extra = idle.len().saturating_sub(MAX_IDLE_PARTIALS);
    for stem in idle.into_iter().take(extra) {
        if cache.remove(&stem) {
            let _ = store.audio_cache_remove(&stem);
        }
    }
}

/// Called when a finished download was queued again (its file was lost or corrupt).
pub(crate) type RequeueHook = Box<dyn Fn(&str, &str) + Send + Sync>;

/// Suffix of the format part of the cache key a repair downloads into (a separate file that
/// replaces the pinned one only once it is complete and checked).
pub(crate) const REPAIR_SUFFIX: &str = "~onarim";

/// Owns the disk cache and its index.
pub struct MediaCache {
    store: Store,
    cache: Arc<AudioCache>,
    /// Corrupt complete files that could not be deleted yet (in use): never played from disk
    /// again in this session.
    bad: Mutex<HashSet<String>>,
    /// Files that could not be read (I/O error) after a playback error: played from the
    /// network without the cache for this session, never deleted.
    skipped: Mutex<HashSet<String>>,
    requeue_hook: OnceLock<RequeueHook>,
    /// Asks the download manager to fetch a fresh copy of a pinned file in the background.
    repair_hook: OnceLock<RequeueHook>,
    complete_hook: Arc<OnceLock<CompleteHook>>,
}

impl MediaCache {
    /// Opens the cache directory (e.g. `%LOCALAPPDATA%\Flowy\audio-cache`), reconciles the
    /// index with the files on disk and applies the size cap.
    pub fn open(dir: PathBuf, store: Store) -> std::io::Result<Arc<MediaCache>> {
        let complete_hook = Arc::new(OnceLock::new());
        let listener = Arc::new(IndexListener {
            store: store.clone(),
            cache: OnceLock::new(),
            complete_hook: complete_hook.clone(),
        });
        let cache = AudioCache::open(dir, listener.clone())?;
        let _ = listener.cache.set(Arc::downgrade(&cache));
        let m = Arc::new(MediaCache {
            store,
            cache,
            bad: Mutex::new(HashSet::new()),
            skipped: Mutex::new(HashSet::new()),
            requeue_hook: OnceLock::new(),
            repair_hook: OnceLock::new(),
            complete_hook,
        });
        m.reconcile();
        evict(&m.store, &m.cache);
        Ok(m)
    }

    pub fn audio_cache(&self) -> Arc<AudioCache> {
        self.cache.clone()
    }

    /// Path of the complete cache file of `key` (call after [`MediaCache::lookup`]).
    pub fn complete_file(&self, key: &CacheKey) -> std::path::PathBuf {
        self.cache.complete_path(&key.stem())
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Repairs what a crash may leave: files without a row are deleted, rows without a file
    /// are dropped (a finished download whose file vanished is queued again), a file
    /// finished just before the crash is marked complete and a partial file that already
    /// holds every chunk is finished.
    ///
    /// Runs only on a database file whose index and download list were both read; any error
    /// skips it entirely (an empty or unreadable index must never wipe the cache). A file
    /// that a download points to is never deleted here.
    fn reconcile(&self) {
        if !self.store.is_persistent() {
            return;
        }
        let (Ok(files), Ok(rows), Ok(downloads)) = (
            self.cache.disk_files(),
            self.store.audio_cache_all(),
            self.store.downloads_list(),
        ) else {
            return;
        };
        let downloaded: HashSet<&str> =
            downloads.iter().filter_map(|d| d.stem.as_deref()).collect();
        for f in &files {
            match rows.iter().find(|r| r.stem == f.stem) {
                None if downloaded.contains(f.stem.as_str()) => {}
                None => {
                    self.cache.remove(&f.stem);
                }
                Some(r) if f.complete && !r.complete => {
                    let _ = self.store.audio_cache_complete(&f.stem, f.bytes);
                }
                Some(r) if !f.complete && !r.complete => {
                    // Every chunk arrived but the rename never happened: finish it now.
                    let key = CacheKey::new(&r.provider, &r.track_id, &r.format);
                    self.cache.entry(&key).complete_if_ready();
                }
                _ => {}
            }
        }
        let files: Vec<_> = match self.cache.disk_files() {
            Ok(f) => f,
            Err(_) => return,
        };
        for r in rows {
            let on_disk = files
                .iter()
                .any(|f| f.stem == r.stem && (f.complete || !r.complete));
            if on_disk {
                continue;
            }
            let _ = self.store.audio_cache_remove(&r.stem);
            self.requeue_download(&r.provider, &r.track_id, &r.stem);
        }
    }

    /// Sets what runs when a finished download is queued again (the download manager wakes
    /// up and tells the UI).
    pub(crate) fn set_complete_hook(&self, hook: CompleteHook) {
        let _ = self.complete_hook.set(hook);
    }

    pub(crate) fn set_requeue_hook(&self, hook: RequeueHook) {
        let _ = self.requeue_hook.set(hook);
    }

    pub(crate) fn set_repair_hook(&self, hook: RequeueHook) {
        let _ = self.repair_hook.set(hook);
    }

    fn skip_for_session(&self, stem: &str) {
        self.skipped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(stem.to_string());
    }

    /// A pinned file looks broken: it is kept (and played from the network meanwhile) while a
    /// fresh copy is downloaded to replace it.
    fn repair(&self, provider: &str, track_id: &str, stem: &str) {
        self.skip_for_session(stem);
        if let Some(hook) = self.repair_hook.get() {
            hook(provider, track_id);
        }
    }

    /// Puts a repaired copy (complete file `tmp`, `bytes` long) in place of the pinned file
    /// `target` in one rename. `WouldBlock` while the target is open.
    pub(crate) fn finish_repair(&self, tmp: &str, target: &str, bytes: u64) -> std::io::Result<()> {
        self.cache.replace(tmp, target)?;
        let _ = self.store.audio_cache_complete(target, bytes);
        let _ = self.store.audio_cache_remove(tmp);
        self.skipped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(target);
        self.bad
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(target);
        Ok(())
    }

    /// Drops the old file of a download that was repaired into a different format.
    pub(crate) fn drop_replaced(&self, stem: &str) {
        let _ = self.store.audio_cache_set_pinned(stem, false);
        if self.cache.remove(stem) {
            let _ = self.store.audio_cache_remove(stem);
        } else {
            self.skip_for_session(stem);
        }
    }

    /// Deletes a leftover file (e.g. a failed repair copy) unless it is open.
    pub(crate) fn discard(&self, stem: &str) {
        if self.cache.remove(stem) {
            let _ = self.store.audio_cache_remove(stem);
        }
    }

    /// True while `stem` holds a corrupt file that could not be deleted yet (downloads wait).
    pub(crate) fn bad_still_open(&self, stem: &str) -> bool {
        let mut bad = self.bad.lock().unwrap_or_else(|e| e.into_inner());
        if !bad.contains(stem) {
            return false;
        }
        if self.cache.remove(stem) {
            bad.remove(stem);
            return false;
        }
        true
    }

    /// A finished download whose file is `stem` goes back to the queue.
    fn requeue_download(&self, provider: &str, track_id: &str, stem: &str) {
        if let Some(d) = self.store.download_get(provider, track_id)
            && d.state == DownloadState::Done
            && d.stem.as_deref() == Some(stem)
        {
            let _ = self
                .store
                .download_set_state(provider, track_id, DownloadState::Queued, None);
            if let Some(hook) = self.requeue_hook.get() {
                hook(provider, track_id);
            }
        }
    }

    /// Drops a complete file that cannot be played (wrong size, not an audio container, or the
    /// decoder failed on it): deleted, or kept out of use for this session while it is still
    /// open. A pinned file's download is queued again; its row stays until the new file is in.
    ///
    /// A pinned (downloaded) file is never deleted here: if it is still on disk it is kept and
    /// repaired in the background; only a missing one is downloaded again.
    pub fn invalidate(&self, provider: &str, track_id: &str, stem: &str) {
        let pinned = self.store.audio_cache_get(stem).is_some_and(|r| r.pinned);
        if pinned {
            if self.cache.complete_len(stem).is_some() {
                self.repair(provider, track_id, stem);
            } else {
                self.requeue_download(provider, track_id, stem);
            }
            return;
        }
        if self.cache.remove(stem) {
            let _ = self.store.audio_cache_remove(stem);
        } else {
            self.bad
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(stem.to_string());
        }
    }

    /// False while `stem` holds a corrupt file that is still open: it must then be played and
    /// downloaded without the cache. Retries the deletion first.
    pub fn usable(&self, stem: &str) -> bool {
        if self
            .skipped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(stem)
        {
            return false;
        }
        let mut bad = self.bad.lock().unwrap_or_else(|e| e.into_inner());
        if !bad.contains(stem) {
            return true;
        }
        if self.cache.remove(stem) {
            bad.remove(stem);
            return true;
        }
        false
    }

    /// The complete cached file of `t`, if any (checked on disk, not only in the index: right
    /// size and an audio container header).
    pub fn lookup(&self, t: &Track) -> Option<CacheHit> {
        let row = self.store.audio_cache_find(&t.provider, &t.id)?;
        let key = CacheKey::new(&row.provider, &row.track_id, &row.format);
        if self
            .bad
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&row.stem)
        {
            return None;
        }
        if self.cache.is_linked(&row.stem) {
            // Never deleted or re-downloaded on this basis (a pinned download stays put).
            eprintln!(
                "[uyarı] flowy: önbellek dosyası bir bağlantı, atlanıyor: {}",
                row.stem
            );
            return None;
        }
        if self
            .skipped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&row.stem)
        {
            return None;
        }
        match self.cache.check_complete(&row.stem, row.bytes) {
            FileCheck::Valid => {}
            FileCheck::Corrupt => {
                self.invalidate(&row.provider, &row.track_id, &row.stem);
                return None;
            }
            FileCheck::Unavailable => {
                // Not readable right now: skip it this time, never delete or re-queue.
                eprintln!(
                    "[uyarı] flowy: önbellek dosyası okunamadı, ağdan çalınacak: {}",
                    row.stem
                );
                return None;
            }
        }
        Some(CacheHit {
            key,
            bytes: row.bytes,
            loudness_db: row.loudness_db,
        })
    }

    /// After a playback error on a file served from disk. Only a decode (format) error on a
    /// file that re-checks as corrupt drops an ordinary cached file; an I/O error or a file
    /// that still checks valid is only kept out of use for this session. A pinned file is
    /// never deleted: it is kept and, after a decode error, repaired in the background.
    /// True if the file was dropped.
    pub fn playback_failed(
        &self,
        provider: &str,
        track_id: &str,
        stem: &str,
        io_error: bool,
    ) -> bool {
        let Some(row) = self.store.audio_cache_get(stem) else {
            return false;
        };
        if io_error {
            self.skip_for_session(stem);
            return false;
        }
        let check = self.cache.check_complete(stem, row.bytes);
        if row.pinned {
            if check == FileCheck::Unavailable {
                self.skip_for_session(stem);
            } else {
                self.repair(provider, track_id, stem);
            }
            return false;
        }
        if check == FileCheck::Corrupt {
            self.invalidate(provider, track_id, stem);
            return true;
        }
        self.skip_for_session(stem);
        false
    }

    /// Records a play served from the cache.
    pub fn touch(&self, key: &CacheKey) {
        let _ = self.store.audio_cache_touch(&key.stem());
    }

    /// Played tracks are cached unless `cache.max_bytes` is 0.
    pub fn enabled(&self) -> bool {
        max_bytes(&self.store) > 0
    }

    pub fn prefetch_mode(&self) -> PrefetchMode {
        PrefetchMode::parse(
            &self
                .store
                .get::<String>(CACHE_PREFETCH_KEY)
                .unwrap_or_default(),
        )
    }

    pub fn download_quality(&self) -> DownloadQuality {
        match self.store.get::<String>(DOWNLOADS_QUALITY_KEY).as_deref() {
            Some("saver") => DownloadQuality::Saver,
            _ => DownloadQuality::Best,
        }
    }

    pub fn usage(&self) -> CacheUsage {
        self.store.audio_cache_usage()
    }

    /// Applies the size cap now (e.g. after the setting changed).
    pub fn enforce_limit(&self) {
        evict(&self.store, &self.cache);
    }

    /// Deletes every unpinned cached file (downloads stay).
    pub fn clear(&self) {
        let keep = self.cache.active_stems();
        for stem in self.store.audio_cache_evict_plan(0, &keep) {
            if self.cache.remove(&stem) {
                let _ = self.store.audio_cache_remove(&stem);
            }
        }
        // Metadata of tracks whose cached file never completed goes as well.
        let _ = self.store.audio_cache_tracks_prune();
    }

    /// Deletes the files of a pinned (downloaded) entry for an eviction, unless open: the
    /// check and the deletion are one step against a playback opening it. True when the file
    /// and its index row are gone (the caller then deletes the download row).
    pub(crate) fn evict_file(&self, stem: &str) -> bool {
        if !self.cache.remove(stem) {
            return false;
        }
        let _ = self.store.audio_cache_remove(stem);
        true
    }

    /// Deletes the files of `stem` unless pinned or in use.
    pub(crate) fn drop_file(&self, stem: &str) {
        if self.store.audio_cache_get(stem).is_some_and(|r| r.pinned) {
            return;
        }
        if self.cache.remove(stem) {
            let _ = self.store.audio_cache_remove(stem);
        }
    }
}
