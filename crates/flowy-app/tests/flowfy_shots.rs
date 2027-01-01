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
use i_slint_backend_testing::{ElementHandle, ElementQuery};
use i_slint_renderer_skia::{SkiaRenderer, SkiaSharedContext};
use slint::platform::{
    Key, Platform, PlatformError, PointerEventButton, Renderer, WindowAdapter, WindowEvent,
    update_timers_and_animations,
};
use slint::{
    Color, ComponentHandle, Image, LogicalPosition, ModelRc, PhysicalSize, SharedString, VecModel,
    Window, WindowSize,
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

/// Taslaklardaki örnek kapaklar (bu proje için çizilmiş düz renkli şekiller), satır başına bir SVG.
fn kapak(i: usize) -> Image {
    let govde = include_str!("ornek/kapaklar.txt")
        .lines()
        .nth(i % 16)
        .expect("örnek kapak");
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="400" viewBox="0 0 100 100">{govde}</svg>"#
    );
    Image::load_from_svg_data(svg.as_bytes()).expect("örnek kapak")
}

/// Ad, sanatçı, albüm, süre, kapak, beğeni, eklenme: taslaklardaki örnek şarkılar.
type Parca = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    usize,
    bool,
    &'static str,
);
const SARKILAR: [Parca; 12] = [
    (
        "Her Şeyi Yak",
        "Duman",
        "Belki Alışman Lazım",
        "4:05",
        0,
        true,
        "3 gün önce",
    ),
    (
        "Dönence",
        "Barış Manço",
        "Sözüm Meclisten Dışarı",
        "5:18",
        1,
        false,
        "3 gün önce",
    ),
    (
        "Ele Güne Karşı Yapayalnız (Canlı, Harbiye Açıkhava Konseri, 2013)",
        "MFÖ",
        "Ele Güne Karşı",
        "3:52",
        2,
        true,
        "1 hafta önce",
    ),
    (
        "Группа крови",
        "Кино",
        "Группа крови",
        "4:46",
        4,
        false,
        "2 hafta önce",
    ),
    (
        "Geri Dön",
        "Sezen Aksu",
        "Sezen Aksu Söylüyor",
        "4:21",
        3,
        false,
        "12 Ara 2026",
    ),
    (
        "夜に駆ける",
        "YOASOBI",
        "THE BOOK",
        "4:21",
        10,
        true,
        "12 Ara 2026",
    ),
    (
        "Paramparça",
        "Teoman",
        "Teoman",
        "4:32",
        6,
        false,
        "4 Ara 2026",
    ),
    (
        "Sil Baştan",
        "Şebnem Ferah",
        "Can Kırıkları",
        "4:49",
        7,
        true,
        "28 Kas 2026",
    ),
    (
        "Cambaz",
        "mor ve ötesi",
        "Dünya Yalan Söylüyor",
        "4:12",
        11,
        false,
        "20 Kas 2026",
    ),
    (
        "Arsız Gönül",
        "Athena",
        "Her Şey Yolunda",
        "3:46",
        12,
        false,
        "9 Kas 2026",
    ),
    (
        "Bir Derdim Var",
        "mor ve ötesi",
        "Dünya Yalan Söylüyor",
        "3:58",
        11,
        false,
        "9 Kas 2026",
    ),
    (
        "Senden Daha Güzel",
        "Duman",
        "Seni Kendime Sakladım",
        "3:41",
        5,
        true,
        "9 Kas 2026",
    ),
];

