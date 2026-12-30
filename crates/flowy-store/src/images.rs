//! Image cache: byte-bounded in-memory LRU plus webp files on disk.
//!
//! `get_or_fetch` does network and disk I/O; call it from a background
//! thread, never the UI thread.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, bail};
use image::{DynamicImage, GenericImageView, RgbaImage, imageops::FilterType};
use sha2::{Digest, Sha256};

const MAX_DOWNLOAD_BYTES: u64 = 10 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const BACKGROUND_PX: u32 = 640;
const BLUR_SIGMA: f32 = 40.0;
/// Darkening: brightness is scaled by this factor (35% darker).
const DARKEN_FACTOR: f32 = 0.65;
/// Decode limit (guards against corrupt or huge images).
const MAX_DIMENSION: u32 = 4096;
/// Decoder allocation budget.
const MAX_DECODE_ALLOC: u64 = 128 * 1024 * 1024;
/// Maximum number of images decoded at the same time.
const MAX_CONCURRENT_DECODES: usize = 3;
/// How long a failed URL is remembered and not retried.
const NEGATIVE_TTL: Duration = Duration::from_secs(5 * 60);
const NEGATIVE_MAX_ENTRIES: usize = 1024;
/// Default disk budget for cached images.
const DEFAULT_DISK_LIMIT: u64 = 300 * 1024 * 1024;
/// Leftover temp files older than this are removed by `prune_disk`.
const STALE_TMP_AGE: Duration = Duration::from_secs(3600);
/// `prune_disk` runs automatically after this many disk writes.
const PRUNE_EVERY_WRITES: u64 = 64;
/// Hosts allowed by default (YouTube Music thumbnail CDNs).
pub const DEFAULT_ALLOWED_HOSTS: [&str; 3] = ["ytimg.com", "googleusercontent.com", "ggpht.com"];

struct Lru {
    map: HashMap<String, Arc<RgbaImage>>,
    order: VecDeque<String>,
    bytes: usize,
    limit: usize,
}

impl Lru {
    fn cost(img: &RgbaImage) -> usize {
        img.as_raw().len()
    }

    fn get(&mut self, key: &str) -> Option<Arc<RgbaImage>> {
        let img = self.map.get(key)?.clone();
        self.order.retain(|k| k != key);
        self.order.push_back(key.to_string());
        Some(img)
    }

    fn put(&mut self, key: String, img: Arc<RgbaImage>) {
        let cost = Self::cost(&img);
        if let Some(old) = self.map.remove(&key) {
            self.bytes -= Self::cost(&old);
            self.order.retain(|k| k != &key);
        }
        if cost > self.limit {
            return;
        }
        while self.bytes + cost > self.limit {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(old) = self.map.remove(&oldest) {
                self.bytes -= Self::cost(&old);
            }
        }
        self.bytes += cost;
        self.order.push_back(key.clone());
        self.map.insert(key, img);
    }
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Counting semaphore limiting concurrent decodes.
struct DecodeGate {
    free: Mutex<usize>,
    cv: Condvar,
}

struct GatePermit<'a>(&'a DecodeGate);

impl DecodeGate {
    fn acquire(&self) -> GatePermit<'_> {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        while *free == 0 {
            free = self.cv.wait(free).unwrap_or_else(|e| e.into_inner());
        }
        *free -= 1;
        GatePermit(self)
    }
}

impl Drop for GatePermit<'_> {
    fn drop(&mut self) {
        *self.0.free.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.0.cv.notify_one();
    }
}

/// Secure by default: https only, and only the CDN hosts in
/// [`DEFAULT_ALLOWED_HOSTS`]. Loosen explicitly with `with_allowed_hosts` and
/// `allow_insecure_http`.
pub struct ImageCache {
    dir: PathBuf,
    allowed_hosts: Vec<String>,
    allow_http: bool,
    disk_limit: AtomicU64,
    writes: AtomicU64,
    gate: DecodeGate,
    failed: Mutex<HashMap<String, Instant>>,
    mem: Mutex<Lru>,
    client: OnceLock<reqwest::blocking::Client>,
}

impl ImageCache {
    pub fn new(dir: PathBuf, mem_limit_bytes: usize) -> ImageCache {
        ImageCache::new_unpruned(dir, mem_limit_bytes).started()
    }

