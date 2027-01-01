//! README ekran görüntüleri: başsız (yazılım çizicili) Slint testi, pencere açılmaz, gerçek kullanıcı
//! verisi okunmaz, ağ kullanılmaz. Bütün veri uydurmadır: sanatçı, albüm, şarkı ve söz adları
//! gerçek kişi ya da eserlerle ilgisizdir; kapaklar kodla üretilen soyut desenlerdir.
//! `FLOWY_README_DIR` verilmezse test hiçbir şey yapmadan geçer. Verilirse her ekranın
//! 1440x900 PNG'si oraya yazılır (`assets/readme/` için `scripts/readme-shots.py` WebP'ye çevirir).
//! Mica/Acrylic işletim sistemi katmanıdır, yazılım çizicide yoktur; kapaktan türeyen zemin çizilir.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use flowy_app::audio_ui::{band_label, curve_path, format_db, preset_names};
use flowy_app::i18n;
use flowy_app::pages::detail::audience_text;
use flowy_app::{
    AppState, AppWindow, ArtistLink, AudioState, CardItem, DetailState, HomeState, LibraryState,
    NowPlayingView, NowState, Page, Pages, PaletteItem, PaletteState, Phone, QueueItem,
    SearchState, SeedChip, Settings, SettingsState, Shelf, SidebarItem, StatChip, Theme, TrackRow,
    UpdateState,
};
use flowy_audio::{EQ_BANDS, EQ_PRESETS};
use i_slint_backend_testing::ElementQuery;
use image::RgbaImage;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, update_timers_and_animations};
use slint::{
    Color, ComponentHandle, Image, ModelRc, PhysicalSize, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer,
    VecModel,
};

const W: u32 = 1440;
const H: u32 = 900;

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

// --- Kod ile üretilen soyut kapaklar -------------------------------------------------------

type Rgb = [f32; 3];

