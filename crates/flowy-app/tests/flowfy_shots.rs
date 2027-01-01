//! Flowfy düzenleri, Skia yazılım yüzeyinde ve yalnız örnek verilerle.
#![cfg(windows)]

use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use flowy_app::{
    AppState, AppWindow, ArtistLink, AudioState, CardItem, DetailState, Flowfy, HomeState,
    LayoutSlots, LibraryState, MenuEntry, MenuState, NowPlayingView, NowState, OptionSheet, Page,
    Pages, Phone, RelatedItem, SearchState, Settings, SettingsState, Shelf, SidebarItem, Theme,
    TrackRow, UpdateState,
};
use i_slint_backend_testing::ElementQuery;
use i_slint_renderer_skia::{SkiaRenderer, SkiaSharedContext};
use slint::platform::{
    Platform, PlatformError, Renderer, WindowAdapter, WindowEvent, update_timers_and_animations,
};
use slint::{
    Color, ComponentHandle, Image, ModelRc, PhysicalSize, Rgba8Pixel, SharedPixelBuffer,
    SharedString, VecModel, Window, WindowSize,
};

struct Yuzey {
    window: Window,
    renderer: SkiaRenderer,
    size: Cell<PhysicalSize>,
}

impl WindowAdapter for Yuzey {
    fn window(&self) -> &Window {
        &self.window
    }
    fn size(&self) -> PhysicalSize {
        self.size.get()
    }
    fn set_size(&self, size: WindowSize) {
        let f = self.window.scale_factor();
        self.size.set(size.to_physical(f));
        let size = size.to_logical(f);
        self.window.dispatch_event(WindowEvent::Resized { size });
    }
    fn renderer(&self) -> &dyn Renderer {
        &self.renderer
    }
}

struct Zemin(Rc<OnceCell<Rc<Yuzey>>>);

