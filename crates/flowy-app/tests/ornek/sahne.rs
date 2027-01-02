//! Temaların başsız görüntü sınamalarında ortak sahne: pencere, örnek veri, tıklama ve kayıt.
#![allow(dead_code)]

use std::cell::{Cell, OnceCell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use flowy_app::{
    AppState, AppWindow, ArtistLink, AudioState, CardItem, DetailState, Flowfy, HomeState,
    LayoutSlots, LibraryState, MenuEntry, MenuState, NowPlayingView, NowState, OptionSheet, Page,
    Pages, Phone, QueueItem, RelatedItem, SearchState, Settings, SettingsState, Shelf, SidebarItem,
    Theme, TrackRow, UpdateState,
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

pub struct Yuzey {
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

pub struct Zemin(Rc<OnceCell<Rc<Yuzey>>>);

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

pub fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// Taslaklardaki örnek kapaklar (bu proje için çizilmiş düz renkli şekiller), satır başına bir SVG.
pub fn kapak(i: usize) -> Image {
    let govde = include_str!("kapaklar.txt")
        .lines()
        .nth(i % 16)
        .expect("örnek kapak");
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="400" viewBox="0 0 100 100">{govde}</svg>"#
    );
    Image::load_from_svg_data(svg.as_bytes()).expect("örnek kapak")
}

/// Ad, sanatçı, albüm, süre, kapak, beğeni, eklenme: taslaklardaki örnek şarkılar.
pub type Parca = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    usize,
    bool,
    &'static str,
);
pub const SARKILAR: [Parca; 12] = [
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
pub const KITAPLIK: [(&str, &str, &str, usize); 16] = [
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

pub fn raflar() -> ModelRc<Shelf> {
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

pub struct Sahne {
    pub ui: AppWindow,
    pub yuzey: Rc<Yuzey>,
    pub dizin: RefCell<Option<PathBuf>>,
    pub adet: Cell<usize>,
}

impl Sahne {
    pub fn calan(&self) {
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
    pub fn liste(&self) {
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
    pub fn kitaplik(&self, klasor_once: bool) {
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

    pub fn sayfa(&self, p: Page) {
        let app = self.ui.global::<AppState>();
        app.set_route_id(if p == Page::Playlist { "local:1" } else { "" }.into());
        app.set_page(p);
        let siyah = self.ui.global::<Theme>().get_siyah();
        self.kitaplik(p != Page::Home && !siyah);
    }

    pub fn boyut(&self, w: u32, h: u32) {
        self.yuzey
            .set_size(WindowSize::Physical(PhysicalSize::new(w, h)));
    }

    pub fn otur(&self) {
        for _ in 0..6 {
            std::thread::sleep(std::time::Duration::from_millis(12));
            update_timers_and_animations();
            // Yerleşim ve görünürlük olayları (kapak, sırt isteği) çizimle işler.
            let _ = self.ui.window().take_snapshot();
        }
    }

    pub fn var(&self, etiket: &str) -> bool {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label(etiket)
            .find_first()
            .is_some()
    }

    /// Aynı ad sayfada da olabilir: çubuk en son çizildiği için son eşleşme alınır.
    /// Denetimler pencerenin içinde ve verilen sırayla yan yana, üst üste binmeden durur.
    pub fn sigar(&self, etiketler: &[&str]) {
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

    pub fn acik(&self, etiket: &str) -> bool {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label(etiket)
            .find_first()
            .and_then(|e| e.accessible_enabled())
            .unwrap_or_else(|| panic!("denetim yok: {etiket}"))
    }

    pub fn tus(&self, tuslar: &[SharedString]) {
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

    pub fn tikla(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        let w = self.ui.window();
        w.dispatch_event(WindowEvent::PointerMoved { position });
        w.dispatch_event(WindowEvent::PointerPressed { position, button });
        w.dispatch_event(WindowEvent::PointerReleased { position, button });
        w.dispatch_event(WindowEvent::PointerExited);
        self.otur();
    }

    pub fn bas(&self, etiket: &str) {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label(etiket)
            .find_first()
            .unwrap_or_else(|| panic!("denetim yok: {etiket}"))
            .invoke_accessible_default_action();
        self.otur();
    }

    pub fn kartlar(&self, n: usize) -> ModelRc<CardItem> {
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

    pub fn sanatcilar(&self) -> ModelRc<CardItem> {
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
    pub fn akorlar(&self) {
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

    pub fn cek(&self, ad: &str, w: u32, h: u32) {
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

pub fn klasor(degisken: &str) -> Option<PathBuf> {
    let d = std::env::var_os(degisken).map(PathBuf::from)?;
    std::fs::create_dir_all(&d).expect("dizin");
    std::fs::write(
        d.join("ORNEK-VERI.txt"),
        "Bu klasördeki görüntülerin bütün verisi örnektir: adlar, sayılar, sözler ve kapaklar.\n",
    )
    .expect("etiket");
    Some(d)
}

/// Türkçe, hareketsiz, örnek verili pencere; temayı `onizle` seçer.
pub fn kur(onizle: fn(&AppWindow), degisken: &str) -> Sahne {
    let yuzey = Rc::new(OnceCell::new());
    slint::platform::set_platform(Box::new(Zemin(yuzey.clone()))).expect("platform");
    let ui = AppWindow::new().expect("pencere");
    slint::select_bundled_translation("tr").expect("Türkçe");
    flowy_app::plakci::eszamanli(true);
    flowy_app::plakci::wire(&ui);
    onizle(&ui);
    ui.global::<Settings>().set_motion_level(0);
    ui.global::<Settings>().set_titlebar(true);
    ui.global::<UpdateState>().set_banner(false);
    ui.global::<AppState>().set_core_ready(true);
    ui.show().expect("göster");
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let dizin = RefCell::new(klasor(degisken));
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
    s
}

pub fn siralama(s: &Sahne, tema: i32, on: &str) {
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

/// Çalandan sonra gelecek on şarkı.
pub fn sira(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    app.set_queue(model(
        (0..10)
            .map(|i| {
                let p = SARKILAR[(i + 1) % 12];
                QueueItem {
                    title: p.0.into(),
                    artist: p.1.into(),
                    art: kapak(p.4),
                    duration: p.3.into(),
                    ..Default::default()
                }
            })
            .collect(),
    ));
    app.set_queue_selected(model(vec![false; 10]));
    app.set_queue_hidden(model(vec![false; 10]));
    let sayfa = s.ui.global::<Pages>();
    sayfa.set_queue_liked(model(vec![false; 10]));
    sayfa.set_queue_keys(model(
        (0..10)
            .map(|i| format!("sira{i}").into())
            .collect::<Vec<SharedString>>(),
    ));
}

/// "Son çalınanlar" görünürken Ctrl+A ve Delete görünmeyen sıraya dokunmaz; açılınca seçim de gider.
pub fn gecmiste_sira_silinmez(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let olay = Rc::new(RefCell::new(Vec::new()));
    let yaz = |ad: &'static str| {
        let olay = olay.clone();
        move || olay.borrow_mut().push(ad)
    };
    let (hepsi, sil, birak) = (yaz("hepsi"), yaz("sil"), yaz("birak"));
    app.on_queue_select_all(hepsi);
    app.on_queue_delete_selection(move |_| sil());
    app.on_queue_clear_selection(birak);
    let hepsini_sec = [Key::Control.into(), SharedString::from("a")];
    let delete = [SharedString::from(Key::Delete)];
    app.set_queue_recent_open(false);
    app.set_queue_selected_count(1);
    s.otur();
    s.tus(&hepsini_sec);
    s.tus(&delete);
    assert_eq!(olay.take(), ["hepsi", "sil"]);
    app.set_queue_recent_open(true);
    s.otur();
    assert_eq!(olay.take(), ["birak"]);
    s.tus(&hepsini_sec);
    s.tus(&delete);
    assert!(olay.take().is_empty(), "görünmeyen sıra değişti");
    app.set_queue_recent_open(false);
    app.set_queue_selected_count(0);
    s.otur();
}

pub fn arama(s: &Sahne) {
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

pub fn menu(s: &Sahne, x: f32, y: f32) {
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
