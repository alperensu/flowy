//! Sürükle-bırak görünümü: başsız (yazılım çizicili) Slint testi, pencere açılmaz. Sürükleme
//! durumu `Drag` global'ına doğrudan yazılır; bırakma alanlarının vurgusu, açılan aralık ve
//! hayalet çizilir, yerleşim ölçülür. `FLOWY_RENDER_DIR` verilirse her durumun PNG'si oraya yazılır.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use flowy_app::{
    Animations, AppState, AppWindow, CardItem, DetailState, Drag, LibraryState, NowPlayingView,
    Page, Pages, QueueItem, SearchState, Settings, SidebarItem, TrackRow,
};
use i_slint_backend_testing::{ElementHandle, ElementQuery};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, update_timers_and_animations};
use slint::{
    ComponentHandle, Image, ModelRc, PhysicalSize, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer,
    VecModel,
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

fn row(i: usize, title: &str, artist: &str) -> TrackRow {
    TrackRow {
        key: format!("k{i}").into(),
        number: (i + 1).to_string().into(),
        title: title.into(),
        artist: artist.into(),
        album: "Gece Yarısı".into(),
        duration: "3:2".to_string().into(),
        ..Default::default()
    }
}

const SONGS: [(&str, &str); 10] = [
    ("Ay Işığında", "Mavi Dalga"),
    ("Kumsalda Akşam", "Deniz Feneri"),
    ("Şehrin Işıkları", "Gece Treni"),
    ("Rüzgârın Sesi", "Kuzey"),
    ("Sonbahar", "Yaprak"),
    ("Yolculuk", "Uzak Kıyılar"),
    ("İlk Kar", "Beyaz Orman"),
    ("Sabah Kahvesi", "Pencere"),
    ("Eski Plak", "Gramofon"),
    ("Son Tren", "Gece Treni"),
];

fn rows() -> Vec<TrackRow> {
    SONGS
        .iter()
        .enumerate()
        .map(|(i, (t, a))| row(i, t, a))
        .collect()
}

fn rect(h: &ElementHandle) -> (f32, f32, f32, f32) {
    let p = h.absolute_position();
    let s = h.size();
    (p.x, p.y, s.width, s.height)
}

fn find(ui: &AppWindow, type_name: &str) -> Vec<(f32, f32, f32, f32)> {
    let mut out: Vec<(f32, f32, f32, f32)> = Vec::new();
    for h in ElementQuery::from_root(ui)
        .match_descendants()
        .match_type_name(type_name)
        .find_all()
    {
        let r = rect(&h);
        if r.2 > 0.0 && r.3 > 0.0 && !out.contains(&r) {
            out.push(r);
        }
    }
    out.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.total_cmp(&b.0)));
    out
}

fn settle(window: &MinimalSoftwareWindow, w: u32, h: u32) {
    for _ in 0..4 {
        update_timers_and_animations();
        render(window, w, h, "");
    }
}

fn render(window: &MinimalSoftwareWindow, w: u32, h: u32, name: &str) {
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    let Some(dir) = std::env::var("FLOWY_RENDER_DIR")
        .ok()
        .filter(|_| !name.is_empty())
    else {
        return;
    };
    let mut raw = Vec::with_capacity(buf.len() * 3);
    for p in &buf {
        raw.extend_from_slice(&[p.r, p.g, p.b]);
    }
    let img = image::RgbImage::from_raw(w, h, raw).expect("görüntü");
    img.save(format!("{dir}/{name}.png"))
        .expect("png yazılamadı");
}

fn drag(ui: &AppWindow, kind: &str, list: &str, index: i32, title: &str, sub: &str, count: i32) {
    let d = ui.global::<Drag>();
    d.set_kind(kind.into());
    d.set_list(list.into());
    d.set_index(index);
    d.set_title(title.into());
    d.set_subtitle(sub.into());
    d.set_count(count);
    d.set_multi(count > 1);
    d.set_active(true);
}

