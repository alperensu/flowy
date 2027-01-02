//! Flowfy düzenleri, Skia yazılım yüzeyinde ve yalnız örnek verilerle.
#![cfg(windows)]

#[path = "ornek/sahne.rs"]
mod sahne;

use std::cell::Cell;
use std::rc::Rc;

use flowy_app::{
    AppState, AudioState, DetailState, Flowfy, HomeState, LayoutSlots, MenuState, NowPlayingView,
    NowState, OptionSheet, Page, Pages, Phone, SearchState, Settings, SettingsState, Theme,
};
use i_slint_backend_testing::{ElementHandle, ElementQuery};
use sahne::*;
use slint::platform::Key;
use slint::{Color, ComponentHandle, Image, SharedString};

#[test]
fn flowfy_shots() {
    let s = kur(flowy_app::flowfy::onizle, "FLOWY_FLOWFY_DIR");
    assert_eq!(s.ui.global::<LayoutSlots>().get_gezinme(), 7);

    masaustu(&s);
    davranis(&s);
    telefon(&s);

    // Tema değişince açık raf ve kutular geride kalmaz.
    let f = s.ui.global::<Flowfy>();
    f.set_raf(1);
    f.set_logo(true);
    s.ui.global::<Phone>().set_enabled(false);
    s.ui.global::<Phone>().set_active(false);
    s.otur();
    s.ui.global::<Theme>().set_kind(0);
    s.otur();
    assert_eq!(f.get_raf(), -1);
    assert!(!f.get_logo());
    println!("{} başsız Flowfy görüntüsü", s.adet.get());

    *s.dizin.borrow_mut() = klasor("FLOWY_SIMSIYAH_DIR");
    s.ui.global::<Theme>().set_siyah(true);
    simsiyah(&s);
}

/// Flowfy'nin ardından aynı sahneler Simsiyah'ta: yerleşim Klasik, yüzeyler siyah.
fn simsiyah(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    let now = s.ui.global::<NowState>();
    let phone = s.ui.global::<Phone>();
    let sesler = s.ui.global::<AudioState>();
    let ss = s.ui.global::<SettingsState>();
    ayar.set_titlebar(true);
    ss.set_theme_picker(true);
    ss.set_category(0);
    s.calan();
    s.liste();
    app.set_panel_open(false);
    s.sayfa(Page::Home);
    for (w, h) in [(640, 680), (900, 800), (1280, 800), (1920, 1080)] {
        s.cek(&format!("masa-ana-{w}"), w, h);
    }
    s.sayfa(Page::Playlist);
    for w in [640, 1280] {
        s.cek(&format!("masa-liste-{w}"), w, 800);
    }
    siralama(s, 0, "masa");
    app.set_panel_open(true);
    s.cek("masa-liste-panel", 1280, 800);
    app.set_panel_open(false);
    menu(s, 700.0, 300.0);
    s.cek("masa-menu", 1280, 800);
    s.ui.global::<MenuState>().set_open(false);
    now.set_chords_enabled(true);
    s.sayfa(Page::NowPlaying);
    s.cek("masa-calan", 1280, 800);
    now.set_panel_tab(1);
    sesler.set_tune_open(true);
    s.cek("masa-akor", 1280, 800);
    sesler.set_tune_open(false);
    now.set_panel_tab(0);
    now.set_fullscreen(true);
    s.cek("masa-soz-tam", 1280, 800);
    now.set_fullscreen(false);
    arama(s);
    s.sayfa(Page::Search);
    s.cek("masa-arama", 1280, 800);
    s.ui.global::<SearchState>().set_status(0);
    for (p, ad) in [
        (Page::Search, "ara"),
        (Page::Library, "kitaplik"),
        (Page::Artist, "sanatci"),
        (Page::Statistics, "istatistik"),
        (Page::Settings, "ayarlar"),
    ] {
        s.sayfa(p);
        s.cek(&format!("masa-{ad}"), 1280, 800);
    }
    // Açılır liste siyah zeminde, çizgili açılır.
    s.bas("Dil");
    s.cek("masa-ayar-dil", 1280, 800);
    s.sayfa(Page::Home);
    s.otur();

    phone.set_enabled(true);
    phone.set_active(true);
    ayar.set_titlebar(false);
    for (w, h) in [(360, 780), (390, 844), (800, 360)] {
        phone.set_landscape(w > h);
        phone.set_now_open(false);
        for (p, ad) in [
            (Page::Home, "ana"),
            (Page::Playlist, "liste"),
            (Page::Search, "ara"),
            (Page::Library, "kitaplik"),
            (Page::Settings, "ayarlar"),
        ] {
            s.sayfa(p);
            s.cek(&format!("tel-{ad}-{w}"), w, h);
        }
        phone.set_now_open(true);
        s.cek(&format!("tel-calan-{w}"), w, h);
        now.set_fullscreen(true);
        s.cek(&format!("tel-sozler-{w}"), w, h);
        now.set_fullscreen(false);
        sesler.set_tune_open(true);
        s.cek(&format!("tel-hiz-{w}"), w, h);
        sesler.set_tune_open(false);
        phone.set_now_open(false);
    }
    phone.set_landscape(false);
    s.sayfa(Page::Playlist);
    menu(s, 0.0, 0.0);
    s.cek("tel-menu", 390, 844);
    s.ui.global::<MenuState>().set_open(false);
}

