//! Geri/ileri kısayolları ve üst bar düğmeleri: başsız Slint testi (görünür pencere açılmaz).

use std::cell::Cell;
use std::rc::Rc;

use flowy_app::{AppState, AppWindow};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, SharedString};

fn key(ui: &AppWindow, k: Key, down: bool) {
    let text: SharedString = k.into();
    let event = if down {
        WindowEvent::KeyPressed { text }
    } else {
        WindowEvent::KeyReleased { text }
    };
    ui.window().dispatch_event(event);
}

fn alt_chord(ui: &AppWindow, arrow: Key) {
    key(ui, Key::Alt, true);
    key(ui, arrow, true);
    key(ui, arrow, false);
    key(ui, Key::Alt, false);
}

#[test]
fn alt_arrows_navigate_and_respect_flags() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("pencere");
    ui.show().expect("göster");
    let state = ui.global::<AppState>();
    let back = Rc::new(Cell::new(0));
    let forward = Rc::new(Cell::new(0));
    let b = back.clone();
    state.on_go_back(move || b.set(b.get() + 1));
    let f = forward.clone();
    state.on_go_forward(move || f.set(f.get() + 1));

    // Geçmiş yokken kısayollar geri çağrıyı çalıştırmaz.
    state.set_can_go_back(false);
    state.set_can_go_forward(false);
    alt_chord(&ui, Key::LeftArrow);
    alt_chord(&ui, Key::RightArrow);
    assert_eq!((back.get(), forward.get()), (0, 0));

    // Yalnız geri açıkken: Alt+← çalışır, Alt+→ çalışmaz.
    state.set_can_go_back(true);
    alt_chord(&ui, Key::LeftArrow);
    alt_chord(&ui, Key::RightArrow);
    assert_eq!((back.get(), forward.get()), (1, 0));

    // İleri de açıkken Alt+→ çalışır.
    state.set_can_go_forward(true);
    alt_chord(&ui, Key::RightArrow);
    assert_eq!((back.get(), forward.get()), (1, 1));

    // Alt olmadan ok tuşları gezinmez.
    key(&ui, Key::LeftArrow, true);
    key(&ui, Key::LeftArrow, false);
    assert_eq!((back.get(), forward.get()), (1, 1));
}

/// Klavyeyle açılan klasör satırı yeniden kurulunca odağı geri alır; istek tek kullanımlıktır,
/// odak başka yere geçtikten sonra gelen yenileme onu geri çekmez.
#[test]
fn a_folder_toggled_by_keyboard_keeps_focus_once() {
    use flowy_app::{Plakci, SidebarItem};
    use i_slint_backend_testing::{ElementHandle, ElementQuery};

    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().expect("pencere");
    flowy_app::plakci::wire(&ui);
    ui.show().expect("göster");
    ui.window().set_size(slint::PhysicalSize::new(1280, 800));
    let row = |i: i32, folder: i32| SidebarItem {
        kind: "playlist".into(),
        id: format!("local:{i}").into(),
        title: format!("Liste {i}").into(),
        menu_id: i.to_string().into(),
        folder,
        folder_name: if folder == 0 { "" } else { "Yaz" }.into(),
        section: 1,
        ..Default::default()
    };
    let write = |rows: Vec<SidebarItem>| {
        ui.global::<AppState>()
            .set_library(slint::ModelRc::new(slint::VecModel::from(rows)));
        flowy_app::plakci::raf_tazele(&ui);
    };
    write(vec![row(1, 1), row(2, 0)]);
    let folder = || -> ElementHandle {
        ElementQuery::from_root(&ui)
            .match_descendants()
            .match_type_name("SideFolderRow")
            .find_first()
            .expect("klasör satırı")
    };
    let settle = || {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            let _ = folder();
        }
    };
    let enter = || {
        key(&ui, Key::Return, true);
        key(&ui, Key::Return, false);
    };
    let open = || ui.global::<Plakci>().get_acik_klasor();
    settle();

    folder().invoke_accessible_default_action();
    settle();
    assert_eq!(open(), 1);
    // Odak yeniden kurulan satırda: Enter klasörü kapatır.
    enter();
    settle();
    assert_eq!(open(), 0);

    // Odak başka denetime geçer; sonraki yenileme klasöre geri çekmez.
    key(&ui, Key::Tab, true);
    key(&ui, Key::Tab, false);
    settle();
    write(vec![row(1, 1), row(3, 1), row(2, 0)]);
    settle();
    enter();
    settle();
    assert_eq!(open(), 0);
}