fn point(ui: &AppWindow, x: f32, y: f32) {
    let d = ui.global::<Drag>();
    d.set_x(x);
    d.set_y(y);
    // Gerçek uygulamada sürücü (drag.rs) her karede yazar.
    d.set_over_queue(ui.invoke_autoscroll_over_queue(x, y));
}

fn stop(ui: &AppWindow) {
    let d = ui.global::<Drag>();
    d.set_active(false);
    d.set_target("".into());
    d.set_owner("".into());
    d.set_gap(-1);
    d.set_over_queue(false);
}

#[test]
fn drag_states_render_cleanly() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = AppWindow::new().expect("pencere");
    flowy_app::plakci::wire(&ui);
    ui.global::<Settings>().set_motion_level(0);
    ui.show().expect("göster");
    let app = ui.global::<AppState>();
    let lists: Vec<SidebarItem> = ["Gece", "Yol", "Sabah Kahvesi", "Spor", "Top 20"]
        .iter()
        .enumerate()
        .map(|(i, n)| SidebarItem {
            kind: "playlist".into(),
            id: format!("local:{}", i + 1).into(),
            title: (*n).into(),
            subtitle: "12 şarkı".into(),
            menu_id: (i + 1).to_string().into(),
            // İlk üçü sabitlenmiş (sürüklenerek sıralanır), kalanı karışık listede.
            pinned: i < 3,
            section: if i < 3 { 0 } else { 1 },
            ..Default::default()
        })
        .collect();
    // Birleşik kitaplık modeli: Beğenilenler yerinde, sonra sıralanan sabitlenenler, sonra
    // oynatma sırasıyla karışık liste.
    let mut library = vec![SidebarItem {
        kind: "liked".into(),
        id: "liked".into(),
        title: "Beğenilen şarkılar".into(),
        subtitle: "".into(),
        pinned: true,
        ..Default::default()
    }];
    library.extend(lists);
    app.set_library(model(library));
    app.set_library_pinned(4);
    app.set_library_fixed(1);
    let s = ui.global::<SearchState>();
    s.set_text("gece".into());
    s.set_result_query("gece".into());
    s.set_status(2);
    s.set_tab(0);
    s.set_tracks(model(rows()));
    s.set_has_album(true);
    s.set_tab_counts(model(vec![10, 0, 0, 0]));

    for (w, h) in [(1280u32, 800u32), (1920, 1080)] {
        window.set_size(PhysicalSize::new(w, h));
        // 1) Aramadan bir şarkı kenar çubuğundaki listeye.
        app.set_page(Page::Search);
        settle(&window, w, h);
        let side = find(&ui, "LibraryRow");
        // İstatistikler girişi kenar çubuğuna bir satır ekledi: 1280x800'de beş satır görünür.
        let min_rows = if h == 800 { 5 } else { 6 };
        assert!(side.len() >= min_rows, "kenar çubuğu satırları: {side:?}");
        let target = side[1]; // Gece (0: beğenilenler)
        drag(&ui, "track", "search", 2, SONGS[2].0, SONGS[2].1, 1);
        point(&ui, target.0 + 60.0, target.1 + target.3 / 2.0);
        settle(&window, w, h);
        let d = ui.global::<Drag>();
        assert_eq!(d.get_target().as_str(), "playlist", "{w}");
        assert_eq!(d.get_target_id().as_str(), "local:1");
        render(&window, w, h, &format!("surukle-sarki-listeye-{w}"));
        // Beğenilenler.
        point(&ui, side[0].0 + 60.0, side[0].1 + side[0].3 / 2.0);
        settle(&window, w, h);
        assert_eq!(d.get_target().as_str(), "liked");
        // Çalar çubuğu.
        point(&ui, w as f32 / 2.0, h as f32 - 50.0);
        settle(&window, w, h);
        assert_eq!(d.get_target().as_str(), "player");
        render(&window, w, h, &format!("surukle-calar-cubugu-{w}"));
        stop(&ui);

        // 2) Sabitlenenlerin sırası: "Gece" (sabitlenenlerde 0.) Yol ile Sabah arasına.
        settle(&window, w, h);
        let side = find(&ui, "LibraryRow");
        drag(&ui, "sidebar", "sidebar", 0, "Gece", "12 şarkı", 1);
        let r = side[3]; // Sabah (beğenilenler, Gece, Yol, Sabah)
        point(&ui, r.0 + 60.0, r.1 + 4.0);
        settle(&window, w, h);
        assert_eq!(d.get_target().as_str(), "gap");
        assert_eq!(d.get_target_id().as_str(), "sidebar");
        assert_eq!(d.get_gap(), 2);
        render(&window, w, h, &format!("surukle-kenar-sira-{w}"));
        stop(&ui);
    }

    // 3) Yerel liste: çoklu seçimle sıralama (1280, 1920 ve en dar 640).
    let det = ui.global::<DetailState>();
    det.set_kind("playlist".into());
    det.set_title("Gece".into());
    det.set_eyebrow("Çalma listen".into());
    det.set_meta("10 şarkı".into());
    det.set_local(true);
    det.set_selectable(true);
    det.set_reorderable(true);
    det.set_has_album(true);
    det.set_tracks(model(rows()));
    let mut sel = vec![false; 10];
    sel[1] = true;
    sel[2] = true;
    sel[4] = true;
    det.set_selected(model(sel));
    det.set_selected_count(3);
    det.set_status(1);
    app.set_route_id("local:1".into());
    app.set_page(Page::Playlist);
    for (w, h) in [(1280u32, 800u32), (1920, 1080), (640, 700)] {
        window.set_size(PhysicalSize::new(w, h));
        settle(&window, w, h);
        let tr = find(&ui, "TrackTableRow");
        assert!(tr.len() >= 5, "{w}: satırlar {tr:?}");
        drag(&ui, "track", "detail", 2, SONGS[2].0, SONGS[2].1, 3);
        // 4. satırın (Rüzgârın Sesi) üst yarısı: bırakma yeri onun önü.
        let r = tr[3];
        point(&ui, r.0 + r.2 / 2.0, r.1 + 6.0);
        settle(&window, w, h);
        assert_eq!(ui.global::<Drag>().get_target().as_str(), "gap", "{w}");
        assert_eq!(ui.global::<Drag>().get_gap(), 3, "{w}");
        render(&window, w, h, &format!("surukle-liste-sira-{w}"));
        stop(&ui);
    }

    // 4) Kuyruk çekmecesi: satır sıralama ve listeden kuyruğa (1280 ve en dar çekmece 640).
    let q: Vec<QueueItem> = SONGS
        .iter()
        .map(|(t, a)| QueueItem {
            title: (*t).into(),
            artist: (*a).into(),
            ..Default::default()
        })
        .collect();
    app.set_queue(model(q));
    app.set_queue_manual(2);
    app.set_queue_open(true);
    for (w, h) in [(1280u32, 800u32), (640, 700)] {
        window.set_size(PhysicalSize::new(w, h));
        settle(&window, w, h);
        let qr = find(&ui, "QueueRow");
        assert!(qr.len() >= 4, "{w}: kuyruk {qr:?}");
        drag(&ui, "queue", "queue", 0, SONGS[0].0, SONGS[0].1, 1);
        let r = qr[3];
        point(&ui, r.0 + r.2 / 2.0, r.1 + r.3 - 6.0);
        settle(&window, w, h);
        let d = ui.global::<Drag>();
        assert!(d.get_over_queue());
        assert_eq!(d.get_target().as_str(), "gap", "{w}");
        assert_eq!(d.get_gap(), 4);
        render(&window, w, h, &format!("surukle-kuyruk-sira-{w}"));
        stop(&ui);

        // Listeden bir şarkı sıradaki satırların arasına: gösterilen araya girer.
        drag(&ui, "track", "detail", 5, SONGS[5].0, SONGS[5].1, 1);
        point(&ui, r.0 + r.2 / 2.0, r.1 + r.3 / 2.0);
        settle(&window, w, h);
        let d = ui.global::<Drag>();
        assert_eq!(d.get_target().as_str(), "insert", "{w}");
        assert_eq!(d.get_gap(), 4);
        render(&window, w, h, &format!("surukle-kuyruga-{w}"));
        stop(&ui);
    }

    // 4b) Kaydırılmış kuyruk: görünür bandın dışına taşan satır kısmı hedef sahiplenmez.
    let long: Vec<QueueItem> = (0..30)
        .map(|i| QueueItem {
            title: format!("Şarkı {i}").into(),
            artist: "Sanatçı".into(),
            ..Default::default()
        })
        .collect();
    app.set_queue(model(long));
    app.set_queue_manual(2);
    app.set_queue_open(true);
    for (w, h) in [(1280u32, 800u32), (1920, 1080)] {
        window.set_size(PhysicalSize::new(w, h));
        settle(&window, w, h);
        let pages = ui.global::<Pages>();
        pages.set_focus_list("queue".into());
        // Satır satır aşağı kaydır; üst kenarda kısmen görünen bir satır oluşunca dur.
        let mut found = None;
        for k in 8..30 {
            pages.set_focus_index(k);
            pages.set_focus_pending(true);
            pages.set_focus_tick(pages.get_focus_tick() + 1);
            settle(&window, w, h);
            let qr = find(&ui, "QueueRow");
            let x = qr[0].0;
            // Kuyruk listesi: satırlarla aynı sütundaki en dar ListView.
            let Some(lv) = find(&ui, "ListView")
                .into_iter()
                .filter(|l| l.0 <= x + 1.0 && x < l.0 + l.2)
                .min_by(|a, b| a.2.total_cmp(&b.2))
            else {
                panic!("{w}: kuyruk listesi bulunamadı");
            };
            // Üst kenardan taşan satır: görünmeyen kısmı listenin üstünde.
            if let Some(r) = qr
                .iter()
                .copied()
                .find(|r| r.1 < lv.1 - 2.0 && r.1 + r.3 > lv.1 + 2.0)
            {
                found = Some((lv, r));
                break;
            }
        }
        let Some((lv, r)) = found else {
            let qr = find(&ui, "QueueRow");
            panic!(
                "{w}: kısmen kaydırılmış satır oluşmadı: {qr:?} {:?}",
                find(&ui, "ListView")
            );
        };
        drag(&ui, "queue", "queue", 24, SONGS[0].0, SONGS[0].1, 1);
        let d = ui.global::<Drag>();
        point(&ui, r.0 + r.2 / 2.0, lv.1 - 2.0);
        settle(&window, w, h);
        assert_ne!(
            d.get_target().as_str(),
            "gap",
            "{w}: gizli kısım hedef aldı"
        );
        point(&ui, r.0 + r.2 / 2.0, lv.1 + 2.0);
        settle(&window, w, h);
        assert_eq!(d.get_target().as_str(), "gap", "{w}");
        render(&window, w, h, &format!("surukle-kuyruk-kaydirilmis-{w}"));
        stop(&ui);
    }
    app.set_queue_open(false);

    // 5) Kütüphane kartı kenar çubuğundaki listeye.
    let cards: Vec<CardItem> = [
        "Gece",
        "Yol",
        "Mavi Dalga",
        "Kuzey Yolu",
        "Akşamüstü",
        "Yaz",
    ]
    .iter()
    .enumerate()
    .map(|(i, t)| CardItem {
        kind: if i < 2 { "local" } else { "album" }.into(),
        id: (i + 1).to_string().into(),
        title: (*t).into(),
        subtitle: "Albüm".into(),
        ..Default::default()
    })
    .collect();
    let lib = ui.global::<LibraryState>();
    lib.set_items(model(cards.clone()));
    lib.set_status(1);
    app.set_page(Page::Library);
    for (w, h) in [(1280u32, 800u32), (1920, 1080)] {
        window.set_size(PhysicalSize::new(w, h));
        settle(&window, w, h);
        let side = find(&ui, "LibraryRow");
        let d = ui.global::<Drag>();
        d.set_card(cards[2].clone());
        drag(&ui, "card", "", -1, "Mavi Dalga", "Albüm", 0);
        let t = side[2]; // Yol
        point(&ui, t.0 + 80.0, t.1 + t.3 / 2.0);
        settle(&window, w, h);
        assert_eq!(d.get_target().as_str(), "playlist");
        assert_eq!(d.get_target_name().as_str(), "Yol");
        render(&window, w, h, &format!("surukle-kart-listeye-{w}"));
        stop(&ui);
    }
    // Bırakma alanları sürükleme bitince kaybolur: hedef kalmaz.
    settle(&window, 1920, 1080);
    assert_eq!(ui.global::<Drag>().get_target().as_str(), "");
}

