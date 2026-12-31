//! Söz okunuşu ve hız/efekt paneli: başsız çizim, gerçek kullanıcı verisi yok. Söz satırları
//! UYDURMA örneklerdir, okunuşları uygulamanın kendi sözlüğüyle hesaplanır. `FLOWY_RENDER_DIR`
//! verilirse PNG yazılır. Tek test: yazı tipi ve platform süreçte bir kez kurulur.

#![cfg(visual_harness)]

use std::rc::Rc;

use i_slint_backend_testing::{ElementHandle, ElementQuery};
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

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

struct Rig {
    ui: VisualHarness,
    window: Rc<MinimalSoftwareWindow>,
}

impl Rig {
    fn draw(&self) -> (u32, u32, Vec<Rgb8Pixel>) {
        slint::platform::update_timers_and_animations();
        let s = self.window.size();
        let mut buf = vec![Rgb8Pixel::default(); (s.width * s.height) as usize];
        self.window.request_redraw();
        self.window.draw_if_needed(|r| {
            r.render(&mut buf, s.width as usize);
        });
        (s.width, s.height, buf)
    }

    /// Animasyonlar ve gecikmeli ortalama bitsin.
    fn settle(&self) {
        let end = std::time::Instant::now() + std::time::Duration::from_millis(700);
        while std::time::Instant::now() < end {
            self.draw();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn shot(&self, w: u32, h: u32, name: &str) {
        self.window.set_size(PhysicalSize::new(w, h));
        self.settle();
        let (w, h, buf) = self.draw();
        let Some(dir) = std::env::var_os("FLOWY_RENDER_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let raw = buf.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        image::RgbImage::from_raw(w, h, raw)
            .unwrap()
            .save(dir.join(format!("{name}.png")))
            .unwrap();
    }

    fn find(&self, label: &str) -> Vec<ElementHandle> {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label(label)
            .find_all()
    }

    /// Etiketli öğenin üstü ve boyu.
    fn row(&self, label: &str) -> (f32, f32) {
        let h = &self.find(label)[0];
        (h.absolute_position().y, h.size().height)
    }

    fn lyrics(&self, lines: &[&str], current: i32) {
        let n = self.ui.global::<NowState>();
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        let readings = flowy_readings::read(&text);
        n.set_lyrics_kind(1);
        n.set_lines(model(
            lines.iter().map(|l| SharedString::from(*l)).collect(),
        ));
        n.set_line_times(model((0..lines.len() as i32).map(|i| i * 4_000).collect()));
        n.set_current(current);
        n.set_reading_available(text.iter().any(|l| flowy_readings::has_reading(l)));
        n.set_readings(model(readings.into_iter().map(Into::into).collect()));
    }
}

const JAPANESE: [&str; 7] = [
    "静かな夜に歌を歌う",
    "遠い町の光を見ている",
    "あなたの声が聞こえる",
    "朝まで歩いて行こう",
    "Flowy と一緒に",
    "春の風が吹いたら",
    "また会いましょう",
];
const KOREAN: [&str; 4] = [
    "조용한 밤에 노래를 불러",
    "멀리 있는 불빛을 보네",
    "너의 목소리가 들려",
    "아침까지 걸어가자",
];
const CHINESE: [&str; 4] = [
    "安静的夜里唱着歌",
    "看着远方城市的灯光",
    "我听见你的声音",
    "一起走到天亮",
];

#[test]
fn lyric_readings_and_tune_panel() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform(window.clone()))).unwrap();
    let ui = VisualHarness::new().unwrap();
    slint::select_bundled_translation("tr").expect("Türkçe çeviri");
    ui.show().unwrap();
    let rig = Rig { ui, window };
    readings(&rig);
    tune_panel(&rig);
}

