//! On-disk audio cache: one file per (provider, track id, format), filled chunk by chunk.
//!
//! Layout inside the cache directory (names are hashes, never titles):
//! - `<stem>.m4a`  complete file (length verified against the stream's total length);
//! - `<stem>.part` partial file, chunks written at their offsets;
//! - `<stem>.map`  which chunks of the `.part` file are valid (replaced atomically).
//!
//! Crash safety: chunk bytes are written and synced before the map claims them, and the map
//! is replaced with temp file + rename; the finished file is synced, then renamed to `.m4a`.
//! A crash therefore leaves at worst unclaimed bytes, which are fetched again.
//!
//! Only audio bytes are stored. Stream URLs (signed, expiring) never reach the disk.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime};

use flowy_plugin_api::{AudioStream, UrlRewriter};
use sha2::{Digest, Sha256};

use crate::range_reader::{CHUNK, FILL_DELAY_STEPS, MAX_STREAM_LEN, RangeError, Shared};

const MAP_MAGIC: &[u8; 8] = b"FLWYMAP1";
/// Partial files untouched for this long are deleted at startup.
const STALE_PARTIAL: Duration = Duration::from_secs(14 * 24 * 3600);

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Identity of a cached stream. `format` is the provider's format id (YouTube itag).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub provider: String,
    pub track_id: String,
    pub format: String,
}

impl CacheKey {
    pub fn new(provider: &str, track_id: &str, format: &str) -> CacheKey {
        CacheKey {
            provider: provider.to_string(),
            track_id: track_id.to_string(),
            format: format.to_string(),
        }
    }

