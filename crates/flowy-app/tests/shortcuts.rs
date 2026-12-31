//! Klavye kısayolları: arayüz (Slint) başsız testleri. Gerçek AppWindow, test arka ucuyla
//! çalışır; Rust bağlantısı yoktur, geri çağrılar sayılır.

use flowy_app::{
    AppState, AppWindow, DetailState, Page, Pages, PaletteState, SearchState, SettingsState,
    TrackRow,
};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

#[derive(Default)]
struct Calls {
    toggle: u32,
    next: u32,
    prev: u32,
    mute: u32,
    play_row: u32,
    play_all: u32,
    seek: Vec<i32>,
    volume: Vec<f32>,
}

fn row(key: &str, title: &str) -> TrackRow {
    TrackRow {
        key: key.into(),
        number: "1".into(),
        title: title.into(),
        artist: "Sanatçı".into(),
        album: "Albüm".into(),
        duration: "3:00".into(),
        explicit: false,
        liked: false,
        art: Default::default(),
        art_url: "".into(),
        ..Default::default()
    }
}

fn setup() -> (AppWindow, Rc<RefCell<Calls>>) {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(i_slint_backend_testing::init_integration_test_with_mock_time);
    let ui = AppWindow::new().unwrap();
    // Etiketler Türkçe aranır; sistem dili başka olan makinede (CI) de Türkçe çizilsin.
    slint::select_bundled_translation("tr").expect("Türkçe çeviri");
    ui.window().set_size(slint::PhysicalSize::new(1400, 900));
    let calls = Rc::new(RefCell::new(Calls::default()));
    let s = ui.global::<AppState>();
    let c = calls.clone();
    s.on_toggle_play(move || c.borrow_mut().toggle += 1);
    let c = calls.clone();
    s.on_next(move || c.borrow_mut().next += 1);
    let c = calls.clone();
    s.on_prev(move || c.borrow_mut().prev += 1);
    let c = calls.clone();
    s.on_toggle_mute(move || c.borrow_mut().mute += 1);
    let c = calls.clone();
    s.on_seek(move |ms| c.borrow_mut().seek.push(ms));
    let c = calls.clone();
    s.on_set_volume(move |v| c.borrow_mut().volume.push(v));
    let c = calls.clone();
    ui.global::<Pages>()
        .on_play_row(move |_, _, _| c.borrow_mut().play_row += 1);
    let c = calls.clone();
    ui.global::<DetailState>()
        .on_play_all(move || c.borrow_mut().play_all += 1);
    ui.show().unwrap();
    pump(&ui);
    (ui, calls)
}

fn pump(ui: &AppWindow) {
    for _ in 0..4 {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(500));
        slint::platform::update_timers_and_animations();
    }
    let _ = ui;
}

fn press(ui: &AppWindow, text: impl Into<SharedString>) {
    let text = text.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    pump(ui);
}

fn press_with(ui: &AppWindow, modifier: Key, text: impl Into<SharedString>) {
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: modifier.into(),
    });
    press(ui, text);
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: modifier.into(),
    });
}

/// Çalma listesi sayfası: iki satır, ilk satır klavye odağında.
fn open_list_with_focus(ui: &AppWindow) {
    let d = ui.global::<DetailState>();
    d.set_kind("playlist".into());
    d.set_status(1);
    d.set_title("Liste".into());
    d.set_tracks(ModelRc::new(VecModel::from(vec![
        row("a", "Birinci"),
        row("b", "İkinci"),
    ])));
    ui.global::<AppState>().set_page(Page::Playlist);
    pump(ui);
    ui.global::<Pages>()
        .invoke_request_focus("detail".into(), 0);
    pump(ui);
}

// Test arka ucu süreç başına bir kez kurulur ve pencereler iş parçacığına bağlıdır: senaryolar
// tek test içinde sırayla çalışır.
#[test]
fn keyboard_shortcuts_and_header_play() {
    keyboard_shortcuts();
    repeat_seek_and_switch_space();
    header_play_pauses_own_source();
    small_everyday_actions();
}

