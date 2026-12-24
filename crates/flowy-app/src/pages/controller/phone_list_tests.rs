//! Telefon liste sayfası: aşağı çekince açılan arama, çip şeridi, başlıktaki eylemler. Gerçek
//! uygulama penceresi; hareketler basma, taşıma ve bırakma olaylarıyla verilir.

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, mock_elapsed_time};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{LogicalPosition, LogicalSize, Rgba8Pixel, SharedPixelBuffer};

use super::detail_refresh_tests::{LIKED, Rig, songs};
use super::*;

const SORT: &str = "Sırala: Eklenme tarihi ↑";

fn event(r: &Rig, e: WindowEvent) {
    r.ui.window().dispatch_event(e);
}

/// Parmak `from`dan `to`ya 16 ms'lik adımlarla gider; bırakmadan önce `held` çağrılır.
fn drag_with(r: &Rig, from: (f32, f32), to: (f32, f32), held: impl FnOnce(&Rig)) {
    let button = PointerEventButton::Left;
    let at =
        |t: f32| LogicalPosition::new(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
    event(
        r,
        WindowEvent::PointerPressed {
            position: at(0.0),
            button,
        },
    );
    for i in 1..=10 {
        mock_elapsed_time(Duration::from_millis(16));
        event(
            r,
            WindowEvent::PointerMoved {
                position: at(i as f32 / 10.0),
            },
        );
    }
    held(r);
    event(
        r,
        WindowEvent::PointerReleased {
            position: at(1.0),
            button,
        },
    );
    r.settle();
}

fn drag(r: &Rig, from: (f32, f32), to: (f32, f32)) {
    drag_with(r, from, to, |_| {});
}

fn tap(r: &Rig, h: &ElementHandle) {
    let (p, s) = (h.absolute_position(), h.size());
    let c = (p.x + s.width / 2.0, p.y + s.height / 2.0);
    let button = PointerEventButton::Left;
    let position = LogicalPosition::new(c.0, c.1);
    event(r, WindowEvent::PointerPressed { position, button });
    mock_elapsed_time(Duration::from_millis(120));
    event(r, WindowEvent::PointerReleased { position, button });
    r.settle();
}

fn find(r: &Rig, role: AccessibleRole, label: &str) -> Option<ElementHandle> {
    ElementQuery::from_root(&r.ui)
        .match_descendants()
        .match_accessible_role(role)
        .match_accessible_label(label)
        .find_all()
        .into_iter()
        // Satırların düğmeleri aynı adı taşıyabilir: en üstteki sayfanınkidir.
        .min_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y))
}

fn button(r: &Rig, label: &str) -> Option<ElementHandle> {
    find(r, AccessibleRole::Button, label)
}

fn chip(r: &Rig, label: &str) -> ElementHandle {
    button(r, label).unwrap_or_else(|| panic!("çip yok: {label}"))
}

fn field(r: &Rig) -> Option<ElementHandle> {
    find(r, AccessibleRole::TextInput, "Listede ara")
}

fn open(r: &Rig) -> bool {
    r.ui.global::<DetailState>().get_filter_open()
}

fn header_y(r: &Rig) -> f32 {
    chip(r, SORT).absolute_position().y
}

fn rig(n: usize) -> Rig {
    let r = Rig::open(songs(n));
    slint::select_bundled_translation("tr").unwrap();
    r.settle();
    r
}

#[test]
fn a_short_pull_springs_back_and_a_long_one_opens_the_search() {
    pull_opens(200);
}

#[test]
fn a_one_song_list_opens_its_search_the_same_way() {
    pull_opens(1);
}

