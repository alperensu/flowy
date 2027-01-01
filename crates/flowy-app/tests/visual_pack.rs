//! Görsel paket: başsız (yazılım çizicili) Slint testi, pencere açılmaz, gerçek kullanıcı verisi
//! okunmaz. Şarkı tablosunda sütunlar indirme simgesinden bağımsız hizalı; sanatçı başlığının
//! zemini bütün çipleri sarar; kenar çubuğu, çalar çubuğu, aktarma ve menü çizilebilir.
//! `FLOWY_RENDER_DIR` verilirse her ekranın PNG'si oraya yazılır.
//! Koşum release profilinde üretilmez; test yalnız `visual_harness` ayarıyla derlenir.

#![cfg(visual_harness)]

use std::rc::Rc;

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use image::RgbaImage;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    Color, ComponentHandle, Image, LogicalPosition, ModelRc, PhysicalSize, Rgb8Pixel, Rgba8Pixel,
    SharedPixelBuffer, SharedString, VecModel,
};

// Koşum build.rs'te ayrıca derlenir (üretim ikilisine girmez).
include!(concat!(env!("OUT_DIR"), "/visual_harness.rs"));

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

/// Örnek kapak (test verisi): köşegen degrade ve ortada açık bir daire.
fn cover_rgba(hue: u8) -> RgbaImage {
    let base = [
        [214, 92, 70],
        [64, 132, 214],
        [96, 186, 120],
        [222, 180, 72],
        [150, 92, 210],
        [40, 40, 48],
    ][usize::from(hue) % 6];
    RgbaImage::from_fn(96, 96, |x, y| {
        let t = (x + y) as f32 / 190.0;
        let (dx, dy) = (x as f32 - 48.0, y as f32 - 48.0);
        let ring = (dx * dx + dy * dy).sqrt() < 20.0;
        let c = |v: u8| {
            let v = f32::from(v) * (0.55 + 0.6 * t);
            if ring {
                (v * 0.5 + 120.0).min(255.0)
            } else {
                v.min(255.0)
            }
        };
        image::Rgba([c(base[0]) as u8, c(base[1]) as u8, c(base[2]) as u8, 255])
    })
}

fn to_image(img: &RgbaImage) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        img.as_raw(),
        img.width(),
        img.height(),
    ))
}

fn cover(hue: u8) -> Image {
    to_image(&cover_rgba(hue))
}

/// Uygulamanın kendi birleştiricisiyle 2x2 mozaik.
fn mosaic(hues: [u8; 4], side: u32) -> Image {
    let tiles: Vec<RgbaImage> = hues.iter().map(|h| cover_rgba(*h)).collect();
    let refs: Vec<&RgbaImage> = tiles.iter().collect();
    to_image(&flowy_app::images::compose_mosaic(&refs, side))
}

fn rect(h: &ElementHandle) -> (f32, f32, f32, f32) {
    let p = h.absolute_position();
    let s = h.size();
    (p.x, p.y, p.x + s.width, p.y + s.height)
}

fn by_label(ui: &VisualHarness, label: &str) -> Vec<ElementHandle> {
    ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_label(label)
        .find_all()
}

/// Bu etiketi taşıyan düğmeleri konumlarına göre bir kez sayar (iç içe bileşen
/// katmanları erişilebilirlik sorgusunda aynı düğmeyi birden çok kez döndürebilir).
fn distinct_buttons(ui: &VisualHarness, label: &str) -> usize {
    let mut seen = Vec::new();
    for h in ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_role(AccessibleRole::Button)
        .match_accessible_label(label)
        .find_all()
    {
        let r = rect(&h);
        if !seen.contains(&r) {
            seen.push(r);
        }
    }
    seen.len()
}

fn by_type(ui: &VisualHarness, name: &str) -> Vec<ElementHandle> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for h in ElementQuery::from_root(ui)
        .match_descendants()
        .match_type_name(name)
        .find_all()
    {
        let r = rect(&h);
        if !seen.contains(&r) {
            seen.push(r);
            out.push(h);
        }
    }
    out
}

fn by_id_suffix(ui: &VisualHarness, suffix: &'static str) -> Vec<ElementHandle> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for h in ElementQuery::from_root(ui)
        .match_descendants()
        .match_predicate(move |h| h.id().is_some_and(|id| id.ends_with(suffix)))
        .find_all()
    {
        let r = rect(&h);
        if !seen.contains(&r) {
            seen.push(r);
            out.push(h);
        }
    }
    out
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
        .map(std::path::PathBuf::from)
    else {
        return;
    };
    std::fs::create_dir_all(&dir).expect("görüntü klasörü oluşturulamadı");
    let mut raw = Vec::with_capacity(buf.len() * 3);
    for p in &buf {
        raw.extend_from_slice(&[p.r, p.g, p.b]);
    }
    let img = image::RgbImage::from_raw(w, h, raw).expect("görüntü");
    img.save(dir.join(format!("{name}.png")))
        .expect("png yazılamadı");
}

/// Animasyonlar ve gecikmeli ipuçları bitsin diye gerçek saati kısa süre ilerletip yeniden çizer.
fn settle(window: &MinimalSoftwareWindow, ms: u64) {
    let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    while std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(20));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| {
            let mut buf = vec![Rgb8Pixel::default(); 2048 * 200];
            r.render(&mut buf, 2048);
        });
    }
}

fn link(name: &str) -> ArtistLink {
    ArtistLink {
        name: name.into(),
        id: SharedString::new(),
    }
}