fn hex(h: u32) -> Rgb {
    [
        ((h >> 16) & 255) as f32,
        ((h >> 8) & 255) as f32,
        (h & 255) as f32,
    ]
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// Kenar yumuşatma: `d` işaretli uzaklık (piksel, içeride eksi) için örtü oranı.
fn cov(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

fn put(dst: &mut Rgb, src: Rgb, a: f32) {
    *dst = mix(*dst, src, a);
}

/// Seçilen palet ve desenle `px` kenarlı kare kapak. `style` 0..12.
fn cover_rgba(style: u32, px: u32) -> RgbaImage {
    // (üst, alt, vurgu) renk üçlüleri.
    const PALS: [(u32, u32, u32); 12] = [
        (0x2b1a4a, 0xe8695a, 0xffd18a),
        (0x0b2545, 0x1c6e8c, 0xf4ecd8),
        (0xf2e3c6, 0xd9774a, 0x2c3e50),
        (0x14213d, 0x3a506b, 0xf6b756),
        (0xe9d6ec, 0x7b5ea7, 0xfff4e0),
        (0x1b4332, 0x74c69d, 0xf8e9c8),
        (0x3d0c11, 0xc8553d, 0xf2d0a4),
        (0x222831, 0x00adb5, 0xeeeeee),
        (0xfde2e4, 0xe56b6f, 0x355070),
        (0x0f0e17, 0x5a189a, 0xff9e00),
        (0x1a1a1a, 0x8d99ae, 0xef233c),
        (0xf4f1de, 0x81b29a, 0xe07a5f),
    ];
    let (top, bot, acc) = PALS[style as usize % PALS.len()];
    let (top, bot, acc) = (hex(top), hex(bot), hex(acc));
    let dark = mix(top, [0.0; 3], 0.45);
    let s = px as f32;
    RgbaImage::from_fn(px, px, |xi, yi| {
        let (x, y) = (xi as f32 + 0.5, yi as f32 + 0.5);
        let (u, v) = (x / s, y / s);
        let mut c = mix(top, bot, v * 0.9 + u * 0.1);
        match style % 12 {
            // Güneş ve yatay şeritler.
            0 => {
                let d = ((x - 0.5 * s).powi(2) + (y - 0.44 * s).powi(2)).sqrt() - 0.25 * s;
                let band = (v * 22.0).fract() < 0.28 && v > 0.46;
                put(&mut c, acc, cov(d) * if band { 0.0 } else { 1.0 });
            }
            // Ay ve dalgalar.
            1 => {
                let d = ((x - 0.7 * s).powi(2) + (y - 0.25 * s).powi(2)).sqrt() - 0.11 * s;
                put(&mut c, acc, cov(d));
                for k in 0..4 {
                    let base = 0.58 + k as f32 * 0.1;
                    let wy = base + 0.025 * (u * 18.0 + k as f32 * 1.7).sin();
                    if v > wy {
                        put(&mut c, mix(bot, dark, 0.25 + k as f32 * 0.2), 0.9);
                    }
                }
            }
            // Kemerler.
            2 => {
                for (i, w) in [0.74f32, 0.54, 0.34, 0.16].iter().enumerate() {
                    let half = w / 2.0 * s;
                    let cx = 0.5 * s;
                    let top_y = 0.9 * s - (0.5 + w) * 0.55 * s - 0.1 * s;
                    let r = half;
                    let inside = if y < top_y + r {
                        ((x - cx).powi(2) + (y - (top_y + r)).powi(2)).sqrt() - r
                    } else {
                        (x - cx).abs() - half
                    }
                    .max(y - 0.9 * s);
                    let col = if i % 2 == 0 { bot } else { acc };
                    put(&mut c, col, cov(inside));
                }
            }
            // Nokta ızgarası.
            3 => {
                let n = 7.0;
                let (gx, gy) = (u * n, v * n);
                let (fx, fy) = (gx.fract() - 0.5, gy.fract() - 0.5);
                let dist = ((gx.floor() + 0.5 - n / 2.0).powi(2)
                    + (gy.floor() + 0.5 - n / 2.0).powi(2))
                .sqrt();
                let r = (0.42 - dist * 0.07).max(0.06);
                let d = ((fx * fx + fy * fy).sqrt() - r) * s / n;
                put(&mut c, acc, cov(d));
            }
            // Köşegen bölme ve daire.
            4 => {
                if u + v < 1.05 {
                    c = mix(c, acc, 0.35);
                }
                let d = ((x - 0.5 * s).powi(2) + (y - 0.52 * s).powi(2)).sqrt() - 0.2 * s;
                put(&mut c, top.map(|t| t * 0.55), cov(d));
                let d2 = ((x - 0.5 * s).powi(2) + (y - 0.52 * s).powi(2)).sqrt() - 0.13 * s;
                put(&mut c, acc, cov(d2));
            }
            // Eş merkezli halkalar.
            5 => {
                let dd = ((x - 0.3 * s).powi(2) + (y - 0.7 * s).powi(2)).sqrt();
                let k = (dd / (0.09 * s)).floor() as i32;
                let edge = (dd - (k as f32 + 1.0) * 0.09 * s).abs();
                let col = if k % 2 == 0 { acc } else { dark };
                put(
                    &mut c,
                    col,
                    0.85 * cov(edge - 0.0).max(if k < 7 { 0.85 } else { 0.0 }),
                );
            }
            // Dağlar.
            6 => {
                let d = ((x - 0.72 * s).powi(2) + (y - 0.3 * s).powi(2)).sqrt() - 0.09 * s;
                put(&mut c, acc, cov(d));
                let m1 = 0.62 - (u - 0.3).abs() * 0.9;
                let m2 = 0.5 - (u - 0.74).abs() * 0.8;
                if v > 1.0 - m1 {
                    put(&mut c, dark, 0.95);
                }
                if v > 1.0 - m2 {
                    put(&mut c, mix(bot, dark, 0.6), 0.95);
                }
            }
            // Köşegen bantlar.
            7 => {
                let t = ((u + v) * 5.0).fract();
                if t < 0.33 {
                    put(&mut c, acc, 0.9);
                } else if t < 0.66 {
                    put(&mut c, dark, 0.8);
                }
                let d = ((x - 0.5 * s).powi(2) + (y - 0.5 * s).powi(2)).sqrt() - 0.2 * s;
                put(&mut c, mix(top, [10.0; 3], 0.3), cov(d));
            }
            // Üst üste yarım daireler.
            8 => {
                for k in 0..4 {
                    let cy = 0.95 - k as f32 * 0.18;
                    let r = 0.36 - k as f32 * 0.07;
                    let d = ((x - 0.5 * s).powi(2) + (y - cy * s).powi(2)).sqrt() - r * s;
                    let d = d.max(y - cy * s);
                    put(&mut c, if k % 2 == 0 { acc } else { dark }, cov(d));
                }
            }
            // Bulanık lekeler.
            9 => {
                for (cx, cy, r, col) in [
                    (0.3, 0.35, 0.45, bot),
                    (0.72, 0.6, 0.4, acc),
                    (0.4, 0.85, 0.3, mix(bot, acc, 0.5)),
                ] {
                    let d = ((u - cx).powi(2) + (v - cy).powi(2)).sqrt() / r;
                    put(&mut c, col, (1.0 - d).clamp(0.0, 1.0).powi(2) * 0.9);
                }
            }
            // Plak.
            10 => {
                let dd = ((x - 0.5 * s).powi(2) + (y - 0.5 * s).powi(2)).sqrt();
                put(&mut c, [14.0; 3], cov(dd - 0.42 * s));
                let groove = ((dd / s * 140.0).fract() - 0.5).abs() < 0.12;
                if dd < 0.4 * s && dd > 0.17 * s && groove {
                    put(&mut c, [48.0; 3], 0.9);
                }
                put(&mut c, acc, cov(dd - 0.13 * s));
                put(&mut c, [14.0; 3], cov(dd - 0.02 * s));
            }
            // Yuvarlatılmış kareler.
            _ => {
                let n = 4.0;
                let (gx, gy) = (u * n, v * n);
                let (fx, fy) = ((gx.fract() - 0.5).abs(), (gy.fract() - 0.5).abs());
                let on = (gx.floor() + gy.floor()) as i32 % 2 == 0;
                let half = 0.36;
                let rr = 0.14;
                let (qx, qy) = ((fx - (half - rr)).max(0.0), (fy - (half - rr)).max(0.0));
                let d = ((qx * qx + qy * qy).sqrt() - rr) * s / n;
                put(&mut c, if on { acc } else { dark }, cov(d));
            }
        }
        // Hafif tane (düz alanlarda bantlanmayı önler).
        let g = (((xi * 73 + yi * 151) % 7) as f32 - 3.0) * 0.4;
        image::Rgba([
            (c[0] + g).clamp(0.0, 255.0) as u8,
            (c[1] + g).clamp(0.0, 255.0) as u8,
            (c[2] + g).clamp(0.0, 255.0) as u8,
            255,
        ])
    })
}

fn to_image(img: &RgbaImage) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        img.as_raw(),
        img.width(),
        img.height(),
    ))
}

