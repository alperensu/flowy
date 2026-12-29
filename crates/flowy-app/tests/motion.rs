//! Hareket bileşenleri: başsız (yazılım çizicili) Slint testi, denetimli saatle; pencere açılmaz.
//! Akışkan seçim hapı başlangıçta, yolda, sonda ve hareket kapalıyken özellikleriyle denetlenir.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, update_timers_and_animations};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel};

#[allow(deprecated)]
mod harness {
    slint::slint! {
        import { LiquidPill } from "../ui/components/liquid.slint";
        import { Chip } from "../ui/components/page_parts.slint";
        export { Settings } from "../ui/theme.slint";

        export component PillHarness inherits Window {
            in-out property <int> selected;
            out property <bool> moving: pill.moving;
            out property <length> pill-x: pill.pill-x;
            out property <length> pill-width: pill.pill-width;
            out property <length> first-x: a.absolute-position.x;
            out property <length> first-width: a.width;
            out property <length> last-x: b.absolute-position.x;
            out property <length> last-width: b.width;
            pill := LiquidPill { }
            a := Chip {
                x: 10px; y: 10px; width: 80px;
                text: "Bir";
                selected: root.selected == 0;
                liquid: true;
                gliding: pill.moving;
                place(s, x, y, w, h) => { pill.place(s, x, y, w, h); }
            }
            b := Chip {
                x: 210px; y: 10px; width: 120px;
                text: "İki";
                selected: root.selected == 1;
                liquid: true;
                gliding: pill.moving;
                place(s, x, y, w, h) => { pill.place(s, x, y, w, h); }
            }
        }
    }
}
use harness::*;

thread_local! {
    static NOW: Cell<u64> = const { Cell::new(0) };
}

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
    fn duration_since_start(&self) -> Duration {
        Duration::from_millis(NOW.get())
    }
}

fn draw(window: &MinimalSoftwareWindow) {
    let mut buf = vec![Rgb8Pixel::default(); 400 * 60];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, 400);
    });
}

/// Saati ilerletir, zamanlayıcıları ve `changed` işleyicilerini çalıştırır, çizer.
fn step(window: &MinimalSoftwareWindow, ms: u64) {
    NOW.set(NOW.get() + ms);
    update_timers_and_animations();
    draw(window);
}

#[test]
fn liquid_pill_moves_between_items_and_rests_hidden() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = PillHarness::new().expect("pencere");
    ui.global::<Settings>().set_motion_level(2);
    ui.show().expect("göster");
    window.set_size(PhysicalSize::new(400, 60));
    step(&window, 0);
    step(&window, 500);
    assert!(!ui.get_moving(), "ilk çizimde hareket yok");

    ui.set_selected(1);
    step(&window, 0);
    assert!(ui.get_moving());
    assert_eq!(ui.get_pill_x(), ui.get_first_x(), "eski yerden başlar");
    assert_eq!(ui.get_pill_width(), ui.get_first_width());
    step(&window, 17);
    step(&window, 80);
    let x = ui.get_pill_x();
    let end = ui.get_last_x() + ui.get_last_width();
    assert!(x > ui.get_first_x(), "yola çıktı: {x}");
    // Ön kenar arkadakinden önde: hap iki öğeden de uzar.
    assert!(ui.get_pill_width() > ui.get_last_width(), "uzamadı");
    assert!(x + ui.get_pill_width() <= end + 30.0, "aşım çok büyük");
    for _ in 0..40 {
        step(&window, 20);
    }
    assert!(!ui.get_moving(), "sonunda durur");
    assert_eq!(ui.get_pill_x(), ui.get_last_x());
    assert_eq!(ui.get_pill_width(), ui.get_last_width());

    // Hareket kapalı: hap hiç görünmez.
    ui.global::<Settings>().set_motion_level(0);
    step(&window, 0);
    ui.set_selected(0);
    step(&window, 0);
    assert!(!ui.get_moving());
    step(&window, 17);
    assert!(!ui.get_moving());
}