fn readings(rig: &Rig) {
    let n = rig.ui.global::<NowState>();
    rig.ui.set_scene(23);
    rig.window.set_size(PhysicalSize::new(560, 760));

    // Türkçe söz: anahtar yok, açık olsa da satır boyu değişmez.
    rig.lyrics(&["Gece uzun, yollar sessiz", "Işıklar sönmeden önce"], 0);
    rig.settle();
    assert!(rig.find("Okunuş").is_empty());
    let plain = rig.row("Işıklar sönmeden önce");
    n.set_reading_on(true);
    rig.settle();
    assert_eq!(rig.row("Işıklar sönmeden önce"), plain);
    n.set_reading_on(false);

    rig.lyrics(&JAPANESE, 4);
    rig.settle();
    assert!(!rig.find("Okunuş").is_empty(), "anahtar görünür");
    let (y, h) = rig.row(JAPANESE[4]);
    n.set_reading_on(true);
    rig.settle();
    let (y2, h2) = rig.row(JAPANESE[4]);
    assert!(h2 > h + 10.0, "satır okunuş kadar uzar: {h} -> {h2}");
    assert!(
        (y2 - y).abs() < 3.0,
        "çalan satır yerinde kalır: {y} -> {y2}"
    );
    // Kapanınca da ortada kalır.
    n.set_reading_on(false);
    rig.settle();
    let (y3, h3) = rig.row(JAPANESE[4]);
    assert_eq!(h3, h);
    assert!((y3 - y).abs() < 3.0, "{y} -> {y3}");
    n.set_reading_on(true);
    // Takip: sıradaki satır aynı yere kayar.
    n.set_current(5);
    rig.settle();
    // Yavaş makinede (GitHub) kayma daha geç biter: yerine varana kadar, en çok 5 sn beklenir.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
    // Pay: yazı tipi farklı sistemde satır boyları birkaç piksel oynar.
    while (rig.row(JAPANESE[5]).0 - y).abs() >= 6.0 && std::time::Instant::now() < end {
        rig.settle();
    }
    let y4 = rig.row(JAPANESE[5]).0;
    assert!((y4 - y).abs() < 6.0, "sıradaki satır: {y} -> {y4}");

    n.set_current(2);
    rig.shot(560, 760, "soz-okunus-masaustu-japonca");
    rig.lyrics(&KOREAN, 1);
    rig.shot(560, 760, "soz-okunus-masaustu-korece");
    rig.shot(320, 620, "soz-okunus-dar-panel");
    rig.ui.set_lyrics_large(true);
    rig.shot(1100, 760, "soz-okunus-tam-ekran");
    rig.ui.global::<Phone>().set_active(true);
    rig.lyrics(&CHINESE, 1);
    rig.shot(390, 844, "soz-okunus-telefon-cince");
    rig.lyrics(&JAPANESE, 2);
    rig.shot(360, 780, "soz-okunus-telefon-japonca");
    rig.ui.global::<Settings>().set_light_theme(true);
    rig.shot(390, 844, "soz-okunus-telefon-acik");
    rig.ui.global::<Settings>().set_light_theme(false);
    // Zamansız (düz) söz.
    n.set_plain_lines(n.get_lines());
    n.set_lines(ModelRc::default());
    n.set_lyrics_kind(2);
    rig.shot(390, 844, "soz-okunus-telefon-duz");
    n.set_plain_lines(ModelRc::default());
    n.set_lyrics_kind(3);
    n.set_reading_on(false);
    n.set_reading_available(false);
    rig.ui.set_lyrics_large(false);
    rig.ui.global::<Phone>().set_active(false);
}

/// Etiketli öğe pencerenin içinde ve tam görünür mü?
fn inside(rig: &Rig, label: &str) -> bool {
    let size = rig.window.size();
    let found = rig.find(label);
    !found.is_empty()
        && found.iter().any(|h| {
            let (p, s) = (h.absolute_position(), h.size());
            p.x >= 0.0
                && p.y >= 0.0
                && s.width > 0.0
                && p.x + s.width <= size.width as f32 + 0.5
                && p.y + s.height <= size.height as f32 + 0.5
        })
}

fn tune_panel(rig: &Rig) {
    // Efektlerin hep görünür olduğu panel Klasik dışındaki temalardadır; Klasik paneli
    // `plakci_shots` içinde sınanır.
    rig.ui.global::<Theme>().set_kind(1);
    let a = rig.ui.global::<AudioState>();
    let effects = [
        "Kapalı", "Su altı", "Lo-fi", "Telefon", "Yankı", "Reverb", "Koro",
    ];
    rig.ui.set_scene(18);
    a.set_tune_open(true);
    a.set_speed(1.0);
    a.set_speed_text("1×".into());
    a.set_pitch_text("0".into());
    a.set_preserve_pitch(true);
    rig.shot(1100, 800, "efekt-masaustu-kapali");
    for label in effects {
        assert!(inside(rig, label), "{label} panelde görünür");
    }
    assert!(rig.find("Efekt gücü").is_empty(), "kapalıyken güç yok");

    // "Yavaş + reverb" kısayolu.
    a.set_tune_preset(1);
    a.set_tuned(true);
    a.set_speed(0.85);
    a.set_speed_text("0,85×".into());
    a.set_preserve_pitch(false);
    a.set_effect(5);
    a.set_effect_amount(0.5);
    a.set_effect_text("%50".into());
    rig.shot(1100, 800, "efekt-masaustu-yavas-reverb");
    assert!(inside(rig, "Efekt gücü") && inside(rig, "Sıfırla"));
    // Kısa pencerede panel taşmaz, içi kayar.
    rig.shot(900, 480, "efekt-masaustu-kisa-pencere");
    assert!(inside(rig, "Sıfırla"));

    rig.ui.global::<Phone>().set_active(true);
    rig.shot(390, 844, "efekt-telefon");
    for label in effects {
        assert!(inside(rig, label), "{label} telefonda görünür");
    }
    rig.ui.global::<Settings>().set_light_theme(true);
    rig.shot(360, 780, "efekt-telefon-acik");
    rig.ui.global::<Settings>().set_light_theme(false);
    rig.ui.global::<Phone>().set_active(false);

    // Şarkıya özel hız: seçenek yalnız çalan parça varken ve sunulduğunda.
    let app = rig.ui.global::<AppState>();
    let mut now = app.get_now();
    now.has_track = true;
    app.set_now(now);
    a.set_effect(0);
    a.set_tune_preset(0);
    a.set_song_tune_offered(false);
    rig.settle();
    assert!(rig.find("Bu şarkıda hatırla").is_empty());
    a.set_song_tune_offered(true);
    rig.shot(1100, 800, "sarki-hizi-masaustu-kapali");
    assert!(inside(rig, "Bu şarkıda hatırla"));
    a.set_song_tune(true);
    rig.shot(1100, 800, "sarki-hizi-masaustu-acik");
    rig.ui.global::<Phone>().set_active(true);
    rig.shot(390, 844, "sarki-hizi-telefon");
    assert!(inside(rig, "Bu şarkıda hatırla"));
    rig.ui.global::<Phone>().set_active(false);
    a.set_tune_open(false);
}
