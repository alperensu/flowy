//! Ayarlar → Kitaplık → Yerel dosyalar bölümünün çizimi (görsel koşum, başsız). Bölüm tek başına
//! ayar sütununun genişliğinde çizilir; tarama başı, ortası, sonu ve kaldırma onayı. Veriler
//! örnektir. `FLOWY_RENDER_DIR` verilirse PNG yazılır.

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

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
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

fn root(id: &str, name: &str, path: &str, count: &str, scanned: &str) -> LocalRootRow {
    LocalRootRow {
        id: id.into(),
        name: name.into(),
        path: path.into(),
        count: count.into(),
        scanned: scanned.into(),
        ..Default::default()
    }
}

#[test]
fn local_files_settings_section_renders() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = VisualHarness::new().expect("pencere");
    ui.show().expect("göster");
    ui.global::<Settings>().set_motion_level(0);
    ui.global::<SettingsState>().set_category(13);
    ui.set_scene(10);
    let l = ui.global::<LocalFilesState>();
    l.set_watch(true);

    let idle = || {
        root(
            "b",
            "Albümler",
            "D:\\Müzik\\Albümler",
            "1.204 şarkı",
            "Son tarama: 2026-12-18 21:40",
        )
    };
    let gone = || LocalRootRow {
        state: 2,
        state_text: "Klasöre ulaşılamıyor (sürücü bağlı değil ya da klasör taşınmış olabilir)"
            .into(),
        ..root(
            "c",
            "Harici disk",
            "E:\\Müzik",
            "310 şarkı, 12 dosya bulunamadı",
            "Son tarama: 2026-12-10 09:12",
        )
    };
    let scanning = |progress: f32, text: &str| LocalRootRow {
        state: 1,
        state_text: "Taranıyor".into(),
        progress,
        progress_text: text.into(),
        ..root(
            "a",
            "Müzik",
            "C:\\Users\\Örnek\\Music",
            "0 şarkı",
            "Henüz taranmadı",
        )
    };

    l.set_roots(model(vec![]));
    for w in [1280, 640] {
        render(&window, w, 520, &format!("yerel-ayarlar-bos-{w}"));
    }
    l.set_roots(model(vec![
        scanning(-1.0, "Klasör geziliyor… 128 dosya bulundu"),
        idle(),
        gone(),
    ]));
    for w in [1280, 640] {
        render(&window, w, 760, &format!("yerel-ayarlar-tarama-basi-{w}"));
    }
    l.set_roots(model(vec![
        scanning(0.5, "Okunuyor: 64 / 128 · 2 hata"),
        idle(),
        gone(),
    ]));
    for w in [1280, 640] {
        render(&window, w, 760, &format!("yerel-ayarlar-tarama-ortasi-{w}"));
    }
    l.set_roots(model(vec![
        LocalRootRow {
            count: "126 şarkı".into(),
            scanned: "Son tarama: 2026-12-19 06:30".into(),
            ..root("a", "Müzik", "C:\\Users\\Örnek\\Music", "", "")
        },
        LocalRootRow {
            confirm: true,
            ..idle()
        },
        gone(),
    ]));
    l.set_notice("Müzik: 126 yeni · 2 hata".into());
    for w in [1280, 640] {
        render(&window, w, 820, &format!("yerel-ayarlar-tarama-sonu-{w}"));
    }
}
