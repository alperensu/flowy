//! Ayarlar > Ses ve kulaklık seçici. Yalnız örnek veriler, ağ ve gerçek pencere yok.

use std::rc::Rc;
use std::sync::atomic::{AtomicI32, Ordering};

use flowy_app::{
    AppState, AppWindow, HeadphoneResult, HeadphoneState, Page, Phone, Settings, SettingsState,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, SharedString, VecModel};

struct Software(Rc<MinimalSoftwareWindow>);

impl Platform for Software {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn render(window: &MinimalSoftwareWindow, name: &str, w: u32, h: u32) {
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
    }
    assert!(buf.iter().any(|p| *p != buf[0]), "{name}");
    if let Some(dir) = std::env::var_os("FLOWY_HEADPHONE_RENDER_DIR") {
        std::fs::create_dir_all(&dir).unwrap();
        let raw = buf.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        image::RgbImage::from_raw(w, h, raw)
            .unwrap()
            .save(std::path::Path::new(&dir).join(format!("{name}-{w}.png")))
            .unwrap();
    }
}

fn press(ui: &AppWindow, key: Key) {
    let text: SharedString = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    slint::platform::update_timers_and_animations();
}

#[test]
fn headphone_settings_and_picker_fit_desktop_and_phone() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Software(window.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    slint::select_bundled_translation("tr").unwrap();
    ui.show().unwrap();
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    ui.global::<Settings>().set_motion_level(0);
    ui.global::<AppState>().set_page(Page::Settings);
    flowy_app::audio_ui::install(&ui);
    let settings = ui.global::<SettingsState>();
    settings.set_category(3);
    let picker = ui.global::<HeadphoneState>();
    let selected = Rc::new(AtomicI32::new(-1));
    let choice = selected.clone();
    picker.on_select(move |i| choice.store(i, Ordering::Relaxed));
    let long = "Sony WH-1000XM5 • Studio Reference Edition • Special Edition • ".repeat(3);
    for lang in ["tr", "de", "ja"] {
        slint::select_bundled_translation(lang).unwrap();
        ui.global::<Settings>().set_japanese_font(lang == "ja");
        for (w, h) in [(1280, 800), (640, 760), (390, 844)] {
            let phone = w == 390;
            ui.global::<Phone>().set_enabled(phone);
            window.set_size(PhysicalSize::new(w, h));
            slint::platform::update_timers_and_animations();
            settings.set_phone_section(if phone { 3 } else { -1 });
            picker.set_name(long.as_str().into());
            picker.set_variant("ANC • Preset 1 • Reference".into());
            picker.set_enabled(true);
            render(&window, &format!("{lang}-ayar"), w, h);
            picker.set_results(ModelRc::default());
            picker.set_has_list(false);
            picker.set_stale(false);
            picker.set_failed(false);
            picker.set_query("".into());
            picker.set_open(true);
            render(&window, &format!("{lang}-indir"), w, h);
            picker.set_query("Sony".into());
            picker.set_has_list(true);
            picker.set_stale(true);
            picker.set_results(ModelRc::new(VecModel::from(vec![
                HeadphoneResult {
                    name: "Sony WH-1000XM5".into(),
                    variant: "ANC".into(),
                    has_link: true,
                },
                HeadphoneResult {
                    name: "Sony WH-1000XM5".into(),
                    variant: "Passive".into(),
                    has_link: true,
                },
                HeadphoneResult {
                    name: long.as_str().into(),
                    variant: long.as_str().into(),
                    has_link: false,
                },
            ])));
            render(&window, &format!("{lang}-liste"), w, h);
            if !phone {
                selected.store(-1, Ordering::Relaxed);
                press(&ui, Key::DownArrow);
                press(&ui, Key::DownArrow);
                press(&ui, Key::Return);
                assert_eq!(selected.load(Ordering::Relaxed), 1);
            }
            if lang == "tr" {
                picker.set_failed(true);
                render(&window, "tr-hata", w, h);
                picker.set_results(ModelRc::default());
                picker.set_failed(false);
                render(&window, "tr-bos", w, h);
            }
            press(&ui, if phone { Key::Back } else { Key::Escape });
            assert!(!picker.get_open());
        }
    }
}