fn pull_opens(n: usize) {
    {
        let r = rig(n);
        let rest = header_y(&r);
        assert!(!open(&r) && field(&r).is_none(), "arama kapalı başlar");
        drag_with(&r, (195.0, 300.0), (195.0, 340.0), |r| {
            let moved = header_y(r) - rest;
            assert!(
                (30.0..34.0).contains(&moved),
                "parmağı izlemedi: {moved} ({n} şarkı)"
            );
        });
        assert!(!open(&r));
        assert_eq!(header_y(&r), rest, "geri yaylanmadı");

        drag(&r, (195.0, 300.0), (195.0, 400.0));
        assert!(open(&r), "uzun çekiş açmadı ({n} şarkı)");
        assert_eq!(header_y(&r), rest + 116.0);
        let f = field(&r).expect("arama kutusu");
        assert!(f.absolute_position().y > 24.0 + 56.0);
        // Klavye dokununca açılır: çekmek odak vermez.
        assert!(chip(&r, SORT).size().height >= 44.0);
        assert!(button(&r, "Aramayı kapat").is_none());
    }
}

#[test]
fn scrolling_hides_an_empty_search_but_never_a_used_one() {
    let mut r = rig(200);
    drag(&r, (195.0, 300.0), (195.0, 420.0));
    assert!(open(&r));
    drag(&r, (195.0, 600.0), (195.0, 480.0));
    assert!(!open(&r) && field(&r).is_none(), "boş arama kapanmadı");

    r.scroll(-5000.0);
    drag(&r, (195.0, 300.0), (195.0, 420.0));
    tap(&r, &field(&r).unwrap());
    // Odakta: başlık çekilir, kutu durur, ilk şarkı hemen kutunun altındadır.
    assert_eq!(r.first(), ("Şarkı 000".to_string(), 140.0));
    assert!(button(&r, SORT).is_none(), "başlık yazarken durdu");
    r.scroll(900.0);
    assert!(open(&r) && field(&r).is_some(), "odaktayken kayboldu");

    r.ui.global::<DetailState>()
        .set_filter_query("şarkı 1".into());
    r.settle();
    assert_eq!(r.first().0, "Şarkı 100");
    r.scroll(1500.0);
    assert!(field(&r).is_some(), "yazı varken kayboldu");
    assert!(r.first().0.as_str() > "Şarkı 105", "sonuçlar kaydırılamadı");
    // Tazeleme aramayı ve konumu bozmaz.
    let seen = r.first();
    r.refresh();
    r.arrive(songs(200));
    assert_eq!(r.first(), seen);

    tap(&r, &button(&r, "Aramayı kapat").unwrap());
    let d = r.ui.global::<DetailState>();
    assert!(!open(&r) && d.get_filter_query().is_empty());
    assert!(field(&r).is_none());
    assert!(button(&r, SORT).is_some(), "başlık dönmedi");
    assert_eq!(r.first().0, "Şarkı 000");
    // Yeniden açınca kutu odaklı sayılmaz.
    drag(&r, (195.0, 300.0), (195.0, 420.0));
    assert!(open(&r) && button(&r, SORT).is_some());
}

#[test]
fn the_search_chip_and_the_back_key_open_and_close_the_search() {
    let r = rig(500);
    tap(&r, &chip(&r, "Listede ara"));
    assert!(open(&r));
    assert!(button(&r, "Aramayı kapat").is_none(), "çip klavyeyi açtı");
    r.ui.global::<DetailState>()
        .set_filter_query("ŞARKI 49".into());
    r.settle();
    let mut found: Vec<_> = r.rows().into_iter().map(|(t, _)| t).collect();
    found.dedup();
    let want: Vec<_> = (490..500).map(|n| format!("Şarkı {n}")).collect();
    assert!(want.starts_with(&found) && found.len() > 5, "{found:?}");
    r.ui.global::<DetailState>().set_filter_query("yok".into());
    r.settle();
    assert!(r.rows().is_empty());
    assert!(
        ElementQuery::from_root(&r.ui)
            .match_descendants()
            .match_accessible_label("Bu listede eşleşen şarkı yok")
            .find_first()
            .is_some()
    );

    event(
        &r,
        WindowEvent::KeyPressed {
            text: slint::platform::Key::Back.into(),
        },
    );
    r.settle();
    assert!(!open(&r));
    assert_eq!(r.first().0, "Şarkı 000");
}

