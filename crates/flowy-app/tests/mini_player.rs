//! Mini oynatıcı: başsız çizim ve davranış. Hiçbir masaüstü penceresi açılmaz, gerçek kullanıcı
//! verisi okunmaz. Durum, uygulamadaki gibi çekirdek olaylarıyla verilir.
//!
//! `FLOWY_RENDER_DIR` verilirse her sahnenin PNG'si oraya yazılır; `FLOWY_KAPAK_DIR` verilirse
//! örnek kapaklar (`<ad>.jpg`) ve dalgalar (`dalga.txt`) oradan okunur, yoksa burada üretilir.
#![cfg(not(target_os = "android"))]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use flowy_app::{AppState, AppWindow, MiniPlayer, NowPlayingView, Pages, Settings, mini_player};
use flowy_audio::PlaybackState;
use flowy_core::{CoreEvent, NowPlaying, RepeatMode, track_key};
use flowy_plugin_api::{Thumbnail, Track};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, PhysicalSize, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer,
    SharedString,
};

#[derive(Default)]
struct TestPlatform {
    windows: Rc<RefCell<Vec<Rc<MinimalSoftwareWindow>>>>,
}

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        self.windows.borrow_mut().push(window.clone());
        Ok(window)
    }
}

const SIZES: [(u32, u32); 3] = [(320, 56), (344, 104), (280, 336)];

/// Örnek şarkılar (uydurma): anahtar, ad, sanatçı, süre (sn).
const SONGS: &[(&str, &str, &str, u64)] = &[
    ("cam", "Cam Kenarı", "Mor Liman", 222),
    ("kagit", "Beyaz Sayfa", "Kâğıt Evler", 187),
    ("kuyu", "Dipte Işık", "Sarnıç", 301),
    ("beton", "Boş Kat", "Dördüncü Blok", 244),
    ("karpuz", "Ağustos", "Çekirdek Çetesi", 174),
    ("vapur", "Son Vapur", "Kıyı Notaları", 259),
    ("limon", "Limon Ağacı", "Aşure Kuşları", 203),
    ("tarla", "Uzak Tarla", "Yarım Ay Kulübü", 276),
    ("merdiven", "Yedi Basamak", "Bulut Atölyesi", 231),
    ("orman", "Ağaçların Arkası", "Telgraf Hattı", 318),
    ("gol", "İki Balık", "Göl Saati", 248),
    ("yok", "Adsız Kayıt", "Bilinmeyen sanatçı", 214),
    (
        "uz",
        "Donnerstagnachmittagsregen über der alten Brücke",
        "Уличные музыканты старого города и друзья",
        3912,
    ),
];

fn song(id: &str) -> Track {
    let (_, title, artist, secs) = *SONGS.iter().find(|s| s.0 == id).unwrap();
    Track {
        provider: "test".into(),
        id: id.into(),
        title: title.into(),
        artists: vec![flowy_plugin_api::ArtistRef {
            id: None,
            name: artist.into(),
        }],
        album: None,
        duration_ms: Some(secs * 1000),
        thumbnails: if id == "yok" {
            Vec::new()
        } else {
            vec![Thumbnail {
                url: format!("https://ornek.invalid/{id}.jpg"),
                width: 544,
                height: 544,
            }]
        },
        explicit: false,
        view_count: None,
    }
}

fn cover(id: &str) -> SharedPixelBuffer<Rgba8Pixel> {
    let file = std::env::var("FLOWY_KAPAK_DIR").ok().and_then(|d| {
        // Uzun adlı örnek orman kapağını kullanır (tasarımdaki sahne gibi).
        let name = if id == "uz" { "orman" } else { id };
        image::open(std::path::Path::new(&d).join(format!("{name}.jpg"))).ok()
    });
    let img = file.map_or_else(
        || {
            let hue = id.bytes().map(u32::from).sum::<u32>();
            image::RgbaImage::from_fn(200, 200, |x, y| {
                let sun = (x as i32 - 130).pow(2) + (y as i32 - 70).pow(2) < 1800;
                if sun {
                    image::Rgba([240, 200, (hue % 160) as u8, 255])
                } else {
                    image::Rgba([
                        (hue * 7 % 200) as u8,
                        (y / 2) as u8,
                        (hue * 13 % 220) as u8,
                        255,
                    ])
                }
            })
        },
        |i| i.to_rgba8(),
    );
    SharedPixelBuffer::clone_from_slice(img.as_raw(), img.width(), img.height())
}

