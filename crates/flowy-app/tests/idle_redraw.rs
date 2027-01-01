//! Boştaki uygulama kare kare yeniden çizilmez; ortam hareketi yalnız görünür ve çalarken işler.
//! Yalnız test platformu, hiçbir masaüstü penceresi açılmaz.
use std::rc::Rc;
use std::time::Duration;

use flowy_app::{AppState, AppWindow, HomeState, Page, Settings};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, Model, PhysicalSize, Rgb8Pixel};

struct TestPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

fn frame(window: &MinimalSoftwareWindow) -> bool {
    let mut pixels = vec![Rgb8Pixel::default(); 1280 * 800];
    window.draw_if_needed(|r| {
        r.render(&mut pixels, 1280);
    })
}

/// 80 ms bekler (en az iki 33 ms tik) ve zamanlayıcıları ilerletir.
fn advance() {
    std::thread::sleep(Duration::from_millis(80));
    slint::platform::update_timers_and_animations();
}

/// Sonlu geçişler (sayfa solması vb.) bitene dek çizer; hiç bitmezse sürekli yeniden çizim var demektir.
fn settle_frames(window: &MinimalSoftwareWindow, why: &str) {
    for _ in 0..40 {
        advance();
        if !frame(window) {
            return;
        }
    }
    panic!("{why}: hareket hiç bitmedi, sürekli yeniden çizim");
}