fn masaustu(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    let ev = s.ui.global::<HomeState>();
    let now = s.ui.global::<NowState>();
    let pages = s.ui.global::<Pages>();
    app.set_panel_open(true);
    s.sayfa(Page::Home);
    for (w, h) in [
        (640, 680),
        (900, 800),
        (1280, 800),
        (1920, 1080),
        (1280, 640),
    ] {
        s.cek(&format!("masa-ana-{w}x{h}"), w, h);
        for ad in ["Şarkı konumu", "Duraklat", "Ana sayfa", "Ayarlar"] {
            assert!(s.var(ad), "{w}x{h}: denetim yok: {ad}");
        }
    }
    s.boyut(640, 680);
    s.otur();
    s.sigar(&["Önceki", "Duraklat", "Sonraki"]);
    ayar.set_text_scale(1.2);
    s.cek("masa-ana-120", 1280, 800);
    s.cek("masa-ana-640-120", 640, 680);
    s.sigar(&["Önceki", "Duraklat", "Sonraki"]);
    ayar.set_text_scale(1.0);

    let mut uzun = app.get_now();
    uzun.title =
        "Sabah Işığında Uzun Bir Yol ve Sonra Deniz Kenarına Doğru Yürüdüğümüz O Gün".into();
    uzun.artist = "Büyük Ev Ablukada ve Uzun Adlı Bir Topluluk".into();
    uzun.track_key = "uzun".into();
    app.set_now(uzun);
    s.cek("masa-uzun-ad", 1280, 800);
    app.set_has_cover(false);
    app.set_cover(Image::default());
    s.cek("masa-kapaksiz", 1280, 800);
    s.calan();
    s.ui.global::<Theme>()
        .set_cover_color(Color::from_rgb_u8(0xff, 0xf3, 0xde));
    s.cek("masa-parlak", 1280, 800);
    s.calan();
    pages.set_offline(true);
    s.cek("masa-cevrimdisi", 1280, 800);
    pages.set_offline(false);
    app.set_now(NowPlayingView::default());
    s.cek("masa-sarkisiz", 1280, 800);
    assert!(
        !s.var("Yeniden dene"),
        "raflar yüklüyken yeniden deneme yok"
    );
    s.calan();
    for (durum, ad) in [(0, "yukleniyor"), (2, "hata"), (3, "bos"), (4, "secici")] {
        ev.set_status(durum);
        ev.set_message(
            if durum == 2 {
                "Örnek bağlantı hatası"
            } else {
                ""
            }
            .into(),
        );
        s.cek(&format!("masa-{ad}"), 1280, 800);
        if durum == 2 {
            assert!(
                s.var("Yeniden dene"),
                "parça yüklüyken yeniden deneme erişilir"
            );
        }
    }
    ev.set_status(1);

    s.sayfa(Page::Playlist);
    s.cek("masa-liste-panel", 1280, 800);
    app.set_panel_open(false);
    for w in [640, 900, 1280, 1920] {
        s.cek(&format!("masa-liste-{w}"), w, 800);
        assert!(s.var("Dönence, Barış Manço"), "listede şarkı satırı yok");
    }
    let d = s.ui.global::<DetailState>();
    d.set_title("Sabah Işığında Uzun Bir Yol ve Deniz Kenarı Şarkıları".into());
    s.cek("masa-liste-uzun", 1280, 800);
    d.set_has_art(false);
    d.set_art(Image::default());
    d.set_tint(Color::from_argb_u8(0, 0, 0, 0));
    s.cek("masa-liste-kapaksiz", 1280, 800);
    s.liste();
    d.set_tint(Color::from_rgb_u8(0xff, 0xf3, 0xde));
    s.cek("masa-liste-parlak", 1280, 800);
    s.liste();
    d.set_tracks(model(Vec::new()));
    s.cek("masa-liste-bos", 1280, 800);
    d.set_status(0);
    s.cek("masa-liste-yukleniyor", 1280, 800);
    d.set_status(2);
    d.set_message("Örnek bağlantı hatası".into());
    s.cek("masa-liste-hata", 1280, 800);
    assert!(s.var("Yeniden dene"));
    s.liste();

    app.set_panel_open(true);
    now.set_chords_enabled(true);
    s.sayfa(Page::NowPlaying);
    s.cek("masa-soz", 1280, 800);
    now.set_lyrics_kind(2);
    now.set_plain_lines(model(vec!["Zamansız sözler".into(), "İkinci satır".into()]));
    s.cek("masa-soz-zamansiz", 1280, 800);
    now.set_lyrics_kind(1);
    now.set_panel_tab(1);
    s.ui.global::<AudioState>().set_tune_open(true);
    s.cek("masa-akor", 1280, 800);
    s.ui.global::<AudioState>().set_tune_open(false);
    now.set_panel_tab(0);
    now.set_chords_enabled(false);
    now.set_fullscreen(true);
    s.cek("masa-soz-tam", 1280, 800);
    now.set_fullscreen(false);

    arama(s);
    s.sayfa(Page::Search);
    s.cek("masa-arama-panel", 1280, 800);
    app.set_panel_open(false);
    s.ui.global::<SearchState>().set_text("duman".into());
    s.cek("masa-arama", 1280, 800);
    s.ui.global::<SearchState>().set_text("".into());
    s.ui.global::<SearchState>().set_status(0);
    s.cek("masa-arama-bos", 1280, 800);
    for (p, ad) in [
        (Page::Library, "kitaplik"),
        (Page::Artist, "sanatci"),
        (Page::Statistics, "istatistik"),
        (Page::Settings, "ayarlar"),
    ] {
        s.sayfa(p);
        s.cek(&format!("masa-{ad}"), 1280, 800);
    }
    s.sayfa(Page::Playlist);
    menu(s, 700.0, 300.0);
    s.cek("masa-menu", 1280, 800);
    s.ui.global::<MenuState>().set_open(false);
}

