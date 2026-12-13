//! Liste başlığı dizilimi: eylem düğmeleri doğal genişlikte, sıralama çipleri tek satırda akar ve
//! yalnız genişlik gerçekten yetmezse alt satıra iner. Başsız (yazılım çizicili) Slint testi,
//! pencere açılmaz. `FLOWY_RENDER_DIR` verilirse her genişliğin PNG'si oraya yazılır.

#![cfg(visual_harness)]

use std::rc::Rc;

use i_slint_backend_testing::{ElementHandle, ElementQuery};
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

fn rect(h: &ElementHandle) -> (f32, f32, f32, f32) {
    let p = h.absolute_position();
    let s = h.size();
    (p.x, p.y, p.x + s.width, p.y + s.height)
}

fn one(ui: &VisualHarness, label: &str) -> (f32, f32, f32, f32) {
    let v = ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_label(label)
        .find_all();
    assert!(!v.is_empty(), "öğe yok: {label}");
    rect(&v[0])
}

fn render(window: &MinimalSoftwareWindow, w: u32, h: u32, name: &str) {
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    let Some(dir) = std::env::var("FLOWY_RENDER_DIR")
        .ok()
        .filter(|_| !name.is_empty())
    else {
        return;
    };
    let mut raw = Vec::with_capacity(buf.len() * 3);
    for p in &buf {
        raw.extend_from_slice(&[p.r, p.g, p.b]);
    }
    image::RgbImage::from_raw(w, h, raw)
        .expect("görüntü")
        .save(format!("{dir}/{name}.png"))
        .expect("png yazılamadı");
}

#[test]
fn header_rows_flow_by_measured_width() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = VisualHarness::new().expect("pencere");
    ui.show().expect("göster");
    ui.global::<Settings>().set_motion_level(0);

    let d = ui.global::<DetailState>();
    d.set_kind("playlist".into());
    d.set_status(1);
    d.set_local(true);
    d.set_selectable(true);
    d.set_eyebrow("Çalma listen".into());
    d.set_title("16.".into());
    d.set_meta("153 şarkı · 7 sa 10 dk".into());
    d.set_can_pin(true);
    d.set_dl_visible(true);
    d.set_dl_label("İndir".into());
    d.set_selected_count(1);
    let rows: Vec<TrackRow> = (1..=6)
        .map(|n| TrackRow {
            key: format!("k{n}").into(),
            number: n.to_string().into(),
            title: format!("Şarkı {n}").into(),
            artist: "Örnek Sanatçı".into(),
            duration: "3:10".into(),
            ..Default::default()
        })
        .collect();
    d.set_tracks(ModelRc::new(VecModel::from(rows)));
    d.set_selected(ModelRc::new(VecModel::from(vec![false; 6])));
    ui.set_scene(0);

    for width in [536u32, 640, 800, 1012, 1280, 1652] {
        window.set_size(PhysicalSize::new(width, 520));
        render(&window, width, 520, "");
        render(&window, width, 520, &format!("liste-duzen-{width}"));
        let ctx = format!("{width}px");
        let (play, shuf, dl, pin, more) = (
            one(&ui, "Çal"),
            one(&ui, "Karıştırarak çal"),
            one(&ui, "İndir"),
            one(&ui, "Kenar çubuğuna sabitle"),
            one(&ui, "Diğer seçenekler"),
        );
        for (n, r) in [
            ("Çal", play),
            ("Karıştır", shuf),
            ("İndir", dl),
            ("sabitle", pin),
            ("⋯", more),
        ] {
            assert!(r.2 <= width as f32, "{ctx}: {n} taşıyor");
        }
        // İndir düğmesi gerilmez: doğal genişlik (etiketli 'İndir' ~ 90 px, yalnız simge 36 px).
        assert!(
            dl.2 - dl.0 < 110.0,
            "{ctx}: İndir gerildi ({} px)",
            dl.2 - dl.0
        );
        // Sıralama çipleri: geniş pencerede tek satır (hepsi aynı y), dar pencerede sarılır.
        let dup = one(&ui, "Yinelenenleri bul");
        let first = one(&ui, "Eklenme tarihi");
        if width >= 800 {
            assert!(
                (dup.1 - first.1).abs() < 1.0,
                "{ctx}: Yinelenenleri bul erken sarıldı"
            );
        }
        assert!(dup.2 <= width as f32, "{ctx}: sıralama satırı taşıyor");
        // Etiketli ve yalnız simge kipi: genişlik yetiyorsa etiket kalır (1012 ve üstü).
        if width >= 800 {
            assert!(shuf.2 - shuf.0 > 60.0, "{ctx}: gereksiz yalnız simge kipi");
        }
    }
}
