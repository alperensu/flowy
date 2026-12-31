//! Simsiyah teması gerçek uygulama penceresinde başsız çizilir: zemin her ekranda tam siyah
//! kalır. Şarkı ve liste adları ÖRNEKTİR. `FLOWY_RENDER_DIR` verilirse PNG yazılır.
//! Tek test: yazı tipi ve platform süreçte bir kez kurulur.
#![cfg(not(target_os = "android"))]

use std::rc::Rc;
use std::time::{Duration, Instant};

use flowy_app::{
    AppState, AppWindow, DetailState, NowPlayingView, Page, Phone, SettingsState, Settings, Theme,
    TrackRow,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn draw(window: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    let start = Instant::now();
    let size = window.size();
    let mut px = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
    while start.elapsed() < Duration::from_millis(300) {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut px, size.width as usize);
        });
        std::thread::sleep(Duration::from_millis(5));
    }
    px
}

/// Çizer, gerekirse kaydeder ve zeminin ağırlıkla tam siyah olduğunu sınar.
fn shot(window: &MinimalSoftwareWindow, name: &str) {
    let px = draw(window);
    let size = window.size();
    if let Some(dir) = std::env::var_os("FLOWY_RENDER_DIR") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = px.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        image::RgbImage::from_raw(size.width, size.height, bytes)
            .unwrap()
            .save(dir.join(format!("{name}.png")))
            .unwrap();
    }
    let black = px.iter().filter(|p| (p.r, p.g, p.b) == (0, 0, 0)).count();
    assert!(
        black * 2 > px.len(),
        "{name}: tam siyah piksel {black}/{}",
        px.len()
    );
}

#[test]
fn simsiyah_ekranlari_siyah_kalir() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    slint::select_bundled_translation("tr").unwrap();
    ui.global::<Settings>().set_motion_level(0);
    ui.global::<Theme>().set_siyah(true);

    let rows: Vec<TrackRow> = (0..8)
        .map(|i| TrackRow {
            key: format!("k{i}").into(),
            number: (i + 1).to_string().into(),
            title: format!("Örnek şarkı {}", i + 1).into(),
            artist: "Örnek sanatçı".into(),
            duration: "3:21".into(),
            liked: i % 3 == 0,
            ..Default::default()
        })
        .collect();
    let app = ui.global::<AppState>();
    app.set_now(NowPlayingView {
        has_track: true,
        playing: false,
        title: "Örnek şarkı 1".into(),
        artist: "Örnek sanatçı".into(),
        duration_ms: 241_000,
        ..Default::default()
    });
    app.set_position_ms(102_000);
    let detail = ui.global::<DetailState>();
    detail.set_kind("playlist".into());
    detail.set_title("Örnek liste".into());
    detail.set_tracks(ModelRc::new(VecModel::from(rows)));
    detail.set_status(1);
    app.set_page(Page::Playlist);
    ui.show().unwrap();

    window.set_size(PhysicalSize::new(1280, 800));
    shot(&window, "simsiyah-masa-liste");
    app.set_page(Page::Home);
    shot(&window, "simsiyah-masa-ana");
    app.set_page(Page::Search);
    shot(&window, "simsiyah-masa-ara");
    app.set_page(Page::Library);
    shot(&window, "simsiyah-masa-kitaplik");
    app.set_page(Page::Statistics);
    shot(&window, "simsiyah-masa-istatistik");
    ui.global::<SettingsState>().set_theme_picker(true);
    app.set_page(Page::Settings);
    shot(&window, "simsiyah-masa-ayarlar");
    app.set_page(Page::NowPlaying);
    shot(&window, "simsiyah-masa-calan");
    for (w, h) in [(640, 700), (900, 700), (1920, 1080)] {
        window.set_size(PhysicalSize::new(w, h));
        app.set_page(Page::Playlist);
        shot(&window, &format!("simsiyah-masa-liste-{w}"));
    }

    ui.global::<Phone>().set_enabled(true);
    for (w, h) in [(360, 780), (430, 900)] {
        window.set_size(PhysicalSize::new(w, h));
        for (page, name) in [
            (Page::Playlist, "liste"),
            (Page::Home, "ana"),
            (Page::Search, "ara"),
            (Page::Library, "kitaplik"),
        ] {
            app.set_page(page);
            shot(&window, &format!("simsiyah-tel-{name}-{w}"));
        }
    }
}