/// İncelemede bulunan davranış hataları geri gelmesin.
fn davranis(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let now = s.ui.global::<NowState>();
    let ses = s.ui.global::<AudioState>();
    let ayar = s.ui.global::<SettingsState>();
    let f = s.ui.global::<Flowfy>();
    let sayac = |kur: &dyn Fn(Rc<Cell<u32>>)| {
        let n = Rc::new(Cell::new(0));
        kur(n.clone());
        n
    };
    let cal = sayac(&|n| app.on_toggle_play(move || n.set(n.get() + 1)));
    let panel = sayac(&|n| app.on_toggle_panel(move || n.set(n.get() + 1)));
    let esc = [SharedString::from(Key::Escape)];
    let bosluk = [SharedString::from(" ")];
    app.set_panel_open(false);
    s.boyut(1280, 800);
    s.sayfa(Page::Home);
    s.otur();

    // Şarkı kırpma: menüden istenince açık gelir, sonraki açılışta kapalı satırdır.
    ses.set_song_trim_start_text("0:12".into());
    ses.set_song_trim_end_text("3:40".into());
    ses.set_song_trim_active(true);
    ses.set_show_trim(true);
    ses.set_tune_open(true);
    s.cek("masa-kirpma", 1280, 800);
    assert!(!ses.get_show_trim());
    for ad in ["Başlangıcı şimdiye ayarla", "Kırpmayı sıfırla"] {
        assert!(s.acik(ad), "{ad}");
    }
    ses.set_tune_open(false);
    s.otur();
    ses.set_tune_open(true);
    s.otur();
    assert!(s.var("Şarkı kırpma") && !s.var("Kırpmayı sıfırla"));
    ses.set_song_trim_active(false);

    // Kutu Esc, dış tıklama ya da bir satırıyla kapanınca kısayollar yaşar (Klasik'te de).
    for tema in [7, 0] {
        s.ui.global::<Theme>().set_kind(tema);
        s.sayfa(Page::Home);
        ses.set_tune_open(false);
        s.otur();
        for yol in ["esc", "dis", "satir"] {
            cal.set(0);
            ses.set_tune_open(true);
            s.otur();
            match yol {
                "esc" => s.tus(&esc),
                "dis" => s.tikla(300.0, 300.0),
                _ => {
                    s.bas("Uyku zamanlayıcısı");
                    s.ui.global::<OptionSheet>().set_open(false);
                    s.otur();
                }
            }
            assert!(!ses.get_tune_open(), "{tema} {yol}");
            s.tus(&bosluk);
            assert_eq!(cal.get(), 1, "{tema} {yol}: boşluk çal/duraklat'a ulaşmadı");
        }
    }

    // Ayarlar'a atlama eski aramayı siler ve doğru bölümü açar; bütün temalarda.
    ayar.on_search({
        let w = s.ui.as_weak();
        move |q| {
            w.unwrap()
                .global::<SettingsState>()
                .set_searching(!q.is_empty())
        }
    });
    for tema in [0, 1, 2, 3, 7] {
        s.ui.global::<Theme>().set_kind(tema);
        for acikken in [false, true] {
            s.sayfa(if acikken { Page::Settings } else { Page::Home });
            s.otur();
            ayar.set_category(0);
            ayar.set_query("dil".into());
            ayar.set_searching(true);
            ayar.invoke_aim(3);
            s.sayfa(Page::Settings);
            s.cek(&format!("masa-atlama-{tema}"), 1280, 800);
            assert!(!ayar.get_searching() && ayar.get_query().is_empty());
            assert_eq!((ayar.get_category(), ayar.get_phone_target()), (3, -1));
            // Bölümün ilk satırı görünür: arama kutusu sayfanın üstündedir.
            let kutu = ElementQuery::from_root(&s.ui)
                .match_descendants()
                .match_accessible_label("Ayar ara")
                .find_first()
                .expect("ayar arama kutusu");
            let y = kutu.absolute_position().y;
            assert!((0.0..500.0).contains(&y), "{tema}: bölüm görünmüyor, {y}");
        }
    }
    s.sayfa(Page::Home);
    ayar.set_query("dil".into());
    ayar.set_searching(true);
    s.otur();
    s.bas("Birlikte dinle");
    assert_eq!((ayar.get_category(), ayar.get_searching()), (10, false));

    // Dar pencerede ses ve araç kutuları dışarı tıklayınca kapanır: sayfa, üst çubuk, çalar.
    for (w, ad) in [(1000, "Ses"), (680, "Diğer araçlar")] {
        s.boyut(w, 700);
        s.sayfa(Page::Home);
        s.otur();
        let acik = || f.get_ses() || f.get_araclar();
        for (x, y) in [(400.0, 400.0), (200.0, 60.0), (70.0, 622.0)] {
            if ad == "Ses" {
                f.set_ses(true);
            } else {
                f.set_araclar(true);
            }
            s.otur();
            assert!(acik());
            s.tikla(x, y);
            assert!(!acik(), "{ad}: {x},{y}");
        }
    }

    // Kütüphane sayfası bütün genişliktedir: panel düğmesi, kapak ve kısayol orada kapalıdır.
    s.boyut(1280, 800);
    s.sayfa(Page::Home);
    s.otur();
    assert!(s.acik("Şimdi çalan panelini aç"));
    s.bas("Şimdi çalan panelini aç");
    assert_eq!(panel.get(), 1);
    s.sayfa(Page::Library);
    s.otur();
    assert!(!s.acik("Şimdi çalan panelini aç"));
    s.bas("Şimdi çalan panelini aç");
    let (ctrl, shift, alt) = (Key::Control.into(), Key::Shift.into(), Key::Alt.into());
    s.tus(&[ctrl, SharedString::from(Key::Shift), "n".into()]);
    assert_eq!(panel.get(), 1);

    // Daraltma kısayolu çizilen 300 px'ten sayar.
    s.sayfa(Page::Home);
    app.set_panel_open(true);
    app.set_panel_width(360.0);
    s.otur();
    s.tus(&[alt, shift, Key::LeftArrow.into()]);
    assert_eq!(app.get_panel_width(), 280.0);
    app.set_panel_width(336.0);
    s.tus(&[Key::Alt.into(), Key::Shift.into(), Key::RightArrow.into()]);
    assert_eq!(app.get_panel_width(), 361.0);
    app.set_panel_width(360.0);
    app.set_panel_open(false);

    // Yerel müzik sayfasında klasör ekleme ve yeniden tarama ⋯ menüsündedir.
    let d = s.ui.global::<DetailState>();
    let tur = d.get_kind();
    d.set_kind("locallib".into());
    s.sayfa(Page::Playlist);
    s.otur();
    s.bas("Diğer seçenekler");
    let secenek = s.ui.global::<OptionSheet>();
    assert!(secenek.get_open());
    assert_eq!(secenek.get_owner(), "local-files");
    secenek.set_open(false);
    d.set_kind(tur);
    s.liste();

    // Sütun adına tıklayınca sıralanır; kaydırınca başlık üst çubuğun altına yapışır.
    siralama(s, 7, "masa");

    // Büyük pencere, en küçük pencere ve %120 yazı.
    now.set_chords_enabled(true);
    arama(s);
    for (ad, w, h, olcek) in [
        ("tam", 2560, 1380, 1.0),
        ("kucuk", 640, 600, 1.0),
        ("kucuk-120", 640, 600, 1.2),
        ("120", 1280, 800, 1.2),
    ] {
        s.ui.global::<Settings>().set_text_scale(olcek);
        for (p, sayfa) in [
            (Page::Home, "ana"),
            (Page::Playlist, "liste"),
            (Page::NowPlaying, "soz"),
            (Page::Search, "arama"),
            (Page::Library, "kitaplik"),
            (Page::Settings, "ayarlar"),
        ] {
            s.sayfa(p);
            s.cek(&format!("boy-{ad}-{sayfa}"), w, h);
            s.sigar(&["Önceki", "Duraklat", "Sonraki"]);
        }
        ses.set_show_trim(true);
        ses.set_tune_open(true);
        s.cek(&format!("boy-{ad}-hiz"), w, h);
        ses.set_tune_open(false);
    }
    s.ui.global::<Settings>().set_text_scale(1.0);
    now.set_chords_enabled(false);
    app.set_panel_open(true);
    s.boyut(1280, 800);
    s.sayfa(Page::Home);

    // Ortak kuyruk çekmecesi: geçmiş görünürken sıra silinmez.
    app.set_queue_open(true);
    s.otur();
    gecmiste_sira_silinmez(s);
    app.set_queue_open(false);
    s.otur();
}

