//! Aktarma penceresi: dosya/metin aktarma girişi ve yarım kalan aktarma kartı (görsel koşum,
//! başsız). Liste adları ve sayılar ÖRNEKTİR. `FLOWY_RENDER_DIR` verilirse PNG yazılır.

#![cfg(visual_harness)]

use std::rc::Rc;

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, PhysicalSize, Rgb8Pixel, SharedString, VecModel};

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

/// (sol, üst, sağ, alt)
fn rect(h: &ElementHandle) -> (f32, f32, f32, f32) {
    let (p, s) = (h.absolute_position(), h.size());
    (p.x, p.y, p.x + s.width, p.y + s.height)
}

/// Bu rolde, adı `label` içeren öğeler. Bir bileşenin iç öğeleri de aynı adı bildirir:
/// ad başına en büyük kutu (bileşenin kendisi) alınır.
fn all(ui: &VisualHarness, role: AccessibleRole, label: &str) -> Vec<(f32, f32, f32, f32)> {
    let area = |r: &(f32, f32, f32, f32)| (r.2 - r.0) * (r.3 - r.1);
    let mut out: Vec<(String, (f32, f32, f32, f32))> = vec![];
    for e in ElementQuery::from_root(ui)
        .match_descendants()
        .match_accessible_role(role)
        .find_all()
    {
        let Some(name) = e.accessible_label().filter(|l| l.contains(label)) else {
            continue;
        };
        let r = rect(&e);
        match out.iter_mut().find(|(n, _)| *n == name.as_str()) {
            Some((_, old)) if area(old) >= area(&r) => {}
            Some((_, old)) => *old = r,
            None => out.push((name.to_string(), r)),
        }
    }
    out.into_iter().map(|(_, r)| r).collect()
}

fn button(ui: &VisualHarness, label: &str) -> (f32, f32, f32, f32) {
    let v = all(ui, AccessibleRole::Button, label);
    assert_eq!(v.len(), 1, "düğme: {label}");
    v[0]
}

fn track_row(i: i32, title: &str, artist: &str) -> ImportRow {
    ImportRow {
        index: i,
        title: title.into(),
        artist: artist.into(),
        duration: "3:20".into(),
        note: "Bulunamadı: YouTube Music'te bulunamadı".into(),
        cands: ModelRc::new(VecModel::from(vec![ImportCandidate {
            title: title.into(),
            artist: artist.into(),
            duration: "3:21".into(),
            selected: true,
            ..Default::default()
        }])),
        picked: 0,
    }
}