impl Platform for Zemin {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let yuzey = Rc::new_cyclic(|w: &Weak<Yuzey>| Yuzey {
            window: Window::new(w.clone()),
            renderer: SkiaRenderer::default_software(&SkiaSharedContext::default()),
            size: Cell::new(PhysicalSize::new(1280, 800)),
        });
        let _ = self.0.set(yuzey.clone());
        Ok(yuzey)
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// Düz renkli, geometrik örnek kapak.
fn kapak(i: usize) -> Image {
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(320, 320);
    let colors = [
        [0x201c48, 0x48468b, 0x9570af],
        [0xe96836, 0xf4bd4a, 0x271860],
        [0x008a83, 0xf3ac27, 0xfff3de],
        [0x112850, 0xc91c3b, 0x9bd5dc],
        [0xf9a7bd, 0xbb1452, 0x77385e],
        [0x323862, 0x98a9ed, 0xffdda3],
        [0xda9617, 0xf05d24, 0x2437a0],
        [0x7bacdb, 0x155296, 0xedd691],
        [0x465829, 0x9ace3e, 0xd4e1a2],
    ];
    for (n, p) in pixels.make_mut_slice().iter_mut().enumerate() {
        let x = n % 320;
        let y = n / 320;
        let j = if i == 0 {
            if x + y > 400 {
                1
            } else if y > 200 {
                2
            } else {
                0
            }
        } else if (x as f32 - 160.0).hypot(y as f32 - 160.0) < 82.0 {
            2
        } else {
            usize::from((x + y) / (80 + i * 10) % 2 == 1)
        };
        let v = colors[i % colors.len()][j];
        *p = Rgba8Pixel::new((v >> 16) as u8, (v >> 8) as u8, v as u8, 255);
    }
    Image::from_rgba8(pixels)
}

fn raflar() -> ModelRc<Shelf> {
    let titles = [
        "Tekrar dinle",
        "Sana özel",
        "Yeni çıkanlar",
        "Türkiye’de popüler",
    ];
    let albums = [
        ("Belki Alışman Lazım", "Duman"),
        ("Sezen Aksu Söylüyor", "Sezen Aksu"),
        ("Ele Güne Karşı", "MFÖ"),
        ("Группа крови", "Кино"),
        ("Can Kırıkları", "Şebnem Ferah"),
        ("Dünya Yalan Söylüyor", "mor ve ötesi"),
        ("Gece yolu", "Çalıyor"),
        ("Teoman", "Teoman"),
        ("Her Şey Yolunda", "Athena"),
        ("Sabah kahvesi", "Çalma listesi"),
    ];
    model(
        titles
            .into_iter()
            .enumerate()
            .map(|(n, title)| Shelf {
                title: title.into(),
                items: model(
                    (0..48)
                        .map(|i| {
                            let j = (i + n) % albums.len();
                            let (t, a) = albums[j];
                            CardItem {
                                kind: if j == 6 { "local" } else { "album" }.into(),
                                id: (if j == 6 { 1 } else { j + 10 }).to_string().into(),
                                title: t.into(),
                                subtitle: a.into(),
                                art: kapak(j + 1),
                                ..Default::default()
                            }
                        })
                        .collect(),
                ),
            })
            .collect(),
    )
}

struct Sahne {
    ui: AppWindow,
    yuzey: Rc<Yuzey>,
    dizin: RefCell<Option<PathBuf>>,
    adet: Cell<usize>,
}

impl Sahne {
    fn calan(&self) {
        let app = self.ui.global::<AppState>();
        app.set_now(NowPlayingView {
            has_track: true,
            track_key: "ornek".into(),
            title: "Her Şeyi Yak".into(),
            artist: "Duman".into(),
            artist_id: "ornek-sanatci".into(),
            artists: model(vec![ArtistLink {
                name: "Duman".into(),
                id: "ornek-sanatci".into(),
            }]),
            liked: true,
            playing: true,
            shuffle: true,
            shuffle_mode: 1,
            volume: 0.64,
            duration_ms: 245_000,
            duration_text: "4:05".into(),
            ..Default::default()
        });
        app.set_position_ms(102_000);
        app.set_position_text("1:42".into());
        app.set_volume(0.64);
        app.set_cover(kapak(0));
        app.set_has_cover(true);
        let now = self.ui.global::<NowState>();
        now.set_context_title("Gece yolu çalınıyor".into());
        now.set_context_name("Gece yolu".into());
        self.ui
            .global::<Theme>()
            .set_cover_color(Color::from_rgb_u8(0xe9, 0x68, 0x36));
        now.set_lyrics_kind(1);
        now.set_lines(model(
            [
                "Önceki söz satırı burada",
                "Söylenen satır büyük ve parlak",
                "Sıradaki satır",
                "Ondan sonraki satır",
                "Uzun bir söz satırı ekrana sığmazsa ikinci satıra iner",
            ]
            .map(SharedString::from)
            .to_vec(),
        ));
        now.set_line_times(model(vec![96_000, 100_000, 105_000, 110_000, 115_000]));
        now.set_current(1);
        now.set_word_timed(true);
        now.set_beat(flowy_app::LyricBeat {
            first: 14,
            last: 14,
            start_ms: 100_000,
            end_ms: 105_000,
        });
    }
    fn liste(&self) {
        let d = self.ui.global::<DetailState>();
        d.set_kind("playlist".into());
        d.set_status(1);
        d.set_eyebrow("Çalma listesi".into());
        d.set_title("Gece yolu".into());
        d.set_meta("48 şarkı, 3 sa 12 dk".into());
        d.set_art(kapak(5));
        d.set_has_art(true);
        d.set_tint(Color::from_rgb_u8(0x98, 0xa9, 0xed));
        d.set_local(true);
        d.set_selectable(true);
        d.set_has_album(true);
        d.set_can_pin(true);
        d.set_pinned(true);
        d.set_source_active(true);
        d.set_dl_visible(true);
        d.set_tracks(model(
            (0..18)
                .map(|i| TrackRow {
                    key: format!("ornek{i}").into(),
                    number: (i + 1).to_string().into(),
                    title: [
                        "Her Şeyi Yak",
                        "Dönence",
                        "Ele Güne Karşı Yapayalnız",
                        "Группа крови",
                        "Geri Dön",
                        "夜に駆ける",
                        "Paramparça",
                        "Sil Baştan",
                    ][i % 8]
                        .into(),
                    artist: [
                        "Duman",
                        "Barış Manço",
                        "MFÖ",
                        "Кино",
                        "Sezen Aksu",
                        "YOASOBI",
                        "Teoman",
                        "Şebnem Ferah",
                    ][i % 8]
                        .into(),
                    album: "Örnek albüm".into(),
                    duration: "4:05".into(),
                    liked: i % 2 == 0,
                    art: kapak(i + 1),
                    ..Default::default()
                })
                .collect(),
        ));
        d.set_selected(model(vec![false; 18]));
        self.ui.global::<Pages>().set_playing_key("ornek0".into());
        self.ui.global::<AppState>().set_library(model(
            (0..12)
                .map(|i| SidebarItem {
                    id: format!("local:{i}").into(),
                    menu_id: i.to_string().into(),
                    kind: if i == 0 { "liked" } else { "playlist" }.into(),
                    title: [
                        "Beğenilenler",
                        "Gece yolu",
                        "Yolculuk",
                        "Rock",
                        "Sabah kahvesi",
                        "Halı saha",
                        "Yaz",
                        "Kış",
                    ][i % 8]
                        .into(),
                    subtitle: "Çalma listesi".into(),
                    art: kapak(i + 1),
                    pinned: i < 2,
                    ..Default::default()
                })
                .collect(),
        ));
        self.ui.global::<AppState>().set_library_pinned(2);
        self.ui.global::<AppState>().set_library_fixed(1);
        flowy_app::plakci::raf_tazele(&self.ui);
    }

