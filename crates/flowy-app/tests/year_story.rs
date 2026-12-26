//! Yılın özeti ve istatistik sayfasının kartları baştan sona: gerçek depo, denetleyici, kart iş
//! parçacığı ve arayüz; yalnız test platformu, hiçbir masaüstü penceresi açılmaz. Sonuçlar
//! uygulamadaki gibi olay döngüsüne postalanır. `FLOWY_RENDER_DIR` verilirse ekran görüntüleri
//! yazılır.
//!
//! Tek test: olay döngüsü vekili süreçte bir kez kurulabilir.
#![cfg(not(target_os = "android"))]

mod samples;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flowy_app::images::ImageLoader;
use flowy_app::pages::controller::{PagesCtl, with_pages};
use flowy_app::{
    AppState, AppWindow, CardSheet, Page, Phone, Settings, SettingsState, StatisticsState,
    StoreJob, StoryState, year_story,
};
use flowy_plugin_api::{ArtistRef, Thumbnail, Track};
use flowy_store::ListenEvent;
use flowy_store::Store;
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{
    EventLoopProxy, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
};
use slint::{ComponentHandle, EventLoopError, LogicalPosition, Model, PhysicalSize, Rgb8Pixel};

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

struct Rig {
    ui: AppWindow,
    window: Rc<MinimalSoftwareWindow>,
    queue: Queue,
    store: Store,
    jobs: crossbeam_channel::Receiver<StoreJob>,
}

impl Rig {
    fn turn(&self) {
        for job in self.jobs.try_iter() {
            job(&self.store);
        }
        let posted = std::mem::take(&mut *self.queue.lock().unwrap());
        for job in posted {
            job();
        }
        slint::platform::update_timers_and_animations();
        self.draw(false);
    }

    fn draw(&self, whole: bool) -> Vec<Rgb8Pixel> {
        let s = self.window.size();
        let mut px = vec![Rgb8Pixel::default(); (s.width * s.height) as usize];
        if whole {
            self.window.request_redraw();
        }
        self.window.draw_if_needed(|r| {
            r.render(&mut px, s.width as usize);
        });
        px
    }

    fn until(&self, what: &str, done: impl Fn(&Rig) -> bool) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(40) {
            self.turn();
            if done(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("zaman aşımı: {what}");
    }

    fn story(&self) -> StoryState<'_> {
        self.ui.global::<StoryState>()
    }

    /// `slide`. slayt ekranda mı.
    fn on(&self, slide: i32) -> bool {
        self.story().get_slide() == slide && self.story().get_items().row_count() > 0
    }

    fn resize(&self, w: u32, h: u32, scale: f32, phone: bool) {
        self.ui.global::<Phone>().set_enabled(phone);
        self.window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        self.window.set_size(PhysicalSize::new(w, h));
        for _ in 0..4 {
            self.turn();
        }
        self.ui.global::<Phone>().set_active(phone && w < h);
        for _ in 0..4 {
            self.turn();
        }
    }

    fn shot(&self, name: &str) {
        let Some(dir) = std::env::var_os("FLOWY_RENDER_DIR") else {
            return;
        };
        let s = self.window.size();
        let bytes = self
            .draw(true)
            .into_iter()
            .flat_map(|p| [p.r, p.g, p.b])
            .collect();
        let dir = std::path::PathBuf::from(dir).join("ekran");
        std::fs::create_dir_all(&dir).unwrap();
        image::RgbImage::from_raw(s.width, s.height, bytes)
            .unwrap()
            .save(dir.join(format!("{name}.png")))
            .unwrap();
    }

    fn buttons(&self, label: &str) -> Vec<ElementHandle> {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_role(AccessibleRole::Button)
            .match_accessible_label(label)
            .find_all()
    }

    fn press(&self, label: &str) {
        let found = self.buttons(label);
        let b = found.last().unwrap_or_else(|| panic!("düğme yok: {label}"));
        b.invoke_accessible_default_action();
        self.turn();
    }

