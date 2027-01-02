//! Flowtube düzenleri, Skia yazılım yüzeyinde ve yalnız örnek verilerle.
#![cfg(windows)]

#[path = "ornek/sahne.rs"]
mod sahne;

use std::cell::Cell;
use std::panic::AssertUnwindSafe;
use std::rc::Rc;

use flowy_app::{
    AppState, ArtistLink, AudioState, CardItem, DetailState, Drag, Flowtube, HandoffState,
    HomeState, LayoutSlots, MenuState, NowPlayingView, NowState, OptionSheet, Page, Pages, Phone,
    Plakci, SearchState, Settings, SettingsState, Shelf, Theme,
};
use i_slint_backend_testing::{ElementHandle, ElementQuery};
use sahne::*;
use slint::platform::{Key, WindowEvent};
use slint::{Color, ComponentHandle, Image, LogicalPosition, SharedString};

#[test]
fn flowtube_shots() {
    let s = kur(flowy_app::flowtube::onizle, "FLOWY_FLOWTUBE_DIR");
    assert_eq!(s.ui.global::<LayoutSlots>().get_gezinme(), 9);
    s.ui.global::<NowState>()
        .set_album("Belki Alışman Lazım".into());
    s.ui.global::<HomeState>().set_shelves(raflar());
    sira(&s);
    s.ui.global::<SearchState>().set_opened(s.kartlar(3));
    // Bir bölüm kırılsa da ötekiler koşar ve kareleri çıkar; sonunda hepsi bildirilir.
    let mut kirik = Vec::new();
    for (ad, bolum) in [
        ("masaüstü", masaustu as fn(&Sahne)),
        ("davranış", davranis),
        ("telefon", telefon),
        ("kısa telefon", kisa_telefon),
        ("telefon seçimi", telefon_secim),
        ("telefon durumları", telefon_durum),
    ] {
        println!("bölüm: {ad}");
        if std::panic::catch_unwind(AssertUnwindSafe(|| bolum(&s))).is_err() {
            kirik.push(ad);
        }
    }
    assert!(kirik.is_empty(), "kırılan bölümler: {kirik:?}");

    // Tema değişince açık kutular geride kalmaz.
    let f = s.ui.global::<Flowtube>();
    s.ui.global::<Phone>().set_enabled(false);
    s.ui.global::<Phone>().set_active(false);
    s.otur();
    f.set_araclar(true);
    s.ui.global::<Theme>().set_kind(0);
    s.otur();
    assert!(!f.get_araclar());
    println!("{} başsız Flowtube görüntüsü", s.adet.get());
}

/// Taslaktaki ana sayfa: karışık kartlı ilk raf, şarkılardan oluşan ikinci raf.
fn raflar() -> slint::ModelRc<Shelf> {
    let kart = |tur: &str, ad: &str, alt: &str, k: usize| CardItem {
        kind: tur.into(),
        id: ad.into(),
        title: ad.into(),
        subtitle: alt.into(),
        round: tur == "artist",
        art: kapak(k),
        ..Default::default()
    };
    let son = [
        ("album", "Dünya Yalan Söylüyor", "Albüm • mor ve ötesi", 11),
        ("local", "Gece yolu", "Çalma listesi • 48 şarkı", 10),
        (
            "playlist",
            "Günün karışımı",
            "Duman, Athena, Teoman ve başkaları",
            12,
        ),
        ("album", "Can Kırıkları", "Albüm • Şebnem Ferah", 7),
        ("artist", "Teoman", "Sanatçı", 15),
        ("album", "THE BOOK", "Albüm • YOASOBI", 13),
        ("album", "Ele Güne Karşı", "Albüm • MFÖ", 2),
    ];
    let sarkilar = |n: usize| {
        (0..n)
            .map(|i| {
                let s = SARKILAR[[0, 1, 7, 8, 9, 3, 4, 5, 6, 10, 11, 2][i % 12]];
                kart("track", s.0, &format!("{} • {}", s.1, s.2), s.4)
            })
            .collect::<Vec<_>>()
    };
    model(vec![
        Shelf {
            title: "Son çalınanlar".into(),
            items: model(
                son.iter()
                    .cycle()
                    .take(14)
                    .map(|k| kart(k.0, k.1, k.2, k.3))
                    .collect(),
            ),
        },
        Shelf {
            title: "Ülkende popüler".into(),
            items: model(sarkilar(20)),
        },
        Shelf {
            title: "Sana özel karışımlar".into(),
            items: model(son.iter().map(|k| kart(k.0, k.1, k.2, k.3)).collect()),
        },
    ])
}