    /// File name stem: a hash, so ids never become paths.
    pub fn stem(&self) -> String {
        let mut h = Sha256::new();
        for part in [&self.provider, &self.track_id, &self.format] {
            h.update(part.as_bytes());
            h.update([0x1f]);
        }
        h.finalize()[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// Format id of a stream URL: the digits of its `itag` query parameter, else `"0"`.
pub fn format_of(url: &str) -> String {
    let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix("itag="))
        .map(|v| v.chars().take_while(char::is_ascii_digit).take(6).collect())
        .filter(|v: &String| !v.is_empty())
        .unwrap_or_else(|| "0".to_string())
}

/// True for "disk full" errors (Windows ERROR_DISK_FULL / ERROR_HANDLE_DISK_FULL, ENOSPC).
pub fn is_disk_full(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::StorageFull || matches!(e.raw_os_error(), Some(112 | 39 | 28))
}

/// Told about new and finished files (the index lives in the store).
pub trait CacheListener: Send + Sync {
    /// A partial file was created for `key` with the stream's total length.
    fn created(&self, key: &CacheKey, total: u64, loudness_db: Option<f32>);
    /// The file of `key` is complete and verified.
    fn completed(&self, key: &CacheKey, total: u64);
}

/// Listener that does nothing (tests, cache without index).
pub struct NoListener;

impl CacheListener for NoListener {
    fn created(&self, _: &CacheKey, _: u64, _: Option<f32>) {}
    fn completed(&self, _: &CacheKey, _: u64) {}
}

/// A cache file found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskFile {
    pub stem: String,
    pub complete: bool,
    pub bytes: u64,
}

pub struct AudioCache {
    dir: PathBuf,
    listener: Arc<dyn CacheListener>,
    entries: Mutex<HashMap<String, Weak<CacheEntry>>>,
    disk_full: AtomicBool,
}

impl AudioCache {
    /// Creates the directory and removes leftover temp files and stale partials.
    pub fn open(dir: PathBuf, listener: Arc<dyn CacheListener>) -> io::Result<Arc<AudioCache>> {
        std::fs::create_dir_all(&dir)?;
        // A link or junction would send cache writes to another place.
        if is_link(&dir)? {
            return Err(io::Error::other("cache folder is a link"));
        }
        let cache = Arc::new(AudioCache {
            dir,
            listener,
            entries: Mutex::new(HashMap::new()),
            disk_full: AtomicBool::new(false),
        });
        cache.sweep();
        Ok(cache)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path of the complete file of `stem` (it may not exist).
    pub fn complete_path(&self, stem: &str) -> PathBuf {
        self.path(stem, "m4a")
    }

    fn path(&self, stem: &str, ext: &str) -> PathBuf {
        self.dir.join(format!("{stem}.{ext}"))
    }

    fn sweep(&self) {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let now = SystemTime::now();
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            if name.contains(".tmp") {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age > STALE_PARTIAL);
            if let Some(stem) = name.strip_suffix(".part") {
                if old || !self.path(stem, "map").is_file() {
                    let _ = std::fs::remove_file(&path);
                    let _ = std::fs::remove_file(self.path(stem, "map"));
                }
            } else if let Some(stem) = name.strip_suffix(".map")
                && !self.path(stem, "part").is_file()
            {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    /// The (single, shared) entry of `key`. While any handle is alive the files are not evicted.
    pub fn entry(self: &Arc<Self>, key: &CacheKey) -> Arc<CacheEntry> {
        let stem = key.stem();
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = map.get(&stem).and_then(Weak::upgrade) {
            return e;
        }
        map.retain(|_, w| w.strong_count() > 0);
        let e = Arc::new(CacheEntry::load(self.clone(), key.clone(), stem.clone()));
        map.insert(stem, Arc::downgrade(&e));
        e
    }

    /// Length of the complete file of `stem`, if it exists.
    pub fn complete_len(&self, stem: &str) -> Option<u64> {
        let p = self.path(stem, "m4a");
        if is_link(&p).unwrap_or(true) {
            return None;
        }
        std::fs::symlink_metadata(p)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
    }

    /// True if the complete file of `stem` is a junction or symbolic link (or its reparse tag
    /// cannot be read). Such an entry is skipped, never deleted.
    pub fn is_linked(&self, stem: &str) -> bool {
        is_link(&self.path(stem, "m4a")).unwrap_or(true)
    }

    /// True if the complete file of `stem` starts like an audio container (MP4 `ftyp` box or
    /// WebM/EBML header).
    pub fn looks_valid(&self, stem: &str) -> bool {
        self.check_header(stem) == FileCheck::Valid
    }

    /// Checks the complete file of `stem`: its length must be `expected` and it must start
    /// like an audio container. Only [`FileCheck::Corrupt`] (the file is missing, or was read
    /// and is wrong) justifies dropping it; an I/O error is [`FileCheck::Unavailable`].
    pub fn check_complete(&self, stem: &str, expected: u64) -> FileCheck {
        let p = self.path(stem, "m4a");
        match is_link(&p) {
            Ok(false) => {}
            _ => return FileCheck::Unavailable,
        }
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.is_file() && m.len() == expected => self.check_header(stem),
            Ok(_) => FileCheck::Corrupt,
            Err(e) if e.kind() == io::ErrorKind::NotFound => FileCheck::Corrupt,
            Err(_) => FileCheck::Unavailable,
        }
    }

    fn check_header(&self, stem: &str) -> FileCheck {
        let mut head = [0u8; 8];
        let read = open_plain(&self.path(stem, "m4a"), OpenOptions::new().read(true))
            .and_then(|mut f| f.read_exact(&mut head));
        match read {
            Ok(()) if &head[4..8] == b"ftyp" || head[..4] == [0x1A, 0x45, 0xDF, 0xA3] => {
                FileCheck::Valid
            }
            Ok(()) => FileCheck::Corrupt,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::UnexpectedEof | io::ErrorKind::NotFound
                ) =>
            {
                FileCheck::Corrupt
            }
            Err(_) => FileCheck::Unavailable,
        }
    }

    /// Moves the complete file of `from` over the complete file of `to` in one rename (the
    /// old file stays until then). Refused while `to` is open.
    pub fn replace(&self, from: &str, to: &str) -> io::Result<()> {
        let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(to).is_some_and(|w| w.strong_count() > 0) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "cache file in use",
            ));
        }
        let (src, dst) = (self.path(from, "m4a"), self.path(to, "m4a"));
        if is_link(&src)? || is_link(&dst)? {
            return Err(io::Error::other("cache file is a link"));
        }
        std::fs::rename(&src, &dst)
    }

    /// Stems with a live entry handle (playing, prefetching, downloading).
    pub fn active_stems(&self) -> Vec<String> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, w)| w.strong_count() > 0)
            .map(|(s, _)| s.clone())
            .collect()
    }

    /// Deletes the files of `stem`. Refuses (false) while the entry is in use.
    pub fn remove(&self, stem: &str) -> bool {
        let map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if map.get(stem).is_some_and(|w| w.strong_count() > 0) {
            return false;
        }
        // Reported as removed only if every file is really gone (Windows may hold a lock).
        let mut ok = true;
        for ext in ["m4a", "part", "map"] {
            if let Err(e) = std::fs::remove_file(self.path(stem, ext))
                && e.kind() != io::ErrorKind::NotFound
            {
                ok = false;
            }
        }
        ok
    }

    /// Cache files on disk (for reconciling with the index at startup). An unreadable folder
    /// is an error, never an empty list.
    pub fn disk_files(&self) -> io::Result<Vec<DiskFile>> {
        let rd = std::fs::read_dir(&self.dir)?;
        let mut out = Vec::new();
        for e in rd {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            let bytes = e.metadata().map(|m| m.len()).unwrap_or(0);
            if let Some(stem) = name.strip_suffix(".m4a") {
                out.push(DiskFile {
                    stem: stem.to_string(),
                    complete: true,
                    bytes,
                });
            } else if let Some(stem) = name.strip_suffix(".part") {
                out.push(DiskFile {
                    stem: stem.to_string(),
                    complete: false,
                    bytes,
                });
            }
        }
        Ok(out)
    }

    /// True once a write failed because the disk is full; cleared by reading it.
    pub fn take_disk_full(&self) -> bool {
        self.disk_full.swap(false, Ordering::Relaxed)
    }
}

