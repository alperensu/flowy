//! Kapak ve zemin görselleri: ağ, disk ve çözme işi ayrı bir iş parçacığında yapılır;
//! arayüze yalnızca hazır piksel tamponu gider (`slint::Image` UI iş parçacığında kurulur).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded, unbounded};
use flowy_store::ImageCache;
use image::RgbaImage;
use slint::{Rgba8Pixel, SharedPixelBuffer};

pub mod automatic;

/// Kapak yokken kullanılan vurgu (mercan `#FF8A72`).
pub const DEFAULT_ACCENT: (u8, u8, u8) = (0xFF, 0x8A, 0x72);

/// Bellek önbelleği sınırı (kapaklar + zeminler, çözülmüş). Arayüz kendi ArtCache'ini
/// tuttuğu için burada yalnız kısa bir tampon gerekir; disk önbelleği yeniden çözmeyi ucuz tutar.
const MEM_LIMIT: usize = 1024 * 1024;
/// Çalar çubuğundaki kapak 56 px; yüksek DPI için iki katı.
pub const COVER_PX: u32 = 128;
/// Mini oynatıcının büyük boyundaki kapak (280 mantıksal piksel, %200 ölçekte de keskin).
pub const MINI_COVER_PX: u32 = 544;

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
/// Telefon kartı: kart ~175-200 mantıksal px, yoğunluk ~2,75; 160 px'lik istek bulanık kalırdı.
/// Hafif modda bile ekran piksellerine (tavan 512) göre alınır.
const PHONE_CARD_LOGICAL_PX: f32 = 200.0;
pub const PHONE_CARD_REQUEST_PX: u32 = 512;
/// Kenar çubuğu küçük resmi: 48 mantıksal px, köşe 4.
const SIDE_LOGICAL_PX: f32 = 48.0;
const SIDE_CORNER: f32 = 4.0 / 48.0;
/// Kenar çubuğu küçük resmi isteği (48 px, yüksek DPI için iki katı).
pub const SIDE_REQUEST_PX: u32 = 96;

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
        PHONE_CARD_REQUEST_PX => (PHONE_CARD_LOGICAL_PX, CARD_CORNER),
        SIDE_REQUEST_PX => (SIDE_LOGICAL_PX, SIDE_CORNER),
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

/// Yerel kitaplığın kapak önbelleği klasörü (`local-cover:<anahtar>` adresleri burada çözülür).
/// Kitaplık kurulana kadar boştur.
static LOCAL_COVER_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

pub fn set_local_cover_dir(dir: PathBuf) {
    *LOCAL_COVER_DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
}

/// `local-cover:<anahtar>` adresinin önbellek dosyasının yolu (geçersiz anahtarda ya da klasör
/// kurulmadıysa `None`).
pub fn local_cover_file(url: &str) -> Option<PathBuf> {
    let key = url.strip_prefix(flowy_store::LOCAL_COVER_URL_PREFIX)?;
    let dir = LOCAL_COVER_DIR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()?;
    flowy_local::cover_path(&dir, key)
}

/// `local-cover:<anahtar>` adresinin görseli: uygulamanın kendi önbellek klasöründeki küçük
/// JPEG (tarayıcı yazar); ağ hiç kullanılmaz. Diğer adreslerde `None`.
fn local_cover(url: &str, px: u32) -> Option<anyhow::Result<Arc<RgbaImage>>> {
    let key = url.strip_prefix(flowy_store::LOCAL_COVER_URL_PREFIX)?;
    let dir = LOCAL_COVER_DIR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    Some((|| {
        let dir = dir.ok_or_else(|| anyhow::anyhow!("yerel kapak klasörü yok"))?;
        let path = flowy_local::cover_path(&dir, key)
            .ok_or_else(|| anyhow::anyhow!("geçersiz yerel kapak anahtarı"))?;
        decode_library_cover(image::ImageReader::open(path)?, px)
    })())
}

/// Local and LAN covers are generated as bounded JPEGs by the library scanner.
fn decode_library_cover<R: std::io::BufRead + std::io::Seek>(
    mut reader: image::ImageReader<R>,
    px: u32,
) -> anyhow::Result<Arc<RgbaImage>> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(flowy_store::LOCAL_COVER_MAX_PX);
    limits.max_image_height = Some(flowy_store::LOCAL_COVER_MAX_PX);
    limits.max_alloc = Some(8 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode()?.to_rgba8();
    let (w, h) = img.dimensions();
    let img = if w.max(h) > px && px > 0 {
        image::imageops::thumbnail(&img, px.min(w), px.min(h))
    } else {
        img
    };
    Ok(Arc::new(img))
}

pub(crate) fn lan_now_cover(
    receiver: &flowy_lan::LanReceiver,
    url: &str,
    px: u32,
) -> anyhow::Result<Arc<RgbaImage>> {
    let id = url
        .strip_prefix(flowy_store::LAN_COVER_URL_PREFIX)
        .ok_or_else(|| anyhow::anyhow!("geçersiz LAN kapak adresi"))?;
    let (host, track) = receiver
        .mirror_track(id)?
        .filter(|(_, track)| track.has_cover)
        .ok_or_else(|| anyhow::anyhow!("LAN kapağı bulunamadı"))?;
    let bytes = receiver.client(&host)?.cover(&track.track_id)?;
    decode_library_cover(
        image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg),
        px,
    )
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