fn keyboard_shortcuts() {
    let (ui, calls) = setup();

    // 1) Satır odaktayken Boşluk çal/duraklat yapar, satırı baştan çalmaz.
    open_list_with_focus(&ui);
    press(&ui, " ");
    assert_eq!(calls.borrow().toggle, 1, "Boşluk çal/duraklat olmalı");
    assert_eq!(
        calls.borrow().play_row,
        0,
        "Boşluk satırı yeniden çalmamalı"
    );
    // Enter satırı çalar.
    press(&ui, Key::Return);
    assert_eq!(calls.borrow().play_row, 1);
    assert_eq!(calls.borrow().toggle, 1);

    // 2) Ctrl+→ sonraki, Ctrl+← önceki şarkı.
    press_with(&ui, Key::Control, Key::RightArrow);
    assert_eq!(calls.borrow().next, 1);
    press_with(&ui, Key::Control, Key::LeftArrow);
    assert_eq!(calls.borrow().prev, 1);

    // 3) Ctrl+↑/↓ ses, Shift+→ sarma, M sessiz.
    ui.global::<AppState>().set_volume(0.5);
    press_with(&ui, Key::Control, Key::UpArrow);
    press_with(&ui, Key::Control, Key::DownArrow);
    {
        let c = calls.borrow();
        assert_eq!(c.volume.len(), 2);
        assert!((c.volume[0] - 0.55).abs() < 1e-4, "{:?}", c.volume);
        assert!((c.volume[1] - 0.50).abs() < 1e-4, "{:?}", c.volume);
    }
    let mut now = ui.global::<AppState>().get_now();
    now.has_track = true;
    now.duration_ms = 200_000;
    ui.global::<AppState>().set_now(now);
    ui.global::<AppState>().set_position_ms(10_000);
    press_with(&ui, Key::Shift, Key::RightArrow);
    press_with(&ui, Key::Shift, Key::LeftArrow);
    assert_eq!(calls.borrow().seek, vec![15_000, 5_000]);
    press(&ui, "m");
    assert_eq!(calls.borrow().mute, 1);

    // 4) Arama kutusu odaktayken Boşluk ve M metin yazar, çal/duraklat tetiklenmez.
    ui.global::<AppState>().set_page(Page::Search);
    pump(&ui);
    ui.global::<SearchState>().set_focus_seq(1);
    pump(&ui);
    let before = calls.borrow().toggle;
    let mutes = calls.borrow().mute;
    press(&ui, "m");
    press(&ui, " ");
    press(&ui, "a");
    assert_eq!(
        calls.borrow().toggle,
        before,
        "metin kutusunda Boşluk çalmamalı"
    );
    assert_eq!(
        calls.borrow().mute,
        mutes,
        "metin kutusunda M sessize almamalı"
    );
    assert_eq!(ui.global::<SearchState>().get_text().as_str(), "m a");

    // 5) Palet açıkken Boşluk çal/duraklat yapmaz.
    ui.global::<PaletteState>().set_open(true);
    pump(&ui);
    let before = calls.borrow().toggle;
    press(&ui, " ");
    assert_eq!(
        calls.borrow().toggle,
        before,
        "palet açıkken Boşluk işlemez"
    );
    ui.global::<PaletteState>().set_open(false);
    pump(&ui);
}

fn repeat_seek_and_switch_space() {
    let (ui, calls) = setup();
    open_list_with_focus(&ui);
    let w = ui.window();

    // Tuş tekrarı sonraki/önceki şarkıyı ve sessizi tekrarlamaz; ilk basış çalışır.
    w.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    for k in [Key::RightArrow, Key::LeftArrow] {
        w.dispatch_event(WindowEvent::KeyPressed { text: k.into() });
        for _ in 0..3 {
            w.dispatch_event(WindowEvent::KeyPressRepeated { text: k.into() });
        }
        w.dispatch_event(WindowEvent::KeyReleased { text: k.into() });
    }
    w.dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    assert_eq!((calls.borrow().next, calls.borrow().prev), (1, 1));
    w.dispatch_event(WindowEvent::KeyPressed { text: "m".into() });
    for _ in 0..3 {
        w.dispatch_event(WindowEvent::KeyPressRepeated { text: "m".into() });
    }
    w.dispatch_event(WindowEvent::KeyReleased { text: "m".into() });
    assert_eq!(
        calls.borrow().mute,
        1,
        "M tekrarı sessize almayı yinelememeli"
    );
    pump(&ui);

    // Shift+→ art arda (konum yenilemesi gelmeden) bekleyen hedeften birikir: 5 sn her basış.
    let mut now = ui.global::<AppState>().get_now();
    now.has_track = true;
    now.duration_ms = 200_000;
    ui.global::<AppState>().set_now(now);
    ui.global::<AppState>().set_position_ms(10_000);
    pump(&ui);
    w.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Shift.into(),
    });
    for _ in 0..3 {
        w.dispatch_event(WindowEvent::KeyPressed {
            text: Key::RightArrow.into(),
        });
        w.dispatch_event(WindowEvent::KeyReleased {
            text: Key::RightArrow.into(),
        });
    }
    w.dispatch_event(WindowEvent::KeyReleased {
        text: Key::Shift.into(),
    });
    assert_eq!(calls.borrow().seek, vec![15_000, 20_000, 25_000]);
    pump(&ui);

    // Ayarlarda odaktaki anahtar Boşluk ile açılıp kapanır, çal/duraklat tetiklenmez.
    let flips = Rc::new(RefCell::new(0u32));
    let f = flips.clone();
    ui.global::<SettingsState>()
        .on_set_cover_bg(move |_| *f.borrow_mut() += 1);
    ui.global::<AppState>().set_page(Page::Settings);
    pump(&ui);
    let mut hit = false;
    for _ in 0..80 {
        press(&ui, Key::Tab);
        let toggles = calls.borrow().toggle;
        press(&ui, " ");
        if *flips.borrow() > 0 {
            assert_eq!(
                calls.borrow().toggle,
                toggles,
                "anahtarda Boşluk çal/duraklat yapmamalı"
            );
            hit = true;
            break;
        }
    }
    assert!(
        hit,
        "Tab ile anahtara ulaşılıp Boşluk ile değiştirilebilmeli"
    );
}

