//! Kapak ve zemin görselleri: ağ, disk ve çözme işi ayrı bir iş parçacığında yapılır;
//! arayüze yalnızca hazır piksel tamponu gider (`slint::Image` UI iş parçacığında kurulur).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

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

/// Hafif mod: küçük resmin ekranda kaplayacağı mantıksal boyut ve köşe yarıçapı oranı.
/// Satır kapağı 36 px (köşe 6), kart kapağı 152 px (köşe 8). Başka boyutlar olduğu gibi kalır.
const ROW_LOGICAL_PX: f32 = 36.0;
const ROW_CORNER: f32 = 6.0 / 36.0;
const CARD_LOGICAL_PX: f32 = 152.0;
const CARD_CORNER: f32 = 8.0 / 152.0;
const ROW_REQUEST_PX: u32 = 72;
const CARD_REQUEST_PX: u32 = 160;

/// Bir küçük resim isteğinin nasıl karşılanacağı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtPlan {
    /// Önbellekten/ağdan istenecek kenar uzunluğu (piksel).
    pub fetch_px: u32,
    /// Köşelere işlenecek yarıçap (piksel); 0 ise köşe yuvarlanmaz.
    pub corner_px: u32,
}

/// Hafif modda (Skia software) kapak, ekranda görüneceği fiziksel boyuta (mantıksal boyut x DPI
/// ölçeği) önceden küçültülür ve köşeleri görsele işlenir: çizimde ne ölçekleme ne de yuvarlak
/// kırpma gerekir. Hafif mod değilse ya da boyut tanınmıyorsa istek değişmez.
pub fn plan_art(requested_px: u32, scale: f32, light: bool) -> ArtPlan {
    let keep = ArtPlan {
        fetch_px: requested_px,
        corner_px: 0,
    };
    if !light {
        return keep;
    }
    let (logical, corner) = match requested_px {
        ROW_REQUEST_PX => (ROW_LOGICAL_PX, ROW_CORNER),
        CARD_REQUEST_PX => (CARD_LOGICAL_PX, CARD_CORNER),
        _ => return keep,
    };
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let fetch_px = ((logical * scale).ceil() as u32).clamp(16, requested_px);
    ArtPlan {
        fetch_px,
        corner_px: (fetch_px as f32 * corner).round() as u32,
    }
}

/// Kare olmayan görseli ortadan kareye kırpar (`ImageFit.cover` ile aynı görünüm); köşe
/// yuvarlama kırpılan kenarlara denk gelmesin diye yuvarlamadan önce yapılır.
pub fn center_square(img: &RgbaImage) -> RgbaImage {
    let (w, h) = img.dimensions();
    let side = w.min(h);
    image::imageops::crop_imm(img, (w - side) / 2, (h - side) / 2, side, side).to_image()
}

/// Hafif mod kapağı: önce ortadan kareye kırpar, sonra kareyi `fetch_px` kenara indirir
/// (kırpılmış kenar hedefin altındaysa büyütmez) ve köşeleri hedef kenarla orantılı
/// yuvarlar. Küçültüp sonra kırpmak hedefin altında kare ve yanlış köşe oranı verirdi.
pub fn light_cover(img: &RgbaImage, fetch_px: u32, corner_px: u32) -> RgbaImage {
    let mut square = center_square(img);
    let side = square.width();
    let target = fetch_px.min(side).max(1);
    if side != target {
        square = image::imageops::resize(
            &square,
            target,
            target,
            image::imageops::FilterType::Triangle,
        );
    }
    let corner = (corner_px as f32 * target as f32 / fetch_px.max(1) as f32).round() as u32;
    round_corners(&mut square, corner);
    square
}

/// Kırpmadan sonra `target` karelik kenar çıksın diye önbellekten istenecek uzun kenar:
/// 16:9'a kadar kapaklar için `target * 16/9`, en çok istek boyutu.
pub fn cover_fetch_px(target: u32, requested: u32) -> u32 {
    (target * 16).div_ceil(9).min(requested).max(target)
}