#[test]
fn import_file_entry_renders_on_desktop_and_phone() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).expect("platform");
    let ui = VisualHarness::new().expect("pencere");
    // Etiketler Türkçe aranır; sistem dili başka olan makinede (CI) de Türkçe çizilsin.
    slint::select_bundled_translation("tr").expect("Türkçe çeviri");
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
    im.set_draft_count(3);
    im.set_draft_title("Yol şarkıları (örnek)".into());
    im.set_draft_meta("120 şarkı · 87 tanesi tamamlandı · sırada 2 liste daha".into());
    for (label, w, h) in sizes {
        ui_phone.set_active(label == "telefon");
        render(&window, w, h, &format!("02-yarim-kalan-{label}"));
    }
    // Başka yarım kalan aktarmalar da var: sayısı ve "Hepsini sil".
    im.set_draft_others("4 yarım kalan aktarma daha var.".into());
    for (label, w, h) in sizes {
        ui_phone.set_active(label == "telefon");
        render(&window, w, h, &format!("02b-yarim-kalan-cok-{label}"));
        let all_gone = button(&ui, "Hepsini sil");
        button(&ui, "Sil");
        assert!(all_gone.2 <= w as f32, "{label}: {all_gone:?}");
    }
    im.set_draft_others("".into());
    im.set_draft_count(0);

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
    im.set_file_title("Apple Music kitaplığı".into());
    im.set_warning(
        "2 tekrar eden şarkı birleştirildi.\n3 podcast, film ya da video atlandı.".into(),
    );
    let lists = |names: &[&str]| {
        let names: Vec<SharedString> = names
            .iter()
            .map(|n| format!("{n} (örnek)").into())
            .collect();
        im.set_export_sel(ModelRc::new(VecModel::from(
            (0..names.len()).map(|i| i % 2 == 0).collect::<Vec<_>>(),
        )));
        im.set_export_selected(names.len().div_ceil(2) as i32);
        im.set_file_meta(
            format!(
                "{} listeden {} tanesi seçili",
                names.len(),
                names.len().div_ceil(2)
            )
            .into(),
        );
        im.set_export_lists(ModelRc::new(VecModel::from(names)));
    };
    im.set_name("Yol şarkıları (örnek)".into());
    for (case, names) in [
        ("04-liste-secimi", &["Yol", "Sabah", "Antrenman"][..]),
        (
            "05-uzun-liste-secimi",
            &[
                "Yol",
                "Sabah",
                "Antrenman",
                "Akşam",
                "Rock",
                "Caz",
                "Piyano",
                "Yaz",
                "Kış",
                "Parti",
                "Odak",
                "Uyku",
            ][..],
        ),
    ] {
        lists(names);
        for (label, w, h) in sizes {
            ui_phone.set_active(label == "telefon");
            render(&window, w, h, &format!("{case}-{label}"));
            // Bağlantı alanı ve yapıştırma yerini dosyaya bıraktı; ikisine de dönüş yolu var.
            assert!(all(&ui, AccessibleRole::Button, "Pano’dan yapıştır").is_empty());
            button(&ui, "Başka dosya seç");
            button(&ui, "Bağlantıyla aktar");
            // Listeler kaydırmadan görünür ve alt düğmelerin üstünde biter.
            let foot = button(&ui, "Vazgeç").1;
            let rows = all(&ui, AccessibleRole::Checkbox, "(örnek)");
            assert!(rows.len() >= 3, "{case} {label}: {} satır", rows.len());
            for r in &rows[..3] {
                assert!(r.1 > 0.0 && r.3 <= foot, "{case} {label}: {r:?} / {foot}");
            }
        }
    }

    // Tek listeli dosya: ad alanı, seçim yok.
    im.set_file_title("CSV".into());
    im.set_file_meta("Yol (örnek) · 120 şarkı".into());
    im.set_export_lists(ModelRc::new(VecModel::from(vec!["Yol (örnek)".into()])));
    im.set_export_selected(1);
    for (label, w, h) in sizes {
        ui_phone.set_active(label == "telefon");
        render(&window, w, h, &format!("06-tek-liste-{label}"));
    }

    // 7. Gözden geçirme: kayıt uyarısı ve "Bu listeyi atla".
    im.set_step(2);
    im.set_list_title("Liste 2/5 · Yol şarkıları (örnek)".into());
    im.set_batch_label("Liste 2/5".into());
    im.set_matched(ModelRc::new(VecModel::from(vec![
        track_row(0, "Örnek şarkı 1", "Örnek sanatçı"),
        track_row(1, "Örnek şarkı 2", "Örnek sanatçı"),
        track_row(2, "Örnek şarkı 3", "Örnek sanatçı"),
    ])));
    im.set_n_matched(3);
    im.set_n_final(3);
    im.set_create_hint("3 şarkı eklenecek.".into());
    let note =
        "Bu aktarma kaydedilemiyor; uygulama kapanırsa en son kayıt (87/120 şarkı) kullanılır.";
    im.set_save_note(note.into());
    im.set_save_state(3);
    for (label, w, h) in sizes {
        ui_phone.set_active(label == "telefon");
        render(&window, w, h, &format!("07-gozden-gecir-uyari-{label}"));
        assert_eq!(all(&ui, AccessibleRole::Text, note).len(), 1, "{label}");
        button(&ui, "Bu listeyi atla");
    }

    // 8. Kapatma onayı: bütün ekranın üstünde ortalanır; kaydedilemeyeni "kaydedildi" demez.
    im.set_confirm_close(true);
    for (state, title, name) in [
        (3, "Eşleştirme sonuçları silinsin mi?", "09-kapatma-uyari"),
        (2, "Aktarma kapatılsın mı?", "08-kapatma-onayi"),
        (4, "Aktarma kapatılsın mı?", "10-kapatma-eklenecek-yok"),
    ] {
        im.set_save_state(state);
        if state != 3 {
            im.set_save_note("".into());
        }
        for (label, w, h) in sizes {
            ui_phone.set_active(label == "telefon");
            render(&window, w, h, &format!("{name}-{label}"));
            let b = all(&ui, AccessibleRole::Groupbox, title);
            assert_eq!(b.len(), 1, "{name} {label}");
            let (x0, y0, x1, y1) = b[0];
            assert!(y1 - y0 > 120.0, "{name} {label}: {b:?}");
            assert!(((x0 + x1) - w as f32).abs() < 2.0, "{name} {label}: {b:?}");
            assert!(((y0 + y1) - h as f32).abs() < 2.0, "{name} {label}: {b:?}");
            // Onay düğmesi kutunun içinde ("Kapat" adı başlıktaki X'te de var: "Vazgeç"e bakılır).
            let no = button(&ui, "Vazgeç");
            assert!(
                no.0 >= x0 && no.1 >= y0 && no.2 <= x1 && no.3 <= y1,
                "{name} {label}: {no:?}"
            );
        }
    }
}
