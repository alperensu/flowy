//! Telefonda durum ve gezinme çubuğu simgeleri arkadaki yüzeye göre seçilir (`app.slint`).
//! Yalnız test platformu, hiçbir pencere açılmaz.
use std::rc::Rc;

use flowy_app::{AppState, AppWindow, DialogState, NowState, Phone, Settings, Theme};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize};

struct TestPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

#[test]
fn bar_icons_follow_the_surface_behind_them() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform {
        window: window.clone(),
    }))
    .unwrap();
    let ui = AppWindow::new().unwrap();
    slint::select_bundled_translation("tr").unwrap();
    ui.show().unwrap();
    window.set_size(PhysicalSize::new(412, 915));
    ui.global::<Phone>().set_enabled(true);
    ui.global::<Theme>().set_kind(1);
    let bars = || {
        slint::platform::update_timers_and_animations();
        (ui.get_bar_top_light(), ui.get_bar_bottom_light())
    };
    let night = |on: bool| ui.global::<Settings>().set_light_theme(!on);

    night(true);
    assert_eq!(bars(), (false, false), "Plakçı gece ana sayfa");
    night(false);
    assert_eq!(bars(), (true, true), "Plakçı gündüz ana sayfa");

    // Gece de açık olan yüzeyler: Plakçı Şimdi çalıyor güvertesi ve söz ekranı.
    night(true);
    ui.global::<Phone>().set_now_open(true);
    assert_eq!(bars(), (true, true), "Plakçı gece Şimdi çalıyor");
    ui.global::<DialogState>().set_open(true);
    assert_eq!(bars(), (false, false), "karartma");
    ui.global::<DialogState>().set_open(false);
    ui.global::<Phone>().set_now_open(false);
    ui.global::<NowState>().set_fullscreen(true);
    assert_eq!(bars(), (true, true), "Plakçı gece sözler");
    ui.global::<NowState>().set_fullscreen(false);

    ui.global::<AppState>().set_queue_open(true);
    assert_eq!(bars(), (false, false), "gece sıra");
    ui.global::<AppState>().set_queue_open(false);

    ui.global::<Theme>().set_kind(0);
    assert_eq!(bars(), (false, false), "Klasik gece");
    night(false);
    assert_eq!(bars(), (true, true), "Klasik gündüz");

    // Masaüstünde (telefon kabuğu yokken) hiçbir şey açık sayılmaz.
    ui.global::<Phone>().set_enabled(false);
    assert_eq!(bars(), (false, false));
}