/// Kişisel arama: en iyi sonuç sanatçı/albüm, ağ beklenirken kendi şarkıların, çevrimdışı.
fn personal_search_screens(window: &MinimalSoftwareWindow, ui: &VisualHarness) {
    let search = ui.global::<SearchState>();
    let song = |n: usize, title: &str, artist: &str, liked: bool, dl: i32| TrackRow {
        artist: artist.into(),
        artists: model(vec![link(artist)]),
        liked,
        explicit: false,
        ..row(n, title, "Kıyı", "", dl, n as u8)
    };
    let songs = vec![
        song(1, "Lodos", "Mira Solen", true, 2),
        song(2, "Lodos", "Umay", false, 0),
        song(3, "Lodos", "Kerem Aytun", false, 0),
        song(4, "Lodos Vakti", "Mira Solen", false, 0),
        song(5, "Lodos (Canlı)", "Mira Solen", false, 0),
    ];
    let card = |kind: &str, title: &str, sub: &str, round: bool, hue: u8| CardItem {
        kind: kind.into(),
        id: title.into(),
        title: title.into(),
        subtitle: sub.into(),
        round,
        art: cover(hue),
        ..Default::default()
    };
    search.set_tracks(model(songs.clone()));
    search.set_artists(model(vec![
        card("artist", "Mira Solen", "", true, 4),
        card("artist", "Mira", "", true, 2),
    ]));
    search.set_albums(model(vec![card("album", "Kıyı", "Mira Solen", false, 3)]));
    search.set_tab_counts(model(vec![5, 2, 1, 0]));
    let phone = ui.global::<Phone>();
    for (kind, name) in [(0, "sarki"), (1, "sanatci"), (2, "album")] {
        search.set_top_kind(kind);
        search.set_more_status(1);
        search.set_tab(5);
        window.set_size(PhysicalSize::new(1100, 800));
        render(window, 1100, 800, &format!("arama-masaustu-{name}"));
        phone.set_active(true);
        search.set_tab(0);
        window.set_size(PhysicalSize::new(412, 860));
        render(window, 412, 860, &format!("arama-telefon-{name}"));
        // Telefonda en iyi sonuç şarkı değilse listenin üstünde tek satır.
        assert_eq!(
            !by_label(ui, "En iyi sonuç: Mira Solen").is_empty(),
            kind == 1
        );
        phone.set_active(false);
    }
    // Yalnız sanatçı ve albüm bulundu: en iyi sonuç yine gösterilir.
    search.set_top_kind(1);
    search.set_tracks(model(Vec::new()));
    search.set_tab_counts(model(vec![0, 2, 1, 0]));
    search.set_more_status(0);
    search.set_tab(5);
    window.set_size(PhysicalSize::new(1100, 800));
    render(window, 1100, 800, "arama-masaustu-sarkisiz");
    assert!(!by_label(ui, "Aç").is_empty(), "şarkısız en iyi sonuç");
    // Bir satırın içindeki düğmeye basmak sırayı dondurur ve şarkıyı işaretler.
    search.set_top_kind(0);
    search.set_tracks(model(songs.clone()));
    phone.set_active(true);
    search.set_tab(0);
    window.set_size(PhysicalSize::new(412, 860));
    render(window, 412, 860, "");
    search.set_touched(false);
    let asked = Rc::new(std::cell::RefCell::new(Vec::<(i32, String)>::new()));
    let heard = Rc::clone(&asked);
    ui.global::<Pages>()
        .on_row_menu(move |_, i, key, _, _| heard.borrow_mut().push((i, key.to_string())));
    let more = rect(&by_label(ui, "Diğer seçenekler")[1]);
    let at = LogicalPosition::new((more.0 + more.2) / 2.0, (more.1 + more.3) / 2.0);
    window.dispatch_event(WindowEvent::PointerPressed {
        position: at,
        button: PointerEventButton::Left,
    });
    slint::platform::update_timers_and_animations();
    assert!(search.get_touched(), "satır içi düğmeye basınca sıra donar");
    window.dispatch_event(WindowEvent::PointerReleased {
        position: at,
        button: PointerEventButton::Left,
    });
    // Satırın her yerinden açılan menü o satırın anahtarını taşır: önce 2. satırın düğmesi,
    // sonra 3. satırın sanatçı adına ve notuna sağ tık.
    let mut noted = songs.clone();
    noted[2].note = "Kısa not".into();
    noted[2].artists = model(vec![ArtistLink {
        name: "Kerem Aytun".into(),
        id: "UC3".into(),
    }]);
    search.set_tracks(model(noted));
    search.set_tab_counts(model(vec![5, 2, 1, 0]));
    // İç içe listeler yeni modeli bir sonraki çizimde kurar.
    render(window, 412, 860, "");
    render(window, 412, 860, "");
    for label in ["Sanatçıya git: Kerem Aytun", "Notu var"] {
        search.set_touched(false);
        let found = by_label(ui, label);
        let r = rect(
            found
                .first()
                .unwrap_or_else(|| panic!("{label}: bulunamadı")),
        );
        let position = LogicalPosition::new((r.0 + r.2) / 2.0, (r.1 + r.3) / 2.0);
        let button = PointerEventButton::Right;
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        assert!(search.get_touched(), "{label}: basınca sıra donar");
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    }
    let third = (2, songs[2].key.to_string());
    assert_eq!(
        *asked.borrow(),
        [(1, songs[1].key.to_string()), third.clone(), third]
    );
    // Sekme değiştirmek sırayı dondurmaz.
    search.set_touched(false);
    let click = |label: &str| {
        let r = rect(&by_label(ui, label)[0]);
        let position = LogicalPosition::new((r.0 + r.2) / 2.0, (r.1 + r.3) / 2.0);
        let button = PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    search.set_tab_counts(model(vec![5, 2, 1, 0]));
    render(window, 412, 860, "");
    click("Sanatçılar 2");
    assert_eq!(search.get_tab(), 1);
    assert!(!search.get_touched(), "sekme sırayı dondurmaz");
    search.set_tab(0);
    phone.set_active(false);
    // Ağ beklenirken (2) ve çevrimdışıyken (3) yalnız kendi şarkıların.
    search.set_top_kind(0);
    search.set_artists(model(Vec::new()));
    search.set_albums(model(Vec::new()));
    let second = TrackRow {
        number: "2".into(),
        ..songs[3].clone()
    };
    search.set_tracks(model(vec![songs[0].clone(), second]));
    search.set_tab_counts(model(vec![2, 0, 0, 0]));
    for (status, name) in [(2, "bekliyor"), (3, "cevrimdisi")] {
        search.set_more_status(status);
        search.set_tab(5);
        window.set_size(PhysicalSize::new(1100, 800));
        render(window, 1100, 800, &format!("arama-masaustu-{name}"));
        // Çevrimdışıyken iki düzende de yeniden denenebilir.
        assert_eq!(!by_label(ui, "Yeniden dene").is_empty(), status == 3);
        phone.set_active(true);
        search.set_tab(0);
        window.set_size(PhysicalSize::new(412, 860));
        render(window, 412, 860, &format!("arama-telefon-{name}"));
        assert_eq!(!by_label(ui, "Yeniden dene").is_empty(), status == 3);
        phone.set_active(false);
    }
    search.set_more_status(0);
    window.set_size(PhysicalSize::new(1100, 800));
}

/// Örnek satır (test verisi). `dl`: 0 yok, 1 iniyor, 2 indirildi, 4 hata.
fn row(n: usize, title: &str, album: &str, plays: &str, dl: i32, hue: u8) -> TrackRow {
    TrackRow {
        key: format!("k{n}").into(),
        number: n.to_string().into(),
        title: title.into(),
        artist: "Örnek Sanatçı".into(),
        artists: model(vec![link("Örnek Sanatçı")]),
        album: album.into(),
        album_id: SharedString::new(),
        duration: format!("3:{:02}", n * 7).into(),
        plays: plays.into(),
        explicit: n == 3,
        liked: n == 2,
        art: cover(hue),
        art_url: "x".into(),
        dl,
        dl_progress: 0.4,
        dimmed: false,
        unavailable: false,
        rating: 0,
        note: SharedString::new(),
        added: SharedString::new(),
    }
}

fn sample_rows() -> Vec<TrackRow> {
    vec![
        row(1, "Gülümse", "HER ŞEYE RAĞMEN GÜLÜMSE", "11 Mn", 2, 0),
        row(2, "Mendil", "Mendil 2.0", "1 Mn", 0, 1),
        row(3, "Yanıyoruz", "Yanıyoruz", "101 Mn", 2, 2),
        row(4, "Kalbin bana kaldı", "Kalbin bana kaldı", "37 Mn", 0, 3),
        row(5, "HER GÜN AĞLADIM", "HER GÜN AĞLADIM", "27 Mn", 2, 4),
        row(6, "salıncak", "BABA", "767 B", 1, 5),
        row(7, "en derine", "Sağdan Sola 2.0", "399 B", 4, 0),
        row(8, "Mümkünse", "Sonsuza Kadar", "606 B", 0, 1),
    ]
}

fn chip(label: &str, value: &str) -> StatChip {
    StatChip {
        label: label.into(),
        value: value.into(),
        loading: false,
    }
}

fn side_item(kind: &str, title: &str, sub: &str, art: Image, pinned: bool) -> SidebarItem {
    SidebarItem {
        kind: kind.into(),
        id: format!("local:{title}").into(),
        title: title.into(),
        subtitle: sub.into(),
        art,
        art_url: SharedString::new(),
        pinned,
        menu_id: "1".into(),
        section: if pinned { 0 } else { 2 },
        ..Default::default()
    }
}

/// Uygulamada kenar çubuğunun satır sırasını Rust kurar (`Plakci.raf`); burada klasörsüz karşılığı.
fn raf_doldur(ui: &VisualHarness, adet: usize) {
    let satirlar = (0..adet)
        .map(|i| Sirt {
            index: i as i32,
            sira: -1,
            ..Default::default()
        })
        .collect();
    ui.global::<Plakci>().set_raf(model(satirlar));
}

#[test]
fn visual_pack_screens() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = VisualHarness::new().expect("pencere");
    // Etiketler Türkçe aranır; sistem dili başka olan makinede (CI) de Türkçe çizilsin.
    slint::select_bundled_translation("tr").expect("Türkçe çeviri");
    ui.show().expect("göster");
    // Hareket kapalı: girişler anında, çizim belirlenimci.
    ui.global::<Settings>().set_motion_level(0);

    // --- 0: liste sayfası (indirilmiş ve indirilmemiş satırlar karışık) ---
    let d = ui.global::<DetailState>();
    d.set_kind("playlist".into());
    d.set_status(1);
    d.set_local(true);
    d.set_selectable(true);
    d.set_eyebrow("Çalma listen".into());
    d.set_title("Spotify’dan aktarılan — 12.12.2026".into());
    d.set_meta("8 şarkı · 27 dk".into());
    d.set_art(mosaic([0, 1, 2, 3], 480));
    d.set_has_art(true);
    d.set_can_pin(true);
    // Yerel listede açık olan indirme düğmesi (başlık satırı en geniş hali). Akıllı karıştırma
    // artık oynatma çubuğundaki karıştır düğmesinin üçüncü durumu; sayfada ayrı düğmesi yok.
    d.set_dl_visible(true);
    d.set_dl_label("İndir".into());
    d.set_has_album(true);
    d.set_has_plays(true);
    d.set_tracks(model(sample_rows()));
    d.set_selected(model(vec![false; 8]));
    ui.set_scene(0);
    // Tablo başlığı olan liste Klasik dışındaki temalarda; Klasik listesi `plakci_shots` içinde.
    ui.global::<Theme>().set_kind(1);
    for width in [536u32, 760, 1012, 1652] {
        window.set_size(PhysicalSize::new(width, 900));
        render(&window, width, 900, "");
        render(&window, width, 900, &format!("gorsel-liste-{width}"));
        let ctx = format!("liste {width}px");
        // Başlık eylem satırı pencereden taşmaz: son düğme ("⋯") tamamen görünür.
        let more = by_label(&ui, "Diğer seçenekler");
        assert!(!more.is_empty(), "{ctx}: Diğer seçenekler düğmesi yok");
        let mr = rect(&more[0]);
        assert!(
            mr.2 <= width as f32,
            "{ctx}: eylem satırı taşıyor (sağ kenar {} px)",
            mr.2
        );
        // Tablo başlığı hücreleri: "Başlık" ile aynı satırdakiler (sıralama çipindeki "Albüm" değil).
        let title_head = by_label(&ui, "Başlık");
        assert!(!title_head.is_empty(), "{ctx}: Başlık sütunu");
        let th = rect(&title_head[0]);
        let header_cell = |label: &str| -> Vec<(f32, f32, f32, f32)> {
            let mut v: Vec<_> = by_label(&ui, label)
                .iter()
                .map(rect)
                .filter(|r| ((r.1 + r.3) / 2.0 - (th.1 + th.3) / 2.0).abs() < 4.0)
                .collect();
            v.dedup();
            v
        };
        if width < 760 {
            // Dar sayfada Albüm ve Dinlenme sütunları gizli.
            assert!(
                header_cell("Albüm").is_empty(),
                "{ctx}: albüm sütunu gizli olmalı"
            );
            continue;
        }
        let head = header_cell("Albüm");
        assert_eq!(head.len(), 1, "{ctx}: Albüm başlığı");
        let hx = head[0].0;
        let plays_head = header_cell("Dinlenme");
        assert_eq!(plays_head.len(), 1, "{ctx}: Dinlenme başlığı");
        let pr = plays_head[0].2;
        for r in sample_rows() {
            let cells = by_label(&ui, r.album.as_str());
            // Albüm adı başlıkla aynı olan satırlarda başlık metni de eşleşir: sütundakini seç.
            let cell = cells
                .iter()
                .map(rect)
                // Başlık sütunundaki aynı adlı şarkı adı değil, sağdaki albüm hücresi.
                .filter(|c| c.1 > th.3 && c.3 - c.1 < 40.0 && c.0 > th.0 + 1.0)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap_or_else(|| panic!("{ctx}: albüm hücresi yok: {}", r.album));
            assert!(
                (cell.0 - hx).abs() < 0.5,
                "{ctx}: '{}' albümü {} px'te, başlık {} px'te (dl={})",
                r.album,
                cell.0,
                hx,
                r.dl
            );
            let plays = by_label(&ui, r.plays.as_str());
            assert!(!plays.is_empty(), "{ctx}: dinlenme hücresi yok");
            let p = rect(&plays[0]);
            assert!(
                (p.2 - pr).abs() < 0.5,
                "{ctx}: '{}' dinlenmesi {} px'te bitiyor, başlık {} px'te (dl={})",
                r.plays,
                p.2,
                pr,
                r.dl
            );
        }
    }
    ui.global::<Theme>().set_kind(0);

    // --- 1: sanatçı sayfası (çipler alttaki "Dinlenme" bölümünde; sayfaya sığar, üst üste binmez) ---
    d.set_kind("artist".into());
    d.set_local(false);
    d.set_selectable(false);
    d.set_eyebrow("Sanatçı".into());
    d.set_title("BEGE".into());
    d.set_meta(SharedString::new());
    d.set_art(cover(5));
    d.set_tint(Color::from_rgb_u8(70, 110, 120));
    d.set_can_radio(true);
    d.set_audience(model(vec![
        chip("YouTube · abone", "59 B"),
        chip("Flowy · bu ay (tüm dinleyiciler)", "7"),
    ]));
    d.set_personal(model(vec![
        chip("Senin dinlemen · son 30 gün", "11"),
        chip("Senin en çok dinlediğin şarkı · son 90 gün", "Harman"),
        chip("İlk dinlemen", "12 Aralık 2026"),
    ]));
    d.set_tracks(model(sample_rows()[..5].to_vec()));
    ui.set_scene(1);
    for width in [536u32, 1012, 1652] {
        window.set_size(PhysicalSize::new(width, 900));
        render(&window, width, 900, "");
        render(&window, width, 900, &format!("gorsel-sanatci-{width}"));
        let ctx = format!("sanatçı {width}px");
        // Bölüm sayfanın altında: bütün sayfa görünsün.
        window.set_size(PhysicalSize::new(width, 3000));
        render(&window, width, 3000, "");
        let pills: Vec<_> = by_type(&ui, "StatPill").iter().map(rect).collect();
        assert_eq!(pills.len(), 5, "{ctx}: beş çip");
        for (i, p) in pills.iter().enumerate() {
            assert!(
                p.0 >= 0.0 && p.2 <= width as f32 + 0.5 && p.3 <= 3000.0,
                "{ctx}: çip ({p:?}) sayfanın dışında"
            );
            for q in &pills[..i] {
                assert!(
                    p.0 >= q.2 || q.0 >= p.2 || p.1 >= q.3 || q.1 >= p.3,
                    "{ctx}: çipler üst üste ({p:?}, {q:?})"
                );
            }
        }
    }

    // --- 2: kenar çubuğu (geniş ve dar ray) ---
    let app = ui.global::<AppState>();
    let pinned = vec![
        side_item(
            "liked",
            "Beğenilen şarkılar",
            "Çalma listesi • 214 şarkı",
            Image::default(),
            true,
        ),
        side_item(
            "playlist",
            "16. Çalma Listem",
            "Çalma listesi • 42 şarkı",
            mosaic([0, 2, 4, 1], 96),
            true,
        ),
        side_item("artist", "Godelieve", "Sanatçı", cover(3), true),
    ];
    let lists = vec![
        side_item(
            "playlist",
            "laubali",
            "Çalma listesi • 18 şarkı",
            mosaic([3, 5, 1, 2], 96),
            false,
        ),
        side_item(
            "playlist",
            "Spotify’dan aktarılan — 12.12.2026",
            "Çalma listesi • 3 şarkı",
            cover(4),
            false,
        ),
        side_item(
            "playlist",
            "Boş liste",
            "Çalma listesi • 0 şarkı",
            Image::default(),
            false,
        ),
    ];
    app.set_library(model(pinned.iter().chain(&lists).cloned().collect()));
    raf_doldur(&ui, pinned.len() + lists.len());
    app.set_page(Page::Playlist);
    app.set_route_id("local:16. Çalma Listem".into());
    ui.set_scene(2);
    for (w, name) in [(232.0f32, "gorsel-kenar-genis"), (68.0, "gorsel-kenar-dar")] {
        ui.set_side_w(w);
        let width = w as u32 + 200;
        window.set_size(PhysicalSize::new(width, 800));
        render(&window, width, 800, "");
        render(&window, width, 800, name);
        let rows = by_type(&ui, "LibraryRow");
        assert_eq!(rows.len(), 6, "{name}: satır sayısı");
        for r in &rows {
            let r = rect(r);
            assert!(
                r.2 <= w + 12.0 + 0.5,
                "{name}: satır kenar çubuğundan taşıyor ({r:?})"
            );
        }
    }
    // Alçak pencere (en küçük 600 px), 4 sabitlenen + çok liste: alt düğmeler pencerede kalır,
    // kitaplık kendi içinde kayar.
    let mut many = pinned.clone();
    many.push(side_item(
        "album",
        "Gülümse",
        "Albüm • Sezen Aksu",
        cover(1),
        true,
    ));
    for i in 0..9 {
        many.push(side_item(
            "playlist",
            &format!("Liste {i}"),
            "Çalma listesi • 9 şarkı",
            mosaic([i % 6, (i + 1) % 6, (i + 2) % 6, (i + 3) % 6], 96),
            false,
        ));
    }
    raf_doldur(&ui, many.len());
    app.set_library(model(many));
    for (w, name) in [
        (232.0f32, "gorsel-kenar-alcak-genis"),
        (68.0, "gorsel-kenar-alcak-dar"),
    ] {
        ui.set_side_w(w);
        let width = w as u32 + 200;
        window.set_size(PhysicalSize::new(width, 600));
        render(&window, width, 600, "");
        render(&window, width, 600, name);
        let settings = by_label(&ui, "Ayarlar");
        assert!(!settings.is_empty(), "{name}: Ayarlar düğmesi");
        let s = rect(&settings[0]);
        assert!(
            s.3 <= 600.0 - 12.0 + 0.5,
            "{name}: Ayarlar pencereden taştı ({s:?})"
        );
    }
    app.set_library(model(pinned.iter().chain(&lists).cloned().collect()));
    raf_doldur(&ui, pinned.len() + lists.len());

    // Hafif mod: kırpma ve ölçek kapalıyken de satırlar düzgün.
    ui.global::<Settings>().set_light_mode(true);
    ui.set_side_w(232.0);
    window.set_size(PhysicalSize::new(432, 800));
    render(&window, 432, 800, "");
    render(&window, 432, 800, "gorsel-kenar-hafif");
    ui.global::<Settings>().set_light_mode(false);

    // --- 3: çalar çubuğu (karıştır açık, tek şarkı tekrarı "1" rozeti) ---
    app.set_now(NowPlayingView {
        has_track: true,
        track_key: "k1".into(),
        title: "güzel iddialar".into(),
        artist: "Tetha, juqii, Soylu".into(),
        artists: model(vec![link("Tetha"), link("juqii"), link("Soylu")]),
        liked: true,
        playing: true,
        shuffle: true,
        shuffle_mode: 1,
        repeat: 2,
        volume: 0.6,
        duration_ms: 127_000,
        duration_text: "2:07".into(),
        ..Default::default()
    });
    app.set_cover(cover(2));
    app.set_has_cover(true);
    app.set_volume(0.6);
    app.set_position_ms(92_000);
    app.set_position_text("1:32".into());
    ui.set_scene(3);
    for width in [640u32, 1280, 1920] {
        window.set_size(PhysicalSize::new(width, 120));
        render(&window, width, 120, "");
        render(&window, width, 120, &format!("gorsel-calar-{width}"));
        // Öneri değilken öneri düğmeleri ve rozeti ne tıklamayı yakalar ne erişilebilirlikte görünür.
        for label in [
            "Bu öneriyi kaldır",
            "Listeye ekle",
            "Beğenilenlere ekle",
            "Akıllı karıştırma önerisi",
        ] {
            assert!(
                by_label(&ui, label).is_empty(),
                "çalar {width}px: öneri değilken '{label}' görünmemeli"
            );
        }
        assert!(
            !by_label(&ui, "Kaydedildi, çalma listelerini aç").is_empty(),
            "çalar {width}px: öneri değilken kaydetme düğmesi"
        );
        // Karıştır üç durumlu ShuffleButton (akilli-karistir-modu), tekrar ModeButton.
        let modes = by_type(&ui, "ModeButton");
        assert_eq!(modes.len(), 1, "çalar {width}px: tekrar");
        assert!(modes.iter().all(|m| m.accessible_checked() == Some(true)));
        assert_eq!(
            by_type(&ui, "ShuffleButton").len(),
            1,
            "çalar {width}px: karıştır"
        );
        // Karıştır düğmesi de işaretli durumu bildirir (kapalıyken `Some(false)`).
        assert!(
            by_type(&ui, "ShuffleButton")
                .iter()
                .all(|m| m.accessible_checked().is_some()),
            "çalar {width}px: karıştır erişilebilirlik"
        );
    }
    let mut recommended_now = app.get_now();
    recommended_now.recommended = true;
    for (can_add, add_label) in [(true, "Listeye ekle"), (false, "Beğenilenlere ekle")] {
        recommended_now.can_add_rec = can_add;
        app.set_now(recommended_now.clone());
        for width in [640u32, 1280] {
            window.set_size(PhysicalSize::new(width, 120));
            settle(&window, 400);
            if can_add {
                render(&window, width, 120, &format!("akilli-calar-{width}"));
            }
            assert!(
                !by_label(&ui, "Bu öneriyi kaldır").is_empty(),
                "öneri çalar {width}px: kaldır düğmesi"
            );
            assert!(
                !by_label(&ui, add_label).is_empty(),
                "öneri çalar {width}px: ekle düğmesi ({add_label})"
            );
            assert!(
                by_label(&ui, "Kaydedildi, çalma listelerini aç").is_empty()
                    && by_label(&ui, "Kaydet").is_empty(),
                "öneri çalar {width}px: kaydetme düğmesi gizli"
            );
        }
    }
    // Üstüne gelince ipucu görünür (kırpma yok).
    recommended_now.can_add_rec = true;
    app.set_now(recommended_now.clone());
    window.set_size(PhysicalSize::new(1280, 120));
    settle(&window, 400);
    let reject = by_label(&ui, "Bu öneriyi kaldır");
    let r = rect(&reject[0]);
    window.dispatch_event(slint::platform::WindowEvent::PointerMoved {
        position: slint::LogicalPosition::new((r.0 + r.2) / 2.0, (r.1 + r.3) / 2.0),
    });
    settle(&window, 800);
    render(&window, 1280, 120, "akilli-calar-ipucu-1280");
    window.dispatch_event(slint::platform::WindowEvent::PointerExited);
    recommended_now.recommended = false;
    app.set_now(recommended_now);
    settle(&window, 400);

    // --- 4: aktarma, yapıştırılan şarkılar: liste adı eşleştirmeden önce sorulur ---
    let im = ui.global::<ImportState>();
    im.set_open(true);
    im.set_step(0);
    im.set_text("12 Spotify şarkı bağlantısı".into());
    im.set_has_source(true);
    im.set_src_kind("Spotify şarkıları".into());
    im.set_src_title("Spotify’dan yapıştırılanlar".into());
    im.set_src_meta("12 şarkı".into());
    im.set_src_spotify(true);
    im.set_ask_name(true);
    im.set_name("Spotify’dan aktarılan — 12.12.2026".into());
    ui.set_scene(4);
    for width in [640u32, 1280] {
        window.set_size(PhysicalSize::new(width, 720));
        render(&window, width, 720, "");
        render(&window, width, 720, &format!("gorsel-aktarma-{width}"));
        assert!(
            !by_label(&ui, "Liste adı").is_empty(),
            "aktarma {width}px: ad alanı görünmeli"
        );
    }

    // --- 4b: arkadaşın paylaşım dosyası: önizleme (eşleştirme yok, tek sütun, Çal + Kaydet) ---
    let import_row = |i: i32, title: &str, artist: &str, duration: &str| ImportRow {
        index: i,
        title: title.into(),
        artist: artist.into(),
        duration: duration.into(),
        note: SharedString::new(),
        cands: model(vec![ImportCandidate {
            title: title.into(),
            artist: artist.into(),
            duration: duration.into(),
            art: Image::default(),
            art_url: SharedString::new(),
            selected: true,
        }]),
        picked: 0,
    };
    im.set_step(2);
    im.set_has_source(false);
    im.set_text(SharedString::new());
    im.set_share_file(true);
    im.set_list_title("Yol şarkıları".into());
    im.set_notes(
        "Bu liste bir paylaşım dosyasından açıldı. Kaydedene ya da çalana kadar Flowy hiçbir şeye bağlanmadı; şarkılar kendi YouTube Music bağlantınla çalar.".into(),
    );
    im.set_name("Yol şarkıları".into());
    im.set_matched(model(vec![
        import_row(0, "Gülümse", "Örnek Sanatçı", "3:07"),
        import_row(1, "Mendil", "Örnek Sanatçı, Konuk", "2:54"),
        import_row(2, "Yanıyoruz", "Örnek Sanatçı", "3:21"),
        import_row(3, "Gülümse", "Örnek Sanatçı", "3:07"),
        import_row(4, "en derine", "Başka Sanatçı", "4:02"),
    ]));
    im.set_n_matched(5);
    im.set_n_final(5);
    im.set_create_hint("5 şarkı kaydedilecek.".into());
    for width in [640u32, 1280] {
        window.set_size(PhysicalSize::new(width, 720));
        render(&window, width, 720, "");
        render(&window, width, 720, &format!("paylasim-onizleme-{width}"));
        assert!(
            !by_label(&ui, "Listeyi kaydetmeden çal").is_empty(),
            "paylaşım önizlemesi {width}px: Çal düğmesi görünmeli"
        );
        assert!(
            by_label(&ui, "Eşleşmeyenler (0)").is_empty()
                && by_label(&ui, "Emin değilim (0)").is_empty(),
            "paylaşım önizlemesinde eşleştirme sekmeleri yok"
        );
    }
    im.set_share_file(false);

    // --- 5: bağlam menüsü ve boş durum ---
    let menu = ui.global::<MenuState>();
    menu.set_title("16. Çalma Listem".into());
    menu.set_x(320.0);
    menu.set_y(120.0);
    let entry = |label: &str, icon: &str, group: i32, danger: bool| MenuEntry {
        label: label.into(),
        action: 0,
        enabled: true,
        icon: icon.into(),
        group,
        danger,
        ..Default::default()
    };
    menu.set_entries(model(vec![
        entry("Sabitlemeyi kaldır", "pin-off", 0, false),
        entry("Yeniden adlandır", "pencil", 0, false),
        entry("Klasöre taşı", "folder", 0, false),
        entry("Sil", "trash-2", 1, true),
    ]));
    ui.set_scene(5);
    window.set_size(PhysicalSize::new(1012, 600));
    render(&window, 1012, 600, "");
    render(&window, 1012, 600, "gorsel-menu-bos");
    assert!(
        !by_label(&ui, "Yeniden adlandır").is_empty(),
        "menüde yeniden adlandır"
    );
    // --- 6: kenar çubuğu satırı bağlam menüsü (simge, kısayol, ayraç, alt menü) ---
    // Gerçek yerel liste menüsü (kurucu `card_menu_model`), elle kurulmuş giriş değil.
    let (real, real_subs) = flowy_app::pages::controller::local_menu_for_visual_tests();
    let conv = |e: &flowy_app::pages::controller::VisualMenuEntry| MenuEntry {
        label: e.label.as_str().into(),
        action: e.action,
        enabled: e.enabled,
        icon: e.icon.as_str().into(),
        group: e.group,
        shortcut: e.shortcut.as_str().into(),
        submenu: e.submenu,
        active: e.active,
        danger: e.danger,
    };
    let move_at = real
        .iter()
        .position(|e| e.label == "Klasöre taşı")
        .expect("menüde Klasöre taşı");
    menu.set_title("16. Çalma Listem".into());
    menu.set_icons(true);
    menu.set_entries(model(real.iter().map(conv).collect()));
    let subs = model(real_subs[move_at].iter().map(conv).collect());
    ui.set_scene(6);
    app.set_route_id("local:16. Çalma Listem".into());
    // Normal ve dar kenar çubuğu, menü imleçte (alt menü kapalı).
    for (w, name) in [(232.0f32, "kenar-menu-genis"), (68.0, "kenar-menu-dar")] {
        ui.set_side_w(w);
        menu.set_sub_open(-1);
        menu.set_x(w + 20.0);
        menu.set_y(160.0);
        menu.set_open(true);
        window.set_size(PhysicalSize::new(800, 700));
        render(&window, 800, 700, name);
        assert!(!by_label(&ui, "Yeniden adlandır").is_empty(), "{name}");
        assert!(!by_label(&ui, "Sıraya ekle").is_empty(), "{name}");
    }
    // Alt menü sağa açılır.
    ui.set_side_w(232.0);
    menu.set_x(200.0);
    menu.set_y(160.0);
    menu.set_sub_y(460.0);
    menu.set_sub_entries(subs.clone());
    menu.set_sub_open(move_at as i32);
    render(&window, 800, 700, "kenar-menu-alt-sag");
    let main = rect(&by_label(&ui, "Klasöre taşı")[0]);
    let sub = rect(&by_label(&ui, "Arşiv")[0]);
    assert!(
        sub.0 > main.2 - 4.0,
        "alt menü ana menünün sağında: {main:?} {sub:?}"
    );
    // Pencere kenarında alt menü sola döner ve pencerede kalır.
    window.set_size(PhysicalSize::new(600, 700));
    menu.set_x(300.0);
    render(&window, 600, 700, "kenar-menu-alt-sol");
    let main = rect(&by_label(&ui, "Klasöre taşı")[0]);
    let sub = rect(&by_label(&ui, "Arşiv")[0]);
    assert!(sub.2 <= 600.0, "alt menü pencere dışına taşıyor: {sub:?}");
    assert!(
        sub.2 <= main.0 + 4.0,
        "alt menü solda açılmalı: {main:?} {sub:?}"
    );
    // Uzun alt menü (15'ten çok giriş): üstte arama kutusu, liste kayar.
    let many: Vec<MenuEntry> = (0..24)
        .map(|i| MenuEntry {
            label: format!("Çalma listesi {i}").into(),
            action: 1200 + i,
            enabled: true,
            icon: "list-music".into(),
            group: 1,
            ..Default::default()
        })
        .collect();
    menu.set_sub_entries(model(many));
    menu.set_sub_search(true);
    render(&window, 600, 700, "kenar-menu-alt-arama");
    assert!(
        !by_label(&ui, "Listelerde ara").is_empty(),
        "uzun alt menüde arama kutusu"
    );
    menu.set_sub_search(false);
    // Çok yüksek menü alçak pencerede pencere içinde kalır.
    menu.set_sub_open(-1);
    menu.set_y(500.0);
    window.set_size(PhysicalSize::new(600, 420));
    render(&window, 600, 420, "kenar-menu-alcak");
    let panels = by_type(&ui, "MenuPanel");
    assert!(!panels.is_empty(), "menü paneli yok");
    let panel = rect(&panels[0]);
    assert!(
        panel.1 >= 0.0 && panel.3 <= 420.0,
        "menü alçak pencerede taşıyor: {panel:?}"
    );

    // --- 7: geri bildirim penceresi, 600 karakterlik uzun metin: sarmalı, sonu görünür ---
    // Metnin sonunda işaret cümlesi var. Kutu 6 satır olduğundan sonu görmek için kutuya tıklanıp
    // aşağı ok ile imleç sona taşınır (kullanıcı yazarken de aynı kaydırma olur).
    const TAIL: &str = " Son: bu cümle görünmeli.";
    let body: String = "Uygulamayı kullanırken çalma listelerimde bazı şarkılar görünmüyor, \
        arama sonuçlarında da aynı sanatçı iki kez çıkıyor ve ses kısılınca ekolayzer ayarları \
        sıfırlanıyor. "
        .repeat(8);
    let message: String = body
        .chars()
        .take(600 - TAIL.chars().count())
        .chain(TAIL.chars())
        .collect();
    assert_eq!(
        message.chars().count(),
        600,
        "test metni 600 karakter olmalı"
    );
    let f = ui.global::<FeedbackState>();
    wire_feedback_limit(&f);
    f.set_open(true);
    f.set_prompt(false);
    f.set_rating(4);
    f.set_offline(false);
    f.set_sending(false);
    f.set_text_max(2000);
    f.set_text(message.as_str().into());
    assert_eq!(f.get_text_points(), 600, "sayaç kod noktası saymalı");
    ui.set_scene(7);
    window.set_size(PhysicalSize::new(1012, 720));
    render(&window, 1012, 720, "");
    // Kutuya tıkla (odak ve imleç), sonra aşağı ok: imleç son satıra iner ve kutu kayar.
    let field = by_type(&ui, "TextInput");
    assert_eq!(field.len(), 1, "geri bildirim: tek metin alanı");
    let (x0, y0, x1, y1) = rect(&field[0]);
    let at = LogicalPosition::new((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let button = PointerEventButton::Left;
    window.dispatch_event(WindowEvent::PointerPressed {
        position: at,
        button,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: at,
        button,
    });
    for _ in 0..40 {
        let text: SharedString = Key::DownArrow.into();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }
    render(&window, 1012, 720, "gorsel-geri-bildirim");
    assert_eq!(
        ui.global::<FeedbackState>().get_text().chars().count(),
        600,
        "geri bildirim metni 600 karakter kalmalı (sınır 2000)"
    );

    // Yapıştırma taşması: 1500 kod noktalık yazım, caret sonda. Mevcut 600 karakter korunur,
    // yalnız fazlalık atılır: sonuç tam 2000 kod noktası ve eski metinle başlar.
    let press = |window: &MinimalSoftwareWindow, text: SharedString| {
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    };
    press(&window, SharedString::from("y".repeat(1500).as_str()));
    let after = ui.global::<FeedbackState>().get_text();
    assert_eq!(after.chars().count(), 2000, "taşan yazım 2000'e kırpılmalı");
    assert!(
        after.starts_with(message.as_str()),
        "mevcut metin korunmalı"
    );
    assert_eq!(ui.global::<FeedbackState>().get_text_points(), 2000);

    // Boş kutuya alt bölgeden tıklamak yazıyı o alana yazar (odak TextInput'a gider).
    ui.global::<FeedbackState>().set_text("".into());
    render(&window, 1012, 720, "");
    let field = by_type(&ui, "TextInput");
    let (x0, y0, x1, y1) = rect(&field[0]);
    // Metin alanı kutunun görünür alanını (~132 px) kaplamalı; yalnız tek satır değil.
    assert!(
        y1 - y0 >= 100.0,
        "boş metin alanı görünür alanı kaplamalı: {}",
        y1 - y0
    );
    let low = LogicalPosition::new((x0 + x1) / 2.0, y1 - 8.0);
    window.dispatch_event(WindowEvent::PointerPressed {
        position: low,
        button,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: low,
        button,
    });
    press(&window, SharedString::from("a"));
    press(&window, Key::Return.into());
    press(&window, SharedString::from("b"));
    assert_eq!(
        ui.global::<FeedbackState>().get_text(),
        SharedString::from("a\nb"),
        "boş kutuda yazı tutulmalı; Enter yeni satır üretmeli"
    );

    // Odak: Shift+Tab metin alanından son yıldıza gider (yazı almaz), Tab metin alanına döner.
    let back: SharedString = Key::Backtab.into();
    press(&window, back.clone());
    press(&window, SharedString::from("z"));
    assert_eq!(
        ui.global::<FeedbackState>().get_text(),
        SharedString::from("a\nb"),
        "Shift+Tab yazı alanından çıkmalı; metin değişmemeli"
    );
    press(&window, Key::Tab.into());
    press(&window, SharedString::from("t"));
    assert_eq!(
        ui.global::<FeedbackState>().get_text(),
        SharedString::from("a\nbt"),
        "Tab metin alanına dönmeli"
    );

    // Klavye gönderimi: Ctrl+Enter gönderir, Ctrl+Shift+Enter göndermez, Esc vazgeçer.
    let submitted = std::rc::Rc::new(std::cell::Cell::new(0u32));
    let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));
    {
        let s = submitted.clone();
        ui.global::<FeedbackState>()
            .on_submit(move || s.set(s.get() + 1));
        let c = cancelled.clone();
        ui.global::<FeedbackState>().on_cancel(move || c.set(true));
    }
    let control: SharedString = Key::Control.into();
    let shift: SharedString = Key::Shift.into();
    let ret: SharedString = Key::Return.into();
    window.dispatch_event(WindowEvent::KeyPressed {
        text: shift.clone(),
    });
    window.dispatch_event(WindowEvent::KeyPressed {
        text: control.clone(),
    });
    press(&window, ret.clone());
    window.dispatch_event(WindowEvent::KeyReleased {
        text: control.clone(),
    });
    window.dispatch_event(WindowEvent::KeyReleased {
        text: shift.clone(),
    });
    assert_eq!(submitted.get(), 0, "Ctrl+Shift+Enter göndermemeli");
    window.dispatch_event(WindowEvent::KeyPressed {
        text: control.clone(),
    });
    press(&window, ret.clone());
    window.dispatch_event(WindowEvent::KeyReleased {
        text: control.clone(),
    });
    assert_eq!(submitted.get(), 1, "Ctrl+Enter göndermeli");
    press(&window, Key::Escape.into());
    assert!(cancelled.get(), "Esc geri bildirimi kapatmalı");
    // Masaüstü 3/4: dört yoğunluk, arama vitrini, geçmiş, hızlı arama ve kuyruk.
    let library = ui.global::<LibraryState>();
    library.set_filter(0);
    library.set_status(1);
    library.set_items(model(
        (0..8)
            .map(|i| CardItem {
                title: format!("Örnek liste {}", i + 1).into(),
                subtitle: "Çalma listesi · 8 şarkı".into(),
                kind: "local".into(),
                art: cover(i),
                ..Default::default()
            })
            .collect(),
    ));
    ui.set_scene(14);
    window.set_size(PhysicalSize::new(1100, 800));
    for density in 0..4 {
        library.set_density(density);
        render(&window, 1100, 800, &format!("p34-kitaplik-{density}"));
    }
    let search = ui.global::<SearchState>();
    search.set_status(2);
    search.set_tab(5);
    search.set_tracks(model(sample_rows()));
    search.set_tab_counts(model(vec![8, 0, 0, 0]));
    ui.set_scene(11);
    render(&window, 1100, 800, "p34-arama-tumu");
    personal_search_screens(&window, &ui);
    search.set_status(0);
    search.set_recent(model(vec!["Örnek arama".into(), "Akşam müziği".into()]));
    render(&window, 1100, 800, "p34-son-aramalar");
    let palette = ui.global::<PaletteState>();
    palette.set_status(2);
    palette.set_selected(0);
    palette.set_items(model(vec![PaletteItem {
        kind: "Şarkı".into(),
        title: "Örnek şarkı".into(),
        subtitle: "Örnek sanatçı".into(),
        art: cover(3),
        ..Default::default()
    }]));
    ui.set_scene(15);
    render(&window, 1100, 800, "p34-spotlight");
    let item = |kind: &str, title: &str, sub: &str, hue: u8| PaletteItem {
        kind: kind.into(),
        title: title.into(),
        subtitle: sub.into(),
        art: cover(hue),
        ..Default::default()
    };
    palette.set_items(model(vec![
        item("Sanatçı", "Mira Solen", "", 4),
        item("Şarkı", "Lodos", "Mira Solen", 0),
        item("Şarkı", "Fener", "Mira Solen", 1),
        item("Şarkı", "Poyraz", "Umay", 2),
        item("Albüm", "Kıyı", "Mira Solen", 3),
    ]));
    render(&window, 1100, 800, "arama-hizli-sanatci");
    // Üzerinde gezinmek sırayı dondurmaz; basmak dondurur.
    palette.set_touched(false);
    let r = rect(&by_label(&ui, "Şarkı: Poyraz")[0]);
    let position = LogicalPosition::new((r.0 + r.2) / 2.0, (r.1 + r.3) / 2.0);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    assert!(!palette.get_touched(), "gezinmek sırayı dondurmaz");
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    assert!(palette.get_touched());
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerExited);
    ui.set_scene(16);
    window.set_size(PhysicalSize::new(360, 800));
    render(&window, 360, 800, "p34-sira");
    ui.set_scene(2);
    window.set_size(PhysicalSize::new(800, 800));
    for w in [72., 280., 420., 584.] {
        ui.set_side_w(w);
        render(&window, 800, 800, &format!("p34-kenar-{w}"));
    }

    // --- Dalga 3 ---
    let phone = ui.global::<Phone>();
    // #18 Arama boş ekranı: türler ve ruh hâlleri (masaüstü ve telefon).
    search.set_status(0);
    search.set_recent(model(vec!["Örnek arama".into()]));
    ui.set_scene(11);
    window.set_size(PhysicalSize::new(1100, 800));
    render(&window, 1100, 800, "d3-arama-bos-masaustu");
    assert!(!by_label(&ui, "Lo-fi").is_empty(), "arama: tür çipleri");
    assert!(
        !by_label(&ui, "Sakin").is_empty(),
        "arama: ruh hâli çipleri"
    );
    phone.set_active(true);
    window.set_size(PhysicalSize::new(412, 860));
    render(&window, 412, 860, "d3-arama-bos-telefon");
    assert!(
        !by_label(&ui, "Kaldır").is_empty(),
        "telefon: son arama tek tek silinebilir"
    );
    phone.set_active(false);

    // #14 Boş liste: satır içi öneriler; dolu liste: zenginleştirme (tut/at).
    let d = ui.global::<DetailState>();
    let enrich = ui.global::<EnrichState>();
    let rows = |kept: &[bool]| {
        model(
            kept.iter()
                .enumerate()
                .map(|(i, k)| EnrichRow {
                    title: format!("Önerilen şarkı {}", i + 1).into(),
                    artist: "Örnek sanatçı".into(),
                    kept: *k,
                })
                .collect(),
        )
    };
    d.set_kind("playlist".into());
    d.set_local(true);
    d.set_status(1);
    d.set_title("Yeni liste".into());
    d.set_tracks(model(Vec::new()));
    d.set_selected(model(Vec::new()));
    enrich.set_enrich(false);
    enrich.set_status(2);
    enrich.set_rows(rows(&[true; 4]));
    ui.set_scene(0);
    window.set_size(PhysicalSize::new(1100, 900));
    render(&window, 1100, 900, "d3-bos-liste-oneriler");
    assert!(
        by_label(&ui, "Listeye ekle").len() >= 4,
        "boş liste: her öneri tek dokunuşla eklenir"
    );
    phone.set_active(true);
    window.set_size(PhysicalSize::new(412, 860));
    render(&window, 412, 860, "d3-bos-liste-oneriler-telefon");
    phone.set_active(false);
    d.set_title("Yol listesi".into());
    d.set_tracks(model(sample_rows()));
    d.set_selected(model(vec![false; 8]));
    enrich.set_enrich(true);
    enrich.set_rows(rows(&[true, false, true, true, false]));
    enrich.set_kept_count(3);
    window.set_size(PhysicalSize::new(1100, 900));
    render(&window, 1100, 900, "d3-zenginlestir");
    assert!(
        !by_label(&ui, "Listeyi zenginleştir").is_empty(),
        "dolu liste: zenginleştir çipi"
    );
    assert_eq!(
        distinct_buttons(&ui, "Tut"),
        2,
        "atılan öneriler geri alınabilir"
    );
    enrich.set_status(0);

    // #17 Cihaz paneli: "Bu cihazda devam et".
    let handoff = ui.global::<HandoffState>();
    handoff.set_targets(model(vec![
        HandoffTarget {
            key: "d:1".into(),
            label: "Örnek telefon".into(),
        },
        HandoffTarget {
            key: "h:2".into(),
            label: "Örnek bilgisayar".into(),
        },
    ]));
    ui.set_scene(22);
    window.set_size(PhysicalSize::new(420, 420));
    render(&window, 420, 420, "d3-cihazda-devam-et");
    assert_eq!(distinct_buttons(&ui, "Örnek telefon"), 1, "devir hedefi");
    handoff.set_targets(model(Vec::new()));
    render(&window, 420, 420, "d3-cihazda-devam-et-bos");
    ui.set_scene(3);
    window.set_size(PhysicalSize::new(1280, 120));
    render(&window, 1280, 120, "d3-calar-cubugu-1280");
    assert!(
        !by_label(&ui, "Cihazlar").is_empty(),
        "çalar çubuğu: cihaz seçici"
    );

    // #10 Söz kartı: satır seçimi ve önizleme (örnek, uydurma sözler).
    let now = ui.global::<NowState>();
    // Sonraki (Dalga 2) sahneler bu sözleri görmesin: önceki durum sonunda geri yüklenir.
    let saved_lyrics = (
        now.get_lyrics_kind(),
        now.get_lines(),
        now.get_line_times(),
        now.get_current(),
    );
    now.set_lyrics_kind(1);
    now.set_lines(model(vec![
        "Gece uzun, yollar sessiz".into(),
        "Bir şarkı çalıyor uzaktan".into(),
        "Sesin geliyor rüzgârla".into(),
        "Ve ben hâlâ buradayım".into(),
        "Işıklar sönmeden önce".into(),
    ]));
    now.set_line_times(model(vec![0, 4000, 8000, 12000, 16000]));
    now.set_current(1);
    let card = ui.global::<LyricCard>();
    card.set_selecting(true);
    card.set_marks(model(vec![false, true, true, false, false]));
    card.set_count(2);
    ui.set_scene(23);
    window.set_size(PhysicalSize::new(560, 720));
    render(&window, 560, 720, "d3-soz-secimi");
    assert!(
        !by_label(&ui, "Kart oluştur").is_empty(),
        "söz seçimi: kart oluştur"
    );
    // Çalan satır seçili değilken; telefonda tam ekran boyunda ve düz sözde.
    now.set_current(0);
    render(&window, 560, 720, "secim-panel");
    ui.set_lyrics_large(true);
    window.set_size(PhysicalSize::new(412, 860));
    render(&window, 412, 860, "secim-telefon");
    // Çalan satır değişince yerleşim oynamaz: satırlar parmağın altında kalır.
    let place = |label: &str| rect(&by_label(&ui, label)[0]);
    let before = place("Ve ben hâlâ buradayım");
    now.set_current(2);
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(30));
        render(&window, 412, 860, "");
    }
    assert_eq!(
        place("Ve ben hâlâ buradayım"),
        before,
        "seçim sürerken satır kaydı"
    );
    ui.global::<Settings>().set_light_theme(true);
    render(&window, 412, 860, "secim-telefon-acik");
    ui.global::<Settings>().set_light_theme(false);
    let timed = now.get_lines();
    now.set_plain_lines(timed.clone());
    now.set_lines(model(Vec::new()));
    now.set_lyrics_kind(2);
    render(&window, 412, 860, "secim-duz-soz");
    now.set_lyrics_kind(1);
    now.set_lines(timed);
    now.set_plain_lines(model(Vec::new()));
    ui.set_lyrics_large(false);
    // Kart sayfası (kartın kendisi tests/cards.rs'de, akışı tests/card_sheet.rs'de denenir).
    let sheet = ui.global::<CardSheet>();
    sheet.set_title("Söz kartı".into());
    sheet.set_text_action("Metni kopyala".into());
    sheet.set_preview_a(cover(1));
    sheet.set_looks(model(
        ["Kapak", "Söz", "Gece"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| CardLook {
                id: i as i32,
                name: name.into(),
                thumb: cover(i as u8),
            })
            .collect(),
    ));
    ui.set_scene(24);
    window.set_size(PhysicalSize::new(1100, 800));
    render(&window, 1100, 800, "d3-soz-karti-masaustu");
    assert!(
        !by_label(&ui, "Görüntüyü kopyala").is_empty(),
        "masaüstü: görüntüyü kopyala"
    );
    phone.set_active(true);
    window.set_size(PhysicalSize::new(412, 860));
    render(&window, 412, 860, "d3-soz-karti-telefon");
    assert!(!by_label(&ui, "Paylaş").is_empty(), "telefon: paylaş");
    phone.set_active(false);
    card.set_selecting(false);
    now.set_lyrics_kind(saved_lyrics.0);
    now.set_lines(saved_lyrics.1);
    now.set_line_times(saved_lyrics.2);
    now.set_current(saved_lyrics.3);

    // Dalga 2: telefon sahneleri, kurgu örnek verilerle.
    window.set_size(PhysicalSize::new(390, 844));
    ui.global::<Phone>().set_active(true);
    let mut now = app.get_now();
    now.title = "Örnek şarkı".into();
    now.artist = "Örnek sanatçı".into();
    now.has_track = true;
    now.playing = true;
    now.recommended = true;
    now.shuffle_mode = 2;
    now.duration_ms = 180_000;
    now.duration_text = "3:00".into();
    app.set_now(now);
    app.set_sleep_active(true);
    app.set_sleep_text("14:32".into());
    ui.set_scene(17);
    render(&window, 390, 844, "dalga2-simdi-caliyor");
    // Dalga 3 ile birleşim: alt satırdaki cihaz düğmesi devir alt sayfasını açar.
    assert!(
        !by_label(&ui, "Cihazlar").is_empty(),
        "telefon şimdi çalıyor: cihaz seçici"
    );
    now_playing_scrolled(&window, &ui);
    ui.global::<AudioState>().set_tune_open(true);
    ui.set_scene(18);
    render(&window, 390, 844, "dalga2-hiz-ton-dongu");
    ui.global::<AudioState>().set_tune_open(false);
    let option = ui.global::<OptionSheet>();
    option.set_title("Uyku zamanlayıcısı".into());
    option.set_options(model(vec![
        "Kapalı".into(),
        "15 dk".into(),
        "30 dk".into(),
        "45 dk".into(),
        "60 dk".into(),
        "Şarkı bitince".into(),
    ]));
    option.set_selected(1);
    option.set_open(true);
    ui.set_scene(19);
    render(&window, 390, 844, "dalga2-uyku");
    option.set_open(false);

    ui.set_scene(21);
    for density in 0..4 {
        library.set_density(density);
        render(&window, 390, 844, &format!("dalga2-kitaplik-{density}"));
    }
    library.set_offline_only(true);
    library.set_offline_status(1);
    library.set_offline_tracks(model(sample_rows()));
    render(&window, 390, 844, "dalga2-cevrimdisi");
    library.set_offline_only(false);
    ui.set_scene(20);
    let stats = ui.global::<StatisticsState>();
    stats.set_minutes("120".into());
    stats.set_streak("3".into());
    stats.set_longest("7".into());
    stats.set_hours(model(vec![0.4; 24]));
    render(&window, 390, 844, "dalga2-istatistik");
    window.set_size(PhysicalSize::new(844, 390));
    ui.set_scene(17);
    render(&window, 844, 390, "dalga2-simdi-caliyor-yatay");
    window.set_size(PhysicalSize::new(390, 844));
    save_sheet_greyed_computer_lists(&window, &ui);
}