fn peaks(id: &str) -> Arc<Vec<u8>> {
    let file = std::env::var("FLOWY_KAPAK_DIR")
        .ok()
        .and_then(|d| std::fs::read_to_string(std::path::Path::new(&d).join("dalga.txt")).ok());
    let from_file = file.and_then(|s| {
        let line = s
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{id} ")).map(str::to_string))?;
        Some(line.split(',').filter_map(|v| v.parse().ok()).collect())
    });
    Arc::new(from_file.unwrap_or_else(|| {
        (0..400)
            .map(|i| (60.0 + 190.0 * (i as f32 * 0.21).sin().abs()) as u8)
            .collect()
    }))
}

struct Rig {
    main: AppWindow,
    mini: Rc<MinimalSoftwareWindow>,
    calls: Rc<RefCell<Vec<String>>>,
    jobs: crossbeam_channel::Receiver<flowy_app::StoreJob>,
    store: flowy_store::Store,
    size: Cell<usize>,
    scale: Cell<f32>,
}

fn wait(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
    slint::platform::update_timers_and_animations();
}

/// Sıfır gecikmeli işler (eşitleme, menü) ve ardışık `changed` işleyicileri.
fn settle() {
    for _ in 0..4 {
        wait(2);
    }
}

impl Rig {
    fn new() -> Rig {
        let platform = TestPlatform::default();
        let windows = platform.windows.clone();
        slint::platform::set_platform(Box::new(platform)).unwrap();
        let main = AppWindow::new().unwrap();
        slint::select_bundled_translation("tr").unwrap();
        main.show().unwrap();
        let g = main.global::<Settings>();
        g.set_motion_level(0);
        let store = flowy_store::Store::open_in_memory().unwrap();
        let (tx, jobs) = crossbeam_channel::unbounded();
        mini_player::install(&main, &store, tx);
        let calls: Rc<RefCell<Vec<String>>> = Rc::default();
        let a = main.global::<AppState>();
        let log = calls.clone();
        a.on_toggle_like(move || log.borrow_mut().push("beğen".into()));
        let log = calls.clone();
        a.on_seek(move |ms| log.borrow_mut().push(format!("sar {ms}")));
        let (log, weak) = (calls.clone(), main.as_weak());
        a.on_commit_volume(move |v| {
            weak.unwrap().global::<AppState>().set_volume(v);
            log.borrow_mut()
                .push(format!("ses {}", (v * 100.0).round()));
        });
        a.set_volume(0.62);
        a.invoke_toggle_mini();
        assert!(mini_player::is_open() && a.get_mini_open());
        let mini = windows.borrow()[1].clone();
        let rig = Rig {
            main,
            mini,
            calls,
            jobs,
            store,
            size: Cell::new(1),
            scale: Cell::new(1.0),
        };
        rig.fit();
        settle();
        rig
    }

    fn ui(&self) -> MiniPlayer {
        mini_player::ui_for_test().unwrap()
    }

