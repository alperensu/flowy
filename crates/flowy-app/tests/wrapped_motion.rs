//! Yılın özeti kartlarının hareketi: kart girişi, sayı sayımı ve kart başına ilerleme çubuğu;
//! Hareket Kapalı iken hepsi anında. Yalnız test platformu, hiçbir masaüstü penceresi açılmaz.
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use flowy_app::{AppState, AppWindow, Page, Settings, StatisticsState, StorySlide};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

const W: usize = 640;
const H: usize = 600;

fn frame(window: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    let mut pixels = vec![Rgb8Pixel::default(); W * H];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut pixels, W);
    });
    pixels
}

fn save(pixels: &[Rgb8Pixel], name: &str) {
    if let Ok(dir) = std::env::var("FLOWY_RENDER_DIR") {
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        image::RgbImage::from_raw(W as u32, H as u32, bytes)
            .unwrap()
            .save(dir.join(format!("{name}-{W}.png")))
            .unwrap();
    }
}

/// Gerçek zamanda `ms` boyunca zamanlayıcıları ilerletir.
fn run(ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(11));
        slint::platform::update_timers_and_animations();
    }
}

/// Kart gövdesi (üstteki ilerleme çubuklarının altı).
fn body(p: &[Rgb8Pixel]) -> &[Rgb8Pixel] {
    &p[W * 70..]
}

/// En üstteki çubuk şeridi.
fn bars(p: &[Rgb8Pixel]) -> &[Rgb8Pixel] {
    &p[W * 20..W * 50]
}

#[test]
fn wrapped_cards_enter_count_up_and_show_progress_and_honour_motion_off() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    ui.show().unwrap();
    window.set_size(PhysicalSize::new(W as u32, H as u32));
    ui.global::<Settings>().set_motion_level(2);
    ui.global::<AppState>().set_page(Page::Statistics);
    let state = ui.global::<StatisticsState>();
    let slide = |kicker: &str, title: &str, count: i32| StorySlide {
        kicker: kicker.into(),
        title: title.into(),
        detail: "86 gün dinledin".into(),
        count,
        count_label: "dakika".into(),
    };
    state.set_slides(ModelRc::new(VecModel::from(vec![
        slide("Yılın özeti", "2026 senin ritminle", 12345),
        slide("En çok dinlediğin sanatçı", "Örnek Sanatçı", 321),
        slide("Flowy · Yılın özeti", "2026", 12345),
    ])));
    state.set_slide(0);
    run(40);
    let start = frame(&window);
    save(&start, "ozet-giris-basi");
    run(260);
    let middle = frame(&window);
    save(&middle, "ozet-giris-ortasi");
    run(1900);
    let settled = frame(&window);
    save(&settled, "ozet-giris-sonu");
    assert_ne!(body(&start), body(&middle), "kart girişi çizilmedi");
    assert_ne!(body(&middle), body(&settled), "sayım ve giriş sürmedi");
    // Kart oturunca sayı ve konum değişmez; yalnız çubuk ilerler.
    run(300);
    let later = frame(&window);
    assert_eq!(
        body(&settled),
        body(&later),
        "oturmuş kart oynamaya devam ediyor"
    );
    assert_ne!(
        bars(&settled),
        bars(&later),
        "kart başına ilerleme çubuğu dolmuyor"
    );
    // Duraklatınca çubuk da durur.
    state.set_paused(true);
    run(100);
    let paused = frame(&window);
    run(400);
    assert_eq!(
        bars(&paused),
        bars(&frame(&window)),
        "duraklatılmış çubuk ilerledi"
    );
    state.set_paused(false);

    // Sıradaki kart yeniden girer (sayaç sıfırdan başlar).
    state.set_slide(1);
    run(40);
    let next_start = frame(&window);
    save(&next_start, "ozet-kart2-giris");
    run(2000);
    let next_end = frame(&window);
    save(&next_end, "ozet-kart2-son");
    assert_ne!(body(&next_start), body(&next_end));

    // Hareket Kapalı: kart anında tam hâlde, kendiliğinden ilerleme yok.
    ui.global::<Settings>().set_motion_level(0);
    state.set_slide(2);
    run(30);
    let off_first = frame(&window);
    save(&off_first, "ozet-hareket-kapali");
    run(700);
    let off_later = frame(&window);
    assert_eq!(off_first, off_later, "Hareket Kapalı iken kart oynadı");
    assert_eq!(state.get_slide(), 2);
}

#[test]
fn wrapped_advances_by_itself_in_calm_motion_too() {
    // Sade düzeyde de kendiliğinden ilerleme kaynağı kapanmaz (kaynak koşulu `Motion.level > 0`).
    let src = include_str!("../ui/pages/statistics.slint");
    assert!(src.contains("!root.last && !StatisticsState.paused && Motion.level > 0"));
    assert!(!src.contains("Motion.level > 1"));
}