/// Mozaik kapak adresinin öneki. Biçim: `flowy-mosaic:<parça px>` ardından satır başına bir
/// kapak adresi (1 ya da 4 adres). Ağa gitmez: yükleyici parçaları her zamanki adres ve
/// boyutla (indirilmiş şarkıların sabitlenmiş kapakları dahil) ister ve birleştirir.
/// Parçalar değişince adres de değişir; birleşik görüntü ArtCache'te bu adresle tutulur.
pub const MOSAIC_PREFIX: &str = "flowy-mosaic:";

/// Parçaların istenebileceği boyutlar (her zamanki satır, kart ve büyük kapak istekleri).
const MOSAIC_TILE_PX: [u32; 5] = [72, 160, 256, 480, 512];

/// Başlık satırının sonundaki işaret: tek parça bir sanatçı fotoğrafı, gömülü bantları atılır.
const PHOTO_TAG: &str = " photo";
/// Fotoğraf parçasının boyutu (sanatçı sayfasının yuvarlak resmiyle aynı önbellek girdisi).
/// Küçük parçada ince bantlar `photo_area` eşiğinin altında kalır.
const PHOTO_TILE_PX: u32 = 480;

/// Sanatçı fotoğrafının küçük resim adresi: işaretli tek parçalık mozaik; adres boşsa boş.
pub fn photo_key(url: &str) -> String {
    mosaic_key(PHOTO_TILE_PX, &[url.to_string()]).replacen('\n', &format!("{PHOTO_TAG}\n"), 1)
}

/// Mozaik adresi kurar. `urls` 1 ya da 4 adres olmalı; değilse ya da bir adres boşsa,
/// satır sonu ya da önek içeriyorsa boş döner.
pub fn mosaic_key(tile_px: u32, urls: &[String]) -> String {
    let ok = matches!(urls.len(), 1 | 4)
        && MOSAIC_TILE_PX.contains(&tile_px)
        && urls
            .iter()
            .all(|u| !u.is_empty() && !u.contains('\n') && !u.starts_with(MOSAIC_PREFIX));
    if !ok {
        return String::new();
    }
    let mut key = format!("{MOSAIC_PREFIX}{tile_px}");
    for u in urls {
        key.push('\n');
        key.push_str(u);
    }
    key
}

/// Mozaik adresini çözer: parça boyutu ve 1 ya da 4 adres. Mozaik değilse ya da biçim
/// bozuksa `None` (iç içe mozaik kabul edilmez).
pub fn parse_mosaic(url: &str) -> Option<(u32, Vec<&str>)> {
    let rest = url.strip_prefix(MOSAIC_PREFIX)?;
    let mut lines = rest.split('\n');
    let head = lines.next()?;
    let px: u32 = head.strip_suffix(PHOTO_TAG).unwrap_or(head).parse().ok()?;
    let urls: Vec<&str> = lines.collect();
    let ok = MOSAIC_TILE_PX.contains(&px)
        && matches!(urls.len(), 1 | 4)
        && urls
            .iter()
            .all(|u| !u.is_empty() && !u.starts_with(MOSAIC_PREFIX));
    ok.then_some((px, urls))
}

/// Kareye kırpılmış parçaları `side` kenarlı tuvale dizer: tek parça tuvali doldurur, dört
/// parça 2x2 (sol üst, sağ üst, sol alt, sağ alt). Başka sayıda parçada ilk parça kullanılır.
pub fn compose_mosaic(tiles: &[&RgbaImage], side: u32) -> RgbaImage {
    use image::imageops::{FilterType, overlay, resize};
    let side = side.max(2);
    let fit = |img: &RgbaImage, px: u32| resize(&center_square(img), px, px, FilterType::Triangle);
    if tiles.len() != 4 {
        return match tiles.first() {
            Some(t) => fit(t, side),
            None => RgbaImage::new(side, side),
        };
    }
    let half = side / 2;
    let mut out = RgbaImage::from_pixel(side, side, image::Rgba([0, 0, 0, 255]));
    for (i, t) in tiles.iter().enumerate() {
        let (col, row) = ((i % 2) as u32, (i / 2) as u32);
        // Tek kenarlı boyutta sağ/alt parça bir piksel geniş olur: boşluk kalmaz.
        let w = if col == 0 { half } else { side - half };
        let h = if row == 0 { half } else { side - half };
        let part = resize(&center_square(t), w, h, FilterType::Triangle);
        overlay(
            &mut out,
            &part,
            i64::from(col * half),
            i64::from(row * half),
        );
    }
    out
}

