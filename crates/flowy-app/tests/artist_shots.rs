//! Sanatçı sayfası ve diskografinin bütün hâlleri gerçek uygulama penceresinde, başsız çizilir.
//! Sanatçı, yayın ve şarkı adları ile görseller ÖRNEKTİR. `FLOWY_RENDER_DIR` verilirse PNG
//! yazılır. Tek test: yazı tipi ve platform süreçte bir kez kurulur.
#![cfg(not(target_os = "android"))]

use std::rc::Rc;
use std::time::{Duration, Instant};

use flowy_app::{
    AppState, AppWindow, ArtistLink, CardItem, DetailState, DiscoState, NowPlayingView, Page,
    Pages, Phone, ReleaseItem, Settings, Shelf, StatChip, TrackRow,
};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use image::RgbaImage;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{
    Color, ComponentHandle, Image, LogicalPosition, ModelRc, PhysicalSize, Rgb8Pixel, Rgba8Pixel,
    SharedPixelBuffer, VecModel,
};

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// Örnek kapak: geçişli zemin üstünde halka, dalga ya da çizgi.
fn cover(n: usize) -> RgbaImage {
    let (a, b, ink): ([f32; 3], [f32; 3], [f32; 3]) = [
        ([196., 84., 38.], [52., 20., 34.], [255., 214., 150.]),
        ([24., 58., 92.], [10., 14., 30.], [120., 206., 230.]),
        ([120., 34., 60.], [240., 150., 96.], [255., 236., 210.]),
        ([70., 48., 130.], [20., 16., 46.], [236., 120., 190.]),
        ([46., 96., 74.], [14., 28., 26.], [226., 220., 150.]),
        ([210., 176., 120.], [120., 70., 44.], [40., 26., 30.]),
        ([30., 30., 34.], [70., 70., 78.], [230., 60., 50.]),
    ][n % 7];
    RgbaImage::from_fn(320, 320, |x, y| {
        let (u, v) = (x as f32 / 320., y as f32 / 320.);
        let on = match n % 3 {
            0 => {
                let d = ((u - 0.5).powi(2) + (v - 0.44).powi(2)).sqrt();
                d < 0.16 || (d > 0.24 && d < 0.255) || (d > 0.32 && d < 0.327)
            }
            1 => v > 0.62 + 0.10 * (u * 9.).sin() + 0.05 * (u * 23.).cos(),
            _ => ((u + v) * 14.).fract() < 0.16 && (u - v).abs() < 0.46,
        };
        let mix = |i: usize| {
            let base = a[i] + (b[i] - a[i]) * v;
            (if on {
                base * 0.25 + ink[i] * 0.75
            } else {
                base
            }) as u8
        };
        image::Rgba([mix(0), mix(1), mix(2), 255])
    })
}