/// Dört köşeyi `radius` pikselle (kenar yumuşatmalı) saydamlaştırır.
pub fn round_corners(img: &mut RgbaImage, radius: u32) {
    let (w, h) = img.dimensions();
    let r = radius.min(w / 2).min(h / 2);
    if r == 0 {
        return;
    }
    let rf = r as f32;
    for dy in 0..r {
        for dx in 0..r {
            // Köşe dairesinin merkezine uzaklık (piksel merkezi esas).
            let (fx, fy) = (rf - dx as f32 - 0.5, rf - dy as f32 - 0.5);
            let coverage = (rf - (fx * fx + fy * fy).sqrt() + 0.5).clamp(0.0, 1.0);
            if coverage >= 1.0 {
                continue;
            }
            for (x, y) in [
                (dx, dy),
                (w - 1 - dx, dy),
                (dx, h - 1 - dy),
                (w - 1 - dx, h - 1 - dy),
            ] {
                let p = img.get_pixel_mut(x, y);
                p[3] = (p[3] as f32 * coverage).round() as u8;
            }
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
    /// İş parçacığında kurulan önbellek (oyun modunda belleği bırakmak için).
    cache: Arc<std::sync::OnceLock<Arc<ImageCache>>>,
}

impl ImageLoader {
    /// `ImageCache` iş parçacığında kurulur (başlangıçtaki disk temizliği UI'yi bekletmez).
    /// Aynı önbelleği paylaşan küçük resim yükleyicisi de döner.
    pub fn spawn(
        dir: PathBuf,
        disk_limit: u64,
        light: bool,
        on_done: impl Fn(ImageResult) + Send + 'static,
        on_thumb: impl Fn(ThumbResult) + Send + Sync + 'static,
    ) -> (ImageLoader, ThumbLoader) {
        let (tx, rx) = unbounded::<Job>();
        let (ttx, trx) = bounded::<ThumbJob>(THUMB_QUEUE);
        let (limits, limit_rx) = unbounded();
        let generation = Arc::new(AtomicU64::new(0));
        let tgen = generation.clone();
        let slot = Arc::new(std::sync::OnceLock::new());
        let slot2 = slot.clone();
        let scale_milli = Arc::new(AtomicU32::new(1000));
        let tscale = scale_milli.clone();
        let _ = std::thread::Builder::new()
            .name("flowy-images".into())
            .spawn(move || {
                let cache = ImageCache::new(dir, MEM_LIMIT);
                let first = limit_rx.try_iter().last().unwrap_or(disk_limit);
                let cache = Arc::new(cache.with_disk_limit(first));
                let _ = slot2.set(cache.clone());
                let prune_cache = cache.clone();
                let _ = std::thread::Builder::new()
                    .name("flowy-image-prune".into())
                    .spawn(move || apply_disk_limits(&prune_cache, limit_rx));
                let on_thumb = Arc::new(on_thumb);
                for i in 0..THUMB_WORKERS {
                    let (cache, trx, tgen, on_thumb, tscale) = (
                        cache.clone(),
                        trx.clone(),
                        tgen.clone(),
                        on_thumb.clone(),
                        tscale.clone(),
                    );
                    let _ = std::thread::Builder::new()
                        .name(format!("flowy-thumbs-{i}"))
                        .spawn(move || run_thumbs(&cache, &trx, &tgen, &tscale, light, &*on_thumb));
                }
                run(&cache, &rx, &on_done);
            });
        (
            ImageLoader {
                tx,
                limits,
                cache: slot,
            },
            ThumbLoader {
                tx: ttx,
                generation,
                scale_milli,
            },
        )
    }

    /// Disk sınırını arka planda uygular; aşıldıysa en eski görseller silinir.
    pub fn set_disk_limit(&self, bytes: u64) {
        let _ = self.limits.send(bytes);
    }

    /// Bellekteki çözülmüş görselleri bırakır (diskteki kopyalar kalır, tembelce okunur).
    /// Bırakılan bayt sayısı.
    pub fn drop_memory(&self) -> usize {
        self.cache.get().map_or(0, |c| c.clear_memory())
    }

    /// `drop_memory`nin başka bir iş parçacığında çağrılabilen hali (oyun modu girişinde
    /// önbellek kilidi arayüz iş parçacığında beklenmesin).
    pub fn memory_releaser(&self) -> impl Fn() -> usize + Send + 'static {
        let cache = Arc::clone(&self.cache);
        move || cache.get().map_or(0, |c| c.clear_memory())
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
    /// Pencere DPI ölçeği x 1000 (arayüz yazar, çözücüler okur).
    scale_milli: Arc<AtomicU32>,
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

    /// Pencerenin DPI ölçeği (hafif modda kapaklar bu ölçekte önceden küçültülür).
    pub fn set_scale(&self, scale: f32) {
        let milli = (scale.clamp(0.5, 8.0) * 1000.0).round() as u32;
        self.scale_milli.store(milli, Ordering::Relaxed);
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
    scale_milli: &AtomicU32,
    light: bool,
    on_done: &(dyn Fn(ThumbResult) + Send + Sync),
) {
    while let Ok(job) = rx.recv() {
        // Büyük kapaklar (detay, Şimdi Çalıyor) sayfa değişince iptal edilmez.
        let stale = job.px < LARGE_PX && job.generation < generation.load(Ordering::Relaxed);
        let (buffer, accent) = if stale {
            (None, None)
        } else {
            let scale = scale_milli.load(Ordering::Relaxed) as f32 / 1000.0;
            let plan = plan_art(job.px, scale, light);
            // Köşeli planda kırpma kare kenarı hedefe yetsin diye 16:9'a kadar geniş kapak
            // için uzun kenar hedefin 16/9 katı alınır (istek boyutunu aşmaz): 1x satır 64 px
            // (72 yerine, ~%21 az piksel), kart 160 px (zaten tavan).
            let fetch = if plan.corner_px > 0 {
                cover_fetch_px(plan.fetch_px, job.px)
            } else {
                plan.fetch_px
            };
            match cache.get_or_fetch(&job.url, fetch) {
                Ok(img) => {
                    let accent = (job.px >= LARGE_PX).then(|| accent_from_rgba(img.as_raw()));
                    let buffer = if plan.corner_px > 0 {
                        // Ortak önbellek görseline dokunmadan kopyada köşeler yuvarlanır.
                        to_buffer(&light_cover(&img, plan.fetch_px, plan.corner_px))
                    } else {
                        to_buffer(&img)
                    };
                    (Some(buffer), accent)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_fetch_covers_16_9_without_exceeding_request() {
        assert_eq!(cover_fetch_px(36, 72), 64);
        assert_eq!(cover_fetch_px(152, 160), 160);
        assert_eq!(cover_fetch_px(72, 72), 72);
    }

    #[test]
    fn light_cover_crops_before_scaling_to_target() {
        // 16:9 kapak, 1x satır: önbellek 72x40 verir; hedef 36x36 ve köşe 36'ya orantılı.
        let wide = RgbaImage::from_pixel(72, 40, image::Rgba([200, 10, 10, 255]));
        let plan = plan_art(ROW_REQUEST_PX, 1.0, true);
        let out = light_cover(&wide, plan.fetch_px, plan.corner_px);
        assert_eq!(out.dimensions(), (plan.fetch_px, plan.fetch_px));
        assert_eq!(plan.fetch_px, 36);
        assert_eq!(out.get_pixel(0, 0)[3], 0, "köşe saydam");
        assert_eq!(out.get_pixel(18, 18)[3], 255);
        // Kırpılmış kenar hedeften küçükse büyütülmez.
        let small = RgbaImage::from_pixel(60, 20, image::Rgba([1, 2, 3, 255]));
        assert_eq!(light_cover(&small, 36, 6).dimensions(), (20, 20));
    }

    #[test]
    fn plan_is_unchanged_outside_light_mode() {
        for px in [72, 160, 480, 800] {
            let p = plan_art(px, 1.5, false);
            assert_eq!((p.fetch_px, p.corner_px), (px, 0));
        }
    }

    #[test]
    fn light_plan_scales_to_displayed_pixels() {
        // Satır: 36 mantıksal px.
        assert_eq!(plan_art(72, 1.0, true).fetch_px, 36);
        assert_eq!(plan_art(72, 1.25, true).fetch_px, 45);
        assert_eq!(plan_art(72, 1.5, true).fetch_px, 54);
        assert_eq!(plan_art(72, 2.0, true).fetch_px, 72);
        // İstenenden büyük olmaz (yükseltme yok).
        assert_eq!(plan_art(72, 3.0, true).fetch_px, 72);
        // Kart: 152 mantıksal px.
        assert_eq!(plan_art(160, 1.0, true).fetch_px, 152);
        assert_eq!(plan_art(160, 2.0, true).fetch_px, 160);
        // Büyük kapaklar değişmez.
        assert_eq!(plan_art(480, 1.0, true).fetch_px, 480);
        assert_eq!(
            plan_art(800, 1.0, true),
            ArtPlan {
                fetch_px: 800,
                corner_px: 0
            }
        );
        // Geçersiz ölçek 1.0 sayılır.
        assert_eq!(plan_art(72, f32::NAN, true).fetch_px, 36);
        assert_eq!(plan_art(72, 0.0, true).fetch_px, 36);
    }

    #[test]
    fn light_plan_corner_follows_size() {
        assert_eq!(plan_art(72, 1.0, true).corner_px, 6);
        assert_eq!(plan_art(72, 2.0, true).corner_px, 12);
        assert_eq!(plan_art(160, 1.0, true).corner_px, 8);
    }

    #[test]
    fn round_corners_clears_corner_keeps_centre_and_edges() {
        let mut img = RgbaImage::from_pixel(36, 36, image::Rgba([200, 100, 50, 255]));
        round_corners(&mut img, 6);
        assert_eq!(img.get_pixel(0, 0)[3], 0);
        assert_eq!(img.get_pixel(35, 0)[3], 0);
        assert_eq!(img.get_pixel(0, 35)[3], 0);
        assert_eq!(img.get_pixel(35, 35)[3], 0);
        assert_eq!(img.get_pixel(18, 18)[3], 255);
        // Kenarın ortası ve köşeden 6 px uzaklıktaki piksel dolu kalır.
        assert_eq!(img.get_pixel(18, 0)[3], 255);
        assert_eq!(img.get_pixel(6, 0)[3], 255);
        // Renk kanalları değişmez; yalnız alfa.
        assert_eq!(img.get_pixel(0, 0)[0], 200);
        // Kenar yumuşatma: köşe yayında ara değerli piksel var.
        assert!(img.pixels().any(|p| p[3] > 0 && p[3] < 255));
    }

    #[test]
    fn center_square_crops_the_long_side() {
        let mut img = RgbaImage::from_pixel(36, 20, image::Rgba([0, 0, 0, 255]));
        img.put_pixel(18, 10, image::Rgba([9, 9, 9, 255]));
        let sq = center_square(&img);
        assert_eq!(sq.dimensions(), (20, 20));
        assert_eq!(sq.get_pixel(10, 10)[0], 9);
        let already = RgbaImage::from_pixel(8, 8, image::Rgba([1, 1, 1, 255]));
        assert_eq!(center_square(&already).dimensions(), (8, 8));
    }

    #[test]
    fn round_corners_ignores_zero_and_clamps_oversized_radius() {
        let mut img = RgbaImage::from_pixel(10, 10, image::Rgba([1, 2, 3, 255]));
        round_corners(&mut img, 0);
        assert!(img.pixels().all(|p| p[3] == 255));
        round_corners(&mut img, 100);
        assert_eq!(img.get_pixel(0, 0)[3], 0);
    }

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