/// Kapak ya da mozaik: mozaikse parçalar önbellekten alınıp birleştirilir. Dört parçadan
/// biri alınamazsa alınabilen ilk parça tek kapak olur; hiçbiri yoksa hata.
fn fetch_art(
    cache: &ImageCache,
    url: &str,
    px: u32,
    online: bool,
) -> anyhow::Result<(Arc<RgbaImage>, bool)> {
    if let Some(image) = automatic::fetch(cache, url, online) {
        return Ok((image, false));
    }
    if let Some(local) = local_cover(url, px) {
        return local.map(|img| (img, false));
    }
    let get = |url: &str, px: u32| {
        if online {
            cache.get_or_fetch(url, px)
        } else {
            cache
                .get_cached(url, px)?
                .ok_or_else(|| anyhow::anyhow!("çevrimdışı: görsel önbellekte yok"))
        }
    };
    let Some((tile_px, urls)) = parse_mosaic(url) else {
        return get(url, px).map(|img| (img, false));
    };
    if let [source] = urls.as_slice()
        && tile_px == PHOTO_TILE_PX
        && url
            .split_once('\n')
            .is_some_and(|(h, _)| h.ends_with(PHOTO_TAG))
    {
        let (img, fallback) = photo_source(cache, source, online)?;
        return Ok((Arc::new(photo_picture(&img, px)), fallback));
    }
    let mut tiles = Vec::with_capacity(urls.len());
    let mut last_err = None;
    for u in urls.iter().copied() {
        match get(u, tile_px) {
            Ok(img) => tiles.push(img),
            Err(e) => last_err = Some(e),
        }
    }
    if tiles.is_empty() {
        return Err(last_err.unwrap_or_else(|| anyhow::anyhow!("mozaik parçası yok")));
    }
    let refs: Vec<&RgbaImage> = if tiles.len() == 4 {
        tiles.iter().map(|t| t.as_ref()).collect()
    } else {
        vec![tiles[0].as_ref()]
    };
    Ok((Arc::new(compose_mosaic(&refs, px)), false))
}

/// Eski kenar çubuğu ve kitaplık girdileri özgün adreste durur. Yedek görsel
/// büyük boyun anahtarına yazılmaz; büyük görsel gelince öncelik onundur.
fn photo_source(
    cache: &ImageCache,
    url: &str,
    online: bool,
) -> anyhow::Result<(Arc<RgbaImage>, bool)> {
    let large = crate::pages::sized_thumb(url, PHOTO_TILE_PX);
    let primary = if online {
        cache.get_or_fetch(&large, PHOTO_TILE_PX).map(Some)
    } else {
        cache.get_cached(&large, PHOTO_TILE_PX)
    };
    if let Ok(Some(img)) = &primary {
        return Ok((img.clone(), false));
    }
    for size in [PHOTO_TILE_PX, CARD_REQUEST_PX, PHONE_CARD_REQUEST_PX] {
        if size == PHOTO_TILE_PX && large == url {
            continue;
        }
        if let Some(img) = cache.get_cached(url, size)? {
            return Ok((img, true));
        }
    }
    Err(primary
        .err()
        .unwrap_or_else(|| anyhow::anyhow!("sanatçı fotoğrafı önbellekte yok")))
}

/// Sanatçı fotoğrafı tek parçalı mozaik olarak gelir. Bantlar, kareye kırpıp
/// küçültmeden önce kaynak çözünürlükte aranır.
fn photo_picture(img: &RgbaImage, px: u32) -> RgbaImage {
    if let Some((x, y, w, h)) = photo_area(img) {
        let photo = image::imageops::crop_imm(img, x, y, w, h).to_image();
        return compose_mosaic(&[&photo], px);
    }
    compose_mosaic(&[img], px)
}

