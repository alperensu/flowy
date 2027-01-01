//! Penceresiz ilk kurulum görüntüleri. Gerçek cihaz, hesap veya ağ kullanılmaz.
#![cfg(windows)]

use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use flowy_app::cards::color::contrast;
use flowy_app::{
    AppWindow, DevicesState, HomeState, LocalFilesState, LocalRootRow, Phone, SeedChip, Settings,
    SettingsState, SetupState, Theme,
};
use i_slint_backend_testing::{ElementHandle, ElementQuery};
use i_slint_renderer_skia::{SkiaRenderer, SkiaSharedContext};
use slint::platform::{
    Platform, PlatformError, Renderer, WindowAdapter, WindowEvent, update_timers_and_animations,
};
use slint::{ComponentHandle, Image, ModelRc, PhysicalSize, VecModel, Window, WindowSize};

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

fn elements(ui: &AppWindow, id: &str) -> Vec<ElementHandle> {
    // Derleyicinin iç katmanları aynı öğeyi birkaç kez döndürebilir; yer ve boyut ayırt eder.
    let mut found: Vec<ElementHandle> = Vec::new();
    for e in ElementQuery::from_root(ui)
        .match_descendants()
        .match_id(id)
        .find_all()
    {
        let same = |f: &ElementHandle| {
            f.absolute_position() == e.absolute_position() && f.size() == e.size()
        };
        if !found.iter().any(same) {
            found.push(e);
        }
    }
    found
}

fn element(ui: &AppWindow, id: &str) -> ElementHandle {
    elements(ui, id)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("Öğe bulunamadı: {id}"))
}

fn bottom(e: &ElementHandle) -> f32 {
    e.absolute_position().y + e.size().height
}

fn center_y(e: &ElementHandle) -> f32 {
    e.absolute_position().y + e.size().height / 2.
}

/// Yerleşim kusurlarını biriktirir: ilk kusurda durmaz, bütün kareler çizilir, sonda hepsi yazılır.
static KUSURLAR: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

macro_rules! denetle {
    ($ok:expr, $($yazi:tt)+) => {
        let tamam: bool = $ok;
        if !tamam {
            KUSURLAR.lock().unwrap().push(format!($($yazi)+));
        }
    };
}

fn check_rows(ui: &AppWindow, view: &ElementHandle, page: usize, name: &str) {
    let (row_id, icon_id) = match page {
        3 => ("SourceRow::detail", "SourceRow::action-box"),
        6 => ("PerformancePage::row", "PerformancePage::radio-mark"),
        7 => ("SummaryPage::row", "SummaryPage::pencil"),
        _ => return,
    };
    // Slint, görünür alanın dışındaki simgeyi sorgudan çıkarır. Kısmen görünen
    // satırı da ancak simgesinin merkezi görünür alandaysa karşılaştır.
    let visible =
        |e: &ElementHandle| center_y(e) >= view.absolute_position().y && center_y(e) < bottom(view);
    let rows: Vec<_> = elements(ui, row_id).into_iter().filter(visible).collect();
    let icons: Vec<_> = elements(ui, icon_id).into_iter().filter(visible).collect();
    denetle!(
        !rows.is_empty() && rows.len() == icons.len(),
        "{name} {page}: {} satır, {} simge",
        rows.len(),
        icons.len()
    );
    for (row, icon) in rows.iter().zip(&icons) {
        denetle!(
            (center_y(row) - center_y(icon)).abs() <= 1.,
            "{name} {page}: {icon_id} y={}, satır y={}",
            center_y(icon),
            center_y(row)
        );
    }
}

fn check_languages(ui: &AppWindow, frame: &image::RgbaImage, name: &str, limit: f32) {
    let rows = elements(ui, "SetupLanguages::language");
    // Sığmayan satırlar kaydırılınca görünür; liste yine de boş olamaz.
    denetle!(rows.len() >= 4, "{name}: dil listesi {}", rows.len());
    let selected = ui.global::<SetupState>().get_language() as usize;
    for (i, row) in rows.iter().enumerate() {
        let pos = row.absolute_position();
        let size = row.size();
        // Yazı ve onay simgesinden uzak, satırın iki kenarında zemini örnekle.
        let ink = if i == selected {
            [255, 217, 176]
        } else {
            [42, 10, 22]
        };
        for x in [pos.x + 8., pos.x + size.width - 8.] {
            for y in [pos.y + 6., center_y(row), bottom(row) - 6.] {
                if y >= limit {
                    continue;
                }
                let pixel = frame.get_pixel(x as u32, y as u32).0;
                let ratio = contrast(ink, [pixel[0], pixel[1], pixel[2]]);
                denetle!(
                    ratio >= 4.5,
                    "{name}: dil {i} ({x}, {y}) {pixel:?}, karşıtlık {ratio:.2}"
                );
            }
        }
    }
}

