//! Kapak ve zemin görselleri: ağ, disk ve çözme işi ayrı bir iş parçacığında yapılır;
//! arayüze yalnızca hazır piksel tamponu gider (`slint::Image` UI iş parçacığında kurulur).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded, unbounded};
use flowy_store::ImageCache;
use image::RgbaImage;
use slint::{Rgba8Pixel, SharedPixelBuffer};

/// Kapak yokken kullanılan vurgu (kehribar `#E6B980`).
pub const DEFAULT_ACCENT: (u8, u8, u8) = (0xE6, 0xB9, 0x80);

/// Bellek önbelleği sınırı (kapaklar + zeminler, çözülmüş). Arayüz kendi ArtCache'ini
/// tuttuğu için burada yalnız kısa bir tampon gerekir; disk önbelleği yeniden çözmeyi ucuz tutar.
const MEM_LIMIT: usize = 1024 * 1024;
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

/// Zemin hedef ortalama parlaklığı (0..1, sRGB değerlerinden Rec.709 ağırlıklı).
pub const BG_TARGET_LUMA: f32 = 0.15;
/// Koyu kapakları en çok bu kadar aydınlat (gürültü büyümesin).
const BG_MAX_LIFT: f32 = 3.0;
/// Renk doygunluğunu hafifçe artır (gri ekseninden uzaklaştırma çarpanı).
const BG_SATURATION: f32 = 1.3;