fn cover(style: u32, px: u32) -> Image {
    to_image(&cover_rgba(style, px))
}

fn mosaic(styles: [u32; 4], side: u32) -> Image {
    let tiles: Vec<RgbaImage> = styles.iter().map(|s| cover_rgba(*s, 160)).collect();
    let refs: Vec<&RgbaImage> = tiles.iter().collect();
    to_image(&flowy_app::images::compose_mosaic(&refs, side))
}

/// Uygulamanın zemin hattının benzeri: küçült, bulanıklaştır, normalize et, büyüt.
fn backdrop(style: u32) -> Image {
    let small = image::imageops::resize(
        &cover_rgba(style, 256),
        48,
        30,
        image::imageops::FilterType::Triangle,
    );
    let mut small = image::imageops::blur(&small, 3.0);
    flowy_app::images::normalize_background(&mut small);
    let big = image::imageops::resize(&small, 720, 450, image::imageops::FilterType::CatmullRom);
    to_image(&big)
}

fn accent_of(style: u32) -> Color {
    let img = cover_rgba(style, 64);
    let (r, g, b) = flowy_app::images::accent_from_rgba(img.as_raw());
    Color::from_rgb_u8(r, g, b)
}

// --- Uydurma veri ---------------------------------------------------------------------------

struct Song {
    title: &'static str,
    artist: &'static str,
    album: &'static str,
    dur: &'static str,
    style: u32,
}

const SONGS: [Song; 12] = [
    Song {
        title: "Cam Kenarı",
        artist: "Mor Liman",
        album: "Sessiz Saatler",
        dur: "3:42",
        style: 0,
    },
    Song {
        title: "Üçüncü Peron",
        artist: "Telgraf Hattı",
        album: "Son Vagon",
        dur: "4:05",
        style: 3,
    },
    Song {
        title: "Mavi Saat",
        artist: "Kıyı Notaları",
        album: "Mavi Saat",
        dur: "3:18",
        style: 1,
    },
    Song {
        title: "Pencere Işığı",
        artist: "Bulut Atölyesi",
        album: "Yarım Kalan Mektup",
        dur: "2:57",
        style: 4,
    },
    Song {
        title: "Yağmur Sonrası",
        artist: "Mor Liman",
        album: "Sessiz Saatler",
        dur: "3:31",
        style: 0,
    },
    Song {
        title: "Kırık Pusula",
        artist: "Yarım Ay Kulübü",
        album: "Kuzeye Doğru",
        dur: "4:22",
        style: 6,
    },
    Song {
        title: "Limon Ağacı",
        artist: "Aşure Kuşları",
        album: "Bahçe Kapısı",
        dur: "3:09",
        style: 11,
    },
    Song {
        title: "Gece Feribotu",
        artist: "Kıyı Notaları",
        album: "Mavi Saat",
        dur: "5:01",
        style: 1,
    },
    Song {
        title: "Sönmüş Fener",
        artist: "Telgraf Hattı",
        album: "Son Vagon",
        dur: "3:47",
        style: 3,
    },
    Song {
        title: "Yarın Erken",
        artist: "Yarım Ay Kulübü",
        album: "Kuzeye Doğru",
        dur: "3:26",
        style: 6,
    },
    Song {
        title: "Kâğıt Gemi",
        artist: "Bulut Atölyesi",
        album: "Yarım Kalan Mektup",
        dur: "2:49",
        style: 4,
    },
    Song {
        title: "Son Tramvay",
        artist: "Aşure Kuşları",
        album: "Bahçe Kapısı",
        dur: "3:55",
        style: 11,
    },
];

const LYRICS: [&str; 12] = [
    "Cam kenarında çay soğurken",
    "Şehir yavaşça uykuya yatıyor",
    "Bir tramvay geçiyor sokağın ucundan",
    "Işıkları ağır ağır sönüyor",
    "Bu gece kimseyi aramak istemiyorum",
    "Sadece pencere, sadece yağmur",
    "Birazdan bulutlar dağılır belki",
    "Birazdan sabah kapıyı çalar",
    "Cam kenarında çay soğurken",
    "Ben hâlâ buradayım, hâlâ buradayım",
    "Gece vardiyası bitene kadar",
    "Müzik açık, dünya uzakta",
];

fn track_row(i: usize, s: &Song) -> TrackRow {
    TrackRow {
        key: format!("k{i}").into(),
        number: (i + 1).to_string().into(),
        title: s.title.into(),
        artist: s.artist.into(),
        album: s.album.into(),
        duration: s.dur.into(),
        liked: matches!(i, 0 | 2 | 5 | 8),
        art: cover(s.style, 36),
        dl: if matches!(i, 0 | 1 | 4) { 2 } else { 0 },
        ..Default::default()
    }
}

fn card(kind: &str, id: usize, title: &str, sub: &str, art: Image, round: bool) -> CardItem {
    CardItem {
        kind: kind.into(),
        id: format!("{kind}{id}").into(),
        title: title.into(),
        subtitle: sub.into(),
        round,
        art,
        ..Default::default()
    }
}

