//! Plakçı düzenlerinin görüntüleri: pencere açılmaz, ağ ve kullanıcı verisi yoktur. Bütün adlar
//! ve kapaklar örnektir. Yazılım çizicisi döndürme yapmadığı için Skia penceresiz çizer.
//! `FLOWY_PLAKCI_DIR` verilirse PNG'ler oraya yazılır; `FLOWY_PLAKCI_AD` yalnız adı o parçayı
//! içerenleri çizer. İkisi de yoksa düzenler kurulur ve denetimlerin yerinde olduğu sınanır.
#![cfg(all(windows, feature = "theme-preview"))]

use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use flowy_app::{
    AppState, AppWindow, ArtistLink, CardItem, DetailState, HomeState, LayoutSlots, NowPlayingView,
    NowState, Page, Pages, Phone, Plakci, QueueItem, RelatedItem, Settings, Shelf, SidebarItem,
    Theme, TrackRow, UpdateState, i18n,
};
use i_slint_backend_testing::ElementQuery;
use i_slint_renderer_skia::{SkiaRenderer, SkiaSharedContext};
use slint::platform::{
    Key, Platform, PlatformError, PointerEventButton, Renderer, WindowAdapter, WindowEvent,
    update_timers_and_animations,
};
use slint::{
    ComponentHandle, Image, LogicalPosition, Model, ModelRc, PhysicalSize, Rgba8Pixel,
    SharedPixelBuffer, SharedString, VecModel, Window, WindowSize,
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
fn kapak(i: usize, px: u32) -> Image {
    const P: [[u32; 3]; 10] = [
        [0xe8582c, 0xffcc14, 0x1b2460],
        [0x2b1f4d, 0x7450c8, 0xf26b9a],
        [0x1f8f8a, 0xf0a02c, 0xf3f0dc],
        [0x1f2e63, 0xdd3b45, 0xe9e4d2],
        [0xf2a3bf, 0xc2185b, 0xfff2b8],
        [0x2a3050, 0x93a3ee, 0xffd9a0],
        [0xffb300, 0xff6a13, 0x3a1fa8],
        [0x9ccff5, 0x2f6aa3, 0xfdf6c8],
        [0x2c6a4a, 0x7bb89a, 0xc3d9c9],
        [0x17181a, 0xc62f22, 0xe9e2cf],
    ];
    let c = |k: usize| {
        let v = P[i % P.len()][k];
        Rgba8Pixel::new((v >> 16) as u8, (v >> 8) as u8, v as u8, 255)
    };
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(px, px);
    for (n, p) in buf.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (
            (n as u32 % px) as f32 / px as f32,
            (n as u32 / px) as f32 / px as f32,
        );
        let daire = |cx: f32, cy: f32, r: f32| (x - cx).hypot(y - cy) < r;
        *p = match i % 5 {
            0 if y > 0.7 => c(if (y * 20.0) as i32 % 3 == 0 && (0.2..0.8).contains(&x) {
                1
            } else {
                2
            }),
            0 => c(usize::from(daire(0.5, 0.58, 0.3))),
            1 if daire(0.7, 0.28, 0.13) => c(2),
            1 => c(usize::from(y > 0.95 - (0.45 - (x - 0.4).abs()).max(0.0))),
            2 if daire(0.5, 0.5, 0.25) => c(2),
            2 => c(usize::from((x < 0.5) != (y < 0.5))),
            3 if daire(0.5, 0.5, 0.24) => c(1),
            3 => c(if (y * 12.0) as i32 % 2 == 0 { 2 } else { 0 }),
            _ if daire(0.75, 0.75, 0.14) => c(2),
            _ => c(usize::from(((x + y) * 3.5) as i32 % 2 == 0)),
        };
    }
    Image::from_rgba8(buf)
}

const SARKI: [(&str, &str, &str, &str); 9] = [
    ("Her Şeyi Yak", "Duman", "Belki Alışman Lazım", "4:05"),
    ("Dönence", "Barış Manço", "Sözüm Meclisten Dışarı", "5:18"),
    (
        "Ele Güne Karşı Yapayalnız (Canlı, Harbiye Açıkhava Konseri, 2019 kaydı)",
        "MFÖ",
        "Ele Güne Karşı",
        "3:52",
    ),
    ("Группа крови", "Кино", "Группа крови", "4:46"),
    ("Geri Dön", "Sezen Aksu", "Sezen Aksu Söylüyor", "4:21"),
    ("夜に駆ける", "YOASOBI", "THE BOOK", "4:21"),
    ("Paramparça", "Teoman", "Teoman", "4:32"),
    ("Sil Baştan", "Şebnem Ferah", "Can Kırıkları", "4:49"),
    ("Yağmurlar", "Örnek Grup", "Örnek Albüm", "3:33"),
];

fn kartlar(n: usize, kapakli: bool) -> ModelRc<CardItem> {
    let adlar = [
        ("Belki Alışman Lazım", "Duman"),
        ("Ele Güne Karşı", "MFÖ"),
        ("Sezen Aksu Söylüyor", "Sezen Aksu"),
        ("Can Kırıkları", "Şebnem Ferah"),
        ("THE BOOK", "YOASOBI"),
        ("Sözüm Meclisten Dışarı", "Barış Manço"),
        ("Группа крови", "Кино"),
    ];
    model(
        (0..n)
            .map(|i| {
                let (t, a) = adlar[i % adlar.len()];
                CardItem {
                    kind: "album".into(),
                    id: format!("ornek{i}").into(),
                    title: t.into(),
                    subtitle: a.into(),
                    art: if kapakli {
                        kapak(i, 512)
                    } else {
                        Image::default()
                    },
                    ..Default::default()
                }
            })
            .collect(),
    )
}

