//! Söz kartı akışı baştan sona: satır seçimi, sayfa, görünüm ve biçim değişimi, kapanış. Çizim
//! gerçek kart iş parçacığındadır; sonuçlar uygulamadaki gibi olay döngüsüne postalanır.
//! `FLOWY_RENDER_DIR` verilirse telefon ve masaüstü sayfasının PNG'leri yazılır.
//!
//! Tek test: olay döngüsü vekili süreçte bir kez kurulabilir.
#![cfg(not(target_os = "android"))]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flowy_app::{
    AppState, AppWindow, CardSheet, LyricCard, NowPlayingView, NowState, Phone, Settings,
};
use i_slint_backend_testing::{AccessibleRole, ElementQuery};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{EventLoopProxy, Key, Platform, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, EventLoopError, Image, Model, ModelRc, PhysicalSize, Rgb8Pixel, Rgba8Pixel,
    SharedPixelBuffer, VecModel,
};

type Queue = Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>>;

struct Proxy(Queue);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        Ok(())
    }
    fn invoke_from_event_loop(
        &self,
        event: Box<dyn FnOnce() + Send>,
    ) -> Result<(), EventLoopError> {
        self.0.lock().unwrap().push(event);
        Ok(())
    }
}

#[derive(Default)]
struct TestPlatform {
    windows: Rc<RefCell<Vec<Rc<MinimalSoftwareWindow>>>>,
    queue: Queue,
}

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        self.windows.borrow_mut().push(window.clone());
        Ok(window)
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(self.queue.clone())))
    }
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

struct Rig {
    ui: AppWindow,
    window: Rc<MinimalSoftwareWindow>,
    queue: Queue,
}

impl Rig {
    fn turn(&self) {
        let jobs = std::mem::take(&mut *self.queue.lock().unwrap());
        for job in jobs {
            job();
        }
        slint::platform::update_timers_and_animations();
        let s = self.window.size();
        let mut px = vec![Rgb8Pixel::default(); (s.width * s.height) as usize];
        self.window.draw_if_needed(|r| {
            r.render(&mut px, s.width as usize);
        });
    }

    fn until(&self, what: &str, done: impl Fn(&CardSheet) -> bool) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(20) {
            self.turn();
            if done(&self.ui.global::<CardSheet>()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("zaman aşımı: {what}");
    }

    fn shown(c: &CardSheet) -> Image {
        if c.get_preview_show_b() {
            c.get_preview_b()
        } else {
            c.get_preview_a()
        }
    }

    /// Önizleme ekrandaki piksel boyunda mı (eski boydan kalan görüntü değil).
    fn sharp(&self, c: &CardSheet) -> bool {
        let card = ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label("Kart önizlemesi")
            .find_first();
        card.is_some_and(|h| (h.size().width - Self::shown(c).size().width as f32).abs() <= 1.0)
    }

    fn resize(&self, w: u32, h: u32, phone: bool) {
        self.ui.global::<Phone>().set_enabled(phone);
        self.ui.global::<Phone>().set_active(phone);
        self.window.set_size(PhysicalSize::new(w, h));
        for _ in 0..4 {
            self.turn();
        }
    }

    fn shot(&self, name: &str) {
        let Some(dir) = std::env::var_os("FLOWY_RENDER_DIR") else {
            return;
        };
        let s = self.window.size();
        let mut px = vec![Rgb8Pixel::default(); (s.width * s.height) as usize];
        self.window.request_redraw();
        self.window.draw_if_needed(|r| {
            r.render(&mut px, s.width as usize);
        });
        let bytes = px.into_iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        let dir = std::path::PathBuf::from(dir).join("sayfa");
        std::fs::create_dir_all(&dir).unwrap();
        image::RgbImage::from_raw(s.width, s.height, bytes)
            .unwrap()
            .save(dir.join(format!("{name}.png")))
            .unwrap();
    }

    fn has(&self, label: &str) -> bool {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_role(AccessibleRole::Button)
            .match_accessible_label(label)
            .find_first()
            .is_some()
    }
}

fn cover() -> Image {
    let file = std::env::var_os("FLOWY_KAPAK_DIR")
        .and_then(|d| image::open(std::path::PathBuf::from(d).join("cam.jpg")).ok());
    let img = file.map_or_else(
        || {
            image::RgbaImage::from_fn(300, 300, |x, _| {
                if x < 120 {
                    image::Rgba([20, 60, 70, 255])
                } else {
                    image::Rgba([200, 90, 40, 255])
                }
            })
        },
        |i| i.to_rgba8(),
    );
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        img.as_raw(),
        img.width(),
        img.height(),
    ))
}

