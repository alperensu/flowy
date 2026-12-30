//! Otomatik listeler için tek renkli siluet ve içindeki gerçek şarkı kapağı.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

use flowy_core::{ListId, ListView};
use flowy_store::ImageCache;
use image::{Rgba, RgbaImage, imageops};

const PREFIX: &str = "flowy-auto-art:";
const SIDE: u32 = 480;
const KEEP: usize = 17;
type Picture = Arc<OnceLock<Arc<RgbaImage>>>;
static COVERS: Mutex<VecDeque<(String, Picture)>> = Mutex::new(VecDeque::new());

pub fn key(view: &ListView) -> String {
    let source = view
        .content
        .tracks
        .iter()
        .filter_map(|track| track.best_thumbnail(256))
        .map(|thumb| thumb.url.as_str())
        .find(|url| !url.contains(['\n', '\r']) && !url.starts_with(PREFIX))
        .unwrap_or_default();
    format!("{PREFIX}{}:{}\n{source}", view.id.key(), view.period)
}

fn picture(key: &str) -> Picture {
    let mut cache = COVERS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, img)) = cache.iter().find(|(k, _)| k == key) {
        return img.clone();
    }
    let img = Picture::default();
    cache.push_back((key.to_string(), img.clone()));
    if cache.len() > KEEP {
        cache.pop_front();
    }
    img
}

pub(super) fn fetch(cache: &ImageCache, key: &str, online: bool) -> Option<Arc<RgbaImage>> {
    let (head, source) = key.strip_prefix(PREFIX)?.split_once('\n')?;
    let (id, period) = head.split_once(':')?;
    let id = ListId::parse(id)?;
    period.parse::<i64>().ok()?;
    let slot = picture(key);
    if let Some(img) = slot.get() {
        return Some(img.clone());
    }
    let photo = if source.is_empty() {
        None
    } else if let Some(local) = super::local_cover(source, 256) {
        local.ok()
    } else if online {
        cache.get_or_fetch(source, 256).ok()
    } else {
        cache.get_cached(source, 256).ok().flatten()
    };
    // Geçici ağ hatasında bir sonraki isteğin gerçek kapağı bulmasına izin ver.
    if photo.is_none() && !source.is_empty() {
        return Some(Arc::new(draw(id, None)));
    }
    Some(
        slot.get_or_init(|| Arc::new(draw(id, photo.as_deref())))
            .clone(),
    )
}

fn palette(id: ListId) -> [u8; 3] {
    match id {
        ListId::WeeklyDiscovery => [255, 138, 114],
        ListId::DailyMix(_) => [246, 179, 94],
        ListId::NewReleases => [141, 213, 187],
        ListId::Moment => [252, 156, 102],
        ListId::OnRepeat => [149, 180, 234],
        ListId::ArtistMix => [198, 165, 221],
        ListId::OnceLoved => [223, 165, 163],
        ListId::ForgottenLikes => [150, 193, 206],
    }
}

// Birim karede tek bir büyük biçim. Fotoğrafın kenarları bütün biçimlerin içinde kalır.
fn shape(id: ListId, x: f32, y: f32) -> bool {
    let (a, b) = (x.abs(), y.abs());
    match id {
        ListId::WeeklyDiscovery => a + b < 0.47,
        ListId::DailyMix(_) => (a - 0.10).max(0.).hypot(b) < 0.35,
        ListId::NewReleases => a.max(b) < 0.36 && a + b < 0.55,
        ListId::Moment => a < 0.38 && y < 0.32 && (y > 0. || a.hypot(y) < 0.38),
        ListId::OnRepeat => a.hypot(b) < 0.405,
        ListId::ArtistMix => a < 0.39 && b < 0.39 && (a + b < 0.49 || x * y < 0.),
        ListId::OnceLoved => a < 0.405 && b + a * 0.50 < 0.43,
        ListId::ForgottenLikes => a < 0.36 && b < 0.40 && (a < 0.19 || b < 0.21),
    }
}