fn luma(p: &[u8]) -> f32 {
    (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 255.0
}

/// RGBA piksellerinin ortalama parlaklığı (0..1).
pub fn mean_luma(px: &[u8]) -> f32 {
    let (chunks, _) = px.as_chunks::<4>();
    if chunks.is_empty() {
        return 0.0;
    }
    chunks.iter().map(|p| luma(p)).sum::<f32>() / chunks.len() as f32
}

/// Bulanık zemini "karanlık ama renkli oda"ya getirir: ortalama parlaklık
/// [`BG_TARGET_LUMA`]'ya ölçeklenir (koyu kapaklar en çok 3 kat aydınlatılır), renk tonu
/// korunur ve doygunluk biraz artırılır. Açık kapaklar griye değil koyu tona döner.
pub fn normalize_background(px: &mut [u8]) {
    let mean = mean_luma(px);
    if mean <= f32::EPSILON {
        return;
    }
    let k = (BG_TARGET_LUMA / mean).min(BG_MAX_LIFT);
    let (chunks, _) = px.as_chunks_mut::<4>();
    for p in chunks {
        let scaled = [p[0] as f32 * k, p[1] as f32 * k, p[2] as f32 * k];
        let y = 0.2126 * scaled[0] + 0.7152 * scaled[1] + 0.0722 * scaled[2];
        for c in 0..3 {
            p[c] = (y + (scaled[c] - y) * BG_SATURATION)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
}

fn to_buffer(img: &RgbaImage) -> SharedPixelBuffer<Rgba8Pixel> {
    SharedPixelBuffer::clone_from_slice(img.as_raw(), img.width(), img.height())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Cover,
    Background(u32),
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
    limits: Sender<u64>,
}

impl ImageLoader {
    /// `ImageCache` iş parçacığında kurulur (başlangıçtaki disk temizliği UI'yi bekletmez).
    /// Aynı önbelleği paylaşan küçük resim yükleyicisi de döner.
    pub fn spawn(
        dir: PathBuf,
        disk_limit: u64,
        on_done: impl Fn(ImageResult) + Send + 'static,
        on_thumb: impl Fn(ThumbResult) + Send + Sync + 'static,
    ) -> (ImageLoader, ThumbLoader) {
        let (tx, rx) = unbounded::<Job>();
        let (ttx, trx) = bounded::<ThumbJob>(THUMB_QUEUE);
        let (limits, limit_rx) = unbounded();
        let generation = Arc::new(AtomicU64::new(0));
        let tgen = generation.clone();
        let _ = std::thread::Builder::new()
            .name("flowy-images".into())
            .spawn(move || {
                let cache = ImageCache::new(dir, MEM_LIMIT);
                let first = limit_rx.try_iter().last().unwrap_or(disk_limit);
                let cache = Arc::new(cache.with_disk_limit(first));
                let prune_cache = cache.clone();
                let _ = std::thread::Builder::new()
                    .name("flowy-image-prune".into())
                    .spawn(move || apply_disk_limits(&prune_cache, limit_rx));
                let on_thumb = Arc::new(on_thumb);
                for i in 0..THUMB_WORKERS {
                    let (cache, trx, tgen, on_thumb) =
                        (cache.clone(), trx.clone(), tgen.clone(), on_thumb.clone());
                    let _ = std::thread::Builder::new()
                        .name(format!("flowy-thumbs-{i}"))
                        .spawn(move || run_thumbs(&cache, &trx, &tgen, &*on_thumb));
                }
                run(&cache, &rx, &on_done);
            });
        (
            ImageLoader { tx, limits },
            ThumbLoader {
                tx: ttx,
                generation,
            },
        )
    }

    /// Disk sınırını arka planda uygular; aşıldıysa en eski görseller silinir.
    pub fn set_disk_limit(&self, bytes: u64) {
        let _ = self.limits.send(bytes);
    }

    pub fn request(&self, key: &str, url: &str, kind: ImageKind) {
        let _ = self.tx.send(Job {
            key: key.to_string(),
            url: url.to_string(),
            kind,
        });
    }
}

/// Tek iş parçacığı biriken sınır değişikliklerinden yalnız sonuncusunu uygular.
fn apply_disk_limits(cache: &ImageCache, limits: Receiver<u64>) {
    while let Ok(first) = limits.recv() {
        cache.set_disk_limit(limits.try_iter().last().unwrap_or(first));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_queued_disk_limit_wins() {
        let path = std::env::temp_dir().join(format!("flowy-image-limit-{}", std::process::id()));
        let cache = ImageCache::new(path, MEM_LIMIT);
        let (tx, rx) = unbounded();
        tx.send(100).unwrap();
        tx.send(10_000).unwrap();
        drop(tx);

        apply_disk_limits(&cache, rx);

        assert_eq!(cache.disk_limit(), 10_000);
    }
}

/// Liste/kart küçük resimleri için paralel iş parçacığı sayısı (biri yavaşsa diğerleri sürer).
const THUMB_WORKERS: usize = 3;

/// Bekleyen küçük resim isteği sınırı. Dolunca yeni istek reddedilir (UI bekletilmez);
/// satır yeniden görününce tekrar ister.
pub const THUMB_QUEUE: usize = 512;

struct ThumbJob {
    url: String,
    px: u32,
    generation: u64,
}

/// Küçük resim sonucu. `buffer` yoksa alınamadı ya da istek eskidiği için atlandı.
pub struct ThumbResult {
    pub url: String,
    pub px: u32,
    pub buffer: Option<SharedPixelBuffer<Rgba8Pixel>>,
    /// Yalnız büyük görsellerde (başlık rengi) hesaplanır.
    pub accent: Option<(u8, u8, u8)>,
}

/// Bu boyuttaki istekler sayfa değişince atlanmaz ve vurgu rengi hesaplanır.
pub const LARGE_PX: u32 = 480;

/// Küçük resim yükleyici: istekler birleştirilmez, sayfa değişince (`bump`) eski sayfanın
/// henüz başlamamış istekleri atlanır.
#[derive(Clone)]
pub struct ThumbLoader {
    tx: Sender<ThumbJob>,
    generation: Arc<AtomicU64>,
}

impl ThumbLoader {
    /// İsteği sıraya koyar; sıra doluysa `false` (istek bırakılır).
    pub fn request(&self, url: &str, px: u32) -> bool {
        self.send(url, px, self.generation.load(Ordering::Relaxed))
    }

    /// Sayfadan bağımsız satırlar (kuyruk çekmecesi, palet): sayfa değişince atlanmaz.
    pub fn request_sticky(&self, url: &str, px: u32) -> bool {
        self.send(url, px, u64::MAX)
    }

    fn send(&self, url: &str, px: u32, generation: u64) -> bool {
        match self.tx.try_send(ThumbJob {
            url: url.to_string(),
            px,
            generation,
        }) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                crate::warn("küçük resim sırası dolu; istek bırakıldı");
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }

    /// Sayfa değişti: kuyruktaki eski istekler atlanır.
    pub fn bump(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
    }
}

fn run_thumbs(
    cache: &ImageCache,
    rx: &Receiver<ThumbJob>,
    generation: &AtomicU64,
    on_done: &(dyn Fn(ThumbResult) + Send + Sync),
) {
    while let Ok(job) = rx.recv() {
        // Büyük kapaklar (detay, Şimdi Çalıyor) sayfa değişince iptal edilmez.
        let stale = job.px < LARGE_PX && job.generation < generation.load(Ordering::Relaxed);
        let (buffer, accent) = if stale {
            (None, None)
        } else {
            match cache.get_or_fetch(&job.url, job.px) {
                Ok(img) => {
                    let accent = (job.px >= LARGE_PX).then(|| accent_from_rgba(img.as_raw()));
                    (Some(to_buffer(&img)), accent)
                }
                Err(e) => {
                    crate::warn(format!("küçük resim alınamadı: {e:#}"));
                    (None, None)
                }
            }
        };
        on_done(ThumbResult {
            url: job.url,
            px: job.px,
            buffer,
            accent,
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
                ImageKind::Background(_) => bg = Some(job),
            }
        }
        for job in [cover, bg].into_iter().flatten() {
            let res = match job.kind {
                ImageKind::Cover => cache.get_or_fetch(&job.url, COVER_PX),
                ImageKind::Background(px) => cache.blurred_background_at(&job.url, px),
            };
            let (buffer, accent) = match res {
                Ok(img) => {
                    let accent = if job.kind == ImageKind::Cover {
                        accent_from_rgba(img.as_raw())
                    } else {
                        DEFAULT_ACCENT
                    };
                    let buffer = if matches!(job.kind, ImageKind::Background(_)) {
                        let mut px = img.as_raw().clone();
                        normalize_background(&mut px);
                        SharedPixelBuffer::clone_from_slice(&px, img.width(), img.height())
                    } else {
                        to_buffer(&img)
                    };
                    (Some(buffer), accent)
                }
                Err(e) => {
                    crate::warn(format!("görsel alınamadı: {e:#}"));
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