/// Result of checking a complete cache file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileCheck {
    Valid,
    /// Missing, wrong length or not an audio container (read successfully).
    Corrupt,
    /// Could not be checked (locked, offline cloud file, permission, link): left alone.
    Unavailable,
}

struct EntryState {
    total: Option<u64>,
    have: Vec<bool>,
    complete: bool,
}

/// One cache file. All file operations of an entry are serialized by its lock.
pub struct CacheEntry {
    cache: Arc<AudioCache>,
    key: CacheKey,
    stem: String,
    state: Mutex<EntryState>,
    /// Set after a write error: this entry stops writing (playback goes on from the network).
    disabled: AtomicBool,
    /// A background fill is running for this entry.
    pub(crate) filling: AtomicBool,
    /// Stop flag of the reader that currently owns the background fill. A reopened reader
    /// (seek) takes over, so the old reader's drop does not end the fill.
    fill_owner: Mutex<Option<Arc<AtomicBool>>>,
    /// Chunks playback readers are downloading right now, with the number of downloads: a
    /// fill leaves them to the reader.
    reading: Mutex<HashMap<u64, usize>>,
    loudness_db: Mutex<Option<f32>>,
}

fn chunks_for(total: u64) -> usize {
    total.div_ceil(CHUNK) as usize
}

fn chunk_len(total: u64, idx: u64) -> u64 {
    total.saturating_sub(idx * CHUNK).min(CHUNK)
}

