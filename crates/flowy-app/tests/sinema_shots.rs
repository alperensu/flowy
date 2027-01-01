//! Sinema düzenleri, Skia yazılım yüzeyinde ve yalnız örnek verilerle.
#![cfg(windows)]

use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use flowy_app::{
    AppState, AppWindow, ArtistLink, CardItem, DetailState, HomeState, LayoutSlots, NowPlayingView,
    NowState, Page, Pages, Phone, QueueItem, Settings, SettingsState, Shelf, SidebarItem, Sinema,
    TrackRow, UpdateState,
};
use i_slint_backend_testing::ElementQuery;
use i_slint_renderer_skia::{SkiaRenderer, SkiaSharedContext};
use slint::platform::{
    Platform, PlatformError, Renderer, WindowAdapter, WindowEvent, update_timers_and_animations,
};
use slint::{
    ComponentHandle, Image, ModelRc, PhysicalSize, Rgba8Pixel, SharedPixelBuffer, SharedString,
    VecModel, Window, WindowSize,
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
                    (0..18)
                        .map(|i| {
                            let j = (i + n) % albums.len();
                            let (t, a) = albums[j];
                            CardItem {
                                kind: if j == 5 { "local" } else { "album" }.into(),
                                id: j.to_string().into(),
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
    dizin: Option<PathBuf>,
    adet: Cell<usize>,
}

impl Sahne {
    fn calan(&self) {
        let app = self.ui.global::<AppState>();
        app.set_now(NowPlayingView {
            has_track: true,
            track_key: "ornek".into(),
            title: "Dönence".into(),
            artist: "Barış Manço".into(),
            artist_id: "ornek-sanatci".into(),
            artists: model(vec![ArtistLink {
                name: "Barış Manço".into(),
                id: "ornek-sanatci".into(),
            }]),
            liked: true,
            playing: true,
            shuffle: true,
            shuffle_mode: 1,
            volume: 0.6,
            duration_ms: 318_000,
            duration_text: "5:18".into(),
            ..Default::default()
        });
        app.set_position_ms(102_000);
        app.set_position_text("1:42".into());
        app.set_volume(0.6);
        app.set_cover(kapak(0));
        app.set_has_cover(true);
        let now = self.ui.global::<NowState>();
        now.set_context_title("Gece yolu".into());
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

    fn bas(&self, etiket: &str) {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label(etiket)
            .find_first()
            .unwrap_or_else(|| panic!("denetim yok: {etiket}"))
            .invoke_accessible_default_action();
        self.otur();
    }

    /// Oynatma çubuğunun küçük işleri: süreye basınca tür değişir, tekerlek sesi ayarlar.
    fn cubuk(&self) {
        let sure = Rc::new(Cell::new(0));
        let yaz = sure.clone();
        self.ui
            .global::<SettingsState>()
            .on_set_time_mode(move |m| yaz.set(m));
        self.bas("Toplam süreyi göster");
        assert_eq!(sure.get(), 1);
        let ses = Rc::new(Cell::new(0.0));
        let yaz = ses.clone();
        self.ui
            .global::<AppState>()
            .on_set_volume(move |v| yaz.set(v));
        let surgu = ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label("Ses")
            .find_first()
            .expect("ses sürgüsü");
        let (p, z) = (surgu.absolute_position(), surgu.size());
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(p.x + z.width / 2.0, p.y + z.height / 2.0),
                delta_x: 0.0,
                delta_y: 60.0,
            });
        self.otur();
        assert!((ses.get() - 0.65).abs() < 1e-4, "ses {}", ses.get());
        self.ui.window().dispatch_event(WindowEvent::PointerExited);
    }

    fn cek(&self, ad: &str, w: u32, h: u32) {
        self.boyut(w, h);
        self.otur();
        self.adet.set(self.adet.get() + 1);
        let px = self.ui.window().take_snapshot().expect("görüntü");
        assert_eq!((px.width(), px.height()), (w, h), "{ad}");
        let ilk = px.as_slice()[0];
        assert!(px.as_slice().iter().any(|p| *p != ilk), "{ad}: boş görüntü");
        if let Some(d) = &self.dizin {
            image::RgbaImage::from_raw(w, h, px.as_bytes().to_vec())
                .expect("görüntü")
                .save(d.join(format!("{ad}.png")))
                .expect("png");
        }
    }
}

#[test]
fn sinema_shots() {
    let yuzey = Rc::new(OnceCell::new());
    slint::platform::set_platform(Box::new(Zemin(yuzey.clone()))).expect("platform");
    let ui = AppWindow::new().expect("pencere");
    slint::select_bundled_translation("tr").expect("Türkçe");
    flowy_app::plakci::eszamanli(true);
    flowy_app::plakci::wire(&ui);
    flowy_app::sinema::onizle(&ui);
    assert_eq!(ui.global::<LayoutSlots>().get_ana_govde(), 2);
    let ayar = ui.clone_strong();
    let ayar = ayar.global::<Settings>();
    ayar.set_motion_level(0);
    ayar.set_titlebar(true);
    ui.global::<UpdateState>().set_banner(false);
    ui.global::<AppState>().set_core_ready(true);
    ui.show().expect("göster");
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let dizin = std::env::var_os("FLOWY_SINEMA_DIR").map(PathBuf::from);
    if let Some(d) = &dizin {
        std::fs::create_dir_all(d).expect("dizin");
        std::fs::write(
            d.join("ORNEK-VERI.txt"),
            "Bu klasördeki görüntülerin bütün verisi örnektir: adlar, sayılar, sözler ve kapaklar.\n",
        )
        .expect("etiket");
    }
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
    let pages = s.ui.global::<Pages>();
    pages.set_playing_card_kind("local".into());
    pages.set_playing_card_id("5".into());
    s.calan();
    s.sayfa(Page::Home);
    s.cek("masa-ana", 1280, 800);
    for label in [
        "Şarkı konumu",
        "Duraklat",
        "Kütüphane",
        "Tekrar dinle",
        "Sana özel",
        "Şarkı seçenekleri",
    ] {
        assert!(s.var(label), "denetim yok: {label}");
    }
    s.cubuk();
    s.bas("Sana özel");
    assert_eq!(s.ui.global::<Sinema>().get_raf(), 1);
    s.bas("Tekrar dinle");
    s.cek("masa-ana-640", 640, 680);
    s.cek("masa-ana-900", 900, 800);
    s.cek("masa-ana-1920", 1920, 1080);
    s.cek("masa-ana-kisa", 1280, 680);
    s.ui.global::<Settings>().set_text_scale(1.2);
    s.cek("masa-ana-120", 1280, 800);
    s.ui.global::<Settings>().set_text_scale(1.0);
    now.set_lyrics_kind(3);
    s.cek("masa-ana-sozsuz", 1280, 800);
    let app = s.ui.global::<AppState>();
    let mut uzun = app.get_now();
    uzun.title =
        "Sabah Işığında Uzun Bir Yol ve Sonra Deniz Kenarına Doğru Yürüdüğümüz O Gün".into();
    uzun.artist = "Büyük Ev Ablukada".into();
    uzun.track_key = "uzun".into();
    app.set_now(uzun);
    s.cek("masa-uzun-ad", 1280, 800);
    app.set_has_cover(false);
    s.cek("masa-kapaksiz", 1280, 800);
    for (ad, rgb) in [
        ("parlak", [255, 255, 255]),
        ("siyah", [0, 0, 0]),
        ("doygun", [0, 255, 0]),
    ] {
        let mut px = SharedPixelBuffer::<Rgba8Pixel>::new(128, 128);
        px.make_mut_slice()
            .fill(Rgba8Pixel::new(rgb[0], rgb[1], rgb[2], 255));
        app.set_cover(Image::from_rgba8(px));
        app.set_has_cover(true);
        s.cek(&format!("masa-ana-{ad}"), 1280, 800);
    }
    s.calan();
    // Kişinin kendi resmi: şarkı kapağının yerine zemini doldurur, yazılar okunur kalır.
    let mut px = SharedPixelBuffer::<Rgba8Pixel>::new(1200, 800);
    for (i, p) in px.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i % 1200, i / 1200);
        let parlak = if (x / 60 + y / 60) % 2 == 0 { 255 } else { 150 };
        *p = Rgba8Pixel::new(parlak, (x * 255 / 1200) as u8, (y * 255 / 800) as u8, 255);
    }
    s.ui.global::<Sinema>()
        .set_user_background(Image::from_rgba8(px));
    s.cek("masa-kendi-resmin", 1280, 800);
    let phone = s.ui.global::<flowy_app::Phone>();
    phone.set_enabled(true);
    phone.set_active(true);
    s.cek("telefon-kendi-resmin", 390, 844);
    phone.set_enabled(false);
    phone.set_active(false);
    s.ui.global::<Sinema>()
        .set_user_background(Image::default());
    pages.set_offline(true);
    s.cek("masa-cevrimdisi", 1280, 800);
    pages.set_offline(false);
    ev.set_shelves(model(Vec::new()));
    ev.set_status(2);
    ev.set_message("Örnek bağlantı hatası".into());
    s.cek("masa-hata", 1280, 800);
    assert!(s.var("Yeniden dene"));
    ev.set_status(0);
    ev.set_message("".into());
    s.ui.global::<Sinema>().set_bekliyor(true);
    app.set_has_cover(false);
    s.cek("masa-yukleniyor", 1280, 800);
    s.ui.global::<Sinema>().set_bekliyor(false);
    app.set_now(NowPlayingView::default());
    ev.set_status(4);
    s.cek("masa-bos", 1280, 800);
    // Raflar yüklü ama çalan şarkı yok: hata olmadığı için yeniden deneme önerilmez.
    ev.set_status(1);
    ev.set_shelves(raflar());
    s.cek("masa-duran", 1280, 800);
    assert!(!s.var("Yeniden dene"));
    assert!(s.var("Şarkı ara"));
    s.calan();
    app.set_queue(model(
        (0..3)
            .map(|i| QueueItem {
                title: ["Geri Dön", "Paramparça", "Sil Baştan"][i].into(),
                artist: ["Sezen Aksu", "Teoman", "Şebnem Ferah"][i].into(),
                art: kapak(i + 2),
                ..Default::default()
            })
            .collect(),
    ));
    now.set_offset_ready(true);
    s.sayfa(Page::NowPlaying);
    s.cek("masa-calan", 1280, 800);
    assert!(s.var("Söz kartı"));
    assert!(s.var("Tam ekran sözler"));
    now.set_lyrics_kind(2);
    now.set_lines(model(Vec::new()));
    now.set_plain_lines(model(
        ["Örnek düz söz", "İkinci satır", "Üçüncü satır"]
            .map(SharedString::from)
            .to_vec(),
    ));
    s.cek("masa-duz-soz", 1280, 800);
    s.calan();
    s.liste();
    s.sayfa(Page::Playlist);
    s.cek("masa-liste", 1280, 800);
    s.bas("Kitaplığı aç");
    s.cek("masa-ray", 1280, 800);
    s.bas("Kitaplığı kapat");
    s.cek("masa-liste-900", 900, 800);
    s.cek("masa-liste-640", 640, 680);
    let phone = s.ui.global::<Phone>();
    phone.set_enabled(true);
    phone.set_active(true);
    s.ui.global::<Settings>().set_titlebar(false);
    for (w, h) in [(360, 780), (390, 844), (430, 920), (844, 390)] {
        phone.set_landscape(w > h);
        s.sayfa(Page::Home);
        s.cek(&format!("tel-ana-{w}"), w, h);
        phone.set_now_open(true);
        s.cek(&format!("tel-calan-{w}"), w, h);
        if w == 390 {
            s.bas("Tüm sözler ve sanatçı");
            s.cek("tel-tum-sozler", w, h);
            s.bas("Kapat");
            assert!(!s.ui.global::<Sinema>().get_detay());
        }
        phone.set_now_open(false);
        s.sayfa(Page::Playlist);
        s.cek(&format!("tel-liste-{w}"), w, h);
    }
    println!("{} örnek görüntü", s.adet.get());
}