fn to_buffer(img: &RgbaImage) -> SharedPixelBuffer<Rgba8Pixel> {
    SharedPixelBuffer::clone_from_slice(img.as_raw(), img.width(), img.height())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Cover,
    /// Mini oynatıcının büyük kapağı (`MINI_COVER_PX`).
    Mini,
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
        let shared = slot.clone();
        let scale_milli = Arc::new(AtomicU32::new(1000));
        let tscale = scale_milli.clone();
        let _ = std::thread::Builder::new()
            .name("flowy-images".into())
            .spawn(move || {
                let first = limit_rx.try_iter().last().unwrap_or(disk_limit);
                // Kullanıcının bütçesi ilk temizlikten önce uygulanır (varsayılana kırpma olmaz).
                let cache = Arc::new(ImageCache::with_limit(dir, MEM_LIMIT, first));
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
                cache: shared,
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
    photo_online: bool,
    lan_receiver: Option<Arc<flowy_lan::LanReceiver>>,
}

/// Küçük resim sonucu. `buffer` yoksa alınamadı ya da istek eskidiği için atlandı.
pub struct ThumbResult {
    pub url: String,
    pub px: u32,
    /// Eski fotoğraf, sonraki istekte büyük görselin yerini tutmasın.
    pub fallback: bool,
    pub buffer: Option<SharedPixelBuffer<Rgba8Pixel>>,
    /// Yalnız büyük görsellerde (başlık rengi) hesaplanır.
    pub accent: Option<(u8, u8, u8)>,
}

/// Bu boyuttaki istekler sayfa değişince atlanmaz ve vurgu rengi hesaplanır.
pub const LARGE_PX: u32 = 480;

/// Sanatçı başlığının geniş görseli (masaüstü, telefon). Gömülü siyah kenarları kırpılır.
pub const HERO_PX: u32 = 1920;
pub const HERO_PHONE_PX: u32 = 2400;

/// Fotoğrafa gömülü siyah kenar bantları (dört yandan) atılmış alan: (x, y, en, boy). Yoksa
/// `None`.
///
/// Kırpmak için gerçek bir çerçeve dikişi aranır: bant bütün kenar boyunca düz siyahtır, en az
/// `MIN_BAND` kalındır ve fotoğrafın kenarı boyunca pikseller hep birlikte aydınlanır. Siyah
/// fonda duran kişide, karanlığa inen konser fotoğrafında ya da kuşkulu durumda dokunulmaz.
/// Aydınlanan pay bütün kenara oranlanır; düşük oran yalnız karşılıklı iki kenarda da dikiş
/// varsa yeter. En ya da boy yarının altına inecekse de kırpılmaz.
fn photo_area(img: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
    const BLACK: u8 = 16;
    const LIT: u8 = 40;
    const MIN_BAND: usize = 8;
    /// Dikişin arandığı ve kırpılan pay: sıkıştırma geçişi ve ince çerçeve.
    const EDGE: usize = 4;
    /// Kenarın yüzde kaçı seçilmeli ve aydınlık olmalı: karşılıklı iki dikişte, tek dikişte.
    const PAIR: (usize, usize) = (50, 25);
    const SINGLE: (usize, usize) = (85, 50);
    let (w, h) = (img.width() as usize, img.height() as usize);
    let peak = |x: usize, y: usize| {
        let p = img.get_pixel(x as u32, y as u32);
        p[0].max(p[1]).max(p[2])
    };
    if w < 4 * MIN_BAND || h < 4 * MIN_BAND {
        return None;
    }
    // Fotoğrafların çoğunda bant yoktur: dört kenarın kendisi siyah değilse tarama yapılmaz.
    let dark_row = |y: usize| (0..w).all(|x| peak(x, y) <= BLACK);
    let dark_col = |x: usize| (0..h).all(|y| peak(x, y) <= BLACK);
    if !(dark_row(0) || dark_row(h - 1) || dark_col(0) || dark_col(w - 1)) {
        return None;
    }
    // Tek geçişte her satır ve sütunun siyah olmayan ve aydınlık piksel sayısı.
    let (mut rows, mut cols) = (vec![(0usize, 0usize); h], vec![(0usize, 0usize); w]);
    for (y, line) in img.as_raw().chunks_exact(4 * w).enumerate() {
        for (x, p) in line.as_chunks::<4>().0.iter().enumerate() {
            let v = p[0].max(p[1]).max(p[2]);
            if v > BLACK {
                let lit = usize::from(v > LIT);
                rows[y].0 += 1;
                rows[y].1 += lit;
                cols[x].0 += 1;
                cols[x].1 += lit;
            }
        }
    }
    let ends = |lines: &[(usize, usize)]| {
        let from = lines.iter().position(|l| l.0 > 0)?;
        let to = lines.iter().rposition(|l| l.0 > 0)?;
        Some((from, lines.len() - 1 - to))
    };
    let ((top, bottom), (left, right)) = (ends(&rows)?, ends(&cols)?);
    // `edge`: kenarın tam boyu.
    let cut = |lines: &[(usize, usize)], (a, b): (usize, usize), edge: usize| {
        let n = lines.len();
        let first = &lines[a..(a + EDGE).min(n)];
        let last = &lines[(n - b).saturating_sub(EDGE)..n - b];
        let seam = |band: usize, near: &[(usize, usize)], (seen, lit): (usize, usize)| {
            band >= MIN_BAND
                && near.iter().any(|l| l.0 * 100 >= edge * seen)
                && near.iter().any(|l| l.1 * 100 >= edge * lit)
        };
        let pair = seam(a, first, PAIR) && seam(b, last, PAIR);
        let from = pair || seam(a, first, SINGLE);
        let to = pair || seam(b, last, SINGLE);
        (
            if from { a + EDGE } else { 0 },
            if to { b + EDGE } else { 0 },
        )
    };
    let (up, down) = cut(&rows, (top, bottom), w);
    let (west, east) = cut(&cols, (left, right), h);
    if up + down + west + east == 0 || up + down > h / 2 || west + east > w / 2 {
        return None;
    }
    Some((
        west as u32,
        up as u32,
        (w - west - east) as u32,
        (h - up - down) as u32,
    ))
}

fn card_cover(cache: &ImageCache, url: &str, px: u32) -> anyhow::Result<Arc<RgbaImage>> {
    if url.starts_with(flowy_store::LAN_COVER_URL_PREFIX)
        && let Some(service) = crate::pages::devices::service()
    {
        return lan_now_cover(service.receiver(), url, px);
    }
    fetch_art(cache, url, px, true).map(|(img, _)| img)
}

/// Küçük resim yükleyici: istekler birleştirilmez, sayfa değişince (`bump`) eski sayfanın
/// henüz başlamamış istekleri atlanır.
#[derive(Clone)]
pub struct ThumbLoader {
    tx: Sender<ThumbJob>,
    generation: Arc<AtomicU64>,
    /// Pencere DPI ölçeği x 1000 (arayüz yazar, çözücüler okur).
    scale_milli: Arc<AtomicU32>,
    cache: Arc<std::sync::OnceLock<Arc<ImageCache>>>,
}

/// Kart kapaklarını aynı anda alan iş parçacığı.
const COVER_WORKERS: usize = 4;

impl ThumbLoader {
    /// Paylaşım kartlarının kapakları (adres ve piksel), en çok `wait` beklenerek. Süresinde
    /// gelmeyen ya da alınamayan kapak sonuçta yoktur; indirme sürer ve önbelleğe girer.
    /// Arayüz iş parçacığında çağrılmaz.
    pub fn covers(
        &self,
        mut wants: Vec<(String, u32)>,
        wait: std::time::Duration,
    ) -> std::collections::HashMap<(String, u32), Arc<crate::cards::draw::Cover>> {
        wants.sort();
        wants.dedup();
        let mut found = std::collections::HashMap::new();
        let Some(cache) = self.cache.get().cloned() else {
            return found;
        };
        let deadline = std::time::Instant::now() + wait;
        let total = wants.len();
        let (jobs, queue) = unbounded();
        for w in wants {
            let _ = jobs.send(w);
        }
        drop(jobs);
        let (done, results) = unbounded();
        for i in 0..COVER_WORKERS.min(total) {
            let (cache, queue, done) = (cache.clone(), queue.clone(), done.clone());
            let _ = std::thread::Builder::new()
                .name(format!("flowy-kart-kapak-{i}"))
                .spawn(move || {
                    while let Ok((url, px)) = queue.recv() {
                        let img = card_cover(&cache, &url, px);
                        if done.send(((url, px), img)).is_err() {
                            return;
                        }
                    }
                });
        }
        drop(done);
        while let Ok((want, img)) = results.recv_deadline(deadline) {
            match img {
                Ok(img) => {
                    let cover = crate::cards::draw::Cover {
                        width: img.width(),
                        height: img.height(),
                        rgba: img.as_raw().clone(),
                    };
                    found.insert(want, Arc::new(cover));
                }
                Err(e) => crate::warn(format!("kart kapağı alınamadı: {e:#}")),
            }
        }
        found
    }

    /// İsteği sıraya koyar; sıra doluysa `false` (istek bırakılır).
    pub fn request(&self, url: &str, px: u32) -> bool {
        self.request_with_network(url, px, true)
    }

    pub(crate) fn request_with_network(&self, url: &str, px: u32, online: bool) -> bool {
        self.send(url, px, self.generation.load(Ordering::Relaxed), online)
    }

    /// Sayfadan bağımsız satırlar (kuyruk çekmecesi, palet): sayfa değişince atlanmaz.
    pub fn request_sticky(&self, url: &str, px: u32) -> bool {
        self.send(url, px, u64::MAX, true)
    }

    fn send(&self, url: &str, px: u32, generation: u64, photo_online: bool) -> bool {
        let lan_receiver = if px == crate::pages::NOW_ART_PX
            && url.starts_with(flowy_store::LAN_COVER_URL_PREFIX)
        {
            crate::pages::devices::service().map(|service| service.receiver().clone())
        } else {
            None
        };
        match self.tx.try_send(ThumbJob {
            url: url.to_string(),
            px,
            generation,
            photo_online,
            lan_receiver,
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
        let mut fallback = false;
        let (buffer, accent) = if stale {
            (None, None)
        } else {
            let scale = scale_milli.load(Ordering::Relaxed) as f32 / 1000.0;
            let plan = plan_art(job.px, scale, light);
            // Köşeli planda kırpma kare kenarı hedefe yetsin diye 16:9'a kadar geniş kapak
            // için uzun kenar hedefin 16/9 katı alınır (istek boyutunu aşmaz): 1x satır 64 px
            // (72 yerine, ~%21 az piksel), kart 160 px (zaten tavan). Mozaik zaten karedir.
            let fetch = if plan.corner_px > 0 && parse_mosaic(&job.url).is_none() {
                cover_fetch_px(plan.fetch_px, job.px)
            } else {
                plan.fetch_px
            };
            let result = match &job.lan_receiver {
                Some(receiver) => lan_now_cover(receiver, &job.url, fetch).map(|img| (img, false)),
                None => fetch_art(cache, &job.url, fetch, job.photo_online),
            };
            match result {
                Ok((mut img, old)) => {
                    fallback = old;
                    if job.px >= HERO_PX
                        && let Some((x, y, w, h)) = photo_area(&img)
                    {
                        img = Arc::new(image::imageops::crop_imm(&*img, x, y, w, h).to_image());
                    }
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
            fallback,
            buffer,
            accent,
        });
    }
}

fn run(cache: &ImageCache, rx: &Receiver<Job>, on_done: &dyn Fn(ImageResult)) {
    while let Ok(first) = rx.recv() {
        // Biriken isteklerden her tür için yalnız sonuncusu.
        let mut cover = None;
        let mut mini = None;
        let mut bg = None;
        for job in std::iter::once(first).chain(rx.try_iter()) {
            match job.kind {
                ImageKind::Cover => cover = Some(job),
                ImageKind::Mini => mini = Some(job),
                ImageKind::Background(_) => bg = Some(job),
            }
        }
        for job in [cover, mini, bg].into_iter().flatten() {
            let res = match job.kind {
                ImageKind::Cover => local_cover(&job.url, COVER_PX)
                    .unwrap_or_else(|| cache.get_or_fetch(&job.url, COVER_PX)),
                ImageKind::Mini => local_cover(&job.url, MINI_COVER_PX)
                    .unwrap_or_else(|| cache.get_or_fetch(&job.url, MINI_COVER_PX)),
                // Yerel kapakta bulanık zemin üretilmez (varsayılan zemin kalır).
                ImageKind::Background(_)
                    if job.url.starts_with(flowy_store::LOCAL_COVER_URL_PREFIX) =>
                {
                    Err(anyhow::anyhow!("yerel kapak için bulanık zemin yok"))
                }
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
                    if !(job.kind != ImageKind::Cover
                        && job.url.starts_with(flowy_store::LOCAL_COVER_URL_PREFIX))
                    {
                        crate::warn(format!("görsel alınamadı: {e:#}"));
                    }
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

    /// `f(x, y)` parlaklığında gri görsel.
    fn gray(w: u32, h: u32, f: impl Fn(u32, u32) -> u8) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| {
            let v = f(x, y);
            image::Rgba([v, v, v, 255])
        })
    }

    #[test]
    fn embedded_black_bands_are_cut_from_a_wide_photo() {
        let inside = |x: u32, y: u32| (60..340).contains(&x) && (10..130).contains(&y);
        let photo = |x: u32, y: u32| 60 + ((x * 7 + y * 13) % 150) as u8;
        let framed = gray(400, 160, |x, y| if inside(x, y) { photo(x, y) } else { 2 });
        assert_eq!(photo_area(&framed), Some((64, 14, 272, 112)));
        assert_eq!(photo_area(&gray(400, 160, photo)), None);
    }

    #[test]
    fn the_real_frame_shape_is_cut() {
        // Gerçek örneğin ölçüleri (1920x800): yanlarda 308 ve 307, üstte 37, altta 174 px bant;
        // fotoğrafın sol kenarı alacakaranlık (kenarın %53'ü seçilir, %28'i aydınlık).
        let framed = gray(1920, 800, |x, y| {
            if !(308..1613).contains(&x) || !(37..626).contains(&y) {
                0
            } else if x < 340 {
                match (y - 37) * 100 / 589 {
                    0..37 => 60,
                    37..72 => 25,
                    _ => 10,
                }
            } else {
                90
            }
        });
        assert_eq!(photo_area(&framed), Some((312, 41, 1297, 581)));
    }

    #[test]
    fn a_seam_is_measured_against_the_whole_edge() {
        // Siyah fonda dar kişi: başın üstü düz ve parlak, yanlar kıvrımlı. Yan boşluklar
        // kırpılmadığı için üst kenarın %9'u dikiş sayılmaz.
        let hat = gray(1920, 800, |x, y| {
            let half = if y < 260 { 85 } else { 85 + (y % 16) };
            if y >= 200 && x.abs_diff(960) < half {
                180
            } else {
                0
            }
        });
        assert_eq!(photo_area(&hat), None);
        // Üstte %60'lık ışık çubuğu, altta yumuşak karanlık: karşıda dikiş yok, gevşek eşik yok.
        let bar = gray(1920, 800, |x, y| match y {
            0..50 => 0,
            50..80 if (384..1536).contains(&x) => 200,
            50..80 => 0,
            80..700 => ((700 - y) * 120 / 620) as u8,
            _ => 0,
        });
        assert_eq!(photo_area(&bar), None);
    }

    #[test]
    fn dark_photos_and_tiny_pictures_are_left_alone() {
        // Siyah stüdyo fonu, sağda duran kişi: baş, omuz, gövde.
        let person = |cx: i64| {
            move |x: u32, y: u32| {
                let (dx, y) = ((i64::from(x) - cx).abs(), i64::from(y));
                let half = match y {
                    0..40 => 0,
                    40..200 => 120,
                    200..300 => 120 + (y - 200) * 5,
                    _ => 620 + (y - 300) / 2,
                };
                if dx < half { 150 } else { 3 }
            }
        };
        assert_eq!(photo_area(&gray(1920, 800, person(1500))), None);
        assert_eq!(photo_area(&gray(1920, 800, person(960))), None);
        // Tek parlak piksel sınır değildir.
        let dot = gray(400, 160, |x, y| if (x, y) == (120, 80) { 255 } else { 0 });
        assert_eq!(photo_area(&dot), None);
        // İnce koyu kenar bant değildir.
        let thin = gray(400, 160, |_, y| if y < 3 { 0 } else { 180 });
        assert_eq!(photo_area(&thin), None);
        // Tek yanda bant: yalnız kenarın tamamına yakını aydınlanıyorsa kırpılır.
        let one = |edge: u32| {
            gray(400, 160, move |x, y| {
                if x < 60 || (x < 200 && y >= edge) {
                    0
                } else {
                    180
                }
            })
        };
        assert_eq!(photo_area(&one(160)), Some((64, 0, 336, 160)));
        assert_eq!(photo_area(&one(110)), None);
        // Ortada sahne ışığı, kenarlara doğru karanlık: siyah kenarın sınırı yok.
        let stage = gray(400, 160, |x, _| {
            let d = x.abs_diff(200);
            if d > 150 {
                0
            } else {
                ((150 - d) * 220 / 150) as u8
            }
        });
        assert_eq!(photo_area(&stage), None);
        // Kenarda bir ışık noktası bandı bozar.
        let spots = gray(400, 160, |x, y| {
            if (60..340).contains(&x) || y == 80 {
                180
            } else {
                0
            }
        });
        assert_eq!(photo_area(&spots), None);
        // Geriye çok az görüntü kalacaksa olduğu gibi kalır.
        let small = gray(
            400,
            160,
            |x, _| if (150..250).contains(&x) { 180 } else { 0 },
        );
        assert_eq!(photo_area(&small), None);
        assert_eq!(photo_area(&gray(400, 160, |_, _| 0)), None);
        assert_eq!(photo_area(&gray(1, 1, |_, _| 0)), None);
    }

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
    fn phone_card_is_not_clamped_to_160() {
        // Telefon kartı (512 istek): ekran piksellerine göre, tavan 512; masaüstü 160 isteği aynı.
        assert_eq!(plan_art(512, 2.75, true).fetch_px, 512);
        assert_eq!(plan_art(512, 2.0, true).fetch_px, 400);
        assert_eq!(plan_art(512, 1.0, true).fetch_px, 200);
        assert!(plan_art(512, 2.75, true).corner_px > 0);
        assert_eq!(plan_art(160, 2.75, true).fetch_px, 160);
        assert_eq!(plan_art(512, 2.75, false).fetch_px, 512);
        assert!(
            parse_mosaic(&mosaic_key(
                256,
                &["a".into(), "b".into(), "c".into(), "d".into()]
            ))
            .is_some()
        );
        assert!(parse_mosaic(&mosaic_key(512, &["a".into()])).is_some());
    }

    #[test]
    fn crate_sleeve_frame_uses_the_corner_baked_into_its_picture() {
        let plan = plan_art(PHONE_CARD_REQUEST_PX, 2.75, true);
        let ratio = plan.corner_px as f32 / plan.fetch_px as f32;
        assert!((ratio - 8.0 / 152.0).abs() < 0.002, "{ratio}");
        assert!(
            include_str!("../ui/themes/plakci/sandik.slint")
                .contains("Theme.lite ? self.width * 8 / 152 : Theme.r-cover-s")
        );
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
    fn mosaic_key_round_trips_one_or_four_tiles() {
        let four: Vec<String> = (0..4).map(|i| format!("https://a/{i}")).collect();
        let key = mosaic_key(160, &four);
        let (px, urls) = parse_mosaic(&key).expect("mozaik");
        assert_eq!(px, 160);
        assert_eq!(
            urls,
            ["https://a/0", "https://a/1", "https://a/2", "https://a/3"]
        );
        let one = mosaic_key(72, &four[..1]);
        assert_eq!(parse_mosaic(&one).map(|(_, u)| u.len()), Some(1));
        // Geçersiz: 2 ya da 3 parça, boş/satır sonlu adres, bilinmeyen boyut, iç içe mozaik.
        assert!(mosaic_key(160, &four[..2]).is_empty());
        assert!(mosaic_key(160, &four[..3]).is_empty());
        assert!(mosaic_key(160, &[String::new()]).is_empty());
        assert!(mosaic_key(160, &["a\nb".to_string()]).is_empty());
        assert!(mosaic_key(99, &four[..1]).is_empty());
        assert!(mosaic_key(160, std::slice::from_ref(&key)).is_empty());
        assert!(parse_mosaic("https://a/0").is_none());
        assert!(parse_mosaic("flowy-mosaic:160").is_none());
        assert!(parse_mosaic("flowy-mosaic:x\nhttps://a").is_none());
        assert!(parse_mosaic("flowy-mosaic:160\nflowy-mosaic:72\nx").is_none());
    }

    /// `url` önbelleğe konup `key` ile `px` boyunda istenir: ağa çıkılmaz.
    fn fetched(img: &RgbaImage, key: impl Fn(&str) -> String, px: u32) -> Arc<RgbaImage> {
        const URL: &str = "https://lh3.googleusercontent.com/sanatci=w480-h480";
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().to_path_buf(), MEM_LIMIT);
        cache.put(URL, PHOTO_TILE_PX, img, false).unwrap();
        fetch_art(&cache, &key(URL), px, false).unwrap().0
    }

    fn cover_key(url: &str) -> String {
        mosaic_key(PHOTO_TILE_PX, &[url.to_string()])
    }

    #[test]
    fn an_offline_artist_photo_uses_the_old_cache_until_the_large_one_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().to_path_buf(), MEM_LIMIT)
            .with_allowed_hosts(vec!["127.0.0.1".into()])
            .allow_insecure_http(true);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = &format!("http://{}/sanatci", listener.local_addr().unwrap());
        let small = gray(160, 160, |_, _| 90);
        cache.put(url, 160, &small, false).unwrap();
        let key = photo_key(url);
        let (picture, fallback) = fetch_art(&cache, &key, SIDE_REQUEST_PX, false).unwrap();
        assert!(fallback);
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(*picture, compose_mosaic(&[&small], SIDE_REQUEST_PX));
        let large = gray(480, 480, |_, _| 150);
        cache.put(url, 480, &large, false).unwrap();
        let (picture, fallback) = fetch_art(&cache, &key, SIDE_REQUEST_PX, true).unwrap();
        assert!(!fallback);
        assert_eq!(*picture, compose_mosaic(&[&large], SIDE_REQUEST_PX));
    }

    #[test]
    fn known_offline_covers_come_only_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().to_path_buf(), MEM_LIMIT)
            .with_allowed_hosts(vec!["127.0.0.1".into()])
            .allow_insecure_http(true);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/kapak", listener.local_addr().unwrap());
        assert!(fetch_art(&cache, &url, 160, false).is_err());
        assert!(
            fetch_art(
                &cache,
                &mosaic_key(160, std::slice::from_ref(&url)),
                160,
                false
            )
            .is_err()
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        cache
            .put(&url, 160, &gray(160, 160, |_, _| 90), false)
            .unwrap();
        assert!(fetch_art(&cache, &url, 160, false).is_ok());
    }

    #[test]
    fn a_photo_fallback_still_checks_the_host_and_uses_the_original_url() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().to_path_buf(), MEM_LIMIT);
        let url = "https://lh3.googleusercontent.com/sanatci=w160-h160";
        let small = gray(160, 160, |_, _| 90);
        cache.put(url, 160, &small, true).unwrap();
        let (picture, fallback) = fetch_art(&cache, &photo_key(url), 96, false).unwrap();
        assert!(fallback);
        assert_eq!(*picture, compose_mosaic(&[&small], 96));
        let denied = cache.with_allowed_hosts(vec!["ytimg.com".into()]);
        assert!(fetch_art(&denied, &photo_key(url), 96, false).is_err());
    }

    #[test]
    fn a_small_google_artist_url_uses_the_large_source_before_cropping() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().to_path_buf(), MEM_LIMIT);
        let url = "https://lh3.googleusercontent.com/sanatci=w160-h160-p";
        let small = gray(160, 160, |_, y| if (6..154).contains(&y) { 150 } else { 0 });
        cache.put(url, 480, &small, false).unwrap();
        let large = gray(
            480,
            480,
            |_, y| if (18..462).contains(&y) { 150 } else { 0 },
        );
        cache
            .put(
                "https://lh3.googleusercontent.com/sanatci=w480-h480-p",
                480,
                &large,
                false,
            )
            .unwrap();
        let (picture, _) = fetch_art(&cache, &photo_key(url), SIDE_REQUEST_PX, true).unwrap();
        assert!(picture.pixels().all(|p| p[0] == 150));
    }

    #[test]
    fn an_artist_photo_loses_its_bands_and_a_cover_keeps_them() {
        // Gerçek örneğin (1920x800: üstte 37, altta 174 px bant) ortadan kare kırpılmış hali.
        let framed = gray(
            480,
            480,
            |_, y| if (22..376).contains(&y) { 150 } else { 0 },
        );
        for px in [48, SIDE_REQUEST_PX] {
            let picture = fetched(&framed, photo_key, px);
            assert_eq!(picture.dimensions(), (px, px));
            assert!(picture.pixels().all(|p| p[0] == 150));
            // Albüm ve liste kapağının siyah çerçevesi tasarımın parçasıdır.
            let cover = fetched(&framed, cover_key, px);
            assert_eq!(*cover, compose_mosaic(&[&framed], px));
        }
    }

    #[test]
    fn an_artist_photo_without_bands_or_very_small_is_only_scaled() {
        let wide = gray(480, 270, |x, y| 60 + ((x + y) % 150) as u8);
        // Geniş kenarın %5'i, `MIN_BAND` (8 px) altında: bant sayılmaz.
        let thin = gray(480, 480, |_, y| if (7..473).contains(&y) { 150 } else { 0 });
        let tiny = gray(16, 16, |_, y| if (4..12).contains(&y) { 150 } else { 0 });
        let dot = gray(1, 1, |_, _| 90);
        for img in [wide, thin, tiny, dot] {
            let picture = fetched(&img, photo_key, SIDE_REQUEST_PX);
            assert_eq!(*picture, compose_mosaic(&[&img], SIDE_REQUEST_PX));
        }
    }

    #[test]
    fn a_followed_artist_gets_the_photo_key_in_the_sidebar() {
        let st = flowy_store::Store::open_in_memory().unwrap();
        let url = "https://lh3.googleusercontent.com/sanatci=w480-h480";
        crate::pages::sidebar_artists::follow(&st, "UCa", "Duman", url).unwrap();
        let (_, lists) = crate::bridge::load_sidebar(&st);
        assert_eq!(lists[0].art_url, photo_key(url));
        assert_eq!(parse_mosaic(&lists[0].art_url), Some((480, vec![url])));
        assert_eq!(photo_key(""), "");
    }

    #[test]
    fn compose_mosaic_places_four_tiles_in_a_grid() {
        let colors = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]];
        let tiles: Vec<RgbaImage> = colors
            .iter()
            .map(|c| RgbaImage::from_pixel(30, 20, image::Rgba([c[0], c[1], c[2], 255])))
            .collect();
        let refs: Vec<&RgbaImage> = tiles.iter().collect();
        let out = compose_mosaic(&refs, 41);
        assert_eq!(out.dimensions(), (41, 41));
        let px = |x, y| {
            let p = out.get_pixel(x, y);
            [p[0], p[1], p[2]]
        };
        assert_eq!(px(5, 5), colors[0]);
        assert_eq!(px(35, 5), colors[1]);
        assert_eq!(px(5, 35), colors[2]);
        assert_eq!(px(35, 35), colors[3]);
        // Tek kenarlı boyutta boşluk kalmaz: son satır ve sütun dolu.
        assert_eq!(px(40, 40), colors[3]);
        assert!(out.pixels().all(|p| p[3] == 255));
        // Tek parça tuvali doldurur.
        let single = compose_mosaic(&refs[..1], 16);
        assert_eq!(single.dimensions(), (16, 16));
        assert!(single.pixels().all(|p| [p[0], p[1], p[2]] == colors[0]));
    }

    #[test]
    fn sidebar_size_gets_its_own_light_plan() {
        assert_eq!(plan_art(SIDE_REQUEST_PX, 1.0, true).fetch_px, 48);
        assert_eq!(plan_art(SIDE_REQUEST_PX, 1.0, true).corner_px, 4);
        assert_eq!(plan_art(SIDE_REQUEST_PX, 1.0, false).fetch_px, 96);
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