    fn new_unpruned(dir: PathBuf, mem_limit_bytes: usize) -> ImageCache {
        ImageCache {
            dir,
            allowed_hosts: DEFAULT_ALLOWED_HOSTS
                .iter()
                .map(|h| h.to_string())
                .collect(),
            allow_http: false,
            disk_limit: AtomicU64::new(DEFAULT_DISK_LIMIT),
            writes: AtomicU64::new(0),
            gate: DecodeGate {
                free: Mutex::new(MAX_CONCURRENT_DECODES),
                cv: Condvar::new(),
            },
            failed: Mutex::new(HashMap::new()),
            mem: Mutex::new(Lru {
                map: HashMap::new(),
                order: VecDeque::new(),
                bytes: 0,
                limit: mem_limit_bytes,
            }),
            client: OnceLock::new(),
        }
    }

    /// Like [`ImageCache::new`], but the disk budget is applied before the first prune, so a
    /// second cache over the same folder never evicts down to the 300 MiB default.
    pub fn with_limit(dir: PathBuf, mem_limit_bytes: usize, disk_limit: u64) -> ImageCache {
        let mut c = ImageCache::new_unpruned(dir, mem_limit_bytes);
        c.disk_limit = AtomicU64::new(disk_limit);
        c.started()
    }

    /// Whether `url` passes the scheme and host rules (no network access).
    pub fn allows(&self, url: &str) -> bool {
        self.check(url).is_ok()
    }