fn shelves() -> Vec<Shelf> {
    let albums = [
        ("Sessiz Saatler", "Mor Liman", 0),
        ("Son Vagon", "Telgraf Hattı", 3),
        ("Mavi Saat", "Kıyı Notaları", 1),
        ("Yarım Kalan Mektup", "Bulut Atölyesi", 4),
        ("Kuzeye Doğru", "Yarım Ay Kulübü", 6),
        ("Bahçe Kapısı", "Aşure Kuşları", 11),
        ("Kâğıt Kuleler", "Mor Liman", 9),
        ("Gri Pazar", "Telgraf Hattı", 10),
        ("Tuz ve Işık", "Kıyı Notaları", 5),
    ];
    let mixes = [
        ("Gece Vardiyası", "Çalma listesi", [0, 3, 1, 4]),
        ("Yağmurlu Pazar", "Çalma listesi", [1, 4, 5, 9]),
        ("Odak", "Çalma listesi", [7, 10, 3, 2]),
        ("Yol Şarkıları", "Çalma listesi", [6, 11, 0, 8]),
        ("Sabah Kahvesi", "Çalma listesi", [8, 11, 2, 5]),
        ("Eski Plaklar", "Çalma listesi", [10, 6, 9, 7]),
        ("Pencere Kenarı", "Çalma listesi", [4, 1, 0, 9]),
        ("Uykudan Önce", "Çalma listesi", [9, 5, 1, 3]),
    ];
    let artists = [
        ("Mor Liman", 0),
        ("Telgraf Hattı", 3),
        ("Kıyı Notaları", 1),
        ("Bulut Atölyesi", 4),
        ("Yarım Ay Kulübü", 6),
        ("Aşure Kuşları", 11),
        ("Gri Pazar", 10),
        ("Tuz Kervanı", 5),
    ];
    vec![
        Shelf {
            title: "Yeniden dinle".into(),
            items: model(
                albums
                    .iter()
                    .enumerate()
                    .map(|(i, (t, a, s))| card("album", i, t, a, cover(*s, 152), false))
                    .collect(),
            ),
        },
        Shelf {
            title: "Sana özel karışımlar".into(),
            items: model(
                mixes
                    .iter()
                    .enumerate()
                    .map(|(i, (t, a, m))| {
                        card("playlist", i, t, i18n::t(a), mosaic(*m, 152), false)
                    })
                    .collect(),
            ),
        },
        Shelf {
            title: "Sevdiğin sanatçılar".into(),
            items: model(
                artists
                    .iter()
                    .enumerate()
                    .map(|(i, (t, s))| {
                        card("artist", i, t, i18n::t("Sanatçı"), cover(*s, 152), true)
                    })
                    .collect(),
            ),
        },
    ]
}

fn sidebar_items() -> Vec<SidebarItem> {
    let mk = |kind: &str, id: &str, title: &str, sub: &str, art: Option<Image>, pinned: bool| {
        SidebarItem {
            kind: kind.into(),
            id: id.into(),
            title: title.into(),
            subtitle: sub.into(),
            art: art.unwrap_or_default(),
            pinned,
            menu_id: id.into(),
            ..Default::default()
        }
    };
    vec![
        mk("liked", "liked", "Beğenilen şarkılar", "", None, true),
        mk(
            "playlist",
            "local:1",
            "Gece Vardiyası",
            "Çalma listesi • 12 şarkı",
            Some(mosaic([0, 3, 1, 4], 48)),
            true,
        ),
        mk(
            "playlist",
            "local:2",
            "Yağmurlu Pazar",
            "Çalma listesi • 28 şarkı",
            Some(mosaic([1, 4, 5, 9], 48)),
            false,
        ),
        mk(
            "playlist",
            "local:3",
            "Odak",
            "Çalma listesi • 41 şarkı",
            Some(mosaic([7, 10, 3, 2], 48)),
            false,
        ),
        mk(
            "playlist",
            "local:4",
            "Yol Şarkıları",
            "Çalma listesi • 19 şarkı",
            Some(mosaic([6, 11, 0, 8], 48)),
            false,
        ),
        mk(
            "album",
            "alb1",
            "Sessiz Saatler",
            "Albüm • Mor Liman",
            Some(cover(0, 48)),
            false,
        ),
        mk(
            "album",
            "alb2",
            "Mavi Saat",
            "Albüm • Kıyı Notaları",
            Some(cover(1, 48)),
            false,
        ),
        mk(
            "artist",
            "art1",
            "Telgraf Hattı",
            "Sanatçı",
            Some(cover(3, 48)),
            false,
        ),
    ]
}

fn queue_items() -> Vec<QueueItem> {
    [1usize, 2, 3, 5, 6, 7, 9, 10]
        .iter()
        .enumerate()
        .map(|(n, i)| QueueItem {
            title: SONGS[*i].title.into(),
            artist: SONGS[*i].artist.into(),
            art: cover(SONGS[*i].style, 48),
            recommended: n == 3,
            ..Default::default()
        })
        .collect()
}

// --- Çizim ------------------------------------------------------------------------------------

fn settle(window: &MinimalSoftwareWindow) {
    for _ in 0..5 {
        update_timers_and_animations();
        draw(window);
    }
}

fn draw(window: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    draw_sized(window, W, H)
}

fn draw_sized(window: &MinimalSoftwareWindow, w: u32, h: u32) -> Vec<Rgb8Pixel> {
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    buf
}

