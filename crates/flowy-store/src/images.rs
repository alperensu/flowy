//! Image cache: byte-bounded in-memory LRU plus webp files on disk.
//!
//! `get_or_fetch` does network and disk I/O; call it from a background
//! thread, never the UI thread.

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, bail};
use image::{DynamicImage, RgbaImage, imageops::FilterType};
use sha2::{Digest, Sha256};

const MAX_DOWNLOAD_BYTES: u64 = 10 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const BACKGROUND_PX: u32 = 640;
const BLUR_SIGMA: f32 = 40.0;
/// Darkening: brightness is scaled by this factor (35% darker).
const DARKEN_FACTOR: f32 = 0.65;
/// Decode limit (guards against corrupt or huge images).
const MAX_DIMENSION: u32 = 16_384;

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

pub struct ImageCache {
    dir: PathBuf,
    allowed_hosts: Vec<String>,
    mem: Mutex<Lru>,
    client: OnceLock<reqwest::blocking::Client>,
}

impl ImageCache {
    pub fn new(dir: PathBuf, mem_limit_bytes: usize) -> ImageCache {
        ImageCache {
            dir,
            allowed_hosts: Vec::new(),
            mem: Mutex::new(Lru {
                map: HashMap::new(),
                order: VecDeque::new(),
                bytes: 0,
                limit: mem_limit_bytes,
            }),
            client: OnceLock::new(),
        }
    }

    /// Restricts fetching to hosts equal to, or subdomains of, one of `hosts`
    /// (e.g. `ytimg.com`). Applies to the initial URL and to every redirect.
    /// Without an allowlist any http(s) host is accepted.
    pub fn with_allowed_hosts(mut self, hosts: Vec<String>) -> ImageCache {
        self.allowed_hosts = hosts.into_iter().map(|h| h.to_ascii_lowercase()).collect();
        self
    }

    fn file_stem(url: &str, suffix: &str) -> String {
        let digest = Sha256::digest(url.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        format!("{hex}_{suffix}")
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

    /// Memory first, then disk (`sha256(url)_size.webp`), then network.
    /// The image is downscaled to fit `size_px` (never upscaled).
    pub fn get_or_fetch(&self, url: &str, size_px: u32) -> anyhow::Result<Arc<RgbaImage>> {
        check_url(url, &self.allowed_hosts)?;
        let stem = Self::file_stem(url, &size_px.to_string());
        if let Some(img) = self.mem_get(&stem) {
            return Ok(img);
        }
        let path = self.dir.join(format!("{stem}.webp"));
        if let Some(img) = load_disk(&path) {
            let img = Arc::new(img);
            self.mem_put(&stem, &img);
            return Ok(img);
        }
        let bytes = self.download(url)?;
        let decoded = decode(&bytes)?;
        let img = Arc::new(fit_within(decoded, size_px));
        self.store_disk(&path, &img);
        self.mem_put(&stem, &img);
        Ok(img)
    }

    /// Downscaled to 640 px, blurred with sigma 40, darkened by 35%.
    /// The result is cached under a separate key (`..._bg`).
    ///
    /// The blur is a 3-pass box blur approximating a Gaussian.
    pub fn blurred_background(&self, url: &str) -> anyhow::Result<Arc<RgbaImage>> {
        check_url(url, &self.allowed_hosts)?;
        let stem = Self::file_stem(url, "bg");
        if let Some(img) = self.mem_get(&stem) {
            return Ok(img);
        }
        let path = self.dir.join(format!("{stem}.webp"));
        if let Some(img) = load_disk(&path) {
            let img = Arc::new(img);
            self.mem_put(&stem, &img);
            return Ok(img);
        }
        let source = self.get_or_fetch(url, BACKGROUND_PX)?;
        let img = Arc::new(blur_and_darken(&source, BLUR_SIGMA, DARKEN_FACTOR));
        self.store_disk(&path, &img);
        self.mem_put(&stem, &img);
        Ok(img)
    }

    fn client(&self) -> anyhow::Result<&reqwest::blocking::Client> {
        if let Some(c) = self.client.get() {
            return Ok(c);
        }
        let mut builder = reqwest::blocking::Client::builder();
        if !self.allowed_hosts.is_empty() {
            let hosts = self.allowed_hosts.clone();
            builder = builder.redirect(reqwest::redirect::Policy::custom(move |attempt| {
                let allowed = attempt
                    .url()
                    .host_str()
                    .is_some_and(|h| host_allowed(h, &hosts));
                if allowed && attempt.previous().len() < 5 {
                    attempt.follow()
                } else {
                    attempt.error("redirect to a disallowed host")
                }
            }));
        }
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
        let ok = img.save_with_format(&tmp, image::ImageFormat::WebP).is_ok();
        if ok {
            if std::fs::rename(&tmp, path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn host_allowed(host: &str, allowed: &[String]) -> bool {
    let host = host.to_ascii_lowercase();
    allowed
        .iter()
        .any(|a| host == *a || host.ends_with(&format!(".{a}")))
}

fn check_url(url: &str, allowed_hosts: &[String]) -> anyhow::Result<()> {
    let parsed = reqwest::Url::parse(url).context("geçersiz görsel adresi")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!("yalnızca http(s) adresleri desteklenir");
    }
    if !allowed_hosts.is_empty()
        && !parsed
            .host_str()
            .is_some_and(|h| host_allowed(h, allowed_hosts))
    {
        bail!("bu görsel sunucusuna izin verilmiyor");
    }
    Ok(())
}

fn load_disk(path: &std::path::Path) -> Option<RgbaImage> {
    let bytes = std::fs::read(path).ok()?;
    match decode(&bytes) {
        Ok(img) => Some(img.to_rgba8()),
        Err(_) => {
            // Corrupt cache file: delete it so it gets downloaded again.
            let _ = std::fs::remove_file(path);
            None
        }
    }
}

fn decode(bytes: &[u8]) -> anyhow::Result<DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .context("görsel biçimi anlaşılamadı")?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DIMENSION);
    limits.max_image_height = Some(MAX_DIMENSION);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().context("görsel çözülemedi")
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