    /// Pencereyi o boyun ölçüsüne getirir (gerçek pencerede bunu Windows katmanı yapar).
    fn fit(&self) {
        let (w, h) = SIZES[self.size.get()];
        let s = self.scale.get();
        self.mini
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: s });
        self.mini.set_size(PhysicalSize::new(
            (w as f32 * s).round() as u32,
            (h as f32 * s).round() as u32,
        ));
    }

    fn resize_to(&self, size: usize) {
        while self.size.get() != size {
            self.ui().invoke_next_size();
            self.size.set((self.size.get() + 1) % 3);
            settle();
        }
        self.fit();
        settle();
    }

    fn event(&self, ev: CoreEvent) {
        mini_player::core_event(&ev);
        settle();
    }

    fn state(&self, id: &str, state: PlaybackState, liked: bool) {
        let track = (!id.is_empty()).then(|| song(id));
        let a = self.main.global::<AppState>();
        a.set_now(
            track
                .as_ref()
                .map_or_else(NowPlayingView::default, |t| NowPlayingView {
                    has_track: true,
                    title: t.title.as_str().into(),
                    artist: t.artist_line().into(),
                    liked,
                    ..Default::default()
                }),
        );
        self.event(CoreEvent::NowPlaying(NowPlaying {
            track,
            state,
            repeat: RepeatMode::Off,
            shuffle: false,
            volume: 0.62,
            liked,
            private_session: false,
            source: None,
            recommended: false,
            smart: false,
            smart_status: Default::default(),
        }));
    }

    /// Çalan şarkı: kapağı, dalgası ve %31 konumu hazır.
    fn play(&self, id: &str) {
        self.state(id, PlaybackState::Playing, true);
        let key = track_key(&song(id));
        if id != "yok" {
            mini_player::on_cover(&key, Some(&cover(id)));
        }
        mini_player::on_peaks(key, peaks(id));
        self.at(id, 0.31);
    }

    fn at(&self, id: &str, progress: f64) {
        let total = song(id).duration_ms.unwrap();
        self.event(CoreEvent::Position {
            ms: (total as f64 * progress) as u64,
            duration_ms: Some(total),
        });
    }

    fn lyric(&self, text: Option<&str>) {
        mini_player::reset_lyric();
        if let Some(t) = text {
            mini_player::on_lyric(1, || Some(t.to_string()));
        }
        settle();
    }

    fn pointer(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        self.mini
            .dispatch_event(WindowEvent::PointerMoved { position });
        settle();
    }

    fn leave(&self) {
        self.mini.dispatch_event(WindowEvent::PointerExited);
        wait(420);
        settle();
    }

    fn click(&self, x: f32, y: f32) {
        self.pointer(x, y);
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        self.mini
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        self.mini
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        settle();
    }

    fn key(&self, text: impl Into<SharedString>) {
        let text = text.into();
        self.mini
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.mini.dispatch_event(WindowEvent::KeyReleased { text });
        settle();
    }

    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.borrow_mut())
    }

    /// Çizilecek bir şey varsa çizer ve `true` döner.
    fn draw(&self) -> bool {
        let s = self.mini.size();
        let mut px = vec![Rgb8Pixel::default(); (s.width * s.height) as usize];
        self.mini.draw_if_needed(|r| {
            r.render(&mut px, s.width as usize);
        })
    }

    fn shot(&self, name: &str) -> image::RgbImage {
        let s = self.mini.size();
        let mut px = vec![Rgb8Pixel::default(); (s.width * s.height) as usize];
        settle();
        self.mini.request_redraw();
        assert!(self.mini.draw_if_needed(|r| {
            r.render(&mut px, s.width as usize);
        }));
        let bytes = px.into_iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        let img = image::RgbImage::from_raw(s.width, s.height, bytes).unwrap();
        if let Ok(dir) = std::env::var("FLOWY_RENDER_DIR") {
            let path = std::path::Path::new(&dir).join(format!("{name}.png"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            img.save(path).unwrap();
        }
        img
    }

    fn labels(&self, role: AccessibleRole) -> Vec<(String, ElementHandle)> {
        let ui = self.ui();
        ElementQuery::from_root(&ui)
            .match_descendants()
            .match_accessible_role(role)
            .find_all()
            .into_iter()
            .map(|h| (h.accessible_label().unwrap_or_default().to_string(), h))
            .collect()
    }
}

fn differs(a: &image::RgbImage, b: &image::RgbImage) -> bool {
    a.dimensions() != b.dimensions() || a.as_raw() != b.as_raw()
}

const NAMES: [&str; 3] = ["serit", "normal", "buyuk"];
const LYRIC: &str = "Belki bu gece dönerim";

/// Tasarım sahneleri: üç boyun her durumu, kapaklar, ölçekler.
#[test]
fn every_state_is_drawn_in_every_size() {
    let rig = Rig::new();
    let pages = rig.main.global::<Pages>();
    let g = rig.main.global::<Settings>();
    for (i, size) in NAMES.iter().enumerate() {
        rig.resize_to(i);
        let (w, h) = SIZES[i];
        let shot = |state: &str| {
            let img = rig.shot(&format!("{size}-{state}"));
            assert_eq!(img.dimensions(), (w, h));
            img
        };
        // Bir denetim noktası: sonraki düğmesinin ortası.
        let (nx, ny) = [(168.0, 15.0), (256.0, 61.0), (180.0, 309.0)][i];
        let (cx, cy) = [(302.0, 15.0), (322.0, 19.0), (252.0, 263.0)][i];
        let (vx, vy) = [(198.0, 15.0), (322.0, 61.0), (252.0, 309.0)][i];

        rig.play("cam");
        rig.lyric(Some(LYRIC));
        let rest = shot("durgun");
        // Kapağın boş bir yeri: denetimler görünür, düğme işaretli değildir.
        let (ex, ey) = [(6.0, 50.0), (50.0, 80.0), (100.0, 120.0)][i];
        rig.pointer(ex, ey);
        let over = shot("ustunde");
        assert!(differs(&rest, &over), "{size}: denetimler görünmedi");
        // Hiçbir düğme kapağa binmez (büyük boyda dalganın üstüne kadar bakılır).
        let (cover_w, cover_h) = [(56, 56), (104, 104), (280, 204)][i];
        assert!(
            (0..cover_h)
                .all(|y| (0..cover_w).all(|x| rest.get_pixel(x, y) == over.get_pixel(x, y))),
            "{size}: denetimler kapağı örttü"
        );
        rig.pointer(nx, ny);
        wait(320);
        shot("ipucu");
        rig.pointer(cx, cy);
        wait(20);
        shot("kapat-isaretli");
        rig.click(vx, vy);
        rig.pointer(ex, ey);
        shot("ses");
        wait(2050);
        rig.leave();
        assert!(
            !differs(&rest, &shot("durgun")),
            "{size}: durgun hâle dönmedi"
        );

        // Çalan yok.
        rig.state("", PlaybackState::Stopped, false);
        shot("bos");
        rig.pointer(ex, ey);
        shot("bos-ustunde");
        rig.leave();

        rig.play("cam");
        rig.state("cam", PlaybackState::Paused, true);
        shot("durdu");
        rig.play("gol");
        rig.lyric(None);
        shot("sozsuz");
        rig.play("uz");
        shot("uzun-ad");
        rig.play("merdiven");
        rig.lyric(Some(
            "Sokak lambaları tek tek sönerken senin mahallenden geçtim yine",
        ));
        shot("uzun-soz");
        rig.state("vapur", PlaybackState::Playing, true);
        mini_player::on_cover(&track_key(&song("vapur")), Some(&cover("vapur")));
        shot("yukleniyor");

        rig.play("tarla");
        pages.set_offline(true);
        rig.event(CoreEvent::OfflineChanged(true));
        shot("cevrimdisi");
        rig.state("tarla", PlaybackState::Paused, true);
        shot("cevrimdisi-dur");
        pages.set_offline(false);
        rig.event(CoreEvent::OfflineChanged(false));

        rig.play("yok");
        rig.lyric(Some(LYRIC));
        shot("kapaksiz");
        mini_player::on_peaks(track_key(&song("yok")), Arc::new(Vec::new()));
        rig.at("yok", 0.31);
        shot("kapaksiz-dalgasiz");
        rig.play("karpuz");
        rig.lyric(Some(LYRIC));
        mini_player::on_peaks(track_key(&song("karpuz")), Arc::new(Vec::new()));
        rig.at("karpuz", 0.31);
        shot("dalgasiz");

        for light in [false, true] {
            g.set_light_theme(light);
            let theme = if light { "acik" } else { "koyu" };
            for id in ["kagit", "kuyu", "beton", "karpuz", "limon"] {
                rig.play(id);
                rig.lyric(Some(LYRIC));
                rig.leave();
                shot(&format!("{theme}-{id}"));
                rig.pointer(ex, ey);
                shot(&format!("{theme}-{id}-ustunde"));
                rig.leave();
            }
        }
        g.set_light_theme(false);

        rig.play("cam");
        rig.lyric(Some(LYRIC));
        for scale in [1.25, 1.5, 2.0] {
            rig.scale.set(scale);
            rig.fit();
            mini_player::queue_sync();
            settle();
            let img = rig.shot(&format!("{size}-olcek-{}", (scale * 100.0) as u32));
            assert_eq!(img.width(), (w as f32 * scale) as u32);
        }
        rig.scale.set(1.0);
        rig.fit();
        mini_player::queue_sync();
        settle();

        // Klavye odağı: Sekme sırası Beğen, Önceki, Çal.
        for _ in 0..3 {
            rig.key(Key::Tab);
        }
        shot("odak");
        // Odak kalkınca durgun hâle döner.
        rig.mini
            .dispatch_event(WindowEvent::WindowActiveChanged(false));
        rig.leave();
        rig.mini
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        rig.ui().invoke_release_keys();
        rig.leave();
    }
}

#[test]
fn a_resting_player_draws_only_when_a_bar_or_a_second_changes() {
    let rig = Rig::new();
    rig.play("cam");
    rig.lyric(Some(LYRIC));
    while rig.draw() {
        wait(20);
    }
    // Söz görünürken: saniyede on konum olayı gelir, yalnız çubuk sınırı geçilince çizilir.
    let total = song("cam").duration_ms.unwrap();
    let mut draws = 0;
    let start = total * 40 / 100;
    for tick in 0..200u64 {
        mini_player::core_event(&CoreEvent::Position {
            ms: start + tick * 100,
            duration_ms: Some(total),
        });
        slint::platform::update_timers_and_animations();
        draws += u32::from(rig.draw());
    }
    // 20 saniye, çubuk başına 222/72 = 3,1 saniye.
    assert!((6..=8).contains(&draws), "söz görünürken {draws} çizim");

    // Zaman görünürken: saniyede bir.
    rig.lyric(None);
    while rig.draw() {
        wait(20);
    }
    let mut draws = 0;
    for tick in 0..200u64 {
        mini_player::core_event(&CoreEvent::Position {
            ms: start + tick * 100,
            duration_ms: Some(total),
        });
        slint::platform::update_timers_and_animations();
        draws += u32::from(rig.draw());
    }
    assert!((20..=27).contains(&draws), "zaman görünürken {draws} çizim");

    // Duraklatılmış: ayar yoklaması dahil hiçbir şey çizilmez.
    rig.state("cam", PlaybackState::Paused, true);
    while rig.draw() {
        wait(20);
    }
    for _ in 0..5 {
        wait(260);
        assert!(!rig.draw(), "duraklatılmışken çizildi");
    }

    // Gizliyken olaylar hiçbir şey çizdirmez; açılınca güncel durum gelir.
    rig.main.global::<AppState>().invoke_toggle_mini();
    assert!(!mini_player::is_open());
    for tick in 0..20u64 {
        rig.event(CoreEvent::Position {
            ms: tick * 1000,
            duration_ms: Some(total),
        });
        assert!(!rig.draw(), "gizliyken çizildi");
    }
    rig.state("gol", PlaybackState::Playing, false);
    rig.at("gol", 0.5);
    rig.main.global::<AppState>().invoke_toggle_mini();
    settle();
    let ui = rig.ui();
    assert_eq!(ui.get_track_title(), "İki Balık");
    assert!(!ui.get_liked() && ui.get_is_playing());
    assert_eq!(ui.get_slot_text(), "2:04 / 4:08");
}

#[test]
fn the_wave_seeks_and_the_controls_follow_the_app() {
    let rig = Rig::new();
    rig.play("cam");
    rig.calls();
    // Dalganın ortası (x 116, genişlik 216).
    rig.pointer(116.0 + 108.0, 90.0);
    assert_eq!(rig.ui().get_pointer_text(), "1:51 / 3:42");
    rig.click(116.0 + 108.0, 90.0);
    assert_eq!(rig.calls(), ["sar 111000"]);
    assert_eq!(rig.ui().get_position_text(), "1:51 / 3:42");
    // Sürükleme: yalnız bırakınca sarar, dışarı taşan imleç uçta kalır.
    let button = PointerEventButton::Left;
    let at = |x: f32| LogicalPosition::new(x, 90.0);
    rig.mini.dispatch_event(WindowEvent::PointerPressed {
        position: at(150.0),
        button,
    });
    rig.pointer(260.0, 90.0);
    rig.pointer(500.0, 90.0);
    assert!(rig.calls().is_empty());
    rig.mini.dispatch_event(WindowEvent::PointerReleased {
        position: at(500.0),
        button,
    });
    settle();
    assert_eq!(rig.calls(), ["sar 222000"]);

    // Beğeni ana penceredeki kalple aynı geri çağrıya gider.
    rig.click(126.0, 61.0);
    assert_eq!(rig.calls(), ["beğen"]);
    // Tekerlek her yerde sesi %5 adımla değiştirir.
    for delta_y in [120.0, -120.0] {
        rig.mini.dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(200.0, 20.0),
            delta_x: 0.0,
            delta_y,
        });
    }
    settle();
    assert_eq!(rig.calls(), ["ses 65", "ses 60"]);
}