// Karışım numarasının çizgisi: yuvarlak uçlu, dar ekranda da okunur.
fn digit_line(n: u8) -> Vec<(f32, f32)> {
    let mut v = Vec::new();
    let arc = |v: &mut Vec<(f32, f32)>, cy: f32, r: f32, from: f32, to: f32| {
        v.extend((0..=16).map(|i| {
            let a = (from + (to - from) * i as f32 / 16.).to_radians();
            (r * a.cos(), cy + r * a.sin())
        }));
    };
    match n {
        1 => v.extend([(-0.038, -0.070), (0.012, -0.105), (0.012, 0.105)]),
        2 => {
            arc(&mut v, -0.050, 0.055, -165., 35.);
            v.extend([(-0.056, 0.105), (0.060, 0.105)]);
        }
        3 => {
            arc(&mut v, -0.055, 0.050, -155., 90.);
            arc(&mut v, 0.050, 0.055, -90., 155.);
        }
        4 => v.extend([
            (0.026, 0.105),
            (0.026, -0.105),
            (-0.062, 0.042),
            (0.062, 0.042),
        ]),
        5 => {
            v.extend([(0.050, -0.105), (-0.040, -0.105)]);
            arc(&mut v, 0.040, 0.065, -140., 145.);
        }
        6 => {
            v.extend((0..=12).map(|i| {
                let t = i as f32 / 12.;
                let (a, b, c) = ((1. - t) * (1. - t), 2. * t * (1. - t), t * t);
                (
                    0.036 * a - 0.050 * b - 0.060 * c,
                    -0.105 * a - 0.062 * b + 0.045 * c,
                )
            }));
            arc(&mut v, 0.045, 0.060, 180., -180.);
        }
        _ => {}
    }
    v
}

fn on_line(line: &[(f32, f32)], x: f32, y: f32) -> bool {
    line.windows(2).any(|s| {
        let ((ax, ay), (bx, by)) = (s[0], s[1]);
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy).max(1e-9)).clamp(0., 1.);
        (x - ax - t * dx).hypot(y - ay - t * dy) < 0.017
    })
}

pub fn draw(id: ListId, song: Option<&RgbaImage>) -> RgbaImage {
    let [r, g, b] = palette(id);
    let base = Rgba([r, g, b, 255]);
    let ink = Rgba([37, 35, 46, 255]);
    let mix = matches!(id, ListId::DailyMix(_));
    let size = if mix { 172 } else { 202 };
    let left = if mix { 104 } else { (SIDE - size) / 2 };
    let top = (SIDE - size) / 2;
    let photo = song
        .filter(|img| img.width() > 0 && img.height() > 0)
        .map(|img| {
            imageops::resize(
                &super::center_square(img),
                size,
                size,
                imageops::FilterType::Triangle,
            )
        });
    let line = match id {
        ListId::DailyMix(n) => digit_line(n),
        _ => Vec::new(),
    };
    RgbaImage::from_fn(SIDE, SIDE, |i, j| {
        let x = (i as f32 + 0.5) / SIDE as f32 - 0.5;
        let y = (j as f32 + 0.5) / SIDE as f32 - 0.5;
        if !shape(id, x, y) {
            return base;
        }
        let dx = x - 0.215;
        if dx.abs() < 0.09 && y.abs() < 0.13 && on_line(&line, dx, y) {
            return base;
        }
        if (left..left + size).contains(&i)
            && (top..top + size).contains(&j)
            && let Some(photo) = &photo
        {
            return *photo.get_pixel(i - left, j - top);
        }
        ink
    })
}

#[test]
fn art_contains_the_song_and_keeps_each_mix_number_distinct() {
    let photo = RgbaImage::from_pixel(16, 16, Rgba([81, 27, 245, 255]));
    let mut previous = Vec::new();
    for n in 1..=6 {
        let img = draw(ListId::DailyMix(n), Some(&photo));
        assert_eq!(img.get_pixel(190, 240), photo.get_pixel(0, 0));
        let small = imageops::resize(&img, 48, 48, imageops::FilterType::Triangle);
        assert!(!previous.contains(&small));
        previous.push(small);
    }
}
