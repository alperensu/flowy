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
        import { Card } from "../ui/components/cards.slint";
        import { PopupExit } from "../ui/components/jelly_popup.slint";
        import { Flight } from "../ui/components/flight.slint";
        export { Settings } from "../ui/theme.slint";
        export { AppState, Page } from "../ui/state.slint";
        export { Flight }

        export component FlightHarness inherits Window {
            in property <image> cover;
            in property <length> card-x: 20px;
            Card {
                x: root.card-x;
                y: 30px;
                flight: true;
                flight-key: "album:1";
                cover: root.cover;
            }
        }

        export component ExitHarness inherits Window {
            in property <bool> open: true;
            in property <bool> placed;
            out property <length> x-now: exit.x;
            out property <length> y-now: exit.y;
            out property <bool> shown: exit.visible;
            exit := PopupExit {
                open: root.open;
                // Uygulamadaki gibi ölçüler sonradan yazılır (`changed` ilk değeri bildirmez).
                panel-x: root.placed ? 100px : 0px;
                panel-y: root.placed ? 100px : 0px;
                panel-width: root.placed ? 200px : 0px;
                panel-height: root.placed ? 120px : 0px;
                // Düğme panelin sağ alt köşesinde.
                origin-x: 200px;
                origin-y: 120px;
            }
        }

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
                glide: pill.stage;
                place(s, x, y, w, h) => { pill.place(s, x, y, w, h); }
            }
            b := Chip {
                x: 210px; y: 10px; width: 120px;
                text: "İki";
                selected: root.selected == 1;
                liquid: true;
                glide: pill.stage;
                place(s, x, y, w, h) => { pill.place(s, x, y, w, h); }
            }
        }

        export component ColumnHarness inherits Window {
            in-out property <int> selected;
            in property <bool> wraps;
            out property <bool> moving: pill.moving;
            out property <length> pill-y: pill.pill-y;
            out property <length> pill-width: pill.pill-width;
            out property <length> pill-height: pill.pill-height;
            pill := LiquidPill { wraps: root.wraps; }
            for i in [0, 1, 2, 3, 4, 5]: Chip {
                x: 10px;
                y: i * 40px;
                width: 100px;
                text: "Satır";
                selected: root.selected == i;
                liquid: true;
                glide: pill.stage;
                lens: pill.lens;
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
    let mut buf = vec![Rgb8Pixel::default(); 400 * 300];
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
    // İki kenar da vardı (arka kenar 345 ms), hap henüz devredilmedi.
    step(&window, 270);
    assert!(ui.get_moving());
    assert_eq!(ui.get_pill_x(), ui.get_last_x());
    assert_eq!(ui.get_pill_width(), ui.get_last_width());
    for _ in 0..10 {
        step(&window, 20);
    }
    assert!(!ui.get_moving(), "sonunda durur");
    assert_eq!(
        ui.get_pill_x(),
        ui.get_last_x(),
        "solarken yeni yerde kalır"
    );

    // Hareket kapalı: hap hiç görünmez.
    ui.global::<Settings>().set_motion_level(0);
    step(&window, 0);
    ui.set_selected(0);
    step(&window, 0);
    assert!(!ui.get_moving());
    step(&window, 17);
    assert!(!ui.get_moving());
}

#[test]
fn cover_flies_back_only_to_the_card_that_is_still_there() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = FlightHarness::new().expect("pencere");
    ui.global::<Settings>().set_motion_level(2);
    let art = slint::Image::from_rgb8(slint::SharedPixelBuffer::<Rgb8Pixel>::new(4, 4));
    ui.set_cover(art.clone());
    ui.show().expect("göster");
    window.set_size(PhysicalSize::new(400, 300));
    step(&window, 0);
    let flight = ui.global::<Flight>();
    let home = "".into();
    let album: slint::SharedString = "1".into();
    // Karta basıldı (kapak kartta 28,38'de, 152 px), albüm sayfası açıldı, başlık bildirdi.
    let open = || {
        ui.global::<AppState>().set_page(Page::Home);
        flight.invoke_begin("album:1".into(), art.clone(), 28.0, 38.0, 152.0, 8.0);
        flight.invoke_route(Page::Home, "".into(), Page::Album, "1".into(), false);
        flight.invoke_arrived(200.0, 60.0, 220.0, 12.0);
        assert_eq!(flight.get_phase(), 2);
        flight.invoke_finish();
    };

    // Geri: kart aynı yerde, kapak başlıktan karta uçar.
    open();
    flight.invoke_route(Page::Album, album.clone(), Page::Home, home, true);
    assert_eq!(flight.get_phase(), 3);
    assert_eq!(flight.get_src_x(), 200.0);
    step(&window, 0);
    step(&window, 20);
    assert_eq!(flight.get_phase(), 4);
    assert_eq!((flight.get_dst_x(), flight.get_dst_y()), (28.0, 38.0));
    assert_eq!(flight.get_dst_w(), 152.0);
    // Arada ileri gidiş: temiz biter.
    flight.invoke_route(Page::Home, "".into(), Page::Library, "".into(), false);
    assert_eq!(flight.get_phase(), 0);

    // Kart kaydırılmış: uçmaz.
    open();
    ui.set_card_x(120.0);
    flight.invoke_route(Page::Album, album.clone(), Page::Home, "".into(), true);
    step(&window, 0);
    step(&window, 20);
    assert_eq!(flight.get_phase(), 3, "yeri değişen karta uçulmaz");
    flight.invoke_finish();

    // Sayfaya karttan gelinmediyse (ya da başka sayfadan dönülüyorsa) hiçbir şey olmaz.
    flight.invoke_route(Page::Album, album.clone(), Page::Home, "".into(), true);
    assert_eq!(flight.get_phase(), 0);
    open();
    flight.invoke_route(Page::Artist, "9".into(), Page::Home, "".into(), true);
    assert_eq!(flight.get_phase(), 0);

    // Sonradan başka yoldan (kenar çubuğu) aynı sayfaya gelinip dönülürse uçmaz.
    ui.set_card_x(20.0);
    open();
    flight.invoke_route(Page::Album, album.clone(), Page::Home, "".into(), false);
    flight.invoke_route(Page::Home, "".into(), Page::Album, "1".into(), false);
    flight.invoke_arrived(200.0, 60.0, 220.0, 12.0);
    flight.invoke_route(Page::Album, album.clone(), Page::Home, "".into(), true);
    assert_eq!(flight.get_phase(), 0);

    // Hareket kapalı: kayıt bile tutulmaz.
    ui.global::<Settings>().set_motion_level(0);
    step(&window, 0);
    flight.invoke_begin("album:1".into(), art.clone(), 28.0, 38.0, 152.0, 8.0);
    assert_eq!(flight.get_phase(), 0);
    flight.invoke_route(Page::Home, "".into(), Page::Album, "1".into(), false);
    flight.invoke_arrived(200.0, 60.0, 220.0, 12.0);
    flight.invoke_route(Page::Album, album, Page::Home, "".into(), true);
    assert_eq!(flight.get_phase(), 0);
}