#[test]
fn it_is_fully_usable_with_the_keyboard_and_a_screen_reader() {
    let rig = Rig::new();
    rig.play("cam");
    rig.calls();
    let names: Vec<String> = rig
        .labels(AccessibleRole::Button)
        .into_iter()
        .map(|(l, _)| l)
        .collect();
    for want in [
        "Beğeniyi kaldır",
        "Önceki",
        "Duraklat",
        "Sonraki",
        "Ses, %62",
        "Flowy'yi aç",
        "Büyük boya geç",
        "Kapat",
    ] {
        assert!(names.iter().any(|n| n == want), "{want} yok: {names:?}");
    }
    let sliders = rig.labels(AccessibleRole::Slider);
    let (_, wave) = sliders.iter().find(|(l, _)| l == "Şarkı konumu").unwrap();
    assert_eq!(wave.accessible_value().unwrap(), "1:08 / 3:42");
    wave.invoke_accessible_increment_action();
    settle();
    assert_eq!(rig.calls(), ["sar 73820"]);

    rig.mini
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    // Ok tuşları ses, Esc ses ayarını kapatır.
    rig.key(Key::UpArrow);
    rig.key(Key::DownArrow);
    assert_eq!(rig.calls(), ["ses 65", "ses 60"]);
    rig.key(Key::Escape);
    // Beğen ilk duraktır, Enter çalıştırır.
    rig.key(Key::Tab);
    rig.key(Key::Return);
    assert_eq!(rig.calls(), ["beğen"]);
    // Dalga altıncı durak: ok tuşları 5 saniye sarar.
    for _ in 0..5 {
        rig.key(Key::Tab);
    }
    rig.key(Key::LeftArrow);
    assert_eq!(rig.calls(), ["sar 68820"]);
    // Boyut sekizinci duraktır.
    rig.key(Key::Tab);
    rig.key(Key::Tab);
    rig.key(Key::Return);
    assert_eq!(rig.ui().get_size(), 2);
    for job in rig.jobs.try_iter() {
        job(&rig.store);
    }
    assert_eq!(rig.store.get::<i32>("ui.mini_size"), Some(2));
}