    /// Forgets recent failures: the network is back, so URLs that failed offline may be tried now.
    pub fn clear_failures(&self) {
        self.failed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Stores an already decoded image under `(url, size_px)` without any network access.
    /// `pinned` copies are never evicted (offline songs). Best effort like every disk write.
    pub fn put(
        &self,
        url: &str,
        size_px: u32,
        img: &RgbaImage,
        pinned: bool,
    ) -> anyhow::Result<()> {
        let stem = Self::file_stem(url, &size_px.to_string());
        let path = if pinned {
            std::fs::create_dir_all(self.dir.join("pinned")).context("klasör oluşturulamadı")?;
            self.pinned_path(&stem)
        } else {
            self.dir.join(format!("{stem}.webp"))
        };
        self.store_disk(&path, img);
        if path.is_file() {
            Ok(())
        } else {
            bail!("görsel yazılamadı")
        }
    }

    /// Startup housekeeping (best effort).
    fn started(self) -> ImageCache {
        let _ = self.prune_disk();
        self
    }

    /// Sets the disk budget in bytes (default 300 MiB). A smaller budget prunes right away.
    pub fn with_disk_limit(self, bytes: u64) -> ImageCache {
        let shrink = bytes < self.disk_limit();
        self.disk_limit.store(bytes, Ordering::Relaxed);
        if shrink {
            let _ = self.prune_disk();
        }
        self
    }

    /// Changes the disk budget of a running cache and evicts down to it right away.
    pub fn set_disk_limit(&self, bytes: u64) {
        self.disk_limit.store(bytes, Ordering::Relaxed);
        let _ = self.prune_disk();
    }

    pub fn disk_limit(&self) -> u64 {
        self.disk_limit.load(Ordering::Relaxed)
    }

    /// Allows plain `http://` URLs (and redirects to them). Off by default;
    /// meant for tests against a local server.
    pub fn allow_insecure_http(mut self, allow: bool) -> ImageCache {
        self.allow_http = allow;
        self
    }

    /// Removes stale `*.tmp*` files, then evicts the least recently used
    /// (oldest mtime) cached images until the directory fits the disk budget.
    /// Called on construction and periodically after writes; a missing
    /// directory is not an error.
    pub fn prune_disk(&self) -> anyhow::Result<()> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let now = SystemTime::now();
        let mut files = Vec::new();
        let mut total: u64 = 0;
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains(".tmp") {
                let age = now.duration_since(modified).unwrap_or_default();
                if age > STALE_TMP_AGE {
                    let _ = std::fs::remove_file(entry.path());
                }
            } else if name.ends_with(".webp") {
                total += meta.len();
                files.push((modified, meta.len(), entry.path()));
            }
        }
        let limit = self.disk_limit();
        if total > limit {
            files.sort_by_key(|(modified, _, _)| *modified);
            for (_, len, path) in files {
                if total <= limit {
                    break;
                }
                if std::fs::remove_file(&path).is_ok() {
                    total -= len;
                }
            }
        }
        Ok(())
    }

    /// Replaces the host allowlist: a URL host must equal, or be a subdomain
    /// of, one of `hosts` (e.g. `ytimg.com`). Applies to the initial URL and to
    /// every redirect. Entries are trimmed, lowercased and stripped of a
    /// leading dot; empty entries are dropped. An empty list denies everything.
    pub fn with_allowed_hosts(mut self, hosts: Vec<String>) -> ImageCache {
        self.allowed_hosts = hosts
            .into_iter()
            .map(|h| h.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        self
    }

    fn check(&self, url: &str) -> anyhow::Result<()> {
        check_url(url, &self.allowed_hosts, self.allow_http)
    }

    fn recently_failed(&self, url: &str) -> bool {
        let mut failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        match failed.get(url) {
            Some(at) if at.elapsed() < NEGATIVE_TTL => true,
            Some(_) => {
                failed.remove(url);
                false
            }
            None => false,
        }
    }

    fn remember_failure(&self, url: &str) {
        let mut failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if failed.len() >= NEGATIVE_MAX_ENTRIES {
            failed.retain(|_, at| at.elapsed() < NEGATIVE_TTL);
            if failed.len() >= NEGATIVE_MAX_ENTRIES {
                failed.clear();
            }
        }
        failed.insert(url.to_string(), Instant::now());
    }

    /// Downloads, decodes (behind the concurrency gate) and downscales.
    fn fetch_decoded(&self, url: &str, size_px: u32) -> anyhow::Result<RgbaImage> {
        let bytes = self.download(url)?;
        let _permit = self.gate.acquire();
        let img = crop_ytimg_letterbox(url, decode(&bytes)?);
        Ok(fit_within(img, size_px))
    }

    /// `url` verilirse eski (bantlı) önbellek girdileri yüklenirken de şerit kırpılır.
    fn load_disk(&self, path: &Path, url: Option<&str>) -> Option<RgbaImage> {
        let bytes = std::fs::read(path).ok()?;
        let _permit = self.gate.acquire();
        match decode(&bytes) {
            Ok(img) => {
                // Mark as recently used for LRU eviction (best effort).
                if let Ok(f) = std::fs::File::options().write(true).open(path) {
                    let _ = f.set_modified(SystemTime::now());
                }
                Some(match url {
                    Some(u) => crop_ytimg_letterbox(u, img).to_rgba8(),
                    None => img.to_rgba8(),
                })
            }
            Err(_) => {
                // Corrupt cache file: delete it so it gets downloaded again.
                let _ = std::fs::remove_file(path);
                None
            }
        }
    }

    fn file_stem(url: &str, suffix: &str) -> String {
        let digest = Sha256::digest(url.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        format!("{hex}_{suffix}")
    }

    /// Drops every decoded image held in memory (game mode). Disk files stay; the next
    /// request reads them back lazily. Returns the bytes released.
    pub fn clear_memory(&self) -> usize {
        let mut m = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let freed = m.bytes;
        m.map = HashMap::new();
        m.order = VecDeque::new();
        m.bytes = 0;
        freed
    }

    /// Bytes of decoded images held in memory.
    pub fn memory_bytes(&self) -> usize {
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).bytes
    }

    fn mem_get(&self, key: &str) -> Option<Arc<RgbaImage>> {
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).get(key)
    }

    fn mem_put(&self, key: &str, img: &Arc<RgbaImage>) {
        self.mem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(key.to_string(), img.clone());
    }

    /// Reads only memory and disk, including pinned copies, with the same URL checks as fetch.
    pub fn get_cached(&self, url: &str, size_px: u32) -> anyhow::Result<Option<Arc<RgbaImage>>> {
        self.check(url)?;
        let stem = Self::file_stem(url, &size_px.to_string());
        if let Some(img) = self.mem_get(&stem) {
            return Ok(Some(img));
        }
        let path = self.dir.join(format!("{stem}.webp"));
        if let Some(img) = self
            .load_disk(&path, Some(url))
            .or_else(|| self.load_disk(&self.pinned_path(&stem), Some(url)))
        {
            let img = Arc::new(img);
            self.mem_put(&stem, &img);
            return Ok(Some(img));
        }
        Ok(None)
    }

    /// Memory first, then disk (`sha256(url)_size.webp`), then network.
    /// The image is downscaled to fit `size_px` (never upscaled).
    pub fn get_or_fetch(&self, url: &str, size_px: u32) -> anyhow::Result<Arc<RgbaImage>> {
        if let Some(img) = self.get_cached(url, size_px)? {
            return Ok(img);
        }
        if self.recently_failed(url) {
            bail!("görsel yakın zamanda alınamadı, daha sonra tekrar denenecek");
        }
        let img = match self.fetch_decoded(url, size_px) {
            Ok(img) => Arc::new(img),
            Err(e) => {
                self.remember_failure(url);
                return Err(e);
            }
        };
        let stem = Self::file_stem(url, &size_px.to_string());
        self.store_disk(&self.dir.join(format!("{stem}.webp")), &img);
        self.mem_put(&stem, &img);
        Ok(img)
    }

    /// Downscaled to 640 px, blurred with sigma 40, darkened by 35%.
    /// The result is cached under a separate key (`..._bg`).
    ///
    /// The blur is a 3-pass box blur approximating a Gaussian.
    pub fn blurred_background(&self, url: &str) -> anyhow::Result<Arc<RgbaImage>> {
        self.blurred_background_at(url, BACKGROUND_PX)
    }

    pub fn blurred_background_at(&self, url: &str, size_px: u32) -> anyhow::Result<Arc<RgbaImage>> {
        let size_px = size_px.clamp(1, BACKGROUND_PX);
        self.check(url)?;
        let stem = if size_px == BACKGROUND_PX {
            Self::file_stem(url, "bg")
        } else {
            Self::file_stem(url, &format!("bg_{size_px}"))
        };
        if let Some(img) = self.mem_get(&stem) {
            return Ok(img);
        }
        let path = self.dir.join(format!("{stem}.webp"));
        if let Some(img) = self
            .load_disk(&path, None)
            .or_else(|| self.load_disk(&self.pinned_path(&stem), None))
        {
            let img = Arc::new(img);
            self.mem_put(&stem, &img);
            return Ok(img);
        }
        let source = self.get_or_fetch(url, size_px)?;
        let sigma = BLUR_SIGMA * size_px as f32 / BACKGROUND_PX as f32;
        let img = Arc::new(blur_and_darken(&source, sigma, DARKEN_FACTOR));
        self.store_disk(&path, &img);
        self.mem_put(&stem, &img);
        Ok(img)
    }

    /// Pinned copies live in `pinned/`, which `prune_disk` never touches (offline downloads).
    fn pinned_path(&self, stem: &str) -> PathBuf {
        self.dir.join("pinned").join(format!("{stem}.webp"))
    }

    /// Fetches the image at `size_px` (or the blurred background when `size_px` is `None`)
    /// and keeps a copy that is never evicted. Used for downloaded tracks.
    pub fn pin(&self, url: &str, size_px: Option<u32>) -> anyhow::Result<()> {
        let stem = match size_px {
            Some(px) => {
                self.get_or_fetch(url, px)?;
                Self::file_stem(url, &px.to_string())
            }
            None => {
                self.blurred_background(url)?;
                Self::file_stem(url, "bg")
            }
        };
        let dst = self.pinned_path(&stem);
        if dst.is_file() {
            return Ok(());
        }
        let src = self.dir.join(format!("{stem}.webp"));
        let bytes = std::fs::read(&src).context("görsel önbellekte yok")?;
        std::fs::create_dir_all(self.dir.join("pinned")).context("klasör oluşturulamadı")?;
        let unique = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dst.with_extension(format!("tmp{}-{unique}", std::process::id()));
        let res = std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .and_then(|mut f| {
                f.write_all(&bytes)?;
                f.sync_all()
            })
            .and_then(|_| std::fs::rename(&tmp, &dst));
        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e).context("görsel sabitlenemedi");
        }
        Ok(())
    }

    /// Drops the pinned copy (the regular cached copy stays evictable).
    pub fn unpin(&self, url: &str, size_px: Option<u32>) {
        let suffix = size_px
            .map(|p| p.to_string())
            .unwrap_or_else(|| "bg".into());
        let _ = std::fs::remove_file(self.pinned_path(&Self::file_stem(url, &suffix)));
    }

    fn client(&self) -> anyhow::Result<&reqwest::blocking::Client> {
        if let Some(c) = self.client.get() {
            return Ok(c);
        }
        let mut builder = reqwest::blocking::Client::builder();
        let hosts = self.allowed_hosts.clone();
        let allow_http = self.allow_http;
        builder = builder.redirect(reqwest::redirect::Policy::custom(move |attempt| {
            let url = attempt.url();
            let scheme_ok = url.scheme() == "https" || (allow_http && url.scheme() == "http");
            let host_ok = url.host_str().is_some_and(|h| host_allowed(h, &hosts));
            if scheme_ok && host_ok && attempt.previous().len() < 3 {
                attempt.follow()
            } else {
                attempt.error("redirect to a disallowed scheme or host")
            }
        }));
        let c = builder
            .timeout(FETCH_TIMEOUT)
            .connect_timeout(FETCH_TIMEOUT)
            .user_agent("Flowy")
            .build()
            .context("HTTP istemcisi oluşturulamadı")?;
        Ok(self.client.get_or_init(|| c))
    }

    fn download(&self, url: &str) -> anyhow::Result<Vec<u8>> {
        let resp = self
            .client()?
            .get(url)
            .send()
            .context("görsel indirilemedi")?
            .error_for_status()
            .context("görsel sunucusu hata döndürdü")?;
        if resp
            .content_length()
            .is_some_and(|n| n > MAX_DOWNLOAD_BYTES)
        {
            bail!("görsel çok büyük");
        }
        let mut buf = Vec::new();
        resp.take(MAX_DOWNLOAD_BYTES + 1)
            .read_to_end(&mut buf)
            .context("görsel okunamadı")?;
        if buf.len() as u64 > MAX_DOWNLOAD_BYTES {
            bail!("görsel çok büyük");
        }
        Ok(buf)
    }

    /// Disk writes are best effort; a failure never blocks the image.
    fn store_disk(&self, path: &std::path::Path, img: &RgbaImage) {
        if std::fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        // Unique per call so concurrent fetches of the same URL never share a file.
        let unique = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!(
            "tmp{}-{}-{:?}",
            std::process::id(),
            unique,
            std::thread::current().id()
        ));
        // `create_new` refuses to follow or reuse a pre-planted file or link.
        let written = std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .ok()
            .and_then(|f| {
                let mut w = std::io::BufWriter::new(f);
                img.write_to(&mut w, image::ImageFormat::WebP).ok()?;
                w.flush().ok()
            })
            .is_some();
        if written && std::fs::rename(&tmp, path).is_ok() {
            if self.writes.fetch_add(1, Ordering::Relaxed) % PRUNE_EVERY_WRITES
                == PRUNE_EVERY_WRITES - 1
            {
                let _ = self.prune_disk();
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// A cached image file of one of the asked URLs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedFile {
    pub path: PathBuf,
    /// The size the image was requested at (`sha256(url)_<size>.webp`).
    pub size_px: u32,
    /// Lives in `pinned/` (never evicted).
    pub pinned: bool,
    /// `sha256(url)` in hex: which of the asked URLs the file belongs to (see [`url_hash`]).
    pub hash: String,
}

/// The hex digest the cache uses in file names for `url`.
pub fn url_hash(url: &str) -> String {
    let mut stem = ImageCache::file_stem(url, "");
    stem.pop(); // the trailing `_`
    stem
}

/// Every cached `(url, size)` image file of `urls` in `dir` and `dir/pinned`, found by reading
/// each folder once (no decoding, no network). Blurred backgrounds (`_bg`), temp files, links
/// and anything not named exactly `<sha256(url)>_<digits>.webp` are ignored.
pub fn cached_files(dir: &Path, urls: &[String]) -> Vec<CachedFile> {
    let wanted: HashSet<String> = urls.iter().map(|u| url_hash(u)).collect();
    let mut found = Vec::new();
    if wanted.is_empty() {
        return found;
    }
    for (folder, pinned) in [(dir.to_path_buf(), false), (dir.join("pinned"), true)] {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(stem) = name.strip_suffix(".webp") else {
                continue;
            };
            let Some((hex, px)) = stem.split_once('_') else {
                continue;
            };
            if !wanted.contains(hex) || px.is_empty() || !px.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(size_px) = px.parse::<u32>() else {
                continue;
            };
            found.push(CachedFile {
                path: entry.path(),
                size_px,
                pinned,
                hash: hex.to_string(),
            });
        }
    }
    found
}

