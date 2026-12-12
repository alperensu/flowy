//! Audio cache bookkeeping: connects the disk cache (`flowy_audio::AudioCache`) with its index
//! in the store, applies the size cap and answers "is this track playable offline?".

use std::path::PathBuf;
use std::sync::{Arc, OnceLock, Weak};

use flowy_audio::cache::{AudioCache, CacheKey, CacheListener};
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

struct IndexListener {
    store: Store,
    cache: OnceLock<Weak<AudioCache>>,
}

impl CacheListener for IndexListener {
    fn created(&self, key: &CacheKey, total: u64, loudness_db: Option<f32>) {
        let _ = self.store.audio_cache_register(
            &key.stem(),
            &key.provider,
            &key.track_id,
            &key.format,
            total,
            loudness_db,
        );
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
    }
}

fn max_bytes(store: &Store) -> u64 {
    store
        .get::<u64>(CACHE_MAX_BYTES_KEY)
        .unwrap_or(CACHE_MAX_BYTES_DEFAULT)
}

/// Deletes the least valuable unpinned files until the cap holds.
fn evict(store: &Store, cache: &AudioCache) {
    let keep = cache.active_stems();
    for stem in store.audio_cache_evict_plan(max_bytes(store), &keep) {
        if cache.remove(&stem) {
            let _ = store.audio_cache_remove(&stem);
        }
    }
}

/// Owns the disk cache and its index.
pub struct MediaCache {
    store: Store,
    cache: Arc<AudioCache>,
}

impl MediaCache {
    /// Opens the cache directory (e.g. `%LOCALAPPDATA%\Flowy\audio-cache`), reconciles the
    /// index with the files on disk and applies the size cap.
    pub fn open(dir: PathBuf, store: Store) -> std::io::Result<Arc<MediaCache>> {
        let listener = Arc::new(IndexListener {
            store: store.clone(),
            cache: OnceLock::new(),
        });
        let cache = AudioCache::open(dir, listener.clone())?;
        let _ = listener.cache.set(Arc::downgrade(&cache));
        let m = Arc::new(MediaCache { store, cache });
        m.reconcile();
        evict(&m.store, &m.cache);
        Ok(m)
    }

    pub fn audio_cache(&self) -> Arc<AudioCache> {
        self.cache.clone()
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Repairs what a crash may leave: files without a row are deleted, rows without a file
    /// are dropped (a finished download whose file vanished is queued again), and a file
    /// finished just before the crash is marked complete.
    fn reconcile(&self) {
        let files = self.cache.disk_files();
        let rows = self.store.audio_cache_all().unwrap_or_default();
        for f in &files {
            match rows.iter().find(|r| r.stem == f.stem) {
                None => {
                    self.cache.remove(&f.stem);
                }
                Some(r) if f.complete && !r.complete => {
                    let _ = self.store.audio_cache_complete(&f.stem, f.bytes);
                }
                _ => {}
            }
        }
        for r in rows {
            let on_disk = files
                .iter()
                .any(|f| f.stem == r.stem && (f.complete || !r.complete));
            if on_disk {
                continue;
            }
            let _ = self.store.audio_cache_remove(&r.stem);
            if let Some(d) = self.store.download_get(&r.provider, &r.track_id)
                && d.state == DownloadState::Done
                && d.stem.as_deref() == Some(r.stem.as_str())
            {
                let _ = self.store.download_set_state(
                    &r.provider,
                    &r.track_id,
                    DownloadState::Queued,
                    None,
                );
            }
        }
    }

    /// The complete cached file of `t`, if any (checked on disk, not only in the index).
    pub fn lookup(&self, t: &Track) -> Option<CacheHit> {
        let row = self.store.audio_cache_find(&t.provider, &t.id)?;
        let key = CacheKey::new(&row.provider, &row.track_id, &row.format);
        if self.cache.complete_len(&row.stem) != Some(row.bytes) {
            if self.cache.remove(&row.stem) {
                let _ = self.store.audio_cache_remove(&row.stem);
            }
            return None;
        }
        Some(CacheHit {
            key,
            bytes: row.bytes,
            loudness_db: row.loudness_db,
        })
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