/// Oynatma satırındaki komşu düğmelerin ortaları en az 43,5 px ayrıdır ve satır pencerede kalır.
fn dugmeler_ayri(s: &Sahne, bilgi: &str, boy: f32) {
    let satir = [
        &["Karıştırma açık", "Karıştırma kapalı", "Akıllı karıştır"][..],
        &["Önceki"],
        &["Duraklat"],
        &["Sonraki"],
        &["Tekrarla", "Tek şarkıyı tekrarla", "Tekrarı kapat"],
    ]
    .map(|adlar| {
        adlar
            .iter()
            .flat_map(|ad| ElementHandle::find_by_accessible_label(&s.ui, ad))
            .map(|e| {
                let (p, b) = (e.absolute_position(), e.size());
                (p.x + b.width / 2.0, p.y + b.height, b.height)
            })
            .max_by(|a, b| a.2.total_cmp(&b.2))
            .unwrap_or_else(|| panic!("{bilgi}: {adlar:?} yok"))
    });
    assert!(
        satir.windows(2).all(|c| c[1].0 - c[0].0 >= 43.5),
        "{bilgi}: düğmeler sıkışık: {satir:?}"
    );
    assert!(
        satir.iter().all(|k| k.1 <= boy + 0.5),
        "{bilgi}: pencereden taşıyor: {satir:?}"
    );
}