fn host_allowed(host: &str, allowed: &[String]) -> bool {
    let host = host.to_ascii_lowercase();
    allowed
        .iter()
        .any(|a| host == *a || host.ends_with(&format!(".{a}")))
}

fn check_url(url: &str, allowed_hosts: &[String], allow_http: bool) -> anyhow::Result<()> {
    let parsed = reqwest::Url::parse(url).context("geçersiz görsel adresi")?;
    match parsed.scheme() {
        "https" => {}
        "http" if allow_http => {}
        _ => bail!("yalnızca https adresleri desteklenir"),
    }
    if !parsed
        .host_str()
        .is_some_and(|h| host_allowed(h, allowed_hosts))
    {
        bail!("bu görsel sunucusuna izin verilmiyor");
    }
    Ok(())
}

fn decode(bytes: &[u8]) -> anyhow::Result<DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .context("görsel biçimi anlaşılamadı")?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let img = reader.decode().context("görsel çözülemedi")?;
    if img.width() == 0 || img.height() == 0 {
        bail!("görsel boş");
    }
    Ok(img)
}

/// YouTube'un 4:3 küçük resim ailesi (`default`, `hqdefault`, `sddefault`, `0`-`3`, `hq1`,
/// `sd1` …) 16:9 görüntüyü alt ve üstte siyah bantlarla verir. Yalnız bu adresler, görsel 4:3 ise
/// ve iki şerit de neredeyse siyahsa ortadaki 16:9 alana kesilir: gerçek 4:3 videolar, başka
/// adresler ve oranlar olduğu gibi kalır.
fn crop_ytimg_letterbox(url: &str, img: DynamicImage) -> DynamicImage {
    if !is_ytimg_4_3(url) {
        return img;
    }
    let (w, h) = (img.width(), img.height());
    // Tam 4:3 (480x360) ya da önbellekte küçültülmüş hâli (yuvarlama payı en çok 4).
    if w < 32 || (4 * h as i64 - 3 * w as i64).abs() > 4 {
        return img;
    }
    let content_h = ((w as u64 * 9 + 8) / 16) as u32;
    if content_h == 0 || content_h >= h {
        return img;
    }
    let top = (h - content_h) / 2;
    if !strips_are_black(&img, top, h - top - content_h) {
        return img;
    }
    img.crop_imm(0, top, w, content_h)
}

