//! Flowtube'un kapak ışığı: kapak bir kez küçültülüp bulanıklaştırılır, üstünde yazı okunacak kadar
//! koyultulur ve siyaha eritilir. Tek işçi çalışır; her kip için yalnız son istek bekler.
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};

use image::{RgbaImage, imageops};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::{AppWindow, Isik, Theme};

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// 0 ana sayfa ve kütüphane, 1 liste, 2 telefon sözleri.
const KIPLER: usize = 3;
/// Işığın en parlak yerinde ışıklılık tavanı: üstüne gelinen satırda bile ikinci derece yazı 4,5:1 kalır.
const TAVAN: f32 = 0.06;
const ZEMIN: f32 = 3.0;

struct Is {
    kapak: Pixels,
    yayinla: Box<dyn FnOnce(Pixels) + Send>,
}

#[derive(Default)]
struct Kuyruk {
    calisiyor: bool,
    bekleyen: [Option<Is>; KIPLER],
}

fn kilit(kuyruk: &Mutex<Kuyruk>) -> MutexGuard<'_, Kuyruk> {
    kuyruk.lock().unwrap_or_else(|hata| hata.into_inner())
}

/// İşçi bir kapakta çökerse sonraki istek yeni işçi açabilsin.
struct Birak<'a>(&'a Mutex<Kuyruk>, bool);

impl Drop for Birak<'_> {
    fn drop(&mut self) {
        if self.1 {
            kilit(self.0).calisiyor = false;
        }
    }
}

fn gonder(kuyruk: &Arc<Mutex<Kuyruk>>, kip: usize, is: Is) {
    let mut durum = kilit(kuyruk);
    durum.bekleyen[kip] = Some(is);
    if durum.calisiyor {
        return;
    }
    durum.calisiyor = true;
    drop(durum);
    let kuyruk = kuyruk.clone();
    std::thread::spawn(move || {
        let mut birak = Birak(&kuyruk, true);
        loop {
            let (kip, is) = {
                let mut durum = kilit(&kuyruk);
                let sirada = (0..KIPLER).find_map(|i| durum.bekleyen[i].take().map(|is| (i, is)));
                let Some(sirada) = sirada else {
                    durum.calisiyor = false;
                    birak.1 = false;
                    break;
                };
                sirada
            };
            (is.yayinla)(ciz(kip, &is.kapak));
        }
    });
}

/// İstenen son kapak ve istek numarası. Kapak tutulur ki adresi başka bir görsele geçmesin.
#[derive(Default)]
struct Istek {
    kapak: Option<Pixels>,
    no: u64,
}

pub fn wire(ui: &AppWindow) {
    baglan(ui, false);
}

#[doc(hidden)]
pub fn onizle(ui: &AppWindow) {
    crate::theme_fonts::prepare(ui, 9);
    baglan(ui, true);
    ui.global::<Theme>().set_kind(9);
}

fn baglan(ui: &AppWindow, hemen: bool) {
    let istekler: Rc<RefCell<[Istek; KIPLER]>> = Rc::default();
    let kuyruk: Arc<Mutex<Kuyruk>> = Arc::default();
    let weak = ui.as_weak();
    let gelen = istekler.clone();
    ui.global::<Isik>().on_geldi(move |kip, no, resim| {
        let (Some(ui), Ok(kip)) = (weak.upgrade(), usize::try_from(kip)) else {
            return;
        };
        if kip < KIPLER && gelen.borrow()[kip].no == no as u64 {
            yaz(&ui, kip, resim);
        }
    });
    let weak = ui.as_weak();
    ui.global::<Isik>().on_iste(move |resim, kip| {
        let (Some(ui), Ok(kip)) = (weak.upgrade(), usize::try_from(kip)) else {
            return;
        };
        if kip >= KIPLER {
            return;
        }
        let kapak = resim.to_rgba8().filter(|p| p.width() > 0 && p.height() > 0);
        let adres = |p: &Option<Pixels>| p.as_ref().map(|p| p.as_slice().as_ptr());
        let mut istekler = istekler.borrow_mut();
        let istek = &mut istekler[kip];
        if adres(&istek.kapak) == adres(&kapak) {
            return;
        }
        istek.kapak = kapak.clone();
        // Slint'te 32 bitlik sayı olarak taşınır.
        istek.no = (istek.no + 1) % i32::MAX as u64;
        let no = istek.no;
        drop(istekler);
        let Some(kapak) = kapak else {
            yaz(&ui, kip, Image::default());
            return;
        };
        if hemen {
            yaz(&ui, kip, Image::from_rgba8(ciz(kip, &kapak)));
            return;
        }
        let weak = weak.clone();
        let yayinla = Box::new(move |pikseller| {
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.global::<Isik>().invoke_geldi(
                    kip as i32,
                    no as i32,
                    Image::from_rgba8(pikseller),
                );
            });
        });
        gonder(&kuyruk, kip, Is { kapak, yayinla });
    });
}