fn raf(n: usize) -> Vec<SidebarItem> {
    let ad =
        |k: &str, ad: &str, sayi: i32, art: Option<usize>, klasor: i32, sabit: bool| SidebarItem {
            kind: k.into(),
            id: format!("local:{ad}").into(),
            menu_id: ad.into(),
            title: ad.into(),
            subtitle: format!("{sayi} şarkı").into(),
            art: art.map(|i| kapak(i, 48)).unwrap_or_default(),
            art_url: art.map(|i| format!("ornek:{i}")).unwrap_or_default().into(),
            pinned: sabit,
            count: sayi,
            folder: klasor,
            folder_name: if klasor > 0 { "Yolculuk" } else { "" }.into(),
            downloaded: sayi % 2 == 0,
            section: i32::from(!sabit),
            ..Default::default()
        };
    let mut v = vec![
        ad("liked", "Beğenilenler", 312, None, 0, true),
        ad("playlist", "Gece yolu", 48, Some(5), 0, true),
        ad("playlist", "Kıyı yolu", 22, None, 3, false),
        ad("playlist", "Rock", 124, Some(9), 0, false),
        ad("playlist", "Sabah kahvesi", 36, None, 0, false),
        ad("playlist", "Halı saha", 64, Some(8), 0, false),
        ad("playlist", "Uzun yol", 80, Some(2), 3, false),
        ad("playlist", "90lar Türkçe", 210, Some(4), 0, false),
        ad("artist", "Duman", 0, Some(0), 0, false),
        ad("album", "Yağmur", 0, Some(7), 0, false),
        ad("playlist", "Arabada", 91, Some(6), 0, false),
        ad("playlist", "Anadolu rock", 57, None, 0, false),
        ad("playlist", "Spor", 40, None, 0, false),
        ad(
            "playlist",
            "Pazar sabahları evde çalan uzun adlı eski şarkılar listesi",
            130,
            None,
            0,
            false,
        ),
        ad("playlist", "Ders çalışırken", 75, Some(3), 0, false),
        ad("artist", "YOASOBI", 0, Some(5), 0, false),
    ];
    for i in v.len()..n {
        v.push(ad(
            "playlist",
            &format!("Örnek liste {i}"),
            3 + i as i32 * 7,
            None,
            0,
            false,
        ));
    }
    v.truncate(n);
    v
}

struct Sahne {
    ui: AppWindow,
    yuzey: Rc<Yuzey>,
    dizin: Option<PathBuf>,
    suz: Option<String>,
    adet: usize,
}

impl Sahne {
    fn calan(&self, i: usize) {
        let (t, a, al, d) = SARKI[i];
        let app = self.ui.global::<AppState>();
        app.set_now(NowPlayingView {
            has_track: true,
            track_key: format!("ornek{i}").into(),
            title: t.into(),
            artist: a.into(),
            artists: model(vec![ArtistLink {
                name: a.into(),
                id: "ornek-sanatci".into(),
            }]),
            liked: true,
            playing: true,
            shuffle: true,
            shuffle_mode: 1,
            volume: 0.6,
            duration_ms: 245_000,
            duration_text: d.into(),
            ..Default::default()
        });
        app.set_position_ms(102_000);
        app.set_position_text("1:42".into());
        app.set_volume(0.6);
        app.set_cover(kapak(i, 320));
        app.set_has_cover(true);
        let now = self.ui.global::<NowState>();
        now.set_art(kapak(i, 400));
        now.set_has_art(true);
        now.set_album(al.into());
        now.set_album_id("ornek".into());
        now.set_stats_line("YouTube: 1,2 Mn, Flowy: 340, Sen: 12 (örnek)".into());
        now.set_context_title("Gece yolu".into());
        now.set_lyrics_kind(1);
        now.set_lines(model(
            [
                "Sözler plağın zarfındadır",
                "Çalan satır burada büyür",
                "Söylenen satır büyük ve parlak",
                "Sonraki satır biraz solgun",
                "Bir sonraki daha solgun",
                "Uzaktaki satırlar en solgun",
                "Bu satırlar örnektir",
            ]
            .map(SharedString::from)
            .to_vec(),
        ));
        now.set_line_times(model((0..7).map(|k| 90_000 + k * 5_000).collect()));
        now.set_current(2);
        now.set_about_id("ornek-sanatci".into());
        now.set_about_name(a.into());
        now.set_about_line("1,4 Mn aylık dinleyici (örnek)".into());
        now.set_about_can_follow(true);
        now.set_related(model(
            (0..6)
                .map(|k| RelatedItem {
                    title: SARKI[(k + 1) % 9].0.into(),
                    artist: SARKI[(k + 1) % 9].1.into(),
                    art: kapak(k + 1, 72),
                    ..Default::default()
                })
                .collect(),
        ));
    }

    fn kapaksiz_calan(&self) {
        let app = self.ui.global::<AppState>();
        app.set_cover(Image::default());
        app.set_has_cover(false);
        self.ui.global::<NowState>().set_art(Image::default());
        self.ui.global::<NowState>().set_has_art(false);
    }

    fn bosalt(&self) {
        let app = self.ui.global::<AppState>();
        app.set_now(NowPlayingView::default());
        app.set_cover(Image::default());
        app.set_has_cover(false);
        self.ui.global::<NowState>().set_has_art(false);
        self.ui.global::<NowState>().set_lyrics_kind(3);
    }

