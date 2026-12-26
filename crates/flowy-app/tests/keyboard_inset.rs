//! Ekran klavyesi (telefon): alt sayfa ve ad girme penceresi klavyenin üstüne çıkar, gezinme
//! boşluğu klavyeyle yer değiştirir (toplanmaz), yatayda durum çubuğu boşluğu aşılmaz.
//! Başsız (yazılım çizicili) Slint testi, pencere açılmaz.

use std::rc::Rc;

use i_slint_backend_testing::{ElementHandle, ElementQuery};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel};

include!(concat!(env!("OUT_DIR"), "/test_harness.rs"));

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn layout(window: &MinimalSoftwareWindow, w: u32, h: u32) {
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
}

fn bounds(ui: &KeyboardHarness, label: &str) -> (f32, f32) {
    let h: ElementHandle = ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_label(label)
        .find_first()
        .unwrap_or_else(|| panic!("öğe yok: {label}"));
    let p = h.absolute_position();
    (p.y, p.y + h.size().height)
}

fn set_keyboard(ui: &KeyboardHarness, window: &MinimalSoftwareWindow, w: u32, h: u32, kb: f32) {
    ui.global::<Keyboard>().set_height(kb);
    layout(window, w, h);
}

#[test]
fn sheet_and_dialog_follow_keyboard() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");

    // Alt sayfa, dikey: 360x800, gezinme boşluğu 48.
    let ui = KeyboardHarness::new().expect("pencere");
    ui.set_bottom_inset(48.0);
    ui.show().expect("göster");
    window.set_size(PhysicalSize::new(360, 800));
    ui.global::<Keyboard>().set_top_inset(24.0);

    set_keyboard(&ui, &window, 360, 800, 0.0);
    let (_, button_bottom) = bounds(&ui, "düğme");
    assert!(
        (button_bottom - 752.0).abs() < 1.0,
        "klavyesiz: düğme gezinme boşluğunun üstünde ({button_bottom})"
    );

    // Klavye 300 açılınca düğme klavyenin üst kenarında biter (300 + 48 değil: iki kez eklenmez).
    set_keyboard(&ui, &window, 360, 800, 300.0);
    let (field_top, _) = bounds(&ui, "alan");
    let (_, button_bottom) = bounds(&ui, "düğme");
    assert!(
        (button_bottom - 500.0).abs() < 1.0,
        "klavyeli: düğme klavyenin üstünde ({button_bottom})"
    );
    assert!(
        field_top >= 24.0,
        "alan durum çubuğunun altında ({field_top})"
    );

    // Klavye gezinme boşluğundan küçükse (yüzen/küçük) boşluk korunur.
    set_keyboard(&ui, &window, 360, 800, 20.0);
    let (_, button_bottom) = bounds(&ui, "düğme");
    assert!(
        (button_bottom - 752.0).abs() < 1.0,
        "küçük klavye gezinme boşluğunu küçültmez ({button_bottom})"
    );

    // Kapanınca eski yerine döner.
    set_keyboard(&ui, &window, 360, 800, 0.0);
    let (_, button_bottom) = bounds(&ui, "düğme");
    assert!(
        (button_bottom - 752.0).abs() < 1.0,
        "klavye kapanınca geri döner"
    );

    // Yatay: 700x360, klavye 220. Panel durum çubuğunu aşmaz, gövde klavyenin üstünde biter.
    ui.set_content_h(260.0);
    window.set_size(PhysicalSize::new(700, 360));
    set_keyboard(&ui, &window, 700, 360, 220.0);
    let (top, _) = bounds(&ui, "Yeni çalma listesi");
    assert!(
        top >= 24.0 - 0.5,
        "yatayda panel durum çubuğunu aşmıyor ({top})"
    );
    let (_, body_bottom) = bounds(&ui, "gövde");
    assert!(
        body_bottom <= 140.5,
        "yatay: gövde klavyenin üstünde ({body_bottom})"
    );

    // Ad girme penceresi (aynı pencere): düğmeler klavyenin üstünde görünür.
    ui.global::<Keyboard>().set_height(0.0);
    window.set_size(PhysicalSize::new(360, 800));
    let d = ui.global::<DialogState>();
    d.set_open(true);
    d.set_input(true);
    d.set_title("Yeni çalma listesi".into());
    d.set_confirm_label("Oluştur".into());
    d.set_cancel_label("Vazgeç".into());
    ui.set_dialog(true);
    set_keyboard(&ui, &window, 360, 800, 0.0);
    let (_, ok0) = bounds(&ui, "Oluştur");
    set_keyboard(&ui, &window, 360, 800, 300.0);
    let (title_top, _) = bounds(&ui, "Yeni çalma listesi");
    let (_, ok1) = bounds(&ui, "Oluştur");
    let (_, no1) = bounds(&ui, "Vazgeç");
    assert!(
        ok1 <= 500.5 && no1 <= 500.5,
        "düğmeler klavyenin üstünde ({ok1}, {no1})"
    );
    assert!(
        title_top >= 24.0,
        "başlık durum çubuğunun altında ({title_top})"
    );
    assert!(ok1 < ok0, "pencere klavyeyle yukarı çıktı");

    // Yatay: 900x400, klavye 200. Daralmış düzende başlık ve düğmeler birlikte sığar.
    window.set_size(PhysicalSize::new(900, 400));
    set_keyboard(&ui, &window, 900, 400, 200.0);
    let (title_top, _) = bounds(&ui, "Yeni çalma listesi");
    let (_, ok) = bounds(&ui, "Oluştur");
    assert!(title_top >= 24.0, "yatay: başlık görünür ({title_top})");
    assert!(ok <= 200.5, "yatay: düğme klavyenin üstünde ({ok})");

    // Yatay telefon (öykünücü ölçüsü): klavyenin üstünde yalnız 126 px kalır; başlık gizlenir,
    // düğmeler yine görünür.
    window.set_size(PhysicalSize::new(914, 411));
    set_keyboard(&ui, &window, 914, 411, 261.0);
    let (ok_top, ok) = bounds(&ui, "Oluştur");
    assert!(
        ok_top >= 24.0 && ok <= 150.5,
        "yatay telefon: düğme görünür ({ok_top}..{ok})"
    );
}
