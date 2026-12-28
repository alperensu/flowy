//! Hesap bölümü ve "Profilini aktar" penceresi: gerçek uygulama penceresi, başsız çizim. Liste
//! adları ve sayılar ÖRNEKTİR; hesap, ağ ve anahtar deposu kullanılmaz. `FLOWY_RENDER_DIR`
//! verilirse PNG yazılır.

use std::cell::RefCell;
use std::rc::Rc;

use flowy_app::{
    AccountLibraryRow, AccountLibraryState, AccountState, AppState, AppWindow, Page, Phone,
    Settings, SettingsState,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, SharedString, VecModel};

const UNREAD: &str = "YouTube yanıt verdi ama çalma listeleri okunamadı; bu, hesabında liste olmadığı anlamına gelmez.";
const UNREAD_WEB: &str = "YouTube yanıt verdi ama çalma listeleri okunamadı; bu, hesabında liste olmadığı anlamına gelmez. “YouTube Music ile giriş” listelerini doğrudan YouTube Music'ten okur.";

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn render(window: &MinimalSoftwareWindow, (w, h): (u32, u32), name: &str) {
    window.set_size(PhysicalSize::new(w, h));
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
    }
    let Ok(dir) = std::env::var("FLOWY_RENDER_DIR") else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let raw = buf.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    image::RgbImage::from_raw(w, h, raw)
        .unwrap()
        .save(std::path::Path::new(&dir).join(format!("{name}.png")))
        .unwrap();
}

fn press(ui: &AppWindow, key: Key) {
    let text: SharedString = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    slint::platform::update_timers_and_animations();
}

/// Odaktaki denetimi Enter ile çalıştırıp Tab ile ilerler; çalışan eylemlerin sırası.
fn walk(ui: &AppWindow, seen: &Rc<RefCell<Vec<String>>>, steps: usize, tab: Key) -> Vec<String> {
    seen.borrow_mut().clear();
    for _ in 0..steps {
        press(ui, Key::Return);
        press(ui, tab);
    }
    seen.borrow().clone()
}

#[test]
fn account_section_and_import_dialog_render_and_keep_tab_order() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = AppWindow::new().expect("pencere");
    slint::select_bundled_translation("tr").expect("Türkçe çeviri");
    ui.show().expect("göster");
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    ui.global::<Settings>().set_motion_level(0);
    ui.global::<AppState>().set_page(Page::Settings);
    let account = ui.global::<AccountState>();
    let library = ui.global::<AccountLibraryState>();
    let phone = ui.global::<Phone>();
    let layouts = [("masaustu", (1280, 760)), ("telefon", (390, 844))];

    for (label, size) in layouts {
        let on_phone = label == "telefon";
        phone.set_enabled(on_phone);
        // Telefonda giriş penceresi yoktur; orada yalnız kodla giriş görünür.
        account.set_web_available(!on_phone);
        render(&window, size, &format!("{label}-isinma"));
        ui.global::<SettingsState>()
            .set_phone_section(if on_phone { 100 } else { -1 });
        for (name, tv, web, busy) in [
            ("hesap-1-giris-yok", false, false, false),
            ("hesap-2-pencere-acik", false, false, true),
            ("hesap-3-kodla-girilmis", true, false, false),
            ("hesap-4-youtube-music", false, true, false),
        ] {
            if on_phone && (web || busy) {
                continue;
            }
            account.set_tv_signed_in(tv);
            account.set_web_signed_in(web);
            account.set_signed_in(tv || web);
            account.set_signing_in(busy);
            account.set_web_signing_in(busy);
            render(&window, size, &format!("{name}-{label}"));
        }
        account.set_signing_in(false);
        account.set_web_signing_in(false);
        account.set_web_signed_in(false);

        // 1. Listeler okundu.
        let rows: Vec<AccountLibraryRow> = (1..=6)
            .map(|i| AccountLibraryRow {
                id: format!("ornek-{i}").into(),
                title: format!("Örnek liste {i}").into(),
                detail: format!("{} şarkı", i * 12).into(),
                checked: i % 2 == 0,
            })
            .collect();
        library.set_liked_count(47);
        library.set_liked_checked(true);
        library.set_selected_lists(3);
        library.set_rows(ModelRc::new(VecModel::from(rows)));
        library.set_open(true);
        render(&window, size, &format!("aktarma-1-listeler-{label}"));

        // 2. Hesapta liste yok.
        library.set_rows(ModelRc::default());
        library.set_selected_lists(0);
        library.set_message(
            "YouTube TV kitaplığında aktarılabilecek çalma listesi bulunamadı.".into(),
        );
        render(&window, size, &format!("aktarma-2-liste-yok-{label}"));

        // 3. Sayfa anlaşılamadı.
        library.set_message(if on_phone { UNREAD } else { UNREAD_WEB }.into());
        library.set_diagnostics("örnek tanı".into());
        library.set_offer_web(!on_phone);
        library.set_retry(true);
        render(&window, size, &format!("aktarma-3-anlasilamadi-{label}"));

        library.set_open(false);
        library.set_diagnostics("".into());
        library.set_offer_web(false);
        library.set_retry(false);
        library.set_message("".into());
    }

    // Tab sırası: bütün denetimler görünürken Enter ile her biri bir kez çalışır.
    phone.set_enabled(false);
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    let log = |name: &'static str| {
        let seen = seen.clone();
        move || seen.borrow_mut().push(name.to_string())
    };
    library.on_close(log("kapat"));
    library.on_reload(log("yeniden"));
    library.on_start_import(log("aktar"));
    library.on_web_sign_in(log("web"));
    library.on_copy_diagnostics(log("tani"));
    library.on_toggle_liked(log("begeni"));
    let rows = seen.clone();
    library.on_toggle_row(move |i| rows.borrow_mut().push(format!("liste {i}")));
    library.set_diagnostics("örnek tanı".into());
    library.set_offer_web(true);
    library.set_retry(true);
    library.set_selected_lists(1);
    library.set_rows(ModelRc::new(VecModel::from(vec![
        AccountLibraryRow {
            title: "Örnek liste".into(),
            ..Default::default()
        };
        2
    ])));
    library.set_open(true);
    render(&window, (1280, 760), "aktarma-4-hepsi-masaustu");
    let order = [
        "kapat", "yeniden", "aktar", "web", "tani", "begeni", "liste 0", "liste 1",
    ];
    assert_eq!(walk(&ui, &seen, order.len(), Key::Tab), order);
    // Tam tur sonra başa döner; Shift+Tab ters yönde ilerler.
    let mut back = vec![order[0]];
    back.extend(order[1..].iter().rev());
    assert_eq!(walk(&ui, &seen, order.len(), Key::Backtab), back);
}