/// Üst `top` ve alt `bottom` satırlık şeritler neredeyse tümüyle siyah mı. İçeriğe komşu satır
/// (JPEG ve küçültme bulanıklığı) sayılmaz; piksellerin en çok yüzde 2'si açık olabilir.
fn strips_are_black(img: &DynamicImage, top: u32, bottom: u32) -> bool {
    let (w, h) = (img.width(), img.height());
    let black = |rows: std::ops::Range<u32>| {
        let total = u64::from(w) * rows.len() as u64;
        let lit = rows
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| img.get_pixel(x, y).0[..3].iter().any(|&c| c > 32))
            .count() as u64;
        lit * 50 <= total
    };
    black(0..top.saturating_sub(1).max(1).min(h))
        && black((h - bottom.saturating_sub(1).max(1).min(h))..h)
}

fn is_ytimg_4_3(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else {
        return false;
    };
    let ytimg = u.host_str().is_some_and(|h| {
        h.strip_suffix(".ytimg.com")
            .is_some_and(|s| s.starts_with('i') && s[1..].bytes().all(|b| b.is_ascii_digit()))
    });
    if u.scheme() != "https" || !ytimg {
        return false;
    }
    let mut seg = u.path_segments().into_iter().flatten();
    let (Some("vi" | "vi_webp"), Some(id), Some(file), None) =
        (seg.next(), seg.next(), seg.next(), seg.next())
    else {
        return false;
    };
    let Some((name, "jpg" | "webp")) = file.rsplit_once('.') else {
        return false;
    };
    !id.is_empty()
        && matches!(
            name.strip_suffix("_live").unwrap_or(name),
            "default"
                | "hqdefault"
                | "sddefault"
                | "0"
                | "1"
                | "2"
                | "3"
                | "hq1"
                | "hq2"
                | "hq3"
                | "sd1"
                | "sd2"
                | "sd3"
        )
}