/// Ad, alt yazı, tür, kapak: taslaklardaki örnek kitaplık.
const KITAPLIK: [(&str, &str, &str, usize); 16] = [
    ("Beğenilenler", "Çalma listesi • 312 şarkı", "liked", 11),
    ("Gece yolu", "Çalma listesi • 48 şarkı", "local", 10),
    ("Yolculuk", "Klasör • 6 liste", "folder", 7),
    ("Rock", "Çalma listesi • 126 şarkı", "local", 12),
    ("Sabah kahvesi", "Çalma listesi • 32 şarkı", "local", 8),
    ("Halı saha", "Çalma listesi • 41 şarkı", "local", 9),
    ("90lar Türkçe", "Çalma listesi • 210 şarkı", "local", 3),
    ("Duman", "Sanatçı", "artist", 0),
    ("Yağmur", "Çalma listesi • 27 şarkı", "local", 4),
    ("Arabada", "Çalma listesi • 88 şarkı", "local", 6),
    ("Anadolu rock", "Çalma listesi • 64 şarkı", "local", 2),
    ("Spor", "Çalma listesi • 53 şarkı", "local", 9),
    ("Uyku", "Çalma listesi • 19 şarkı", "local", 1),
    ("Şebnem Ferah", "Sanatçı", "artist", 7),
    ("Eski kasetler", "Çalma listesi • 73 şarkı", "local", 13),
    ("Teoman", "Sanatçı", "artist", 15),
];

