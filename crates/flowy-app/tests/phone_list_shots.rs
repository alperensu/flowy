//! Telefon liste sayfasının bütün hâlleri gerçek uygulama penceresinde, başsız çizilir. Şarkı,
//! sanatçı ve liste adları ile kapaklar ÖRNEKTİR. `FLOWY_RENDER_DIR` verilirse PNG yazılır.
//! Tek test: yazı tipi ve platform süreçte bir kez kurulur.
#![cfg(not(target_os = "android"))]

use std::rc::Rc;
use std::time::{Duration, Instant};

use flowy_app::{
    AddRow, AddSheet, AppState, AppWindow, ArtistLink, DetailState, LibraryState, NowPlayingView,
    Page, Phone, Settings, TrackRow,
};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use image::RgbaImage;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    Color, ComponentHandle, Image, LogicalPosition, Model, ModelRc, PhysicalSize, Rgb8Pixel,
    Rgba8Pixel, SharedPixelBuffer, VecModel,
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

/// Örnek albüm kapağı: geçişli zemin üstünde halkalar, çizgiler ya da tepeler.
fn cover(n: usize) -> RgbaImage {
    let (a, b, ink): ([f32; 3], [f32; 3], [f32; 3]) = [
        ([196., 84., 38.], [52., 20., 34.], [255., 214., 150.]),
        ([24., 58., 92.], [10., 14., 30.], [120., 206., 230.]),
        ([120., 34., 60.], [240., 150., 96.], [255., 236., 210.]),
        ([70., 48., 130.], [20., 16., 46.], [236., 120., 190.]),
        ([46., 96., 74.], [14., 28., 26.], [226., 220., 150.]),
        ([210., 176., 120.], [120., 70., 44.], [40., 26., 30.]),
    ][n % 6];
    RgbaImage::from_fn(480, 480, |x, y| {
        let (u, v) = (x as f32 / 480., y as f32 / 480.);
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

fn to_image(img: &RgbaImage) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        img.as_raw(),
        img.width(),
        img.height(),
    ))
}

const SONGS: [(&str, &str, &str); 12] = [
    ("Gece Vardiyası", "Umay Karan", "Şehir Işıkları"),
    ("Kıyıda Bir Akşam", "Mira Solen", "Kıyı"),
    ("Yağmurdan Sonra", "Kerem Aytun", "İki Mevsim"),
    ("Son Vapur", "Defne Ilgaz, Kerem Aytun", "Boğaz Notları"),
    ("İstanbul Uyurken", "Umay Karan", "Şehir Işıkları"),
    ("Çatı Katı", "Lodos Ekibi", "Prova Kayıtları"),
    ("Rüzgâra Karşı", "Mira Solen", "Kıyı"),
    ("Eski Fotoğraf", "Selin Öztan", "Sandık"),
    ("Dönemeç", "Lodos Ekibi", "Prova Kayıtları"),
    (
        "Sessiz Sokaklar ve Geç Kalan Mektuplar",
        "Defne Ilgaz",
        "Boğaz Notları",
    ),
    ("Pusula", "Kerem Aytun", "İki Mevsim"),
    ("Sabaha Karşı", "Selin Öztan", "Sandık"),
];

