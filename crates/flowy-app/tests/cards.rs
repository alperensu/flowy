//! Paylaşım kartları: gerçek çizim iş parçacığında, penceresiz. `FLOWY_RENDER_DIR` verilirse
//! tasarım sahnelerinin PNG'leri oraya yazılır; `FLOWY_KAPAK_DIR` örnek kapakları ve dalgaları
//! verir (yoksa burada üretilir).

use std::sync::Arc;
use std::sync::mpsc::channel;

use flowy_app::cards::color;
use flowy_app::cards::draw::{Card, Cover, EXPORT_SCALE, Format, Item};
use flowy_app::cards::fit::Measure;
use flowy_app::cards::lyrics::{Look, Lyrics, card};
use flowy_app::cards::paint;

fn on_painter<T: Send + 'static>(f: impl FnOnce(&paint::Painter) -> T + Send + 'static) -> T {
    let (tx, rx) = channel();
    assert!(paint::submit(move |p| {
        let _ = tx.send(f(p.expect("çizim yüzeyi")));
    }));
    rx.recv().expect("çizim iş parçacığı düştü")
}

fn dir(name: &str) -> Option<std::path::PathBuf> {
    std::env::var_os(name).map(Into::into)
}

fn cover(id: &str) -> Cover {
    let file = dir("FLOWY_KAPAK_DIR").and_then(|d| image::open(d.join(format!("{id}.jpg"))).ok());
    let img = file.map_or_else(
        || {
            let hue = id.bytes().map(u32::from).sum::<u32>();
            image::RgbaImage::from_fn(200, 200, |x, y| {
                if (x as i32 - 130).pow(2) + (y as i32 - 70).pow(2) < 1800 {
                    image::Rgba([240, 200, (hue % 160) as u8, 255])
                } else {
                    image::Rgba([(hue * 7 % 200) as u8, (y / 2) as u8, 90, 255])
                }
            })
        },
        |i| i.to_rgba8(),
    );
    Cover {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    }
}

fn peaks(id: &str) -> Vec<u8> {
    dir("FLOWY_KAPAK_DIR")
        .and_then(|d| std::fs::read_to_string(d.join("dalga.txt")).ok())
        .and_then(|s| {
            let line = s.lines().find_map(|l| l.strip_prefix(&format!("{id} ")))?;
            Some(line.split(',').filter_map(|v| v.parse().ok()).collect())
        })
        .unwrap_or_else(|| {
            (0..400)
                .map(|i| (60.0 + 190.0 * (i as f32 * 0.21).sin().abs()) as u8)
                .collect()
        })
}

const SONGS: &[(&str, &str, &str)] = &[
    ("cam", "Cam Kenarı", "Mor Liman"),
    ("vapur", "Son Vapur", "Kıyı Notaları"),
    ("gol", "İki Balık", "Göl Saati"),
    ("limon", "Limon Ağacı", "Aşure Kuşları"),
    ("kagit", "Beyaz Sayfa", "Kâğıt Evler"),
    ("kuyu", "Dipte Işık", "Sarnıç"),
    ("beton", "Boş Kat", "Dördüncü Blok"),
    ("karpuz", "Ağustos", "Çekirdek Çetesi"),
    ("tarla", "Uzak Tarla", "Yarım Ay Kulübü"),
    ("merdiven", "Yedi Basamak", "Bulut Atölyesi"),
    ("orman", "Ağaçların Arkası", "Telgraf Hattı"),
    ("semsiye", "Gölgede Yer Var", "Pazar Takımı"),
    ("yok", "Adsız Kayıt", "Bilinmeyen sanatçı"),
];

fn song(id: &str, lines: &[&str], moment: bool) -> Lyrics {
    let (_, title, artist) = *SONGS.iter().find(|s| s.0 == id).unwrap();
    let cover = (id != "yok").then(|| cover(id));
    Lyrics {
        lines: lines.iter().map(|l| l.to_string()).collect(),
        title: title.into(),
        artist: artist.into(),
        seed: cover
            .as_ref()
            .and_then(|c| color::seed(&c.rgba, c.width as usize, c.height as usize)),
        cover: cover.map(Arc::new),
        peaks: peaks(id),
        moment: moment.then_some((0.27, 0.35)),
    }
}