#[test]
fn idle_app_does_not_redraw_and_motion_runs_only_while_visible_and_playing() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform {
        window: window.clone(),
    }))
    .unwrap();
    let ui = AppWindow::new().unwrap();
    slint::select_bundled_translation("tr").unwrap();
    ui.show().unwrap();
    window.set_size(PhysicalSize::new(1280, 800));
    let a = ui.global::<AppState>();
    let g = ui.global::<Settings>();
    g.set_motion_level(2);
    g.set_ambient_background(true);
    // Kar, bayram parıltısı ve ritim nabzı açık: en pahalı hâl.
    g.set_seasonal_effect(1);
    g.set_rhythm_pulse(true);
    a.set_page(Page::Home);
    // Yüklenmiş ana sayfa (yükleniyor iskeleti bilerek canlıdır).
    ui.global::<HomeState>().set_status(1);
    a.on_sample_level(|| 0.6);
    let mut now = a.get_now();
    now.playing = false;
    a.set_now(now.clone());
    assert!(frame(&window), "ilk çizim");

    // Açılış geçişleri (sayfa solması vb.) bitene dek bekle; sonra boşta çizim kalmamalı.
    settle_frames(&window, "açılış");
    // Duraklatılmış: zaman geçer, hiçbir şey yeniden çizilmez.
    for _ in 0..4 {
        advance();
        assert!(!frame(&window), "boştaki uygulama yeniden çizildi");
    }
    assert_eq!(a.get_ambient_phase(), 0.0);
    assert_eq!(a.get_audio_level(), 0.0);
    // Karşılama boş durumu da (eskiden "nefes" alırdı) boşta durur.
    ui.global::<HomeState>().set_status(3);
    settle_frames(&window, "boş durum");
    for _ in 0..3 {
        advance();
        assert!(!frame(&window), "boş durum boştayken yeniden çizildi");
    }
    ui.global::<HomeState>().set_status(1);
    settle_frames(&window, "ana sayfa");

    // Çalıyor ve görünür: saat ilerler, düzey örneklenir, pencere yeniden çizilir.
    now.playing = true;
    a.set_now(now.clone());
    // Zamanlayıcı bu değişiklikten sonra başlar: bir çizimle değerlendirilir, sonra 33 ms tikler.
    advance();
    let _ = frame(&window);
    advance();
    advance();
    assert!(a.get_ambient_phase() > 0.0);
    assert!((a.get_audio_level() - 0.6).abs() < 1e-6);
    assert!(frame(&window), "çalarken ortam hareketi çizilmedi");

    // Küçültülmüş ya da tepsiye gizlenmiş: durur ve düzey 0'a iner.
    a.set_window_minimized(true);
    advance();
    assert_eq!(a.get_audio_level(), 0.0);
    settle_frames(&window, "küçültülmüş");
    let phase = a.get_ambient_phase();
    for _ in 0..3 {
        advance();
        assert!(!frame(&window), "küçültülmüşken yeniden çizildi");
    }
    assert_eq!(a.get_ambient_phase(), phase);

    // Geri gelince sürer; hareket Kapalı olunca yeniden durur.
    a.set_window_minimized(false);
    advance();
    let _ = frame(&window);
    advance();
    advance();
    assert!(a.get_ambient_phase() > phase);
    g.set_motion_level(0);
    advance();
    settle_frames(&window, "hareket kapalı");
    let phase = a.get_ambient_phase();
    for _ in 0..3 {
        advance();
        assert!(!frame(&window), "Hareket Kapalı iken yeniden çizildi");
    }
    assert_eq!(a.get_ambient_phase(), phase);
    assert_eq!(a.get_audio_level(), 0.0);

    // Ritim nabzı kapalıyken saat işler ama düzey okunmaz (0 kalır).
    g.set_motion_level(2);
    g.set_rhythm_pulse(false);
    advance();
    assert_eq!(a.get_audio_level(), 0.0);

    // Plakçı: göbek gündüz de döner; duraklatınca, küçültünce, hareket kapalıyken ve hafif
    // modda saat de çizim de durur. Bayram süsü kapalı: hareketin tek nedeni plaktır.
    g.set_seasonal_effect(0);
    g.set_light_theme(true);
    ui.global::<flowy_app::Theme>().set_kind(1);
    now.has_track = true;
    now.duration_ms = 200_000;
    a.set_now(now.clone());
    advance();
    let _ = frame(&window);
    advance();
    advance();
    let phase = a.get_ambient_phase();
    advance();
    assert!(a.get_ambient_phase() > phase);
    assert!(frame(&window), "çalarken plak dönmedi");
    let stopped = |why: &str| {
        advance();
        settle_frames(&window, why);
        let phase = a.get_ambient_phase();
        for _ in 0..3 {
            advance();
            assert!(!frame(&window), "{why}: plak yeniden çizildi");
        }
        assert_eq!(a.get_ambient_phase(), phase, "{why}");
    };
    now.playing = false;
    a.set_now(now.clone());
    stopped("duraklatılmış");
    now.playing = true;
    a.set_now(now);
    a.set_window_minimized(true);
    stopped("küçültülmüş");
    a.set_window_minimized(false);
    g.set_motion_level(0);
    stopped("hareket kapalı (oyun modu da böyle durdurur)");
    g.set_motion_level(2);
    g.set_light_mode(true);
    stopped("hafif mod");

    // Telefon: hafif mod yalnız görsel efektleri kapatır, plak kayıtlı hareket düzeyiyle döner.
    ui.global::<flowy_app::Phone>().set_enabled(true);
    window.set_size(PhysicalSize::new(400, 800));
    g.set_motion_capped(false);
    ui.global::<flowy_app::Phone>().set_now_open(true);
    let spins = |why: &str| {
        advance();
        let _ = frame(&window);
        advance();
        advance();
        let phase = a.get_ambient_phase();
        advance();
        assert!(a.get_ambient_phase() > phase, "{why}: saat ilerlemedi");
        assert!(frame(&window), "{why}: plak dönmedi");
    };
    spins("telefon");
    let theme = ui.global::<flowy_app::Theme>();
    assert!(theme.get_lite() && !theme.get_transparency());
    // Koyu temada telefonun olmayan zemin katmanları için saat çalışmaz.
    for light in [true, false] {
        g.set_light_theme(light);
        let mut track = a.get_now();
        track.playing = false;
        a.set_now(track.clone());
        stopped("telefon duraklatılmış");
        track.playing = true;
        a.set_now(track);
        spins("telefon sürüyor");
        // Arka plan ve ekran kapalı (`onPause`/`onStop`) aynı bayrağı yazar.
        a.set_window_minimized(true);
        stopped("telefon arka planda");
        a.set_window_minimized(false);
        ui.global::<flowy_app::Phone>().set_now_open(false);
        a.set_queue_open(true);
        stopped("telefonda plak görünmüyor");
        a.set_queue_open(false);
        ui.global::<flowy_app::Phone>().set_now_open(true);
        spins("telefon yeniden görünür");
    }
    g.set_motion_level(0);
    stopped("telefon Pil dostu");
    g.set_motion_level(2);
    g.set_motion_capped(true);
    stopped("hareket kısıtlı");

    // Sinema'da perde durağan. Ses ve ortam hareketi açıkken bile boşta saat gerekmez.
    theme.set_kind(2);
    let phone = ui.global::<flowy_app::Phone>();
    phone.set_now_open(false);
    phone.set_enabled(false);
    window.set_size(PhysicalSize::new(1280, 800));
    g.set_light_mode(false);
    g.set_motion_capped(false);
    g.set_motion_level(2);
    g.set_rhythm_pulse(true);
    g.set_ambient_background(true);
    g.set_seasonal_effect(1);
    stopped("Sinema durağan perde");
    let mut track = a.get_now();
    track.playing = false;
    a.set_now(track.clone());
    stopped("Sinema duraklatılmış");
    track.playing = true;
    a.set_now(track);
    a.set_window_minimized(true);
    stopped("Sinema arka planda");
    a.set_window_minimized(false);
    g.set_motion_level(0);
    stopped("Sinema hareket kapalı veya oyun modu");
    g.set_motion_level(2);
    g.set_light_mode(true);
    stopped("Sinema hafif mod");
    phone.set_enabled(true);
    phone.set_now_open(true);
    window.set_size(PhysicalSize::new(360, 780));
    stopped("Sinema telefon hafif mod");
    g.set_light_mode(false);
    g.set_motion_capped(false);
    stopped("Sinema telefon durağan perde");

    // Hi-Fi: gerçek veri yoksa saat yalnızca ses kaynağında çalışır, pencere çizilmez.
    phone.set_now_open(false);
    phone.set_enabled(false);
    window.set_size(PhysicalSize::new(1280, 800));
    let wanted = Rc::new(std::cell::Cell::new(false));
    let flag = wanted.clone();
    ui.global::<flowy_app::AudioState>()
        .on_spectrum_wanted(move |on| flag.set(on));
    theme.set_kind(3);
    let mut track = a.get_now();
    track.has_track = true;
    track.playing = true;
    track.title = "Uzun şarkı adı ".repeat(12).into();
    a.set_now(track.clone());
    stopped("Hi-Fi, ses verisi yok");
    assert!(wanted.get());
    ui.global::<flowy_app::Hifi>()
        .set_bantlar(slint::ModelRc::new(slint::VecModel::from(vec![0.7; 40])));
    assert!(frame(&window));
    track.playing = false;
    a.set_now(track.clone());
    stopped("Hi-Fi duraklatılmış");
    assert!(!wanted.get());
    assert_eq!(ui.global::<flowy_app::Hifi>().get_bantlar().row_count(), 0);
    track.playing = true;
    a.set_now(track);
    a.set_window_minimized(true);
    stopped("Hi-Fi arka planda");
    assert!(!wanted.get());
    a.set_window_minimized(false);
    g.set_motion_level(0);
    stopped("Hi-Fi hareket kapalı veya oyun modu");
    assert!(!wanted.get());
    g.set_motion_level(1);
    stopped("Hi-Fi sade hareket");
    assert!(!wanted.get());
    g.set_motion_level(2);
    g.set_light_mode(true);
    stopped("Hi-Fi hafif mod");
    assert!(!wanted.get());
    g.set_light_mode(false);
    phone.set_enabled(true);
    window.set_size(PhysicalSize::new(360, 780));
    stopped("Hi-Fi mini çalar");
    assert!(!wanted.get());
    phone.set_now_open(true);
    stopped("Hi-Fi telefon, ses verisi yok");
    assert!(wanted.get());
    phone.set_now_open(false);
    stopped("Hi-Fi telefon, çalan ekranı kapalı");
    assert!(!wanted.get());

    // Flowfy: bağlantı varken sürekli hareket yoktur; çalarken, duraklatınca ve telefonda saat de çizim de durur.
    phone.set_enabled(false);
    window.set_size(PhysicalSize::new(1280, 800));
    g.set_rhythm_pulse(false);
    g.set_seasonal_effect(0);
    g.set_motion_level(2);
    // Uzun ad çalarken kendiliğinden kayar; burada ölçülen, ad sığdığında hiçbir şeyin çizilmemesidir.
    let mut track = a.get_now();
    track.title = "Kısa ad".into();
    a.set_now(track);
    theme.set_kind(7);
    stopped("Flowfy çalarken");
    let mut track = a.get_now();
    track.playing = false;
    a.set_now(track.clone());
    stopped("Flowfy duraklatılmış");
    track.playing = true;
    a.set_now(track);
    a.set_window_minimized(true);
    stopped("Flowfy arka planda");
    a.set_window_minimized(false);
    // Bağlantı yokken çubuk soluklaşır: yalnız çalarken, hareket açıkken ve görünürken.
    let pages = ui.global::<flowy_app::Pages>();
    pages.set_offline(true);
    let mut track = a.get_now();
    track.playing = false;
    a.set_now(track.clone());
    stopped("Flowfy çevrimdışı, duraklatılmış");
    track.playing = true;
    a.set_now(track);
    a.set_window_minimized(true);
    stopped("Flowfy çevrimdışı, arka planda");
    a.set_window_minimized(false);
    g.set_light_mode(true);
    stopped("Flowfy çevrimdışı, hafif mod");
    g.set_light_mode(false);
    g.set_motion_level(0);
    stopped("Flowfy çevrimdışı, hareket kapalı");
    g.set_motion_level(2);
    pages.set_offline(false);
    phone.set_enabled(true);
    window.set_size(PhysicalSize::new(360, 780));
    stopped("Flowfy mini çalar");
    phone.set_now_open(true);
    stopped("Flowfy telefonda çalan ekranı");
    g.set_motion_level(0);
    stopped("Flowfy hareket kapalı");

    // Flowtube: kapağın ışığı durağan bir görseldir; çalarken de telefonda da sürekli çizim yoktur.
    g.set_motion_level(2);
    phone.set_now_open(false);
    theme.set_kind(9);
    stopped("Flowtube mini çalar");
    phone.set_now_open(true);
    stopped("Flowtube telefonda çalan ekranı");
    phone.set_now_open(false);
    phone.set_enabled(false);
    window.set_size(PhysicalSize::new(1280, 800));
    stopped("Flowtube çalarken");
    a.set_window_minimized(true);
    stopped("Flowtube arka planda");
    a.set_window_minimized(false);
    g.set_light_mode(true);
    stopped("Flowtube hafif mod");
    g.set_light_mode(false);
    g.set_motion_level(0);
    stopped("Flowtube hareket kapalı");
}

