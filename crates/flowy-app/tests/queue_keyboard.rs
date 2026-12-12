use std::cell::RefCell;
use std::rc::Rc;

use flowy_app::{AppState, AppWindow, NowPlayingView, Pages, QueueItem, Settings};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent, update_timers_and_animations};
use slint::{ComponentHandle, ModelRc, PhysicalSize, SharedString, VecModel};

struct TestPlatform;

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

#[test]
fn tab_reaches_both_actions_from_a_focused_recommendation_row() {
    slint::platform::set_platform(Box::new(TestPlatform)).unwrap();
    let ui = AppWindow::new().unwrap();
    ui.global::<Settings>().set_motion_level(0);
    let state = ui.global::<AppState>();
    state.set_queue(ModelRc::new(VecModel::from(vec![QueueItem {
        title: "Önerilen şarkı".into(),
        recommended: true,
        ..Default::default()
    }])));
    // Yerel çalma listesi: "Listeye ekle" düğmesi de var.
    state.set_now(NowPlayingView {
        can_add_rec: true,
        ..Default::default()
    });
    state.set_queue_open(true);

    let actions = Rc::new(RefCell::new(Vec::new()));
    let selected = actions.clone();
    state.on_queue_select(move |index, _, _| selected.borrow_mut().push(("seç", index)));
    let accepted = actions.clone();
    state.on_queue_accept_recommendation(move |index| accepted.borrow_mut().push(("ekle", index)));
    let rejected = actions.clone();
    state.on_queue_reject_recommendation(move |index| {
        rejected.borrow_mut().push(("engelle", index))
    });

    ui.window().set_size(PhysicalSize::new(1280, 800));
    ui.show().unwrap();
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    ui.global::<Pages>().invoke_request_focus("queue".into(), 0);
    update_timers_and_animations();

    let press = |text: SharedString| {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    press(Key::Return.into());
    press(Key::Tab.into());
    press(Key::Return.into());
    press(Key::Tab.into());
    press(Key::Tab.into());
    // Modal dışında Boşluk çal/duraklat kısayoludur (bosluk-tusu); düğmeler Enter ile çalışır.
    press(Key::Return.into());

    assert_eq!(*actions.borrow(), [("seç", 0), ("ekle", 0), ("engelle", 0)]);
}