fn header_play_pauses_own_source() {
    let (ui, calls) = setup();
    open_list_with_focus(&ui);
    let d = ui.global::<DetailState>();
    // Kuyruk bu listeden ve çalıyor: düğme "Duraklat" gösterir ve tıklanınca play-all
    // (Rust: kaynak aynıysa TogglePlay) çağrılır.
    d.set_source_active(true);
    let mut now = ui.global::<AppState>().get_now();
    now.playing = true;
    ui.global::<AppState>().set_now(now.clone());
    pump(&ui);
    let btn = i_slint_backend_testing::ElementQuery::from_root(&ui)
        .match_descendants()
        .match_accessible_label("Duraklat")
        .find_first()
        .expect("başlıkta Duraklat düğmesi olmalı");
    btn.invoke_accessible_default_action();
    assert_eq!(calls.borrow().play_all, 1);

    // Duraklatılmışken aynı düğme "Devam et" olur.
    now.playing = false;
    ui.global::<AppState>().set_now(now);
    pump(&ui);
    assert!(
        i_slint_backend_testing::ElementQuery::from_root(&ui)
            .match_descendants()
            .match_accessible_label("Devam et")
            .find_first()
            .is_some()
    );
}

/// Ekolayzer bandı Ctrl+ok'u tüketmemeli: genel kısayol (ses, sonraki/önceki) bant odaktayken
/// de çalışsın. Bant odağı başsız testte kurulamadığından kaynak sözleşmesi denetlenir.
#[test]
fn eq_band_rejects_ctrl_keys_before_handling_arrows() {
    const SETTINGS: &str = include_str!("../ui/pages/settings.slint");
    let band = SETTINGS
        .split("component EqBand")
        .nth(1)
        .expect("EqBand bileşeni");
    let other = band.split("other(e) =>").nth(1).expect("EqBand other()");
    let guard = other.find("if e.modifiers.control").expect("Ctrl koruması");
    let first_arrow = other.find("Key.UpArrow").expect("ok tuşu işleme");
    assert!(guard < first_arrow, "Ctrl reddi ok işlemeden önce olmalı");
    assert!(other[guard..first_arrow].contains("return reject"));
}

fn element(ui: &AppWindow, label: &str) -> i_slint_backend_testing::ElementHandle {
    i_slint_backend_testing::ElementHandle::find_by_accessible_label(ui, label)
        .next()
        .unwrap_or_else(|| panic!("öğe yok: {label}"))
}

fn center(e: &i_slint_backend_testing::ElementHandle) -> slint::LogicalPosition {
    let (p, size) = (e.absolute_position(), e.size());
    slint::LogicalPosition::new(p.x + size.width / 2.0, p.y + size.height / 2.0)
}

fn click(ui: &AppWindow, position: slint::LogicalPosition) {
    let button = slint::platform::PointerEventButton::Left;
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    ui.window()
        .dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
}