#[test]
fn hot_paths_do_not_read_the_animation_clock() {
    // Arka plan, kar, bayram parıltısı ve çalar çubuğu sürekli saat okumaz.
    for (name, src) in [
        ("background", include_str!("../ui/shell/background.slint")),
        ("player_bar", include_str!("../ui/shell/player_bar.slint")),
        ("sidebar", include_str!("../ui/shell/sidebar.slint")),
        (
            "plakci/parcalar",
            include_str!("../ui/themes/plakci/parcalar.slint"),
        ),
        (
            "plakci/alt_cubuk",
            include_str!("../ui/themes/plakci/alt_cubuk.slint"),
        ),
        (
            "plakci/ust_gezinme",
            include_str!("../ui/themes/plakci/ust_gezinme.slint"),
        ),
        (
            "plakci/pikap",
            include_str!("../ui/themes/plakci/pikap.slint"),
        ),
        (
            "plakci/sandik",
            include_str!("../ui/themes/plakci/sandik.slint"),
        ),
        ("plakci/raf", include_str!("../ui/themes/plakci/raf.slint")),
        ("plakci/ana", include_str!("../ui/themes/plakci/ana.slint")),
        (
            "plakci/calan",
            include_str!("../ui/themes/plakci/calan.slint"),
        ),
        (
            "plakci/liste_basligi",
            include_str!("../ui/themes/plakci/liste_basligi.slint"),
        ),
        (
            "plakci/telefon",
            include_str!("../ui/themes/plakci/telefon.slint"),
        ),
        (
            "page_parts (boş durum nefesi)",
            &include_str!("../ui/components/page_parts.slint")
                .lines()
                .filter(|l| l.contains("breath") || l.contains("property <float> ph"))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    ] {
        assert!(!src.contains("animation-tick"), "{name}");
    }
}

#[test]
fn opening_main_from_the_mini_player_clears_the_minimized_flag() {
    // Tepsiye gizlenmiş pencere `SW_SHOW` ile döner ve `Resized` üretmez: bayrağı `show_main` sıfırlar.
    let src = include_str!("../src/window.rs");
    let show_main = src.split("pub fn show_main").skip(1);
    assert_eq!(show_main.clone().count(), 2);
    for body in show_main {
        let body = body.split("\n}\n").next().unwrap();
        assert!(body.contains("set_minimized(false)"), "{body}");
    }
    assert!(src.matches("sh.set_minimized(false)").count() >= 2);
}

#[test]
fn mini_player_is_always_on_top_from_its_first_show() {
    // Yalnız Linux'ta (Wayland) Rust kapatabilir; öteki sistemlerde ilk değer geçerlidir.
    let src = include_str!("../ui/shell/mini_player.slint");
    assert!(src.contains("in property <bool> desktop-top: true;"));
    assert!(src.contains("always-on-top: root.desktop-top;"));
    assert!(!include_str!("../src/mini_player.rs").contains("set_window_level"));
}

#[cfg(windows)]
#[test]
fn idle_cpu_samples_with_and_without_jelly() {
    use flowy_app::Animations;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    fn cpu() -> Duration {
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: Handle is the current process pseudo-handle and all output pointers are valid.
        let ok = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        };
        assert_ne!(ok, 0);
        let ticks = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
    }

    let start = std::time::Instant::now();
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(TestPlatform {
        window: window.clone(),
    }))
    .unwrap();
    let ui = AppWindow::new().unwrap();
    slint::select_bundled_translation("tr").unwrap();
    ui.show().unwrap();
    window.set_size(PhysicalSize::new(1280, 800));
    ui.global::<HomeState>().set_status(1);
    let a = ui.global::<Animations>();
    let mut pixels = vec![Rgb8Pixel::default(); 1280 * 800];
    assert!(window.draw_if_needed(|r| {
        r.render(&mut pixels, 1280);
    }));
    println!("İlk başsız kare: {:?}", start.elapsed());

    for enabled in [false, true] {
        a.set_enabled(enabled);
        settle_frames(&window, "geçiş");
        let start = cpu();
        for _ in 0..25 {
            advance();
            assert!(!window.draw_if_needed(|r| {
                r.render(&mut pixels, 1280);
            }));
        }
        println!(
            "Jöle açık={enabled}, 25 boşta örnek, işlemci={:?}",
            cpu() - start
        );
    }
}
