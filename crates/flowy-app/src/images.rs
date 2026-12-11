//! Kapak ve zemin görselleri: ağ, disk ve çözme işi ayrı bir iş parçacığında yapılır;
//! arayüze yalnızca hazır piksel tamponu gider (`slint::Image` UI iş parçacığında kurulur).

use std::path::PathBuf;
use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender, unbounded};
use flowy_store::ImageCache;
use image::RgbaImage;
use slint::{Rgba8Pixel, SharedPixelBuffer};

/// Kapak yokken kullanılan vurgu (kehribar `#E6B980`).
pub const DEFAULT_ACCENT: (u8, u8, u8) = (0xE6, 0xB9, 0x80);

/// Bellek önbelleği sınırı (kapaklar + zeminler).
const MEM_LIMIT: usize = 24 * 1024 * 1024;
/// Çalar çubuğundaki kapak 56 px; yüksek DPI için iki katı.
pub const COVER_PX: u32 = 128;

const MIN_LIGHTNESS: f32 = 0.68;
const MAX_LIGHTNESS: f32 = 0.74;
const MAX_SATURATION: f32 = 0.55;
const GREEN_MAX_SATURATION: f32 = 0.30;
const MIN_CHROMA: f32 = 0.08;

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let l = (mx + mn) / 2.0;
    let d = mx - mn;
    if d <= f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs()).max(f32::EPSILON);
    let h = if mx == r {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if mx == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, s.min(1.0), l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to = |v: f32| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    (to(r), to(g), to(b))
}

/// RGBA piksellerinden koyu zeminde okunur bir vurgu rengi türetir.
///
/// Ton, renkli piksellerin (kroma ağırlıklı) ortalamasıdır; gri kapaklarda varsayılan döner.
/// Açıklık 0.68–0.74'e, doygunluk en fazla 0.55'e kıstırılır; yeşil tonlarda (125–155°)
/// doygunluk en fazla 0.30 olur.
pub fn accent_from_rgba(px: &[u8]) -> (u8, u8, u8) {
    let n = px.len() / 4;
    if n == 0 {
        return DEFAULT_ACCENT;
    }
    let step = (n / 4096).max(1);
    let (mut hx, mut hy, mut ws, mut wsum, mut lsum, mut count) =
        (0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
    for p in px.as_chunks::<4>().0.iter().step_by(step) {
        if p[3] < 128 {
            continue;
        }
        let (h, s, l) = rgb_to_hsl(p[0], p[1], p[2]);
        let chroma = s * (1.0 - (2.0 * l - 1.0).abs());
        count += 1.0;
        lsum += l;
        if chroma < 0.02 {
            continue;
        }
        let rad = h.to_radians();
        hx += rad.cos() * chroma;
        hy += rad.sin() * chroma;
        ws += s * chroma;
        wsum += chroma;
    }
    if count == 0.0 || wsum / count < MIN_CHROMA {
        return DEFAULT_ACCENT;
    }
    let hue = hy.atan2(hx).to_degrees().rem_euclid(360.0);
    let mut sat = (ws / wsum).min(MAX_SATURATION);
    if (125.0..=155.0).contains(&hue) {
        sat = sat.min(GREEN_MAX_SATURATION);
    }
    let light = (lsum / count).clamp(MIN_LIGHTNESS, MAX_LIGHTNESS);
    hsl_to_rgb(hue, sat, light)
}

fn to_buffer(img: &RgbaImage) -> SharedPixelBuffer<Rgba8Pixel> {
    SharedPixelBuffer::clone_from_slice(img.as_raw(), img.width(), img.height())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Cover,
    Background,
}

struct Job {
    key: String,
    url: String,
    kind: ImageKind,
}

/// Arka plandan gelen hazır görsel. `key` hangi şarkı için istendiğini söyler.
pub struct ImageResult {
    pub key: String,
    pub kind: ImageKind,
    pub buffer: Option<SharedPixelBuffer<Rgba8Pixel>>,
    pub accent: (u8, u8, u8),
}

/// Görsel yükleyici: tek iş parçacığı, her tür için yalnız en son istek işlenir.
#[derive(Clone)]
pub struct ImageLoader {
    tx: Sender<Job>,
}

impl ImageLoader {
    /// `ImageCache` iş parçacığında kurulur (başlangıçtaki disk temizliği UI'yi bekletmez).
    pub fn spawn(dir: PathBuf, on_done: impl Fn(ImageResult) + Send + 'static) -> ImageLoader {
        let (tx, rx) = unbounded::<Job>();
        let _ = std::thread::Builder::new()
            .name("flowy-images".into())
            .spawn(move || {
                let cache = Arc::new(ImageCache::new(dir, MEM_LIMIT));
                run(&cache, &rx, &on_done);
            });
        ImageLoader { tx }
    }

    pub fn request(&self, key: &str, url: &str, kind: ImageKind) {
        let _ = self.tx.send(Job {
            key: key.to_string(),
            url: url.to_string(),
            kind,
        });
    }
}

fn run(cache: &ImageCache, rx: &Receiver<Job>, on_done: &dyn Fn(ImageResult)) {
    while let Ok(first) = rx.recv() {
        // Biriken isteklerden her tür için yalnız sonuncusu.
        let mut cover = None;
        let mut bg = None;
        for job in std::iter::once(first).chain(rx.try_iter()) {
            match job.kind {
                ImageKind::Cover => cover = Some(job),
                ImageKind::Background => bg = Some(job),
            }
        }
        for job in [cover, bg].into_iter().flatten() {
            let res = match job.kind {
                ImageKind::Cover => cache.get_or_fetch(&job.url, COVER_PX),
                ImageKind::Background => cache.blurred_background(&job.url),
            };
            let (buffer, accent) = match res {
                Ok(img) => {
                    let accent = if job.kind == ImageKind::Cover {
                        accent_from_rgba(img.as_raw())
                    } else {
                        DEFAULT_ACCENT
                    };
                    (Some(to_buffer(&img)), accent)
                }
                Err(e) => {
                    eprintln!("flowy: görsel alınamadı: {e:#}");
                    (None, DEFAULT_ACCENT)
                }
            };
            on_done(ImageResult {
                key: job.key,
                kind: job.kind,
                buffer,
                accent,
            });
        }
    }
}