fn yaz(ui: &AppWindow, kip: usize, resim: Image) {
    let g = ui.global::<Isik>();
    match kip {
        0 => g.set_ana(resim),
        1 => g.set_liste(resim),
        _ => g.set_soz(resim),
    }
}

fn dogrusal(v: f32) -> f32 {
    let v = v / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn isiklilik([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * dogrusal(r) + 0.7152 * dogrusal(g) + 0.0722 * dogrusal(b)
}

/// Kapağın bulanık hâli, `ZEMIN` siyahına erimiş olarak.
fn ciz(kip: usize, kapak: &Pixels) -> Pixels {
    // (genişlik, yükseklik, güç, ışığın bittiği yer); taslaktaki değerler.
    let (w, h, guc, son) = [
        (260u32, 98u32, 0.30f32, 1.0f32),
        (260, 184, 0.62, 0.95),
        (130, 220, 0.52, 0.0),
    ][kip];
    let kaynak = RgbaImage::from_raw(kapak.width(), kapak.height(), kapak.as_bytes().to_vec())
        .unwrap_or_else(|| RgbaImage::new(1, 1));
    // Küçük kopyada bulanıklaştırıp büyütmek aynı yumuşaklığı çok daha ucuza verir.
    let (kw, kh) = (w / 4, w.max(h) / 4);
    let kucuk = imageops::resize(&kaynak, kw, kh, imageops::FilterType::Triangle);
    let bulanik = imageops::blur(&kucuk, kw as f32 * 0.16);
    let kirpik = imageops::crop_imm(&bulanik, 0, 0, kw, (h / 4).min(kh)).to_image();
    let genis = imageops::resize(&kirpik, w, h, imageops::FilterType::Triangle);
    let mut cikti = Pixels::new(w, h);
    for (i, hedef) in cikti.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let image::Rgba([r, g, b, a]) = *genis.get_pixel(x, y);
        let uzak = if son > 0.0 {
            (1.0 - (y as f32 / h as f32 / son).min(1.0)).powf(1.1)
        } else {
            1.0
        };
        let g_ = guc * uzak * f32::from(a) / 255.0;
        let mut renk = [r, g, b].map(|c| f32::from(c) * g_ + ZEMIN * (1.0 - g_));
        let isik = isiklilik(renk);
        if isik > TAVAN {
            // Doğrusal ışıkta oranlamak tonu korur; sRGB üssü yaklaşık 2,2'dir, kalan fark aşağı kırpılır.
            let oran = (TAVAN / isik).powf(1.0 / 2.0);
            renk = renk.map(|c| c * oran);
        }
        let [r, g, b] = renk.map(|c| c as u8);
        *hedef = Rgba8Pixel::new(r, g, b, 255);
    }
    cikti
}

#[cfg(test)]
mod tests {
    use super::*;

    /// En parlak kapakta bile, satırın üstüne gelinmişken ikinci derece yazı 4,5:1 kalır.
    #[test]
    fn kapak_isiginin_ustunde_yazi_okunur() {
        for rgb in [
            [255, 255, 255],
            [255, 255, 0],
            [0, 255, 255],
            [0, 255, 0],
            [255, 0, 0],
            [0, 0, 255],
            [0, 0, 0],
        ] {
            let mut kapak = Pixels::new(24, 24);
            kapak
                .make_mut_slice()
                .fill(Rgba8Pixel::new(rgb[0], rgb[1], rgb[2], 255));
            for kip in 0..KIPLER {
                let isik = ciz(kip, &kapak);
                for p in isik.as_slice() {
                    let ust = |alfa: f32, c: u8| f32::from(c) * (1.0 - alfa) + 255.0 * alfa;
                    for perde in [0.0, 0.08, 0.1] {
                        let zemin = [p.r, p.g, p.b].map(|c| ust(perde, c));
                        let yazi = zemin.map(|c| c * 0.3 + 255.0 * 0.7);
                        let oran = (isiklilik(yazi) + 0.05) / (isiklilik(zemin) + 0.05);
                        assert!(oran >= 4.5, "{rgb:?} kip {kip} perde {perde}: {oran:.2}");
                    }
                }
                if kip < 2 {
                    let son = isik.as_slice().last().unwrap();
                    assert!(son.r <= 6 && son.g <= 6 && son.b <= 6, "altı siyah değil");
                }
            }
        }
    }

    #[test]
    fn bir_piksellik_kapak_da_cizilir() {
        for kip in 0..KIPLER {
            assert!(ciz(kip, &Pixels::new(1, 1)).width() > 1);
        }
    }
}