struct Rig {
    ui: AppWindow,
    window: Rc<MinimalSoftwareWindow>,
    arts: Vec<RgbaImage>,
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
        while start.elapsed() < Duration::from_millis(260) {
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

    fn size(&self, w: u32, h: u32, scale: f32) {
        self.window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        self.window.set_size(PhysicalSize::new(w, h));
        self.settle();
    }

    fn rows(&self, n: usize) -> Vec<TrackRow> {
        (0..n)
            .map(|i| {
                let (title, artist, album) = SONGS[i % SONGS.len()];
                TrackRow {
                    key: format!("k{i}").into(),
                    number: (i + 1).to_string().into(),
                    title: title.into(),
                    artist: artist.into(),
                    artists: model(vec![ArtistLink {
                        name: artist.into(),
                        id: "".into(),
                    }]),
                    album: album.into(),
                    duration: format!("{}:{:02}", 2 + i % 3, (i * 17) % 60).into(),
                    art: to_image(&image::imageops::thumbnail(
                        &self.arts[i % self.arts.len()],
                        128,
                        128,
                    )),
                    art_url: "x".into(),
                    liked: i % 4 == 1,
                    ..Default::default()
                }
            })
            .collect()
    }

    fn cover(&self, img: &RgbaImage) {
        let d = self.ui.global::<DetailState>();
        let (r, g, b) = flowy_app::images::accent_from_rgba(img.as_raw());
        d.set_art(to_image(img));
        d.set_has_art(true);
        d.set_tint(Color::from_rgb_u8(r, g, b));
    }

    /// Yeni sayfa açılır.
    fn page(&self, kind: &str, title: &str, subtitle: &str, eyebrow: &str, meta: &str, n: usize) {
        let d = self.ui.global::<DetailState>();
        // Uygulamadaki sıra: önce eski sayfa boşalır, sonra yenisi gelir.
        d.set_open_seq(d.get_open_seq() + 1);
        d.set_status(0);
        d.set_tracks(model(Vec::new()));
        self.settle();
        d.set_kind(kind.into());
        d.set_title(title.into());
        d.set_subtitle(subtitle.into());
        d.set_eyebrow(eyebrow.into());
        d.set_meta(meta.into());
        d.set_filter_open(false);
        d.set_filter_query("".into());
        d.set_local(kind == "playlist");
        d.set_account_edit(false);
        d.set_songs_edit(false);
        d.set_editing(false);
        d.set_can_pin(matches!(kind, "playlist" | "album"));
        d.set_dl_visible(kind != "smart");
        d.set_dl_state(0);
        d.set_dl_label("İndir".into());
        d.set_sort_field(0);
        d.set_sort_descending(false);
        d.set_artist_id(if kind == "album" { "a" } else { "" }.into());
        d.set_tracks(model(self.rows(n)));
        d.set_status(1);
        self.settle();
    }

    /// "Bu listeye ekle" satırları; `added` işaretli sıralar, `sections` (satır, bölüm).
    fn add_rows(&self, from: usize, n: usize, added: &[usize], sections: &[(usize, i32)]) {
        let rows = self.rows(from + n).into_iter().skip(from).enumerate();
        let rows = rows
            .map(|(i, r)| AddRow {
                key: r.key,
                title: r.title,
                artist: r.artist,
                art: r.art,
                art_url: r.art_url,
                added: added.contains(&i),
                section: sections.iter().find(|s| s.0 == i).map_or(0, |s| s.1),
            })
            .collect();
        self.ui.global::<AddSheet>().set_rows(model(rows));
    }

    fn scroll(&self, down: f32) {
        self.window.dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(180.0, 320.0),
            delta_x: 0.0,
            delta_y: -down,
        });
        self.settle();
    }

    fn drag(&self, from: (f32, f32), to: (f32, f32), held: &str) {
        let button = PointerEventButton::Left;
        let at = |t: f32| {
            LogicalPosition::new(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)
        };
        self.window.dispatch_event(WindowEvent::PointerPressed {
            position: at(0.0),
            button,
        });
        for i in 1..=8 {
            self.draw();
            self.window.dispatch_event(WindowEvent::PointerMoved {
                position: at(i as f32 / 8.0),
            });
        }
        if !held.is_empty() {
            self.shot(held);
        }
        self.window.dispatch_event(WindowEvent::PointerReleased {
            position: at(1.0),
            button,
        });
        self.settle();
    }

    fn button(&self, label: &str) -> Option<ElementHandle> {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_role(AccessibleRole::Button)
            .match_accessible_label(label)
            .find_first()
    }

    /// Hiçbir düğme sayfanın yanından taşmaz, dokunma alanları 44 dp'den küçük değildir ve
    /// ilk çip tamamen görünür.
    fn fits(&self, ctx: &str, first: &str) {
        let scale = self.window.scale_factor();
        let w = self.window.size().width as f32 / scale;
        for label in ["Geri", "Karıştırarak çal", first] {
            let h = self
                .button(label)
                .unwrap_or_else(|| panic!("{ctx}: {label} yok"));
            let (p, s) = (h.absolute_position(), h.size());
            assert!(p.x >= 0.0 && p.x + s.width <= w, "{ctx}: {label} taşıyor");
            assert!(s.height >= 44.0, "{ctx}: {label} küçük: {}", s.height);
        }
    }
}

const SORT: &str = "Sırala: Eklenme tarihi ↑";

