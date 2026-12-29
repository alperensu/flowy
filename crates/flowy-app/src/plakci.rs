//! Plakçı temasının Rust tarafı: üst sıranın sürükleme alanı ve daire plak göbeği.
//! Düzenler `ui/themes/plakci`de, uygulama durumu ortak global'lerdedir.

mod raf;

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use image::RgbaImage;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Weak};

use crate::titlebar::{Area, set_area};
pub(crate) use raf::{dikey, klasorleri_yaz as raf_klasorleri, yenile as raf_yenile};

use crate::cards::paint::{self, Painter};
use crate::{AppWindow, Plakci};

/// Göbek görselinin kenarı: en büyük plağın (470 px) göbeği iki kat ölçekte de keskin kalır.
const GOBEK: u32 = 320;

/// Başsız sınamalarda olay döngüsü yoktur: görseller arayüz iş parçacığında üretilir.
static ESZAMANLI: AtomicBool = AtomicBool::new(false);

#[doc(hidden)]
pub fn eszamanli(on: bool) {
    ESZAMANLI.store(on, Ordering::Relaxed);
}

/// Sınamalarda temayı yazı tipleriyle birlikte açar.
#[doc(hidden)]
#[cfg(feature = "theme-preview")]
pub fn onizle(ui: &AppWindow) {
    crate::theme_fonts::prepare(ui, 1);
    ui.global::<crate::Theme>().set_kind(1);
}

/// Sınamalarda kitaplık doğrudan yazılınca rafı da yeniler (uygulamada `set_sidebar` yapar).
#[doc(hidden)]
#[cfg(feature = "theme-preview")]
pub fn raf_tazele(ui: &AppWindow) {
    raf_yenile(ui);
}

thread_local! {
    /// Son istenen göbekler (çalan, liste): geç biten eski görsel yenisinin üstüne yazmaz.
    static GOBEK_SIRA: [Cell<u64>; 2] = const { [Cell::new(0), Cell::new(0)] };
}

pub fn wire(ui: &AppWindow) {
    let g = ui.global::<Plakci>();
    g.on_ust_alan(|h, a0, a1, a2, a3| {
        set_area((h > 0.0).then_some(Area {
            bar_h: h,
            client: [(a0, a1), (a2, a3)],
        }));
    });
    raf::wire(ui);
    let weak = ui.as_weak();
    g.on_gobek_iste(move |img, liste| gobek_iste(&weak, &img, liste));
}

fn gobek_iste(weak: &Weak<AppWindow>, img: &Image, liste: bool) {
    let sira = GOBEK_SIRA.with(|s| {
        let c = &s[usize::from(liste)];
        c.set(c.get() + 1);
        c.get()
    });
    let Some(px) = img.to_rgba8() else {
        if let Some(ui) = weak.upgrade() {
            gobek_yaz(&ui, Image::default(), liste);
        }
        return;
    };
    let weak = weak.clone();
    arkada(
        move || daire(&px, GOBEK),
        move |img| {
            let son = GOBEK_SIRA.with(|s| s[usize::from(liste)].get());
            if let (Some(ui), true) = (weak.upgrade(), son == sira) {
                gobek_yaz(&ui, gorsel(&img), liste);
            }
        },
    );
}

fn gobek_yaz(ui: &AppWindow, img: Image, liste: bool) {
    let g = ui.global::<Plakci>();
    if liste {
        g.set_liste_gobek(img);
    } else {
        g.set_gobek(img);
    }
}

/// `is`i arka planda çalıştırır, sonucu arayüz iş parçacığına verir.
fn arkada<T: Send + 'static>(
    is: impl FnOnce() -> T + Send + 'static,
    sonra: impl FnOnce(T) + Send + 'static,
) {
    if ESZAMANLI.load(Ordering::Relaxed) {
        sonra(is());
        return;
    }
    let started = std::thread::Builder::new()
        .name("flowy-plak".into())
        .spawn(move || {
            let sonuc = is();
            let _ = slint::invoke_from_event_loop(move || sonra(sonuc));
        });
    if let Err(e) = started {
        crate::warn(format!("plak görseli hazırlanamadı: {e}"));
    }
}

/// `is`i kart çizicisinin iş parçacığında çalıştırır, sonucu arayüz iş parçacığına verir.
fn cizicide(
    is: impl FnOnce(&Painter) -> Option<RgbaImage> + Send + 'static,
    sonra: impl FnOnce(Option<RgbaImage>) + Send + 'static,
) {
    if ESZAMANLI.load(Ordering::Relaxed) {
        let (tx, rx) = std::sync::mpsc::channel();
        paint::submit(move |p| {
            let _ = tx.send(p.and_then(is));
        });
        sonra(rx.recv().ok().flatten());
        return;
    }
    paint::submit(move |p| {
        let img = p.and_then(is);
        let _ = slint::invoke_from_event_loop(move || sonra(img));
    });
}

fn gorsel(img: &RgbaImage) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        img.as_raw(),
        img.width(),
        img.height(),
    ))
}

/// Kapağın ortasından kare alır, `kenar`a indirir ve daire dışını saydam yapar.
fn daire(px: &SharedPixelBuffer<Rgba8Pixel>, kenar: u32) -> RgbaImage {
    let (w, h) = (px.width(), px.height());
    let k = w.min(h).max(1);
    let (x0, y0) = ((w.saturating_sub(k)) / 2, (h.saturating_sub(k)) / 2);
    let kaynak = px.as_slice();
    let kare = RgbaImage::from_fn(k, k, |x, y| {
        let p = kaynak
            .get(((y0 + y) * w + x0 + x) as usize)
            .copied()
            .unwrap_or_default();
        image::Rgba([p.r, p.g, p.b, p.a])
    });
    let mut img =
        image::imageops::resize(&kare, kenar, kenar, image::imageops::FilterType::Triangle);
    let r = kenar as f32 / 2.0;
    for (x, y, p) in img.enumerate_pixels_mut() {
        let d = ((x as f32 + 0.5 - r).powi(2) + (y as f32 + 0.5 - r).powi(2)).sqrt() - (r - 0.5);
        p.0[3] = (f32::from(p.0[3]) * (0.5 - d).clamp(0.0, 1.0)).round() as u8;
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_image_is_a_circle_with_transparent_corners() {
        let mut px = SharedPixelBuffer::<Rgba8Pixel>::new(40, 20);
        for p in px.make_mut_slice() {
            *p = Rgba8Pixel::new(200, 10, 10, 255);
        }
        let img = daire(&px, 32);
        assert_eq!(img.dimensions(), (32, 32));
        assert_eq!(img.get_pixel(0, 0).0[3], 0);
        assert_eq!(img.get_pixel(31, 31).0[3], 0);
        assert_eq!(img.get_pixel(16, 16).0, [200, 10, 10, 255]);
        assert_eq!(img.get_pixel(16, 2).0[3], 255);
    }
}
