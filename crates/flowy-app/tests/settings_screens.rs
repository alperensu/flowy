//! Yerleşim ve renk kanıtı. Yalnız test platformu, hiçbir masaüstü penceresi açılmaz.
use std::rc::Rc;

use flowy_app::{
    AppState, AppWindow, DetailState, MenuEntry, MenuState, MiniPlayer, NowState, Page, Settings,
    SettingsState, Theme, TrackRow,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{Color, ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};

#[derive(Default)]
struct TestPlatform {
    windows: Rc<std::cell::RefCell<Vec<Rc<MinimalSoftwareWindow>>>>,
}

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        self.windows.borrow_mut().push(window.clone());
        Ok(window)
    }
}

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}

fn render(window: &MinimalSoftwareWindow, width: u32, height: u32, name: &str) {
    window.set_size(PhysicalSize::new(width, height));
    let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    assert!(window.draw_if_needed(|r| {
        r.render(&mut pixels, width as usize);
    }));
    assert!(
        pixels
            .iter()
            .any(|p| p.r != pixels[0].r || p.g != pixels[0].g || p.b != pixels[0].b),
        "{name}"
    );
    if let Ok(dir) = std::env::var("FLOWY_RENDER_DIR") {
        let bytes = pixels.into_iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        image::RgbImage::from_raw(width, height, bytes)
            .unwrap()
            .save(std::path::Path::new(&dir).join(format!("{name}.png")))
            .unwrap();
    }
}

fn luminance(color: Color, surface: Color) -> f64 {
    let alpha = f64::from(color.alpha()) / 255.0;
    let channel = |c, bg| {
        let v = (alpha * f64::from(c) + (1.0 - alpha) * f64::from(bg)) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(color.red(), surface.red())
        + 0.7152 * channel(color.green(), surface.green())
        + 0.0722 * channel(color.blue(), surface.blue())
}

#[test]
fn settings_themes_playlist_lyrics_and_mini_render_offscreen() {
    let platform = TestPlatform::default();
    let windows = platform.windows.clone();
    slint::platform::set_platform(Box::new(platform)).unwrap();
    let ui = AppWindow::new().unwrap();
    ui.show().unwrap();
    let window = windows.borrow()[0].clone();
    let a = ui.global::<AppState>();
    let s = ui.global::<SettingsState>();
    let g = ui.global::<Settings>();
    let t = ui.global::<Theme>();
    let n = ui.global::<NowState>();
    let detail = ui.global::<DetailState>();
    let m = ui.global::<MenuState>();
    g.set_motion_level(0);
    let mut now = a.get_now();
    now.has_track = true;
    now.track_key = "ytmusic:ornek".into();
    now.title = "Yeni Bir Gün".into();
    now.artist = "Örnek Sanatçı".into();
    now.duration_ms = 211_000;
    now.playing = true;
    a.set_now(now);
    a.set_position_ms(88_000);
    s.set_output_options(model(vec![
        "Varsayılan aygıt".into(),
        "Hoparlör (örnek)".into(),
    ]));
    s.set_output_index(1);
    n.set_lyrics_kind(1);
    n.set_lines(model(vec![
        "Yolun sonunda yeni bir gün".into(),
        "Bir ışık yanar uzakta".into(),
        "Birlikte yürürüz sabaha".into(),
    ]));
    n.set_line_times(model(vec![20000, 85000, 120000]));
    n.set_current(1);
    n.set_offset_text("+0,2 sn".into());
    n.set_offset_ready(true);
    n.set_chords_enabled(true);
    detail.set_status(1);
    detail.set_kind("playlist".into());
    detail.set_title("Sabah yürüyüşü".into());
    detail.set_eyebrow("ÇALMA LİSTESİ".into());
    detail.set_meta("3 şarkı · 9 dk".into());
    detail.set_local(true);
    detail.set_can_pin(true);
    detail.set_can_smart(true);
    detail.set_tracks(model(
        (1..=3)
            .map(|i| TrackRow {
                title: format!("Örnek şarkı {i}").into(),
                ..TrackRow::default()
            })
            .collect(),
    ));
    m.set_title("Çalma listesi".into());
    m.set_entries(model(
        ["M3U8 olarak dışa aktar", "JSON olarak dışa aktar"]
            .into_iter()
            .enumerate()
            .map(|(i, text)| MenuEntry {
                label: text.into(),
                action: i as i32,
                enabled: true,
                icon: "download".into(),
                ..MenuEntry::default()
            })
            .collect(),
    ));
    for light in [false, true] {
        let theme = if light { "acik" } else { "koyu" };
        g.set_light_theme(light);
        for surface in [t.get_bg(), t.get_surface(), t.get_popup()] {
            let bg = luminance(surface, surface);
            for ink in [t.get_text(), t.get_text_2(), t.get_text_3(), t.get_accent()] {
                let fg = luminance(ink, surface);
                let ratio = (bg.max(fg) + 0.05) / (bg.min(fg) + 0.05);
                assert!(ratio >= 4.5, "{theme} {ink:?} {surface:?}: {ratio:.2}:1");
            }
        }
        for (w, h) in [(640, 600), (1280, 800), (1920, 1080)] {
            a.set_page(Page::Settings);
            s.set_category(0);
            for (cat, name) in [
                (0, "gorunum"),
                (1, "hareket"),
                (3, "ses"),
                (8, "gelismis"),
                (11, "sozler"),
            ] {
                s.set_category(cat);
                render(&window, w, h, &format!("{theme}-{name}-{w}"));
            }
            a.set_page(Page::NowPlaying);
            render(&window, w, h, &format!("{theme}-soz-paneli-{w}"));
            a.set_page(Page::Playlist);
            m.set_x(if w == 640 { 300.0 } else { 540.0 });
            m.set_y(280.0);
            m.set_open(true);
            render(&window, w, h, &format!("{theme}-liste-aktar-{w}"));
            m.set_open(false);
            n.set_fullscreen(true);
            render(&window, w, h, &format!("{theme}-tam-ekran-sozler-{w}"));
            n.set_fullscreen(false);
            for (page, name) in [
                (Page::Home, "ana-sayfa"),
                (Page::Search, "arama"),
                (Page::Library, "kutuphane"),
                (Page::Album, "album"),
                (Page::Artist, "sanatci"),
            ] {
                a.set_page(page);
                render(&window, w, h, &format!("{theme}-{name}-{w}"));
            }
        }
    }

    g.set_light_theme(false);
    a.set_page(Page::NowPlaying);
    g.set_motion_level(2);
    for (effect, name) in [(1, "kar"), (2, "bayram")] {
        g.set_seasonal_effect(effect);
        render(&window, 1280, 800, name);
    }

    let mini = MiniPlayer::new().unwrap();
    mini.show().unwrap();
    let mini_window = windows.borrow()[1].clone();
    mini.set_track_title("Yeni Bir Gün".into());
    mini.set_artist("Örnek Sanatçı".into());
    mini.set_has_track(true);
    mini.set_seekable(true);
    mini.set_is_playing(true);
    mini.set_progress(0.42);
    for (light, name) in [(false, "mini-koyu"), (true, "mini-acik")] {
        mini.global::<Settings>().set_light_theme(light);
        mini.global::<Settings>().set_motion_level(0);
        render(&mini_window, 320, 126, name);
    }
}