fn uzun(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let mut uzun = app.get_now();
    uzun.title =
        "Sabah Işığında Uzun Bir Yol ve Sonra Deniz Kenarına Doğru Yürüdüğümüz O Gün".into();
    uzun.artist = "Büyük Ev Ablukada ve Uzun Adlı Bir Topluluk".into();
    uzun.artists = model(vec![ArtistLink {
        name: uzun.artist.clone(),
        id: "ornek-sanatci".into(),
    }]);
    uzun.track_key = "uzun".into();
    app.set_now(uzun);
}

fn masaustu(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    let ev = s.ui.global::<HomeState>();
    let now = s.ui.global::<NowState>();
    let d = s.ui.global::<DetailState>();
    let ses = s.ui.global::<AudioState>();
    let tube = s.ui.global::<Flowtube>();
    now.set_chords_enabled(true);
    s.sayfa(Page::Home);
    for (w, h) in [
        (640, 680),
        (900, 800),
        (1280, 800),
        (1920, 1080),
        (2560, 1380),
    ] {
        s.cek(&format!("masa-ana-{w}"), w, h);
        for ad in ["Şarkı konumu", "Duraklat", "Ana sayfa", "Ayarlar"] {
            assert!(s.var(ad), "{w}x{h}: denetim yok: {ad}");
        }
        s.sigar(&["Önceki", "Duraklat", "Sonraki"]);
    }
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
            assert!(s.var("Yeniden dene"));
        }
    }
    ev.set_status(1);
    uzun(s);
    s.cek("masa-uzun-ad", 1280, 800);
    app.set_has_cover(false);
    app.set_cover(Image::default());
    s.cek("masa-kapaksiz", 1280, 800);
    app.set_now(NowPlayingView::default());
    s.cek("masa-sarkisiz", 1280, 800);
    s.calan();
    s.ui.global::<Pages>().set_offline(true);
    s.cek("masa-cevrimdisi", 1280, 800);
    s.ui.global::<Pages>().set_offline(false);

    s.sayfa(Page::Playlist);
    for (w, h) in [(640, 680), (900, 800), (1280, 800), (1920, 1080)] {
        s.cek(&format!("masa-liste-{w}"), w, h);
        for ad in ["Listede ara", "Karıştırarak çal", "Diğer seçenekler"] {
            assert!(s.var(ad), "{w}x{h}: liste denetimi yok: {ad}");
        }
        assert!(s.var("Dönence, Barış Manço"), "listede şarkı satırı yok");
    }
    s.boyut(1280, 800);
    s.otur();
    s.bas("Listede ara");
    s.cek("masa-liste-ara", 1280, 800);
    s.bas("Aramayı kapat");
    d.set_title("Sabah Işığında Uzun Bir Yol ve Deniz Kenarı Şarkıları".into());
    d.set_has_art(false);
    d.set_art(Image::default());
    s.cek("masa-liste-uzun-kapaksiz", 1280, 800);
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
    menu(s, 958.0, 180.0);
    s.cek("masa-menu", 1280, 800);
    s.ui.global::<MenuState>().set_open(false);

    s.sayfa(Page::NowPlaying);
    for (i, ad) in [(0, "sira"), (1, "calan"), (2, "akor"), (3, "benzer")] {
        tube.invoke_calan_ac(i);
        for w in [640, 1280] {
            s.cek(&format!("masa-{ad}-{w}"), w, 800);
        }
    }
    s.cek("masa-calan-genis", 1920, 1080);
    tube.invoke_calan_ac(1);
    now.set_lyrics_kind(2);
    now.set_plain_lines(model(vec!["Zamansız sözler".into(), "İkinci satır".into()]));
    s.cek("masa-soz-zamansiz", 1280, 800);
    now.set_lyrics_kind(1);
    now.set_fullscreen(true);
    s.cek("masa-soz-tam", 1280, 800);
    now.set_fullscreen(false);
    ses.set_tune_open(true);
    s.cek("masa-hiz", 1280, 800);
    ses.set_tune_open(false);

    arama(s);
    s.sayfa(Page::Search);
    s.ui.global::<SearchState>().set_text("duman".into());
    s.cek("masa-ara-sekme", 1280, 800);
    s.ui.global::<SearchState>().set_tab(0);
    s.cek("masa-ara", 1280, 800);
    s.cek("masa-ara-640", 640, 680);
    s.ui.global::<SearchState>().set_text("".into());
    s.ui.global::<SearchState>().set_status(0);
    s.cek("masa-ara-bos", 1280, 800);
    for (p, ad) in [
        (Page::Library, "kitaplik"),
        (Page::Artist, "sanatci"),
        (Page::Statistics, "istatistik"),
        (Page::Settings, "ayarlar"),
    ] {
        s.sayfa(p);
        s.cek(&format!("masa-{ad}"), 1280, 800);
    }
    d.set_kind("album".into());
    d.set_eyebrow("Albüm".into());
    d.set_subtitle("Duman".into());
    d.set_artist_id("ornek-sanatci".into());
    d.set_local(false);
    s.sayfa(Page::Album);
    s.cek("masa-album", 1280, 800);
    d.set_subtitle("".into());
    d.set_artist_id("".into());
    s.liste();
    for (ad, w, h) in [("120", 1280, 800), ("kucuk-120", 640, 600)] {
        ayar.set_text_scale(1.2);
        for (p, sayfa) in [
            (Page::Home, "ana"),
            (Page::Playlist, "liste"),
            (Page::NowPlaying, "calan"),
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
    ayar.set_text_scale(1.0);
}

/// Etiketi verilen önekle başlayan, pencerede görünen ilk öğenin ortası.
fn yer(s: &Sahne, on_ek: &str) -> (f32, f32) {
    let aranan = on_ek.to_string();
    ElementQuery::from_root(&s.ui)
        .match_descendants()
        .match_predicate(move |h: &ElementHandle| {
            h.accessible_label().is_some_and(|l| l.starts_with(&aranan))
        })
        .find_all()
        .into_iter()
        .map(|h| (h.absolute_position(), h.size()))
        .find(|(p, b)| b.width > 0.0 && (0.0..800.0).contains(&p.y))
        .map(|(p, b)| (p.x + b.width / 2.0, p.y + b.height / 2.0))
        .unwrap_or_else(|| panic!("öğe yok: {on_ek}"))
}

/// Flowfy incelemesinde bulunan hatalar bu temada hiç çıkmasın.
fn davranis(s: &Sahne) {
    let app = s.ui.global::<AppState>();
    let ses = s.ui.global::<AudioState>();
    let ayar = s.ui.global::<SettingsState>();
    let d = s.ui.global::<DetailState>();
    let tube = s.ui.global::<Flowtube>();
    let secenek = s.ui.global::<OptionSheet>();
    let cal = Rc::new(Cell::new(0));
    app.on_toggle_play({
        let n = cal.clone();
        move || n.set(n.get() + 1)
    });
    let esc = [SharedString::from(Key::Escape)];
    let bosluk = [SharedString::from(" ")];
    s.boyut(1280, 800);
    s.sayfa(Page::Home);
    s.otur();

    // Geri düğmesi bir tanedir; dar pencerede büyüteç dokununca sağdaki araçların üstüne açılır.
    let say = |etiket: &str| {
        ElementHandle::find_by_accessible_label(&s.ui, etiket)
            .filter(|e| e.size().width > 1.0)
            .count()
    };
    assert_eq!(say("Geri"), 1);
    s.boyut(640, 720);
    s.otur();
    s.tikla(271.0, 32.0);
    s.otur();
    let ara = s.ui.global::<SearchState>();
    assert!(ara.get_ust_odak());
    s.cek("masa-640-arama", 640, 720);
    s.tus(&esc);
    // Arama yapılmışken de araçlar geri gelir, sorgu kalır; büyüteç kutuyu yeniden açar.
    ara.set_text("duman".into());
    s.sayfa(Page::Search);
    s.otur();
    assert!(say("Cihazlar") == 1 && say("Ayarlar") >= 1, "araçlar gizli");
    s.tikla(271.0, 32.0);
    assert!(ara.get_ust_odak() && say("Cihazlar") == 0);
    s.tus(&esc);
    assert!(!ara.get_ust_odak() && say("Cihazlar") == 1, "Esc toplamadı");
    assert_eq!(ara.get_text(), "duman");
    s.tikla(271.0, 32.0);
    assert!(ara.get_ust_odak());
    ara.set_touched(true);
    s.otur();
    assert!(!ara.get_ust_odak(), "sonuçlara geçince kutu açık kaldı");
    ara.set_touched(false);
    ara.set_text("".into());
    s.sayfa(Page::Home);
    s.boyut(1280, 800);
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
    ses.set_tune_open(false);

    // Kutular Esc ve dış tıklamayla kapanır, ardından kısayollar yaşar.
    for yol in ["esc", "dis"] {
        cal.set(0);
        ses.set_tune_open(true);
        s.otur();
        if yol == "esc" {
            s.tus(&esc);
        } else {
            s.tikla(640.0, 400.0);
        }
        assert!(!ses.get_tune_open(), "{yol}");
        s.tus(&bosluk);
        assert_eq!(cal.get(), 1, "{yol}: boşluk çal/duraklat'a ulaşmadı");
    }
    for (w, ad) in [(1000, "ses"), (640, "araclar"), (900, "cekmece")] {
        s.boyut(w, 700);
        s.sayfa(Page::Home);
        s.otur();
        let acik = || tube.get_ses() || tube.get_araclar() || tube.get_cekmece();
        for (x, y) in [(500.0, 400.0), (600.0, 60.0)] {
            match ad {
                "ses" => tube.set_ses(true),
                "araclar" => tube.set_araclar(true),
                _ => tube.set_cekmece(true),
            }
            s.cek(&format!("masa-kutu-{ad}"), w, 700);
            assert!(acik());
            s.tikla(x, y);
            assert!(!acik(), "{ad}: {x},{y}");
        }
    }

    // Ayarlar'a atlama eski aramayı siler ve doğru bölümü açar.
    ayar.on_search({
        let w = s.ui.as_weak();
        move |q| {
            w.unwrap()
                .global::<SettingsState>()
                .set_searching(!q.is_empty())
        }
    });
    s.boyut(1280, 800);
    for acikken in [false, true] {
        s.sayfa(if acikken { Page::Settings } else { Page::Home });
        s.otur();
        ayar.set_category(0);
        ayar.set_query("dil".into());
        ayar.set_searching(true);
        ayar.invoke_aim(3);
        s.sayfa(Page::Settings);
        s.cek("masa-atlama", 1280, 800);
        assert!(!ayar.get_searching() && ayar.get_query().is_empty());
        assert_eq!((ayar.get_category(), ayar.get_phone_target()), (3, -1));
    }

    println!("adım: sıralama");
    // Sıralama: ad ve yön aynı kutudadır.
    let istenen: Rc<Cell<Option<(i32, bool)>>> = Rc::default();
    d.on_change_sort({
        let n = istenen.clone();
        move |alan, azalan| n.set(Some((alan, azalan)))
    });
    s.liste();
    s.sayfa(Page::Playlist);
    s.otur();
    let (x, y) = yer(s, "Sırala: ");
    s.tikla(x, y);
    assert!(secenek.get_open());
    assert_eq!(secenek.get_owner(), "detail-sort");
    s.cek("masa-sirala", 1280, 800);
    secenek.invoke_pick(1);
    s.otur();
    assert_eq!(istenen.take(), Some((1, false)));
    secenek.invoke_pick(6);
    s.otur();
    assert_eq!(istenen.take(), Some((0, true)));
    secenek.set_open(false);

    println!("adım: sürükleme");
    // Sürükleme hedefleri: kenardaki liste, Beğenilenler, çalar ve çalan sayfasının sırası.
    let g = s.ui.global::<Drag>();
    let surukle = |x: f32, y: f32| {
        g.set_kind("track".into());
        g.set_list("detail".into());
        g.set_index(1);
        g.set_title("Dönence".into());
        g.set_subtitle("Barış Manço".into());
        g.set_count(1);
        g.set_active(true);
        g.set_x(x);
        g.set_y(y);
        g.set_over_queue(s.ui.invoke_autoscroll_over_queue(x, y));
        s.otur();
        g.get_target().to_string()
    };
    let birak = || {
        g.set_active(false);
        g.set_target("".into());
        g.set_owner("".into());
        g.set_gap(-1);
        g.set_over_queue(false);
        s.otur();
    };
    let (x, y) = yer(s, "Rock, ");
    assert_eq!(surukle(x, y), "playlist");
    assert_eq!(g.get_target_id(), "local:3");
    s.cek("masa-surukle", 1280, 800);
    birak();
    let (x, y) = yer(s, "Beğenilenler, ");
    assert_eq!(surukle(x, y), "liked");
    birak();
    assert_eq!(surukle(640.0, 764.0), "player");
    birak();
    s.sayfa(Page::NowPlaying);
    tube.invoke_calan_ac(0);
    s.otur();
    let (x, y) = (
        tube.get_sira_x() + tube.get_sira_w() / 2.0,
        tube.get_sira_y() + 300.0,
    );
    let hedef = surukle(x, y);
    s.cek("masa-surukle-sira", 1280, 800);
    assert!(
        !hedef.is_empty() && hedef != "player",
        "sıra hedefi: {hedef}"
    );
    birak();

    println!("adım: tam ekran ve sıra");
    // Sıradaki sekmesinden tam ekrana geçmek ya da paletin sırayı kapatması geri götürmez; Esc götürür.
    let geri = Rc::new(Cell::new(0));
    app.on_go_back({
        let n = geri.clone();
        move || n.set(n.get() + 1)
    });
    let now = s.ui.global::<NowState>();
    assert!(app.get_queue_open());
    gecmiste_sira_silinmez(s);
    app.set_queue_open(false);
    now.set_fullscreen(true);
    s.otur();
    assert!(!app.get_queue_open());
    // Söz sayfası odağı alır; çıkışta kabuk geri verir (bridge.rs: set_lyrics_fullscreen).
    now.set_fullscreen(false);
    app.invoke_restore_focus();
    s.otur();
    assert!(app.get_queue_open(), "sıra sekmesi boş kaldı");
    app.set_queue_open(false);
    s.otur();
    assert!(app.get_queue_open());
    assert_eq!(geri.get(), 0);
    s.tus(&esc);
    assert_eq!(geri.get(), 1);

    println!("adım: benzer");
    // Benzer sekmesi verisini ister, sayfadan çıkınca bırakır.
    let sekme = Rc::new(Cell::new(-1));
    s.ui.global::<Plakci>().on_sekme_degisti({
        let n = sekme.clone();
        move |i| n.set(i)
    });
    tube.invoke_calan_ac(3);
    s.otur();
    assert_eq!(sekme.get(), 3);
    s.sayfa(Page::Home);
    s.otur();
    assert_eq!(sekme.get(), 0);
    tube.invoke_calan_ac(1);
    s.sayfa(Page::Home);
    s.otur();
}

fn telefon(s: &Sahne) {
    let phone = s.ui.global::<Phone>();
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    let ev = s.ui.global::<HomeState>();
    let now = s.ui.global::<NowState>();
    let tube = s.ui.global::<Flowtube>();
    let ses = s.ui.global::<AudioState>();
    let ara = s.ui.global::<SearchState>();
    let d = s.ui.global::<DetailState>();
    phone.set_enabled(true);
    phone.set_active(true);
    ayar.set_titlebar(false);
    app.set_queue_open(false);
    s.calan();
    s.liste();
    d.set_automatic_status("".into());
    // 390x820: taslaktaki 844 px'ten 24 px'lik durum çubuğu çıkar.
    for (w, h) in [(360, 780), (390, 820), (430, 900), (800, 360)] {
        phone.set_landscape(w > h);
        phone.set_now_open(false);
        s.sayfa(Page::Home);
        s.cek(&format!("tel-ana-{w}"), w, h);
        for ad in ["Ana sayfa", "Ara", "Kütüphane", "İstatistikler", "Ayarlar"] {
            assert!(s.var(ad), "{w}: denetim yok: {ad}");
        }
        phone.set_now_open(true);
        s.cek(&format!("tel-calan-{w}"), w, h);
        for ad in ["Hız ve ton", "Sözler", "Akorlar", "Kuyruk", "Cihazlar"] {
            assert!(s.var(ad), "{w}: çalan sayfasında yok: {ad}");
        }
        // Dar ekranda "Benzer" hapı sağda kalır, yana kaydırılınca görünür (ağaçta yalnız görünen vardır).
        let (x, y) = yer(s, "Sözler");
        let kaydir = |delta_x: f32| {
            s.ui.window().dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(x, y),
                delta_x,
                delta_y: 0.0,
            });
            s.otur();
        };
        kaydir(-400.0);
        assert!(s.var("Benzer"), "{w}: Benzer yok");
        kaydir(400.0);
        ses.set_tune_open(true);
        s.cek(&format!("tel-hiz-{w}"), w, h);
        ses.set_tune_open(false);
        for (i, ad) in [(0, "sozler"), (1, "akor"), (2, "benzer")] {
            tube.invoke_soz_ac(i);
            now.set_fullscreen(true);
            s.cek(&format!("tel-{ad}-{w}"), w, h);
            now.set_fullscreen(false);
            s.otur();
        }
        assert!(!tube.get_tel_benzer());
        now.set_panel_tab(0);
        phone.set_now_open(false);
        app.set_queue_open(true);
        s.cek(&format!("tel-sira-{w}"), w, h);
        app.set_queue_open(false);
        s.sayfa(Page::Playlist);
        s.cek(&format!("tel-liste-{w}"), w, h);
        s.sayfa(Page::Library);
        s.cek(&format!("tel-kitaplik-{w}"), w, h);
        arama(s);
        ara.set_tab(0);
        s.sayfa(Page::Search);
        s.cek(&format!("tel-ara-sonuc-{w}"), w, h);
        ara.set_status(0);
        s.cek(&format!("tel-ara-{w}"), w, h);
        for (p, ad) in [
            (Page::Artist, "sanatci"),
            (Page::Statistics, "istatistik"),
            (Page::Settings, "ayarlar"),
        ] {
            s.sayfa(p);
            s.cek(&format!("tel-{ad}-{w}"), w, h);
        }
    }
    phone.set_landscape(false);
}