    fn sayfa(&self, p: Page) {
        let app = self.ui.global::<AppState>();
        app.set_route_id(
            if p == Page::Playlist {
                "local:Gece yolu"
            } else {
                ""
            }
            .into(),
        );
        app.set_page(p);
    }

    fn boyut(&self, w: u32, h: u32) {
        self.yuzey
            .set_size(WindowSize::Physical(PhysicalSize::new(w, h)));
    }

    fn otur(&self) {
        for _ in 0..6 {
            std::thread::sleep(std::time::Duration::from_millis(12));
            update_timers_and_animations();
            // Yerleşim ve görünürlük olayları (kapak, sırt isteği) çizimle işler.
            let _ = self.ui.window().take_snapshot();
        }
    }

    fn var(&self, etiket: &str) -> bool {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label(etiket)
            .find_first()
            .is_some()
    }

    /// Aynı ad sayfada da olabilir: çubuk en son çizildiği için son eşleşme alınır.
    /// Denetimler pencerenin içinde ve verilen sırayla yan yana, üst üste binmeden durur.
    fn sigar(&self, etiketler: &[&str]) {
        let genislik = self.yuzey.size.get().width as f32;
        let mut son = 0.0_f32;
        for &etiket in etiketler {
            let e = ElementQuery::from_root(&self.ui)
                .match_descendants()
                .match_accessible_label(etiket)
                .find_all()
                .pop()
                .unwrap_or_else(|| panic!("denetim yok: {etiket}"));
            let (x, w) = (e.absolute_position().x, e.size().width);
            assert!(x >= son - 0.5, "{etiket} öncekiyle çakışıyor: {x} < {son}");
            son = x + w;
        }
        assert!(son <= genislik, "taşma: {son} > {genislik}");
    }

    fn bas(&self, etiket: &str) {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label(etiket)
            .find_first()
            .unwrap_or_else(|| panic!("denetim yok: {etiket}"))
            .invoke_accessible_default_action();
        self.otur();
    }

    fn kartlar(&self, n: usize) -> ModelRc<CardItem> {
        let adlar = [
            "Gece yolu",
            "Duman",
            "Can Kırıkları",
            "Yolculuk",
            "Rock",
            "Kış",
        ];
        let turler = ["local", "artist", "album", "local", "folder", "local"];
        model(
            (0..n)
                .map(|i| CardItem {
                    kind: turler[i % 6].into(),
                    id: i.to_string().into(),
                    title: adlar[i % 6].into(),
                    subtitle: if i % 6 == 1 {
                        "Sanatçı"
                    } else {
                        "Çalma listesi • 48 şarkı"
                    }
                    .into(),
                    round: i % 6 == 1,
                    pinned: i < 2,
                    art: if i % 6 == 4 {
                        Image::default()
                    } else {
                        kapak(i + 1)
                    },
                    ..Default::default()
                })
                .collect(),
        )
    }