#[test]
fn menu_closes_towards_the_button_that_opened_it() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = ExitHarness::new().expect("pencere");
    ui.global::<Settings>().set_motion_level(2);
    ui.show().expect("göster");
    window.set_size(PhysicalSize::new(400, 300));
    step(&window, 0);
    ui.set_placed(true);
    step(&window, 0);
    assert!(!ui.get_shown());
    ui.set_open(false);
    step(&window, 0);
    step(&window, 60);
    assert!(ui.get_shown(), "kapanış izi çiziliyor");
    assert!(ui.get_x_now() > 100.0, "sağa doğru: {}", ui.get_x_now());
    assert!(ui.get_y_now() > 100.0, "aşağı doğru: {}", ui.get_y_now());
    for _ in 0..30 {
        step(&window, 20);
    }
    assert!(!ui.get_shown());

    ui.global::<Settings>().set_motion_level(0);
    ui.set_open(true);
    step(&window, 0);
    ui.set_open(false);
    step(&window, 0);
    assert!(!ui.get_shown(), "hareket kapalıyken iz yok");
}

#[test]
fn liquid_pill_stays_short_and_shrinks_away_between_rows() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = ColumnHarness::new().expect("pencere");
    ui.global::<Settings>().set_motion_level(2);
    ui.show().expect("göster");
    window.set_size(PhysicalSize::new(400, 300));
    step(&window, 0);
    step(&window, 500);

    // Dikey uzak atlama: hap 1,4 satırdan uzun olmaz.
    ui.set_selected(5);
    step(&window, 0);
    let mut travelled = false;
    for _ in 0..40 {
        step(&window, 16);
        assert!(ui.get_pill_height() <= 32.0 * 1.4 + 0.5, "uzun hap");
        travelled |= ui.get_pill_y() > 20.0 && ui.get_pill_y() < 180.0;
    }
    assert!(travelled, "yol almadı");
    assert!(!ui.get_moving());

    // Sarılan grup: ara satırlardan geçmez, yerinde daralır ve yeni yerde büyür.
    ui.set_wraps(true);
    ui.set_selected(0);
    step(&window, 0);
    let mut narrow = false;
    for _ in 0..60 {
        step(&window, 16);
        let y = ui.get_pill_y();
        assert!(!ui.get_moving() || y == 0.0 || y == 200.0, "arada: {y}");
        narrow |= ui.get_moving() && ui.get_pill_width() < 50.0;
    }
    assert!(narrow, "daralmadı");
    assert!(!ui.get_moving());
    assert_eq!(ui.get_pill_y(), 0.0);
}

