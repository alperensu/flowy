//! Kartın görüntüye çizilmesi. Uygulama penceresinden, boyutundan ve ekran ölçeğinden
//! bağımsızdır: kart, kendi iş parçacığındaki görünmeyen bir yüzeye istenen ölçekte çizilir.
//! Slint'in durumu iş parçacığına özel olduğu için bu yüzey arayüzle hiçbir şey paylaşmaz ve
//! çizim sürerken arayüz donmaz. Önizleme, küçük resimler ve dışa aktarılan PNG aynı yoldan
//! çıkar: görülen kart, kaydedilen karttır.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Duration;

use crossbeam_channel::{RecvTimeoutError, Sender, unbounded};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter, WindowEvent};
use slint::{
    Color, ComponentHandle, Image, ModelRc, PhysicalSize, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer,
    VecModel,
};

use super::color::Rgb;
use super::draw::{Align, Card, Cover, Item};
use super::fit::Measure;
use crate::{CanvasItem, CardCanvas, CardRuler, Settings};

/// Çizilecek iş kalmayınca iş parçacığı (ve yazı tipi önbelleği) bu kadar sonra bırakılır.
const IDLE: Duration = Duration::from_secs(30);
/// Ölçülmüş yazı genişliği sınırı.
const MEASURED: usize = 4096;
/// Bundan küçük ölçekler katıyla çizilip indirilir.
const SHARP: f32 = 2.0;
/// Çizilebilecek en uzun kenar (piksel).
const MAX_SIDE: f32 = 4096.0;

type Job = Box<dyn FnOnce(Option<&Painter>) + Send>;

static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);

/// İşi çizim iş parçacığına verir; gerekirse iş parçacığını başlatır. Başlatılamazsa `false`.
/// Çizim yüzeyi kurulamadıysa iş `None` alır (bekleyen ekran takılı kalmaz).
pub fn submit(job: impl FnOnce(Option<&Painter>) + Send + 'static) -> bool {
    let mut worker = WORKER.lock().unwrap_or_else(|p| p.into_inner());
    let mut job: Job = Box::new(job);
    if let Some(tx) = worker.as_ref() {
        match tx.send(job) {
            Ok(()) => return true,
            // Boşta kalıp kapanmış: yenisi açılır.
            Err(e) => job = e.0,
        }
    }
    let (tx, rx) = unbounded::<Job>();
    let started = std::thread::Builder::new()
        .name("flowy-kart".into())
        .spawn(move || {
            let painter = Painter::new()
                .map_err(|e| crate::warn(format!("kart çizicisi açılamadı: {e}")))
                .ok();
            loop {
                match rx.recv_timeout(IDLE) {
                    Ok(job) => job(painter.as_ref()),
                    Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => {
                        // Kilit altında son bir bakış: gönderilen iş kapanan kanalda kalmasın.
                        let mut worker = WORKER.lock().unwrap_or_else(|p| p.into_inner());
                        if rx.is_empty() {
                            *worker = None;
                            return;
                        }
                    }
                }
            }
        });
    if let Err(e) = started {
        crate::warn(format!("kart çizicisi başlatılamadı: {e}"));
        return false;
    }
    let sent = tx.send(job).is_ok();
    *worker = Some(tx);
    sent
}

struct Offscreen {
    windows: Rc<RefCell<Vec<Rc<MinimalSoftwareWindow>>>>,
}

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        self.windows.borrow_mut().push(window.clone());
        Ok(window)
    }
}

/// Çizim yüzeyi ve yazı ölçümü. Yalnız çizim iş parçacığında yaşar.
pub struct Painter {
    canvas: CardCanvas,
    window: Rc<MinimalSoftwareWindow>,
    ruler: CardRuler,
    widths: RefCell<HashMap<(String, i32), f32>>,
}

impl Painter {
    fn new() -> Result<Painter, String> {
        let windows = Rc::new(RefCell::new(Vec::new()));
        slint::platform::set_platform(Box::new(Offscreen {
            windows: windows.clone(),
        }))
        .map_err(|e| e.to_string())?;
        let canvas = CardCanvas::new().map_err(|e| e.to_string())?;
        canvas.show().map_err(|e| e.to_string())?;
        let window = windows.borrow().last().cloned().ok_or("yüzey yok")?;
        let ruler = CardRuler::new().map_err(|e| e.to_string())?;
        ruler.show().map_err(|e| e.to_string())?;
        let japanese = crate::i18n::active() == "ja";
        canvas.global::<Settings>().set_japanese_font(japanese);
        ruler.global::<Settings>().set_japanese_font(japanese);
        Ok(Painter {
            canvas,
            window,
            ruler,
            widths: RefCell::new(HashMap::new()),
        })
    }