    fn cek(&self, ad: &str, w: u32, h: u32) {
        self.boyut(w, h);
        self.otur();
        self.adet.set(self.adet.get() + 1);
        let px = self.ui.window().take_snapshot().expect("görüntü");
        assert_eq!((px.width(), px.height()), (w, h), "{ad}");
        let ilk = px.as_slice()[0];
        assert!(px.as_slice().iter().any(|p| *p != ilk), "{ad}: boş görüntü");
        if let Some(d) = self.dizin.borrow().as_ref() {
            image::RgbaImage::from_raw(w, h, px.as_bytes().to_vec())
                .expect("görüntü")
                .save(d.join(format!("{ad}.png")))
                .expect("png");
        }
    }
}

fn klasor(degisken: &str) -> Option<PathBuf> {
    let d = std::env::var_os(degisken).map(PathBuf::from)?;
    std::fs::create_dir_all(&d).expect("dizin");
    std::fs::write(
        d.join("ORNEK-VERI.txt"),
        "Bu klasördeki görüntülerin bütün verisi örnektir: adlar, sayılar, sözler ve kapaklar.\n",
    )
    .expect("etiket");
    Some(d)
}

#[test]
fn flowfy_shots() {
    let yuzey = Rc::new(OnceCell::new());
    slint::platform::set_platform(Box::new(Zemin(yuzey.clone()))).expect("platform");
    let ui = AppWindow::new().expect("pencere");
    slint::select_bundled_translation("tr").expect("Türkçe");
    flowy_app::plakci::eszamanli(true);
    flowy_app::plakci::wire(&ui);
    flowy_app::flowfy::onizle(&ui);
    assert_eq!(ui.global::<LayoutSlots>().get_gezinme(), 7);
    ui.global::<Settings>().set_motion_level(0);
    ui.global::<Settings>().set_titlebar(true);
    ui.global::<UpdateState>().set_banner(false);
    ui.global::<AppState>().set_core_ready(true);
    ui.show().expect("göster");
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let dizin = RefCell::new(klasor("FLOWY_FLOWFY_DIR"));
    let s = Sahne {
        yuzey: yuzey.get().expect("yüzey").clone(),
        ui,
        dizin,
        adet: Cell::new(0),
    };
    let ev = s.ui.global::<HomeState>();
    ev.set_status(1);
    ev.set_shelves(raflar());
    let now = s.ui.global::<NowState>();
    now.on_lyric_prefix(flowy_app::pages::controller::lyric_prefix);
    now.on_lyric_slice(flowy_app::pages::controller::lyric_slice);
    now.set_related(model(
        (0..6)
            .map(|i| RelatedItem {
                title: "Benzer şarkı".into(),
                artist: "Örnek sanatçı".into(),
                art: kapak(i + 2),
                ..Default::default()
            })
            .collect(),
    ));
    let pages = s.ui.global::<Pages>();
    pages.set_playing_card_kind("local".into());
    pages.set_playing_card_id("1".into());
    let kitap = s.ui.global::<LibraryState>();
    kitap.set_items(s.kartlar(24));
    kitap.set_status(1);
    kitap.set_liked_count(12);
    kitap.on_sidebar_matches(|_, _, _| true);
    s.ui.global::<AudioState>().set_speed_text("1,0×".into());
    s.calan();
    s.liste();

    masaustu(&s);
    telefon(&s);

    // Tema değişince açık raf ve kutular geride kalmaz.
    let f = s.ui.global::<Flowfy>();
    f.set_raf(1);
    f.set_logo(true);
    s.ui.global::<Phone>().set_enabled(false);
    s.ui.global::<Phone>().set_active(false);
    s.otur();
    s.ui.global::<Theme>().set_kind(0);
    s.otur();
    assert_eq!(f.get_raf(), -1);
    assert!(!f.get_logo());
    println!("{} başsız Flowfy görüntüsü", s.adet.get());

    *s.dizin.borrow_mut() = klasor("FLOWY_SIMSIYAH_DIR");
    s.ui.global::<Theme>().set_siyah(true);
    simsiyah(&s);
}

/// Flowfy'nin ardından aynı sahneler Simsiyah'ta: yerleşim Klasik, yüzeyler siyah.
fn simsiyah(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    let now = s.ui.global::<NowState>();
    let phone = s.ui.global::<Phone>();
    let sesler = s.ui.global::<AudioState>();
    let ss = s.ui.global::<SettingsState>();
    ayar.set_titlebar(true);
    ss.set_theme_picker(true);
    ss.set_category(0);
    s.calan();
    s.liste();
    app.set_panel_open(false);
    s.sayfa(Page::Home);
    for (w, h) in [(640, 680), (900, 800), (1280, 800), (1920, 1080)] {
        s.cek(&format!("masa-ana-{w}"), w, h);
    }
    s.sayfa(Page::Playlist);
    for w in [640, 1280] {
        s.cek(&format!("masa-liste-{w}"), w, 800);
    }
    app.set_panel_open(true);
    s.cek("masa-liste-panel", 1280, 800);
    app.set_panel_open(false);
    menu(s, 700.0, 300.0);
    s.cek("masa-menu", 1280, 800);
    s.ui.global::<MenuState>().set_open(false);
    now.set_chords_enabled(true);
    s.sayfa(Page::NowPlaying);
    s.cek("masa-calan", 1280, 800);
    now.set_panel_tab(1);
    sesler.set_tune_open(true);
    s.cek("masa-akor", 1280, 800);
    sesler.set_tune_open(false);
    now.set_panel_tab(0);
    now.set_fullscreen(true);
    s.cek("masa-soz-tam", 1280, 800);
    now.set_fullscreen(false);
    arama(s);
    s.sayfa(Page::Search);
    s.cek("masa-arama", 1280, 800);
    s.ui.global::<SearchState>().set_status(0);
    for (p, ad) in [
        (Page::Search, "ara"),
        (Page::Library, "kitaplik"),
        (Page::Artist, "sanatci"),
        (Page::Statistics, "istatistik"),
        (Page::Settings, "ayarlar"),
    ] {
        s.sayfa(p);
        s.cek(&format!("masa-{ad}"), 1280, 800);
    }
    // Açılır liste siyah zeminde, çizgili açılır.
    s.bas("Dil");
    s.cek("masa-ayar-dil", 1280, 800);
    s.sayfa(Page::Home);
    s.otur();

    phone.set_enabled(true);
    phone.set_active(true);
    ayar.set_titlebar(false);
    for (w, h) in [(360, 780), (390, 844), (800, 360)] {
        phone.set_landscape(w > h);
        phone.set_now_open(false);
        for (p, ad) in [
            (Page::Home, "ana"),
            (Page::Playlist, "liste"),
            (Page::Search, "ara"),
            (Page::Library, "kitaplik"),
            (Page::Settings, "ayarlar"),
        ] {
            s.sayfa(p);
            s.cek(&format!("tel-{ad}-{w}"), w, h);
        }
        phone.set_now_open(true);
        s.cek(&format!("tel-calan-{w}"), w, h);
        now.set_fullscreen(true);
        s.cek(&format!("tel-sozler-{w}"), w, h);
        now.set_fullscreen(false);
        sesler.set_tune_open(true);
        s.cek(&format!("tel-hiz-{w}"), w, h);
        sesler.set_tune_open(false);
        phone.set_now_open(false);
    }
    phone.set_landscape(false);
    s.sayfa(Page::Playlist);
    menu(s, 0.0, 0.0);
    s.cek("tel-menu", 390, 844);
    s.ui.global::<MenuState>().set_open(false);
}

fn masaustu(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    let ev = s.ui.global::<HomeState>();
    let now = s.ui.global::<NowState>();
    let pages = s.ui.global::<Pages>();
    app.set_panel_open(true);
    s.sayfa(Page::Home);
    for (w, h) in [
        (640, 680),
        (900, 800),
        (1280, 800),
        (1920, 1080),
        (1280, 640),
    ] {
        s.cek(&format!("masa-ana-{w}x{h}"), w, h);
        for ad in ["Şarkı konumu", "Duraklat", "Ana sayfa", "Ayarlar"] {
            assert!(s.var(ad), "{w}x{h}: denetim yok: {ad}");
        }
    }
    s.boyut(640, 680);
    s.otur();
    s.sigar(&["Önceki", "Duraklat", "Sonraki"]);
    ayar.set_text_scale(1.2);
    s.cek("masa-ana-120", 1280, 800);
    s.cek("masa-ana-640-120", 640, 680);
    s.sigar(&["Önceki", "Duraklat", "Sonraki"]);
    ayar.set_text_scale(1.0);

    let mut uzun = app.get_now();
    uzun.title =
        "Sabah Işığında Uzun Bir Yol ve Sonra Deniz Kenarına Doğru Yürüdüğümüz O Gün".into();
    uzun.artist = "Büyük Ev Ablukada ve Uzun Adlı Bir Topluluk".into();
    uzun.track_key = "uzun".into();
    app.set_now(uzun);
    s.cek("masa-uzun-ad", 1280, 800);
    app.set_has_cover(false);
    app.set_cover(Image::default());
    s.cek("masa-kapaksiz", 1280, 800);
    s.calan();
    s.ui.global::<Theme>()
        .set_cover_color(Color::from_rgb_u8(0xff, 0xf3, 0xde));
    s.cek("masa-parlak", 1280, 800);
    s.calan();
    pages.set_offline(true);
    s.cek("masa-cevrimdisi", 1280, 800);
    pages.set_offline(false);
    app.set_now(NowPlayingView::default());
    s.cek("masa-sarkisiz", 1280, 800);
    assert!(
        !s.var("Yeniden dene"),
        "raflar yüklüyken yeniden deneme yok"
    );
    s.calan();
    for (durum, ad) in [(0, "yukleniyor"), (2, "hata"), (3, "bos"), (4, "secici")] {
        ev.set_status(durum);
        ev.set_message(
            if durum == 2 {
                "Örnek bağlantı hatası"
            } else {
                ""
            }
            .into(),
        );
        s.cek(&format!("masa-{ad}"), 1280, 800);
        if durum == 2 {
            assert!(
                s.var("Yeniden dene"),
                "parça yüklüyken yeniden deneme erişilir"
            );
        }
    }
    ev.set_status(1);

    s.sayfa(Page::Playlist);
    for w in [640, 900, 1280, 1920] {
        s.cek(&format!("masa-liste-{w}"), w, 800);
        assert!(s.var("Dönence, Barış Manço"), "listede şarkı satırı yok");
    }
    let d = s.ui.global::<DetailState>();
    d.set_title("Sabah Işığında Uzun Bir Yol ve Deniz Kenarı Şarkıları".into());
    s.cek("masa-liste-uzun", 1280, 800);
    d.set_has_art(false);
    d.set_art(Image::default());
    d.set_tint(Color::from_argb_u8(0, 0, 0, 0));
    s.cek("masa-liste-kapaksiz", 1280, 800);
    s.liste();
    d.set_tint(Color::from_rgb_u8(0xff, 0xf3, 0xde));
    s.cek("masa-liste-parlak", 1280, 800);
    s.liste();
    d.set_tracks(model(Vec::new()));
    s.cek("masa-liste-bos", 1280, 800);
    d.set_status(0);
    s.cek("masa-liste-yukleniyor", 1280, 800);
    d.set_status(2);
    d.set_message("Örnek bağlantı hatası".into());
    s.cek("masa-liste-hata", 1280, 800);
    assert!(s.var("Yeniden dene"));
    s.liste();

    s.sayfa(Page::NowPlaying);
    s.cek("masa-soz", 1280, 800);
    now.set_lyrics_kind(2);
    now.set_plain_lines(model(vec!["Zamansız sözler".into(), "İkinci satır".into()]));
    s.cek("masa-soz-zamansiz", 1280, 800);
    now.set_lyrics_kind(1);
    now.set_chords_enabled(true);
    now.set_panel_tab(1);
    s.cek("masa-akor", 1280, 800);
    now.set_panel_tab(0);
    now.set_chords_enabled(false);
    now.set_fullscreen(true);
    s.cek("masa-soz-tam", 1280, 800);
    now.set_fullscreen(false);

    arama(s);
    s.sayfa(Page::Search);
    s.cek("masa-arama", 1280, 800);
    s.ui.global::<SearchState>().set_status(0);
    s.cek("masa-arama-bos", 1280, 800);
    for (p, ad) in [
        (Page::Library, "kitaplik"),
        (Page::Artist, "sanatci"),
        (Page::Statistics, "istatistik"),
        (Page::Settings, "ayarlar"),
    ] {
        s.sayfa(p);
        s.cek(&format!("masa-{ad}"), 1280, 800);
    }
    s.sayfa(Page::Playlist);
    menu(s, 700.0, 300.0);
    s.cek("masa-menu", 1280, 800);
    s.ui.global::<MenuState>().set_open(false);
}

fn arama(s: &Sahne) {
    let a = s.ui.global::<SearchState>();
    a.set_result_query("duman".into());
    a.set_recent(model(vec!["duman".into(), "sezen aksu".into()]));
    a.set_tracks(s.ui.global::<DetailState>().get_tracks());
    a.set_artists(s.kartlar(8));
    a.set_albums(s.kartlar(8));
    a.set_playlists(s.kartlar(8));
    a.set_tab_counts(model(vec![18, 8, 8, 8]));
    a.set_tab(5);
    a.set_status(2);
}

fn menu(s: &Sahne, x: f32, y: f32) {
    let m = s.ui.global::<MenuState>();
    m.set_title("Dönence".into());
    m.set_subtitle("Barış Manço • Sözüm Meclisten Dışarı".into());
    m.set_art(kapak(2));
    m.set_icons(true);
    m.set_entries(model(
        [
            ("Listeye ekle", "plus", 0, true),
            ("Beğenilenlere ekle", "heart", 0, false),
            ("Kuyruğa ekle", "list-plus", 1, false),
            ("İndir", "download", 1, false),
            ("Sanatçıya git", "user-round", 2, false),
            ("Paylaş", "share-2", 2, true),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (ad, simge, grup, alt))| MenuEntry {
            label: ad.into(),
            action: i as i32,
            enabled: true,
            icon: simge.into(),
            group: grup,
            submenu: alt,
            ..Default::default()
        })
        .collect(),
    ));
    m.set_x(x);
    m.set_y(y);
    m.set_open(true);
}

