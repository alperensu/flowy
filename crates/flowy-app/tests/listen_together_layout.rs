//! Gerçek Flowy penceresini başsız Slint yazılım çizicisiyle çizer.

use std::cell::RefCell;
use std::rc::Rc;

use flowy_app::{AppState, AppWindow, ConnectionsState, Page, Settings, SettingsState};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel, platform::update_timers_and_animations};

struct Software(Rc<RefCell<Vec<Rc<MinimalSoftwareWindow>>>>);

impl Platform for Software {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        self.0.borrow_mut().push(window.clone());
        Ok(window)
    }
}

fn render(window: &MinimalSoftwareWindow, width: u32, height: u32, name: &str) {
    let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
    window.request_redraw();
    assert!(window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width as usize);
    }));
    if let Some(dir) = std::env::var_os("FLOWY_RENDER_DIR") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).expect("PNG klasörü");
        let rgb: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        image::RgbImage::from_raw(width, height, rgb)
            .expect("RGB görüntü")
            .save(dir.join(format!("{name}-{width}.png")))
            .expect("PNG");
    }
}

#[test]
fn renders_settings_and_bar_at_supported_widths() {
    let windows = Rc::new(RefCell::new(Vec::new()));
    slint::platform::set_platform(Box::new(Software(windows.clone()))).expect("başsız platform");
    for (width, height) in [(640, 1400), (1280, 1400), (1920, 1400)] {
        let ui = AppWindow::new().expect("Flowy");
        let window = windows.borrow().last().expect("pencere").clone();
        let settings = ui.global::<Settings>();
        settings.set_light_mode(true);
        settings.set_motion_level(0);
        let app = ui.global::<AppState>();
        let connections = ui.global::<ConnectionsState>();
        connections.set_discord_available(true);
        connections.set_discord_on(true);
        connections.set_discord_listen_together(true);
        let settings_state = ui.global::<SettingsState>();
        window.set_size(PhysicalSize::new(width, height));
        app.set_page(Page::Settings);
        settings_state.set_category(9);
        settings_state.set_query("birlikte".into());
        settings_state.set_hits("|conn-discord-together|".into());
        settings_state.set_hit_count(1);
        settings_state.set_first_hit("conn-discord-together".into());
        settings_state.set_searching(true);
        app.set_listen_together("".into());
        ui.show().expect("başsız gösterim");
        update_timers_and_animations();
        render(&window, width, height, "baglantilar");

        app.set_page(Page::Home);
        settings_state.set_searching(false);
        app.set_listen_together("Deniz Yılmaz ile birlikte dinliyorsun".into());
        app.set_listen_together_status("Canlı eşitleme".into());
        update_timers_and_animations();
        render(&window, width, height, "birlikte-dinle");

        app.set_listen_together_status(
            "Discord ile eşitlendi — duraklatma ve atlama karşıya gitmez".into(),
        );
        app.set_listen_together_hint("Yeniden eşitlemek için Discord'dan tekrar katıl".into());
        update_timers_and_animations();
        render(&window, width, height, "birlikte-dinle-discord");

        // Ev sahibi: misafir sayısı, ayrılma düğmesi yok.
        app.set_listen_together_hint("".into());
        app.set_listen_together_host(true);
        app.set_listen_together("2 kişi seninle dinliyor".into());
        app.set_listen_together_status("Çalma, duraklatma ve atlama herkes için geçerli".into());
        update_timers_and_animations();
        render(&window, width, height, "birlikte-dinle-ev-sahibi");
        app.set_listen_together_host(false);
    }
}