    /// Kartı `scale` katında çizer (3 → 1080 piksel genişlik). Saydam piksel yoktur. Küçük boyda
    /// önce büyük çizilip indirilir: harf araları ve ince çizgiler tam piksele takılmaz.
    pub fn paint(&self, card: &Card, scale: f32) -> Option<image::RgbaImage> {
        if !scale.is_finite() {
            return None;
        }
        let scale = scale.clamp(0.05, MAX_SIDE / card.height.max(card.width));
        let (w, h) = pixel_size(card, scale);
        let times = (SHARP / scale).ceil().clamp(1.0, 16.0);
        let img = self.render(card, scale * times)?;
        Some(if img.dimensions() == (w, h) {
            img
        } else {
            image::imageops::resize(&img, w, h, image::imageops::FilterType::Triangle)
        })
    }

    fn render(&self, card: &Card, scale: f32) -> Option<image::RgbaImage> {
        let items: Vec<CanvasItem> = card
            .items
            .iter()
            .map(|i| canvas_item(i, picture(i, scale).as_ref().map(to_image)))
            .collect();
        self.draw((card.width, card.height), card.ground, items, scale)
    }

    /// Saydam zeminde dikey ad (yukarıdan aşağı): `boy` uzunluğuna sığana dek 16'dan 13 pikselle
    /// küçülür, sonra kesilir. Yalnız örtü taşır; rengi kullanan verir.
    pub fn vertical_text(
        &self,
        text: &str,
        boy: f32,
        yazi: f32,
        olcek: f32,
    ) -> Option<image::RgbaImage> {
        const AILE: &str = if cfg!(feature = "theme-preview") {
            "Commissioner Flair"
        } else {
            "Segoe UI Variable Text"
        };
        #[cfg(feature = "theme-preview")]
        crate::theme_fonts::register(1);
        let olcek = olcek.clamp(0.5, 4.0).min(MAX_SIDE / boy.max(1.0));
        self.ruler.set_family(AILE.into());
        self.ruler.set_weight(600);
        self.ruler.set_text(text.into());
        // Ölçü yüz pikseldedir ve harf aralığını 1,8 piksel daraltır.
        let en = self.ruler.get_measured() + 1.8 * text.chars().count() as f32;
        self.ruler.set_family(Default::default());
        let px = (boy * 98.0 / en.max(1.0)).clamp(13.0, 16.0) * yazi;
        let h = (px * 1.5).ceil();
        let item = CanvasItem {
            kind: 4,
            w: boy,
            h,
            text: text.into(),
            size: px,
            weight: 600,
            tint: Color::from_rgb_u8(255, 255, 255),
            family: AILE.into(),
            ..Default::default()
        };
        let img = self.draw((boy, h), [0; 3], vec![item], olcek)?;
        Some(crate::plakci::dikey(&img))
    }

    fn draw(
        &self,
        (cw, ch): (f32, f32),
        ground: Rgb,
        items: Vec<CanvasItem>,
        scale: f32,
    ) -> Option<image::RgbaImage> {
        let px = |v: f32| (v * scale).round().max(1.0) as u32;
        let (w, h) = (px(cw), px(ch));
        let c = &self.canvas;
        c.set_card_w(cw);
        c.set_card_h(ch);
        c.set_ground(rgb(ground));
        c.set_items(ModelRc::new(VecModel::from(items)));
        self.window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        self.window.set_size(PhysicalSize::new(w, h));
        slint::platform::update_timers_and_animations();
        let mut pixels = vec![Rgb8Pixel::default(); (w * h) as usize];
        self.window.request_redraw();
        let drawn = self.window.draw_if_needed(|r| {
            r.render(&mut pixels, w as usize);
        });
        // Görüntüler (kapak) bir sonraki karta kadar bellekte durmasın.
        c.set_items(ModelRc::default());
        if !drawn {
            return None;
        }
        let bytes = pixels
            .into_iter()
            .flat_map(|p| [p.r, p.g, p.b, 255])
            .collect();
        image::RgbaImage::from_raw(w, h, bytes)
    }
}