fn telefon(s: &Sahne) {
    let phone = s.ui.global::<Phone>();
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    let ev = s.ui.global::<HomeState>();
    let now = s.ui.global::<NowState>();
    let pages = s.ui.global::<Pages>();
    phone.set_enabled(true);
    phone.set_active(true);
    ayar.set_titlebar(false);
    s.calan();
    s.liste();
    now.set_chords_enabled(true);
    for (w, h) in [(360, 780), (390, 844), (430, 900), (800, 360)] {
        phone.set_landscape(w > h);
        phone.set_now_open(false);
        s.sayfa(Page::Home);
        s.cek(&format!("tel-ana-{w}"), w, h);
        for ad in ["Ana sayfa", "Ara", "Kütüphane", "Oluştur", "Ayarlar"] {
            assert!(s.var(ad), "{w}: denetim yok: {ad}");
        }
        phone.set_now_open(true);
        s.cek(&format!("tel-calan-{w}"), w, h);
        assert!(s.var("Hız ve ton"), "{w}: hız düğmesi yok");
        now.set_fullscreen(true);
        s.cek(&format!("tel-sozler-{w}"), w, h);
        s.ui.global::<AudioState>().set_tune_open(true);
        s.cek(&format!("tel-hiz-{w}"), w, h);
        s.ui.global::<AudioState>().set_tune_open(false);
        now.set_panel_tab(1);
        s.cek(&format!("tel-akor-{w}"), w, h);
        now.set_panel_tab(0);
        now.set_fullscreen(false);
        phone.set_now_open(false);
        s.sayfa(Page::Playlist);
        s.cek(&format!("tel-liste-{w}"), w, h);
        s.sayfa(Page::Library);
        s.cek(&format!("tel-kitaplik-{w}"), w, h);
        arama(s);
        s.ui.global::<SearchState>().set_tab(0);
        s.sayfa(Page::Search);
        s.cek(&format!("tel-arama-sonuc-{w}"), w, h);
        s.ui.global::<SearchState>().set_status(0);
        s.cek(&format!("tel-ara-{w}"), w, h);
    }
    phone.set_landscape(false);

    // Listenin ⋯ sayfası: arama, sıralama ve düzenleme buradadır.
    s.sayfa(Page::Playlist);
    s.boyut(390, 844);
    s.otur();
    s.bas("Diğer seçenekler");
    let sayfa = s.ui.global::<OptionSheet>();
    assert_eq!(sayfa.get_owner(), "flowfy-list");
    s.cek("tel-liste-secenek", 390, 844);
    sayfa.invoke_pick(0);
    s.otur();
    assert!(s.ui.global::<DetailState>().get_filter_open());
    s.cek("tel-liste-arama", 390, 844);
    s.ui.global::<DetailState>().set_filter_open(false);
    s.ui.global::<DetailState>().set_editing(true);
    s.cek("tel-liste-duzenle", 390, 844);
    s.ui.global::<DetailState>().set_editing(false);
    menu(s, 0.0, 0.0);
    s.cek("tel-menu", 390, 844);
    s.ui.global::<MenuState>().set_open(false);

    // 120 % yazı.
    ayar.set_text_scale(1.2);
    for (p, ad) in [
        (Page::Home, "ana"),
        (Page::Playlist, "liste"),
        (Page::Library, "kitaplik"),
        (Page::Search, "ara"),
        (Page::Settings, "ayarlar"),
    ] {
        s.sayfa(p);
        s.cek(&format!("tel-{ad}-120"), 360, 780);
    }
    phone.set_now_open(true);
    s.cek("tel-calan-120", 360, 780);
    now.set_fullscreen(true);
    s.cek("tel-sozler-120", 360, 780);
    now.set_fullscreen(false);
    phone.set_landscape(true);
    s.cek("tel-calan-yatay-120", 800, 360);
    phone.set_landscape(false);
    ayar.set_text_scale(1.0);

    // Durumlar.
    pages.set_offline(true);
    s.cek("tel-calan-cevrimdisi", 390, 844);
    assert!(s.var("Çevrimdışı"), "çalan sayfasında bağlantı uyarısı yok");
    pages.set_offline(false);
    app.set_has_cover(false);
    app.set_cover(Image::default());
    s.cek("tel-calan-kapaksiz", 390, 844);
    s.calan();
    // Belli bir bölüm için açılan Ayarlar listede değil o bölümde başlar; sonraki açılış listedir.
    let ayar = s.ui.global::<SettingsState>();
    phone.set_now_open(false);
    s.sayfa(Page::Library);
    ayar.invoke_aim(10);
    s.sayfa(Page::Settings);
    assert_eq!((ayar.get_phone_section(), ayar.get_category()), (10, 10));
    s.cek("tel-ayar-baglantilar", 390, 844);
    ayar.invoke_aim(14);
    s.otur();
    assert_eq!(ayar.get_phone_section(), 14);
    s.sayfa(Page::Library);
    s.sayfa(Page::Settings);
    assert_eq!(ayar.get_phone_section(), -1);
    // Tema çipleri dar ekranda ve büyük yazıda pencerenin içinde kalır.
    ayar.set_theme_picker(true);
    ayar.invoke_aim(0);
    s.otur();
    for olcek in [1.0, 1.2] {
        s.ui.global::<Settings>().set_text_scale(olcek);
        s.cek(&format!("tel-ayar-tema-{olcek}"), 360, 780);
        for ad in ["Plakçı", "Klasik", "Sinema", "Hi-Fi", "Simsiyah", "Flowfy"] {
            s.sigar(&[ad]);
        }
    }
    s.ui.global::<Settings>().set_text_scale(1.0);
    s.sayfa(Page::Home);
    phone.set_now_open(true);
    s.calan();
    s.ui.global::<Theme>()
        .set_cover_color(Color::from_rgb_u8(0xff, 0xf3, 0xde));
    s.cek("tel-calan-parlak", 390, 844);
    s.calan();
    let mut uzun = app.get_now();
    uzun.title =
        "Sabah Işığında Uzun Bir Yol ve Sonra Deniz Kenarına Doğru Yürüdüğümüz O Gün".into();
    uzun.artist = "Büyük Ev Ablukada ve Uzun Adlı Bir Topluluk".into();
    uzun.track_key = "uzun".into();
    app.set_now(uzun);
    s.cek("tel-calan-uzun", 360, 780);
    phone.set_now_open(false);
    s.ui.global::<DetailState>()
        .set_title("Sabah Işığında Uzun Bir Yol ve Deniz Kenarı Şarkıları".into());
    s.sayfa(Page::Playlist);
    s.cek("tel-liste-uzun", 360, 780);
    s.liste();
    phone.set_now_open(true);
    s.calan();
    now.set_lyrics_kind(2);
    now.set_plain_lines(model(vec!["Zamansız sözler".into(), "İkinci satır".into()]));
    now.set_fullscreen(true);
    s.cek("tel-sozler-zamansiz", 390, 844);
    now.set_fullscreen(false);
    s.calan();
    phone.set_now_open(false);
    s.sayfa(Page::Home);
    for (durum, ad) in [(0, "yukleniyor"), (2, "hata"), (3, "bos"), (4, "secici")] {
        ev.set_status(durum);
        ev.set_message(
            if durum == 2 {
                "Örnek bağlantı hatası"
            } else {
                ""
            }
            .into(),
        );
        s.cek(&format!("tel-{ad}"), 390, 844);
        if durum == 2 {
            assert!(s.var("Yeniden dene"));
        }
    }
    ev.set_status(1);
    s.ui.global::<DetailState>().set_tracks(model(Vec::new()));
    s.sayfa(Page::Playlist);
    s.cek("tel-liste-bos", 390, 844);
    s.liste();
    app.set_now(NowPlayingView::default());
    s.sayfa(Page::Home);
    s.cek("tel-sarkisiz", 390, 844);
    s.calan();
}