struct FrameClock {
    window: Rc<MinimalSoftwareWindow>,
    time: Rc<Cell<Duration>>,
}

impl Platform for FrameClock {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.time.get()
    }
}

fn mock_cover(tint: [u8; 3]) -> Image {
    let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(100, 100);
    for (i, p) in pixels.make_mut_slice().iter_mut().enumerate() {
        let shade = ((i % 100 + i / 100) / 5) as u8;
        *p = Rgba8Pixel {
            r: tint[0].saturating_add(shade),
            g: tint[1].saturating_add(shade),
            b: tint[2].saturating_add(shade),
            a: 255,
        };
    }
    Image::from_rgba8(pixels)
}

#[test]
fn jelly_frames_1280() {
    let (w, h) = (1280, 800);
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let time = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(FrameClock {
        window: window.clone(),
        time: time.clone(),
    }))
    .expect("platform");
    let ui = AppWindow::new().expect("pencere");
    flowy_app::plakci::wire(&ui);
    ui.show().expect("göster");
    window.set_size(PhysicalSize::new(w, h));
    let app = ui.global::<AppState>();
    let settings = ui.global::<Settings>();
    let a = ui.global::<Animations>();
    settings.set_motion_level(2);
    a.set_pages(false);
    app.set_page(Page::NowPlaying);
    ui.global::<flowy_app::NowState>().set_lyrics_visible(false);

    let shot = |ms, name| {
        time.set(time.get() + Duration::from_millis(ms));
        update_timers_and_animations();
        render(&window, w, h, name);
    };
    let show_song = |i: usize, color| {
        let (title, artist) = SONGS[i];
        app.set_now(NowPlayingView {
            has_track: true,
            track_key: format!("demo-{i}").into(),
            title: title.into(),
            artist: artist.into(),
            ..Default::default()
        });
        app.set_cover(mock_cover(color));
        app.set_has_cover(true);
    };
    show_song(0, [46, 95, 170]);
    shot(0, "");
    shot(450, "jole-once-sarki-1280");
    show_song(1, [170, 60, 88]);
    shot(0, "");
    shot(56, "jole-sonra-sarki-ara-1280");
    shot(370, "");
    shot(50, "jole-sonra-sarki-1280");
    app.set_page(Page::Search);
    app.set_library(model(vec![SidebarItem {
        kind: "playlist".into(),
        id: "local:1".into(),
        title: "Gece".into(),
        subtitle: "12 şarkı".into(),
        ..Default::default()
    }]));
    let search = ui.global::<SearchState>();
    search.set_text("gece".into());
    search.set_result_query("gece".into());
    search.set_status(2);
    search.set_tracks(model(rows()));
    search.set_has_album(true);
    search.set_tab_counts(model(vec![10, 0, 0, 0]));
    shot(0, "");
    shot(20, "");
    shot(450, "");

    point(&ui, 730.0, 338.0);
    drag(&ui, "track", "search", 2, SONGS[2].0, SONGS[2].1, 1);
    shot(0, "");
    shot(26, "jole-sonra-kaldirma-1280");
    let d = ui.global::<Drag>();
    let pickup = find(&ui, "DragGhost")[0];
    assert!(pickup.2 > 240.0 && pickup.2 < 285.0, "{pickup:?}");
    point(&ui, 843.0, 402.0);
    d.set_lean(0.81);
    d.set_stretch(0.46);
    shot(0, "");
    shot(65, "jole-sonra-hareket-1280");
    let (x, y, _, height) = find(&ui, "LibraryRow")[0];
    point(&ui, x + 70.0, y + height / 2.0);
    shot(0, "");
    shot(140, "jole-sonra-hedef-1280");
    assert_eq!(d.get_target().as_str(), "playlist");
    d.set_destination_x(x + 100.0);
    d.set_destination_y(y + height / 2.0);
    d.set_departure(1);
    d.set_active(false);
    shot(0, "");
    shot(48, "jole-sonra-birakma-1280");
    assert!(d.get_visible());
    a.set_drag(false);
    assert!(!d.get_visible());
}

