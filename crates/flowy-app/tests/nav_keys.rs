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
