//! Aktarma penceresi: dosya/metin aktarma girişi ve yarım kalan aktarma kartı (görsel koşum,
//! başsız). Liste adları ve sayılar ÖRNEKTİR. `FLOWY_RENDER_DIR` verilirse PNG yazılır.

#![cfg(visual_harness)]

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};

include!(concat!(env!("OUT_DIR"), "/visual_harness.rs"));

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn render(window: &MinimalSoftwareWindow, w: u32, h: u32, name: &str) {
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

#[test]
fn import_file_entry_renders_on_desktop_and_phone() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = VisualHarness::new().expect("pencere");
    ui.show().expect("göster");
    ui.global::<Settings>().set_motion_level(0);
    ui.set_scene(4);
    let im = ui.global::<ImportState>();
    im.set_open(true);
    im.set_step(0);
    let sizes = [("masaustu", 1280u32, 760u32), ("telefon", 390, 844)];

    // 1. Boş giriş: bağlantı yardımı, dosya yardımı ve düğmeler.
    let ui_phone = ui.global::<Phone>();
    for (label, w, h) in sizes {
        ui_phone.set_active(label == "telefon");
        render(&window, w, h, &format!("01-giris-{label}"));
    }

    // 2. Yarım kalan aktarma kartı.
    im.set_has_draft(true);
    im.set_draft_title("Yol şarkıları (örnek)".into());
    im.set_draft_meta("120 şarkı · 87 tanesi tamamlandı".into());
    for (label, w, h) in sizes {
        ui_phone.set_active(label == "telefon");
        render(&window, w, h, &format!("02-yarim-kalan-{label}"));
    }
    im.set_has_draft(false);

    // 3. Metin listesi kutusu açık.
    im.set_list_open(true);
    im.set_list_text("Tarkan - Şımarık\nSezen Aksu - Gollum\n3. Daft Punk - One More Time".into());
    for (label, w, h) in sizes {
        ui_phone.set_active(label == "telefon");
        render(&window, w, h, &format!("03-metin-listesi-{label}"));
    }
    im.set_list_open(false);
    im.set_list_text("".into());

    // 4. Dosyadan okunan birden çok liste: hangisinin aktarılacağı seçilir.
    im.set_has_source(true);
    im.set_src_kind("Apple Music kitaplığı".into());
    im.set_src_title("Yol şarkıları (örnek)".into());
    im.set_src_meta("120 şarkı".into());
    im.set_src_spotify(true);
    im.set_warning(
        "2 tekrar eden şarkı birleştirildi.\n3 podcast, film ya da video atlandı.".into(),
    );
    im.set_export_lists(ModelRc::new(VecModel::from(vec![
        "Yol şarkıları (örnek)".into(),
        "Sabah listesi (örnek)".into(),
        "Antrenman (örnek)".into(),
    ])));
    im.set_export_sel(ModelRc::new(VecModel::from(vec![true, false, true])));
    im.set_export_selected(2);
    im.set_name("Yol şarkıları (örnek)".into());
    for (label, w, h) in sizes {
        ui_phone.set_active(label == "telefon");
        render(&window, w, h, &format!("04-liste-secimi-{label}"));
    }
}