#[test]
fn an_ordinary_scroll_and_a_mid_list_pull_do_not_open_the_search() {
    let mut r = rig(200);
    drag(&r, (195.0, 700.0), (195.0, 200.0));
    let y = r.first();
    assert!(y.0.as_str() > "Şarkı 001", "parmakla kaymadı: {y:?}");
    drag(&r, (195.0, 300.0), (195.0, 420.0));
    assert!(!open(&r), "liste ortasında arama açıldı");
    // Konum tazelemede korunur (yüksek başlık).
    r.scroll(300.0);
    let seen = r.first();
    r.refresh();
    r.arrive(songs(200));
    assert_eq!(r.first(), seen);
}

/// Yerel listenin çip şeridi: yana kayar, sayfayı kaydırmaz, aramayı açmaz ve yerinde kalır.
#[test]
fn swiping_the_chips_moves_only_the_chips() {
    let mut r = rig(120);
    let d = r.ui.global::<DetailState>();
    d.set_local(true);
    r.settle();
    // Şeridin dışında kalan çip sorguda çıkmaz: konum görünen bir çipten okunur.
    let at_chip = |r: &Rig, label: &str| {
        let p = chip(r, label).absolute_position();
        (p.x, p.y)
    };
    let at = |r: &Rig| at_chip(r, "Listede ara");
    let start = at(&r);
    let y = start.1 + 22.0;
    // Eğik hareket: 100 sola, 30 aşağı.
    drag(&r, (300.0, y), (200.0, y + 30.0));
    let moved = at(&r);
    assert!(moved.0 < start.0 - 90.0, "çipler kaymadı: {moved:?}");
    assert_eq!(moved.1, start.1, "sayfa kaydı");
    assert!(!open(&r), "arama açıldı");
    // Sona kadar.
    for _ in 0..4 {
        drag(&r, (330.0, y), (60.0, y));
    }
    let at = |r: &Rig| at_chip(r, "Yinelenenleri bul");
    let end = at(&r);
    let last = chip(&r, "Yinelenenleri bul");
    let right = last.absolute_position().x + last.size().width;
    assert!(
        (right - 370.0).abs() < 1.0,
        "son çip kenarda değil: {right}"
    );
    // Arka plan tazelemesi ve başlığın ekrandan çıkıp dönmesi yerini bozmaz.
    r.refresh();
    r.ui.global::<DetailState>().set_local(true);
    r.settle();
    assert_eq!(at(&r), end);
    r.scroll(4000.0);
    r.scroll(-6000.0);
    assert_eq!(at(&r), end);
    // Şeritten başlayan dikey hareket yine sayfayı kaydırır.
    drag(&r, (195.0, y), (195.0, y - 200.0));
    let now = button(&r, "Yinelenenleri bul").map(|h| h.absolute_position().y);
    assert!(now.is_none_or(|y| y < end.1 - 150.0), "sayfa kaymadı");
}