    fn key(&self, key: Key) {
        let text: slint::SharedString = key.into();
        self.window
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.window
            .dispatch_event(WindowEvent::KeyReleased { text });
        self.turn();
    }

    fn pointer(&self, down: bool, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        self.window
            .dispatch_event(WindowEvent::PointerMoved { position });
        self.window.dispatch_event(if down {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        });
        self.turn();
    }

    fn sheet_ready(&self) -> bool {
        let c = self.ui.global::<CardSheet>();
        let shown = if c.get_preview_show_b() {
            c.get_preview_b()
        } else {
            c.get_preview_a()
        };
        c.get_open() && shown.size().width > 100
    }

    /// Açılan kartı bekler, başlığını denetler, görüntüsünü alır, kapatır.
    fn card(&self, title: &str, name: &str) {
        self.until(title, Rig::sheet_ready);
        let c = self.ui.global::<CardSheet>();
        assert_eq!(c.get_title(), title);
        assert_eq!(c.get_format(), 0, "{title}");
        let looks = c.get_looks();
        self.until("küçük resimler", |_| {
            looks.row_count() < 2 || looks.iter().all(|l| l.thumb.size().width > 0)
        });
        std::thread::sleep(Duration::from_millis(30));
        self.turn();
        self.shot(name);
        c.invoke_close();
        self.turn();
        assert!(!c.get_open());
    }
}

const MONTHS: [&str; 12] = [
    "cam", "vapur", "gol", "gol", "karpuz", "limon", "cam", "gol", "gol", "gol", "orman", "cam",
];

fn track(id: &str) -> Track {
    let i = samples::SONGS.iter().position(|s| s.0 == id).unwrap();
    let (_, title, artist, seconds) = samples::SONGS[i];
    Track {
        provider: "ytmusic".into(),
        id: id.into(),
        title: title.into(),
        artists: vec![ArtistRef {
            id: None,
            name: artist.into(),
        }],
        album: None,
        duration_ms: Some(seconds * 1000),
        thumbnails: vec![Thumbnail {
            url: format!("local-cover:{:032x}", i + 1),
            width: 512,
            height: 512,
        }],
        explicit: false,
        view_count: None,
    }
}

/// Bu yılın başından bugüne dinlemeler; bugün her durumda bir saatten fazla dinlenmiştir.
fn listen(store: &Store) {
    let s = samples::Samples::load();
    let days = s.days("orta");
    let offset = flowy_store::local_utc_offset_min();
    let now = flowy_store::unix_now_ms();
    let local = |ms: i64| flowy_store::format_local(ms, offset);
    let this_year = local(now)[..4].to_string();
    const DAY: i64 = 86_400_000;
    for back in 0..366_i64 {
        let at = now - back * DAY;
        let date = local(at);
        if date[..4] != this_year {
            break;
        }
        let index = days.today.saturating_sub(back as usize);
        let minutes = if back == 0 { 96 } else { days.minutes[index] };
        let month: usize = date[5..7].parse().unwrap();
        let songs = [MONTHS[month - 1], "cam", "karpuz", "limon", "gol"];
        for part in 0..minutes.div_ceil(4) {
            let track = track(songs[part as usize % songs.len()]);
            let started = at - i64::from(part) * 240_000;
            let ms = 60_000 * u64::from(4.min(minutes - part * 4));
            let ev = ListenEvent::from_track(
                &track,
                ms,
                started,
                flowy_store::EndedReason::Completed,
                offset,
            );
            store.record_listen(ev).unwrap();
            store.record_play(&track, started / 1000).unwrap();
        }
    }
    for id in ["cam", "gol"] {
        let wave = s.song(id, 1, 1).peaks;
        store
            .peaks_put("ytmusic", id, flowy_core::PEAKS_VERSION, &wave)
            .unwrap();
    }
}

