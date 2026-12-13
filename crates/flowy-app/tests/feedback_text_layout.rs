//! Geri bildirim metin alanı: yazılan metnin görünürlüğünü yazılım çizicisiyle kanıtlar.

use std::path::PathBuf;
use std::rc::Rc;

use flowy_app::{AppWindow, FeedbackState, Settings};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, WindowEvent};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize};

struct Software(Rc<MinimalSoftwareWindow>);

impl Platform for Software {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn shot(ui: &AppWindow, name: &str) -> (u32, u32, Vec<u8>) {
    let pixels = ui.window().take_snapshot().expect("yazılım çizicisi");
    let (w, h) = (pixels.width(), pixels.height());
    if let Some(dir) = std::env::var_os("FLOWY_RENDER_DIR").map(PathBuf::from) {
        std::fs::create_dir_all(&dir).unwrap();
        image::save_buffer(
            dir.join(format!("{name}.png")),
            pixels.as_bytes(),
            w,
            h,
            image::ColorType::Rgba8,
        )
        .expect("PNG");
    }
    (w, h, pixels.as_bytes().to_vec())
}

fn bright(px: &[u8], w: u32, x0: u32, y0: u32, x1: u32, y1: u32) -> usize {
    let mut n = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y * w + x) * 4) as usize;
            if px[i] > 170 && px[i + 1] > 170 && px[i + 2] > 170 {
                n += 1;
            }
        }
    }
    n
}

#[test]
fn feedback_text_is_visible_and_scrolls_with_caret() {
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Software(adapter.clone()))).unwrap();
    let ui = AppWindow::new().unwrap();
    ui.global::<Settings>().set_motion_level(0);
    adapter.set_size(PhysicalSize::new(1280, 800));
    let f = ui.global::<FeedbackState>();
    f.set_text_max(2000);
    f.set_open(true);
    f.set_text("".into());
    // Metin alanı (1280x800 pencerede kutunun içi).
    let region = (450, 336, 830, 484);
    let (w, _h, empty) = shot(&ui, "bos");

    f.set_text("Merhaba, şarkı çalarken takılıyor".into());
    let (_, _, short) = shot(&ui, "kisa");
    let long = (1..=24)
        .map(|i| format!("Satır {i}: çok uzun bir geri bildirim metni yazıyorum ğüşiöç"))
        .collect::<Vec<_>>()
        .join("\n");
    f.set_text(long.into());
    let (_, _, longshot) = shot(&ui, "uzun");
    // Gerçek kullanım: alana tıkla, yaz, imleç sonda. Son satırlar görünmeli.
    f.set_text("".into());
    let win = ui.window();
    let at = LogicalPosition::new(640.0, 400.0);
    win.dispatch_event(WindowEvent::PointerMoved { position: at });
    win.dispatch_event(WindowEvent::PointerPressed {
        position: at,
        button: slint::platform::PointerEventButton::Left,
    });
    win.dispatch_event(WindowEvent::PointerReleased {
        position: at,
        button: slint::platform::PointerEventButton::Left,
    });
    let type_text = |text: &str| {
        for ch in text.chars() {
            let t: slint::SharedString = if ch == '\n' {
                Key::Return.into()
            } else {
                ch.to_string().into()
            };
            win.dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
            win.dispatch_event(WindowEvent::KeyReleased { text: t });
        }
    };
    type_text("Merhaba çğşıöü");
    let (_, _, typed_short) = shot(&ui, "yazilan-kisa");
    assert!(
        bright(&typed_short, w, region.0, region.1, region.2, region.3) > 40,
        "yazılan kısa metin görünmüyor"
    );
    f.set_text("".into());
    let mut typed = String::new();
    for i in 1..=24 {
        typed.push_str(&format!(
            "Satır {i}: çok uzun bir geri bildirim metni yazıyorum ğüşiöç"
        ));
        typed.push('\n');
    }
    typed.push_str("SONSATIR");
    type_text(&typed);
    let (_, _, typed_shot) = shot(&ui, "yazilan-sonda");
    assert!(f.get_text().ends_with("SONSATIR"), "yazı alana ulaşmadı");
    // İmleç sonda: ilk satırlar kaydırılmış olmalı, görünen bant farklı ve dolu olmalı.
    assert!(bright(&typed_shot, w, region.0, region.1, region.2, region.3) > 40);
    assert_ne!(
        &typed_shot[..],
        &longshot[..],
        "kaydırma imleci izlemedi: görünüm başta kaldı"
    );
    let d = bright(&short, w, region.0, region.1, region.2, region.3)
        .abs_diff(bright(&empty, w, region.0, region.1, region.2, region.3));
    assert!(d > 40, "kısa metin görünmüyor, fark {d}");
    let d = bright(&longshot, w, region.0, region.1, region.2, region.3);
    assert!(d > 40, "uzun metin görünmüyor, {d}");
}