const ONE: &[&str] = &["Işığı açık bırak"];
const THREE: &[&str] = &[
    "Işığı açık bırak",
    "Belki bu gece dönerim",
    "Belki yol uzar, sen uyursun",
];
const FIVE: &[&str] = &[
    "Işığı açık bırak",
    "Belki bu gece dönerim",
    "Belki yol uzar, sen uyursun",
    "Şehir ağır ağır susarken",
    "Adını bir tek rüzgâr bilir",
];
const LONG_ONE: &[&str] = &[
    "Bir otobüs camına yaslanıp bütün şehri ezberledim, sonra indiğim durakta adını bile soramadan unuttum",
];
const LONG_FIVE: &[&str] = &[
    "Sokak lambaları tek tek sönerken senin mahallenden geçtim yine",
    "Hiçbir pencerede ışık yoktu, hiçbir kapı aralık değildi",
    "Ben de cebimdeki anahtarı denize attım, eve yürüyerek döndüm",
    "Yağmur başladığında köprünün tam ortasındaydım, şemsiyem yoktu",
    "Karşı kıyıda bir radyo açıktı, bizim şarkıyı çalıyordu durmadan",
];

/// Metin kutularının sağına taşan mürekkep var mı: sağ kenar boşluğunda metin rengi aranır.
fn ink_in_margin(img: &image::RgbaImage, c: &Card) -> bool {
    let scale = img.width() as f32 / 360.0;
    c.items.iter().any(|i| {
        let Item::Text { y, h, color, .. } = i else {
            return false;
        };
        let rows = (y * scale) as u32..(((y + h) * scale) as u32).min(img.height());
        let from = ((360.0 - 20.0) * scale) as u32;
        rows.into_iter().any(|y| {
            (from..img.width()).any(|x| {
                let p = img.get_pixel(x, y).0;
                (0..3).all(|k| p[k].abs_diff(color[k]) < 12)
            })
        })
    })
}

#[test]
fn design_scenes_are_drawn_at_full_export_size() {
    let mut scenes: Vec<(String, Lyrics, Look, Format)> = Vec::new();
    for (look, l) in [
        (Look::Cover, "kapak"),
        (Look::Words, "soz"),
        (Look::Night, "gece"),
    ] {
        for (format, f) in [(Format::Post, "4x5"), (Format::Story, "9x16")] {
            let mut add = |name: &str, d: Lyrics| {
                scenes.push((format!("{l}-{f}-{name}"), d, look, format));
            };
            add("1satir", song("cam", ONE, true));
            add("3satir", song("cam", THREE, true));
            add("5satir", song("cam", FIVE, true));
            add("1uzun", song("vapur", LONG_ONE, true));
            add("5uzun", song("vapur", LONG_FIVE, true));
            add("kapaksiz", song("yok", THREE, true));
        }
        let post = |name: &str, d: Lyrics| (format!("{l}-4x5-{name}"), d, look, Format::Post);
        scenes.push(post(
            "dalgasiz",
            Lyrics {
                peaks: Vec::new(),
                moment: None,
                ..song("gol", THREE, false)
            },
        ));
        scenes.push(post(
            "kapaksiz-dalgasiz",
            Lyrics {
                peaks: Vec::new(),
                ..song("yok", THREE, false)
            },
        ));
        for id in [
            "kagit", "kuyu", "beton", "karpuz", "limon", "tarla", "merdiven", "orman",
        ] {
            let lines = if look == Look::Cover { ONE } else { THREE };
            scenes.push(post(&format!("renk-{id}"), song(id, lines, false)));
        }
    }
    for (name, id, look, lines) in [
        (
            "dil-de",
            "semsiye",
            Look::Cover,
            [
                "Straßenbahnlichter ziehen langsam vorbei",
                "Donnerstagnachmittagsregen auf dem Fensterbrett",
                "Und niemand fragt, wohin",
            ],
        ),
        (
            "dil-ru",
            "orman",
            Look::Cover,
            [
                "Фонари погасли над пустым причалом",
                "Я запомнил каждое окно",
                "Возвращайся, когда утихнет ветер",
            ],
        ),
        (
            "dil-ja",
            "gol",
            Look::Words,
            [
                "窓の灯りをつけたままで",
                "遠い港の風を待っている",
                "朝になれば、きみの声がする",
            ],
        ),
    ] {
        scenes.push((
            format!("{name}-4x5"),
            song(id, &lines, false),
            look,
            Format::Post,
        ));
    }

    let out = dir("FLOWY_RENDER_DIR");
    for (name, data, look, format) in scenes {
        let (img, c) = on_painter(move |p| {
            let c = card(&data, look, format, p);
            (p.paint(&c, EXPORT_SCALE).expect("çizilemedi"), c)
        });
        assert_eq!(
            img.dimensions(),
            (1080, (format.height() * 3.0) as u32),
            "{name}"
        );
        assert!(img.pixels().all(|p| p[3] == 255), "{name}: saydam piksel");
        assert!(
            !ink_in_margin(&img, &c),
            "{name}: metin sağ kenar boşluğuna taştı"
        );
        if let Some(out) = &out {
            let dir = out.join("kart");
            std::fs::create_dir_all(&dir).unwrap();
            img.save(dir.join(format!("{name}.png"))).unwrap();
        }
    }
}