#[test]
fn the_year_opens_from_statistics_and_every_card_is_shared() {
    let platform = TestPlatform::default();
    let (windows, queue) = (platform.windows.clone(), platform.queue.clone());
    slint::platform::set_platform(Box::new(platform)).unwrap();
    let ui = AppWindow::new().unwrap();
    slint::select_bundled_translation("tr").unwrap();
    ui.show().unwrap();
    let window = windows.borrow()[0].clone();
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));

    // Kapaklar yerel kapak klasöründen gelir: ağ kullanılmaz.
    let dir = tempfile::tempdir().unwrap();
    let covers = dir.path().join("kapak");
    std::fs::create_dir_all(&covers).unwrap();
    let sample = samples::Samples::load();
    for (i, s) in samples::SONGS.iter().enumerate() {
        let c = sample.picture(s.0).cover.unwrap();
        let img = image::RgbaImage::from_raw(c.width, c.height, c.rgba.clone()).unwrap();
        image::DynamicImage::from(img)
            .resize(512, 512, image::imageops::FilterType::Triangle)
            .to_rgb8()
            .save(covers.join(format!("{:032x}.jpg", i + 1)))
            .unwrap();
    }
    flowy_app::images::set_local_cover_dir(covers.clone());

    let store = Store::open_in_memory().unwrap();
    listen(&store);
    // Bir kez sorulan izin penceresi testin ortasında açılmasın.
    store.set(flowy_store::COUNTER_ASKED_KEY, &true).unwrap();
    flowy_app::bridge::Shell::install(&ui);
    ui.global::<AppState>().on_navigate(|page, id| {
        flowy_app::bridge::with_shell(|sh| sh.navigate(page, &id));
        with_pages(|p| p.route_changed());
    });
    let (tx, jobs) = crossbeam_channel::unbounded::<StoreJob>();
    let images = dir.path().join("gorsel").join("onbellek");
    PagesCtl::install(&ui, tx, images.clone(), 1 << 20, true);
    let (_loader, thumbs) = ImageLoader::spawn(images, 1 << 20, false, |_| {}, |_| {});
    with_pages(|p| p.set_thumbs(thumbs));
    let rig = Rig {
        ui,
        window,
        queue,
        store,
        jobs,
    };
    rig.resize(1280, 800, 1.0, false);
    flowy_app::images::set_local_cover_dir(covers);

    // Hareket kapalı: her slayt son hâliyle gelir, zamanlayıcı çalışmaz.
    let settings = rig.ui.global::<Settings>();
    settings.set_motion_level(0);
    let app = rig.ui.global::<AppState>();
    app.invoke_navigate(Page::Statistics, "".into());
    let stats = rig.ui.global::<StatisticsState>();
    rig.until("istatistikler", |_| stats.get_songs().row_count() > 0);
    rig.shot("masaustu-istatistik");
    rig.press("Yılın özeti (Wrapped)");
    assert!(rig.story().get_loading(), "düğme hazırlanırken bekler");
    rig.until("hikâye", |r| r.on(0));
    let story = rig.story();
    let count = story.get_count();
    assert!((5..=8).contains(&count), "{count} slayt");
    assert!(story.get_wide() && !story.get_auto_play() && !story.get_ticking());
    assert_eq!(story.get_progress(), 1.0);
    let still = rig.draw(true);
    rig.shot("masaustu-hikaye-1");
    std::thread::sleep(Duration::from_millis(80));
    rig.turn();
    assert!(rig.draw(true) == still, "hareket kapalıyken görüntü oynadı");
    assert!(
        rig.buttons("Önceki")
            .iter()
            .any(|b| b.accessible_enabled() == Some(false))
    );
    for i in 1..count {
        rig.key(Key::RightArrow);
        rig.until("sonraki slayt", |r| r.on(i));
        rig.shot(&format!("masaustu-hikaye-{}", i + 1));
        let text = story.get_spoken();
        assert!(!text.is_empty() && !text.contains('{'), "{text}");
    }
    assert!(story.get_last());
    rig.key(Key::RightArrow);
    assert_eq!(story.get_slide(), count - 1, "son slaytta kalır");
    rig.key(Key::LeftArrow);
    rig.until("önceki", |r| r.on(count - 2));
    rig.key(Key::RightArrow);
    rig.until("kapanış", |r| r.on(count - 1));

    // Yıl kartı: üç görünüm, son seçim hatırlanır, kapanınca hikâye sürer.
    rig.press("Paylaş");
    rig.card("Yıl kartı", "masaustu-yil-karti");
    assert_eq!(story.get_slide(), count - 1);
    rig.press("Baştan izle");
    rig.until("baştan", |r| r.on(0));
    rig.key(Key::Escape);
    assert_eq!(story.get_slide(), -1);
    assert_eq!(story.get_items().row_count(), 0, "kapaklar bellekte kalmaz");
    assert!(!year_story::is_open());

    // Başka sayfaya geçince kapanır; İstatistikler'e dönünce kendiliğinden açılmaz.
    rig.press("Yılın özeti (Wrapped)");
    rig.until("yeniden açılış", |r| r.on(0));
    app.invoke_navigate(Page::Home, "".into());
    assert!(!year_story::is_open());
    assert_eq!(story.get_slide(), -1);
    app.invoke_navigate(Page::Statistics, "".into());
    rig.until("istatistiklere dönüş", |_| {
        stats.get_message().is_empty() && stats.get_songs().row_count() > 0
    });
    assert_eq!(story.get_slide(), -1);

    // Sayfadaki öteki kartlar.
    for (range, title, name) in [
        (0, "Haftanı paylaş", "masaustu-hafta-karti"),
        (1, "Ayını paylaş", "masaustu-ay-karti"),
        (2, "Yıl kartı", "masaustu-yil-karti-dogrudan"),
    ] {
        stats.invoke_range_selected(range);
        rig.until("aralık", |_| {
            stats.get_message().is_empty() && stats.get_songs().row_count() > 0
        });
        rig.press("Kartını paylaş");
        rig.card(title, name);
    }
    rig.press("Listeyi kart olarak paylaş");
    rig.card("Listeyi paylaş", "masaustu-liste-karti");
    rig.press("Şarkıyı paylaş");
    rig.until("şarkı kartı", Rig::sheet_ready);
    assert!(
        !rig.buttons("Bağlantıyı kopyala").is_empty(),
        "şarkının bağlantısı kopyalanır"
    );
    rig.card("Şarkıyı paylaş", "masaustu-sarki-karti");
    stats.invoke_range_selected(3);
    rig.until("tüm zamanlar", |_| stats.get_message().is_empty());
    assert!(
        rig.buttons("Kartını paylaş").is_empty(),
        "tüm zamanların kartı yoktur"
    );

    // Tam hareket: slayt çizilir, sayı sayar, süre dolunca sıradaki gelir.
    settings.set_motion_level(2);
    rig.press("Yılın özeti (Wrapped)");
    rig.until("hareketli hikâye", |r| r.on(0));
    assert!(story.get_auto_play() && story.get_ticking() && story.get_drawing());
    let start = rig.draw(true);
    let numbers = |r: &Rig| {
        let items = r.story().get_items();
        let text = items.iter().find(|i| i.kind == 4 && i.size > 40.0);
        text.unwrap().text.to_string()
    };
    let counting = numbers(&rig);
    for _ in 0..30 {
        year_story::advance(&rig.ui, 100.0);
    }
    assert!(!story.get_drawing(), "çizim bitti");
    assert_ne!(counting, numbers(&rig), "sayı saymadı");
    assert!(rig.draw(true) != start);
    assert!(story.get_progress() > 0.4);
    // Durdurunca ne çubuk ne slayt ilerler.
    rig.press("Duraklat");
    assert!(story.get_paused() && !story.get_ticking());
    let held = story.get_progress();
    year_story::advance(&rig.ui, 100.0);
    assert_eq!(story.get_progress(), held);
    rig.press("Sürdür");
    for _ in 0..45 {
        year_story::advance(&rig.ui, 100.0);
    }
    rig.until("kendiliğinden ilerleme", |r| r.on(1));
    rig.key(Key::Escape);

    // Sade: slayt yerleşik gelir, yalnız kısa bir solma vardır; kendiliğinden ilerlemez.
    settings.set_motion_level(1);
    rig.press("Yılın özeti (Wrapped)");
    rig.until("sade hikâye", |r| r.on(0));
    assert!(!story.get_auto_play() && story.get_progress() == 1.0);
    assert!(!numbers(&rig).starts_with("0 "));
    year_story::advance(&rig.ui, 100.0);
    year_story::advance(&rig.ui, 100.0);
    assert!(story.get_veil() == 0.0 && !story.get_ticking());
    rig.key(Key::Escape);

    // Telefon: hikâye bütün ekranı kaplar; hafif çizim yolu hareketi kapatmaz.
    settings.set_light_mode(true);
    settings.set_motion_level(1);
    rig.ui.global::<SettingsState>().set_motion_level(2);
    // Testin koştuğu Windows'ta sistem animasyonları kapalı olabilir (GitHub makinesi).
    rig.ui.global::<SettingsState>().set_motion_system(false);
    stats.invoke_range_selected(2);
    rig.resize(1080, 2400, 2.75, true);
    rig.until("telefonda istatistik", |_| stats.get_message().is_empty());
    rig.shot("telefon-istatistik");
    rig.press("Yılın özeti");
    rig.until("telefonda hikâye", |r| r.on(0));
    assert!(!story.get_wide(), "telefon hikâyesi dar olmalı");
    assert!(story.get_auto_play(), "telefonda kendiliğinden ilerlemeli");
    let full = story.get_card_w() * story.get_k();
    assert!((full - 1080.0 / 2.75).abs() < 1.0, "tam genişlik: {full}");
    // Basılı tutmak durdurur, bırakınca slayt geçmez; dokunmak geçirir.
    rig.pointer(true, 300.0, 600.0);
    rig.until("basılı tutunca durur", |r| !r.story().get_ticking());
    rig.pointer(false, 300.0, 600.0);
    assert!(story.get_slide() == 0 && story.get_ticking());
    for i in 1..count {
        rig.pointer(true, 300.0, 600.0);
        rig.pointer(false, 300.0, 600.0);
        rig.until("dokununca sıradaki", |r| r.on(i));
    }
    rig.pointer(true, 40.0, 600.0);
    rig.pointer(false, 40.0, 600.0);
    rig.until("sola dokununca önceki", |r| r.on(count - 2));
    rig.ui.global::<SettingsState>().set_motion_level(0);
    story.invoke_restart();
    for i in 0..count {
        rig.until("telefon slaytı", |r| r.on(i));
        rig.shot(&format!("telefon-hikaye-{}", i + 1));
        rig.key(Key::RightArrow);
    }
    rig.press("Paylaş");
    rig.until("telefonda yıl kartı", Rig::sheet_ready);
    let sheet = rig.ui.global::<CardSheet>();
    for label in ["Paylaş", "Kaydet", "Metni kopyala"] {
        assert!(!rig.buttons(label).is_empty(), "telefon: {label}");
    }
    rig.shot("telefon-yil-karti");
    // Geri önce sayfayı, sonra hikâyeyi kapatır.
    rig.key(Key::Back);
    assert!(!sheet.get_open() && story.get_slide() == count - 1);
    rig.key(Key::Back);
    assert_eq!(story.get_slide(), -1);
    assert_eq!(app.get_page(), Page::Statistics);
    // Yatay telefonda iki sütun.
    rig.resize(2400, 1080, 2.75, true);
    rig.ui.global::<Phone>().set_landscape(true);
    stats.invoke_open_story();
    rig.until("yatay hikâye", |r| r.on(0));
    assert!(story.get_wide());
    rig.shot("telefon-yatay-hikaye");
    story.invoke_close();
}
