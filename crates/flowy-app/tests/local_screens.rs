//! Yerel müzik ekranlarının çizimi (başsız, yazılım çizici): Kitaplık sayfası (boş ve dolu) ve
//! aramadaki yerel sonuçlar (Ayarlar bölümü: `local_settings_shots.rs`). Tüm veriler örnektir (etiketli sentetik satırlar). `FLOWY_RENDER_DIR` verilirse
//! her ekran 1280 ve 640 genişlikte PNG olarak yazılır; yoksa yalnız çizilebildiği doğrulanır.
use std::rc::Rc;

use flowy_app::{AppState, AppWindow, DetailState, Page, SearchState, Settings, TrackRow};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{
    ComponentHandle, Image, ModelRc, PhysicalSize, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer,
    VecModel,
};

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

/// Örnek kapak (test verisi): düz renk + ortada açık daire.
fn cover(hue: usize) -> Image {
    let base = [
        [214, 92, 70],
        [64, 132, 214],
        [96, 186, 120],
        [222, 180, 72],
    ][hue % 4];
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(64, 64);
    for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i % 64) as f32 - 32.0, (i / 64) as f32 - 32.0);
        let ring = (x * x + y * y).sqrt() < 14.0;
        let f = |v: i32| {
            if ring {
                (v / 2 + 120).min(255) as u8
            } else {
                v as u8
            }
        };
        *px = Rgba8Pixel::new(f(base[0]), f(base[1]), f(base[2]), 255);
    }
    Image::from_rgba8(buf)
}

fn render(window: &MinimalSoftwareWindow, width: u32, height: u32, name: &str) {
    window.set_size(PhysicalSize::new(width, height));
    let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut pixels, width as usize);
        });
    }
    assert!(
        pixels
            .iter()
            .any(|p| p.r != pixels[0].r || p.g != pixels[0].g),
        "{name} boş çizildi"
    );
    if let Ok(dir) = std::env::var("FLOWY_RENDER_DIR") {
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = pixels.into_iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        image::RgbImage::from_raw(width, height, bytes)
            .unwrap()
            .save(std::path::Path::new(&dir).join(format!("{name}.png")))
            .unwrap();
    }
}

fn row(n: usize, title: &str, artist: &str, album: &str, dur: &str, unavailable: bool) -> TrackRow {
    TrackRow {
        key: format!("local:{n}").into(),
        number: n.to_string().into(),
        title: title.into(),
        artist: artist.into(),
        album: album.into(),
        duration: dur.into(),
        art: cover(n),
        art_url: "x".into(),
        unavailable,
        ..TrackRow::default()
    }
}

fn local_rows() -> Vec<TrackRow> {
    vec![
        row(
            1,
            "Gece Yarısı Yürüyüşü",
            "Örnek Sanatçı",
            "Şehrin Işıkları",
            "3:42",
            false,
        ),
        row(
            2,
            "Çiçek Tarlası",
            "Deniz Çağlar",
            "Yaz Notları",
            "4:05",
            false,
        ),
        row(
            3,
            "Ilık Rüzgâr",
            "Örnek Sanatçı",
            "Şehrin Işıkları",
            "2:58",
            false,
        ),
        row(4, "Şafak Sökerken", "Mavi Kuş", "Sabah", "5:12", false),
        row(5, "Taşınmış Dosya", "Mavi Kuş", "Sabah", "3:30", true),
        row(
            6,
            "Öğle Molası",
            "Deniz Çağlar",
            "Yaz Notları",
            "3:11",
            false,
        ),
    ]
}

#[test]
fn local_music_screens_render() {
    let platform = TestPlatform::default();
    let windows = platform.windows.clone();
    slint::platform::set_platform(Box::new(platform)).unwrap();
    let ui = AppWindow::new().unwrap();
    ui.show().unwrap();
    let window = windows.borrow()[0].clone();
    ui.global::<Settings>().set_motion_level(0);
    let a = ui.global::<AppState>();
    let d = ui.global::<DetailState>();

    // --- Kitaplık → Yerel müzik: boş durum ---
    a.set_page(Page::Playlist);
    d.set_kind("locallib".into());
    d.set_status(1);
    d.set_eyebrow("Kitaplık".into());
    d.set_title("Yerel müzik".into());
    d.set_meta("0 şarkı".into());
    d.set_tracks(model(vec![]));
    for w in [1280, 640] {
        render(&window, w, 720, &format!("yerel-kitaplik-bos-{w}"));
    }

    // --- Dolu (sentetik satırlar; biri "bulunamadı") ---
    d.set_meta("5 şarkı · 1 dosya bulunamadı".into());
    d.set_has_album(true);
    d.set_sort_field(0);
    d.set_sort_descending(true);
    d.set_tracks(model(local_rows()));
    d.set_selected(model(vec![false; 6]));
    for w in [1280, 640] {
        render(&window, w, 720, &format!("yerel-kitaplik-dolu-{w}"));
    }

    // --- Arama: YouTube sonuçlarının yanında yerel sekme ---
    a.set_page(Page::Search);
    let q = ui.global::<SearchState>();
    q.set_status(2);
    q.set_result_query("gece".into());
    q.set_text("gece".into());
    q.set_tab_counts(model(vec![2, 0, 0, 0]));
    q.set_tracks(model(vec![
        row(
            1,
            "Gece (YouTube sonucu)",
            "Örnek Sanatçı",
            "Albüm",
            "3:20",
            false,
        ),
        row(
            2,
            "Gece Gündüz (YouTube sonucu)",
            "Başka Sanatçı",
            "Albüm 2",
            "4:01",
            false,
        ),
    ]));
    q.set_local_count(3);
    q.set_local_tracks(model(local_rows().into_iter().take(3).collect()));
    q.set_tab(0);
    for w in [1280, 640] {
        render(&window, w, 720, &format!("yerel-arama-youtube-sekmesi-{w}"));
    }
    q.set_tab(4);
    for w in [1280, 640] {
        render(&window, w, 720, &format!("yerel-arama-{w}"));
    }
}
