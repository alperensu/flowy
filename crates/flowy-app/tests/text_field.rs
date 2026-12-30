//! Ortak metin kutusu (arama, süzgeçler): dışarıdan gelen metinde ve kutuya dönünce imleç sonda,
//! uzun metin imleci izler, silme düğmesi kutuyu boşaltır, dar kutu odak alır.
//! Başsız (yazılım çizicili) Slint testi, pencere açılmaz.

use std::rc::Rc;

use i_slint_backend_testing::ElementQuery;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize, Rgb8Pixel, SharedString};

include!(concat!(env!("OUT_DIR"), "/test_harness.rs"));

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

struct Page {
    ui: TextFieldHarness,
    window: Rc<MinimalSoftwareWindow>,
}

impl Page {
    /// `changed` işleyicilerini ve çizimi yürütür.
    fn settle(&self) {
        slint::platform::update_timers_and_animations();
        let mut buf = vec![Rgb8Pixel::default(); 300 * 200];
        self.window.request_redraw();
        self.window.draw_if_needed(|r| {
            r.render(&mut buf, 300);
        });
        slint::platform::update_timers_and_animations();
    }

    fn key(&self, text: SharedString) {
        self.window
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.window
            .dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
    }

    fn typed(&self, text: &str) {
        for c in text.chars() {
            self.key(c.into());
        }
    }

    fn click(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        self.window
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        self.window
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        self.settle();
    }

    /// Metin girişinin sol ve sağ kenarı.
    fn input_span(&self) -> (f32, f32) {
        let h = ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label("ara")
            .find_first()
            .expect("metin girişi");
        let x = h.absolute_position().x;
        (x, x + h.size().width)
    }
}

#[test]
fn caret_scroll_and_clear() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = TextFieldHarness::new().expect("pencere");
    ui.show().expect("göster");
    window.set_size(PhysicalSize::new(300, 200));
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    let p = Page { ui, window };
    p.settle();

    // Odaktaki boş kutuya dışarıdan metin gelir (son arama): yazılan sona eklenir.
    p.ui.invoke_focus_field();
    p.settle();
    p.ui.set_text("şığ".into());
    p.settle();
    p.typed("x");
    assert_eq!(
        p.ui.get_text(),
        "şığx",
        "dışarıdan gelen metinde imleç sonda"
    );

    // Kutudan çıkıp dönünce de sonda.
    p.key(Key::Home.into());
    p.ui.invoke_away();
    p.settle();
    assert!(!p.ui.get_focused());
    p.ui.invoke_focus_field();
    p.settle();
    p.typed("y");
    assert_eq!(p.ui.get_text(), "şığxy", "kutuya dönünce imleç sonda");

    // Kullanıcı ortaya yazarken imleç yerinde kalır; odaktayken yeniden odak istemek de bozmaz.
    p.key(Key::Home.into());
    p.typed("a");
    p.ui.invoke_focus_field();
    p.typed("b");
    assert_eq!(p.ui.get_text(), "abşığxy", "ortaya yazarken imleç kaymaz");

    // Uzun metin: sonda sağ uç, başta sol uç görünür (görünen alan 44..196).
    p.key(Key::End.into());
    p.typed("uzun bir arama metni yaziyorum bakalim");
    let (left, right) = p.input_span();
    assert!(left < 0.0, "uzun metin sola kaymalı: {left}");
    assert!((190.0..=197.0).contains(&right), "imleç görünmeli: {right}");
    p.key(Key::Home.into());
    let (left, _) = p.input_span();
    assert!(
        (left - 44.0).abs() < 1.0,
        "başa dönünce kayma sıfırlanır: {left}"
    );

    // Dışarıdan gelen uzun metinde de son görünür.
    p.ui.set_text("dışarıdan gelen oldukça uzun başka bir arama metni".into());
    p.settle();
    let (_, right) = p.input_span();
    assert!(
        (190.0..=197.0).contains(&right),
        "dışarıdan uzun metin: {right}"
    );

    // Silme düğmesi: metin boş, arama haberi gider, odak kutuda kalır.
    p.ui.invoke_away();
    p.settle();
    p.click(218.0, 22.0);
    assert_eq!(p.ui.get_text(), "");
    assert_eq!(p.ui.get_last_edited(), "");
    assert!(p.ui.get_focused(), "sildikten sonra yazmaya devam edilir");
    let (left, _) = p.input_span();
    assert!((left - 44.0).abs() < 1.0, "boş kutuda kayma kalmaz: {left}");

    // Boş kutuda silme düğmesi yok: aynı yer kutuyu odaklar; simge de öyle.
    p.ui.invoke_away();
    p.settle();
    p.click(20.0, 22.0);
    assert!(p.ui.get_focused(), "simgeye basınca kutu açılır");

    // Telefon: boş kutuda giriş görünür yerinde kalır, dokununca odak alır ve yazılır.
    p.ui.global::<Phone>().set_active(true);
    p.ui.invoke_away();
    p.settle();
    p.click(100.0, 22.0);
    assert!(p.ui.get_focused(), "telefonda boş kutu dokununca odaklanır");
    p.typed("k");
    assert_eq!(p.ui.get_text(), "k");
    assert!(p.ui.get_focused(), "ilk harften sonra odak kalır");

    // Genişliği 0'dan açılan süzgeç odak alır.
    p.ui.invoke_focus_narrow();
    p.settle();
    assert!(p.ui.get_narrow_focused(), "dar kutu odak almalı");
}