/// Küçük günlük davranışlar: yeni kısayollar (metin kutusunda kapalı), sıradaki şarkıya
/// çift tıklama, süreye tıklama, ses tekerleği ve satırdaki albüm bağlantısı.
fn small_everyday_actions() {
    let (ui, calls) = setup();
    let s = ui.global::<AppState>();
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    let log = seen.clone();
    s.on_cycle_repeat(move || log.borrow_mut().push("tekrar".into()));
    let log = seen.clone();
    s.on_toggle_like(move || log.borrow_mut().push("beğen".into()));
    let log = seen.clone();
    s.on_navigate(move |page, id| log.borrow_mut().push(format!("git {page:?} {id}")));
    let log = seen.clone();
    ui.global::<flowy_app::LibraryState>()
        .on_new_playlist(move || log.borrow_mut().push("yeni liste".into()));
    let log = seen.clone();
    s.on_queue_play(move |i| log.borrow_mut().push(format!("sıra {i}")));
    let log = seen.clone();
    ui.global::<SettingsState>()
        .on_set_time_mode(move |m| log.borrow_mut().push(format!("süre {m}")));
    let mut now = s.get_now();
    now.has_track = true;
    now.duration_ms = 200_000;
    s.set_now(now);
    let take = || std::mem::take(&mut *seen.borrow_mut());

    open_list_with_focus(&ui);
    press_with(&ui, Key::Control, "r");
    press_with(&ui, Key::Control, "d");
    press_with(&ui, Key::Control, "n");
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    press_with(&ui, Key::Shift, "L");
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    press_with(&ui, Key::Alt, Key::Home);
    assert_eq!(
        take(),
        [
            "tekrar",
            "beğen",
            "yeni liste",
            "git Playlist liked",
            "git Home "
        ]
    );

    // Metin kutusu odaktayken hiçbiri çalışmaz.
    s.set_page(Page::Search);
    pump(&ui);
    ui.global::<SearchState>().set_focus_seq(1);
    pump(&ui);
    take();
    press_with(&ui, Key::Control, "r");
    press_with(&ui, Key::Control, "d");
    press_with(&ui, Key::Control, "n");
    press_with(&ui, Key::Alt, Key::Home);
    assert_eq!(take(), Vec::<String>::new());

    // Süre: Klasik kalan süreyi gösterir, tıklayınca toplam süre istenir.
    s.set_page(Page::Home);
    pump(&ui);
    take();
    click(&ui, center(&element(&ui, "Toplam süreyi göster")));
    pump(&ui);
    assert_eq!(take(), ["süre 1"]);

    // Ses sürgüsünün üstünde tekerlek.
    s.set_volume(0.5);
    pump(&ui);
    calls.borrow_mut().volume.clear();
    let position = center(&element(&ui, "Ses"));
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position,
        delta_x: 0.0,
        delta_y: 60.0,
    });
    pump(&ui);
    let volume = calls.borrow().volume.clone();
    assert_eq!(volume.len(), 1, "{volume:?}");
    assert!((volume[0] - 0.55).abs() < 1e-4, "{volume:?}");

    // Satırdaki albüm adı albüm sayfasını açar.
    let mut linked = row("a", "Birinci");
    linked.album_id = "MPREb_x".into();
    open_list_with_focus(&ui);
    ui.global::<DetailState>()
        .set_tracks(ModelRc::new(VecModel::from(vec![linked])));
    ui.global::<DetailState>().set_has_album(true);
    pump(&ui);
    take();
    click(&ui, center(&element(&ui, "Albüme git: Albüm")));
    pump(&ui);
    assert_eq!(take(), ["git Album MPREb_x"]);

    // Sıradaki şarkıya çift tıklama çalar, tek tıklama çalmaz.
    s.set_queue(ModelRc::new(VecModel::from(vec![flowy_app::QueueItem {
        title: "Kuyruk".into(),
        artist: "Biri".into(),
        ..Default::default()
    }])));
    // Çalan şarkı yokken Şimdi çalan paneli açılmaz: satır yalnız çekmecede görünür.
    let mut now = s.get_now();
    now.has_track = false;
    s.set_now(now);
    s.set_panel_open(false);
    s.set_queue_open(true);
    pump(&ui);
    take();
    // Aynı etiket panelin "Sıradaki" özetinde de olabilir; çekmecedeki satır seçilebilirdir.
    let queue_row =
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, "Kuyruk, Biri")
            .find(|e| e.accessible_checkable() == Some(true))
            .expect("kuyruk satırı");
    let position = center(&queue_row);
    click(&ui, position);
    pump(&ui);
    assert_eq!(take(), Vec::<String>::new());
    click(&ui, position);
    click(&ui, position);
    pump(&ui);
    assert_eq!(take(), ["sıra 0"]);
}