/// Telefon Şimdi çalıyor, yarı kaydırılmış: şarkı adı ekranda iki kez okunmaz, "Şarkı sözlerini
/// göster" düğmesi son söz satırından ayrı durur.
fn now_playing_scrolled(window: &MinimalSoftwareWindow, ui: &VisualHarness) {
    let now = ui.global::<NowState>();
    let (kind, lines) = (now.get_lyrics_kind(), now.get_lines());
    now.set_lyrics_kind(1);
    now.set_lines(model(vec![
        "Gece uzun, yollar sessiz".into(),
        "Bir şarkı çalıyor uzaktan".into(),
        "Sesin geliyor rüzgârla".into(),
        "Ve ben hâlâ buradayım".into(),
    ]));
    ui.global::<Settings>().set_motion_level(0);
    // Görünmeyen öğe sorguda çıkmaz.
    let one = |suffix: &'static str| by_id_suffix(ui, suffix).into_iter().next();
    let mut shown = 0;
    for step in 0..=90 {
        let scroll = step as f32 * 8.0;
        ui.set_now_scroll(scroll);
        render(window, 390, 844, "");
        let title = one("::titles").map(|t| rect(&t));
        assert!(step > 0 || title.is_some(), "büyük ad başta görünür");
        if let Some(sticky) = one("::sticky").filter(|s| s.computed_opacity() > 0.0) {
            shown += 1;
            // Tamamen ekrandan çıkan ad sorguda hiç yoktur.
            assert!(
                title.is_none_or(|t| t.3 <= rect(&sticky).3 + 0.5),
                "{scroll}: büyük ad {title:?} yapışkan başlıkla birlikte görünüyor"
            );
        } else {
            assert!(
                title.is_some(),
                "{scroll}: şarkı adı hiçbir yerde görünmüyor"
            );
        }
    }
    assert!(shown > 5, "yapışkan başlık hiç görünmedi");
    for (scroll, name) in [
        (180.0, "calan-kaydirma-1"),
        (460.0, "calan-kaydirma-2"),
        (620.0, "calan-kaydirma-3"),
    ] {
        ui.set_now_scroll(scroll);
        render(window, 390, 844, name);
    }
    let label = by_label(ui, "Şarkı sözlerini göster");
    let button = label.iter().map(rect).min_by(|a, b| b.1.total_cmp(&a.1));
    let last = by_label(ui, "Ve ben hâlâ buradayım");
    if let (Some(button), Some(last)) = (button, last.first().map(rect)) {
        assert!(
            button.1 >= last.3 + 8.0,
            "düğme {button:?} söze yapışık {last:?}"
        );
    } else {
        panic!("söz önizlemesi bulunamadı");
    }
    // Keşfet: kapak kutunun tepesindedir, şarkı adının altına girmez. Kapaklar telefondaki gibi
    // köşeleri işlenmiş kart kapağıdır.
    let related = now.get_related();
    let item = |title: &str, hue: u8| RelatedItem {
        title: title.into(),
        artist: "Örnek Sanatçı".into(),
        art: to_image(&flowy_app::images::light_cover(&cover_rgba(hue), 96, 5)),
        art_url: "".into(),
    };
    now.set_related(model(vec![item("Benzer şarkı", 1), item("Öteki şarkı", 3)]));
    let bounds = (0..150)
        .find_map(|step| {
            ui.set_now_scroll(step as f32 * 20.0);
            render(window, 390, 844, "");
            by_label(ui, "Benzer şarkı, Örnek Sanatçı")
                .first()
                .map(rect)
                .filter(|b| b.3 < 780.0)
        })
        .expect("Keşfet kutusu");
    render(window, 390, 844, "calan-kesfet");
    let art = one("::related-art").map(|a| rect(&a)).expect("kapak");
    let title = one("::related-title").map(|t| rect(&t)).expect("ad");
    assert!(
        (art.1 - bounds.1).abs() < 0.5 && art.3 <= title.1,
        "kapak {art:?}, kutu {bounds:?}, ad {title:?}"
    );
    now.set_related(related);
    ui.set_now_scroll(0.0);
    now.set_lyrics_kind(kind);
    now.set_lines(lines);
}

