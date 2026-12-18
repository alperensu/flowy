//! Liste araçlarının seçim kutusu: satırlar çizilir, başlık satırı seçilemez, satıra basmak
//! `toggle-row`u doğru dizinle çağırır. Başsız yazılım çizicisi; `FLOWY_RENDER_DIR` verilirse
//! PNG yazılır.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use flowy_app::{AppWindow, DialogRow, DialogState, Settings};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, VecModel};

struct Software(Rc<MinimalSoftwareWindow>);

impl Platform for Software {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn shot(ui: &AppWindow, name: &str) -> Vec<u8> {
    let pixels = ui.window().take_snapshot().expect("yazılım çizicisi");
    if let Some(dir) = std::env::var_os("FLOWY_RENDER_DIR").map(PathBuf::from) {
        std::fs::create_dir_all(&dir).unwrap();
        image::save_buffer(
            dir.join(format!("{name}.png")),
            pixels.as_bytes(),
            pixels.width(),
            pixels.height(),
            image::ColorType::Rgba8,
        )
        .expect("PNG");
    }
    pixels.as_bytes().to_vec()
}

fn row(label: &str, detail: &str, checked: bool, header: bool) -> DialogRow {
    DialogRow {
        label: label.into(),
        detail: detail.into(),
        checked,
        header,
    }
}

fn click(ui: &AppWindow, x: f32, y: f32) {
    let win = ui.window();
    let at = LogicalPosition::new(x, y);
    win.dispatch_event(WindowEvent::PointerMoved { position: at });
    win.dispatch_event(WindowEvent::PointerPressed {
        position: at,
        button: PointerEventButton::Left,
    });
    win.dispatch_event(WindowEvent::PointerReleased {
        position: at,
        button: PointerEventButton::Left,
    });
}

#[test]
fn selection_rows_render_and_report_the_clicked_row() {
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Software(adapter.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    ui.global::<Settings>().set_motion_level(0);
    adapter.set_size(PhysicalSize::new(1280, 800));
    let d = ui.global::<DialogState>();
    d.set_title("Yinelenen şarkılar".into());
    d.set_body("2 şarkı kaldırılacak. Her grupta işaretli olan kalır.".into());
    d.set_confirm_label("Seçilmeyenleri kaldır".into());
    d.set_destructive(true);
    d.set_open(true);
    let plain = shot(&ui, "kutu-satirsiz");

    let rows = vec![
        row("Gece Yarısı · Ezhel", "", false, true),
        row(
            "Gece Yarısı",
            "Listede 1. sırada · 3:20 · Albüm",
            true,
            false,
        ),
        row("Gece Yarısı", "Listede 8. sırada · 3:21", false, false),
        row("Yol · Sanatçı", "", false, true),
        row("Yol", "Listede 2. sırada · 4:01", true, false),
        row("Yol", "Listede 9. sırada · 4:01", false, false),
    ];
    d.set_rows(ModelRc::new(VecModel::from(rows)));
    let with_rows = shot(&ui, "kutu-satirli");
    assert_ne!(plain, with_rows, "satırlar çizilmedi");

    let hits = Rc::new(RefCell::new(Vec::<i32>::new()));
    let h = hits.clone();
    d.on_toggle_row(move |i| h.borrow_mut().push(i));
    // Kutunun ortası boyunca tara: yalnız seçilebilir satırlar (1, 2, 4, 5) bildirilir.
    let mut y = 250.0;
    while y < 560.0 {
        click(&ui, 640.0, y);
        y += 8.0;
    }
    let mut seen = hits.borrow().clone();
    seen.sort_unstable();
    seen.dedup();
    assert!(
        !seen.contains(&0) && !seen.contains(&3),
        "başlık satırı seçildi: {seen:?}"
    );
    assert!(
        seen.contains(&1) && seen.contains(&2),
        "satırlar tıklanamıyor: {seen:?}"
    );

    // Dar pencere: kutu pencereye sığar, satırlar yine çizilir.
    adapter.set_size(PhysicalSize::new(480, 640));
    let narrow = shot(&ui, "kutu-dar");
    assert_ne!(narrow, with_rows);

    // Tek seçimli liste (yuvarlak işaret).
    d.set_rows_single(true);
    d.set_title("Liste geçmişi".into());
    d.set_body("Bir kayıt seç.".into());
    d.set_confirm_label("Geri yükle".into());
    d.set_destructive(false);
    d.set_rows(ModelRc::new(VecModel::from(vec![
        row(
            "2026-12-13 14:05 · 120 şarkı",
            "+3 / −5 · Toplu ekleme öncesi",
            true,
            false,
        ),
        row(
            "2026-12-12 09:30 · 118 şarkı",
            "+0 / −2 · Günlük kayıt",
            false,
            false,
        ),
    ])));
    adapter.set_size(PhysicalSize::new(1280, 800));
    shot(&ui, "kutu-tek-secim");
}
