//! Yalnız yazılım çizicisiyle, sentetik içerikten yerleşim kanıtı üretir.

use std::path::Path;
use std::rc::Rc;

use flowy_app::{
    AppState, AppWindow, HiddenArtistRow, HistoryRow, ImportState, Page, Settings, SettingsState,
    StatisticRow, StatisticsState, StorySlide,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, Image, ModelRc, PhysicalSize, SharedPixelBuffer, VecModel};

struct Software(Rc<MinimalSoftwareWindow>);

impl Platform for Software {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn render(ui: &AppWindow, path: Option<&Path>, name: &str) {
    let pixels = ui.window().take_snapshot().expect("yazılım çizicisi");
    assert!(pixels.width() >= 640 && pixels.height() >= 600);
    assert!(
        pixels
            .as_bytes()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] > 180)
    );
    if let Some(path) = path {
        image::save_buffer(
            path.join(format!("{name}-{}.png", pixels.width())),
            pixels.as_bytes(),
            pixels.width(),
            pixels.height(),
            image::ColorType::Rgba8,
        )
        .expect("PNG");
    }
}

fn show_settings_rows(state: &SettingsState, ids: &[&str]) {
    state.set_searching(true);
    state.set_hits(format!("|{}|", ids.join("|")).into());
    state.set_hit_count(ids.len() as i32);
    state.set_first_hit(ids.first().copied().unwrap_or("").into());
}

#[test]
fn hidden_features_render_without_a_native_window() {
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Software(adapter.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    let output = std::env::var_os("FLOWY_RENDER_DIR").map(std::path::PathBuf::from);
    let output = output.as_deref();
    if let Some(path) = output {
        std::fs::create_dir_all(path).unwrap();
    }
    let old = ui.global::<Settings>();
    old.set_motion_level(0);
    let app = ui.global::<AppState>();
    let settings = ui.global::<SettingsState>();
    settings.set_startup_supported(true);
    settings.set_media_controls_supported(true);
    settings.set_audio_cache_used("424,7 MB".into());
    settings.set_blocked_tracks(model(vec![HiddenArtistRow {
        key: "Örnek sanatçı".into(),
        name: "Çalma engeli olan örnek şarkı".into(),
    }]));

    let state = ui.global::<StatisticsState>();
    state.set_minutes("1284".into());
    state.set_streak("6 gün".into());
    state.set_longest("13 gün".into());
    state.set_peak("En yoğun saat 18:00 · 44 dk".into());
    state.set_hours(model(
        (0..24).map(|i| ((i * 7) % 24) as f32 / 24.0).collect(),
    ));
    let mut covers = Vec::new();
    for (index, title) in ["Gün Batımından Sonra", "Yolun Başında", "Deniz Feneri"]
        .into_iter()
        .enumerate()
    {
        let mut pixels = SharedPixelBuffer::<slint::Rgb8Pixel>::new(42, 42);
        for (i, p) in pixels.make_mut_slice().iter_mut().enumerate() {
            *p = slint::Rgb8Pixel {
                r: (120 + i % 90) as u8,
                g: (65 + index * 48) as u8,
                b: (90 + i % 31) as u8,
            };
        }
        covers.push(StatisticRow {
            title: title.into(),
            subtitle: "Örnek sanatçı".into(),
            art_url: "test".into(),
            art: Image::from_rgb8(pixels),
        });
    }
    state.set_songs(model(covers.clone()));
    state.set_albums(model(covers.clone()));
    state.set_artists(model(covers.clone()));
    state.set_history(model(
        covers
            .into_iter()
            .enumerate()
            .map(|(i, track)| HistoryRow {
                id: i.to_string().into(),
                time: "20:48".into(),
                day: if i == 0 {
                    "12.12.2026".into()
                } else {
                    "".into()
                },
                track,
            })
            .collect(),
    ));
    state.set_history_more(true);
    state.set_slides(model(vec![
        StorySlide {
            kicker: "Yılın özeti".into(),
            title: "2026 senin ritminle".into(),
            detail: "86 gün dinledin".into(),
            count: 1284,
            count_label: "dakika".into(),
        },
        StorySlide {
            kicker: "Flowy · Yılın özeti".into(),
            title: "2026".into(),
            detail: "Örnek sanatçı · Gün Batımından Sonra\n62 farklı sanatçı · 104 farklı şarkı"
                .into(),
            count: 1284,
            count_label: "dakika".into(),
        },
    ]));
    for (width, height) in [(640, 600), (1280, 800), (1920, 1080)] {
        adapter.set_size(PhysicalSize::new(width, height));
        app.set_page(Page::Statistics);
        state.set_history_tab(false);
        state.set_slide(-1);
        render(&ui, output, "istatistikler");
        state.set_history_tab(true);
        render(&ui, output, "gecmis");
        state.set_slide(0);
        render(&ui, output, "ozet");
        state.set_slide(1);
        render(&ui, output, "ozet-kart");
        state.set_slide(-1);

        app.set_page(Page::Settings);
        render(&ui, None, "settings-prime");
        for (category, name, ids) in [
            (2, "oynatma", &["auto-radio"][..]),
            (
                4,
                "onbellek",
                &["audio-cache-limit", "audio-cache-clear", "audio-prefetch"][..],
            ),
            (6, "gizlilik", &["blocked-tracks"][..]),
            (
                9,
                "sistem",
                &[
                    "close-to-tray",
                    "global-hotkeys",
                    "startup",
                    "media-controls",
                ][..],
            ),
        ] {
            settings.set_category(category);
            show_settings_rows(&settings, ids);
            render(&ui, output, name);
        }
        settings.set_searching(false);
        settings.set_hits("|".into());
        settings.set_first_hit("".into());
        // Kategori listesi (arama dışı): "Sistem", "Gelişmiş"in hemen altında ve görünür.
        for (category, name) in [(8, "kategori-gelismis"), (9, "kategori-sistem")] {
            settings.set_category(category);
            render(&ui, output, name);
        }

        let import = ui.global::<ImportState>();
        import.set_open(true);
        import.set_step(0);
        render(&ui, output, "spotify-dosya");
        import.set_has_source(true);
        import.set_src_spotify(true);
        import.set_src_title("Örnek Spotify listesi".into());
        import.set_src_kind("Spotify veri dosyası".into());
        import.set_src_meta("42 şarkı".into());
        import.set_export_lists(model(vec![
            "Örnek Spotify listesi".into(),
            "Beğenilen şarkılar".into(),
            "Sabah yürüyüşü için çok uzun adlı bir çalma listesi, sığmayan kısım kesilir".into(),
            "Spotify dinleme geçmişi".into(),
            "Antrenman".into(),
        ]));
        render(&ui, output, "spotify-onizleme");
        import.set_open(false);
        import.set_has_source(false);
        import.set_export_lists(model(Vec::new()));
    }
}