#[test]
fn a_new_song_changes_in_steps_and_never_shows_a_wrong_cover() {
    let rig = Rig::new();
    rig.play("cam");
    rig.main.global::<Settings>().set_motion_level(2);
    mini_player::queue_sync();
    settle();
    let ui = rig.ui();
    assert!(ui.get_lively());
    // Kapağı geciken şarkı: önce dalga iner ve yazı solar, eski ad durur.
    rig.state("vapur", PlaybackState::Playing, false);
    assert!(!ui.get_wave_up() && !ui.get_text_shown());
    assert_eq!(ui.get_track_title(), "Cam Kenarı");
    wait(130);
    assert_eq!(ui.get_track_title(), "Son Vapur");
    let old = ui.get_colors().ground;
    wait(70);
    assert!(ui.get_text_shown());
    wait(130);
    assert!(ui.get_wave_up());
    assert!(ui.get_loading() && ui.get_has_cover());
    // Kapak gelince renk de onunla değişir.
    mini_player::on_cover(&track_key(&song("vapur")), Some(&cover("vapur")));
    settle();
    assert!(ui.get_colors().ground != old);
    rig.at("vapur", 0.1);
    assert!(!ui.get_loading());

    // Kapağı hiç gelmeyen şarkı: kısa bir süre sonra kapaksız görünüm.
    rig.state("limon", PlaybackState::Playing, false);
    wait(130);
    wait(70);
    wait(130);
    settle();
    assert!(ui.get_has_cover());
    wait(720);
    settle();
    assert!(!ui.get_has_cover());
    assert_eq!(ui.get_track_title(), "Limon Ağacı");
}