fn telefon(s: &Sahne) {
    let phone = s.ui.global::<Phone>();
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    let ev = s.ui.global::<HomeState>();
    let now = s.ui.global::<NowState>();
    let pages = s.ui.global::<Pages>();
    phone.set_enabled(true);
    phone.set_active(true);
    ayar.set_titlebar(false);
    s.calan();
    s.liste();
    now.set_chords_enabled(true);
    for (w, h) in [(360, 780), (390, 844), (430, 900), (800, 360)] {
        phone.set_landscape(w > h);
        phone.set_now_open(false);
        s.sayfa(Page::Home);
        s.cek(&format!("tel-ana-{w}"), w, h);
        for ad in ["Ana sayfa", "Ara", "Kütüphane", "Oluştur", "Ayarlar"] {
            assert!(s.var(ad), "{w}: denetim yok: {ad}");
        }
        phone.set_now_open(true);
        s.cek(&format!("tel-calan-{w}"), w, h);
        assert!(s.var("Hız ve ton"), "{w}: hız düğmesi yok");
        s.ui.global::<AudioState>().set_tune_open(true);
        s.cek(&format!("tel-hiz-{w}"), w, h);
        s.ui.global::<AudioState>().set_tune_open(false);
        now.set_fullscreen(true);
        s.cek(&format!("tel-sozler-{w}"), w, h);
        now.set_panel_tab(1);
        s.cek(&format!("tel-akor-{w}"), w, h);
        now.set_panel_tab(0);
        now.set_fullscreen(false);
        phone.set_now_open(false);
        s.sayfa(Page::Playlist);
        s.cek(&format!("tel-liste-{w}"), w, h);
        s.sayfa(Page::Library);
        s.cek(&format!("tel-kitaplik-{w}"), w, h);
        arama(s);
        s.ui.global::<SearchState>().set_tab(0);
        s.sayfa(Page::Search);
        s.cek(&format!("tel-arama-sonuc-{w}"), w, h);
        s.ui.global::<SearchState>().set_status(0);
        s.cek(&format!("tel-ara-{w}"), w, h);
    }
    phone.set_landscape(false);

    // Listenin ⋯ sayfası: arama, sıralama ve düzenleme buradadır.
    s.sayfa(Page::Playlist);
    s.boyut(390, 844);
    s.otur();
    s.bas("Diğer seçenekler");
    let sayfa = s.ui.global::<OptionSheet>();
    assert_eq!(sayfa.get_owner(), "flowfy-list");
    s.cek("tel-liste-secenek", 390, 844);
    sayfa.invoke_pick(0);
    s.otur();
    assert!(s.ui.global::<DetailState>().get_filter_open());
    s.cek("tel-liste-arama", 390, 844);
    s.ui.global::<DetailState>().set_filter_open(false);
    s.ui.global::<DetailState>().set_editing(true);
    s.cek("tel-liste-duzenle", 390, 844);
    s.ui.global::<DetailState>().set_editing(false);
    menu(s, 0.0, 0.0);
    s.cek("tel-menu", 390, 844);
    s.ui.global::<MenuState>().set_open(false);

    // 120 % yazı.
    ayar.set_text_scale(1.2);
    for (p, ad) in [
        (Page::Home, "ana"),
        (Page::Playlist, "liste"),
        (Page::Library, "kitaplik"),
        (Page::Search, "ara"),
        (Page::Settings, "ayarlar"),
    ] {
        s.sayfa(p);
        s.cek(&format!("tel-{ad}-120"), 360, 780);
    }
    phone.set_now_open(true);
    s.cek("tel-calan-120", 360, 780);
    now.set_fullscreen(true);
    s.cek("tel-sozler-120", 360, 780);
    now.set_fullscreen(false);
    let ses = s.ui.global::<AudioState>();
    ses.set_show_trim(true);
    ses.set_tune_open(true);
    s.cek("tel-kirpma-120", 360, 780);
    ses.set_tune_open(false);
    phone.set_landscape(true);
    s.cek("tel-calan-yatay-120", 800, 360);
    // Bölünmüş ekran: dar yatay düzende oynatma düğmeleri üst üste binmez.
    for (w, h) in [(360, 340), (480, 360)] {
        for olcek in [1.0, 1.2] {
            ayar.set_text_scale(olcek);
            s.cek(&format!("tel-calan-dar-{w}x{h}-{olcek}"), w, h);
            dugmeler_ayri(s, &format!("{w}x{h} {olcek}"), h as f32);
        }
    }
    phone.set_landscape(false);
    ayar.set_text_scale(1.0);

    // Durumlar.
    pages.set_offline(true);
    s.cek("tel-calan-cevrimdisi", 390, 844);
    assert!(s.var("Çevrimdışı"), "çalan sayfasında bağlantı uyarısı yok");
    pages.set_offline(false);
    app.set_has_cover(false);
    app.set_cover(Image::default());
    s.cek("tel-calan-kapaksiz", 390, 844);
    s.calan();
    // Belli bir bölüm için açılan Ayarlar listede değil o bölümde başlar; sonraki açılış listedir.
    let ayar = s.ui.global::<SettingsState>();
    phone.set_now_open(false);
    s.sayfa(Page::Library);
    s.otur();
    ayar.invoke_aim(10);
    s.sayfa(Page::Settings);
    s.otur();
    assert_eq!((ayar.get_phone_section(), ayar.get_category()), (10, 10));
    s.cek("tel-ayar-baglantilar", 390, 844);
    ayar.invoke_aim(14);
    s.otur();
    assert_eq!(ayar.get_phone_section(), 14);
    s.sayfa(Page::Library);
    s.otur();
    s.sayfa(Page::Settings);
    s.otur();
    assert_eq!(ayar.get_phone_section(), -1);
    // Tema çipleri dar ekranda ve büyük yazıda pencerenin içinde kalır.
    ayar.set_theme_picker(true);
    ayar.invoke_aim(0);
    s.otur();
    for olcek in [1.0, 1.2] {
        s.ui.global::<Settings>().set_text_scale(olcek);
        s.cek(&format!("tel-ayar-tema-{olcek}"), 360, 780);
        for ad in ["Plakçı", "Klasik", "Sinema", "Hi-Fi", "Simsiyah", "Flowfy"] {
            s.sigar(&[ad]);
        }
    }
    s.ui.global::<Settings>().set_text_scale(1.0);
    s.sayfa(Page::Home);
    phone.set_now_open(true);
    s.calan();
    s.ui.global::<Theme>()
        .set_cover_color(Color::from_rgb_u8(0xff, 0xf3, 0xde));
    s.cek("tel-calan-parlak", 390, 844);
    s.calan();
    let mut uzun = app.get_now();
    uzun.title =
        "Sabah Işığında Uzun Bir Yol ve Sonra Deniz Kenarına Doğru Yürüdüğümüz O Gün".into();
    uzun.artist = "Büyük Ev Ablukada ve Uzun Adlı Bir Topluluk".into();
    uzun.track_key = "uzun".into();
    app.set_now(uzun);
    s.cek("tel-calan-uzun", 360, 780);
    phone.set_now_open(false);
    s.ui.global::<DetailState>()
        .set_title("Sabah Işığında Uzun Bir Yol ve Deniz Kenarı Şarkıları".into());
    s.sayfa(Page::Playlist);
    s.cek("tel-liste-uzun", 360, 780);
    s.liste();
    phone.set_now_open(true);
    s.calan();
    now.set_lyrics_kind(2);
    now.set_plain_lines(model(vec!["Zamansız sözler".into(), "İkinci satır".into()]));
    now.set_fullscreen(true);
    s.cek("tel-sozler-zamansiz", 390, 844);
    now.set_fullscreen(false);
    s.calan();
    phone.set_now_open(false);
    s.sayfa(Page::Home);
    for (durum, ad) in [(0, "yukleniyor"), (2, "hata"), (3, "bos"), (4, "secici")] {
        ev.set_status(durum);
        ev.set_message(
            if durum == 2 {
                "Örnek bağlantı hatası"
            } else {
                ""
            }
            .into(),
        );
        s.cek(&format!("tel-{ad}"), 390, 844);
        if durum == 2 {
            assert!(s.var("Yeniden dene"));
        }
    }
    ev.set_status(1);
    s.ui.global::<DetailState>().set_tracks(model(Vec::new()));
    s.sayfa(Page::Playlist);
    s.cek("tel-liste-bos", 390, 844);
    s.liste();
    app.set_now(NowPlayingView::default());
    s.sayfa(Page::Home);
    s.cek("tel-sarkisiz", 390, 844);
    s.calan();
}