#[test]
fn a_lyric_card_is_picked_previewed_and_closed() {
    let platform = TestPlatform::default();
    let (windows, queue) = (platform.windows.clone(), platform.queue.clone());
    slint::platform::set_platform(Box::new(platform)).unwrap();
    let ui = AppWindow::new().unwrap();
    slint::select_bundled_translation("tr").unwrap();
    ui.global::<Settings>().set_motion_level(0);
    ui.show().unwrap();
    let window = windows.borrow()[0].clone();
    let rig = Rig { ui, window, queue };
    rig.resize(1280, 800, false);

    let store = flowy_store::Store::open_in_memory().unwrap();
    let (tx, jobs) = crossbeam_channel::unbounded::<flowy_app::StoreJob>();
    store
        .set("ui.card_choices", &serde_json::json!({ "lyrics": [2, 1] }))
        .unwrap();
    flowy_app::lyric_card::install(&rig.ui);
    flowy_app::card_sheet::install(&rig.ui, &tx);
    for job in jobs.try_iter() {
        job(&store);
    }
    rig.turn();

    let app = rig.ui.global::<AppState>();
    app.set_now(NowPlayingView {
        has_track: true,
        track_key: "test:cam".into(),
        title: "Cam Kenarı".into(),
        artist: "Mor Liman".into(),
        duration_ms: 222_000,
        ..Default::default()
    });
    let now = rig.ui.global::<NowState>();
    now.set_art(cover());
    now.set_has_art(true);
    now.set_lyrics_kind(1);
    now.set_lines(model(vec![
        "Rüzgâr kapıyı yokluyor".into(),
        "Işığı açık bırak".into(),
        "Belki bu gece dönerim".into(),
        "Belki yol uzar, sen uyursun".into(),
    ]));
    now.set_line_times(model(vec![50_000, 60_000, 66_000, 71_000]));

    // Seçim: üç satır, sonra kart.
    let pick = rig.ui.global::<LyricCard>();
    pick.invoke_begin();
    assert!(pick.get_selecting());
    pick.invoke_make();
    let sheet = rig.ui.global::<CardSheet>();
    assert!(!sheet.get_open(), "satır seçilmeden kart açılmaz");
    for i in [1, 2, 3] {
        pick.invoke_toggle(i);
    }
    assert_eq!(pick.get_count(), 3);
    pick.invoke_make();
    assert!(sheet.get_open());
    // Son seçim hatırlanır: Gece, Hikâye.
    assert_eq!((sheet.get_look(), sheet.get_format()), (2, 1));
    rig.until("önizleme", |c| Rig::shown(c).size().width > 0);
    let size = Rig::shown(&sheet).size();
    assert!(size.width > 200 && (size.height as f32 / size.width as f32 - 16.0 / 9.0).abs() < 0.02);
    rig.until("küçük resimler", |c| {
        c.get_looks().iter().all(|l| l.thumb.size().width > 0)
    });
    assert_eq!(sheet.get_looks().row_count(), 3);
    for label in ["Kaydet", "Görüntüyü kopyala", "Metni kopyala", "Kapat"] {
        assert!(rig.has(label), "masaüstü: {label}");
    }
    assert!(!rig.has("Paylaş"));
    rig.shot("masaustu-gece-9x16");

    // Biçim ve görünüm değişince yeni kart çizilir, seçim kaydedilir.
    sheet.invoke_choose_format(0);
    sheet.invoke_choose_look(0);
    rig.until("4:5", |c| {
        let s = Rig::shown(c).size();
        (s.height as f32 / s.width as f32 - 1.25).abs() < 0.02
    });
    rig.shot("masaustu-kapak-4x5");
    for job in jobs.try_iter() {
        job(&store);
    }
    assert_eq!(
        store.get::<serde_json::Value>("ui.card_choices"),
        Some(serde_json::json!({ "lyrics": [0, 0] }))
    );

    // Alçak ve dar pencerelerde eylemler görünür kalır.
    let button_bottom = |label: &str| {
        let h = ElementQuery::from_root(&rig.ui)
            .match_descendants()
            .match_accessible_role(AccessibleRole::Button)
            .match_accessible_label(label)
            .find_first()
            .unwrap();
        (
            h.absolute_position().y,
            h.absolute_position().y + h.size().height,
        )
    };
    for (w, h, phone) in [
        (900, 420, false),
        (390, 844, true),
        (360, 620, true),
        (412, 915, true),
    ] {
        rig.resize(w, h, phone);
        rig.until("yeni boyda önizleme", |c| rig.sharp(c));
        let main = if phone { "Paylaş" } else { "Kaydet" };
        for label in [main, "Metni kopyala"] {
            let (top, bottom) = button_bottom(label);
            assert!(
                top >= 0.0 && bottom <= h as f32,
                "{w}x{h} {label}: {top}..{bottom}"
            );
        }
        std::thread::sleep(Duration::from_millis(60));
        rig.turn();
        rig.shot(&format!(
            "{}-{w}x{h}",
            if phone { "telefon" } else { "alcak" }
        ));
    }
    rig.resize(390, 844, true);
    sheet.invoke_choose_look(1);
    sheet.invoke_choose_format(1);
    rig.until("hikâye", |c| {
        let s = Rig::shown(c).size();
        (s.height as f32 / s.width as f32 - 16.0 / 9.0).abs() < 0.02
    });
    rig.shot("telefon-soz-9x16");

    // Geri tuşu yalnız kartı kapatır; seçim durur.
    rig.window
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    rig.window.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Back.into(),
    });
    rig.turn();
    assert!(!sheet.get_open());
    assert!(pick.get_selecting());
    assert_eq!(
        Rig::shown(&sheet).size().width,
        0,
        "görüntü bellekte kalmaz"
    );

    // Kapağı da dalgası da olmayan şarkıda "Kapak" görünümü sunulmaz.
    pick.invoke_cancel();
    now.set_has_art(false);
    pick.invoke_begin();
    pick.invoke_toggle(1);
    pick.invoke_make();
    let ids: Vec<i32> = sheet.get_looks().iter().map(|l| l.id).collect();
    assert_eq!(ids, [1, 2]);
    rig.until("kapaksız önizleme", |c| Rig::shown(c).size().width > 0);
    rig.shot("telefon-kapaksiz");

    // Dalga kart açıkken gelir: kart, küçük resimler ve görünümler kendiliğinden yenilenir.
    let before = Rig::shown(&sheet).to_rgba8().unwrap();
    flowy_app::lyric_card::on_peaks(&rig.ui, "test:baska", &[200; 400]);
    rig.turn();
    assert_eq!(sheet.get_looks().row_count(), 2, "başka şarkının dalgası");
    let wave: Vec<u8> = (0..400).map(|i| (60 + i % 190) as u8).collect();
    flowy_app::lyric_card::on_peaks(&rig.ui, "test:cam", &wave);
    let ids: Vec<i32> = sheet.get_looks().iter().map(|l| l.id).collect();
    assert_eq!(ids, [0, 1, 2]);
    assert_eq!(sheet.get_look(), 1, "seçili görünüm değişmez");
    rig.until("dalgalı önizleme", |c| {
        let img = Rig::shown(c).to_rgba8();
        img.is_some_and(|i| i.as_bytes() != before.as_bytes())
            && c.get_looks().iter().all(|l| l.thumb.size().width > 0)
    });
    rig.shot("telefon-dalga-sonradan");
    sheet.invoke_close();
}
