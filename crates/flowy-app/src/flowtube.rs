//! Flowtube'un kapak ışığı: kapak bir kez küçültülüp bulanıklaştırılır, üstünde yazı okunacak kadar
//! koyultulur ve siyaha eritilir. Tek işçi çalışır; her kip için yalnız son istek bekler.
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};

use image::{RgbaImage, imageops};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::{AppWindow, Isik, MenuEntry, Theme};

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// 0 ana sayfa ve kütüphane, 1 liste, 2 telefon sözleri, 3 telefon ana sayfası, 4 telefon listesi.
const KIPLER: usize = 5;
/// Işığın en parlak yerinde ışıklılık tavanı: üstüne gelinen satırda bile ikinci derece yazı 4,5:1 kalır.
const TAVAN: f32 = 0.0595;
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
    let isci = kuyruk.clone();
    let acildi = std::thread::Builder::new().spawn(move || {
        let kuyruk = isci;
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
    if let Err(hata) = acildi {
        crate::diag::log("kapak-isigi", hata);
        // Bekleyen kapak sırada kalır; sonraki istek işçiyi yeniden açmayı dener.
        kilit(&kuyruk).calisiyor = false;
    }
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
    ui.global::<Isik>().on_renk(|resim| {
        resim
            .to_rgba8()
            .map_or_else(slint::Color::default, |p| baskin(&p))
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
        0 | 3 => g.set_ana(resim),
        1 | 4 => g.set_liste(resim),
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

/// Kapağın baskın rengi. Seyrek örnek yeter.
fn baskin(p: &Pixels) -> slint::Color {
    let adim = (p.as_slice().len() / 4000).max(1) | 1;
    let ornek: Vec<_> = p.as_slice().iter().step_by(adim).copied().collect();
    let [r, g, b] = crate::plakci::raf::baskin(&ornek).unwrap_or_default();
    slint::Color::from_rgb_u8(r, g, b)
}

/// Kapağın bulanık hâli, `ZEMIN` siyahına erimiş olarak.
fn ciz(kip: usize, kapak: &Pixels) -> Pixels {
    // (genişlik, yükseklik, güç, ışığın bittiği yer); taslaktaki değerler.
    let (w, h, guc, son) = [
        (260u32, 98u32, 0.30f32, 1.0f32),
        (260, 184, 0.62, 0.95),
        (130, 220, 0.26, 0.0),
        (130, 110, 0.34, 1.0),
        (130, 190, 0.62, 0.95),
    ][kip];
    // Söz sayfasında ışık kapağın baskın rengiyle yarı yarıya karışır, altı da o rengin koyusudur.
    let (ton, pay, zemin) = if kip == 2 {
        let t = baskin(kapak);
        let t = [t.red(), t.green(), t.blue()].map(f32::from);
        (t, 0.5, t.map(|c| c * 0.088))
    } else {
        ([0.0; 3], 0.0, [ZEMIN; 3])
    };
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
        let mut renk = [(r, 0), (g, 1), (b, 2)]
            .map(|(c, k)| (f32::from(c) * (1.0 - pay) + ton[k] * pay) * g_ + zemin[k] * (1.0 - g_));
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

/// Flowtube'da şarkı menüsünün sırası ve simgeleri. Alt menüler girişleriyle birlikte taşınır;
/// eylemler, durumlar ve giriş sayısı değişmez.
pub fn menu_duzeni(
    entries: Vec<MenuEntry>,
    mut subs: Vec<Vec<MenuEntry>>,
) -> (Vec<MenuEntry>, Vec<Vec<MenuEntry>>) {
    use crate::pages::MenuAction as M;
    subs.resize(entries.len(), Vec::new());
    let mut satirlar: Vec<_> = entries.into_iter().zip(subs).collect();
    for (e, _) in &mut satirlar {
        let simge = match M::from_index(e.action) {
            Some(M::AddLast) => "list-music",
            Some(M::AddNext) => "sonra",
            Some(M::AddToPlaylist) => "listeye",
            Some(M::ShareCard) => "disa",
            Some(M::RejectRecommendation) => "ban",
            _ => continue,
        };
        e.icon = simge.into();
    }
    satirlar.sort_by_key(|(e, _)| match M::from_index(e.action) {
        Some(M::Radio) => 0,
        Some(M::AddNext) => 1,
        Some(M::AddLast) => 2,
        Some(M::Like) => 3,
        Some(M::Download) => 4,
        Some(M::AddToPlaylist) => 5,
        Some(M::SongTrim) => 6,
        Some(M::RemoveFromPlaylist | M::RemoveDownload) => 7,
        Some(M::GoArtist) => 8,
        Some(M::GoAlbum) => 9,
        Some(M::Details) => 10,
        Some(M::OtherRecording) => 11,
        Some(M::RejectRecommendation) => 13,
        Some(M::Snooze) => 14,
        Some(M::BlockTrack) => 15,
        Some(M::ShareCard) => 16,
        Some(M::ShareFile) => 17,
        _ => 12,
    });
    satirlar.into_iter().unzip()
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
                if kip != 2 {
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

    #[test]
    fn menu_duzeni_girisi_alt_menusuyle_tasir() {
        use crate::pages::MenuAction as M;
        let giris = |a: M| MenuEntry {
            action: a.index(),
            ..Default::default()
        };
        let alt = vec![giris(M::Note)];
        let (e, s) = menu_duzeni(
            vec![
                giris(M::AddLast),
                giris(M::ShareCard),
                giris(M::GoArtist),
                giris(M::Radio),
            ],
            vec![Vec::new(), Vec::new(), alt],
        );
        let sira: Vec<_> = e.iter().map(|e| e.action).collect();
        assert_eq!(
            sira,
            [M::Radio, M::AddLast, M::GoArtist, M::ShareCard].map(M::index)
        );
        let uzunluk: Vec<_> = s.iter().map(Vec::len).collect();
        assert_eq!(uzunluk, [0, 0, 1, 0]);
    }
}