#[test]
fn light_mode_and_reduced_motion_change_instantly() {
    let rig = Rig::new();
    rig.play("cam");
    let g = rig.main.global::<Settings>();
    for (level, lite) in [(0, false), (1, false), (2, true)] {
        g.set_motion_level(level);
        g.set_light_mode(lite);
        for id in ["vapur", "cam"] {
            rig.state(id, PlaybackState::Playing, false);
            let ui = rig.ui();
            assert!(!ui.get_lively());
            assert_eq!(ui.get_track_title(), song(id).title.as_str());
            assert!(ui.get_text_shown() && ui.get_wave_up() && !ui.get_covered());
        }
    }
}

/// Olaylar gerçek köprüden geçer. Oyun modunda köprü ana pencerenin konumunu ve kapağını
/// bekletir; mini oynatıcı oyunun yanında durduğu için güncel kalmalıdır.
#[test]
fn it_stays_live_through_the_bridge_while_the_app_is_quiet_for_a_game() {
    use flowy_app::bridge::{Shell, with_shell};
    use flowy_app::images::{ImageKind, ImageResult};

    let rig = Rig::new();
    Shell::install(&rig.main);
    with_shell(|s| s.set_quiet(true));
    let track = song("gol");
    let key = track_key(&track);
    with_shell(|s| {
        s.apply(CoreEvent::NowPlaying(NowPlaying {
            track: Some(track),
            state: PlaybackState::Playing,
            repeat: RepeatMode::Off,
            shuffle: false,
            volume: 0.62,
            liked: true,
            private_session: false,
            source: None,
            recommended: false,
            smart: false,
            smart_status: Default::default(),
        }));
        s.apply(CoreEvent::Peaks {
            key: key.clone(),
            peaks: peaks("gol"),
        });
        s.apply(CoreEvent::Position {
            ms: 77_000,
            duration_ms: Some(248_000),
        });
        for kind in [ImageKind::Cover, ImageKind::Mini] {
            s.on_image(ImageResult {
                key: key.clone(),
                kind,
                buffer: Some(cover("gol")),
                accent: (0, 0, 0),
            });
        }
    });
    settle();
    let ui = rig.ui();
    assert_eq!(ui.get_track_title(), "İki Balık");
    assert_eq!(ui.get_position_text(), "1:17 / 4:08");
    assert!(ui.get_liked() && ui.get_is_playing() && !ui.get_loading());
    assert!(ui.get_has_cover() && ui.get_has_wave());
    // Ana pencere gerçekten bekletiliyor.
    let a = rig.main.global::<AppState>();
    assert_eq!(a.get_position_ms(), 0);
    assert!(!a.get_has_cover());
}