    fn liste(&self, ad: &str) {
        let d = self.ui.global::<DetailState>();
        d.set_kind("playlist".into());
        d.set_status(1);
        d.set_eyebrow("Çalma listesi".into());
        d.set_title(ad.into());
        d.set_meta("48 şarkı, 3 sa 12 dk".into());
        d.set_art(kapak(5, 320));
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
                .map(|i| {
                    let (t, a, al, s) = SARKI[i % 9];
                    TrackRow {
                        key: format!("ornek{i}").into(),
                        number: (i + 1).to_string().into(),
                        title: t.into(),
                        artist: a.into(),
                        album: al.into(),
                        duration: s.into(),
                        liked: i % 2 == 0,
                        art: kapak(i, 92),
                        ..Default::default()
                    }
                })
                .collect(),
        ));
        d.set_selected(model(vec![false; 18]));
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

    fn tus(&self, key: Key) {
        let text: SharedString = key.into();
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        update_timers_and_animations();
    }

    fn tikla(&self, etiket: &str, arkadaki: bool) {
        let el = ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label(etiket)
            .find_first()
            .expect("ön kapak");
        let pos = el.absolute_position();
        let size = el.size();
        let x = if arkadaki {
            pos.x - 12.0
        } else {
            pos.x + size.width / 2.0
        };
        let position = LogicalPosition::new(x, pos.y + size.height / 2.0);
        let button = PointerEventButton::Left;
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    fn cek(&mut self, ad: &str, w: u32, h: u32) {
        if self.suz.as_ref().is_some_and(|s| !ad.contains(s.as_str())) {
            return;
        }
        self.boyut(w, h);
        self.otur();
        self.adet += 1;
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
fn plakci_shots() {
    if std::env::var_os("FLOWY_KLASIK_SADE_DIR").is_some() {
        klasik_shots();
        return;
    }
    let yuzey = Rc::new(OnceCell::new());
    slint::platform::set_platform(Box::new(Zemin(yuzey.clone()))).expect("platform");
    let ui = AppWindow::new().expect("pencere");
    slint::select_bundled_translation("tr").expect("Türkçe");
    flowy_app::plakci::eszamanli(true);
    flowy_app::plakci::wire(&ui);
    flowy_app::plakci::onizle(&ui);
    assert_eq!(ui.global::<LayoutSlots>().get_ana_govde(), 1);
    let ayar = ui.clone_strong();
    let ayar = ayar.global::<Settings>();
    ayar.set_motion_level(0);
    ayar.set_titlebar(true);
    ui.global::<UpdateState>().set_banner(false);
    ui.global::<AppState>().set_core_ready(true);
    ui.show().expect("göster");
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let dizin = std::env::var_os("FLOWY_PLAKCI_DIR").map(PathBuf::from);
    if let Some(d) = &dizin {
        std::fs::create_dir_all(d).expect("dizin");
        std::fs::write(
            d.join("ORNEK-VERI.txt"),
            "Bu klasördeki görüntülerin bütün verisi örnektir: adlar, sayılar, sözler ve kapaklar.\n",
        )
        .expect("etiket");
    }
    let mut s = Sahne {
        yuzey: yuzey.get().expect("yüzey").clone(),
        ui,
        dizin,
        suz: std::env::var("FLOWY_PLAKCI_AD")
            .ok()
            .filter(|v| !v.is_empty()),
        adet: 0,
    };
    let app = s.ui.global::<AppState>();
    app.set_library(model(raf(16)));
    app.set_library_pinned(2);
    app.set_library_fixed(1);
    flowy_app::plakci::raf_tazele(&s.ui);
    let ev = s.ui.global::<HomeState>();
    ev.set_status(1);
    let raflar = |kapakli: bool| {
        model(
            [
                ("Tekrar dinle", 48),
                ("Yeni çıkanlar", 12),
                ("Ülkende popüler", 90),
                ("Sana özel", 4),
                ("Bugünün karışımı", 1),
            ]
            .into_iter()
            .map(|(t, n)| Shelf {
                title: t.into(),
                items: kartlar(n, kapakli),
            })
            .collect(),
        )
    };
    ev.set_shelves(raflar(true));
    let p = s.ui.global::<Plakci>();
    p.set_sira(11);
    let pages = s.ui.global::<Pages>();
    pages.set_playing_card_kind("local".into());
    pages.set_playing_card_id("Gece yolu".into());
    pages.set_playing_key("ornek0".into());
    app.set_queue(model(
        (1..9)
            .map(|i| QueueItem {
                title: SARKI[i].0.into(),
                artist: SARKI[i].1.into(),
                art: kapak(i, 48),
                ..Default::default()
            })
            .collect(),
    ));
    s.calan(0);
    s.liste("Gece yolu");
    drop((app, ev, p, pages));

    masaustu(&mut s, &raflar);
    plak_saati(&s);
    serit_siniri(&s);
    telefon(&mut s);
    assert!(s.adet > 0, "hiç görüntü çizilmedi");
}

fn klasik_shots() {
    let yuzey = Rc::new(OnceCell::new());
    slint::platform::set_platform(Box::new(Zemin(yuzey.clone()))).expect("platform");
    let ui = AppWindow::new().expect("pencere");
    slint::select_bundled_translation("tr").expect("Türkçe");
    let ayar = ui.global::<Settings>();
    ayar.set_motion_level(0);
    ayar.set_titlebar(true);
    ui.global::<UpdateState>().set_banner(false);
    let app = ui.global::<AppState>();
    app.set_core_ready(true);
    ui.show().expect("göster");
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let dizin = std::env::var_os("FLOWY_KLASIK_SADE_DIR").map(PathBuf::from);
    if let Some(d) = &dizin {
        std::fs::create_dir_all(d).expect("dizin");
        std::fs::write(
            d.join("ORNEK-VERI.txt"),
            "Adlar, sayılar, kapaklar ve sözler örnektir.",
        )
        .unwrap();
    }
    let mut s = Sahne {
        yuzey: yuzey.get().unwrap().clone(),
        ui: ui.clone_strong(),
        dizin,
        suz: None,
        adet: 0,
    };
    app.set_library(model(raf(16)));
    app.set_library_pinned(2);
    app.set_library_fixed(1);
    let ev = ui.global::<HomeState>();
    ev.set_status(1);
    let raflar = |n| {
        model(vec![
            Shelf {
                title: "Tekrar dinle".into(),
                items: kartlar(n, true),
            },
            Shelf {
                title: "Sana özel".into(),
                items: kartlar(12, true),
            },
            Shelf {
                title: "Yeni çıkanlar".into(),
                items: kartlar(9, true),
            },
        ])
    };
    ev.set_shelves(raflar(12));
    let pages = ui.global::<Pages>();
    pages.set_playing_key("ornek0".into());
    pages.set_playing_card_kind("local".into());
    pages.set_playing_card_id("Gece yolu".into());
    let theme = ui.global::<Theme>();
    theme.set_classic_dark_board(slint::Color::from_rgb_u8(42, 55, 132));
    theme.set_classic_light_board(slint::Color::from_rgb_u8(244, 217, 204));
    s.calan(0);
    s.liste("Gece yolu");
    let d = ui.global::<DetailState>();
    d.set_dl_label("İndir".into());
    let now = ui.global::<NowState>();
    now.set_chords_enabled(true);
    now.set_reading_available(true);
    s.sayfa(Page::Home);
    s.cek("masa-ana", 1280, 800);
    let denetle = |s: &Sahne, adlar: &[&str]| {
        for ad in adlar {
            assert!(s.var(ad), "denetim yok: {ad}");
        }
    };
    denetle(
        &s,
        &[
            "Ana sayfa",
            "Ara",
            "Kütüphane",
            "Ayarlar",
            "İstatistikler",
            "Geri bildirim gönder",
            "Kitaplığı filtrele",
            "Oluştur",
            "Tekrar dinle",
            "Belki Alışman Lazım",
            "Karıştırarak çal",
            "Önceki",
            "Duraklat",
            "Sonraki",
            "Tekrarla",
            "Şarkı konumu",
            "Sözler",
            "Şarkı seçenekleri",
            "Cihazlar",
            "Sıradakiler",
            "Sesi kapat",
            "Ses",
            "Çalma araçları",
        ],
    );
    let sheet = ui.global::<flowy_app::OptionSheet>();
    s.bas("Oluştur");
    assert_eq!(sheet.get_owner(), "sidebar-create");
    assert_eq!(
        sheet
            .get_options()
            .iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>(),
        ["Yeni liste", "Yeni klasör", "Liste aktar"]
    );
    sheet.set_open(false);
    for (w, h) in [(1920, 1080), (1100, 800), (900, 720), (640, 600)] {
        s.cek(&format!("masa-ana-{w}"), w, h);
    }
    ayar.set_text_scale(1.2);
    s.cek("masa-ana-120", 1280, 800);
    ayar.set_text_scale(1.0);
    for lang in ["de", "ru", "ja"] {
        slint::select_bundled_translation(lang).unwrap();
        s.cek(&format!("dil-{lang}-ana"), 1280, 800);
        s.sayfa(Page::Playlist);
        s.cek(&format!("dil-{lang}-liste"), 1280, 800);
        s.sayfa(Page::Home);
    }
    slint::select_bundled_translation("tr").unwrap();
    ev.set_shelves(raflar(1));
    s.cek("masa-tek", 1280, 800);
    ev.set_status(3);
    s.cek("masa-bos", 1280, 800);
    ev.set_status(2);
    s.cek("masa-hata", 1280, 800);
    denetle(&s, &["Yeniden dene", "Kitaplığın"]);
    ev.set_status(1);
    ev.set_shelves(raflar(12));
    pages.set_offline(true);
    s.cek("masa-cevrimdisi", 1280, 800);
    denetle(&s, &["Bağlantı bekleniyor"]);
    pages.set_offline(false);
    app.set_sleep_active(true);
    app.set_sleep_text("24 dk".into());
    s.bas("Çalma araçları");
    s.cek("masa-araclar", 1280, 800);
    denetle(
        &s,
        &[
            "Çalma hızı",
            "Ton (yarım ton)",
            "Ses efekti",
            "A-B döngü",
            "Ekolayzer ayarları",
            "Uyku zamanlayıcısı 24 dk",
            "Şimdi çalan paneli",
            "Mini oynatıcı",
            "Hız ve tonu sıfırla",
        ],
    );
    // Geniş çubukta Sözler ve Cihazlar çubuktadır; panel onları yinelemez.
    assert!(!s.var("A noktası"));
    s.bas("Ses efekti");
    denetle(&s, &["Su altı", "Koro"]);
    s.cek("masa-araclar-efekt", 1280, 800);
    s.bas("A-B döngü");
    denetle(&s, &["A noktası", "B noktası"]);
    s.bas("Seçenekler");
    denetle(
        &s,
        &[
            "Yavaş + reverb",
            "Hızlı",
            "Ton korunsun",
            "Hızı ve efekti hatırla",
        ],
    );
    s.cek("masa-araclar-secenek", 1280, 800);
    // Dar çubukta yeri kalmayanlar panelde durur.
    s.cek("masa-araclar-640", 640, 600);
    denetle(&s, &["Sözler", "Cihazlar", "Şarkı seçenekleri"]);
    s.tus(Key::Escape);
    assert!(!ui.global::<flowy_app::AudioState>().get_tune_open());
    app.set_sleep_active(false);
    for light in [false, true] {
        ayar.set_light_theme(light);
        let ek = if light { "-acik" } else { "" };
        s.sayfa(Page::Home);
        if light {
            s.cek(&format!("masa-ana{ek}"), 1280, 800);
        }
        s.sayfa(Page::Playlist);
        s.cek(&format!("masa-liste{ek}"), 1280, 800);
        denetle(
            &s,
            &[
                "Sırala: Eklenme tarihi ↑",
                "Listede ara",
                "Diğer seçenekler",
                "Karıştırarak çal",
                "İndir",
                "Sabitlemeyi kaldır",
                "Paylaş",
            ],
        );
        s.bas("Sırala: Eklenme tarihi ↑");
        assert_eq!(sheet.get_owner(), "detail-sort");
        assert_eq!(sheet.get_split(), 5);
        sheet.set_open(false);
        s.bas("Diğer seçenekler");
        assert_eq!(sheet.get_owner(), "classic-list");
        for label in [
            "Yinelenenleri bul",
            "Listeyi zenginleştir",
            "Çalma listesini dışa aktar",
            "Ekle",
            "Düzenle",
            "Yeniden adlandır",
        ] {
            assert!(sheet.get_options().iter().any(|x| x.as_str() == label));
        }
        sheet.set_open(false);
        s.sayfa(Page::NowPlaying);
        s.cek(&format!("masa-calan{ek}"), 1280, 800);
        denetle(
            &s,
            &[
                "Paylaş",
                "Söz kartı",
                "Tam ekran sözler",
                "Sözleri 0,1 saniye öne al",
                "Sözleri 0,1 saniye geciktir",
                "Enstrüman",
                "Okunuş",
            ],
        );
    }
    ayar.set_light_theme(false);
    s.sayfa(Page::Playlist);
    d.set_title(
        "Çok uzun bir çalma listesi adı, birden fazla satıra sığmayan uzun bir örnek"
            .repeat(3)
            .into(),
    );
    s.cek("masa-uzun", 900, 720);
    s.liste("Gece yolu");
    let phone = ui.global::<Phone>();
    phone.set_enabled(true);
    phone.set_active(true);
    ayar.set_titlebar(false);
    for (ek, w, h) in [("", 390, 844), ("-360", 360, 640), ("-yatay", 844, 390)] {
        phone.set_landscape(w > h);
        s.sayfa(Page::Home);
        s.cek(&format!("tel-ana{ek}"), w, h);
        if w < h {
            denetle(
                &s,
                &[
                    "Ana sayfa",
                    "Ara",
                    "Kütüphane",
                    "Ayarlar",
                    "İstatistikler",
                    "Duraklat",
                ],
            );
        }
        s.sayfa(Page::Playlist);
        s.cek(&format!("tel-liste{ek}"), w, h);
        if w < h {
            denetle(
                &s,
                &[
                    "Listede ara",
                    "Düzenle",
                    "Diğer seçenekler",
                    "Paylaş",
                    "Karıştırarak çal",
                ],
            );
        }
        phone.set_now_open(true);
        s.cek(&format!("tel-calan{ek}"), w, h);
        denetle(
            &s,
            &[
                "Önceki",
                "Sonraki",
                "Tekrarla",
                "Uyku zamanlayıcısı",
                "Çalma araçları",
                "Paylaş",
                "Cihazlar",
                "Kuyruk",
            ],
        );
        phone.set_now_open(false);
    }
    phone.set_landscape(false);
    ayar.set_light_theme(true);
    s.sayfa(Page::Home);
    s.cek("tel-ana-acik", 390, 844);
}

fn masaustu(s: &mut Sahne, raflar: &dyn Fn(bool) -> ModelRc<Shelf>) {
    s.sayfa(Page::Home);
    s.cek("masa-ana", 1280, 800);
    for ad in [
        "Çalar",
        "Kitaplığın",
        "Duraklat",
        "Şarkı konumu",
        "Sıradakiler",
        "Oluştur",
    ] {
        assert!(s.var(ad), "ana sayfada yok: {ad}");
    }
    // Sandık, bölme, ızgara ve klasör denetimleri gerçekten iş görür.
    s.boyut(1280, 800);
    s.otur();
    let g = |s: &Sahne| {
        let p = s.ui.global::<Plakci>();
        (
            p.get_bolme(),
            p.get_sira(),
            p.get_acik_klasor(),
            p.get_hepsi(),
        )
    };
    assert_eq!(g(s), (0, 11, 0, false));
    let acilan_plak = Rc::new(std::cell::RefCell::new(String::new()));
    let kayit = acilan_plak.clone();
    s.ui.global::<Pages>()
        .on_open_card(move |card| *kayit.borrow_mut() = card.id.to_string());
    s.tikla("THE BOOK, YOASOBI", false);
    assert_eq!(*acilan_plak.borrow(), "ornek11");
    acilan_plak.borrow_mut().clear();
    s.bas("THE BOOK, YOASOBI");
    assert_eq!(*acilan_plak.borrow(), "ornek11");
    acilan_plak.borrow_mut().clear();
    s.tikla("THE BOOK, YOASOBI", true);
    assert_eq!(g(s).1, 12);
    assert!(acilan_plak.borrow().is_empty());
    s.bas("Önceki plak");
    s.bas("Sonraki plak");
    assert_eq!(g(s), (0, 12, 0, false));
    s.bas("Önceki plak");
    s.bas("Yolculuk, 2 liste");
    assert_eq!(g(s), (0, 11, 3, false));
    s.bas("Yolculuk, 2 liste");
    s.bas("Yeni çıkanlar");
    assert_eq!(g(s), (1, 0, 0, false));
    s.bas("Hepsini göster");
    assert_eq!(g(s), (1, 0, 0, true));
    s.bas("Sandığa dön");
    s.boyut(640, 660);
    s.otur();
    s.bas("Hepsini göster");
    assert!(g(s).3);
    s.bas("Sandığa dön");
    s.boyut(1280, 800);
    s.ui.global::<Plakci>().set_bolme(0);
    s.ui.global::<Plakci>().set_sira(11);
    let acilan = Rc::new(std::cell::RefCell::new(String::new()));
    let kayit = acilan.clone();
    s.ui.global::<AppState>()
        .on_navigate(move |_, id| *kayit.borrow_mut() = id.to_string());
    s.bas("Rock, 124 şarkı");
    assert_eq!(*acilan.borrow(), "local:Rock");

    s.ui.global::<Settings>().set_light_theme(true);
    s.cek("masa-ana-acik", 1280, 800);
    s.ui.global::<Settings>().set_light_theme(false);
    s.cek("masa-ana-640", 640, 800);
    for ad in ["Albümler", "İndirilenler"] {
        assert!(s.var(ad), "dar rafta süzgeç yok: {ad}");
    }
    s.cek("masa-ana-900", 900, 800);
    s.cek("masa-ana-1920", 1920, 1080);
    s.cek("masa-ana-alcak", 1280, 660);
    s.ui.global::<Plakci>().set_acik_klasor(3);
    s.cek("masa-ana-klasor", 1280, 800);
    s.ui.global::<Plakci>().set_acik_klasor(0);
    s.ui.global::<Plakci>().set_bolme(2);
    s.cek("masa-ana-90plak", 1280, 800);
    s.ui.global::<Plakci>().set_bolme(4);
    s.ui.global::<Plakci>().set_sira(0);
    s.cek("masa-ana-tekplak", 1280, 800);
    s.ui.global::<Plakci>().set_bolme(0);
    s.ui.global::<Plakci>().set_sira(11);
    s.ui.global::<Plakci>().set_hepsi(true);
    s.cek("masa-ana-hepsi", 1280, 800);
    s.ui.global::<Plakci>().set_hepsi(false);
    s.ui.global::<Settings>().set_text_scale(1.2);
    s.cek("masa-ana-yazi120", 1280, 800);
    s.sayfa(Page::NowPlaying);
    s.cek("masa-calan-yazi120", 1280, 800);
    s.sayfa(Page::Playlist);
    s.cek("masa-liste-yazi120", 1280, 800);
    s.ui.global::<Settings>().set_text_scale(1.0);

    s.cek("masa-liste", 1280, 800);
    for ad in [
        "Karıştırarak çal",
        "Diğer seçenekler",
        "Çalma listesini dışa aktar",
    ] {
        assert!(s.var(ad), "listede yok: {ad}");
    }
    s.ui.global::<Settings>().set_light_theme(true);
    s.cek("masa-liste-acik", 1280, 800);
    s.ui.global::<Settings>().set_light_theme(false);
    s.cek("masa-liste-640", 640, 800);
    s.ui.global::<Plakci>().set_panel_acik(true);
    s.cek("masa-liste-640-panel", 640, 800);
    s.ui.global::<Plakci>().set_panel_acik(false);
    s.boyut(640, 800);
    s.otur();
    s.bas("Diğer araçlar");
    assert!(s.var("Mini oynatıcıyı aç"));
    s.cek("masa-liste-640-araclar", 640, 800);
    s.bas("Flowy");
    let p = s.ui.global::<Plakci>();
    assert!(p.get_logo_acik() && p.get_araclar_acik());
    s.tus(Key::Escape);
    assert!(!p.get_logo_acik() && p.get_araclar_acik());
    s.tus(Key::Return);
    assert!(p.get_logo_acik());
    s.tus(Key::Escape);
    s.tus(Key::Escape);
    assert!(!p.get_araclar_acik());
    s.tus(Key::Return);
    assert!(p.get_araclar_acik());
    s.tus(Key::Escape);
    s.cek("masa-liste-900", 900, 800);
    s.cek("masa-liste-1920", 1920, 1080);
    s.liste("Pazar sabahları evde çalan uzun adlı eski şarkılar listesi");
    s.calan(2);
    s.cek("masa-liste-uzunad", 1280, 800);
    s.sayfa(Page::Home);
    s.cek("masa-ana-uzunad", 1280, 800);
    s.sayfa(Page::NowPlaying);
    s.cek("masa-calan-uzunad", 1280, 800);
    s.calan(0);
    s.liste("Gece yolu");

    s.cek("masa-calan", 1280, 800);
    for ad in [
        "Sözler",
        "Sıradakiler",
        "Sanatçı",
        "Benzer",
        "Paylaş: bağlantıyı kopyala",
    ] {
        assert!(s.var(ad), "çalan sayfasında yok: {ad}");
    }
    s.ui.global::<Settings>().set_light_theme(true);
    s.cek("masa-calan-acik", 1280, 800);
    s.ui.global::<Settings>().set_light_theme(false);
    s.cek("masa-calan-640", 640, 800);
    s.cek("masa-calan-900", 900, 800);
    s.cek("masa-calan-1920", 1920, 1080);
    s.cek("masa-calan-alcak", 1280, 660);
    s.ui.global::<AppState>().set_queue_open(true);
    s.cek("masa-calan-sira", 1280, 800);
    s.ui.global::<AppState>().set_queue_open(false);
    s.ui.global::<NowState>().set_lyrics_visible(false);
    s.cek("masa-calan-sozsuz", 1280, 800);
    s.ui.global::<NowState>().set_lyrics_visible(true);

    s.sayfa(Page::Settings);
    s.cek("masa-ayarlar", 1280, 800);
    s.sayfa(Page::Home);

    s.ui.global::<AppState>().set_panel_open(false);

    // Diller: üst sıra ve pikap taşmaz.
    for dil in ["en", "es", "de", "pt-BR", "fr", "ru", "ja"] {
        i18n::select(dil).expect("dil");
        s.ui.global::<Settings>().set_japanese_font(dil == "ja");
        s.sayfa(Page::Home);
        s.cek(&format!("dil-{dil}-ana"), 1280, 800);
        s.sayfa(Page::Playlist);
        s.cek(&format!("dil-{dil}-liste"), 1280, 800);
    }
    i18n::select("tr").expect("dil");
    s.ui.global::<Settings>().set_japanese_font(false);
    s.sayfa(Page::Home);

    // Durumlar.
    let app = s.ui.global::<AppState>().get_library();
    s.ui.global::<Pages>().set_offline(true);
    s.cek("masa-ana-cevrimdisi", 1280, 800);
    s.ui.global::<Pages>().set_offline(false);
    s.ui.global::<HomeState>().set_shelves(raflar(false));
    s.kapaksiz_calan();
    s.cek("masa-ana-kapaksiz", 1280, 800);
    s.calan(0);
    s.ui.global::<HomeState>().set_shelves(ModelRc::default());
    s.ui.global::<HomeState>().set_status(0);
    s.cek("masa-ana-yukleniyor", 1280, 800);
    s.ui.global::<HomeState>().set_status(2);
    s.ui.global::<HomeState>()
        .set_message("Bağlantı kurulamadı. (örnek ileti)".into());
    s.cek("masa-ana-hata", 1280, 800);
    s.bosalt();
    s.ui.global::<AppState>().set_library(model(raf(1)));
    s.ui.global::<AppState>().set_library_pinned(1);
    flowy_app::plakci::raf_tazele(&s.ui);
    s.ui.global::<HomeState>().set_status(4);
    s.cek("masa-bos", 1280, 800);
    assert!(s.var("Tür ve sanatçı seç"));
    s.ui.global::<Plakci>().set_secici(true);
    s.cek("masa-bos-secici", 1280, 800);
    s.ui.global::<Plakci>().set_secici(false);
    s.sayfa(Page::NowPlaying);
    s.cek("masa-calan-bos", 1280, 800);
    s.sayfa(Page::Home);

    s.ui.global::<AppState>().set_library(app);
    s.ui.global::<AppState>().set_library_pinned(2);
    flowy_app::plakci::raf_tazele(&s.ui);
    s.ui.global::<HomeState>().set_status(1);
    s.ui.global::<HomeState>().set_shelves(raflar(true));
    s.calan(0);
}

fn plak_saati(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    let soz = s.ui.global::<NowState>();
    let onceki = app.get_now();
    let ritim = ayar.get_rhythm_pulse();
    let zemin = ayar.get_ambient_background();
    let mevsim = ayar.get_seasonal_effect();
    ayar.set_rhythm_pulse(false);
    ayar.set_ambient_background(false);
    ayar.set_seasonal_effect(0);
    ayar.set_motion_level(2);
    s.otur();
    let ilk = app.get_ambient_phase();
    s.otur();
    assert!(app.get_ambient_phase() > ilk);
    let durdu = || {
        s.otur();
        let an = app.get_ambient_phase();
        s.otur();
        assert_eq!(app.get_ambient_phase(), an);
    };
    soz.set_fullscreen(true);
    durdu();
    soz.set_fullscreen(false);
    app.set_window_minimized(true);
    durdu();
    app.set_window_minimized(false);
    app.set_now(NowPlayingView {
        playing: false,
        ..onceki.clone()
    });
    durdu();
    app.set_now(onceki);
    ayar.set_motion_level(0);
    durdu();
    ayar.set_rhythm_pulse(ritim);
    ayar.set_ambient_background(zemin);
    ayar.set_seasonal_effect(mevsim);
}

fn serit_siniri(s: &Sahne) {
    s.boyut(1280, 800);
    let app = s.ui.global::<AppState>();
    let onceki = app.get_library();
    let p = s.ui.global::<Plakci>();
    app.set_library(model(raf(80)));
    flowy_app::plakci::raf_tazele(&s.ui);
    s.otur();
    let raf = p.get_raf();
    for row in raf.iter().filter(|r| r.tur != 1) {
        p.invoke_serit_iste(row.index);
    }
    let sayi = || raf.iter().filter(|r| r.serit.size().width > 0).count();
    assert_eq!(sayi(), 64);
    assert_eq!(raf.row_data(0).unwrap().serit.size().width, 0);
    p.invoke_serit_iste(0);
    assert!(raf.row_data(0).unwrap().serit.size().width > 0);
    assert_eq!(sayi(), 64);
    s.ui.global::<Theme>().set_kind(0);
    s.otur();
    assert_eq!(sayi(), 0);
    app.set_library(onceki);
    flowy_app::plakci::onizle(&s.ui);
    s.otur();
    assert!(p.get_raf().row_count() > 0);
}

fn telefon(s: &mut Sahne) {
    let ac = |s: &Sahne, w: u32, h: u32| {
        s.boyut(w, h);
        let p = s.ui.global::<Phone>();
        p.set_enabled(true);
        p.set_active(true);
        p.set_landscape(w > h);
        s.ui.global::<Settings>().set_titlebar(false);
    };
    for (ek, w, h) in [
        ("", 390, 844),
        ("-360", 360, 640),
        ("-430", 430, 932),
        ("-yatay", 844, 390),
    ] {
        ac(s, w, h);
        s.sayfa(Page::Home);
        s.cek(&format!("tel-ana{ek}"), w, h);
        s.sayfa(Page::Playlist);
        s.cek(&format!("tel-liste{ek}"), w, h);
        s.ui.global::<Phone>().set_now_open(true);
        s.cek(&format!("tel-calan{ek}"), w, h);
        s.ui.global::<Phone>().set_now_open(false);
    }
    ac(s, 390, 844);
    s.sayfa(Page::Home);
    s.otur();
    let acilan = Rc::new(std::cell::RefCell::new(String::new()));
    let kayit = acilan.clone();
    s.ui.global::<Pages>()
        .on_open_card(move |card| *kayit.borrow_mut() = card.id.to_string());
    for _ in 0..32 {
        s.tus(Key::Tab);
        s.tus(Key::RightArrow);
        if s.var("Ele Güne Karşı, MFÖ") {
            break;
        }
    }
    assert!(s.var("Ele Güne Karşı, MFÖ"));
    s.tus(Key::PageDown);
    s.tus(Key::Return);
    assert_eq!(*acilan.borrow(), "ornek11");
    s.tus(Key::PageUp);
    s.tus(Key::LeftArrow);
    s.tus(Key::Return);
    assert_eq!(*acilan.borrow(), "ornek0");
    s.ui.global::<Settings>().set_light_theme(true);
    s.cek("tel-ana-acik", 390, 844);
    s.ui.global::<Settings>().set_light_theme(false);
    s.ui.global::<Settings>().set_text_scale(1.2);
    s.cek("tel-ana-yazi120", 390, 844);
    s.ui.global::<Phone>().set_now_open(true);
    s.cek("tel-calan-yazi120", 390, 844);
    s.ui.global::<Settings>().set_text_scale(1.0);
    s.ui.global::<NowState>().set_fullscreen(true);
    s.cek("tel-sozler", 390, 844);
    s.ui.global::<NowState>().set_fullscreen(false);
    s.ui.global::<NowState>().set_lyrics_kind(3);
    s.cek("tel-calan-sozsuz", 390, 844);
    s.ui.global::<Phone>().set_now_open(false);
    s.liste("Pazar sabahları evde çalan uzun adlı eski şarkılar listesi");
    s.sayfa(Page::Playlist);
    s.cek("tel-liste-uzunad", 390, 844);
    s.sayfa(Page::Home);
    s.ui.global::<Pages>().set_offline(true);
    s.cek("tel-ana-cevrimdisi", 390, 844);
    s.ui.global::<Pages>().set_offline(false);
    let raflar = s.ui.global::<HomeState>().get_shelves();
    s.ui.global::<HomeState>().set_shelves(model(vec![Shelf {
        title: "Tekrar dinle".into(),
        items: kartlar(7, false),
    }]));
    s.cek("tel-ana-kapaksiz", 390, 844);
    s.ui.global::<HomeState>().set_shelves(ModelRc::default());
    s.ui.global::<HomeState>().set_status(0);
    s.cek("tel-ana-yukleniyor", 390, 844);
    s.ui.global::<HomeState>().set_status(1);
    s.ui.global::<HomeState>().set_shelves(raflar);
    // Çalan şarkının kapağı yok: göbek düz etiket.
    s.kapaksiz_calan();
    s.ui.global::<Phone>().set_now_open(true);
    s.cek("tel-calan-kapaksiz", 390, 844);
    s.ui.global::<Phone>().set_now_open(false);
    s.bosalt();
    s.ui.global::<HomeState>().set_shelves(ModelRc::default());
    s.ui.global::<HomeState>().set_status(2);
    s.ui.global::<HomeState>()
        .set_message("Bağlantı kurulamadı. (örnek ileti)".into());
    s.cek("tel-ana-hata", 390, 844);
    s.ui.global::<AppState>().set_library(model(raf(1)));
    flowy_app::plakci::raf_tazele(&s.ui);
    s.ui.global::<HomeState>().set_status(4);
    s.cek("tel-bos", 390, 844);
}

#[test]
fn automatic_shots() {
    use flowy_app::images::automatic::draw;
    use flowy_app::pages::automatic::{card, description, status, updated};
    use flowy_core::{ListId, ListState, ListView};
    use image::imageops::{FilterType, overlay, resize};

    let Some(dir) = std::env::var_os("FLOWY_OTOLIST_DIR").map(PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).expect("dizin");
    let yuzey = Rc::new(OnceCell::new());
    slint::platform::set_platform(Box::new(Zemin(yuzey.clone()))).expect("platform");
    let ui = AppWindow::new().expect("pencere");
    slint::select_bundled_translation("tr").expect("Türkçe");
    flowy_app::plakci::eszamanli(true);
    flowy_app::plakci::wire(&ui);
    flowy_app::plakci::onizle(&ui);
    ui.global::<Settings>().set_motion_level(0);
    ui.global::<UpdateState>().set_banner(false);
    ui.global::<AppState>().set_core_ready(true);
    ui.show().expect("göster");
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let mut s = Sahne {
        yuzey: yuzey.get().unwrap().clone(),
        ui,
        dizin: Some(dir.clone()),
        suz: None,
        adet: 0,
    };
    let ids = [
        ListId::WeeklyDiscovery,
        ListId::DailyMix(1),
        ListId::DailyMix(2),
        ListId::DailyMix(3),
        ListId::DailyMix(4),
        ListId::DailyMix(5),
        ListId::DailyMix(6),
        ListId::NewReleases,
        ListId::Moment,
        ListId::OnRepeat,
        ListId::ArtistMix,
        ListId::OnceLoved,
        ListId::ForgottenLikes,
    ];
    let mut sheet = image::RgbaImage::from_pixel(680, 13 * 424, image::Rgba([238, 238, 235, 255]));
    let mut cards = Vec::new();
    for (i, id) in ids.into_iter().enumerate() {
        let photo = kapak(i, 256).to_rgba8().unwrap();
        let source = image::RgbaImage::from_raw(256, 256, photo.as_bytes().to_vec()).unwrap();
        let art = draw(id, Some(&source));
        for (x, px) in [(16, 48), (84, 160), (264, 400)] {
            let tile = resize(&art, px, px, FilterType::Lanczos3);
            overlay(&mut sheet, &tile, x, i as i64 * 424 + (424 - px as i64) / 2);
        }
        let mut view = ListView {
            id,
            title_key: id.title_key(),
            content: Default::default(),
            state: ListState::Ready,
            period: 20123,
            refreshed_at_ms: Some(0),
            refresh_failed: false,
        };
        if id == ListId::ArtistMix {
            view.content.artists.push("Sezen Aksu".into());
        }
        let mut item = card(&view);
        item.art = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            art.as_raw(),
            art.width(),
            art.height(),
        ));
        cards.push(item);
    }
    sheet.save(dir.join("kapaklar.png")).unwrap();
    s.calan(0);
    s.liste("Haftalık Keşif");
    let d = s.ui.global::<DetailState>();
    let weekly = ListView {
        id: ListId::WeeklyDiscovery,
        title_key: ListId::WeeklyDiscovery.title_key(),
        content: Default::default(),
        state: ListState::Ready,
        period: 20123,
        refreshed_at_ms: Some(0),
        refresh_failed: true,
    };
    d.set_kind("automatic".into());
    d.set_eyebrow("".into());
    d.set_local(false);
    d.set_selectable(false);
    d.set_source_active(false);
    d.set_art(cards[0].art.clone());
    d.set_subtitle(description(&weekly).into());
    d.set_meta(updated(9 * 3_600_000 + 12 * 60_000, 10 * 3_600_000, 0).into());
    drop(d);
    s.ui.global::<HomeState>().set_status(1);
    let ui = s.ui.clone_strong();
    for (theme, style) in [(0, "klasik"), (1, "plakci")] {
        s.ui.global::<Theme>().set_kind(theme);
        for light in [false, true] {
            s.ui.global::<Settings>().set_light_theme(light);
            let tone = if light { "acik" } else { "koyu" };
            for (w, h) in [(1280, 800), (640, 800), (390, 844), (360, 640)] {
                let phone = s.ui.global::<Phone>();
                phone.set_enabled(w < 500);
                phone.set_active(w < 500);
                phone.set_landscape(false);
                s.ui.global::<Settings>().set_titlebar(w >= 500);
                let label = format!("{style}-{tone}-{w}");
                s.sayfa(Page::Home);
                let home = ui.global::<HomeState>();
                home.set_automatic_hint("".into());
                home.set_shelves(model(vec![Shelf {
                    title: "Senin için".into(),
                    items: model(cards.clone()),
                }]));
                s.cek(&format!("{label}-ana"), w, h);
                home.set_automatic_hint("Listelerin için 7 şarkı daha dinle.".into());
                home.set_shelves(model(vec![Shelf {
                    title: "Senin için".into(),
                    items: model(vec![]),
                }]));
                s.cek(&format!("{label}-az"), w, h);
                s.sayfa(Page::Playlist);
                s.ui.global::<AppState>()
                    .set_route_id("automatic:weekly_discovery".into());
                let detail = ui.global::<DetailState>();
                detail.set_automatic_status("".into());
                s.cek(&format!("{label}-liste"), w, h);
                detail.set_automatic_status(status(&weekly, false).into());
                s.cek(&format!("{label}-hata"), w, h);
            }
        }
    }
    assert_eq!(s.adet, 64);
}
