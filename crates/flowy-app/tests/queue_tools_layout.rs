//! Yalnız yazılım çizicisiyle: kuyruk süzgeci, yeni ayar satırları ve iç içe klasör başlığı
//! sentetik içerikle çizilir; `FLOWY_RENDER_DIR` verilirse PNG olarak da yazılır.

use std::path::Path;
use std::rc::Rc;

use flowy_app::{
    AppState, AppWindow, AudioState, CardItem, LibraryState, NowPlayingView, Page, QueueItem,
    Settings, SettingsState,
};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, Model, ModelRc, PhysicalSize, VecModel};

struct Software(Rc<MinimalSoftwareWindow>);

impl Platform for Software {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn snapshot(ui: &AppWindow, out: Option<&Path>, name: &str, width: u32) -> Vec<u8> {
    ui.window().set_size(PhysicalSize::new(width, 820));
    let pixels = ui.window().take_snapshot().expect("yazılım çizicisi");
    if let Some(dir) = out {
        image::save_buffer(
            dir.join(format!("{name}-{width}.png")),
            pixels.as_bytes(),
            pixels.width(),
            pixels.height(),
            image::ColorType::Rgba8,
        )
        .expect("PNG");
    }
    pixels.as_bytes().to_vec()
}

fn queue_items() -> Vec<QueueItem> {
    [
        "Gül Pembe",
        "Karanlık Gece",
        "Gülümse Bana",
        "Yağmur Sonrası",
    ]
    .into_iter()
    .map(|title| QueueItem {
        title: title.into(),
        artist: "Örnek Sanatçı".into(),
        ..Default::default()
    })
    .collect()
}

#[test]
fn queue_filter_settings_rows_and_nested_folders_render() {
    let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Software(adapter))).unwrap();
    let ui = AppWindow::new().unwrap();
    let out = std::env::var_os("FLOWY_RENDER_DIR").map(std::path::PathBuf::from);
    let out = out.as_deref();
    if let Some(dir) = out {
        std::fs::create_dir_all(dir).unwrap();
    }
    ui.global::<Settings>().set_motion_level(0);
    let app = ui.global::<AppState>();

    // --- Kuyruk süzgeci: eşleşmeyen satırlar gizlenir, kuyruk modeli değişmez.
    app.set_now(NowPlayingView {
        has_track: true,
        title: "Şimdi çalan".into(),
        artist: "Örnek Sanatçı".into(),
        ..Default::default()
    });
    app.set_queue(model(queue_items()));
    app.set_queue_open(true);
    let plain = snapshot(&ui, out, "kuyruk-suzgecsiz", 1280);
    app.set_queue_filter_active(true);
    app.set_queue_hidden(model(vec![false, true, false, true]));
    app.set_queue_match_count(2);
    let filtered = snapshot(&ui, out, "kuyruk-suzgec", 1280);
    assert_ne!(plain, filtered, "gizlenen satırlar çizimi değiştirmeli");
    assert_eq!(app.get_queue().row_count(), 4, "kuyruk modeli değişmemeli");
    // Hiç eşleşme yok: boş durum metni.
    app.set_queue_hidden(model(vec![true; 4]));
    app.set_queue_match_count(0);
    let empty = snapshot(&ui, out, "kuyruk-eslesme-yok", 1280);
    assert_ne!(filtered, empty);
    snapshot(&ui, out, "kuyruk-suzgec", 520);
    app.set_queue_filter_active(false);
    app.set_queue_hidden(model(Vec::new()));
    app.set_queue_open(false);

    // --- Ayarlar: sönümleme kaydırıcısı ve ön getirme seçici.
    app.set_page(Page::Settings);
    let settings = ui.global::<SettingsState>();
    let audio = ui.global::<AudioState>();
    audio.set_sleep_fade_secs(25);
    settings.set_audio_prefetch_mode(2);
    for (category, ids, name) in [
        (2, &["sleep", "sleep-fade"][..], "ayar-uyku"),
        (4, &["audio-prefetch"][..], "ayar-onbellek"),
    ] {
        settings.set_category(category);
        settings.set_searching(true);
        settings.set_hits(format!("|{}|", ids.join("|")).into());
        settings.set_hit_count(ids.len() as i32);
        settings.set_first_hit(ids[0].into());
        snapshot(&ui, out, name, 1280);
        snapshot(&ui, out, name, 520);
    }
    settings.set_searching(false);
    settings.set_hits("|".into());

    // --- Kitaplık: iç içe klasör başlığı ve alt klasör düğmesi.
    app.set_page(Page::Library);
    let lib = ui.global::<LibraryState>();
    lib.set_in_folder(true);
    lib.set_folder_nested(true);
    lib.set_can_add_subfolder(true);
    lib.set_folder_name("Müzik › Rock".into());
    lib.set_status(1);
    lib.set_items(model(vec![
        CardItem {
            kind: "folder".into(),
            id: "3".into(),
            title: "90lar".into(),
            subtitle: "Klasör · 1 liste".into(),
            ..Default::default()
        },
        CardItem {
            kind: "local".into(),
            id: "11".into(),
            title: "Gece".into(),
            subtitle: "2 şarkı".into(),
            ..Default::default()
        },
    ]));
    snapshot(&ui, out, "kitaplik-alt-klasor", 1280);
    snapshot(&ui, out, "kitaplik-alt-klasor", 520);
}