fn fit_within(img: DynamicImage, size_px: u32) -> RgbaImage {
    let size_px = size_px.max(1);
    if img.width() > size_px || img.height() > size_px {
        img.resize(size_px, size_px, FilterType::Triangle)
            .to_rgba8()
    } else {
        img.to_rgba8()
    }
}

// --- Blur ---

/// Box widths for an `n`-pass box blur approximating a Gaussian.
fn box_sizes(sigma: f32, n: usize) -> Vec<usize> {
    let nf = n as f32;
    let ideal = (12.0 * sigma * sigma / nf + 1.0).sqrt();
    let mut wl = ideal.floor() as usize;
    if wl.is_multiple_of(2) {
        wl -= 1;
    }
    let wu = wl + 2;
    let (wlf, nfl) = (wl as f32, nf);
    let m = ((12.0 * sigma * sigma - nfl * wlf * wlf - 4.0 * nfl * wlf - 3.0 * nfl)
        / (-4.0 * wlf - 4.0))
        .round() as usize;
    (0..n).map(|i| if i < m { wl } else { wu }).collect()
}

/// Single-axis box blur with a sliding sum (edges are clamped).
fn box_blur_axis(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize, horizontal: bool) {
    let (lines, len, line_stride, step) = if horizontal {
        (h, w, w * 4, 4)
    } else {
        (w, h, 4, w * 4)
    };
    let window = (2 * r + 1) as u32;
    for line in 0..lines {
        let base = line * line_stride;
        let at = |i: isize| -> usize {
            let i = i.clamp(0, len as isize - 1) as usize;
            base + i * step
        };
        for c in 0..3 {
            let mut sum: u32 = 0;
            for k in -(r as isize)..=(r as isize) {
                sum += src[at(k) + c] as u32;
            }
            for i in 0..len as isize {
                dst[base + i as usize * step + c] = ((sum + window / 2) / window) as u8;
                sum += src[at(i + r as isize + 1) + c] as u32;
                sum -= src[at(i - r as isize) + c] as u32;
            }
        }
    }
}