/// Telefon kipini ve örnek durumu baştan kurar; önceki bölüm yarıda kalmış olabilir.
fn telefon_kur(s: &Sahne) {
    let phone = s.ui.global::<Phone>();
    let now = s.ui.global::<NowState>();
    phone.set_enabled(true);
    phone.set_active(true);
    phone.set_now_open(false);
    now.set_fullscreen(false);
    now.set_panel_tab(0);
    s.ui.global::<AudioState>().set_tune_open(false);
    s.ui.global::<OptionSheet>().set_open(false);
    s.ui.global::<Settings>().set_titlebar(false);
    s.ui.global::<Settings>().set_text_scale(1.0);
    s.ui.global::<AppState>().set_queue_open(false);
    s.calan();
    s.liste();
    s.ui.global::<DetailState>().set_automatic_status("".into());
}

/// Kısa ekranda düğmeler üst üste binmez. Eni boyunu geçen pencerede (bölünmüş ekran) yatay düzen
/// açılır: sıra düğmesi oynatma satırının sağındadır, dikeyde sıra şeridi satırın altındadır.
fn kisa_telefon(s: &Sahne) {
    let phone = s.ui.global::<Phone>();
    let ayar = s.ui.global::<Settings>();
    telefon_kur(s);
    for (w, h, olcek) in [
        (360, 820, 1.0),
        (360, 480, 1.2),
        (360, 376, 1.0),
        (360, 376, 1.2),
        (360, 340, 1.0),
        (360, 340, 1.2),
        (480, 360, 1.2),
        (800, 360, 1.2),
    ] {
        s.sayfa(Page::Home);
        ayar.set_text_scale(olcek);
        phone.set_now_open(true);
        s.cek(&format!("tel-kisa-{w}x{h}-{olcek}"), w, h);
        // (sol, üst, en, boy)
        let kutu = |adlar: &[&str]| {
            adlar
                .iter()
                .flat_map(|ad| ElementHandle::find_by_accessible_label(&s.ui, ad))
                .map(|e| {
                    let (p, b) = (e.absolute_position(), e.size());
                    (p.x, p.y, b.width, b.height)
                })
                .max_by(|a, b| a.3.total_cmp(&b.3))
                .unwrap_or_else(|| panic!("{w}x{h} {olcek}: {adlar:?} yok"))
        };
        let satir = [
            kutu(&["Karıştırma açık", "Karıştırma kapalı", "Akıllı karıştır"]),
            kutu(&["Önceki"]),
            kutu(&["Duraklat"]),
            kutu(&["Sonraki"]),
            kutu(&["Tekrarla", "Tek şarkıyı tekrarla", "Tekrarı kapat"]),
        ];
        let orta = |k: &(f32, f32, f32, f32)| k.0 + k.2 / 2.0;
        for c in satir.windows(2) {
            assert!(
                orta(&c[1]) - orta(&c[0]) >= 43.5,
                "{w}x{h} {olcek}: düğmeler sıkışık: {satir:?}"
            );
        }
        let (cal, serit) = (satir[2], kutu(&["Kuyruk"]));
        if w > h {
            assert!(
                orta(&serit) - orta(&satir[4]) >= 43.5,
                "{w}x{h} {olcek}: {satir:?} {serit:?}"
            );
        } else {
            assert!(
                cal.1 + cal.3 <= serit.1 + 0.5,
                "{w}x{h} {olcek}: {cal:?} {serit:?}"
            );
        }
        for k in satir.iter().chain([&serit]) {
            assert!(
                k.1 + k.3 <= h as f32 + 0.5,
                "{w}x{h} {olcek}: pencereden taşıyor: {k:?}"
            );
        }
        phone.set_now_open(false);
    }
    ayar.set_text_scale(1.0);
}