fn save(buf: &[Rgb8Pixel], w: u32, h: u32, dir: &Path, name: &str) {
    let mut raw = Vec::with_capacity(buf.len() * 3);
    for p in buf {
        raw.extend_from_slice(&[p.r, p.g, p.b]);
    }
    image::RgbImage::from_raw(w, h, raw)
        .expect("görüntü")
        .save(dir.join(format!("{name}.png")))
        .expect("png yazılamadı");
}

fn shoot(window: &MinimalSoftwareWindow, dir: &Path, name: &str) {
    settle(window);
    let buf = draw(window);
    save(&buf, W, H, dir, name);
}

/// Ayarlar sayfası tek kaydırmalı: pencere uzatılır, çizim `settings-*-tall` olarak yazılır
/// (kırpma `scripts/readme-shots.py`'de).
fn shoot_tall(window: &MinimalSoftwareWindow, dir: &Path, name: &str) {
    let th = 1900;
    window.set_size(PhysicalSize::new(W, th));
    for _ in 0..5 {
        update_timers_and_animations();
        draw_sized(window, W, th);
    }
    let buf = draw_sized(window, W, th);
    save(&buf, W, th, dir, &format!("{name}-tall"));
    window.set_size(PhysicalSize::new(W, H));
}

fn set_now(ui: &AppWindow, style: u32, song: usize, playing: bool) {
    let app = ui.global::<AppState>();
    let s = &SONGS[song];
    app.set_now(NowPlayingView {
        has_track: true,
        track_key: format!("k{song}").into(),
        title: s.title.into(),
        artist: s.artist.into(),
        artists: model(vec![ArtistLink {
            name: s.artist.into(),
            id: "".into(),
        }]),
        liked: true,
        playing,
        shuffle: true,
        shuffle_mode: 2,
        repeat: 0,
        volume: 0.6,
        duration_ms: 222_000,
        duration_text: s.dur.into(),
        ..Default::default()
    });
    app.set_position_ms(62_000);
    app.set_position_text("1:02".into());
    app.set_cover(cover(s.style, 56));
    app.set_has_cover(true);
    app.set_bg_a(backdrop(style));
    app.set_bg_b(backdrop(style));
    app.set_has_bg(true);
    ui.global::<Theme>().set_source_accent(accent_of(style));
    ui.global::<Pages>()
        .set_playing_key(format!("k{song}").into());
}

fn page(ui: &AppWindow, p: Page, route: &str) {
    let app = ui.global::<AppState>();
    app.set_route_id(route.into());
    app.set_page(p);
}

// Slint'in seçili dili süreç genelinde ortaktır.
static DIL_KILIDI: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn coklu_dil_bas_siz() {
    let _dil = DIL_KILIDI.lock().unwrap();
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    window.set_size(PhysicalSize::new(W, H));
    let ui = AppWindow::new().expect("pencere");
    flowy_app::plakci::wire(&ui);
    let settings = ui.global::<Settings>();
    settings.set_motion_level(0);
    settings.set_titlebar(true);
    ui.show().expect("göster");
    let app = ui.global::<AppState>();
    app.set_core_ready(true);
    app.set_library_pinned(2);
    let home = ui.global::<HomeState>();
    home.set_status(1);
    let state = ui.global::<SettingsState>();
    state.set_version("0.2.4".into());

    let output = std::env::var("FLOWY_I18N_RENDER_DIR").ok();
    for (index, tag, label) in [
        (2, "en", "Language"),
        (8, "ja", "言語"),
        (0, "de", "Sprache"),
        (0, "ru", "Язык"),
    ] {
        i18n::select(tag).expect("paketlenen dil");
        settings.set_japanese_font(tag == "ja");
        state.set_language(index);
        let mut sidebar = sidebar_items();
        sidebar[0].title = i18n::t("Beğenilen şarkılar").into();
        for item in &mut sidebar[1..] {
            item.subtitle = i18n::t("Çalma listesi").into();
        }
        app.set_library(model(sidebar));
        let mut shelves = shelves();
        for (shelf, title) in shelves.iter_mut().zip([
            "Son çalınanlar",
            "Sana özel karışımlar",
            "Sevdiğin sanatçılar",
        ]) {
            shelf.title = i18n::t(title).into();
        }
        home.set_shelves(model(shelves));
        page(&ui, Page::Home, "");
        if let Some(dir) = &output {
            shoot(&window, std::path::Path::new(dir), &format!("{tag}-home"));
        }
        page(&ui, Page::Settings, "");
        assert!(
            ElementQuery::from_root(&ui)
                .match_descendants()
                .match_accessible_label(label)
                .find_first()
                .is_some(),
            "{tag}: {label}"
        );
        if let Some(dir) = &output {
            shoot_tall(
                &window,
                std::path::Path::new(dir),
                &format!("{tag}-settings"),
            );
        }
        if tag == "en" {
            page(&ui, Page::Statistics, "");
            if let Some(dir) = &output {
                shoot(&window, std::path::Path::new(dir), "en-statistics");
            }
        }
    }
    i18n::select("tr").expect("kaynak dili");
}