fn raflar() -> ModelRc<Shelf> {
    let ozel = [
        ("Günün karışımı 1", "Duman, Athena, Teoman", 12),
        ("Günün karışımı 2", "MFÖ, Barış Manço, Sezen Aksu", 2),
        ("Keşif haftası", "Her pazartesi yenilenir", 9),
        ("Yeni çıkanlar", "Takip ettiklerinden", 14),
        ("Can Kırıkları", "Şebnem Ferah", 7),
        ("THE BOOK", "YOASOBI", 13),
    ];
    let son = [
        ("Dünya Yalan Söylüyor", "mor ve ötesi", 11),
        ("Can Kırıkları", "Şebnem Ferah", 7),
        ("Teoman", "Sanatçı", 15),
        ("THE BOOK", "YOASOBI", 13),
        ("Ele Güne Karşı", "MFÖ", 2),
        ("Группа крови", "Кино", 4),
    ];
    model(
        [
            "Sana özel",
            "Son çalınanlar",
            "Yeni çıkanlar",
            "Türkiye’de popüler",
        ]
        .into_iter()
        .enumerate()
        .map(|(n, title)| Shelf {
            title: title.into(),
            items: model(
                (0..48)
                    .map(|i| {
                        let (t, a, k) = if n % 2 == 0 { ozel[i % 6] } else { son[i % 6] };
                        let sanatci = a == "Sanatçı";
                        CardItem {
                            kind: if sanatci { "artist" } else { "album" }.into(),
                            id: format!("{n}-{i}").into(),
                            title: t.into(),
                            subtitle: a.into(),
                            round: sanatci,
                            art: kapak(k),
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
            .set_cover_color(Color::from_rgb_u8(0xe4, 0x57, 0x2e));
        now.set_lyrics_kind(1);
        now.set_lines(model(
            [
                "Önceki söz satırı burada",
                "Söylenen satır büyük ve parlak",
                "Sıradaki satır",
                "Ondan sonraki satır",
                "Uzun bir söz satırı ekrana sığmazsa ikinci satıra iner",
                "Bölümün son satırı",
                "Yeni bölümün ilk satırı",
                "Bir sonraki satır",
            ]
            .map(SharedString::from)
            .to_vec(),
        ));
        now.set_line_times(model(vec![
            96_000, 100_000, 105_000, 110_000, 115_000, 120_000, 125_000, 130_000,
        ]));
        now.set_offset_ready(true);
        now.set_about_id("ornek-sanatci".into());
        now.set_about_name("Duman".into());
        now.set_about_art(kapak(0));
        now.set_about_can_follow(true);
        app.set_can_go_back(true);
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
        d.set_art(kapak(10));
        d.set_automatic_status("Uzun yol için sakin parçalar.".into());
        d.set_has_added(true);
        d.set_has_art(true);
        d.set_tint(Color::from_rgb_u8(0x8f, 0xa2, 0xe8));
        d.set_local(true);
        d.set_selectable(true);
        d.set_has_album(true);
        d.set_can_pin(true);
        d.set_pinned(true);
        d.set_source_active(true);
        d.set_dl_visible(true);
        d.set_tracks(model(
            (0..18)
                .map(|i| {
                    let (ad, sanatci, album, sure, k, begeni, tarih) = SARKILAR[i % 12];
                    TrackRow {
                        key: format!("ornek{i}").into(),
                        number: (i + 1).to_string().into(),
                        title: ad.into(),
                        artist: sanatci.into(),
                        album: album.into(),
                        duration: sure.into(),
                        liked: begeni,
                        added: tarih.into(),
                        art: kapak(k),
                        ..Default::default()
                    }
                })
                .collect(),
        ));
        d.set_selected(model(vec![false; 18]));
        self.ui.global::<Pages>().set_playing_key("ornek0".into());
        self.kitaplik(false);
    }

    /// Kitaplık: `klasor_once` ise klasör taslaktaki gibi üçüncü sıradadır. Ana sayfanın
    /// kısayolları kitaplığın ilk öğelerini gösterdiği için orada klasör sondadır.
    fn kitaplik(&self, klasor_once: bool) {
        // Klasörün kendisi satır değildir: içindeki listelerden kurulur.
        let klasorde = (0..6).map(|i| SidebarItem {
            id: format!("local:{}", i + 50).into(),
            menu_id: (i + 50).to_string().into(),
            kind: "playlist".into(),
            title: format!("Yol {}", i + 1).into(),
            subtitle: "Çalma listesi • 12 şarkı".into(),
            art: kapak(7),
            folder: 1,
            folder_name: "Yolculuk".into(),
            ..Default::default()
        });
        let mut satirlar: Vec<SidebarItem> = KITAPLIK
            .iter()
            .enumerate()
            .filter(|(_, k)| k.2 != "folder")
            .map(|(i, &(ad, alt, tur, k))| SidebarItem {
                id: if tur == "artist" {
                    format!("sanatci{i}")
                } else {
                    format!("local:{i}")
                }
                .into(),
                menu_id: i.to_string().into(),
                kind: if tur == "local" { "playlist" } else { tur }.into(),
                title: ad.into(),
                subtitle: alt.into(),
                art: if tur == "liked" {
                    Image::default()
                } else {
                    kapak(k)
                },
                pinned: i < 1,
                ..Default::default()
            })
            .collect();
        let yer = if klasor_once { 2 } else { satirlar.len() };
        satirlar.splice(yer..yer, klasorde);
        self.ui.global::<AppState>().set_library(model(satirlar));
        self.ui.global::<AppState>().set_library_pinned(1);
        self.ui.global::<AppState>().set_library_fixed(1);
        flowy_app::plakci::raf_tazele(&self.ui);
    }

    fn sayfa(&self, p: Page) {
        let app = self.ui.global::<AppState>();
        app.set_route_id(if p == Page::Playlist { "local:1" } else { "" }.into());
        app.set_page(p);
        let siyah = self.ui.global::<Theme>().get_siyah();
        self.kitaplik(p != Page::Home && !siyah);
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

    fn acik(&self, etiket: &str) -> bool {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label(etiket)
            .find_first()
            .and_then(|e| e.accessible_enabled())
            .unwrap_or_else(|| panic!("denetim yok: {etiket}"))
    }

    fn tus(&self, tuslar: &[SharedString]) {
        for t in tuslar {
            let text = t.clone();
            self.ui
                .window()
                .dispatch_event(WindowEvent::KeyPressed { text });
        }
        for t in tuslar.iter().rev() {
            let text = t.clone();
            self.ui
                .window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        }
        self.otur();
    }

    fn tikla(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        let w = self.ui.window();
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerPressed { position, button });
        w.dispatch_event(WindowEvent::PointerReleased { position, button });
        w.dispatch_event(WindowEvent::PointerExited);
        self.otur();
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
        model(
            (0..n)
                .map(|i| {
                    let (ad, alt, tur, k) = KITAPLIK[i % 16];
                    CardItem {
                        kind: tur.into(),
                        id: i.to_string().into(),
                        title: ad.into(),
                        subtitle: alt.into(),
                        round: tur == "artist",
                        pinned: i < 1,
                        art: if matches!(tur, "folder" | "liked") {
                            Image::default()
                        } else {
                            kapak(k)
                        },
                        ..Default::default()
                    }
                })
                .collect(),
        )
    }

    fn sanatcilar(&self) -> ModelRc<CardItem> {
        let adlar = [
            ("Duman", 0),
            ("Teoman", 15),
            ("Şebnem Ferah", 7),
            ("Athena", 12),
            ("mor ve ötesi", 11),
            ("Sezen Aksu", 3),
            ("MFÖ", 2),
            ("YOASOBI", 13),
        ];
        model(
            adlar
                .into_iter()
                .map(|(ad, k)| CardItem {
                    kind: "artist".into(),
                    id: ad.into(),
                    title: ad.into(),
                    subtitle: "Sanatçı".into(),
                    round: true,
                    art: kapak(k),
                    ..Default::default()
                })
                .collect(),
        )
    }

    /// Akor sayfasının örnek hâli: La minör dizisi, gitar çizimi.
    fn akorlar(&self) {
        let now = self.ui.global::<NowState>();
        now.set_chords_state(2);
        now.set_chord_strip(model(
            ["Am", "F", "C", "G"].map(SharedString::from).to_vec(),
        ));
        now.set_chord_index(0);
        now.set_chord_name("Am".into());
        now.set_chord_key_text("Ton: La minör".into());
        now.set_chord_has_diagram(true);
        now.set_chord_frets(model(vec![-1, 0, 2, 2, 1, 0]));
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
                title: SARKILAR[i + 1].0.into(),
                artist: SARKILAR[i + 1].1.into(),
                art: kapak(SARKILAR[i + 1].4),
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
    s.akorlar();

    masaustu(&s);
    davranis(&s);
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
    siralama(s, 0, "masa");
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
    s.cek("masa-liste-panel", 1280, 800);
    app.set_panel_open(false);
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

    app.set_panel_open(true);
    now.set_chords_enabled(true);
    s.sayfa(Page::NowPlaying);
    s.cek("masa-soz", 1280, 800);
    now.set_lyrics_kind(2);
    now.set_plain_lines(model(vec!["Zamansız sözler".into(), "İkinci satır".into()]));
    s.cek("masa-soz-zamansiz", 1280, 800);
    now.set_lyrics_kind(1);
    now.set_panel_tab(1);
    s.ui.global::<AudioState>().set_tune_open(true);
    s.cek("masa-akor", 1280, 800);
    s.ui.global::<AudioState>().set_tune_open(false);
    now.set_panel_tab(0);
    now.set_chords_enabled(false);
    now.set_fullscreen(true);
    s.cek("masa-soz-tam", 1280, 800);
    now.set_fullscreen(false);

    arama(s);
    s.sayfa(Page::Search);
    s.cek("masa-arama-panel", 1280, 800);
    app.set_panel_open(false);
    s.ui.global::<SearchState>().set_text("duman".into());
    s.cek("masa-arama", 1280, 800);
    s.ui.global::<SearchState>().set_text("".into());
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

/// İncelemede bulunan davranış hataları geri gelmesin.
fn davranis(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let now = s.ui.global::<NowState>();
    let ses = s.ui.global::<AudioState>();
    let ayar = s.ui.global::<SettingsState>();
    let f = s.ui.global::<Flowfy>();
    let sayac = |kur: &dyn Fn(Rc<Cell<u32>>)| {
        let n = Rc::new(Cell::new(0));
        kur(n.clone());
        n
    };
    let cal = sayac(&|n| app.on_toggle_play(move || n.set(n.get() + 1)));
    let panel = sayac(&|n| app.on_toggle_panel(move || n.set(n.get() + 1)));
    let esc = [SharedString::from(Key::Escape)];
    let bosluk = [SharedString::from(" ")];
    app.set_panel_open(false);
    s.boyut(1280, 800);
    s.sayfa(Page::Home);
    s.otur();

    // Şarkı kırpma: menüden istenince açık gelir, sonraki açılışta kapalı satırdır.
    ses.set_song_trim_start_text("0:12".into());
    ses.set_song_trim_end_text("3:40".into());
    ses.set_song_trim_active(true);
    ses.set_show_trim(true);
    ses.set_tune_open(true);
    s.cek("masa-kirpma", 1280, 800);
    assert!(!ses.get_show_trim());
    for ad in ["Başlangıcı şimdiye ayarla", "Kırpmayı sıfırla"] {
        assert!(s.acik(ad), "{ad}");
    }
    ses.set_tune_open(false);
    s.otur();
    ses.set_tune_open(true);
    s.otur();
    assert!(s.var("Şarkı kırpma") && !s.var("Kırpmayı sıfırla"));
    ses.set_song_trim_active(false);

    // Kutu Esc, dış tıklama ya da bir satırıyla kapanınca kısayollar yaşar (Klasik'te de).
    for tema in [7, 0] {
        s.ui.global::<Theme>().set_kind(tema);
        s.sayfa(Page::Home);
        ses.set_tune_open(false);
        s.otur();
        for yol in ["esc", "dis", "satir"] {
            cal.set(0);
            ses.set_tune_open(true);
            s.otur();
            match yol {
                "esc" => s.tus(&esc),
                "dis" => s.tikla(300.0, 300.0),
                _ => {
                    s.bas("Uyku zamanlayıcısı");
                    s.ui.global::<OptionSheet>().set_open(false);
                    s.otur();
                }
            }
            assert!(!ses.get_tune_open(), "{tema} {yol}");
            s.tus(&bosluk);
            assert_eq!(cal.get(), 1, "{tema} {yol}: boşluk çal/duraklat'a ulaşmadı");
        }
    }

    // Ayarlar'a atlama eski aramayı siler ve doğru bölümü açar; bütün temalarda.
    ayar.on_search({
        let w = s.ui.as_weak();
        move |q| {
            w.unwrap()
                .global::<SettingsState>()
                .set_searching(!q.is_empty())
        }
    });
    for tema in [0, 1, 2, 3, 7] {
        s.ui.global::<Theme>().set_kind(tema);
        for acikken in [false, true] {
            s.sayfa(if acikken { Page::Settings } else { Page::Home });
            s.otur();
            ayar.set_category(0);
            ayar.set_query("dil".into());
            ayar.set_searching(true);
            ayar.invoke_aim(3);
            s.sayfa(Page::Settings);
            s.cek(&format!("masa-atlama-{tema}"), 1280, 800);
            assert!(!ayar.get_searching() && ayar.get_query().is_empty());
            assert_eq!((ayar.get_category(), ayar.get_phone_target()), (3, -1));
            // Bölümün ilk satırı görünür: arama kutusu sayfanın üstündedir.
            let kutu = ElementQuery::from_root(&s.ui)
                .match_descendants()
                .match_accessible_label("Ayar ara")
                .find_first()
                .expect("ayar arama kutusu");
            let y = kutu.absolute_position().y;
            assert!((0.0..500.0).contains(&y), "{tema}: bölüm görünmüyor, {y}");
        }
    }
    s.sayfa(Page::Home);
    ayar.set_query("dil".into());
    ayar.set_searching(true);
    s.otur();
    s.bas("Birlikte dinle");
    assert_eq!((ayar.get_category(), ayar.get_searching()), (10, false));

    // Dar pencerede ses ve araç kutuları dışarı tıklayınca kapanır: sayfa, üst çubuk, çalar.
    for (w, ad) in [(1000, "Ses"), (680, "Diğer araçlar")] {
        s.boyut(w, 700);
        s.sayfa(Page::Home);
        s.otur();
        let acik = || f.get_ses() || f.get_araclar();
        for (x, y) in [(400.0, 400.0), (200.0, 60.0), (70.0, 622.0)] {
            if ad == "Ses" {
                f.set_ses(true);
            } else {
                f.set_araclar(true);
            }
            s.otur();
            assert!(acik());
            s.tikla(x, y);
            assert!(!acik(), "{ad}: {x},{y}");
        }
    }

    // Kütüphane sayfası bütün genişliktedir: panel düğmesi, kapak ve kısayol orada kapalıdır.
    s.boyut(1280, 800);
    s.sayfa(Page::Home);
    s.otur();
    assert!(s.acik("Şimdi çalan panelini aç"));
    s.bas("Şimdi çalan panelini aç");
    assert_eq!(panel.get(), 1);
    s.sayfa(Page::Library);
    s.otur();
    assert!(!s.acik("Şimdi çalan panelini aç"));
    s.bas("Şimdi çalan panelini aç");
    let (ctrl, shift, alt) = (Key::Control.into(), Key::Shift.into(), Key::Alt.into());
    s.tus(&[ctrl, SharedString::from(Key::Shift), "n".into()]);
    assert_eq!(panel.get(), 1);

    // Daraltma kısayolu çizilen 300 px'ten sayar.
    s.sayfa(Page::Home);
    app.set_panel_open(true);
    app.set_panel_width(360.0);
    s.otur();
    s.tus(&[alt, shift, Key::LeftArrow.into()]);
    assert_eq!(app.get_panel_width(), 280.0);
    app.set_panel_width(336.0);
    s.tus(&[Key::Alt.into(), Key::Shift.into(), Key::RightArrow.into()]);
    assert_eq!(app.get_panel_width(), 361.0);
    app.set_panel_width(360.0);
    app.set_panel_open(false);

    // Yerel müzik sayfasında klasör ekleme ve yeniden tarama ⋯ menüsündedir.
    let d = s.ui.global::<DetailState>();
    let tur = d.get_kind();
    d.set_kind("locallib".into());
    s.sayfa(Page::Playlist);
    s.otur();
    s.bas("Diğer seçenekler");
    let secenek = s.ui.global::<OptionSheet>();
    assert!(secenek.get_open());
    assert_eq!(secenek.get_owner(), "local-files");
    secenek.set_open(false);
    d.set_kind(tur);
    s.liste();

    // Sütun adına tıklayınca sıralanır; kaydırınca başlık üst çubuğun altına yapışır.
    siralama(s, 7, "masa");

    // Büyük pencere, en küçük pencere ve %120 yazı.
    now.set_chords_enabled(true);
    arama(s);
    for (ad, w, h, olcek) in [
        ("tam", 2560, 1380, 1.0),
        ("kucuk", 640, 600, 1.0),
        ("kucuk-120", 640, 600, 1.2),
        ("120", 1280, 800, 1.2),
    ] {
        s.ui.global::<Settings>().set_text_scale(olcek);
        for (p, sayfa) in [
            (Page::Home, "ana"),
            (Page::Playlist, "liste"),
            (Page::NowPlaying, "soz"),
            (Page::Search, "arama"),
            (Page::Library, "kitaplik"),
            (Page::Settings, "ayarlar"),
        ] {
            s.sayfa(p);
            s.cek(&format!("boy-{ad}-{sayfa}"), w, h);
            s.sigar(&["Önceki", "Duraklat", "Sonraki"]);
        }
        ses.set_show_trim(true);
        ses.set_tune_open(true);
        s.cek(&format!("boy-{ad}-hiz"), w, h);
        ses.set_tune_open(false);
    }
    s.ui.global::<Settings>().set_text_scale(1.0);
    now.set_chords_enabled(false);
    app.set_panel_open(true);
    s.boyut(1280, 800);
    s.sayfa(Page::Home);
}

fn siralama(s: &Sahne, tema: i32, on: &str) {
    s.ui.global::<Theme>().set_kind(tema);
    let d = s.ui.global::<DetailState>();
    let istenen: Rc<Cell<Option<(i32, bool)>>> = Rc::default();
    d.on_change_sort({
        let (n, w) = (istenen.clone(), s.ui.as_weak());
        move |alan, azalan| {
            n.set(Some((alan, azalan)));
            let ui = w.unwrap();
            let d = ui.global::<DetailState>();
            d.set_sort_field(alan);
            d.set_sort_descending(azalan);
        }
    });
    // Başlık satırındaki ad: aynı adlı sıralama düğmesi daha yukarıdadır.
    let yer = |ad: &str| {
        let on_ek = ad.to_string();
        ElementQuery::from_root(&s.ui)
            .match_descendants()
            .match_predicate(move |h: &ElementHandle| {
                h.accessible_label().is_some_and(|l| l.starts_with(&on_ek))
            })
            .find_all()
            .into_iter()
            .filter(|h| (0.0..800.0).contains(&h.absolute_position().y))
            .max_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y))
            .map(|h| (h.absolute_position(), h.size()))
            .unwrap_or_else(|| panic!("sütun yok: {ad}"))
    };
    let tekerlek = |dy: f32| {
        let position = LogicalPosition::new(700.0, 500.0);
        let w = s.ui.window();
        w.dispatch_event(WindowEvent::PointerScrolled {
            position,
            delta_x: 0.0,
            delta_y: dy,
        });
        w.dispatch_event(WindowEvent::PointerExited);
        for _ in 0..8 {
            s.otur();
        }
    };
    s.liste();
    s.boyut(1280, 800);
    s.sayfa(Page::Playlist);
    s.otur();
    for (ad, beklenen) in [
        ("Başlık", (1, false)),
        ("Başlık", (1, true)),
        ("Albüm", (3, false)),
        ("Süre", (4, false)),
    ] {
        let (p, b) = yer(ad);
        s.tikla(p.x + b.width / 2.0, p.y + b.height / 2.0);
        assert_eq!(istenen.take(), Some(beklenen), "{tema}: {ad}");
    }
    s.cek(&format!("{on}-liste-sirali"), 1280, 800);
    let once = yer("Başlık").0;
    tekerlek(-700.0);
    let sonra = yer("Başlık").0;
    assert_eq!(once.x, sonra.x, "{tema}: yapışan başlık yana kaydı");
    assert!(sonra.y < once.y, "{tema}: başlık yapışmadı");
    s.cek(&format!("{on}-liste-yapisik"), 1280, 800);
    let (p, b) = yer("Başlık");
    s.tikla(p.x + b.width / 2.0, p.y + b.height / 2.0);
    assert_eq!(istenen.take(), Some((1, false)), "{tema}: yapışan başlık");
    tekerlek(3000.0);
    d.set_sort_field(0);
    d.set_sort_descending(false);
}

fn arama(s: &Sahne) {
    let a = s.ui.global::<SearchState>();
    a.set_result_query("duman".into());
    a.set_recent(model(vec!["duman".into(), "sezen aksu".into()]));
    a.set_tracks(s.ui.global::<DetailState>().get_tracks());
    a.set_artists(s.sanatcilar());
    a.set_albums(s.kartlar(8));
    a.set_playlists(s.kartlar(8));
    a.set_tab_counts(model(vec![18, 8, 8, 8]));
    a.set_local_count(3);
    a.set_tab(5);
    a.set_status(2);
}

fn menu(s: &Sahne, x: f32, y: f32) {
    let m = s.ui.global::<MenuState>();
    m.set_title("Dönence".into());
    m.set_subtitle("Barış Manço • Sözüm Meclisten Dışarı".into());
    m.set_art(kapak(1));
    m.set_icons(true);
    m.set_entries(model(
        [
            ("Listeye ekle", "plus", 0, true),
            ("Bu listeden kaldır", "trash-2", 0, false),
            ("Beğen", "heart", 0, false),
            ("Sıraya ekle", "list-plus", 0, false),
            ("Sonra çal", "list-plus", 0, false),
            ("Radyo başlat", "radio", 1, false),
            ("Sanatçıya git", "user-round", 1, false),
            ("Albüme git", "disc-album", 1, false),
            ("Şarkı ayrıntıları", "audio-lines", 1, false),
            ("İndir", "download", 2, false),
            ("Paylaş", "share-2", 2, true),
            ("Bunu önerme", "ban", 2, false),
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
        s.ui.global::<AudioState>().set_tune_open(true);
        s.cek(&format!("tel-hiz-{w}"), w, h);
        s.ui.global::<AudioState>().set_tune_open(false);
        now.set_fullscreen(true);
        s.cek(&format!("tel-sozler-{w}"), w, h);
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
    let ses = s.ui.global::<AudioState>();
    ses.set_show_trim(true);
    ses.set_tune_open(true);
    s.cek("tel-kirpma-120", 360, 780);
    ses.set_tune_open(false);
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
    s.otur();
    ayar.invoke_aim(10);
    s.sayfa(Page::Settings);
    s.otur();
    assert_eq!((ayar.get_phone_section(), ayar.get_category()), (10, 10));
    s.cek("tel-ayar-baglantilar", 390, 844);
    ayar.invoke_aim(14);
    s.otur();
    assert_eq!(ayar.get_phone_section(), 14);
    s.sayfa(Page::Library);
    s.otur();
    s.sayfa(Page::Settings);
    s.otur();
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