/// Cihaz seçimi, listenin seçenekleri ve %120 yazı.
fn telefon_secim(s: &Sahne) {
    let phone = s.ui.global::<Phone>();
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    let now = s.ui.global::<NowState>();
    let ses = s.ui.global::<AudioState>();
    let d = s.ui.global::<DetailState>();
    telefon_kur(s);
    // "Bu cihazda devam et" seçimi mini çalarda, çalan ve söz sayfasında işlenir.
    let gidilen = Rc::new(Cell::new(None));
    app.on_navigate({
        let n = gidilen.clone();
        move |sayfa, _| n.set(Some(sayfa))
    });
    s.ui.global::<HandoffState>().on_sheet_pick(|i| i == 1);
    let secenek = s.ui.global::<OptionSheet>();
    for (acik, tam) in [(false, false), (true, false), (true, true)] {
        phone.set_now_open(acik);
        now.set_fullscreen(tam);
        s.otur();
        secenek.invoke_show(
            "handoff".into(),
            "".into(),
            model(vec!["A".into(), "B".into()]),
            -1,
        );
        secenek.invoke_pick(0);
        s.otur();
        assert_eq!(gidilen.take(), None);
        secenek.invoke_pick(1);
        s.otur();
        assert_eq!(gidilen.take(), Some(Page::Settings), "{acik} {tam}");
        secenek.set_open(false);
        now.set_fullscreen(false);
    }
    phone.set_now_open(false);

    // Listenin ⋮ sayfası: arama, sıralama ve düzenleme buradadır.
    s.sayfa(Page::Playlist);
    s.boyut(390, 820);
    s.otur();
    s.bas("Diğer seçenekler");
    let sayfa = s.ui.global::<OptionSheet>();
    assert_eq!(sayfa.get_owner(), "flowfy-list");
    s.cek("tel-liste-secenek", 390, 820);
    sayfa.invoke_pick(0);
    s.otur();
    assert!(d.get_filter_open());
    s.cek("tel-liste-arama", 390, 820);
    d.set_filter_open(false);
    d.set_editing(true);
    s.cek("tel-liste-duzenle", 390, 820);
    d.set_editing(false);
    menu(s, 0.0, 0.0);
    s.cek("tel-menu", 390, 820);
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
    ses.set_show_trim(true);
    ses.set_tune_open(true);
    s.cek("tel-kirpma-120", 360, 780);
    ses.set_tune_open(false);
    phone.set_landscape(true);
    s.cek("tel-calan-yatay-120", 800, 360);
    phone.set_landscape(false);
    ayar.set_text_scale(1.0);
}