#[test]
fn animation_options_gate_the_live_properties_individually() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("pencere");
    flowy_app::plakci::wire(&ui);
    let a = ui.global::<Animations>();
    let g = ui.global::<Settings>();
    macro_rules! gate {
        ($set:ident, $ms:ident) => {{
            let original = a.$ms();
            assert!(original > 0, stringify!($ms));
            a.$set(false);
            assert_eq!(a.$ms(), 0, stringify!($ms));
            a.$set(true);
            assert_eq!(a.$ms(), original, stringify!($ms));
        }};
    }
    gate!(set_drag, get_drag_ms);
    gate!(set_song, get_song_ms);
    gate!(set_buttons, get_buttons_ms);
    gate!(set_likes, get_likes_ms);
    gate!(set_controls, get_controls_ms);
    gate!(set_cards, get_cards_ms);
    gate!(set_menus, get_menus_ms);
    gate!(set_toasts, get_toasts_ms);
    gate!(set_panels, get_panels_ms);
    gate!(set_pages, get_pages_ms);
    gate!(set_sidebar, get_sidebar_ms);

    for (initial, disabled, feature) in [
        (
            a.get_list_ms(),
            {
                g.set_stagger_rows(false);
                a.get_list_ms()
            },
            "liste",
        ),
        (
            a.get_background_ms(),
            {
                g.set_ambient_background(false);
                a.get_background_ms()
            },
            "zemin",
        ),
        (
            a.get_lyric_ms(),
            {
                g.set_lyric_highlight(false);
                a.get_lyric_ms()
            },
            "söz",
        ),
    ] {
        assert!(initial > 0 && disabled == 0, "{feature}");
    }
    assert!(a.get_pulse());
    g.set_rhythm_pulse(false);
    assert!(!a.get_pulse());
    g.set_seasonal_effect(1);
    assert!(a.get_snowfall());
    a.set_snow(false);
    assert!(!a.get_snowfall());
    g.set_seasonal_effect(2);
    assert!(a.get_holiday_glow());
    a.set_holiday(false);
    assert!(!a.get_holiday_glow());
    let normal = a.get_drag_ms();
    a.set_speed(150);
    assert!(a.get_drag_ms() < normal);
    a.set_speed(75);
    assert!(a.get_drag_ms() > normal && a.get_drag_ms() <= 450);
    a.set_style(1);
    assert!(!a.get_jelly() && a.get_drag_ms() > 0);
    a.set_style(2);
    assert_eq!(a.get_drag_ms(), 0);
    a.set_style(0);
    a.set_enabled(false);
    assert_eq!(a.get_base_ms(), 0);
    a.set_enabled(true);
    g.set_motion_level(0);
    assert_eq!(a.get_base_ms(), 0);
    g.set_motion_level(1);
    assert!(!a.get_jelly() && a.get_drag_ms() > 0);
    g.set_motion_level(3);
    g.set_light_mode(true);
    assert!(!a.get_jelly() && a.get_base_ms() > 0);
}
