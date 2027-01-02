//! Raf modeli: kitaplık satırlarından sırtlar. Sıra, süzgeç, klasör grupları, ölçüler, renkler ve
//! bir kez çizilip saklanan dikey ad görselleri buradadır; satırın kendisi
//! `AppState.library`de kalır.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use slint::{
    Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedString, VecModel, Weak,
};

use crate::{AppState, AppWindow, CardItem, Pages, Plakci, SidebarItem, Sirt};

/// Saklanan dikey ad görseli sınırı.
const SERIT_SAYISI: usize = 64;
/// Sırt aralığı ve klasör kutusunun genişliği (mantıksal piksel).
const ARALIK: f32 = 3.0;
const KUTU: f32 = 92.0;
/// Adın üstünde ve altında kalan boşluk toplamı.
const AD_PAYI: f32 = 34.0;

/// Kapaksız sırtların sabit renkleri: liste kimliğinden seçilir, sıra değişince değişmez.
const TABLO: [[u8; 3]; 12] = [
    [0xd0, 0x40, 0x2f],
    [0xe9, 0xe2, 0xcf],
    [0x2d, 0x7a, 0x52],
    [0x8f, 0xb7, 0xc9],
    [0x7a, 0x2b, 0x57],
    [0x2b, 0x4c, 0x7e],
    [0xd9, 0x8a, 0x3d],
    [0x3a, 0x3f, 0x47],
    [0xb9, 0xc7, 0x8f],
    [0x5c, 0x3a, 0x21],
    [0xc9, 0x9b, 0xb0],
    [0x1f, 0x6b, 0x75],
];
/// Beğenilenler her zaman sarı etiket rengindedir.
const BEGENILEN: [u8; 3] = [0xf2, 0xb6, 0x3c];
const ACIK_YAZI: [u8; 3] = [0xff, 0xff, 0xff];
const KOYU_YAZI: [u8; 3] = [0x20, 0x16, 0x0c];

fn parlaklik(c: [u8; 3]) -> f32 {
    let f = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
}