/// Hangi çip hangi listede: olmayan eylemin çipi hiç yoktur.
#[test]
fn every_kind_of_list_shows_only_the_chips_that_work_there() {
    const RENAME: &str = "Yeniden adlandır";
    const ENRICH: &str = "Listeyi zenginleştir";
    const TWINS: &str = "Yinelenenleri bul";
    const SEARCH: &str = "Listede ara";
    let r = rig(3);
    // Bütün çipler görünsün diye geniş (dikey) pencere.
    r.ui.window().set_size(LogicalSize::new(1400.0, 1900.0));
    let d = r.ui.global::<DetailState>();
    let all = [RENAME, ENRICH, TWINS, SEARCH, "Klasör ekle", "Yeniden tara"];
    // tür, yerel, hesaptan düzenlenebilir, sırala çipi, diğerleri
    let cases: [(&str, bool, bool, Option<&str>, &[&str]); 8] = [
        (
            "playlist",
            true,
            false,
            Some(SORT),
            &[RENAME, ENRICH, TWINS, SEARCH],
        ),
        ("liked", false, false, Some(SORT), &[SEARCH]),
        (
            "album",
            false,
            false,
            Some("Sırala: Özel sıra ↑"),
            &[SEARCH],
        ),
        ("lanhost", false, false, None, &[SEARCH]),
        ("lanhost", false, true, None, &[RENAME, SEARCH]),
        ("smart", false, false, None, &[SEARCH]),
        ("playlist", false, false, None, &[SEARCH]),
        (
            "locallib",
            false,
            false,
            Some("Sırala: Son eklenen ↑"),
            &[SEARCH, "Klasör ekle", "Yeniden tara"],
        ),
    ];
    for (kind, local, edit, sort, chips) in cases {
        d.set_kind(kind.into());
        d.set_local(local);
        d.set_account_edit(edit);
        r.settle();
        let ctx = format!("{kind} yerel={local} düzenle={edit}");
        match sort {
            Some(s) => assert!(button(&r, s).is_some(), "{ctx}: {s}"),
            None => assert!(
                ["Eklenme tarihi", "Özel sıra", "Son eklenen"]
                    .iter()
                    .all(|n| button(&r, &format!("Sırala: {n} ↑")).is_none()),
                "{ctx}: sıralama çipi olmamalı"
            ),
        }
        for c in all {
            assert_eq!(button(&r, c).is_some(), chips.contains(&c), "{ctx}: {c}");
        }
        // Menü düğmesi yalnız menüsü olan listede.
        assert_eq!(
            find(&r, AccessibleRole::Button, "Diğer seçenekler")
                .is_some_and(|h| h.absolute_position().y < 90.0),
            kind != "locallib" && (kind != "lanhost" || edit),
            "{ctx}: menü"
        );
    }
    // Sıralama seçilince çip seçili görünür.
    d.set_kind("playlist".into());
    d.set_local(true);
    r.settle();
    assert_eq!(chip(&r, SORT).accessible_checked(), Some(false));
    d.set_sort_field(1);
    d.set_sort_descending(true);
    r.settle();
    assert_eq!(chip(&r, "Sırala: Ad ↓").accessible_checked(), Some(true));
    // 360 dp'de kaydırmadan tamamı görünür.
    d.set_sort_field(0);
    d.set_sort_descending(false);
    r.ui.window().set_size(LogicalSize::new(360.0, 640.0));
    r.settle();
    let s = chip(&r, SORT);
    assert!(s.absolute_position().x >= 0.0 && s.absolute_position().x + s.size().width < 320.0);
}

/// Başlıktaki eylemler çalışır; kaydırınca çal düğmesi üst çubukta kalır.
#[test]
fn the_header_actions_are_reachable_at_the_top_and_after_scrolling() {
    let r = rig(200);
    let d = r.ui.global::<DetailState>();
    d.set_local(true);
    d.set_can_pin(true);
    d.set_dl_visible(true);
    d.set_dl_label("İndir".into());
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = |name: &'static str| {
        let s = seen.clone();
        move || s.borrow_mut().push(name)
    };
    d.on_play_all(log("çal"));
    d.on_shuffle_all(log("karıştır"));
    d.on_toggle_pin(log("sabitle"));
    d.on_rename(log("ad"));
    d.on_find_duplicates(log("yinelenen"));
    let (dl, more) = (log("indir"), log("menü"));
    d.on_dl_click(move |_, _| dl());
    d.on_more_menu(move |_, _| more());
    r.settle();
    for label in ["Karıştırarak çal", "İndir", "Sabitle"] {
        tap(&r, &chip(&r, label));
    }
    tap(&r, &chip(&r, "Diğer seçenekler"));
    let play = |r: &Rig| {
        ElementQuery::from_root(&r.ui)
            .match_descendants()
            .match_accessible_role(AccessibleRole::Button)
            .match_accessible_label("Oynat")
            .find_all()
            .into_iter()
            // Sayfanınkiler: 56 px (başlık) ve 40 px (üst çubuk).
            .filter(|h| h.accessible_enabled() == Some(true) && h.absolute_position().y < 700.0)
            .filter(|h| [56.0, 40.0].contains(&h.size().width))
            .fold(Vec::<ElementHandle>::new(), |mut v, h| {
                if v.iter()
                    .all(|o| o.absolute_position() != h.absolute_position())
                {
                    v.push(h);
                }
                v
            })
    };
    let top = play(&r);
    assert_eq!(top.len(), 1, "tek çal düğmesi");
    tap(&r, &top[0]);
    r.scroll(2500.0);
    let bar = play(&r);
    assert_eq!(bar.len(), 1, "üst çubukta çal düğmesi yok");
    assert!(bar[0].absolute_position().y < 24.0 + 56.0);
    assert!(
        bar[0].absolute_position().y >= 24.0,
        "durum çubuğunun altında"
    );
    tap(&r, &bar[0]);
    // Çubuğun altından geçen satırların da "⋯" düğmesi var: sayfanınki 44 px'tir.
    let menu = ElementQuery::from_root(&r.ui)
        .match_descendants()
        .match_accessible_label("Diğer seçenekler")
        .find_all()
        .into_iter()
        .find(|h| h.size().width == 44.0)
        .expect("üst çubukta menü yok");
    tap(&r, &menu);
    assert_eq!(
        *seen.borrow(),
        ["karıştır", "indir", "sabitle", "menü", "çal", "çal", "menü"]
    );
}

