//! Karıştırma kipi düğmesi, ipucu ve kuyruktaki öneri ipucu: başsız (yazılım çizicili) Slint
//! testi, pencere açılmaz. `FLOWY_RENDER_DIR` verilirse her durumun PNG'si oraya yazılır.

use std::rc::Rc;

use flowy_core::ShuffleMode;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};

// Slint 1.19 `slint!` için sürüm bildirimi yok uyarısı: koşum yalnız testte, bilinçli.
#[allow(deprecated)]
mod harness {
    slint::slint! {
        import { PlayerBar } from "../ui/shell/player_bar.slint";
        import { QueueDrawer } from "../ui/shell/queue_drawer.slint";
        import { SettingsPage } from "../ui/pages/settings.slint";
        import { Theme } from "../ui/theme.slint";
        export { AppState, SettingsState, NowPlayingView, QueueItem } from "../ui/state.slint";
        export { Settings } from "../ui/theme.slint";

        // Oynatma çubuğu pencerenin altında; ipucu balonu için üstte boşluk var.
        export component BarHarness inherits Window {
            in property <bool> narrow;
            background: Theme.bg;
            PlayerBar {
                x: 12px;
                y: root.height - 92px;
                width: root.width - 24px;
                narrow: root.narrow;
            }
        }

        export component SettingsHarness inherits Window {
            background: Theme.bg;
            SettingsPage {
                x: 0px;
                y: 0px;
                width: root.width;
                height: root.height;
            }
        }

        export component DrawerHarness inherits Window {
            background: Theme.bg;
            QueueDrawer {
                x: root.width - self.width - 12px;
                y: 12px;
                width: min(340px, root.width * 0.36);
                height: root.height - 24px;
            }
        }
    }
}
use harness::*;

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// Animasyonların oturması için zaman geçirir (hareket seviyesi 0 ise gerekmez).
fn settle() {
    for _ in 0..10 {
        std::thread::sleep(std::time::Duration::from_millis(70));
        slint::platform::update_timers_and_animations();
    }
}

fn render(window: &MinimalSoftwareWindow, w: u32, h: u32, name: &str) -> Vec<Rgb8Pixel> {
    settle();
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    if let Ok(dir) = std::env::var("FLOWY_RENDER_DIR")
        && !name.is_empty()
    {
        let mut raw = Vec::with_capacity(buf.len() * 3);
        for p in &buf {
            raw.extend_from_slice(&[p.r, p.g, p.b]);
        }
        let img = image::RgbImage::from_raw(w, h, raw).expect("görüntü");
        img.save(format!("{dir}/{name}.png"))
            .expect("png yazılamadı");
    }
    buf
}

fn now(mode: i32, status: i32, can_add: bool) -> NowPlayingView {
    NowPlayingView {
        has_track: true,
        track_key: "p:a".into(),
        title: "Gece Yolcusu".into(),
        artist: "Örnek Sanatçı".into(),
        shuffle: mode > 0,
        shuffle_mode: mode,
        smart_status: status,
        can_add_rec: can_add,
        duration_ms: 200_000,
        duration_text: "3:20".into(),
        ..Default::default()
    }
}

fn item(title: &str, artist: &str, rec: bool) -> QueueItem {
    QueueItem {
        title: title.into(),
        artist: artist.into(),
        recommended: rec,
        ..Default::default()
    }
}

