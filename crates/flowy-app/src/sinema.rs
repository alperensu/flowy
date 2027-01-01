//! Sinema perdesi. Bir işçi, bir bekleyen istek. Sonuçlar yalnız ilgili pencereye gider.
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};

use image::{Rgba, RgbaImage, imageops};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::{AppWindow, Sinema};

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

#[derive(Clone)]
struct Key {
    track: String,
    ratio: f32,
    mode: i32,
    cover: Option<Pixels>,
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.track == other.track
            && self.mode == other.mode
            && self.ratio == other.ratio
            && self.cover.as_ref().map(|p| p.as_slice().as_ptr())
                == other.cover.as_ref().map(|p| p.as_slice().as_ptr())
    }
}

struct Job {
    key: Key,
    publish: Box<dyn FnOnce(Pixels) + Send>,
}

#[derive(Default)]
struct Work {
    running: bool,
    next: Option<Job>,
}

fn submit(work: &Arc<Mutex<Work>>, job: Job) {
    let mut state = work_guard(work);
    state.next = Some(job);
    if state.running {
        return;
    }
    state.running = true;
    drop(state);
    let work = work.clone();
    std::thread::spawn(move || {
        let mut running = RunningReset {
            work: &work,
            armed: true,
        };
        loop {
            let job = {
                let mut state = work_guard(&work);
                let Some(job) = state.next.take() else {
                    state.running = false;
                    running.armed = false;
                    break;
                };
                job
            };
            let pixels = draw(&job.key);
            (job.publish)(pixels);
        }
    });
}

fn work_guard(work: &Mutex<Work>) -> MutexGuard<'_, Work> {
    work.lock().unwrap_or_else(|error| error.into_inner())
}

struct RunningReset<'a> {
    work: &'a Mutex<Work>,
    armed: bool,
}

impl Drop for RunningReset<'_> {
    fn drop(&mut self) {
        if self.armed {
            work_guard(self.work).running = false;
        }
    }
}

fn normalized_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() {
        ratio.clamp(0.35, 3.0)
    } else {
        1.6
    }
}

#[derive(Default)]
struct Cache {
    requested: Option<Key>,
    shown: Option<Key>,
    previous: Option<Key>,
    id: u64,
}

pub fn wire(ui: &AppWindow) {
    connect(ui, false);
}

#[doc(hidden)]
pub fn onizle(ui: &AppWindow) {
    crate::theme_fonts::prepare(ui, 2);
    connect(ui, true);
    ui.global::<crate::Theme>().set_kind(2);
}

fn connect(ui: &AppWindow, synchronous: bool) {
    let cache = Rc::new(RefCell::new(Cache::default()));
    let work = Arc::new(Mutex::new(Work::default()));
    let weak = ui.as_weak();
    let ready = cache.clone();
    let window = weak.clone();
    ui.global::<Sinema>().on_yayinla(move |image, fade| {
        if let Some(ui) = window.upgrade() {
            let id = ready.borrow().id;
            apply(&ui, &ready, id, image, fade);
        }
    });
    let cleared = cache.clone();
    let window = weak.clone();
    ui.global::<Sinema>().on_temizle(move || {
        let mut c = cleared.borrow_mut();
        c.id += 1;
        c.requested = None;
        c.shown = None;
        c.previous = None;
        let id = c.id as i32;
        drop(c);
        if let Some(ui) = window.upgrade() {
            ui.global::<Sinema>().set_istek(id);
        }
    });
    ui.global::<Sinema>()
        .on_hazirla(move |track, cover, ratio, mode, fade| {
            let Some(ui) = weak.upgrade() else { return };
            let g = ui.global::<Sinema>();
            let cover = cover.to_rgba8().filter(|p| p.width() > 0 && p.height() > 0);
            let key = Key {
                // Parça yalnız kapaksız perdenin rengini seçer; aynı resim yeniden çizilmesin.
                track: match cover {
                    Some(_) => String::new(),
                    None => track.to_string(),
                },
                ratio: normalized_ratio(ratio),
                mode,
                cover,
            };
            let mut c = cache.borrow_mut();
            if c.requested.as_ref() == Some(&key) {
                return;
            }
            c.id += 1;
            g.set_istek(c.id as i32);
            c.requested = Some(key.clone());
            if c.shown.as_ref() == Some(&key) {
                return;
            }
            // Solma bitince önceki perde arayüzden silinir; o zaman yeniden çizilir.
            if c.previous.as_ref() == Some(&key) && g.get_onceki().size().width > 0 {
                let image = g.get_onceki();
                c.previous = c.shown.take();
                c.shown = Some(key);
                g.set_onceki(g.get_perde());
                g.set_perde(image);
                g.set_gecis(fade);
                return;
            }
            // Ekran yönü veya yazı bölgesi değiştiğinde eski ışık yeni yazının altında kalmasın.
            if c.shown.as_ref().is_some_and(|old| old.mode != mode) {
                g.set_perde(Image::default());
                c.shown = None;
            }
            g.set_onceki(Image::default());
            c.previous = None;
            let id = c.id;
            drop(c);
            if synchronous {
                apply(&ui, &cache, id, Image::from_rgba8(draw(&key)), fade);
            } else {
                let weak = weak.clone();
                let publish = Box::new(move |pixels| {
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        let g = ui.global::<Sinema>();
                        if g.get_istek() == id as i32 {
                            g.invoke_yayinla(Image::from_rgba8(pixels), fade);
                        }
                    });
                });
                submit(&work, Job { key, publish });
            }
        });
}