fn pixels(px: u32) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    Some(SharedPixelBuffer::new(px, px))
}

/// Telefonda kapak büyük boyda istenir; aynı adresin küçük sonucu onun yerine geçmez, büyüğü
/// alınamazsa her zamanki boya düşer.
#[test]
fn a_small_result_for_the_same_address_never_replaces_the_large_cover() {
    let mut r = rig(3);
    r.p.phone_art = true;
    let url = "https://lh3.googleusercontent.com/abc=w480-h480-l90-rj";
    let show = |r: &mut Rig| {
        let mut vm = local_vm("Çalma listesi", "Beğenilen şarkılar", songs(3));
        vm.art_url = url.into();
        r.p.detail_loaded(r.p.route_gen, Page::Playlist, vm);
    };
    show(&mut r);
    let (big, px) = crate::pages::phone_detail_art(url);
    assert_eq!(
        (big.as_str(), px),
        (
            "https://lh3.googleusercontent.com/abc=w800-h800-l90-rj",
            800
        )
    );
    let result = |url: &str, px: u32, ok: bool| crate::images::ThumbResult {
        url: url.into(),
        px,
        buffer: if ok { pixels(px) } else { None },
        accent: Some((200, 120, 90)),
    };
    r.p.on_thumb(result(&big, 800, true));
    let art = |r: &Rig| r.ui.global::<DetailState>().get_art().size().width;
    assert_eq!(art(&r), 800);
    assert_eq!(r.ui.global::<DetailState>().get_tint().red(), 200);
    for px in [72, 128, 160, 480, 512] {
        r.p.on_thumb(result(&big, px, true));
        r.p.on_thumb(result(url, px, true));
        assert_eq!(art(&r), 800, "{px} px sonuç büyük kapağın yerine geçti");
    }

    // Çevrimdışı: büyüğü yok, her zamanki boy.
    r.p.reset_detail(Page::Playlist, LIKED);
    show(&mut r);
    r.p.on_thumb(result(&big, 800, false));
    r.p.on_thumb(result(url, 480, true));
    assert_eq!(art(&r), 480);
}

#[test]
fn a_mosaic_keeps_its_sharp_parts_and_a_single_cover_grows() {
    use crate::images::mosaic_key;
    let u = |n: usize| format!("https://lh3.googleusercontent.com/{n}=w480-h480-l90-rj");
    let four = mosaic_key(480, &[u(1), u(2), u(3), u(4)]);
    assert_eq!(crate::pages::phone_detail_art(&four), (four.clone(), 800));
    let one = mosaic_key(480, &[u(1)]);
    assert_eq!(
        crate::pages::phone_detail_art(&one).0,
        "https://lh3.googleusercontent.com/1=w800-h800-l90-rj"
    );
}