impl CacheEntry {
    fn load(cache: Arc<AudioCache>, key: CacheKey, stem: String) -> CacheEntry {
        let mut st = EntryState {
            total: None,
            have: Vec::new(),
            complete: false,
        };
        if let Some(len) = cache.complete_len(&stem).filter(|&l| l > 0) {
            st.total = Some(len);
            st.complete = true;
        } else if let Some((total, mut have)) = read_map(&cache.path(&stem, "map")) {
            let part_len = std::fs::symlink_metadata(cache.path(&stem, "part"))
                .map(|m| m.len())
                .unwrap_or(0);
            // A chunk only counts if the file really holds its bytes.
            for (i, h) in have.iter_mut().enumerate() {
                let end = i as u64 * CHUNK + chunk_len(total, i as u64);
                if end > part_len {
                    *h = false;
                }
            }
            st.total = Some(total);
            st.have = have;
        } else {
            let _ = std::fs::remove_file(cache.path(&stem, "part"));
            let _ = std::fs::remove_file(cache.path(&stem, "map"));
        }
        CacheEntry {
            cache,
            key,
            stem,
            state: Mutex::new(st),
            disabled: AtomicBool::new(false),
            filling: AtomicBool::new(false),
            fill_owner: Mutex::new(None),
            reading: Mutex::new(HashMap::new()),
            loudness_db: Mutex::new(None),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, EntryState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn key(&self) -> &CacheKey {
        &self.key
    }

    pub fn stem(&self) -> &str {
        &self.stem
    }

    pub fn total(&self) -> Option<u64> {
        self.lock().total
    }

    pub fn is_complete(&self) -> bool {
        self.lock().complete
    }

    /// Bytes held on disk (complete chunks).
    pub fn bytes_cached(&self) -> u64 {
        let st = self.lock();
        let Some(total) = st.total else { return 0 };
        if st.complete {
            return total;
        }
        st.have
            .iter()
            .enumerate()
            .filter(|(_, h)| **h)
            .map(|(i, _)| chunk_len(total, i as u64))
            .sum()
    }

    pub fn has_chunk(&self, idx: u64) -> bool {
        let st = self.lock();
        st.complete || st.have.get(idx as usize).copied().unwrap_or(false)
    }

    /// Chunks still missing (empty when complete or the length is unknown).
    pub fn missing_chunks(&self) -> Vec<u64> {
        let st = self.lock();
        if st.complete {
            return Vec::new();
        }
        st.have
            .iter()
            .enumerate()
            .filter(|(_, h)| !**h)
            .map(|(i, _)| i as u64)
            .collect()
    }

    /// Finishes a partial file that already holds every chunk (the rename to the complete
    /// file failed or the app stopped right before it). True if the entry is complete now.
    pub fn complete_if_ready(&self) -> bool {
        let mut st = self.lock();
        if st.complete {
            return true;
        }
        let Some(total) = st.total else { return false };
        if st.have.is_empty() || !st.have.iter().all(|h| *h) {
            return false;
        }
        self.finish(&mut st, total).is_ok()
    }

    /// Makes `stop` the owner of the background fill.
    pub(crate) fn set_fill_owner(&self, stop: Arc<AtomicBool>) {
        *self.fill_owner.lock().unwrap_or_else(|e| e.into_inner()) = Some(stop);
    }

    /// True once the current fill owner was dropped.
    pub(crate) fn fill_stopped(&self) -> bool {
        self.fill_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_none_or(|s| s.load(Ordering::Relaxed))
    }

    /// The current fill owner (see [`CacheEntry::set_fill_owner`]).
    fn fill_owner(&self) -> Option<Arc<AtomicBool>> {
        self.fill_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn reading(&self) -> std::sync::MutexGuard<'_, HashMap<u64, usize>> {
        self.reading.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Loudness passed on to the index when the file is created.
    pub fn set_loudness(&self, db: Option<f32>) {
        *self.loudness_db.lock().unwrap_or_else(|e| e.into_inner()) = db;
    }

    pub fn is_disabled(&self) -> bool {
        self.disabled.load(Ordering::Relaxed)
    }

    fn fail(&self, e: &io::Error) {
        self.disabled.store(true, Ordering::Relaxed);
        if is_disk_full(e) {
            self.cache.disk_full.store(true, Ordering::Relaxed);
        }
    }

    /// Fixes the stream length. A partial file of a different length is discarded.
    pub fn init_total(&self, total: u64) -> io::Result<()> {
        if total == 0 || total > MAX_STREAM_LEN {
            return Err(io::Error::other("invalid stream length"));
        }
        let mut st = self.lock();
        match st.total {
            Some(t) if t == total => return Ok(()),
            Some(_) if st.complete => {
                return Err(io::Error::other("cached file has a different length"));
            }
            Some(_) => {
                let _ = std::fs::remove_file(self.cache.path(&self.stem, "part"));
                let _ = std::fs::remove_file(self.cache.path(&self.stem, "map"));
            }
            None => {}
        }
        if self.is_disabled() {
            return Err(io::Error::other("cache entry disabled"));
        }
        let have = vec![false; chunks_for(total)];
        if let Err(e) = write_map(&self.cache.path(&self.stem, "map"), total, &have) {
            self.fail(&e);
            return Err(e);
        }
        st.total = Some(total);
        st.have = have;
        drop(st);
        let loud = *self.loudness_db.lock().unwrap_or_else(|e| e.into_inner());
        self.cache.listener.created(&self.key, total, loud);
        Ok(())
    }

    /// Reads chunk `idx` from disk if it is held.
    pub fn read_chunk(&self, idx: u64) -> Option<Vec<u8>> {
        let st = self.lock();
        let total = st.total?;
        let len = chunk_len(total, idx);
        if len == 0 {
            return None;
        }
        let path = if st.complete {
            self.cache.path(&self.stem, "m4a")
        } else if st.have.get(idx as usize).copied().unwrap_or(false) {
            self.cache.path(&self.stem, "part")
        } else {
            return None;
        };
        let mut f = open_plain(&path, OpenOptions::new().read(true)).ok()?;
        f.seek(SeekFrom::Start(idx * CHUNK)).ok()?;
        let mut buf = vec![0u8; len as usize];
        f.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    /// Stores chunk `idx` (must be the full chunk). Finishes the file when it was the last one.
    pub fn write_chunk(&self, idx: u64, data: &[u8]) -> io::Result<()> {
        if self.is_disabled() {
            return Err(io::Error::other("cache entry disabled"));
        }
        let mut st = self.lock();
        let Some(total) = st.total else {
            return Err(io::Error::other("stream length unknown"));
        };
        if st.complete || st.have.get(idx as usize).copied().unwrap_or(true) {
            return Ok(());
        }
        if data.len() as u64 != chunk_len(total, idx) {
            return Err(io::Error::other("chunk length mismatch"));
        }
        let part = self.cache.path(&self.stem, "part");
        let res = (|| {
            let mut f = open_plain(
                &part,
                OpenOptions::new().write(true).create(true).truncate(false),
            )?;
            f.seek(SeekFrom::Start(idx * CHUNK))?;
            f.write_all(data)?;
            f.sync_data()?;
            let mut have = st.have.clone();
            have[idx as usize] = true;
            write_map(&self.cache.path(&self.stem, "map"), total, &have)?;
            st.have = have;
            Ok(())
        })();
        if let Err(e) = res {
            self.fail(&e);
            return Err(e);
        }
        if st.have.iter().all(|h| *h) {
            self.finish(&mut st, total)?;
        }
        Ok(())
    }

    fn finish(&self, st: &mut EntryState, total: u64) -> io::Result<()> {
        let part = self.cache.path(&self.stem, "part");
        let fin = self.cache.path(&self.stem, "m4a");
        let res = (|| {
            let f = open_plain(&part, OpenOptions::new().write(true))?;
            // Verified length: exactly the stream's content length.
            if f.metadata()?.len() != total {
                f.set_len(total)?;
            }
            f.sync_all()?;
            drop(f);
            std::fs::rename(&part, &fin)?;
            Ok(())
        })();
        if let Err(e) = res {
            self.fail(&e);
            return Err(e);
        }
        let _ = std::fs::remove_file(self.cache.path(&self.stem, "map"));
        st.complete = true;
        st.have.clear();
        self.cache.listener.completed(&self.key, total);
        Ok(())
    }
}

/// Marks a chunk as being downloaded by a playback reader until dropped.
pub(crate) struct ReadingChunk(Arc<CacheEntry>, u64);

impl ReadingChunk {
    pub(crate) fn new(entry: Arc<CacheEntry>, idx: u64) -> ReadingChunk {
        *entry.reading().entry(idx).or_default() += 1;
        ReadingChunk(entry, idx)
    }
}

impl Drop for ReadingChunk {
    fn drop(&mut self) {
        let mut reading = self.0.reading();
        if let Some(n) = reading.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                reading.remove(&self.1);
            }
        }
    }
}

/// Largest valid map: header plus one bit per chunk of a stream of `MAX_STREAM_LEN`.
const MAP_MAX_LEN: u64 = 16 + (MAX_STREAM_LEN / CHUNK).div_ceil(8) + 1;

fn read_map(path: &Path) -> Option<(u64, Vec<bool>)> {
    // Bounded read: an oversized (tampered) map is rejected without loading it.
    let f = open_plain(path, OpenOptions::new().read(true)).ok()?;
    let mut bytes = Vec::new();
    f.take(MAP_MAX_LEN + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAP_MAX_LEN {
        return None;
    }
    if bytes.len() < 16 || &bytes[..8] != MAP_MAGIC {
        return None;
    }
    let total = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
    if total == 0 || total > MAX_STREAM_LEN {
        return None;
    }
    let n = chunks_for(total);
    let bits = &bytes[16..];
    if bits.len() != n.div_ceil(8) {
        return None;
    }
    Some((
        total,
        (0..n).map(|i| bits[i / 8] & (1 << (i % 8)) != 0).collect(),
    ))
}

const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;

/// Only junctions (mount points) and symbolic links redirect cache I/O elsewhere. Other
/// reparse points (OneDrive and other cloud placeholders, dedup, ...) are ordinary files.
pub fn is_link_tag(tag: u32) -> bool {
    tag == IO_REPARSE_TAG_MOUNT_POINT || tag == IO_REPARSE_TAG_SYMLINK
}

/// Reparse tag of `p` if it is a reparse point (missing or plain: `None`).
#[cfg(windows)]
fn reparse_tag(p: &Path) -> io::Result<Option<u32>> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FileAttributeTagInfo,
        GetFileInformationByHandleEx,
    };
    let m = match std::fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(None);
    }
    let f = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(p)?;
    let mut info = FILE_ATTRIBUTE_TAG_INFO {
        FileAttributes: 0,
        ReparseTag: 0,
    };
    // SAFETY: valid open handle; `info` is a writable buffer of the size passed.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            f.as_raw_handle() as _,
            FileAttributeTagInfo,
            (&mut info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(info.ReparseTag))
}