fn check_layout(ui: &AppWindow, frame: &image::RgbaImage, page: usize, name: &str) {
    let view = element(ui, "SetupFrame::view");
    let next = element(ui, "SetupFrame::next");
    let body = element(
        ui,
        if page == 1 {
            "SetupFrame::languages"
        } else {
            "SetupFrame::body"
        },
    );
    let top = view.absolute_position().y;
    denetle!(
        (body.absolute_position().y - top).abs() <= 0.5,
        "{name} {page}: içerik baştan açılmadı, y={} yerine {top}",
        body.absolute_position().y
    );
    if view.absolute_position().x < next.absolute_position().x + next.size().width {
        denetle!(
            bottom(&view) <= next.absolute_position().y + 0.5,
            "{name} {page}: düğme içeriği örtüyor"
        );
    }
    // Görünen alanı aşan yazılar kaydırılabilir içeriğin içinde kalmalı.
    for text in body.query_descendants().match_inherits("Text").find_all() {
        if text.size().height == 0. || text.computed_opacity() == 0. {
            continue;
        }
        denetle!(
            bottom(&text) <= bottom(&body) + 1.,
            "{name} {page}: {:?} y={} içerik sonu {}",
            text.id(),
            bottom(&text),
            bottom(&body)
        );
    }
    if page == 1 {
        check_languages(ui, frame, name, bottom(&view));
    }
    check_rows(ui, &view, page, name);
    if page == 3 && name == "tel-412" {
        let boxes =
            ["youtube", "aktar", "klasor"].map(|id| element(ui, &format!("MusicPage::{id}")));
        let tall = boxes[0].size().height;
        for b in &boxes {
            denetle!(
                (b.size().height - tall).abs() <= 0.5 && b.size().height <= 130.,
                "{name} {page}: kutu boyu {} (ilki {tall})",
                b.size().height
            );
        }
        denetle!(
            bottom(&boxes[2]) <= bottom(&view) + 0.5,
            "{name} {page}: üçüncü kaynak kutusu düğmenin altında kalıyor"
        );
    }
}

fn examples(ui: &AppWindow) {
    let files = ui.global::<LocalFilesState>();
    files.set_roots(ModelRc::new(VecModel::from(vec![LocalRootRow {
        name: "Müzik".into(),
        ..Default::default()
    }])));
    files.set_track_count(214);
    let home = ui.global::<HomeState>();
    home.set_genre_on(ModelRc::new(VecModel::from(
        (0..12).map(|i| i == 2 || i == 4).collect::<Vec<_>>(),
    )));
    let artists = ["Duman", "mor ve ötesi", "Şebnem Ferah", "Barış Manço"];
    home.set_seed_picked(ModelRc::new(VecModel::from(
        artists
            .iter()
            .enumerate()
            .map(|(i, name)| SeedChip {
                id: format!("ornek{i}").into(),
                name: (*name).into(),
                initials: ["D", "MV", "ŞF", "BM"][i].into(),
                ..Default::default()
            })
            .collect::<Vec<_>>(),
    )));
    let devices = ui.global::<DevicesState>();
    let qr = flowy_app::pages::devices::qr_image("Örnek, gerçek bir bağlantı değildir").unwrap();
    devices.set_pairing_open(true);
    devices.set_pair_qr(Image::from_rgba8(qr));
    devices.set_pair_left("1:47".into());
    ui.global::<SetupState>().set_from_library(true);
}

