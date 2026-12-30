//! Penceresiz ilk kurulum görüntüleri. Gerçek cihaz, hesap veya ağ kullanılmaz.
#![cfg(all(windows, feature = "theme-preview"))]

use std::cell::{Cell, OnceCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use flowy_app::{
    AppWindow, DevicesState, HomeState, LocalFilesState, LocalRootRow, Phone, SeedChip, Settings,
    SettingsState, SetupState, Theme,
};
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
    let mut draw =
        |name: &str, w: u32, h: u32, phone: bool, tag: &str, scale: f32, classic: bool| {
            slint::select_bundled_translation(tag).unwrap();
            settings.set_japanese_font(tag == "ja");
            settings.set_text_scale(scale);
            ui.global::<Theme>().set_kind(if classic { 0 } else { 1 });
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
                if let Some(d) = &dir {
                    image::RgbaImage::from_raw(w, h, pixels.as_bytes().to_vec())
                        .unwrap()
                        .save(d.join(format!("{name}-{}-{title}.png", i + 1)))
                        .unwrap();
                }
                count += 1;
            }
        };
    draw("bos", 1280, 800, false, "tr", 1.0, false);
    examples(&ui);
    for (name, w, h, phone) in [
        ("masa", 1280, 800, false),
        ("masa-900", 900, 700, false),
        ("masa-640", 640, 600, false),
        ("tel", 390, 844, true),
        ("tel-360", 360, 780, true),
        ("yatay", 844, 390, true),
    ] {
        draw(name, w, h, phone, "tr", 1.0, false);
    }
    for tag in ["de", "ru", "ja"] {
        draw(&format!("masa-{tag}"), 1280, 800, false, tag, 1.0, false);
        draw(&format!("tel-{tag}"), 360, 780, true, tag, 1.0, false);
    }
    draw("masa-120", 1280, 800, false, "tr", 1.2, false);
    draw("tel-120", 360, 780, true, "tr", 1.2, false);
    draw("masa-klasik", 1280, 800, false, "tr", 1.0, true);
    draw("tel-klasik", 390, 844, true, "tr", 1.0, true);
    assert_eq!(count, 119);
    println!("{count} kurulum görüntüsü");
}