/// True if `p` is a junction or symbolic link (missing: false). An unreadable tag counts as a
/// link (refused, never deleted on that basis).
pub(crate) fn is_link(p: &Path) -> io::Result<bool> {
    #[cfg(windows)]
    {
        Ok(reparse_tag(p)?.is_some_and(is_link_tag))
    }
    #[cfg(not(windows))]
    match std::fs::symlink_metadata(p) {
        Ok(m) => Ok(m.file_type().is_symlink()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Opens a cache file without following a junction or symbolic link at its path. A cloud or
/// other non-link reparse point is opened normally (so its data can be read).
fn open_plain(p: &Path, opts: &mut OpenOptions) -> io::Result<File> {
    if is_link(p)? {
        return Err(io::Error::other("cache file is a link"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        // Plain files only: a link created after the check above is then opened itself, not
        // followed, and refused below.
        if reparse_tag(p)?.is_none() {
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
    }
    let f = opts.open(p)?;
    if is_link(p)? {
        return Err(io::Error::other("cache file is a link"));
    }
    Ok(f)
}

fn write_map(path: &Path, total: u64, have: &[bool]) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(16 + have.len().div_ceil(8));
    bytes.extend_from_slice(MAP_MAGIC);
    bytes.extend_from_slice(&total.to_le_bytes());
    let mut bits = vec![0u8; have.len().div_ceil(8)];
    for (i, h) in have.iter().enumerate() {
        if *h {
            bits[i / 8] |= 1 << (i % 8);
        }
    }
    bytes.extend_from_slice(&bits);
    let tmp = path.with_extension(format!(
        "map.tmp{}-{}",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let res = (|| {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Why [`fetch_to_cache`] stopped without completing the file.
#[derive(Debug, thiserror::Error)]
pub enum FillError {
    #[error("cancelled")]
    Cancelled,
    #[error(transparent)]
    Range(#[from] RangeError),
    #[error("disk: {0}")]
    Disk(io::Error),
}

impl FillError {
    /// The network failed (not the address, the answer or the disk): worth another try later.
    pub fn is_network(&self) -> bool {
        match self {
            FillError::Range(RangeError::Network(_)) => true,
            FillError::Range(RangeError::Http(c)) => *c >= 500,
            _ => false,
        }
    }

    pub fn is_disk_full(&self) -> bool {
        matches!(self, FillError::Disk(e) if is_disk_full(e))
    }
}

/// Downloads every missing chunk of `entry` over `client` (the player's own HTTP client and
/// node failover). `progress(done_bytes, total)` runs after each chunk. Returns the total
/// length once the file is complete.
pub fn fetch_to_cache(
    client: reqwest::blocking::Client,
    stream: &AudioStream,
    rewriter: Arc<dyn UrlRewriter>,
    entry: &CacheEntry,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<u64, FillError> {
    if entry.is_complete() {
        let t = entry.total().unwrap_or(0);
        progress(t, t);
        return Ok(t);
    }
    let shared = Shared::new(client, stream, rewriter);
    fill_with(
        &shared,
        stream.content_length,
        entry,
        &|| cancel.load(Ordering::Relaxed),
        progress,
    )
}

/// A fill that has nothing else to do waits this long for the reader's chunks to arrive, then
/// fetches them itself.
const READER_WAIT: Duration = Duration::from_secs(15);

pub(crate) fn fill_with(
    shared: &Shared,
    content_length: Option<u64>,
    entry: &CacheEntry,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<u64, FillError> {
    fill_waiting(shared, content_length, entry, cancel, progress, READER_WAIT)
}

fn fill_waiting(
    shared: &Shared,
    content_length: Option<u64>,
    entry: &CacheEntry,
    cancel: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64, u64),
    reader_wait: Duration,
) -> Result<u64, FillError> {
    let fetch = |start, end| {
        shared.fetch_now(start, end, cancel).map_err(|e| {
            if cancel() {
                FillError::Cancelled
            } else {
                e.into()
            }
        })
    };
    // The stream's own length wins: a stale partial of another length is then discarded.
    let total = match content_length.or(entry.total()) {
        Some(t) => t,
        None => {
            let f = fetch(0, CHUNK - 1)?;
            let t = f
                .total
                .ok_or_else(|| RangeError::Protocol("unknown content length".into()))?;
            entry.init_total(t).map_err(FillError::Disk)?;
            if f.data.len() as u64 == chunk_len(t, 0) {
                entry.write_chunk(0, &f.data).map_err(FillError::Disk)?;
            }
            t
        }
    };
    entry.init_total(total).map_err(FillError::Disk)?;
    entry.complete_if_ready();
    progress(entry.bytes_cached(), total);
    let mut held = entry.bytes_cached();
    let mut moved = std::time::Instant::now();
    let mut waits = true;
    loop {
        let missing = entry.missing_chunks();
        if missing.is_empty() {
            break;
        }
        let mut fetched = false;
        for idx in missing {
            if cancel() {
                return Err(FillError::Cancelled);
            }
            // The player is downloading this one itself: its copy lands in the same file.
            if entry.has_chunk(idx) || (waits && entry.reading().contains_key(&idx)) {
                continue;
            }
            let end = (idx * CHUNK + CHUNK).min(total) - 1;
            let f = fetch(idx * CHUNK, end)?;
            // A short or long body is a network problem (retried), not a disk one.
            if f.data.len() as u64 != chunk_len(total, idx) {
                return Err(RangeError::Protocol("short range response".into()).into());
            }
            entry.write_chunk(idx, &f.data).map_err(FillError::Disk)?;
            fetched = true;
            progress(entry.bytes_cached(), total);
        }
        let now_held = entry.bytes_cached();
        if fetched || now_held != held {
            held = now_held;
            moved = std::time::Instant::now();
        } else if moved.elapsed() >= reader_wait {
            waits = false;
        }
        if !fetched {
            if cancel() {
                return Err(FillError::Cancelled);
            }
            std::thread::sleep(FILL_POLL);
        }
    }
    if entry.is_complete() || entry.complete_if_ready() {
        Ok(total)
    } else {
        Err(FillError::Disk(io::Error::other("cache file incomplete")))
    }
}

/// How often a waiting fill looks again.
const FILL_POLL: Duration = Duration::from_millis(100);
/// Pauses between the attempts of [`finish`] after a network failure.
const FINISH_BACKOFF: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(6),
    Duration::from_secs(15),
    Duration::from_secs(15),
];

/// Clears `CacheEntry::filling` however the fill ends.
struct Filling<'a>(&'a CacheEntry);

impl Drop for Filling<'_> {
    fn drop(&mut self) {
        self.0.filling.store(false, Ordering::SeqCst);
    }
}

/// Completes the file of a track the listener is waiting on, until `stop` is set. The reader's
/// own background fill does the same work once and gives up at the first chunk it cannot get;
/// this one lets it run if it is alive and otherwise takes its place, with bounded retries. A
/// reader opened meanwhile relies on the running fill, so that fill outlives `stop`.
pub fn finish(
    client: reqwest::blocking::Client,
    stream: &AudioStream,
    rewriter: Arc<dyn UrlRewriter>,
    entry: &CacheEntry,
    stop: &AtomicBool,
) -> Result<(), FillError> {
    let stopped = || stop.load(Ordering::Relaxed);
    // No reader yet: the track is just being loaded. Its first chunks belong to playback, like
    // with the reader's own fill.
    for _ in 0..FILL_DELAY_STEPS {
        if stopped() || entry.is_complete() || !entry.fill_stopped() {
            break;
        }
        std::thread::sleep(FILL_POLL);
    }
    // A reader that just opened starts its own fill first (which waits for playback too).
    std::thread::sleep(FILL_POLL);
    loop {
        if entry.is_complete() {
            return Ok(());
        }
        if stopped() {
            return Err(FillError::Cancelled);
        }
        if !entry.filling.swap(true, Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(FILL_POLL);
    }
    let _filling = Filling(entry);
    let owner = entry.fill_owner();
    let taken_over = || {
        !entry.fill_stopped()
            && match (&owner, &entry.fill_owner()) {
                (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                (None, Some(_)) => true,
                _ => false,
            }
    };
    let cancelled = || stopped() && !taken_over();
    let mut pauses = FINISH_BACKOFF.iter();
    let mut wrong_answers = 0;
    loop {
        let mut shared = Shared::new(client.clone(), stream, rewriter.clone());
        shared.protocol_retries = 0;
        let e = match fill_with(
            &shared,
            stream.content_length,
            entry,
            &cancelled,
            &mut |_, _| {},
        ) {
            Ok(_) => return Ok(()),
            Err(e) => e,
        };
        let passing = match &e {
            // A refused address stays refused: the player resolves a new one when it needs it.
            FillError::Range(RangeError::Expired) => false,
            FillError::Range(RangeError::Http(c)) => *c >= 500,
            // Whole bodies of the wrong kind cost as much as the right one: once more, no more.
            FillError::Range(RangeError::Protocol(_)) => {
                wrong_answers += 1;
                wrong_answers < 2
            }
            FillError::Range(RangeError::Network(_)) => true,
            _ => false,
        };
        let Some(pause) = pauses.next().filter(|_| passing) else {
            return Err(e);
        };
        let until = std::time::Instant::now() + *pause;
        while !cancelled() && std::time::Instant::now() < until {
            std::thread::sleep(FILL_POLL);
        }
        if cancelled() {
            return Err(FillError::Cancelled);
        }
    }
}

/// Prefetch: puts the first chunk of `stream` into `entry` (or, without an entry or when it
/// is already cached, makes a 1-byte request) so the connection to its host is warm. Only
/// partial (206) answers are accepted: a server that ignores `Range` fails the prefetch instead
/// of sending a whole body.
pub fn prefetch(
    client: reqwest::blocking::Client,
    stream: &AudioStream,
    rewriter: Arc<dyn UrlRewriter>,
    entry: Option<&CacheEntry>,
) -> Result<(), FillError> {
    let shared = Shared::new(client, stream, rewriter);
    match entry {
        Some(e) if !e.has_chunk(0) && !e.is_disabled() => {
            let total = match e.total().or(stream.content_length) {
                Some(t) => t,
                None => shared
                    .fetch_range_only_now(0, 0)?
                    .total
                    .ok_or_else(|| RangeError::Protocol("unknown content length".into()))?,
            };
            e.init_total(total).map_err(FillError::Disk)?;
            let f = shared.fetch_range_only_now(0, chunk_len(total, 0) - 1)?;
            e.write_chunk(0, &f.data).map_err(FillError::Disk)?;
        }
        Some(e) if e.is_complete() => {}
        _ => {
            shared.fetch_range_only_now(0, 0)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(dir: &Path) -> Arc<CacheEntry> {
        let cache = AudioCache::open(dir.to_path_buf(), Arc::new(NoListener)).unwrap();
        cache.entry(&CacheKey::new("ytmusic", "t", "140"))
    }

    #[test]
    fn a_chunk_stays_the_readers_until_the_last_reader_lets_go() {
        let dir = tempfile::tempdir().unwrap();
        let e = entry(dir.path());
        let first = ReadingChunk::new(e.clone(), 3);
        let second = ReadingChunk::new(e.clone(), 3);
        drop(first);
        assert!(e.reading().contains_key(&3));
        drop(second);
        assert!(e.reading().is_empty());
    }

    #[test]
    fn a_fill_stops_waiting_for_a_reader_that_never_delivers() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a", server.server_addr().to_ip().unwrap());
        std::thread::spawn(move || {
            let rq = server.recv().unwrap();
            let range = tiny_http::Header::from_bytes(&b"Content-Range"[..], &b"bytes 0-9/10"[..]);
            let _ = rq.respond(
                tiny_http::Response::from_data(vec![7; 10])
                    .with_status_code(206)
                    .with_header(range.unwrap()),
            );
        });
        let stream = AudioStream {
            url,
            codec: flowy_plugin_api::AudioCodec::Aac,
            bitrate: 128_000,
            content_length: Some(10),
            expires_at: None,
            loudness_db: None,
            headers: vec![],
        };
        let dir = tempfile::tempdir().unwrap();
        let e = entry(dir.path());
        let _reader = ReadingChunk::new(e.clone(), 0);
        let shared = Shared::new(
            crate::range_reader::default_client(),
            &stream,
            Arc::new(flowy_plugin_api::NoRewrite),
        );
        let wait = Duration::from_millis(400);
        let began = std::time::Instant::now();
        fill_waiting(&shared, Some(10), &e, &|| false, &mut |_, _| {}, wait).unwrap();
        assert!(began.elapsed() >= wait);
        assert!(e.is_complete());
    }
}