#[test]
fn setup_shots() {
    let yuzey = Rc::new(OnceCell::new());
    slint::platform::set_platform(Box::new(Zemin(yuzey.clone()))).expect("platform");
    let ui = AppWindow::new().expect("pencere");
    slint::select_bundled_translation("tr").expect("Türkçe");
    flowy_app::plakci::onizle(&ui);
    let settings = ui.global::<Settings>();
    settings.set_motion_level(0);
    settings.set_titlebar(true);
    ui.global::<SettingsState>().set_startup_supported(true);
    let setup = ui.global::<SetupState>();
    setup.set_active(true);
    ui.show().expect("göster");
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let dir = std::env::var_os("FLOWY_SETUP_DIR").map(PathBuf::from);
    if let Some(d) = &dir {
        std::fs::create_dir_all(d).expect("dizin");
        std::fs::write(
            d.join("ORNEK-VERI.txt"),
            "Bütün adlar ve sayılar örnektir. QR kodu bağlantı içermez.\n",
        )
        .unwrap();
    }
    let mut count = 0;
    let mut draw = |name: &str, w: u32, h: u32, phone: bool, tag: &str, scale: f32, kind: i32| {
        slint::select_bundled_translation(tag).unwrap();
        settings.set_japanese_font(tag == "ja");
        settings.set_text_scale(scale);
        ui.global::<Theme>().set_kind(kind);
        ui.global::<Phone>().set_enabled(phone);
        ui.global::<Phone>().set_active(phone);
        ui.global::<Phone>().set_landscape(phone && w > h);
        yuzey
            .get()
            .unwrap()
            .set_size(WindowSize::Physical(PhysicalSize::new(w, h)));
        setup.set_language(flowy_app::i18n::option_index(tag) - 1);
        for (i, title) in [
            "dil", "gorunum", "muzik", "zevk", "telefon", "ayar", "bitis",
        ]
        .iter()
        .enumerate()
        {
            setup.set_step(i as i32 + 1);
            setup.set_focus_tick(setup.get_focus_tick() + 1);
            for _ in 0..3 {
                update_timers_and_animations();
                let _ = ui.window().take_snapshot();
            }
            let pixels = ui.window().take_snapshot().expect("görüntü");
            assert_eq!((pixels.width(), pixels.height()), (w, h));
            let first = pixels.as_slice()[0];
            assert!(
                pixels.as_slice().iter().any(|p| *p != first),
                "{name} {title}"
            );
            let frame = image::RgbaImage::from_raw(w, h, pixels.as_bytes().to_vec()).unwrap();
            if let Some(d) = &dir {
                frame
                    .save(d.join(format!("{name}-{}-{title}.png", i + 1)))
                    .unwrap();
            }
            check_layout(&ui, &frame, i + 1, name);
            count += 1;
        }
    };
    draw("bos", 1280, 800, false, "tr", 1.0, 1);
    examples(&ui);
    let sizes = [
        ("masa", 1280, 800, false),
        ("masa-900", 900, 700, false),
        ("masa-640", 640, 600, false),
        ("tel", 390, 844, true),
        ("tel-360", 360, 780, true),
        ("yatay", 844, 390, true),
    ];
    for tag in ["tr", "de", "ru", "ja", "en", "es", "pt-BR", "fr"] {
        for (size, w, h, phone) in sizes {
            let name = match (size, tag) {
                (_, "tr") => size.to_string(),
                _ => format!("{size}-{tag}"),
            };
            draw(&name, w, h, phone, tag, 1.0, 1);
            if matches!(size, "tel-360" | "masa") {
                let prefix = if size == "tel-360" { "tel" } else { size };
                let name = if tag == "tr" {
                    format!("{prefix}-120")
                } else {
                    format!("{prefix}-{tag}-120")
                };
                draw(&name, w, h, phone, tag, 1.2, 1);
            }
        }
    }
    // Yaygın telefon boyu: müzik kaynaklarının üçü de ekranda, kendi boyunda ve eşit.
    draw("tel-412", 412, 915, true, "tr", 1.0, 1);
    draw("masa-klasik", 1280, 800, false, "tr", 1.0, 0);
    draw("tel-klasik", 390, 844, true, "tr", 1.0, 0);
    flowy_app::sinema::onizle(&ui);
    draw("masa-sinema", 1280, 800, false, "tr", 1.0, 2);
    draw("tel-sinema", 390, 844, true, "tr", 1.0, 2);
    flowy_app::hifi::onizle(&ui);
    for (kind, ad) in [
        (0, "Klasik"),
        (1, "Plakçı"),
        (2, "Sinema"),
        (3, "Hi-Fi"),
        (10, "Simsiyah"),
        (7, "Flowfy"),
        (9, "Flowtube"),
    ] {
        assert_eq!(setup.invoke_theme_name(kind), ad);
    }
    draw("masa-hifi", 1280, 800, false, "tr", 1.0, 3);
    draw("masa-640-hifi", 640, 600, false, "tr", 1.0, 3);
    draw("tel-hifi", 390, 844, true, "tr", 1.0, 3);
    draw("tel-360-hifi", 360, 780, true, "de", 1.2, 3);
    assert_eq!(count, 518);
    println!("{count} kurulum görüntüsü");
    let kusurlar = KUSURLAR.lock().unwrap();
    assert!(
        kusurlar.is_empty(),
        "{} yerleşim kusuru:\n{}",
        kusurlar.len(),
        kusurlar.join("\n")
    );
}