#[test]
fn readme_shots() {
    let _dil = DIL_KILIDI.lock().unwrap();
    // Boş ya da yalnız boşluktan oluşan değer de "verilmedi" sayılır: test sessizce geçer.
    let klasik = std::env::var_os("FLOWY_KLASIK_DIR").is_some_and(|d| !d.is_empty());
    let dir = match std::env::var(if klasik {
        "FLOWY_KLASIK_DIR"
    } else {
        "FLOWY_README_DIR"
    }) {
        Ok(d) if !d.trim().is_empty() => PathBuf::from(d),
        _ => return,
    };
    let reference = std::env::var_os("FLOWY_KLASIK_REF").map(PathBuf::from);
    if klasik {
        prepare_klasik_dir(&dir, reference.as_deref()).expect("Klasik çıktı dizini geçersiz");
    } else {
        std::fs::create_dir_all(&dir).expect("FLOWY_README_DIR oluşturulamadı");
    }
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    window.set_size(PhysicalSize::new(W, H));
    let ui = AppWindow::new().expect("pencere");
    flowy_app::plakci::wire(&ui);
    let st = ui.global::<Settings>();
    st.set_motion_level(0);
    st.set_titlebar(true);
    if klasik {
        slint::select_bundled_translation("tr").expect("Türkçe çeviri");
        ui.global::<flowy_app::Animations>().set_enabled(false);
    }
    // Güncelleme bildirimi ekran görüntülerine girmesin diye ilk çekimden önce kapatılır.
    ui.global::<UpdateState>().set_banner(false);
    ui.show().expect("göster");
    prepare(&ui, &window, &dir, klasik);
    if klasik {
        klasik_shots(&ui, &window, &dir, reference.as_deref());
        return;
    }
    let app = ui.global::<AppState>();
    let home = ui.global::<HomeState>();
    let det = ui.global::<DetailState>();
    let now = ui.global::<NowState>();
    // 4) Akor ve enstrüman paneli (Am üzerinde, gitar).
    now.set_chords_enabled(true);
    now.set_panel_tab(1);
    now.set_chords_state(2);
    now.set_chord_strip(model(
        ["Am", "F", "C", "G", "Am", "F", "C", "E"]
            .iter()
            .map(|c| (*c).into())
            .collect(),
    ));
    now.set_chord_index(0);
    now.set_chord_key_text("Ton: A minör".into());
    now.set_chord_name("Am".into());
    now.set_chord_instrument(0);
    now.set_chord_has_diagram(true);
    now.set_chord_frets(model(vec![-1, 0, 2, 2, 1, 0]));
    now.set_chord_base_fret(1);
    shoot(&window, &dir, "chords");
    now.set_chords_enabled(false);
    now.set_panel_tab(0);

    // 5) Kuyruk çekmecesi (öneri satırı dâhil) ana sayfanın üstünde.
    set_now(&ui, 1, 2, true);
    app.set_queue(model(queue_items()));
    app.set_queue_manual(2);
    app.set_queue_open(true);
    // Cam bulanıklığı (arka plan bulanıklaştırma) yazılım çizicide yok: katman okunur kalsın diye kapalı.
    st.set_transparency(false);
    page(&ui, Page::Playlist, "local:1");
    shoot(&window, &dir, "queue");
    app.set_queue_open(false);

    // 6) Hızlı arama paleti (Ctrl+K).
    set_now(&ui, 3, 1, true);
    let pal = ui.global::<PaletteState>();
    pal.set_text("ge".into());
    pal.set_status(2);
    pal.set_selected(0);
    pal.set_items(model(
        [0usize, 7, 4, 11]
            .iter()
            .map(|i| PaletteItem {
                kind: "Şarkı".into(),
                title: SONGS[*i].title.into(),
                subtitle: format!("{} • {}", SONGS[*i].artist, SONGS[*i].album).into(),
                art: cover(SONGS[*i].style, 36),
                ..Default::default()
            })
            .collect(),
    ));
    pal.set_open(true);
    page(&ui, Page::Playlist, "local:1");
    shoot(&window, &dir, "palette");
    pal.set_open(false);
    st.set_transparency(true);

    // 7) Ayarlar > Ses: ekolayzer.
    set_now(&ui, 5, 6, true);
    let rock = EQ_PRESETS
        .iter()
        .position(|p| p.id == "akustik")
        .expect("hazır ayar");
    let au = ui.global::<AudioState>();
    au.set_eq_enabled(true);
    au.set_presets(model(preset_names().into_iter().map(Into::into).collect()));
    au.set_preset_index(rock as i32);
    au.set_band_labels(model((0..EQ_BANDS).map(|b| band_label(b).into()).collect()));
    let gains = EQ_PRESETS[rock].gains_db;
    au.set_bands(model(gains.to_vec()));
    au.set_band_texts(model(gains.iter().map(|g| format_db(*g).into()).collect()));
    au.set_preamp(EQ_PRESETS[rock].preamp_db);
    au.set_preamp_text(format_db(EQ_PRESETS[rock].preamp_db).into());
    au.set_curve(curve_path(&gains, EQ_PRESETS[rock].preamp_db).into());
    let set = ui.global::<SettingsState>();
    set.set_category(3);
    page(&ui, Page::Settings, "");
    shoot_tall(&window, &dir, "settings-audio");

    // 8) Ayarlar > Görünüm.
    set.set_category(0);
    set.set_cache_text("182 MB".into());
    shoot_tall(&window, &dir, "settings-appearance");

    // 9) Sanatçı sayfası: herkese açık ve kişisel sayılar (uydurma).
    set_now(&ui, 0, 0, true);
    det.set_kind("artist".into());
    det.set_eyebrow("Sanatçı".into());
    det.set_title("Mor Liman".into());
    det.set_meta("".into());
    det.set_art(cover(0, 192));
    det.set_local(false);
    det.set_selectable(false);
    det.set_reorderable(false);
    det.set_dl_visible(false);
    det.set_can_pin(true);
    let chip = |label: &str, value: String| StatChip {
        label: label.into(),
        value: value.into(),
        loading: false,
    };
    det.set_audience(model(vec![
        chip("YouTube · abone", audience_text(Some(412_000))),
        chip("Spotify · aylık dinleyici", audience_text(Some(86_000))),
        chip("Flowy · bu ay (tüm dinleyiciler)", "1.300".into()),
    ]));
    det.set_personal(model(vec![chip(
        "Senin dinlemen · son 30 gün",
        "148".into(),
    )]));
    let hits = [
        ("Cam Kenarı", "Sessiz Saatler", "3:42", 0),
        ("Yağmur Sonrası", "Sessiz Saatler", "3:31", 0),
        ("Kâğıt Kuleler", "Kâğıt Kuleler", "4:10", 9),
        ("Liman Işıkları", "Kâğıt Kuleler", "3:03", 9),
        ("Tuz ve Işık", "Sessiz Saatler", "4:28", 5),
        ("Eski Fener", "Gri Pazar", "2:51", 10),
    ];
    det.set_tracks(model(
        hits.iter()
            .enumerate()
            .map(|(i, (t, al, d, st))| {
                track_row(
                    i,
                    &Song {
                        title: t,
                        artist: "Mor Liman",
                        album: al,
                        dur: d,
                        style: *st,
                    },
                )
            })
            .collect(),
    ));
    page(&ui, Page::Artist, "art1");
    shoot(&window, &dir, "artist");

    // 10) İlk açılış seçicisi (tür ve sanatçı seçimi).
    set_now(&ui, 4, 3, true);
    home.set_genre_on(model(
        (0..12)
            .map(|i| matches!(i, 1 | 5 | 8 | 9))
            .collect::<Vec<bool>>(),
    ));
    home.set_seed_picked(model(vec![
        SeedChip {
            id: "a1".into(),
            name: "Mor Liman".into(),
            ..Default::default()
        },
        SeedChip {
            id: "a2".into(),
            name: "Kıyı Notaları".into(),
            ..Default::default()
        },
    ]));
    home.set_status(4);
    page(&ui, Page::Home, "");
    shoot(&window, &dir, "onboarding");
}