#[test]
fn shuffle_mode_button_cycles_and_renders() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");

    // --- Oynatma çubuğu: üç durum, üç genişlik ---------------------------------------------
    let bar = BarHarness::new().expect("pencere");
    bar.show().expect("göster");
    let app = bar.global::<AppState>();
    let mut sets = Vec::new();
    for (width, narrow) in [(1920u32, false), (1280, false), (800, true)] {
        window.set_size(PhysicalSize::new(width, 124));
        bar.set_narrow(narrow);
        let mut frames = Vec::new();
        for mode in 0..3 {
            app.set_now(now(mode, 0, false));
            frames.push(render(
                &window,
                width,
                124,
                &format!("karistir-cubuk-{width}-kip{mode}"),
            ));
        }
        sets.push(frames);
    }
    // Üç durum birbirinden farklı çizilir (kapalı / karıştır / parıltılı akıllı).
    for frames in &sets {
        assert!(frames[0] != frames[1], "kapalı ile karıştır aynı çizildi");
        assert!(frames[1] != frames[2], "karıştır ile akıllı aynı çizildi");
    }

    // --- Tıklama döngüsü: Kapalı → Karıştır → Akıllı → Kapalı -----------------------------------
    // Düğmeyi tıklama koşumu; gerçek uygulamadaki bridge::toggle_shuffle aynı `ShuffleMode::next`i
    // kullanır.
    let w = 1280u32;
    window.set_size(PhysicalSize::new(w, 124));
    bar.set_narrow(false);
    app.set_now(now(0, 0, false));
    bar.global::<SettingsState>().set_smart_shuffle(true);
    let weak = bar.as_weak();
    app.on_toggle_shuffle(move || {
        let ui = weak.unwrap();
        let st = ui.global::<AppState>();
        let cur = st.get_now().shuffle_mode;
        let next = ShuffleMode::from_index(cur)
            .next(ui.global::<SettingsState>().get_smart_shuffle())
            .index();
        st.set_now(now(next, 0, false));
    });
    render(&window, w, 124, "");
    // Düğme, orta sütunun solunda; ilk düğme: pencere ortasından 90 px solda civarı.
    let click = |x: f32, y: f32| {
        let pos = LogicalPosition::new(x, y);
        window.dispatch_event(WindowEvent::PointerMoved { position: pos });
        window.dispatch_event(WindowEvent::PointerPressed {
            position: pos,
            button: slint::platform::PointerEventButton::Left,
        });
        window.dispatch_event(WindowEvent::PointerReleased {
            position: pos,
            button: slint::platform::PointerEventButton::Left,
        });
    };
    let (bx, by) = shuffle_button_center(w);
    let mut seen = Vec::new();
    for _ in 0..4 {
        click(bx, by);
        seen.push(app.get_now().shuffle_mode);
    }
    assert_eq!(seen, [1, 2, 0, 1], "tıklama döngüsü");

    // İpucu balonu (üzerine gelince): imleç düğmede bekler, sayaç dolar.
    app.set_now(now(2, 0, false));
    window.dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(bx, by),
    });
    for _ in 0..8 {
        std::thread::sleep(std::time::Duration::from_millis(80));
        slint::platform::update_timers_and_animations();
    }
    render(&window, w, 124, "karistir-ipucu-1280-akilli");
    window.dispatch_event(WindowEvent::PointerExited);
    drop(bar);

    // --- Kuyruk çekmecesi: öneri satırları ve ipucu ------------------------------------------
    let drawer = DrawerHarness::new().expect("pencere");
    drawer.show().expect("göster");
    let app = drawer.global::<AppState>();
    let rows = |_: ()| {
        ModelRc::new(VecModel::from(vec![
            item("Sıradaki parça", "Sanatçı Bir", false),
            item(
                "Önerilen çok uzun bir şarkı adı burada",
                "Başka Bir Sanatçı Adı",
                true,
            ),
            item("Üçüncü parça", "Sanatçı İki", false),
            item("Önerilen ikinci şarkı", "Sanatçı Üç", true),
        ]))
    };
    for (width, height) in [(640u32, 520u32), (1280, 620), (1920, 620)] {
        window.set_size(PhysicalSize::new(width, height));
        for (label, status, can_add) in [
            ("yerel", 0, true),
            ("yerel-olmayan", 0, false),
            ("hazirlaniyor", 1, false),
            ("alinamadi", 2, false),
        ] {
            app.set_now(now(2, status, can_add));
            app.set_queue(rows(()));
            app.set_queue_open(true);
            render(
                &window,
                width,
                height,
                &format!("karistir-kuyruk-{width}-{label}"),
            );
        }
    }

    // --- Ayarlar > Oynatma: Akıllı karıştır satırı ---------------------------------------------
    drop(drawer);
    let settings = SettingsHarness::new().expect("pencere");
    settings.show().expect("göster");
    settings.global::<SettingsState>().set_category(2);
    settings.global::<SettingsState>().set_smart_shuffle(true);
    for (width, height) in [(640u32, 1500u32), (1280, 1500), (1920, 1500)] {
        window.set_size(PhysicalSize::new(width, height));
        render(&window, width, height, &format!("karistir-ayar-{width}"));
    }
}

/// Karıştır düğmesinin merkezi (oynatma çubuğu 12 px içeride, 80 px yükseklikte, orta sütun
/// ortalanmış; denetim satırında 5 düğme 8 px aralıklı: karıştır soldan ilk).
fn shuffle_button_center(width: u32) -> (f32, f32) {
    let bar_w = width as f32 - 24.0;
    // Orta sütun: kenar sütunlar %28; denetim satırı orta sütunda ortalı.
    let mid_left = 12.0 + 12.0 + bar_w * 0.28 + 16.0;
    let mid_w = bar_w - 12.0 - 16.0 - 2.0 * (bar_w * 0.28) - 2.0 * 16.0;
    let row_w = 32.0 + 32.0 + 40.0 + 32.0 + 32.0 + 4.0 * 8.0;
    let x = mid_left + (mid_w - row_w) / 2.0 + 16.0;
    // Satır dikeyde (80 px çubuk): progress 16 + 2 aralık + 40 (oynat) ≈ ortalı.
    let y = (124.0 - 92.0) + 80.0 / 2.0 - 9.0;
    (x, y)
}