pub(crate) fn blur_and_darken(src: &RgbaImage, sigma: f32, darken: f32) -> RgbaImage {
    let (w, h) = (src.width() as usize, src.height() as usize);
    if w == 0 || h == 0 {
        return src.clone();
    }
    let mut a = src.as_raw().clone();
    let mut b = vec![0u8; a.len()];
    for size in box_sizes(sigma, 3) {
        let r = size / 2;
        box_blur_axis(&a, &mut b, w, h, r, true);
        box_blur_axis(&b, &mut a, w, h, r, false);
    }
    for px in a.as_chunks_mut::<4>().0 {
        for c in &mut px[..3] {
            *c = (*c as f32 * darken).round() as u8;
        }
        px[3] = 255;
    }
    RgbaImage::from_raw(w as u32, h as u32, a).expect("boyutlar tutarlı")
}

#[cfg(test)]
mod letterbox_tests {
    use super::*;

    fn img(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgba8(RgbaImage::from_pixel(w, h, image::Rgba([1, 2, 3, 255])))
    }
    const HQ: &str = "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg";

    #[test]
    fn hqdefault_4_3_is_cropped_to_16_9_center() {
        let mut src = RgbaImage::from_pixel(480, 360, image::Rgba([0, 0, 0, 255]));
        src.put_pixel(10, 45, image::Rgba([9, 9, 9, 255]));
        let out = crop_ytimg_letterbox(HQ, DynamicImage::ImageRgba8(src)).to_rgba8();
        assert_eq!(out.dimensions(), (480, 270));
        assert_eq!(out.get_pixel(10, 0).0, [9, 9, 9, 255]);
    }

    #[test]
    fn other_urls_are_untouched() {
        for u in [
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg",
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg/x",
            "https://i.ytimg.com/vi//hqdefault.jpg",
            "https://evil.example/vi/dQw4w9WgXcQ/hqdefault.jpg",
            "http://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg",
            "https://lh3.googleusercontent.com/abc=w544-h544",
            "not a url",
        ] {
            assert_eq!(crop_ytimg_letterbox(u, img(480, 360)).height(), 360, "{u}");
        }
    }

    #[test]
    fn every_4_3_variant_with_bars_is_cropped() {
        for u in [
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/sddefault.jpg?sqp=-oaymwE&rs=x",
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/default.jpg",
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/0.jpg",
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hq2.jpg",
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault_live.jpg",
            "https://i.ytimg.com/vi_webp/dQw4w9WgXcQ/sddefault.webp",
            "https://i9.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg",
        ] {
            let out = crop_ytimg_letterbox(u, img(640, 480));
            assert_eq!((out.width(), out.height()), (640, 360), "{u}");
        }
        for u in [
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg",
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hq720.jpg",
        ] {
            assert_eq!(crop_ytimg_letterbox(u, img(640, 480)).height(), 480, "{u}");
        }
    }

    #[test]
    fn a_real_4_3_picture_is_never_cropped() {
        // Üst ya da alt şeritlerden biri resim taşıyorsa bant yoktur.
        for rows in [0..45, 315..360] {
            let mut src = RgbaImage::from_pixel(480, 360, image::Rgba([0, 0, 0, 255]));
            for y in rows {
                for x in 0..480 {
                    src.put_pixel(x, y, image::Rgba([120, 90, 60, 255]));
                }
            }
            let out = crop_ytimg_letterbox(HQ, DynamicImage::ImageRgba8(src));
            assert_eq!(out.height(), 360);
        }
    }