fn pixel_size(card: &Card, scale: f32) -> (u32, u32) {
    let px = |v: f32| (v * scale).round().max(1.0) as u32;
    (px(card.width), px(card.height))
}

impl Measure for Painter {
    fn width(&self, text: &str, px: f32, weight: i32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let key = (text.to_string(), weight);
        let known = self.widths.borrow().get(&key).copied();
        let at_100 = known.unwrap_or_else(|| {
            self.ruler.set_weight(weight);
            self.ruler.set_text(text.into());
            let w = self.ruler.get_measured();
            let mut widths = self.widths.borrow_mut();
            if widths.len() >= MEASURED {
                widths.clear();
            }
            widths.insert(key, w);
            w
        });
        at_100 * px / 100.0
    }
}

fn rgb([r, g, b]: Rgb) -> Color {
    Color::from_rgb_u8(r, g, b)
}

/// Görüntü öğesinin kapağını ekrandaki tam piksel boyuna indirir: çizici ölçekleme yapmaz,
/// görüntü keskin kalır. Görüntü olmayan öğede `None`.
pub fn picture(item: &Item, scale: f32) -> Option<image::RgbaImage> {
    let Item::Image {
        x,
        y,
        w,
        h,
        cover,
        focus,
        radius,
    } = item
    else {
        return None;
    };
    let edge = |v: f32| (v * scale).round();
    let (pw, ph) = (edge(x + w) - edge(*x), edge(y + h) - edge(*y));
    let mut img = crop(cover, pw.max(1.0) as u32, ph.max(1.0) as u32, *focus)?;
    round_corners(&mut img, radius * scale);
    Some(img)
}

pub fn to_image(img: &image::RgbaImage) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        img.as_raw(),
        img.width(),
        img.height(),
    ))
}

/// Çizim listesi öğesinin Slint karşılığı. `image`, [`picture`]'ın verdiği hazır görüntüdür.
pub fn canvas_item(item: &Item, image: Option<Image>) -> CanvasItem {
    match item {
        Item::Box {
            x,
            y,
            w,
            h,
            color,
            radius,
        } => CanvasItem {
            kind: 0,
            x: *x,
            y: *y,
            w: *w,
            h: *h,
            tint: rgb(*color),
            size: *radius,
            ..Default::default()
        },
        Item::Shade { x, y, w, h, color } => CanvasItem {
            kind: 6,
            x: *x,
            y: *y,
            w: *w,
            h: *h,
            tint: rgb(*color),
            ..Default::default()
        },
        Item::Image { x, y, w, h, .. } => CanvasItem {
            // Çizilemeyen görüntü boş kalır.
            kind: if image.is_some() { 1 } else { -1 },
            x: *x,
            y: *y,
            w: *w,
            h: *h,
            picture: image.unwrap_or_default(),
            ..Default::default()
        },
        Item::Fill { path, color } => CanvasItem {
            kind: 2,
            path: path.as_str().into(),
            tint: rgb(*color),
            ..Default::default()
        },
        Item::Stroke {
            path,
            color: [r, g, b],
            alpha,
            width,
            round,
        } => CanvasItem {
            kind: 3,
            path: path.as_str().into(),
            tint: Color::from_argb_u8((alpha.clamp(0.0, 1.0) * 255.0).round() as u8, *r, *g, *b),
            stroke: *width,
            round: *round,
            ..Default::default()
        },
        Item::Text {
            x,
            y,
            w,
            h,
            text,
            px,
            weight,
            color,
            display,
            align,
        } => CanvasItem {
            kind: 4,
            x: *x,
            y: *y,
            w: *w,
            h: *h,
            text: text.as_str().into(),
            size: *px,
            weight: *weight,
            tint: rgb(*color),
            display: *display,
            align: match align {
                Align::Left => 0,
                Align::Right => 1,
                Align::Center => 2,
            },
            ..Default::default()
        },
        Item::Mark { x, y, size, color } => CanvasItem {
            kind: 5,
            x: *x,
            y: *y,
            h: *size,
            tint: rgb(*color),
            ..Default::default()
        },
    }
}