/// Çevrimdışı, kapaksız, sözsüz, boş ve hatalı durumlar.
fn telefon_durum(s: &Sahne) {
    let phone = s.ui.global::<Phone>();
    let app = s.ui.global::<AppState>();
    let ayar = s.ui.global::<Settings>();
    let ev = s.ui.global::<HomeState>();
    let now = s.ui.global::<NowState>();
    let d = s.ui.global::<DetailState>();
    telefon_kur(s);
    // Durumlar.
    s.ui.global::<Pages>().set_offline(true);
    s.cek("tel-calan-cevrimdisi", 390, 820);
    assert!(s.var("Çevrimdışı"), "çalan sayfasında bağlantı uyarısı yok");
    s.ui.global::<Pages>().set_offline(false);
    app.set_has_cover(false);
    app.set_cover(Image::default());
    s.cek("tel-calan-kapaksiz", 390, 820);
    s.calan();
    s.ui.global::<Theme>()
        .set_cover_color(Color::from_rgb_u8(0xff, 0xf3, 0xde));
    s.cek("tel-calan-parlak", 390, 820);
    s.calan();
    uzun(s);
    s.cek("tel-calan-uzun", 360, 780);
    s.calan();
    now.set_lyrics_kind(3);
    now.set_fullscreen(true);
    s.cek("tel-sozler-yok", 390, 820);
    now.set_lyrics_kind(2);
    now.set_plain_lines(model(vec!["Zamansız sözler".into(), "İkinci satır".into()]));
    s.cek("tel-sozler-zamansiz", 390, 820);
    now.set_fullscreen(false);
    s.calan();
    phone.set_now_open(false);
    d.set_title("Sabah Işığında Uzun Bir Yol ve Deniz Kenarı Şarkıları".into());
    s.sayfa(Page::Playlist);
    s.cek("tel-liste-uzun", 360, 780);
    s.liste();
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
        s.cek(&format!("tel-{ad}"), 390, 820);
        if durum == 2 {
            assert!(s.var("Yeniden dene"));
        }
    }
    ev.set_status(1);
    d.set_tracks(model(Vec::new()));
    s.sayfa(Page::Playlist);
    s.cek("tel-liste-bos", 390, 820);
    s.liste();
    app.set_now(NowPlayingView::default());
    s.sayfa(Page::Home);
    s.cek("tel-sarkisiz", 390, 820);
    s.calan();

    // Tema adları dar ekranda ve büyük yazıda pencerenin içinde kalır.
    let ss = s.ui.global::<SettingsState>();
    ss.set_theme_picker(true);
    ss.invoke_aim(0);
    s.sayfa(Page::Settings);
    for olcek in [1.0, 1.2] {
        ayar.set_text_scale(olcek);
        s.cek(&format!("tel-ayar-tema-{olcek}"), 360, 780);
        for ad in ["Simsiyah", "Flowfy", "Flowtube"] {
            s.sigar(&[ad]);
        }
    }
    ayar.set_text_scale(1.0);
}