fn prepare(ui: &AppWindow, window: &MinimalSoftwareWindow, dir: &Path, klasik: bool) {
    let app = ui.global::<AppState>();
    app.set_library(model(sidebar_items()));
    app.set_library_pinned(2);
    app.set_core_ready(true);
    ui.global::<SettingsState>().set_version("0.2.4".into());

    // 1) Ana sayfa.
    set_now(ui, 0, 0, true);
    let home = ui.global::<HomeState>();
    home.set_shelves(model(shelves()));
    home.set_status(1);
    if !klasik {
        page(ui, Page::Home, "");
        shoot(window, dir, "home");
    }

    // 2) Yerel çalma listesi.
    let det = ui.global::<DetailState>();
    det.set_kind("playlist".into());
    det.set_status(1);
    det.set_eyebrow("Çalma listen".into());
    det.set_title("Gece Vardiyası".into());
    det.set_meta("12 şarkı • 43 dk".into());
    det.set_art(mosaic([0, 3, 1, 4], 192));
    det.set_has_art(true);
    det.set_local(true);
    det.set_selectable(true);
    det.set_reorderable(true);
    det.set_has_album(true);
    det.set_can_radio(true);
    det.set_source_active(true);
    det.set_dl_visible(true);
    det.set_dl_state(0);
    det.set_tint(accent_of(0).with_alpha(0.0));
    det.set_tracks(model(
        SONGS
            .iter()
            .enumerate()
            .map(|(i, s)| track_row(i, s))
            .collect(),
    ));
    det.set_selected(model(vec![false; 12]));
    if !klasik {
        page(ui, Page::Playlist, "local:1");
        shoot(window, dir, "playlist");
    }

    // 3) Çalıyor + senkron sözler.
    let now = ui.global::<NowState>();
    now.set_lyrics_kind(1);
    now.set_lines(model(LYRICS.iter().map(|l| (*l).into()).collect()));
    now.set_line_times(model(vec![
        8_000, 17_000, 27_000, 36_000, 47_000, 58_000, 68_000, 78_000, 90_000, 101_000, 113_000,
        124_000,
    ]));
    now.set_current(5);
    now.set_offset_ready(true);
    now.set_art(cover(0, 400));
    now.set_has_art(true);
    now.set_album("Sessiz Saatler".into());
    now.set_stats_line("YouTube: 1,2 Mn · Flowy: 340 · Sen: 12".into());
    if !klasik {
        page(ui, Page::NowPlaying, "");
        shoot(window, dir, "now-playing");
    }
}