/// Örnek geniş sanatçı görseli (2,4:1): sahne ışıkları önünde bir siluet.
fn stage() -> RgbaImage {
    RgbaImage::from_fn(1920, 800, |x, y| {
        let (u, v) = (x as f32 / 800., y as f32 / 800.);
        let mut c = [38. + 30. * v, 22. + 14. * v, 44. + 26. * (1. - v)];
        for (ox, lean, ink) in [
            (0.35, 0.35, [250., 150., 80.]),
            (0.95, 0.12, [255., 190., 120.]),
            (1.45, -0.12, [240., 110., 110.]),
            (2.05, -0.35, [250., 150., 80.]),
        ] {
            let d = (u - (ox + lean * v)).abs() / (0.05 + 0.24 * v);
            let k = (1. - d).max(0.) * (1. - 0.6 * v);
            for i in 0..3 {
                c[i] += ink[i] * k * 0.7;
            }
        }
        let head = ((u - 1.2) / 0.105).powi(2) + ((v - 0.34) / 0.135).powi(2) < 1.;
        let neck = (u - 1.2).abs() < 0.05 && (0.42..0.56).contains(&v);
        let body = v > 0.52 && (u - 1.2).abs() < 0.12 + 0.24 * (1. - (-(v - 0.52) * 9.).exp());
        if head || neck || body {
            let rim = 1. + ((u - 1.2) * 4.).max(0.);
            c = [26. * rim, 16. * rim, 24. * rim];
        }
        image::Rgba([
            c[0].min(255.) as u8,
            c[1].min(255.) as u8,
            c[2].min(255.) as u8,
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

/// (ad, tür, yıl, şarkı sayısı)
const RELEASES: [(&str, &str, i32, usize); 16] = [
    ("Gece Vardiyası", "Single", 2026, 1),
    ("Kıyıda Bir Akşam", "Single", 2026, 2),
    ("Şehir Işıkları", "Albüm", 2025, 11),
    ("Yağmurdan Sonra", "EP", 2025, 4),
    ("Son Vapur (Akustik)", "Single", 2024, 1),
    ("Çatı Katı", "Single", 2024, 1),
    (
        "Sessiz Sokaklar ve Geç Kalan Mektuplar: Eksiksiz Kayıtlar",
        "Albüm",
        2023,
        16,
    ),
    ("Rüzgâra Karşı", "Single", 2023, 1),
    ("Boğaz Notları", "Albüm", 2022, 9),
    ("Eski Fotoğraf", "Single", 2021, 1),
    ("Dönemeç", "EP", 2020, 5),
    ("İki Mevsim", "Albüm", 2019, 10),
    ("Pusula", "Single", 2018, 1),
    ("Sandık", "Albüm", 2017, 12),
    ("Prova Kayıtları", "EP", 2016, 6),
    ("Sabaha Karşı", "Single", 2015, 1),
];

const SONGS: [&str; 10] = [
    "Gece Vardiyası",
    "İstanbul Uyurken",
    "Son Vapur",
    "Kıyıda Bir Akşam",
    "Yağmurdan Sonra",
    "Çatı Katı",
    "Rüzgâra Karşı",
    "Dönemeç",
    "Pusula",
    "Sabaha Karşı",
];

struct Rig {
    ui: AppWindow,
    window: Rc<MinimalSoftwareWindow>,
    covers: Vec<Image>,
    stage: Image,
}

impl Rig {
    fn draw(&self) -> Vec<Rgb8Pixel> {
        slint::platform::update_timers_and_animations();
        let s = self.window.size();
        let mut px = vec![Rgb8Pixel::default(); (s.width * s.height) as usize];
        self.window.request_redraw();
        self.window.draw_if_needed(|r| {
            r.render(&mut px, s.width as usize);
        });
        px
    }

    fn settle(&self) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(200) {
            self.draw();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn shot(&self, name: &str) {
        self.settle();
        let px = self.draw();
        let Some(dir) = std::env::var_os("FLOWY_RENDER_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let s = self.window.size();
        let bytes = px.into_iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        image::RgbImage::from_raw(s.width, s.height, bytes)
            .unwrap()
            .save(dir.join(format!("{name}.png")))
            .unwrap();
    }

    fn device(&self, phone: bool, w: u32, h: u32, scale: f32) {
        self.ui.global::<Phone>().set_enabled(phone);
        self.window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        self.window.set_size(PhysicalSize::new(w, h));
        self.settle();
        assert_eq!(self.ui.global::<Phone>().get_active(), phone);
    }

    fn disco(&self) -> DiscoState<'_> {
        self.ui.global::<DiscoState>()
    }

    fn song(&self, i: usize, number: usize, title: &str) -> TrackRow {
        TrackRow {
            key: format!("k{i}").into(),
            number: number.to_string().into(),
            title: title.into(),
            artist: "Umay Karan".into(),
            artists: model(vec![ArtistLink {
                name: "Umay Karan".into(),
                id: "UC1".into(),
            }]),
            album: RELEASES[i % RELEASES.len()].0.into(),
            duration: format!("{}:{:02}", 2 + i % 3, (i * 17) % 60).into(),
            plays: format!("{} Mn", 48 - 4 * (i % 10)).into(),
            art: self.covers[i % self.covers.len()].clone(),
            art_url: "x".into(),
            liked: i % 4 == 1,
            ..Default::default()
        }
    }

    fn card(&self, i: usize) -> CardItem {
        let (title, kind, year, _) = RELEASES[i % RELEASES.len()];
        let n = i / RELEASES.len();
        CardItem {
            kind: "album".into(),
            id: format!("r{i}").into(),
            title: if n == 0 {
                title.into()
            } else {
                format!("{title} {}", n + 1).into()
            },
            subtitle: format!("{kind} · {}", year - n as i32).into(),
            art: self.covers[(i * 5 + 2) % self.covers.len()].clone(),
            art_url: "x".into(),
            ..Default::default()
        }
    }

    /// Uygulamanın Rust tarafının yazdığı değerler: `n` yayınlı sanatçı.
    fn artist(&self, name: &str, n: usize, hero: bool, image: bool) {
        let d = self.ui.global::<DetailState>();
        let s = self.disco();
        d.set_status(1);
        d.set_kind("artist".into());
        d.set_title(name.into());
        d.set_artist_id("UC1".into());
        d.set_can_pin(true);
        d.set_can_radio(true);
        d.set_has_plays(true);
        d.set_has_album(true);
        d.set_tracks(model(
            (0..10).map(|i| self.song(i, i + 1, SONGS[i])).collect(),
        ));
        if image {
            d.set_art(if hero {
                self.stage.clone()
            } else {
                self.covers[0].clone()
            });
            d.set_tint(Color::from_rgb_u8(186, 96, 72));
        } else {
            d.set_art(Image::default());
            d.set_tint(Color::from_argb_u8(0, 0, 0, 0));
        }
        d.set_has_art(image);
        let card = |kind: &str, round: bool, i: usize, title: &str, sub: &str| CardItem {
            kind: kind.into(),
            id: format!("{kind}{i}").into(),
            title: title.into(),
            subtitle: sub.into(),
            round,
            art: self.covers[(i + 3) % self.covers.len()].clone(),
            art_url: "x".into(),
            ..Default::default()
        };
        let lists = ["Umay Karan: En İyiler", "Gece Sürüşü", "Türkçe Alternatif"];
        let near = ["Mira Solen", "Kerem Aytun", "Defne Ilgaz", "Lodos Ekibi"];
        d.set_shelves(model(vec![
            Shelf {
                title: "Çalma listeleri".into(),
                items: model(
                    (0..3)
                        .map(|i| card("playlist", false, i, lists[i], "Çalma listesi"))
                        .collect(),
                ),
            },
            Shelf {
                title: "Benzer sanatçılar".into(),
                items: model(
                    (0..4)
                        .map(|i| card("artist", true, i, near[i], "Sanatçı"))
                        .collect(),
                ),
            },
        ]));
        let chip = |label: &str, value: &str| StatChip {
            label: label.into(),
            value: value.into(),
            ..Default::default()
        };
        d.set_personal(model(vec![
            chip("Dinlemen", "42 kez"),
            chip("Son dinleme", "dün"),
        ]));
        d.set_audience(model(vec![chip("YouTube Music aylık", "5,4 Mn")]));
        s.set_view(0);
        s.set_hero(hero);
        s.set_audience_line("5,4 Mn aylık dinleyici · 1,2 Mn abone".into());
        s.set_note("".into());
        s.set_expanded(false);
        s.set_liked_count(12);
        s.set_liked_meta("12 şarkı · 44 dk".into());
        s.set_liked_tracks(model(
            (0..12)
                .map(|i| self.song(i, i + 1, SONGS[i % 10]))
                .collect(),
        ));
        s.set_latest(if n > 0 {
            self.card(0)
        } else {
            CardItem::default()
        });
        s.set_latest_status(if n > 0 { 1 } else { 3 });
        s.set_latest_certain(true);
        s.set_preview_filter(0);
        s.set_preview(model((0..n.min(14)).map(|i| self.card(i)).collect()));
        s.set_preview_reserve(n.min(14) as i32);
        s.set_status(if n > 0 { 1 } else { 3 });
        s.set_total(n as i32);
        s.set_album_count((n / 3) as i32);
        s.set_single_count((n - n / 3) as i32);
        s.set_complete(true);
        s.set_page_failed(false);
        s.set_loading_more(false);
        self.top();
    }

    fn top(&self) {
        let s = self.disco();
        s.set_main_y(0.0);
        s.set_disco_target(0.0);
        s.set_liked_y(0.0);
        s.set_restore_seq(s.get_restore_seq() + 1);
        self.settle();
    }

    /// Diskografi görünümü; `y`ye kaydırılmış, yalnız görünen bloklar modelde.
    fn discography(&self, n: usize, grid: bool, y: f32, statuses: &[i32]) {
        let s = self.disco();
        s.set_view(1);
        s.set_grid(grid);
        s.set_shown(n as i32);
        self.settle();
        let (head, row, gap) = (s.get_head_h(), s.get_row_h(), s.get_block_gap());
        let mut top = 0.0;
        let mut items = Vec::new();
        for i in 0..n {
            let (_, kind, _, songs) = RELEASES[i % RELEASES.len()];
            let status = statuses.get(i).copied().unwrap_or(1);
            let rows = match (status, kind) {
                (1, _) => songs,
                (2, _) | (_, "Single") => 1,
                (_, "EP") => 4,
                _ => 8,
            };
            let h = head + rows as f32 * row + gap;
            let seen = if grid {
                i < 60
            } else {
                top + h > y - 600.0 && top < y + 1800.0
            };
            if seen {
                let card = self.card(i);
                let line = if status == 1 {
                    format!("{} · {songs} şarkı · {} dk", card.subtitle, songs * 3 + 1)
                } else {
                    card.subtitle.to_string()
                };
                items.push(ReleaseItem {
                    card,
                    pos: i as i32,
                    index: i as i32,
                    y: top,
                    line: line.into(),
                    status,
                    rows: rows as i32,
                    tracks: if status == 1 {
                        model(
                            (0..songs)
                                .map(|k| self.song(i + k, k + 1, SONGS[(i + k) % 10]))
                                .collect(),
                        )
                    } else {
                        Default::default()
                    },
                    first: 0,
                    plays: true,
                    dl_state: [0, 2, 1, 0][i % 4],
                    dl_progress: 0.4,
                });
            }
            top += h;
        }
        s.set_items(model(items));
        s.set_content_h(if grid {
            (n as f32 / s.get_cols() as f32).ceil() * s.get_cell_h()
        } else {
            top
        });
        s.set_disco_target(y);
        self.settle();
        s.set_restore_seq(s.get_restore_seq() + 1);
        self.settle();
    }

    fn scroll(&self, down: f32) {
        let s = self.window.size();
        let k = self.window.scale_factor();
        self.window.dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(s.width as f32 / k * 0.6, s.height as f32 / k * 0.5),
            delta_x: 0.0,
            delta_y: -down,
        });
        self.settle();
    }

    fn buttons(&self) -> Vec<ElementHandle> {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_role(AccessibleRole::Button)
            .find_all()
    }

    fn button(&self, label: &str) -> ElementHandle {
        self.buttons()
            .into_iter()
            .find(|b| b.accessible_label().is_some_and(|l| l == label))
            .unwrap_or_else(|| panic!("{label} yok"))
    }

    /// Telefonda düğmeler ekrandan taşmaz ve dokunma alanı 44 dp'den küçük değildir.
    fn fits(&self, ctx: &str, labels: &[&str]) {
        let w = self.window.size().width as f32 / self.window.scale_factor();
        for label in labels {
            let b = self.button(label);
            let (p, s) = (b.absolute_position(), b.size());
            assert!(
                p.x >= -0.5 && p.x + s.width <= w + 0.5,
                "{ctx}: {label} taşıyor"
            );
            assert!(s.height >= 44.0, "{ctx}: {label} küçük: {}", s.height);
        }
    }
}

const NAME: &str = "Umay Karan";
const LONG: &str = "Kuzey Ormanları Belediye Konservatuvarı Türk Müziği Topluluğu";

#[test]
fn artist_page_and_discography_in_every_state() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    slint::select_bundled_translation("tr").unwrap();
    ui.global::<Settings>().set_motion_level(0);
    let covers: Vec<RgbaImage> = (0..7).map(cover).collect();
    let r = Rig {
        ui,
        window,
        covers: covers.iter().map(to_image).collect(),
        stage: to_image(&stage()),
    };
    let app = r.ui.global::<AppState>();
    app.set_page(Page::Artist);
    app.set_can_go_back(true);
    app.set_now(NowPlayingView {
        title: "İstanbul Uyurken".into(),
        artist: NAME.into(),
        has_track: true,
        playing: true,
        duration_ms: 214_000,
        ..Default::default()
    });
    app.set_position_ms(81_000);
    app.set_cover(r.covers[1].clone());
    app.set_has_cover(true);
    r.ui.global::<Pages>().set_playing_card_kind("".into());
    r.ui.show().unwrap();
    let d = r.ui.global::<DetailState>();
    let s = r.disco();

    // --- Masaüstü ---
    r.device(false, 1280, 831, 1.0);
    r.artist(NAME, 16, true, true);
    r.shot("01-masaustu-1280");
    r.scroll(560.0);
    r.shot("02-masaustu-1280-diskografi");
    r.scroll(900.0);
    r.shot("03-masaustu-1280-alt");
    s.set_expanded(true);
    r.top();
    r.scroll(560.0);
    r.shot("04-masaustu-1280-populer-acik");
    r.artist(NAME, 2, true, true);
    r.scroll(560.0);
    r.shot("05-masaustu-az-yayin");
    r.artist(LONG, 16, false, false);
    r.shot("06-masaustu-gorselsiz-uzun-ad");
    r.artist(NAME, 16, false, true);
    r.shot("07-masaustu-kare-gorsel");
    d.set_status(0);
    r.shot("08-masaustu-yukleniyor");
    r.artist(NAME, 10, true, true);
    s.set_status(0);
    s.set_latest_status(0);
    s.set_preview_reserve(14);
    r.top();
    r.shot("09-masaustu-diskografi-yukleniyor");
    r.artist(NAME, 10, true, true);
    s.set_status(2);
    s.set_latest_status(2);
    r.top();
    r.scroll(300.0);
    r.shot("10-masaustu-diskografi-alinamadi");
    r.artist(NAME, 16, true, true);
    s.set_note("Güncellenemedi. 3 gün önce kaydedilen bilgiler gösteriliyor.".into());
    s.set_latest_certain(false);
    r.top();
    r.shot("11-masaustu-cevrimdisi");
    d.set_status(2);
    d.set_message("Bağlantı kurulamadı.".into());
    r.shot("12-masaustu-hata");
    r.artist(NAME, 16, true, true);
    r.discography(16, false, 0.0, &[1, 1, 0, 2]);
    r.shot("13-masaustu-tam-liste");
    r.discography(300, false, 29_650.0, &[]);
    r.shot("14-masaustu-300-yayin-ortasi");
    r.discography(300, true, 0.0, &[]);
    r.shot("15-masaustu-izgara");
    s.set_query("bulunmayan".into());
    r.discography(0, false, 0.0, &[]);
    r.shot("16-masaustu-arama-yok");
    s.set_loading_more(true);
    r.shot("16b-masaustu-arama-suruyor");
    s.set_loading_more(false);
    s.set_page_failed(true);
    r.shot("16c-masaustu-arama-alinamadi");
    s.set_page_failed(false);
    s.set_query("".into());
    s.set_view(2);
    r.shot("17-masaustu-begenilenler");
    r.device(false, 1920, 1080, 1.0);
    r.artist(NAME, 16, true, true);
    r.shot("18-masaustu-1920");
    r.discography(16, false, 0.0, &[]);
    r.shot("19-masaustu-1920-liste");
    r.ui.global::<Settings>().set_light_theme(true);
    r.device(false, 1280, 831, 1.0);
    r.artist(NAME, 16, true, true);
    r.shot("20-masaustu-acik-tema");
    r.discography(16, false, 0.0, &[]);
    r.shot("21-masaustu-acik-tema-liste");
    r.ui.global::<Settings>().set_light_theme(false);
    r.device(false, 940, 640, 1.0);
    r.artist(NAME, 16, true, true);
    r.shot("22-masaustu-dar");
    r.discography(16, false, 0.0, &[]);
    r.shot("23-masaustu-dar-liste");

    // --- Telefon ---
    r.device(true, 1080, 2400, 2.625);
    r.artist(NAME, 16, true, true);
    r.fits("ana", &["Geri", "Diğer seçenekler", "Karıştırarak çal"]);
    r.shot("30-telefon");
    r.scroll(560.0);
    r.shot("31-telefon-diskografi");
    r.scroll(900.0);
    r.shot("32-telefon-alt");
    r.artist(LONG, 16, false, false);
    r.shot("33-telefon-gorselsiz-uzun-ad");
    r.artist(NAME, 16, false, true);
    r.shot("34-telefon-kare-gorsel");
    d.set_status(0);
    r.shot("35-telefon-yukleniyor");
    r.artist(NAME, 10, true, true);
    s.set_status(2);
    s.set_latest_status(2);
    s.set_note("Güncellenemedi. 3 gün önce kaydedilen bilgiler gösteriliyor.".into());
    r.top();
    r.shot("36-telefon-cevrimdisi-diskografi-yok");
    d.set_status(2);
    r.shot("37-telefon-hata");
    r.artist(NAME, 16, true, true);
    r.discography(16, false, 0.0, &[1, 1, 0, 2]);
    r.fits(
        "liste",
        &["Geri", "Diskografide ara", "Izgara görünümü", "Tümü"],
    );
    r.shot("38-telefon-tam-liste");
    r.discography(300, false, 29_650.0, &[]);
    r.shot("39-telefon-300-yayin-ortasi");
    r.discography(300, true, 0.0, &[]);
    r.shot("40-telefon-izgara");
    s.set_query("gece".into());
    r.discography(1, false, 0.0, &[]);
    r.shot("41-telefon-arama");
    r.discography(0, false, 0.0, &[]);
    s.set_loading_more(true);
    r.shot("41b-telefon-arama-suruyor");
    s.set_loading_more(false);
    s.set_page_failed(true);
    r.shot("41c-telefon-arama-alinamadi");
    r.fits("arama hatası", &["Yeniden dene"]);
    s.set_page_failed(false);
    s.set_query("".into());
    s.set_view(2);
    r.shot("42-telefon-begenilenler");
    r.ui.global::<Settings>().set_light_theme(true);
    r.artist(NAME, 16, true, true);
    r.shot("43-telefon-acik-tema");
    r.discography(16, false, 0.0, &[]);
    r.shot("44-telefon-acik-tema-liste");
    r.ui.global::<Settings>().set_light_theme(false);
    r.device(true, 720, 1280, 2.0);
    r.artist(NAME, 16, true, true);
    r.fits("360", &["Geri", "Diğer seçenekler", "Karıştırarak çal"]);
    r.shot("45-360dp");
    r.discography(16, false, 0.0, &[]);
    r.fits(
        "360 liste",
        &["Geri", "Diskografide ara", "Izgara görünümü"],
    );
    r.shot("46-360dp-liste");
}