/// Ekrandaki kart dışa aktarılanla aynı yerleşimdir: küçültülmüş dışa aktarma önizlemeye benzer.
#[test]
fn the_preview_is_the_exported_card() {
    let (small, big) = on_painter(|p| {
        let c = card(&song("cam", THREE, true), Look::Cover, Format::Post, p);
        (p.paint(&c, 1.0).unwrap(), p.paint(&c, 3.0).unwrap())
    });
    assert_eq!(small.dimensions(), (360, 450));
    let shrunk = image::imageops::resize(&big, 360, 450, image::imageops::FilterType::Triangle);
    let far = small
        .pixels()
        .zip(shrunk.pixels())
        .filter(|(a, b)| (0..3).any(|k| a[k].abs_diff(b[k]) > 90))
        .count();
    assert!(far < 360 * 450 / 50, "{far} piksel farklı");
}

/// Ölçüm gerçek yazı tipindendir ve boyla orantılıdır.
#[test]
fn widths_come_from_the_real_font() {
    let (short, long, twice, bold, empty) = on_painter(|p| {
        (
            p.width("Gel", 20.0, 650),
            p.width("Gelirim belki", 20.0, 650),
            p.width("Gel", 40.0, 650),
            p.width("mmmm", 20.0, 700),
            p.width("", 20.0, 650),
        )
    });
    assert!(short > 5.0 && long > short * 2.0);
    assert!((twice - short * 2.0).abs() < 0.01);
    assert!(bold > 40.0);
    assert_eq!(empty, 0.0);
}

/// Bozuk istekler çökertmez; iş parçacığı çalışmaya devam eder.
#[test]
fn odd_scales_are_bounded() {
    let sizes = on_painter(|p| {
        let c = card(&song("cam", ONE, false), Look::Night, Format::Story, p);
        [0.0, -3.0, 0.1562, 50.0].map(|s| p.paint(&c, s).map(|i| i.dimensions()))
    });
    assert!(
        sizes
            .iter()
            .flatten()
            .all(|(w, h)| *w >= 1 && *h <= 4096 && w <= h)
    );
    assert_eq!(sizes.iter().flatten().count(), 4);
    assert!(on_painter(|p| {
        let c = card(&song("cam", ONE, false), Look::Cover, Format::Post, p);
        p.paint(&c, f32::NAN).is_none()
    }));
}

/// "ğ", "ş", "ç" ve "g" satır kutusunun altında kesilmez; çizgiler kartın kenarına değer.
#[test]
fn descenders_and_edges_are_not_cut() {
    let (words, bars) = on_painter(|p| {
        let c = card(&song("yok", &["ğğğ"], false), Look::Words, Format::Post, p);
        let bars = card(&song("yok", ONE, false), Look::Cover, Format::Post, p);
        let Some((y, h, color)) = c.items.iter().find_map(|i| match i {
            Item::Text {
                text, y, h, color, ..
            } if text == "ğğğ" => Some((*y, *h, *color)),
            _ => None,
        }) else {
            panic!("söz satırı yok");
        };
        (
            (p.paint(&c, 3.0).unwrap(), y, h, color),
            (p.paint(&bars, 3.0).unwrap(), bars.ground),
        )
    });
    let (img, y, h, color) = words;
    // Kuyruğun altı yuvarlaktır: kesilseydi son dolu satır geniş ve dümdüz biterdi.
    let ink = |row: u32| {
        (84..600u32)
            .filter(|x| (0..3).all(|k| img.get_pixel(*x, row).0[k].abs_diff(color[k]) < 40))
            .count()
    };
    let last = (0..((y + h + 20.0) * 3.0) as u32)
        .rev()
        .find(|r| ink(*r) > 0)
        .unwrap();
    let widest = (last - 20..=last).map(ink).max().unwrap();
    assert!(
        ink(last) * 3 < widest * 2,
        "kuyruk kesildi: {} / {widest}",
        ink(last)
    );
    let (img, ground) = bars;
    assert!(
        (0..img.width()).any(|x| img.get_pixel(x, 0).0[..3] != ground),
        "sarkan çubuklar üst kenara değmiyor"
    );
}