#[test]
fn phone_list_page_in_every_state() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    slint::select_bundled_translation("tr").unwrap();
    ui.global::<Settings>().set_motion_level(0);
    ui.global::<Phone>().set_enabled(true);
    let r = Rig {
        ui,
        window,
        arts: (0..6).map(cover).collect(),
    };
    let app = r.ui.global::<AppState>();
    app.set_page(Page::Playlist);
    app.set_can_go_back(true);
    app.set_now(NowPlayingView {
        title: "Kıyıda Bir Akşam".into(),
        artist: "Mira Solen".into(),
        has_track: true,
        playing: true,
        duration_ms: 214_000,
        ..Default::default()
    });
    app.set_position_ms(81_000);
    app.set_cover(to_image(&r.arts[1]));
    app.set_has_cover(true);
    let hit = |title: &str, rest: &str, q: &str| {
        let q = q.to_lowercase();
        title.to_lowercase().contains(&q) || rest.to_lowercase().contains(&q)
    };
    r.ui.global::<LibraryState>()
        .on_sidebar_matches(move |t, rest, q| hit(&t, &rest, &q));
    let weak = r.ui.as_weak();
    let d = r.ui.global::<DetailState>();
    d.on_filter_hits(move |q, _| {
        let ui = weak.unwrap();
        let rows = ui.global::<DetailState>().get_tracks();
        rows.iter()
            .filter(|t| hit(&t.title, &format!("{} {}", t.artist, t.album), &q))
            .count() as i32
    });
    r.ui.show().unwrap();

    let parts: Vec<&RgbaImage> = [0, 1, 2, 3].map(|i| &r.arts[i]).to_vec();
    let mosaic = flowy_app::images::compose_mosaic(&parts, 800);
    let own = |n: usize| {
        r.cover(&mosaic);
        r.page(
            "playlist",
            "Gece Yolculuğu",
            "",
            "Çalma listen",
            "124 şarkı · 7 sa 6 dk",
            n,
        );
    };

    // --- 1080x2400 (411 dp) ---
    r.size(1080, 2400, 2.625);
    own(124);
    r.fits("1080", SORT);
    r.shot("01-ilk-acilis");
    r.drag((200.0, 330.0), (200.0, 378.0), "02-cekerken");
    assert!(!d.get_filter_open());
    r.drag((200.0, 330.0), (200.0, 450.0), "");
    assert!(d.get_filter_open());
    r.shot("03-arama-acik");
    d.set_filter_query("mira".into());
    r.shot("04-arama-sonuc");
    d.set_filter_query("bulunmayan".into());
    r.shot("05-arama-sonuc-yok");
    d.set_filter_query("".into());
    d.set_filter_open(false);
    r.settle();
    r.scroll(330.0);
    r.shot("06-kaydirilmis-az");
    r.scroll(900.0);
    r.shot("07-kaydirilmis");
    own(124);
    let y = r.button(SORT).unwrap().absolute_position().y + 22.0;
    r.drag((380.0, y), (200.0, y), "");
    r.shot("08-cipler-kaydirilmis");
    d.set_dl_state(1);
    d.set_dl_progress(0.42);
    d.set_dl_label("İndiriliyor 52/124".into());
    d.set_sort_field(1);
    r.page(
        "playlist",
        "Uzun Yolda Camı Açıp Bağıra Bağıra Söylenecek Bütün Şarkılar, Yaz Kış Fark Etmez",
        "",
        "Çalma listen",
        "1 şarkı · 3 dk",
        1,
    );
    d.set_dl_state(1);
    d.set_dl_label("İndiriliyor 52/124".into());
    d.set_sort_field(1);
    d.set_taste_off(true);
    r.shot("09-uzun-ad-indiriliyor-tek-sarki");
    d.set_taste_off(false);

    let liked = || {
        d.set_has_art(false);
        d.set_tint(Color::from_argb_u8(0, 0, 0, 0));
        r.page(
            "liked",
            "Beğenilen şarkılar",
            "",
            "Çalma listesi",
            "312 şarkı · 18 sa 4 dk",
            60,
        );
    };
    let album = || {
        r.cover(&r.arts[4]);
        r.page(
            "album",
            "Şehir Işıkları",
            "Umay Karan",
            "Albüm",
            "2024 · 11 şarkı · 41 dk",
            11,
        );
    };
    let computer = |edit: bool| {
        let parts: Vec<&RgbaImage> = [4, 3, 5, 1].map(|i| &r.arts[i]).to_vec();
        r.cover(&flowy_app::images::compose_mosaic(&parts, 800));
        r.page(
            "lanhost",
            "Çalışırken",
            "Masaüstü",
            "Cihazlarımdan",
            "48 şarkı · Son eşitleme: 24.12.2026 09:12",
            48,
        );
        d.set_account_edit(edit);
        d.set_songs_edit(edit);
        d.set_can_pin(false);
    };
    liked();
    r.fits("beğenilenler", SORT);
    r.shot("10-begenilenler");
    album();
    r.fits("albüm", "Sırala: Özel sıra ↑");
    r.shot("11-album");
    computer(false);
    r.shot("12-bilgisayar-listesi");
    computer(true);
    r.shot("13-bilgisayar-listesi-duzenlenebilir");
    r.fits("bilgisayar listesi", "Sırala: Liste sırası ↑");
    // Ada göre sıralanmış hâli (satırları denetleyici sıralar; burada örnek olarak dizilir).
    let mut sorted = r.rows(12);
    sorted.sort_by_key(|t| {
        let order = "CÇDEGIİKLMOPRSŞUY";
        let c = t.title.chars().next().unwrap();
        (order.chars().position(|o| o == c), t.title.to_string())
    });
    d.set_tracks(model(sorted));
    d.set_sort_field(1);
    r.fits("bilgisayar listesi sıralı", "Sırala: Ad ↑");
    r.shot("17-bilgisayar-listesi-ada-gore");
    r.button("Sırala: Ad ↑")
        .unwrap()
        .invoke_accessible_default_action();
    r.shot("18-bilgisayar-listesi-siralama-sayfasi");
    r.ui.global::<flowy_app::OptionSheet>().set_open(false);
    d.set_has_art(false);
    d.set_tint(Color::from_argb_u8(0, 0, 0, 0));
    r.page("playlist", "Yeni liste", "", "Çalma listen", "0 şarkı", 0);
    r.shot("14-bos-liste");
    d.set_status(0);
    r.shot("15-yukleniyor");
    d.set_status(2);
    d.set_message("Bağlantı kurulamadı.".into());
    r.shot("16-hata");

    // --- Bu listeye ekle, düzenleme ---
    let sheet = r.ui.global::<AddSheet>();
    let add = |shot: [&str; 3]| {
        sheet.set_list_name(d.get_title());
        sheet.set_query("".into());
        sheet.set_status(0);
        r.add_rows(0, 12, &[1, 4], &[(0, 1), (5, 2)]);
        sheet.set_open(true);
        r.shot(shot[0]);
        if !shot[1].is_empty() {
            sheet.set_query("kıyı".into());
            sheet.set_rows(model(Vec::new()));
            sheet.set_status(1);
            r.shot(&format!("{}-araniyor", shot[1]));
            sheet.set_status(0);
            r.add_rows(1, 7, &[0, 3], &[]);
            r.shot(shot[1]);
            sheet.set_rows(model(Vec::new()));
            sheet.set_status(4);
            r.shot(shot[2]);
        }
        sheet.set_open(false);
    };
    own(124);
    add(["40-ekle-oneriler", "41-ekle-sonuclar", "42-ekle-aranamadi"]);
    d.set_editing(true);
    r.shot("43-duzenle-ustte");
    r.scroll(420.0);
    r.shot("44-duzenle");
    r.drag((390.0, 330.0), (390.0, 520.0), "45-duzenle-suruklerken");
    d.set_editing(false);
    computer(true);
    r.shot("46-bilgisayar-listesi-cipler");
    d.set_account_edit(false);
    d.set_editing(true);
    r.scroll(420.0);
    r.shot("47-bilgisayar-listesi-yalniz-cikarma");

    // --- 360 dp ---
    r.size(720, 1280, 2.0);
    own(124);
    add(["48-360dp-ekle", "", ""]);
    d.set_editing(true);
    r.scroll(300.0);
    r.shot("49-360dp-duzenle");
    own(124);
    r.fits("360", SORT);
    r.shot("20-360dp-kendi-liste");
    r.drag((180.0, 200.0), (180.0, 330.0), "");
    r.shot("21-360dp-arama");
    liked();
    r.shot("22-360dp-begenilenler");
    album();
    r.shot("23-360dp-album");
    computer(true);
    r.shot("24-360dp-bilgisayar");

    // --- Büyük yazı, açık tema, yatay ---
    r.size(1080, 2400, 2.625);
    r.ui.global::<Settings>().set_text_scale(1.2);
    own(124);
    r.fits("büyük yazı", SORT);
    r.shot("30-buyuk-yazi");
    r.ui.global::<Settings>().set_text_scale(1.0);
    r.ui.global::<Settings>().set_light_theme(true);
    own(124);
    r.shot("31-acik-tema");
    r.scroll(1200.0);
    r.shot("32-acik-tema-kaydirilmis");
    d.set_editing(true);
    r.shot("35-acik-tema-duzenle");
    d.set_editing(false);
    d.set_filter_open(true);
    d.set_filter_query("mira".into());
    r.shot("36-acik-tema-arama");
    own(124);
    add(["37-acik-tema-ekle", "", ""]);
    r.ui.global::<Settings>().set_light_theme(false);
    r.size(2400, 1080, 2.625);
    own(124);
    r.fits("yatay", SORT);
    r.shot("33-yatay");
    r.drag((500.0, 100.0), (500.0, 230.0), "");
    assert!(d.get_filter_open());
    r.shot("34-yatay-arama");
}