// Telefon "Kaydedildiği çalma listesi" sayfası: bilgisayar listeleri bağ henüz onaylanmamışken de
// seçilebilir (ekleme telefonda bekler, ipucu altta); hiç liste bilinmiyorsa tek gri açıklama satırı.
fn save_sheet_greyed_computer_lists(window: &MinimalSoftwareWindow, ui: &VisualHarness) {
    ui.global::<Phone>().set_active(true);
    let row = |name: &str, detail: &str, kind: i32, contains: bool| SaveRow {
        name: name.into(),
        detail: detail.into(),
        kind,
        contains,
        art_url: Default::default(),
        art: Default::default(),
    };
    let sheet = ui.global::<SaveSheet>();
    sheet.set_rows(model(vec![
        row("Beğenilen şarkılar", "12 şarkı", 0, true),
        row("Yol listesi", "8 şarkı", 1, false),
        row("Sabah (bilgisayar)", "21 şarkı", 2, false),
        row("Antrenman (bilgisayar)", "34 şarkı", 2, true),
    ]));
    sheet.set_hint("Eklemeler telefonda bekler; bilgisayar izin verip aynı ağda olunca gönderilir. İzin için bilgisayarda Ayarlar → Cihazlar → bu telefon → 'Kitaplığı düzenleyebilir' seçeneğini aç.".into());
    sheet.set_open(true);
    ui.set_scene(25);
    window.set_size(PhysicalSize::new(390, 844));
    render(window, 390, 844, "");
    render(
        window,
        390,
        844,
        "surum-051-kaydet-bilgisayar-listeleri-secilebilir",
    );
    assert!(
        !by_label(ui, "Sabah (bilgisayar), 21 şarkı").is_empty(),
        "bilgisayar listesi gizlenmedi"
    );
    sheet.set_rows(model(vec![
        row("Beğenilen şarkılar", "12 şarkı", 0, true),
        row("Yol listesi", "8 şarkı", 1, false),
        row("Bilgisayardaki listeler", "", 3, false),
    ]));
    sheet.set_hint(
        "Bilgisayar listelerini görmek için telefonu bir kez aynı Wi-Fi'de bilgisayara bağla"
            .into(),
    );
    render(
        window,
        390,
        844,
        "surum-051-kaydet-bilgisayar-listesi-bilinmiyor",
    );
    // Kapaklar: yerel ve bilgisayar listeleri aynı kuralla; kapağı olmayan liste simgede kalır,
    // tek bilgisayar olduğundan satır adlarında bilgisayar adı yok.
    let cover = |from: [u8; 3], to: [u8; 3]| {
        let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(72, 72);
        let px = buf.make_mut_slice();
        for (i, p) in px.iter_mut().enumerate() {
            let (x, y) = ((i % 72) as u32, (i / 72) as u32);
            let t = (x + y) * 255 / 142;
            let mix = |a: u8, b: u8| ((a as u32 * (255 - t) + b as u32 * t) / 255) as u8;
            *p = slint::Rgba8Pixel::new(
                mix(from[0], to[0]),
                mix(from[1], to[1]),
                mix(from[2], to[2]),
                255,
            );
        }
        slint::Image::from_rgba8(buf)
    };
    let with_art = |mut r: SaveRow, img: Option<slint::Image>| {
        if let Some(img) = img {
            r.art_url = "mozaik".into();
            r.art = img;
        }
        r
    };
    sheet.set_rows(model(vec![
        row("Beğenilen şarkılar", "412 şarkı", 0, true),
        with_art(
            row("Yol listesi", "8 şarkı", 1, false),
            Some(cover([200, 80, 60], [250, 200, 90])),
        ),
        row("Kapaksız liste", "3 şarkı", 1, false),
        with_art(
            row("16.", "27 şarkı", 2, true),
            Some(cover([40, 90, 170], [120, 220, 200])),
        ),
        with_art(
            row("Antrenman", "34 şarkı", 2, false),
            Some(cover([90, 40, 140], [230, 120, 180])),
        ),
        row("Bilgisayarda kapaksız", "2 şarkı", 2, false),
    ]));
    sheet.set_hint("".into());
    render(
        window,
        390,
        844,
        "surum-054-kaydet-kapaklar-karisik-listeler",
    );
}

// Geri bildirim sınırı: Slint'in kod noktası sayımı ve taşma kırpması Rust'tan gelir
// (controller.rs ile aynı kurulum).
fn wire_feedback_limit(f: &FeedbackState) {
    f.on_count_points(|t| flowy_app::pages::feedback_points(&t) as i32);
    f.on_fit_points(|t, caret, max| {
        let (caret, max) = (caret.max(0) as usize, max.max(0) as usize);
        match flowy_app::pages::feedback_fit(&t, caret, max) {
            Some((text, caret)) => FeedbackFit {
                text: text.into(),
                caret: caret as i32,
                changed: true,
            },
            None => FeedbackFit {
                text: t,
                caret: caret as i32,
                changed: false,
            },
        }
    });
}