/// Görüntüyü `w`×`h` alana kırparak sığdırır; kalan yer `focus` (yatay, dikey) oranında bölünür.
pub fn crop(cover: &Cover, w: u32, h: u32, focus: (f32, f32)) -> Option<image::RgbaImage> {
    let (sw, sh) = (cover.width, cover.height);
    if w == 0 || h == 0 || sw == 0 || sh == 0 {
        return None;
    }
    if cover.rgba.len() != sw as usize * sh as usize * 4 {
        return None;
    }
    let zoom = (w as f32 / sw as f32).max(h as f32 / sh as f32);
    let cw = ((w as f32 / zoom).round() as u32).clamp(1, sw);
    let ch = ((h as f32 / zoom).round() as u32).clamp(1, sh);
    let at = |room: u32, focus: f32| (room as f32 * focus.clamp(0.0, 1.0)).round() as u32;
    let (x, y) = (at(sw - cw, focus.0), at(sh - ch, focus.1));
    // Yalnız gereken satır parçaları kopyalanır (liste kartında aynı kapak 64 kez kırpılabilir).
    let mut part = Vec::with_capacity(cw as usize * ch as usize * 4);
    for row in y..y + ch {
        let from = (row as usize * sw as usize + x as usize) * 4;
        part.extend_from_slice(&cover.rgba[from..from + cw as usize * 4]);
    }
    let part = image::RgbaImage::from_raw(cw, ch, part)?;
    Some(if (cw, ch) == (w, h) {
        part
    } else {
        image::imageops::resize(&part, w, h, image::imageops::FilterType::CatmullRom)
    })
}

/// Köşeleri yumuşak kenarla yuvarlar (yazılım çizicisi yuvarlak kırpma yapmaz).
fn round_corners(img: &mut image::RgbaImage, radius: f32) {
    let (w, h) = img.dimensions();
    let r = radius.min(w.min(h) as f32 / 2.0);
    if r < 0.5 {
        return;
    }
    let reach = r.ceil() as u32;
    for y in (0..reach).chain(h - reach..h) {
        for x in (0..reach).chain(w - reach..w) {
            let away = |v: u32, len: u32| {
                let c = v as f32 + 0.5;
                (r - c).max(c - (len as f32 - r)).max(0.0)
            };
            let cover = (r - away(x, w).hypot(away(y, h)) + 0.5).clamp(0.0, 1.0);
            let px = img.get_pixel_mut(x, y);
            px[3] = (f32::from(px[3]) * cover).round() as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cover(w: u32, h: u32) -> Cover {
        // Üst yarı kırmızı, alt yarı mavi.
        let rgba = (0..w * h)
            .flat_map(|i| {
                if i / w < h / 2 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 255]
                }
            })
            .collect();
        Cover {
            width: w,
            height: h,
            rgba,
        }
    }

    #[test]
    fn crops_follow_the_focus_and_hit_the_exact_size() {
        let c = cover(100, 100);
        let top = crop(&c, 200, 60, (0.5, 0.0)).unwrap();
        assert_eq!(top.dimensions(), (200, 60));
        assert_eq!(top.get_pixel(100, 30).0, [255, 0, 0, 255]);
        let bottom = crop(&c, 200, 60, (0.5, 1.0)).unwrap();
        assert_eq!(bottom.get_pixel(100, 30).0, [0, 0, 255, 255]);
        assert_eq!(crop(&c, 100, 100, (0.5, 0.5)).unwrap().as_raw(), &c.rgba);
        assert!(crop(&c, 0, 10, (0.5, 0.5)).is_none());
        let broken = Cover {
            width: 50,
            ..cover(4, 4)
        };
        assert!(
            crop(&broken, 10, 10, (0.5, 0.5)).is_none(),
            "bozuk görüntü çökme yapmaz"
        );
    }

    #[test]
    fn corners_are_rounded_softly() {
        let mut img = image::RgbaImage::from_pixel(60, 40, image::Rgba([9, 9, 9, 255]));
        round_corners(&mut img, 12.0);
        for (x, y) in [(0, 0), (59, 0), (0, 39), (59, 39)] {
            assert_eq!(img.get_pixel(x, y)[3], 0);
        }
        assert_eq!(img.get_pixel(30, 0)[3], 255);
        assert_eq!(img.get_pixel(0, 20)[3], 255);
        assert!(
            img.pixels().any(|p| (1..255).contains(&p[3])),
            "yumuşak kenar"
        );
        // Çok küçük görüntüde ve sıfır yarıçapta sorun çıkmaz.
        round_corners(&mut image::RgbaImage::new(1, 1), 40.0);
        round_corners(&mut img, 0.0);
    }
}