fn apply(ui: &AppWindow, cache: &RefCell<Cache>, id: u64, image: Image, fade: bool) {
    let mut c = cache.borrow_mut();
    if c.id != id {
        return;
    }
    let g = ui.global::<Sinema>();
    c.previous = c.shown.take();
    c.shown = c.requested.clone();
    g.set_onceki(g.get_perde());
    g.set_perde(image);
    g.set_gecis(fade);
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

fn draw(key: &Key) -> Pixels {
    let ratio = normalized_ratio(key.ratio);
    let (w, h) = if ratio > 1.6 {
        (1280, (1280.0 / ratio).round() as u32)
    } else {
        ((800.0 * ratio).round() as u32, 800)
    };
    let (w, h) = (w.max(1), h.max(1));
    let mut output = Pixels::new(w, h);
    // Küçük kopyada bulanıklaştırıp büyütmek tam perdeyi birkaç kez dolaşmayı önler.
    let cover = key.cover.as_ref().map(|px| {
        let src = RgbaImage::from_raw(px.width(), px.height(), px.as_bytes().to_vec()).unwrap();
        let small = imageops::thumbnail(&src, w / 5, h / 5);
        let (sw, sh) = small.dimensions();
        let cw = sw.min((sh as f32 * ratio).round() as u32).max(1);
        let ch = sh.min((sw as f32 / ratio).round() as u32).max(1);
        let crop = imageops::crop_imm(&small, (sw - cw) / 2, (sh - ch) / 2, cw, ch).to_image();
        let blur = imageops::blur(&crop, 1.8);
        imageops::resize(&blur, w, h, imageops::FilterType::Triangle)
    });
    let lut: [f32; 256] = std::array::from_fn(|i| linear(i as u8));
    let palette = [
        [68, 53, 102],
        [29, 68, 83],
        [92, 41, 54],
        [32, 61, 54],
        [69, 39, 83],
        [83, 57, 32],
    ];
    let seed = key
        .track
        .bytes()
        .fold(0usize, |v, b| v.wrapping_mul(31).wrapping_add(b as usize));
    let tint = palette[seed % palette.len()];
    for (i, pixel) in output.make_mut_slice().iter_mut().enumerate() {
        let x = (i as u32 % w) as f32 / w as f32;
        let y = (i as u32 / w) as f32 / h as f32;
        let Some(cover) = &cover else {
            let glow = 1.0 - smooth((x - 0.78).hypot(y - 0.08) / 0.77);
            let base = [13u8, 11, 20];
            let c = |j: usize| (base[j] as f32 + (tint[j] - base[j]) as f32 * glow) as u8;
            *pixel = Rgba8Pixel::new(c(0), c(1), c(2), 255);
            continue;
        };
        let Rgba([r, g, b, a]) = cover.get_pixel(i as u32 % w, i as u32 / w);
        let alpha = f32::from(*a) / 255.0;
        let light = match key.mode {
            0 => smooth((x - 0.58) / 0.23) * smooth((0.52 - y) / 0.34),
            1 => 0.09 * smooth((0.23 - y) / 0.18),
            2 => smooth((0.28 - y) / 0.25),
            _ => 0.0,
        };
        let limit = 0.085 + 0.66 * light;
        let lum = 0.2126 * lut[*r as usize] + 0.7152 * lut[*g as usize] + 0.0722 * lut[*b as usize];
        // sRGB'de aşağı yuvarlamak tavanın aşılmasını önler. Koyu kapakta renk korunur.
        let scale = (limit / lum.max(0.001)).sqrt().min(0.86 + light * 0.14);
        let shade =
            |v: u8, base: u8| (v as f32 * scale * alpha + base as f32 * (1.0 - alpha)) as u8;
        *pixel = Rgba8Pixel::new(shade(*r, 13), shade(*g, 11), shade(*b, 20), 255);
    }
    output
}

fn linear(c: u8) -> f32 {
    let v = f32::from(c) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(rgb: [u8; 3]) -> f32 {
        0.2126 * linear(rgb[0]) + 0.7152 * linear(rgb[1]) + 0.0722 * linear(rgb[2])
    }

    #[test]
    fn perde_yazi_bolgesinde_parlakligi_sinirlar() {
        for rgb in [
            [255, 255, 255],
            [0, 0, 0],
            [0, 255, 0],
            [255, 0, 0],
            [0, 0, 255],
        ] {
            let [r, g, b] = rgb;
            let mut cover = Pixels::new(32, 32);
            cover.make_mut_slice().fill(Rgba8Pixel::new(r, g, b, 255));
            for (mode, ratio) in [(0, 1.6), (1, 0.46), (2, 0.5), (3, 1.8)] {
                let pixels = draw(&Key {
                    track: "örnek".into(),
                    ratio,
                    mode,
                    cover: Some(cover.clone()),
                });
                let w = pixels.width() as usize;
                let h = pixels.height() as usize;
                for (i, p) in pixels.as_slice().iter().enumerate() {
                    let x = (i % w) as f32 / w as f32;
                    let y = (i / w) as f32 / h as f32;
                    let lum = luminance([p.r, p.g, p.b]);
                    assert!(lum <= 0.75);
                    if mode == 1 && y < 0.23 {
                        assert!(lum <= 0.15);
                        continue;
                    }
                    if mode == 0 && x > 0.58 && y < 0.52 || mode == 2 && y < 0.28 {
                        continue;
                    }
                    assert!(lum <= 0.09, "{rgb:?}, kip {mode}, {x} {y}: {lum}");
                    let pale = [p.r, p.g, p.b].map(|c| (204.0 + f32::from(c) * 0.2) as u8);
                    let contrast = (luminance(pale) + 0.05) / (lum + 0.05);
                    assert!(contrast >= 4.5, "{rgb:?}, kip {mode}: {contrast}");
                }
            }
        }
    }

    #[test]
    fn non_finite_ratio_uses_safe_dimensions() {
        let pixels = draw(&Key {
            track: "örnek".into(),
            ratio: f32::NAN,
            mode: 3,
            cover: None,
        });
        assert!(pixels.width() >= 1);
        assert!(pixels.height() >= 1);
        assert_eq!(normalized_ratio(f32::NAN), 1.6);
    }

    #[test]
    fn removed_personal_background_falls_back_to_song_cover() {
        use crate::display_prefs::tests::test_window;

        let ui = test_window();
        let global = ui.global::<Sinema>();
        let mut cover = Pixels::new(8, 8);
        cover
            .make_mut_slice()
            .fill(Rgba8Pixel::new(10, 20, 30, 255));
        let cover = Image::from_rgba8(cover);
        assert_eq!(global.invoke_background(cover.clone()).size(), cover.size());

        let custom = Pixels::new(16, 16);
        global.set_user_background(Image::from_rgba8(custom));
        assert_eq!(global.invoke_background(cover.clone()).size().width, 16);

        global.set_user_background(Image::default());
        assert_eq!(global.invoke_background(cover.clone()).size(), cover.size());
    }
}