    #[test]
    fn non_4_3_sizes_are_left_alone() {
        for (w, h) in [
            (480, 480),
            (1280, 720),
            (480, 270),
            (480, 300),
            (3, 2),
            (2, 1),
        ] {
            let out = crop_ytimg_letterbox(HQ, img(w, h));
            assert_eq!((out.width(), out.height()), (w, h), "{w}x{h}");
        }
    }

    #[test]
    fn crop_height_is_rounded_not_truncated() {
        // (genişlik, yükseklik) -> beklenen kırpılmış yükseklik: w*9/16 yuvarlanmış.
        for (w, h, want) in [
            (20, 15, 11),
            (480, 360, 270),
            (640, 480, 360),
            (300, 225, 169),
            (479, 359, 269), // 4:3'ün küçültülmüş, yuvarlanmış hâli
            (120, 90, 68),
        ] {
            let out = crop_ytimg_letterbox(HQ, img(w, h));
            assert_eq!((out.width(), out.height()), (w, want), "{w}x{h}");
        }
    }

    #[test]
    fn old_bar_cached_and_pinned_thumbnails_are_cropped_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().to_path_buf(), 1 << 20);
        let old = RgbaImage::from_pixel(300, 225, image::Rgba([0, 0, 0, 255]));
        let stem = ImageCache::file_stem(HQ, "300");
        // Eski önbellek girdisi (bantlı, 4:3) diskte.
        cache.store_disk(&dir.path().join(format!("{stem}.webp")), &old);
        let got = cache.get_or_fetch(HQ, 300).unwrap();
        assert_eq!(got.dimensions(), (300, 169));
        // Sabitlenmiş (çevrimdışı) kopya da aynı şekilde kırpılır.
        let dir2 = tempfile::tempdir().unwrap();
        let cache2 = ImageCache::new(dir2.path().to_path_buf(), 1 << 20);
        let pinned = cache2.pinned_path(&stem);
        std::fs::create_dir_all(pinned.parent().unwrap()).unwrap();
        cache2.store_disk(&pinned, &old);
        let got = cache2.get_or_fetch(HQ, 300).unwrap();
        assert_eq!(got.dimensions(), (300, 169));
    }
}

#[cfg(test)]
mod cached_files_tests {
    use super::*;

    const A: &str = "https://i.ytimg.com/vi/aaaaaaaaaaa/hqdefault.jpg";
    const B: &str = "https://i.ytimg.com/vi/bbbbbbbbbbb/hqdefault.jpg";

    fn px() -> RgbaImage {
        RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255]))
    }

    #[test]
    fn finds_regular_and_pinned_sizes_of_the_asked_urls_only() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().to_path_buf(), 1 << 20);
        cache.put(A, 128, &px(), false).unwrap();
        cache.put(A, 800, &px(), true).unwrap();
        cache.put(B, 512, &px(), false).unwrap();
        let mut got = cached_files(dir.path(), &[A.to_string()]);
        got.sort_by_key(|f| f.size_px);
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].size_px, got[0].pinned), (128, false));
        assert_eq!((got[1].size_px, got[1].pinned), (800, true));
        assert!(got.iter().all(|f| f.path.is_file()));
        assert!(cached_files(dir.path(), &["https://x.example/none".into()]).is_empty());
    }

    #[test]
    fn ignores_backgrounds_temp_files_and_foreign_names() {
        let dir = tempfile::tempdir().unwrap();
        let hex = ImageCache::file_stem(A, "");
        for name in [
            format!("{hex}bg.webp"),
            format!("{hex}bg_320.webp"),
            format!("{hex}128.webp.tmp1-2"),
            format!("{hex}12x.webp"),
            format!("{hex}.webp"),
            format!("{hex}99999999999999999999.webp"),
            "notes.txt".to_string(),
        ] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        assert!(cached_files(dir.path(), &[A.to_string()]).is_empty());
        std::fs::write(dir.path().join(format!("{hex}256.webp")), b"x").unwrap();
        assert_eq!(cached_files(dir.path(), &[A.to_string()]).len(), 1);
    }

    #[test]
    fn a_missing_folder_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(cached_files(&dir.path().join("yok"), &[A.to_string()]).is_empty());
    }

    #[test]
    fn with_limit_keeps_a_larger_budget_than_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::with_limit(dir.path().to_path_buf(), 1 << 20, 1 << 40);
        assert_eq!(cache.disk_limit(), 1 << 40);
        assert!(cache.allows(A));
        assert!(!cache.allows("http://i.ytimg.com/a.jpg"));
        assert!(!cache.allows("https://evil.example/a.jpg"));
    }
}