fn oran(a: [u8; 3], b: [u8; 3]) -> f32 {
    let (a, b) = (parlaklik(a), parlaklik(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn karistir(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    std::array::from_fn(|i| {
        (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    })
}

/// Sırt zemini ve üstündeki yazı: doygunluk en çok 0,65; karşıtlık en az 4,5. Sırtın kenar
/// gölgesi ve ışığı (%13) da hesaba katılır.
pub fn sirt_rengi(c: [u8; 3]) -> ([u8; 3], [u8; 3]) {
    let (max, min) = (
        c.iter().copied().max().unwrap_or(0),
        c.iter().copied().min().unwrap_or(0),
    );
    let doygunluk = if max == 0 {
        0.0
    } else {
        f32::from(max - min) / f32::from(max)
    };
    let mut z = c;
    if doygunluk > 0.65 {
        z = karistir([max; 3], c, 0.65 / doygunluk);
    }
    let yazi = if oran(z, ACIK_YAZI) >= oran(z, KOYU_YAZI) {
        ACIK_YAZI
    } else {
        KOYU_YAZI
    };
    // Yazı ortadaki ışıklı bölgededir: en kötü zemin ışığın ya da gölgenin altındaki renktir.
    let yeter = |z: [u8; 3]| {
        oran(karistir(z, [255; 3], 0.13), yazi).min(oran(karistir(z, [0; 3], 0.05), yazi)) >= 4.5
    };
    let uzak = if yazi == ACIK_YAZI { [0; 3] } else { [255; 3] };
    let mut t = 0.0;
    let taban = z;
    while !yeter(z) && t < 1.0 {
        t += 0.05;
        z = karistir(taban, uzak, t);
    }
    (z, yazi)
}

/// Kapağın en çok yer kaplayan rengi (renkli bölgeler biraz öne çıkar).
pub fn baskin(px: &[Rgba8Pixel]) -> Option<[u8; 3]> {
    let mut kova: HashMap<u16, (f32, [f32; 3])> = HashMap::new();
    for p in px {
        if p.a < 128 {
            continue;
        }
        let k = u16::from(p.r >> 5) << 6 | u16::from(p.g >> 5) << 3 | u16::from(p.b >> 5);
        let (max, min) = (p.r.max(p.g).max(p.b), p.r.min(p.g).min(p.b));
        let agirlik = 0.35 + f32::from(max - min) / 255.0;
        let e = kova.entry(k).or_default();
        e.0 += agirlik;
        for (t, v) in e.1.iter_mut().zip([p.r, p.g, p.b]) {
            *t += f32::from(v) * agirlik;
        }
    }
    kova.into_iter()
        .max_by(|a, b| a.1.0.total_cmp(&b.1.0).then(b.0.cmp(&a.0)))
        .map(|(_, (n, t))| t.map(|v| (v / n).round() as u8))
}

fn kimlik_rengi(id: &str) -> [u8; 3] {
    // Derleyici sürümünden bağımsız basit karma (FNV-1a).
    let h = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    TABLO[(h % TABLO.len() as u64) as usize]
}

/// Alçak penceredeki kısa sırt: ad yatay yazılır, genişlik ada yeter.
/// `Plakci.sirala` değerleri; üçüncüsü (`EN_COK`, 2) varsayılandır.
const SON_CALINANLAR: i32 = 0;
const ALFABETIK: i32 = 1;
const EN_COK: i32 = 2;

const KISA_SIRT: f32 = 100.0;
const KISA_GENIS: f32 = 104.0;

/// Sırt genişliği: şarkı sayısının logaritmasından 40–62 px; sayı bilinmiyorsa orta.
fn genislik(sayi: i32, olcek: f32) -> f32 {
    let w = if sayi <= 0 {
        46.0
    } else {
        40.0 + 22.0 * ((sayi as f32).ln() / 500f32.ln()).clamp(0.0, 1.0)
    };
    (w * olcek).round()
}

/// Kimlikten gelen küçük, sabit sapma: raf elle dizilmiş gibi durur.
fn sapma(id: &str, mod_: u32) -> f32 {
    let h = id
        .bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    (h % mod_) as f32
}

/// Rafın kurulduğu girdiler.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Girdi {
    pub suzgec: i32,
    pub sirala: i32,
    pub acik_klasor: i32,
    /// En uzun sırtın yüksekliği.
    pub boy: f32,
    pub olcek: f32,
    pub cevrimdisi: bool,
}

/// Raftaki bir yer: klasör kutusu ya da satır.
#[derive(Debug, PartialEq)]
enum Yer {
    Kutu {
        klasor: i32,
        ad: SharedString,
        icindekiler: Vec<usize>,
        acik: bool,
    },
    Plak {
        satir: usize,
        klasorde: bool,
    },
}

fn suzgecten_gecer(it: &SidebarItem, suzgec: i32) -> bool {
    // 11, 12, 13: tür süzgeci ve yalnız indirilenler (Flowfy iki çipi birden seçtirir).
    if suzgec > 10 && !it.downloaded {
        return false;
    }
    match suzgec % 10 {
        1 => matches!(
            it.kind.as_str(),
            "playlist" | "rplaylist" | "liked" | "smart" | "automatic"
        ),
        2 => it.kind == "artist",
        3 => it.kind == "album",
        4 => it.downloaded,
        _ => true,
    }
}

/// Satırların raftaki sırası. Sabitlenenler baştadır ve klasöre girmez; klasör, ilk listesinin
/// yerinde tek kutudur ve açılınca listeleri kutunun sağına dizilir. Süzgeç ya da arama
/// açıkken klasör kutusu yoktur: eşleşenler doğrudan görünür.
fn yerler(
    satirlar: &[SidebarItem],
    klasorler: &[flowy_store::Folder],
    sabit: usize,
    g: Girdi,
    eslesir: &dyn Fn(&SidebarItem) -> bool,
    aramada: bool,
) -> Vec<Yer> {
    let mut sira: Vec<usize> = (0..satirlar.len())
        .filter(|&i| suzgecten_gecer(&satirlar[i], g.suzgec) && eslesir(&satirlar[i]))
        .collect();
    // Sabitlenenler kendi sırasıyla üstte kalır; altındakiler seçilen sıraya girer.
    let bas = sira.iter().take_while(|&&i| i < sabit).count();
    match g.sirala {
        SON_CALINANLAR => {
            sira[bas..].sort_by_key(|&i| std::cmp::Reverse(satirlar[i].recent));
        }
        ALFABETIK => {
            sira[bas..].sort_by_cached_key(|&i| crate::pages::controller::fold(&satirlar[i].title));
        }
        // Süzgeç açıkken aynı kural o türün içinde işler.
        _ => {
            let kalan = sira.split_off(bas);
            sira.extend(crate::pages::library::most_played(kalan, |&i| {
                let it = &satirlar[i];
                (u32::try_from(it.plays).unwrap_or(0), i64::from(it.seen))
            }));
        }
    }
    let grupla = !aramada && matches!(g.suzgec, 0 | 1);
    let klasor = |i: usize| {
        if grupla && !satirlar[i].pinned {
            satirlar[i].folder
        } else {
            0
        }
    };
    let mut gorulen: Vec<i32> = Vec::new();
    let mut out = Vec::new();
    for &i in &sira {
        let k = klasor(i);
        if k == 0 {
            out.push(Yer::Plak {
                satir: i,
                klasorde: false,
            });
            continue;
        }
        if gorulen.contains(&k) {
            continue;
        }
        gorulen.push(k);
        let icindekiler: Vec<usize> = sira.iter().copied().filter(|&j| klasor(j) == k).collect();
        let acik = g.acik_klasor == k;
        out.push(Yer::Kutu {
            klasor: k,
            ad: satirlar[i].folder_name.clone(),
            icindekiler: icindekiler.clone(),
            acik,
        });
        if acik {
            out.extend(icindekiler.into_iter().map(|satir| Yer::Plak {
                satir,
                klasorde: true,
            }));
        }
    }
    // Boş kutular ve yalnız sabitlenenleri içerenler, liste sırasının ardından gelir.
    if grupla {
        for f in klasorler {
            let Ok(k) = i32::try_from(f.id) else {
                continue;
            };
            if k > 0 && !gorulen.contains(&k) {
                out.push(Yer::Kutu {
                    klasor: k,
                    ad: f.name.as_str().into(),
                    icindekiler: Vec::new(),
                    acik: g.acik_klasor == k,
                });
            }
        }
    }
    out
}

/// Dikey ad görselinin kimliği: ad, uzunluk, yazı ölçeği ve ekran ölçeği.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SeritAnahtar {
    ad: String,
    boy: u32,
    yazi: u32,
    olcek: u32,
}

#[derive(Default)]
struct Hal {
    girdi: Option<Girdi>,
    klasorler: Vec<flowy_store::Folder>,
    model: Option<Rc<VecModel<Sirt>>>,
    /// Telefon ana sayfasının kısayolları (bir kez istendiyse).
    kisayol: Option<Rc<VecModel<Sirt>>>,
    /// Kapak adresinden sırt rengi: kapak bellekten atılsa da renk değişmez.
    renkler: HashMap<String, [u8; 3]>,
    /// En eski başta.
    seritler: Vec<(SeritAnahtar, Image)>,
    bekleyen: Vec<SeritAnahtar>,
    // Tema değişiminden önce yola çıkan çizimler yeni önbelleğe giremez.
    nesil: u64,
}

thread_local! {
    static HAL: RefCell<Hal> = RefCell::default();
}

pub fn wire(ui: &AppWindow) {
    let g = ui.global::<Plakci>();
    let weak = ui.as_weak();
    g.on_seritleri_temizle(move || {
        if let Some(ui) = weak.upgrade() {
            birak(&ui);
        }
    });
    let weak = ui.as_weak();
    g.on_kur(move |boy, olcek| {
        let Some(ui) = weak.upgrade() else { return };
        let p = ui.global::<Plakci>();
        // Süzgeç ve sıralama yalnız raf temalarında seçilir; Klasik kenar çubuğu temadan kalan
        // seçimi uygulamaz (orada kaldıracak düğme yok).
        let raf_temasi = matches!(ui.global::<crate::Theme>().get_kind(), 1..=3 | 7 | 9);
        // Kenar çubuğu sırt çizmez: raf temasından kalan görseller bırakılır.
        if !raf_temasi {
            birak(&ui);
        }
        let girdi = Girdi {
            suzgec: if raf_temasi { p.get_suzgec() } else { 0 },
            sirala: if raf_temasi { p.get_sirala() } else { EN_COK },
            acik_klasor: p.get_acik_klasor(),
            boy,
            olcek,
            cevrimdisi: ui.global::<Pages>().get_offline(),
        };
        HAL.with_borrow_mut(|h| h.girdi = Some(girdi));
        kur(&ui, girdi);
    });
    let weak = ui.as_weak();
    g.on_serit_iste(move |satir| {
        if let (Some(ui), Ok(satir)) = (weak.upgrade(), usize::try_from(satir)) {
            serit_iste(&ui, satir);
        }
    });
    let weak = ui.as_weak();
    g.on_kapak_geldi(move |satir| {
        if let (Some(ui), Ok(satir)) = (weak.upgrade(), usize::try_from(satir)) {
            kapak_geldi(&ui, satir);
        }
    });
    let weak = ui.as_weak();
    g.on_kisayol_kur(move || {
        if let Some(ui) = weak.upgrade() {
            kisayol_kur(&ui);
        }
    });
    g.on_karton_rengi(|id| {
        let (zemin, murekkep) = sirt_rengi(kimlik_rengi(&id));
        Sirt {
            zemin: rgb(zemin),
            murekkep: rgb(murekkep),
            ..Default::default()
        }
    });
    g.on_harf_bul(|items, harf, simdi| harf_bul(&items, &harf, simdi));
}

/// Rafı ve çizilmiş sırt adlarını bırakır.
fn birak(ui: &AppWindow) {
    let model = HAL.with_borrow_mut(|h| {
        h.nesil += 1;
        h.bekleyen.clear();
        h.seritler.clear();
        h.girdi = None;
        h.model.take()
    });
    if let Some(model) = model {
        serit_sil(&model, None);
    }
    let p = ui.global::<Plakci>();
    p.set_raf(ModelRc::default());
    p.set_raf_genislik(0.0);
}

pub fn klasorleri_yaz(klasorler: Vec<flowy_store::Folder>) {
    HAL.with_borrow_mut(|h| h.klasorler = klasorler);
}

/// Kitaplık yenilendi: raf ekrandaysa (en az bir kez kurulduysa) yeniden kurulur.
pub fn yenile(ui: &AppWindow) {
    if let Some(girdi) = HAL.with_borrow(|h| h.girdi) {
        kur(ui, girdi);
    }
    if HAL.with_borrow(|h| h.kisayol.is_some()) {
        kisayol_kur(ui);
    }
}

/// Kısayolların satırları: Beğenilenler ve sabitlenenler, sonra son çalınanlar (`satirlar` zaten
/// bu sıradadır). En çok sekiz; dörtten azsa ızgara hiç çizilmez.
fn kisayollar(adet: usize) -> usize {
    if adet < 4 { 0 } else { adet.min(8) }
}

fn kisayol_kur(ui: &AppWindow) {
    let satirlar: Vec<SidebarItem> = ui.global::<AppState>().get_library().iter().collect();
    let cevrimdisi = ui.global::<Pages>().get_offline();
    let out: Vec<Sirt> = satirlar
        .iter()
        .take(kisayollar(satirlar.len()))
        .enumerate()
        .map(|(i, it)| {
            let (zemin, murekkep) = sirt_rengi(renk(it));
            Sirt {
                index: i as i32,
                ad: it.title.clone(),
                alt: it.subtitle.clone(),
                zemin: rgb(zemin),
                murekkep: rgb(murekkep),
                sira: -1,
                soluk: cevrimdisi && !it.downloaded,
                ..Default::default()
            }
        })
        .collect();
    let model = Rc::new(VecModel::from(out));
    ui.global::<Plakci>()
        .set_kisayol(ModelRc::from(model.clone()));
    HAL.with_borrow_mut(|h| h.kisayol = Some(model));
}

fn renk(it: &SidebarItem) -> [u8; 3] {
    let bilinen = HAL.with_borrow(|h| h.renkler.get(it.art_url.as_str()).copied());
    if let Some(c) = bilinen {
        return c;
    }
    if it.kind == "liked" {
        return BEGENILEN;
    }
    if !it.art_url.is_empty()
        && let Some(px) = it.art.to_rgba8()
        && let Some(c) = baskin(px.as_slice())
    {
        HAL.with_borrow_mut(|h| {
            // Sınır yalnız belleği korur; kitaplık bundan büyükse renkler yeniden hesaplanır.
            if h.renkler.len() > 2048 {
                h.renkler.clear();
            }
            h.renkler.insert(it.art_url.to_string(), c);
        });
        return c;
    }
    kimlik_rengi(&it.id)
}

fn rgb([r, g, b]: [u8; 3]) -> Color {
    Color::from_rgb_u8(r, g, b)
}

fn kur(ui: &AppWindow, g: Girdi) {
    let app = ui.global::<AppState>();
    let satirlar: Vec<SidebarItem> = app.get_library().iter().collect();
    let sabit = usize::try_from(app.get_library_pinned()).unwrap_or(0);
    let bas = usize::try_from(app.get_library_fixed()).unwrap_or(0);
    let ara = app.get_sidebar_query();
    let aramada = !ara.trim().is_empty();
    let igne = crate::pages::controller::fold(ara.as_str());
    let eslesir = |it: &SidebarItem| {
        !aramada
            || crate::pages::controller::fold(&it.title).contains(&igne)
            || crate::pages::controller::fold(&it.subtitle).contains(&igne)
    };
    let siralanir = !aramada && g.suzgec == 0 && g.sirala != ALFABETIK;
    let mut sol = 0.0;
    let mut out: Vec<Sirt> = Vec::new();
    let yerler = HAL.with_borrow(|h| yerler(&satirlar, &h.klasorler, sabit, g, &eslesir, aramada));
    for y in yerler {
        let s = match y {
            Yer::Kutu {
                klasor,
                ad,
                icindekiler,
                acik,
            } => {
                let renkler: Vec<Color> = icindekiler
                    .iter()
                    .take(6)
                    .map(|&i| rgb(sirt_rengi(renk(&satirlar[i])).0))
                    .collect();
                Sirt {
                    index: icindekiler.first().map_or(-1, |&i| i as i32),
                    tur: 1,
                    ad,
                    sayi: icindekiler.len() as i32,
                    klasor,
                    acik,
                    genis: (KUTU * g.olcek).round(),
                    boy: g.boy - 4.0,
                    renkler: ModelRc::new(VecModel::from(renkler)),
                    sira: -1,
                    pay: 4.0,
                    ..Default::default()
                }
            }
            Yer::Plak { satir, klasorde } => {
                let it = &satirlar[satir];
                let (zemin, murekkep) = sirt_rengi(renk(it));
                Sirt {
                    index: satir as i32,
                    tur: if klasorde { 2 } else { 0 },
                    ad: it.title.clone(),
                    alt: it.subtitle.clone(),
                    klasor: it.folder,
                    genis: if g.boy < KISA_SIRT {
                        (KISA_GENIS * g.olcek).round()
                    } else {
                        genislik(it.count, g.olcek)
                    },
                    boy: g.boy - sapma(&it.id, 10) * 2.0 * (g.boy / 176.0).min(1.0),
                    zemin: rgb(zemin),
                    murekkep: rgb(murekkep),
                    sira: if siralanir && satir >= bas && satir < sabit {
                        (satir - bas) as i32
                    } else {
                        -1
                    },
                    pay: sapma(&it.id, 7) * 3.0,
                    soluk: g.cevrimdisi && !it.downloaded,
                    ..Default::default()
                }
            }
        };
        let mut s = s;
        s.sol = sol;
        sol += s.genis + ARALIK;
        // Önceki kurulumda çizilmiş ad hemen gelir; yoksa sırt görününce istenir.
        if s.tur != 1 && g.boy >= KISA_SIRT {
            serit_koy(ui, &mut s, g.olcek);
        }
        out.push(s);
    }
    let model = Rc::new(VecModel::from(out));
    let p = ui.global::<Plakci>();
    p.set_raf_genislik((sol - ARALIK).max(0.0));
    p.set_raf(ModelRc::from(model.clone()));
    HAL.with_borrow_mut(|h| h.model = Some(model));
}

fn serit_anahtari(ui: &AppWindow, s: &Sirt, olcek: f32) -> SeritAnahtar {
    SeritAnahtar {
        ad: s.ad.to_string(),
        boy: (s.boy - AD_PAYI).max(24.0).round() as u32,
        yazi: (olcek * 100.0).round() as u32,
        olcek: (ui.window().scale_factor() * 100.0).round() as u32,
    }
}

/// Saklanan görsel varsa sırta koyar; yoksa `false`.
fn serit_koy(ui: &AppWindow, s: &mut Sirt, olcek: f32) -> bool {
    let anahtar = serit_anahtari(ui, s, olcek);
    HAL.with_borrow_mut(|h| {
        let Some(i) = h.seritler.iter().position(|(a, _)| *a == anahtar) else {
            return false;
        };
        let e = h.seritler.remove(i);
        s.serit_h = anahtar.boy as f32;
        s.serit_w = anahtar.boy as f32 * e.1.size().width as f32 / e.1.size().height.max(1) as f32;
        s.serit = e.1.clone();
        h.seritler.push(e);
        true
    })
}

/// Bu satırın sırtlarının adlarını ister. Aynı ad hem rafta hem klasörde olabilir.
fn serit_iste(ui: &AppWindow, satir: usize) {
    let (model, girdi) = HAL.with_borrow(|h| (h.model.clone(), h.girdi));
    let (Some(model), Some(g)) = (model, girdi) else {
        return;
    };
    for i in 0..model.row_count() {
        let Some(mut s) = model.row_data(i) else {
            continue;
        };
        if s.tur == 1 || s.index != satir as i32 || s.serit.size().width > 0 {
            continue;
        }
        if serit_koy(ui, &mut s, g.olcek) {
            model.set_row_data(i, s);
            continue;
        }
        let anahtar = serit_anahtari(ui, &s, g.olcek);
        let yeni = HAL.with_borrow_mut(|h| {
            let yeni = !h.bekleyen.contains(&anahtar);
            if yeni {
                h.bekleyen.push(anahtar.clone());
            }
            yeni
        });
        if yeni {
            serit_ciz(ui.as_weak(), anahtar);
        }
    }
}

fn serit_ciz(weak: Weak<AppWindow>, anahtar: SeritAnahtar) {
    let is = anahtar.clone();
    let nesil = HAL.with_borrow(|h| h.nesil);
    super::cizicide(
        move |p| {
            p.vertical_text(
                &is.ad,
                is.boy as f32,
                is.yazi as f32 / 100.0,
                is.olcek as f32 / 100.0,
            )
        },
        move |img| {
            if !HAL.with_borrow_mut(|h| {
                if h.nesil != nesil {
                    return false;
                }
                h.bekleyen.retain(|a| *a != anahtar);
                true
            }) {
                return;
            }
            let (Some(ui), Some(img)) = (weak.upgrade(), img) else {
                return;
            };
            serit_geldi(&ui, anahtar, super::gorsel(&img));
        },
    );
}

/// Aynı görseli paylaşan bütün sırtları temizle. Tema çıkışında tümü bırakılır.
fn serit_sil(model: &VecModel<Sirt>, eski: Option<&Image>) {
    for i in 0..model.row_count() {
        if let Some(mut s) = model.row_data(i)
            && s.serit.size().width > 0
            && eski.is_none_or(|img| s.serit == *img)
        {
            s.serit = Image::default();
            s.serit_w = 0.0;
            s.serit_h = 0.0;
            model.set_row_data(i, s);
        }
    }
}

fn serit_geldi(ui: &AppWindow, anahtar: SeritAnahtar, img: Image) {
    let (model, girdi, eski) = HAL.with_borrow_mut(|h| {
        h.seritler.push((anahtar.clone(), img));
        let eski = (h.seritler.len() > SERIT_SAYISI).then(|| h.seritler.remove(0).1);
        (h.model.clone(), h.girdi, eski)
    });
    let (Some(model), Some(g)) = (model, girdi) else {
        return;
    };
    if let Some(eski) = eski {
        serit_sil(&model, Some(&eski));
    }
    for i in 0..model.row_count() {
        if let Some(mut s) = model.row_data(i)
            && s.tur != 1
            && s.serit.size().width == 0
            && serit_anahtari(ui, &s, g.olcek) == anahtar
            && serit_koy(ui, &mut s, g.olcek)
        {
            model.set_row_data(i, s);
        }
    }
}

fn kapak_geldi(ui: &AppWindow, satir: usize) {
    let Some(it) = ui.global::<AppState>().get_library().row_data(satir) else {
        return;
    };
    if it.art.size().width == 0 {
        return;
    }
    let (zemin, murekkep) = sirt_rengi(renk(&it));
    let modeller = HAL.with_borrow(|h| [h.model.clone(), h.kisayol.clone()]);
    for model in modeller.into_iter().flatten() {
        for i in 0..model.row_count() {
            if let Some(mut s) = model.row_data(i)
                && s.tur != 1
                && s.index == satir as i32
                && s.zemin != rgb(zemin)
            {
                s.zemin = rgb(zemin);
                s.murekkep = rgb(murekkep);
                model.set_row_data(i, s);
            }
        }
    }
}

/// `harf`le başlayan sonraki plak (sondan başa döner); yoksa -1.
fn harf_bul(items: &ModelRc<CardItem>, harf: &str, simdi: i32) -> i32 {
    let harf = crate::pages::controller::fold(harf);
    if !harf.chars().next().is_some_and(char::is_alphanumeric) {
        return -1;
    }
    let n = items.row_count();
    let simdi = usize::try_from(simdi).unwrap_or(0);
    (1..=n)
        .map(|k| (simdi + k) % n)
        .find(|&i| {
            items
                .row_data(i)
                .is_some_and(|c| crate::pages::controller::fold(&c.title).starts_with(&harf))
        })
        .map_or(-1, |i| i as i32)
}

/// Saydam zeminde beyaz yazı: açıklık örtüye döner, yazı yukarıdan aşağı okunacak biçimde
/// saat yönünde döndürülür.
pub fn dikey(img: &image::RgbaImage) -> image::RgbaImage {
    let mut out = image::imageops::rotate90(img);
    for p in out.pixels_mut() {
        p.0 = [255, 255, 255, p.0[0]];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn satir(kind: &str, ad: &str, klasor: i32, sabit: bool) -> SidebarItem {
        SidebarItem {
            kind: kind.into(),
            id: ad.into(),
            title: ad.into(),
            pinned: sabit,
            folder: klasor,
            folder_name: if klasor > 0 { "Yolculuk" } else { "" }.into(),
            downloaded: ad == "Liman",
            ..Default::default()
        }
    }

    const G: Girdi = Girdi {
        suzgec: 0,
        sirala: 0,
        acik_klasor: 0,
        boy: 176.0,
        olcek: 1.0,
        cevrimdisi: false,
    };

    fn adlar(rows: &[SidebarItem], g: Girdi) -> Vec<String> {
        yerler(rows, &[], 2, g, &|_| true, false)
            .into_iter()
            .map(|y| match y {
                Yer::Kutu {
                    ad, icindekiler, ..
                } => format!("[{ad} {}]", icindekiler.len()),
                Yer::Plak { satir, klasorde } => {
                    format!("{}{}", if klasorde { ">" } else { "" }, rows[satir].title)
                }
            })
            .collect()
    }

    #[test]
    fn most_played_ranks_the_unpinned_rows_and_a_folder_follows_its_first_list() {
        let dinlenen = |kind: &str, ad: &str, klasor: i32, plays: i32, seen: i32| SidebarItem {
            plays,
            seen,
            recent: seen,
            ..satir(kind, ad, klasor, false)
        };
        let rows = [
            satir("liked", "Beğenilenler", 0, true),
            satir("playlist", "Sabit", 0, true),
            dinlenen("playlist", "Hiç", 0, 0, 0),
            dinlenen("playlist", "Yeni", 0, 0, 9),
            dinlenen("artist", "Duman", 0, 3, 1),
            dinlenen("playlist", "Kıyı", 7, 8, 2),
            dinlenen("album", "Işık", 0, 5, 3),
        ];
        assert_eq!(
            adlar(&rows, Girdi { sirala: 2, ..G }),
            [
                "Beğenilenler",
                "Sabit",
                "[Yolculuk 1]",
                "Işık",
                "Duman",
                "Yeni",
                "Hiç"
            ]
        );
        assert_eq!(
            adlar(&rows, G)[2..],
            ["Yeni", "Işık", "[Yolculuk 1]", "Duman", "Hiç"]
        );
        // Süzgeçte aynı kural o türün içinde işler.
        assert_eq!(
            adlar(
                &rows,
                Girdi {
                    suzgec: 2,
                    sirala: 2,
                    ..G
                }
            ),
            ["Duman"]
        );
    }

    #[test]
    fn folders_stand_at_their_first_list_and_open_to_the_right() {
        let rows = [
            satir("liked", "Beğenilenler", 0, true),
            satir("playlist", "Sabit", 7, true),
            satir("playlist", "Zeytin", 0, false),
            satir("playlist", "Kıyı", 7, false),
            satir("artist", "Duman", 0, false),
            satir("playlist", "Liman", 7, false),
            satir("album", "Işık", 0, false),
        ];
        assert_eq!(
            adlar(&rows, G),
            [
                "Beğenilenler",
                "Sabit",
                "Zeytin",
                "[Yolculuk 2]",
                "Duman",
                "Işık"
            ]
        );
        assert_eq!(
            adlar(
                &rows,
                Girdi {
                    acik_klasor: 7,
                    ..G
                }
            ),
            [
                "Beğenilenler",
                "Sabit",
                "Zeytin",
                "[Yolculuk 2]",
                ">Kıyı",
                ">Liman",
                "Duman",
                "Işık"
            ]
        );
        // Alfabetik: sabitlenenler yerinde kalır, Türkçe harfler katlanır.
        assert_eq!(
            adlar(&rows, Girdi { sirala: 1, ..G })[2..],
            ["Duman", "Işık", "[Yolculuk 2]", "Zeytin"]
        );
        assert_eq!(adlar(&rows, Girdi { suzgec: 2, ..G }), ["Duman"]);
        assert_eq!(adlar(&rows, Girdi { suzgec: 3, ..G }), ["Işık"]);
        assert_eq!(adlar(&rows, Girdi { suzgec: 4, ..G }), ["Liman"]);
        // Tür ve "indirilenler" birlikte seçilebilir.
        assert!(adlar(&rows, Girdi { suzgec: 12, ..G }).is_empty());
        assert!(
            adlar(&rows, Girdi { suzgec: 11, ..G })
                .iter()
                .all(|ad| ad == "Liman")
        );
    }

    #[test]
    fn empty_and_pinned_only_folders_keep_their_boxes() {
        let rows = [satir("playlist", "Sabit", 7, true)];
        let folders = [
            flowy_store::Folder {
                id: 7,
                name: "Yolculuk".into(),
                parent: None,
            },
            flowy_store::Folder {
                id: 8,
                name: "Boş".into(),
                parent: None,
            },
        ];
        for suzgec in [0, 1] {
            let g = Girdi { suzgec, ..G };
            let yer = yerler(&rows, &folders, 1, g, &|_| true, false);
            assert_eq!(yer.len(), 3);
            assert!(matches!(
                yer[0],
                Yer::Plak {
                    satir: 0,
                    klasorde: false
                }
            ));
            for (kutu, folder) in yer[1..].iter().zip(&folders) {
                assert!(matches!(
                    kutu,
                    Yer::Kutu { klasor, ad, icindekiler, .. }
                        if i64::from(*klasor) == folder.id
                            && ad.as_str() == folder.name.as_str()
                            && icindekiler.is_empty()
                ));
            }
            assert_eq!(yerler(&rows, &folders, 1, g, &|_| true, true).len(), 1);
        }
        let g = Girdi { suzgec: 4, ..G };
        assert!(yerler(&rows, &folders, 1, g, &|_| true, false).is_empty());
    }

    #[test]
    fn spine_text_reaches_the_contrast_limit_on_any_cover_color() {
        for r in (0..=255).step_by(17) {
            for g in (0..=255).step_by(17) {
                for b in (0..=255).step_by(17) {
                    let c = [r as u8, g as u8, b as u8];
                    let (z, y) = sirt_rengi(c);
                    assert!(oran(z, y) >= 4.5, "{c:?} → {z:?} {y:?}: {}", oran(z, y));
                    assert!(oran(karistir(z, [255; 3], 0.13), y) >= 4.5, "{c:?} ışık");
                }
            }
        }
        // Sıra değişse de kimlikten gelen renk aynıdır.
        assert_eq!(kimlik_rengi("local:4"), kimlik_rengi("local:4"));
    }

    #[test]
    fn spine_width_follows_the_song_count() {
        assert_eq!(genislik(1, 1.0), 40.0);
        assert_eq!(genislik(500, 1.0), 62.0);
        assert_eq!(genislik(100_000, 1.0), 62.0);
        assert!(genislik(12, 1.0) < genislik(120, 1.0));
        assert_eq!(genislik(500, 1.2), 74.0);
        assert_eq!(genislik(0, 1.0), 46.0);
    }

    #[test]
    fn letters_jump_to_the_next_match_and_wrap() {
        let card = |t: &str| CardItem {
            title: t.into(),
            ..Default::default()
        };
        let m = ModelRc::new(VecModel::from(vec![
            card("Şarkı"),
            card("Deniz"),
            card("şimdi"),
        ]));
        assert_eq!(harf_bul(&m, "ş", 0), 2);
        assert_eq!(harf_bul(&m, "Ş", 2), 0);
        assert_eq!(harf_bul(&m, "d", 2), 1);
        assert_eq!(harf_bul(&m, "q", 0), -1);
        assert_eq!(harf_bul(&m, "\u{f702}", 0), -1);
        assert_eq!(harf_bul(&ModelRc::default(), "a", 0), -1);
    }

    #[test]
    fn phone_shortcuts_hide_below_four_and_stop_at_eight() {
        assert_eq!([0, 3, 4, 8, 30].map(kisayollar), [0, 0, 4, 8, 8]);
    }

    #[test]
    fn vertical_mask_turns_ink_into_alpha_and_reads_downwards() {
        let mut img = image::RgbaImage::from_pixel(4, 2, image::Rgba([0, 0, 0, 255]));
        img.put_pixel(0, 0, image::Rgba([255, 255, 255, 255]));
        let v = dikey(&img);
        assert_eq!(v.dimensions(), (2, 4));
        // Yazının başı (sol üst) yukarı sağa gelir.
        assert_eq!(v.get_pixel(1, 0).0, [255, 255, 255, 255]);
        assert_eq!(v.get_pixel(0, 3).0[3], 0);
    }
}
