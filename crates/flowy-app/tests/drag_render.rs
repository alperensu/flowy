//! Sürükle-bırak görünümü: başsız (yazılım çizicili) Slint testi, pencere açılmaz. Sürükleme
//! durumu `Drag` global'ına doğrudan yazılır; bırakma alanlarının vurgusu, açılan aralık ve
//! hayalet çizilir, yerleşim ölçülür. `FLOWY_RENDER_DIR` verilirse her durumun PNG'si oraya yazılır.

use std::rc::Rc;

use flowy_app::{
    AppState, AppWindow, CardItem, DetailState, Drag, LibraryState, Page, Pages, QueueItem,
    SearchState, Settings, SidebarItem, TrackRow,
};
use i_slint_backend_testing::{ElementHandle, ElementQuery};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, update_timers_and_animations};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};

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
            section: 2,
            ..Default::default()
        })
        .collect();
    // Birleşik kitaplık modeli: sabitlenmiş beğenilenler üstte, sonra sıralanan listeler.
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
    app.set_library_pinned(1);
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

        // 2) Kenar çubuğu sırası: "Yol" ikinci ile üçüncü arasına.
        settle(&window, w, h);
        let side = find(&ui, "LibraryRow");
        drag(&ui, "sidebar", "sidebar", 1, "Yol", "12 şarkı", 1);
        let r = side[4]; // Spor (beğenilenler + 5 liste: Gece Yol Sabah Spor)
        point(&ui, r.0 + 60.0, r.1 + 4.0);
        settle(&window, w, h);
        assert_eq!(d.get_target().as_str(), "gap");
        assert_eq!(d.get_target_id().as_str(), "sidebar");
        assert_eq!(d.get_gap(), 3);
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

        // Listeden bir şarkı çekmeceye: bütün çekmece vurgulanır.
        drag(&ui, "track", "detail", 5, SONGS[5].0, SONGS[5].1, 1);
        point(&ui, r.0 + r.2 / 2.0, r.1 + r.3 / 2.0);
        settle(&window, w, h);
        let d = ui.global::<Drag>();
        assert_eq!(d.get_target().as_str(), "queue", "{w}");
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
