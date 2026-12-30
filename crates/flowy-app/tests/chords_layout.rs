//! Akor paneli ve sözler başlığı yerleşimi: başsız (yazılım çizicili) Slint testi, pencere açılmaz.
//! Üst üste binme yok: transpoze satırı çizimin altında, sekmeler ile tam ekran düğmesi yan yana.
//! `FLOWY_RENDER_DIR` verilirse her durumun PNG'si oraya yazılır.

use std::rc::Rc;

use i_slint_backend_testing::{ElementHandle, ElementQuery};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, VecModel};

// Test koşumu build.rs'te ayrıca derlenir (üretim ikilisine girmez).
include!(concat!(env!("OUT_DIR"), "/test_harness.rs"));

struct TestPlatform(Rc<MinimalSoftwareWindow>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn ints(v: &[i32]) -> ModelRc<i32> {
    ModelRc::new(VecModel::from(v.to_vec()))
}

fn rect(h: &ElementHandle) -> (f32, f32, f32, f32) {
    let p = h.absolute_position();
    let s = h.size();
    (p.x, p.y, p.x + s.width, p.y + s.height)
}

fn find(ui: &LyricsHarness, query: &str, by_type: bool) -> Vec<ElementHandle> {
    let q = ElementQuery::from_root(ui).match_descendants();
    let all = if by_type {
        q.match_type_name(query).find_all()
    } else {
        q.match_id(query).find_all()
    };
    // Aynı öğe birden çok tutamaçla dönebilir: konuma göre tekilleştir.
    let mut seen: Vec<(f32, f32, f32, f32)> = Vec::new();
    let mut out = Vec::new();
    for h in all {
        let r = rect(&h);
        if !seen.contains(&r) {
            seen.push(r);
            out.push(h);
        }
    }
    out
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
    let img = image::RgbImage::from_raw(w, h, raw).expect("görüntü");
    img.save(format!("{dir}/{name}.png"))
        .expect("png yazılamadı");
}

#[test]
fn chord_panel_and_header_do_not_overlap() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = LyricsHarness::new().expect("pencere");
    ui.show().expect("göster");
    let now = ui.global::<NowState>();
    now.set_chords_enabled(true);
    now.set_chords_state(2);
    now.set_panel_tab(1);
    now.set_chord_strip(ModelRc::new(VecModel::from(vec![
        "B".into(),
        "G#m".into(),
        "Bm".into(),
        "G#m".into(),
    ])));
    now.set_chord_index(0);
    now.set_chord_key_text("Ton: F# minör".into());
    now.set_chord_name("B".into());
    now.set_chord_has_diagram(true);
    now.set_chord_capo(0);
    now.set_chord_keys(ModelRc::new(VecModel::from(vec![
        false, false, false, true, false, false, false, false, false, false, false, true,
    ])));
    now.set_chord_root_pc(11);

    let diagrams: [(&str, i32, &[i32], i32); 3] = [
        ("gitar", 0, &[-1, 2, 4, 4, 4, 2], 2),
        ("ukulele", 1, &[4, 3, 2, 2], 1),
        ("piyano", 2, &[], 1),
    ];
    for width in [240u32, 280, 360, 480, 700] {
        window.set_size(PhysicalSize::new(width, 612));
        for (label, inst, frets, base) in diagrams {
            now.set_chord_instrument(inst);
            now.set_chord_frets(ints(frets));
            now.set_chord_base_fret(base);
            for tab_on in [true, false] {
                now.set_chords_enabled(tab_on);
                now.set_panel_tab(i32::from(tab_on));
                // Çizim yerleşimi kurar; ölçüler ondan sonra okunur.
                render(&window, width, 612, "");
                let ctx = format!("{label} {width}px sekme={tab_on}");

                // Başlık: sekmeler ile tam ekran düğmesi yatayda ayrık, ikisi de pencere içinde.
                let pills: Vec<_> = find(&ui, "PillButton", true)
                    .into_iter()
                    .chain(find(&ui, "FullscreenIconButton", true))
                    .filter(|p| {
                        p.accessible_label()
                            .is_some_and(|l| l.starts_with("Tam ekran"))
                    })
                    .collect();
                assert_eq!(pills.len(), 1, "{ctx}: tam ekran düğmesi");
                let (pl, _, pr, _) = rect(&pills[0]);
                assert!(pr <= width as f32 + 0.5, "{ctx}: düğme pencereden taşıyor");
                // Klasik sekmeleri çip değil, altı çizili yazıdır.
                let chips: Vec<_> = find(&ui, "Chip", true)
                    .into_iter()
                    .chain(find(&ui, "QuietTab", true))
                    .collect();
                let tab_chips: Vec<_> = chips.iter().filter(|c| rect(c).1 < 40.0).collect();
                if tab_on {
                    assert_eq!(tab_chips.len(), 2, "{ctx}: iki sekme");
                    for c in &tab_chips {
                        let (_, _, r, _) = rect(c);
                        assert!(
                            r <= pl + 0.5,
                            "{ctx}: sekme tam ekran düğmesine biniyor ({r} > {pl})"
                        );
                    }
                    let (l0, _, r0, _) = rect(tab_chips[0]);
                    let (l1, _, _, _) = rect(tab_chips[1]);
                    assert!(
                        r0 <= l1 + 0.5 && l0 >= 0.0,
                        "{ctx}: sekmeler birbirine biniyor"
                    );
                }

                if !tab_on {
                    continue;
                }
                // Akor paneli: transpoze satırı çizimin altında, kapo satırı transpozenin altında.
                let rows = find(&ui, "ChordsView::diagram-row", false);
                let tr = find(&ui, "ChordsView::transpose-row", false);
                assert_eq!((rows.len(), tr.len()), (1, 1), "{ctx}: satırlar bulunamadı");
                let (_, ry, _, rb) = rect(&rows[0]);
                let (_, ty, _, tb) = rect(&tr[0]);
                assert!(
                    ty >= rb - 0.5,
                    "{ctx}: transpoze satırı çizime biniyor ({ty} < {rb})"
                );
                let kind = if inst == 2 {
                    "PianoDiagram"
                } else {
                    "FretDiagram"
                };
                let dg = find(&ui, kind, true);
                assert_eq!(dg.len(), 1, "{ctx}: {kind}");
                let (_, dy, dl_r, db) = rect(&dg[0]);
                assert!(
                    ty >= db - 0.5 && dy >= ry - 0.5,
                    "{ctx}: çizim satırdan taşıyor"
                );
                assert!(
                    dl_r <= width as f32 + 0.5,
                    "{ctx}: çizim pencereden taşıyor"
                );
                let _ = tb;
                let steps: Vec<_> = find(&ui, "StepButton", true);
                for s in &steps {
                    let (_, sy, _, _) = rect(s);
                    assert!(sy >= rb - 0.5, "{ctx}: düğme çizime biniyor");
                    let sz = s.size();
                    assert!(
                        (sz.width - sz.height).abs() < 0.5,
                        "{ctx}: düğme simetrik değil"
                    );
                }
                if [240, 280, 360, 700].contains(&width) {
                    render(&window, width, 612, &format!("akor-sonra-{label}-{width}"));
                }
            }
            now.set_chords_enabled(true);
            now.set_panel_tab(1);
        }
    }
    // Sözler sekmesi, Enstrüman kapalı ve tam ekran başlıkları.
    for (width, large, tabs) in [
        (700u32, false, true),
        (400, false, true),
        (700, false, false),
        (900, true, true),
    ] {
        window.set_size(PhysicalSize::new(width, 612));
        ui.set_large(large);
        now.set_chords_enabled(tabs);
        now.set_panel_tab(0);
        render(
            &window,
            width,
            612,
            &format!(
                "sozler-sonra-{width}-{}-{}",
                if large { "tam" } else { "panel" },
                if tabs { "sekmeli" } else { "sekmesiz" }
            ),
        );
    }
}