fn prepare_klasik_dir(dir: &Path, reference: Option<&Path>) -> std::io::Result<()> {
    let base = reference.map(Path::canonicalize).transpose()?;
    let refuse = || {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "Çıktı dizini boş ve referanstan ayrı olmalı",
        )
    };
    // Henüz olmayan bir yol, var olan en yakın üst dizinin gerçek hedefine göre denetlenir;
    // referansın içine boş klasör bile açılmaz.
    let dir = std::path::absolute(dir)?;
    let existing = dir.ancestors().find(|a| a.exists()).ok_or_else(refuse)?;
    let planned = existing
        .canonicalize()?
        .join(dir.strip_prefix(existing).map_err(|_| refuse())?);
    if base
        .as_ref()
        .is_some_and(|base| planned.starts_with(base) || base.starts_with(&planned))
    {
        return Err(refuse());
    }
    std::fs::create_dir_all(&dir)?;
    if std::fs::read_dir(&dir)?.next().is_some() {
        return Err(refuse());
    }
    Ok(())
}

#[test]
fn klasik_rejects_shared_output_before_writing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let base = root.join("ref");
    std::fs::create_dir_all(&base).unwrap();
    assert!(prepare_klasik_dir(&base, Some(&base)).is_err());
    assert!(prepare_klasik_dir(&base.join("..").join("ref"), Some(&base)).is_err());
    assert!(prepare_klasik_dir(&base.join("sub"), Some(&base)).is_err());
    assert!(prepare_klasik_dir(root, Some(&base)).is_err());
    assert!(std::fs::read_dir(&base).unwrap().next().is_none());
    let out = root.join("out");
    prepare_klasik_dir(&out, Some(&base)).unwrap();
    let png = out.join("test.png");
    std::fs::File::create_new(&png).unwrap();
    assert!(prepare_klasik_dir(&out, Some(&base)).is_err());
    #[cfg(unix)]
    {
        let link = root.join("link");
        std::os::unix::fs::symlink(&base, &link).unwrap();
        assert!(prepare_klasik_dir(&link, Some(&base)).is_err());
        assert!(prepare_klasik_dir(&link.join("sub"), Some(&base)).is_err());
    }
    #[cfg(windows)]
    {
        let link = root.join("junction");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&base)
            .output()
            .unwrap();
        assert!(made.status.success(), "bağlantı açılamadı: {made:?}");
        assert!(prepare_klasik_dir(&link, Some(&base)).is_err());
        assert!(prepare_klasik_dir(&link.join("sub"), Some(&base)).is_err());
        std::fs::remove_dir(&link).unwrap();
    }
    assert!(std::fs::read_dir(&base).unwrap().next().is_none());
}

/// FLOWY_KLASIK_DIR ile iki kabuğu ve iki renk kipini aynı örnek verilerle çizer.
/// FLOWY_KLASIK_REF verilirse her PNG'yi referansın RGB pikselleriyle karşılaştırır.
fn klasik_shots(
    ui: &AppWindow,
    window: &MinimalSoftwareWindow,
    dir: &Path,
    reference: Option<&Path>,
) {
    let library = ui.global::<LibraryState>();
    library.set_status(1);
    library.set_items(model(
        SONGS
            .iter()
            .enumerate()
            .map(|(i, s)| card("album", i, s.album, s.artist, cover(s.style, 192), false))
            .collect(),
    ));
    let search = ui.global::<SearchState>();
    search.set_text("Mor Liman".into());
    search.set_result_query("Mor Liman".into());
    search.set_status(2);
    search.set_tab(5);
    search.set_tracks(ui.global::<DetailState>().get_tracks());
    search.set_tab_counts(model(vec![12, 0, 0, 0]));
    let phone = ui.global::<Phone>();
    let settings = ui.global::<Settings>();
    let mut total = 0;
    for (device, w, h) in [("masaustu", 1280, 800), ("telefon", 390, 844)] {
        let mobile = device == "telefon";
        phone.set_enabled(mobile);
        phone.set_active(mobile);
        settings.set_titlebar(!mobile);
        window.set_size(PhysicalSize::new(w, h));
        assert_eq!(phone.get_active(), mobile);
        for (mode, light) in [("koyu", false), ("acik", true)] {
            settings.set_light_theme(light);
            for (name, target, route) in [
                ("ana", Page::Home, ""),
                ("kitaplik", Page::Library, ""),
                ("arama", Page::Search, ""),
                ("liste", Page::Playlist, "local:1"),
                ("calan", Page::NowPlaying, ""),
                ("ayarlar", Page::Settings, ""),
            ] {
                let overlay = mobile && target == Page::NowPlaying;
                phone.set_now_open(overlay);
                page(ui, if overlay { Page::Home } else { target }, route);
                for _ in 0..2 {
                    update_timers_and_animations();
                    draw_sized(window, w, h);
                }
                let name = format!("{device}-{mode}-{name}");
                let buf = draw_sized(window, w, h);
                let path = dir.join(format!("{name}.png"));
                let file = std::fs::File::create_new(path).expect("PNG zaten var");
                let raw: Vec<_> = buf.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                image::RgbImage::from_raw(w, h, raw)
                    .expect("görüntü")
                    .write_to(&mut std::io::BufWriter::new(file), image::ImageFormat::Png)
                    .expect("png yazılamadı");
                if let Some(base) = reference {
                    let img = image::open(base.join(format!("{name}.png")))
                        .unwrap()
                        .into_rgb8();
                    assert_eq!(img.dimensions(), (w, h));
                    let changed = img
                        .pixels()
                        .zip(&buf)
                        .filter(|(a, b)| a.0 != [b.r, b.g, b.b])
                        .count();
                    println!("{name}: {changed} piksel");
                    total += changed;
                }
            }
        }
    }
    assert_eq!(total, 0, "Klasik piksel farkı");
}
