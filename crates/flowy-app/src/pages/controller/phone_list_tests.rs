//! Telefon liste sayfası: aşağı çekince açılan arama, çip şeridi, başlıktaki eylemler. Gerçek
//! uygulama penceresi; hareketler basma, taşıma ve bırakma olaylarıyla verilir.

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, mock_elapsed_time};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{LogicalPosition, LogicalSize, Rgba8Pixel, SharedPixelBuffer};

use super::detail_refresh_tests::{LIKED, Rig, songs};
use super::*;

const SORT: &str = "Sırala: Eklenme tarihi ↑";
const LAN_SORT: &str = "Sırala: Liste sırası ↑";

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
fn android_back_closes_setup_overlays_before_moving_to_the_previous_step() {
    let r = rig(1);
    let setup = r.ui.global::<crate::SetupState>();
    setup.set_active(true);
    setup.set_step(2);
    let weak = r.ui.as_weak();
    setup.on_back(move || {
        let ui = weak.unwrap();
        let setup = ui.global::<crate::SetupState>();
        setup.set_step(setup.get_step() - 1);
    });
    let back = || {
        event(
            &r,
            WindowEvent::KeyPressed {
                text: slint::platform::Key::Back.into(),
            },
        );
        event(
            &r,
            WindowEvent::KeyReleased {
                text: slint::platform::Key::Back.into(),
            },
        );
        r.settle();
    };
    let picker = r.ui.global::<crate::PlaylistPicker>();
    picker.set_open(true);
    r.settle();
    back();
    assert!(!picker.get_open());
    assert_eq!(setup.get_step(), 2);
    back();
    assert_eq!(setup.get_step(), 1);
    back();
    assert!(setup.get_active());
    assert_eq!(setup.get_step(), 1);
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

type Case<'a> = (&'a str, bool, bool, bool, &'a str, &'a [&'a str]);

/// Klasik'te çip şeridinden kalkan her işlev sıralamanın yanında ya da "⋯" menüsündedir.
#[test]
fn klasik_keeps_every_removed_chip_in_the_icons_or_the_menu() {
    let r = rig(20);
    let d = r.ui.global::<DetailState>();
    let sheet = r.ui.global::<crate::OptionSheet>();
    d.set_status(1);
    // tür, yerel, düzenlenebilir, radyo, seçim sayfasının sahibi, beklenen satırlar
    let cases: [Case; 4] = [
        (
            "locallib",
            false,
            false,
            false,
            "local-files",
            &["Klasör ekle", "Yeniden tara"],
        ),
        (
            "playlist",
            true,
            false,
            false,
            "classic-list",
            &[
                "Ekle",
                "Düzenle",
                "Yeniden adlandır",
                "Yinelenenleri bul",
                "Listeyi zenginleştir",
                "Çalma listesini dışa aktar",
            ],
        ),
        (
            "lanhost",
            false,
            true,
            false,
            "classic-edit",
            &["Ekle", "Yeniden adlandır"],
        ),
        (
            "artist",
            false,
            false,
            true,
            "classic-radio",
            &["Sanatçı radyosu"],
        ),
    ];
    for (kind, local, edit, radio, owner, items) in cases {
        d.set_kind(kind.into());
        d.set_local(local);
        d.set_account_edit(edit);
        d.set_songs_edit(edit);
        d.set_can_radio(radio);
        r.settle();
        assert!(button(&r, "Listede ara").is_some(), "{kind}: arama");
        assert_eq!(
            button(&r, "Düzenle").is_some(),
            local || edit,
            "{kind}: kalem"
        );
        tap(&r, &chip(&r, "Diğer seçenekler"));
        assert_eq!(sheet.get_owner(), owner, "{kind}");
        for item in items {
            assert!(
                sheet.get_options().iter().any(|o| o.as_str() == *item),
                "{kind}: {item}"
            );
        }
        sheet.set_open(false);
        r.settle();
    }
}

/// Yerel listenin çip şeridi: yana kayar, sayfayı kaydırmaz, aramayı açmaz ve yerinde kalır.
#[test]
fn swiping_the_chips_moves_only_the_chips() {
    let mut r = rig(120);
    // Çip şeridi Klasik dışındaki temalardadır.
    r.ui.global::<crate::Theme>().set_kind(1);
    let d = r.ui.global::<DetailState>();
    d.set_local(true);
    r.settle();
    // Şeridin dışında kalan çip sorguda çıkmaz: konum görünen bir çipten okunur.
    let at_chip = |r: &Rig, label: &str| {
        let p = chip(r, label).absolute_position();
        (p.x, p.y)
    };
    let at = |r: &Rig| at_chip(r, "Düzenle");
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
    const ADD: &str = "Ekle";
    const EDIT: &str = "Düzenle";
    const SEARCH: &str = "Listede ara";
    let r = rig(3);
    // Çip şeridi Klasik dışındaki temalardadır; Klasik'in yerleri aşağıda ayrıca sınanır.
    r.ui.global::<crate::Theme>().set_kind(1);
    // Bütün çipler görünsün diye geniş (dikey) pencere.
    r.ui.window().set_size(LogicalSize::new(1400.0, 1900.0));
    let d = r.ui.global::<DetailState>();
    let all = [
        ADD,
        EDIT,
        RENAME,
        ENRICH,
        TWINS,
        SEARCH,
        "Klasör ekle",
        "Yeniden tara",
    ];
    // tür, yerel, hesaptan düzenlenebilir, sırala çipi, diğerleri
    type Case = (
        &'static str,
        bool,
        bool,
        Option<&'static str>,
        &'static [&'static str],
    );
    let cases: [Case; 8] = [
        (
            "playlist",
            true,
            false,
            Some(SORT),
            &[ADD, EDIT, SEARCH, RENAME, ENRICH, TWINS],
        ),
        ("liked", false, false, Some(SORT), &[SEARCH]),
        (
            "album",
            false,
            false,
            Some("Sırala: Özel sıra ↑"),
            &[SEARCH],
        ),
        ("lanhost", false, false, Some(LAN_SORT), &[SEARCH]),
        (
            "lanhost",
            false,
            true,
            Some(LAN_SORT),
            &[ADD, EDIT, SEARCH, RENAME],
        ),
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
        d.set_songs_edit(edit);
        r.settle();
        let ctx = format!("{kind} yerel={local} düzenle={edit}");
        match sort {
            Some(s) => assert!(button(&r, s).is_some(), "{ctx}: {s}"),
            None => assert!(
                ["Eklenme tarihi", "Özel sıra", "Son eklenen", "Liste sırası"]
                    .iter()
                    .all(|n| button(&r, &format!("Sırala: {n} ↑")).is_none()),
                "{ctx}: sıralama çipi olmamalı"
            ),
        }
        for c in all {
            assert_eq!(button(&r, c).is_some(), chips.contains(&c), "{ctx}: {c}");
        }
        // Sırası: önce sıralama, sonra listedeki gibi.
        let xs: Vec<f32> = sort
            .iter()
            .chain(chips)
            .map(|c| chip(&r, c).absolute_position().x)
            .collect();
        assert!(xs.is_sorted(), "{ctx}: çip sırası {xs:?}");
        // Menü düğmesi yalnız menüsü olan listede.
        assert_eq!(
            find(&r, AccessibleRole::Button, "Diğer seçenekler")
                .is_some_and(|h| h.absolute_position().y < 90.0),
            kind != "locallib" && (kind != "lanhost" || edit),
            "{ctx}: menü"
        );
    }
    // Bilgisayar yalnız ekleme ve çıkarmayı biliyorsa ad değiştirme çipi yoktur.
    d.set_kind("lanhost".into());
    d.set_local(false);
    d.set_account_edit(false);
    d.set_songs_edit(true);
    r.settle();
    assert!(button(&r, ADD).is_some() && button(&r, EDIT).is_some());
    assert!(button(&r, RENAME).is_none());
    d.set_songs_edit(false);
    // Boş kendi listesi: eklenebilir, düzenlenecek şarkı yoktur.
    let rows = d.get_tracks();
    d.set_kind("playlist".into());
    d.set_local(true);
    d.set_tracks(vec_model(Vec::new()));
    r.settle();
    assert!(button(&r, ADD).is_some() && button(&r, "Şarkı ekle").is_some());
    assert!(button(&r, EDIT).is_none() && button(&r, SEARCH).is_none());
    d.set_tracks(rows);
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
    // Klasik'te "⋯" önce listenin işlerini açar; sayfa menüsü son satırdadır.
    let page_menu = |r: &Rig| {
        let sheet = r.ui.global::<crate::OptionSheet>();
        assert_eq!(sheet.get_owner(), "classic-list");
        r.settle();
        let row = ElementQuery::from_root(&r.ui)
            .match_descendants()
            .match_accessible_role(AccessibleRole::Checkbox)
            .match_accessible_label("Diğer seçenekler")
            .find_all()
            .into_iter()
            .next()
            .expect("seçim satırı yok");
        tap(r, &row);
        r.settle();
        assert!(!sheet.get_open(), "seçim sayfası kapanmadı");
    };
    tap(&r, &chip(&r, "Diğer seçenekler"));
    page_menu(&r);
    let play = |r: &Rig| {
        ElementQuery::from_root(&r.ui)
            .match_descendants()
            .match_accessible_role(AccessibleRole::Button)
            .match_predicate(|h: &ElementHandle| {
                h.accessible_label()
                    .is_some_and(|l| l == "Çal" || l == "Oynat")
            })
            .find_all()
            .into_iter()
            // Sayfanınkiler: 48 px (başlıktaki "Çal") ve 40 px (üst çubuk).
            .filter(|h| h.accessible_enabled() == Some(true) && h.absolute_position().y < 700.0)
            .filter(|h| [48.0, 40.0].contains(&h.size().height))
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
    page_menu(&r);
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
        fallback: false,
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

// --- Düzenleme kipi ve "Bu listeye ekle" ---

/// Deposu olan yerel liste sayfası; depo işleri `run` ile elle yürütülür.
struct Own {
    r: Rig,
    st: flowy_store::Store,
    id: i64,
}

impl Own {
    fn open(n: usize, sort: PlaylistSort) -> Own {
        let mut r = rig(3);
        let st = flowy_store::Store::open_in_memory().unwrap();
        let id = st
            .create_playlist_with_tracks("Liste", None, &songs(n))
            .unwrap();
        r.ui.global::<AppState>()
            .set_route_id(format!("local:{id}").into());
        r.p.route_changed();
        let mut o = Own { r, st, id };
        o.load(sort);
        o
    }

    /// Depodaki liste sayfaya gelir (`fetch_detail` yanıtı).
    fn load(&mut self, sort: PlaylistSort) {
        let sort = self.r.p.local_view.as_ref().map_or(sort, |v| v.sort);
        self.r.p.local_view = Some(LocalPlaylistView {
            name: "Liste".into(),
            entries: self.st.playlist_entries(self.id).unwrap(),
            sort,
            rows: Vec::new(),
        });
        self.r.p.show_local_playlist();
        self.r.settle();
    }

    fn run(&self) {
        for job in self.r.jobs.try_iter() {
            job(&self.st);
        }
    }

    fn stored(&self) -> Vec<String> {
        let v = self.st.playlist_tracks(self.id).unwrap();
        v.into_iter().map(|t| t.id).collect()
    }

    fn shown(&self) -> Vec<String> {
        self.r.p.lists["detail"]
            .iter()
            .map(|t| t.id.clone())
            .collect()
    }

    fn saved_sort(&self) -> Option<PlaylistSort> {
        self.st.get(&sort_setting(self.id))
    }
}

const BY_TITLE_DOWN: PlaylistSort = PlaylistSort {
    field: SortField::Title,
    descending: true,
};

fn grip(r: &Rig, title: &str) -> ElementHandle {
    find(
        r,
        AccessibleRole::Slider,
        &format!("Sırasını değiştir: {title}"),
    )
    .unwrap_or_else(|| panic!("tutamaç yok: {title}"))
}

fn center(h: &ElementHandle) -> (f32, f32) {
    let (p, s) = (h.absolute_position(), h.size());
    (p.x + s.width / 2.0, p.y + s.height / 2.0)
}

type Calls = std::rc::Rc<std::cell::RefCell<Vec<String>>>;

/// Sayfadan gelen düzenleme çağrıları (kipin açılıp kapanması gerçekten uygulanır).
fn edit_calls(r: &Rig) -> Calls {
    let calls = Calls::default();
    let d = r.ui.global::<DetailState>();
    let (weak, c) = (r.ui.as_weak(), calls.clone());
    d.on_edit_songs(move |on| {
        c.borrow_mut().push(format!("kip {on}"));
        weak.unwrap().global::<DetailState>().set_editing(on);
    });
    let c = calls.clone();
    d.on_edit_remove(move |i, key| c.borrow_mut().push(format!("çıkar {i} {key}")));
    let c = calls.clone();
    d.on_edit_grab(move |i, _| c.borrow_mut().push(format!("tut {i}")));
    let c = calls.clone();
    d.on_edit_drop(move |gap| c.borrow_mut().push(format!("bırak {gap}")));
    calls
}

#[test]
fn the_edit_mode_drags_by_the_handle_removes_by_the_minus_and_keeps_its_place() {
    let mut r = rig(60);
    let calls = edit_calls(&r);
    // Düzenleme hakkı bilgisayar listesindeki gibi tazelemede yerinde kalır.
    r.ui.global::<DetailState>().set_songs_edit(true);
    r.ui.global::<DetailState>().set_account_edit(true);
    r.settle();
    r.scroll(120.0);
    let seen = r.first();
    tap(&r, &chip(&r, "Düzenle"));
    assert_eq!(*calls.borrow(), ["kip true"]);
    assert_eq!(r.first(), seen, "kipe girince liste oynadı");
    assert!(button(&r, SORT).is_none(), "düzenlerken çipler durdu");
    assert!(button(&r, "Bitti").unwrap().size().height >= 44.0);
    calls.borrow_mut().clear();

    // Tutamaç: 1. satır iki satır aşağı. Liste kaymaz.
    let from = center(&grip(&r, "Şarkı 001"));
    let pitch = center(&grip(&r, "Şarkı 002")).1 - from.1;
    drag(&r, from, (from.0, from.1 + 2.0 * pitch + 4.0));
    assert_eq!(*calls.borrow(), ["tut 1", "bırak 4"]);
    assert_eq!(r.first(), seen, "sürüklerken liste kaydı");
    assert!(!open(&r));
    calls.borrow_mut().clear();
    // Yukarı, ilk satırın önüne.
    let from = center(&grip(&r, "Şarkı 003"));
    let top = center(&grip(&r, "Şarkı 000"));
    drag(&r, from, (from.0, top.1 - 20.0));
    assert_eq!(*calls.borrow(), ["tut 3", "bırak 0"]);
    calls.borrow_mut().clear();

    // Alt kenarda bekleyince liste kayar ve satır ekranda olmayan bir yere bırakılabilir.
    let from = center(&grip(&r, "Şarkı 002"));
    drag_with(&r, from, (from.0, 800.0), |_| {
        for _ in 0..200 {
            mock_elapsed_time(Duration::from_millis(16));
        }
    });
    let got = calls.borrow().clone();
    assert_eq!(got[0], "tut 2");
    let gap: usize = got[1].strip_prefix("bırak ").unwrap().parse().unwrap();
    assert!(gap > 20, "liste kaymadı: {got:?}");
    calls.borrow_mut().clear();

    // Satırın kendisinden sürüklemek listeyi kaydırır; dokunmak çalmaz.
    let y = r.first();
    drag(&r, (180.0, 300.0), (180.0, 500.0));
    // Bırakınca akan kaydırma dursun.
    for _ in 0..8 {
        r.settle();
    }
    assert_ne!(r.first(), y);
    assert!(calls.borrow().is_empty());

    // Çıkarma düğmesi satırın anahtarını taşır; tazeleme kipi ve yeri bozmaz.
    let seen = r.first();
    r.refresh();
    r.arrive(songs(60));
    r.settle();
    assert_eq!(r.first(), seen);
    assert!(r.ui.global::<DetailState>().get_editing());
    let n: usize = seen.0.trim_start_matches("Şarkı ").parse().unwrap();
    let minus = chip(&r, &format!("Listeden çıkar: {}", seen.0));
    tap(&r, &minus);
    assert_eq!(*calls.borrow(), [format!("çıkar {n} yt:v{n}")]);
    // Çift dokunuş ikinci şarkıyı çıkarmaz; kısa süre sonra düğme yine çalışır.
    calls.borrow_mut().clear();
    let (x, y) = center(&minus);
    let (position, button) = (LogicalPosition::new(x, y), PointerEventButton::Left);
    for _ in 0..2 {
        event(&r, WindowEvent::PointerPressed { position, button });
        mock_elapsed_time(Duration::from_millis(60));
        event(&r, WindowEvent::PointerReleased { position, button });
        mock_elapsed_time(Duration::from_millis(60));
    }
    assert_eq!(calls.borrow().len(), 1);
    r.settle();
    calls.borrow_mut().clear();

    // Android Geri önce kipi kapatır.
    event(
        &r,
        WindowEvent::KeyPressed {
            text: slint::platform::Key::Back.into(),
        },
    );
    r.settle();
    assert_eq!(*calls.borrow(), ["kip false"]);
    assert_eq!(r.first(), seen);
}

/// Taşımayı bilmeyen bilgisayarın listesinde yalnız çıkarma vardır.
#[test]
fn a_computer_list_that_cannot_reorder_shows_no_handles() {
    let r = rig(5);
    let _calls = edit_calls(&r);
    let d = r.ui.global::<DetailState>();
    d.set_kind("lanhost".into());
    d.set_songs_edit(true);
    d.set_editing(true);
    r.settle();
    assert!(button(&r, "Listeden çıkar: Şarkı 000").is_some());
    assert!(find(&r, AccessibleRole::Slider, "Sırasını değiştir: Şarkı 000").is_none());
    d.set_account_edit(true);
    r.settle();
    grip(&r, "Şarkı 000");
}

#[test]
fn dragging_writes_the_lists_own_order_never_the_sorted_one() {
    let mut o = Own::open(6, BY_TITLE_DOWN);
    assert_eq!(o.shown()[0], "v5");
    o.r.p.edit_songs(true);
    assert_eq!(o.shown(), ["v0", "v1", "v2", "v3", "v4", "v5"]);
    // Hiçbir şey taşınmadan bitince eski görünüm döner, ayar yazılmaz.
    o.r.p.edit_songs(false);
    o.run();
    assert_eq!(o.shown()[0], "v5");
    assert!(o.saved_sort().is_none());
    assert_eq!(o.stored(), ["v0", "v1", "v2", "v3", "v4", "v5"]);

    o.r.p.edit_songs(true);
    o.r.p.edit_grab(0, "yt:v0");
    o.r.p.edit_drop(1);
    o.run();
    assert!(o.saved_sort().is_none(), "yerinde bırakmak ayar yazdı");
    o.r.p.edit_grab(0, "yt:v0");
    o.r.p.edit_drop(3);
    let want = ["v1", "v2", "v0", "v3", "v4", "v5"];
    assert_eq!(o.shown(), want, "satır hemen taşınmadı");
    o.run();
    assert_eq!(o.stored(), want);
    assert!(matches!(o.saved_sort().unwrap().field, SortField::Added));
    o.r.p.edit_songs(false);
    o.load(BY_TITLE_DOWN);
    assert_eq!(o.shown(), want);
}

#[test]
fn a_list_that_changed_during_the_drag_is_not_written() {
    let mut o = Own::open(4, PlaylistSort::default());
    o.r.p.edit_songs(true);
    o.r.p.edit_grab(3, "yt:v3");
    // Başka bir cihaz ilk satırı sildi, liste yenilendi.
    let first = o.st.playlist_entries(o.id).unwrap()[0].entry_ref().unwrap();
    o.st.remove_playlist_rows(o.id, &[first]).unwrap();
    o.load(PlaylistSort::default());
    o.r.p.edit_drop(0);
    o.run();
    assert_eq!(o.stored(), ["v1", "v2", "v3"]);
    assert!(o.r.ui.global::<DetailState>().get_editing());
    // Eski satır anahtarıyla çıkarma da başka şarkıya dokunmaz.
    o.r.p.edit_remove(0, "yt:v0");
    o.run();
    assert_eq!(o.stored(), ["v1", "v2", "v3"]);
}

#[test]
fn quick_removals_each_take_the_row_that_was_tapped() {
    let mut o = Own::open(6, PlaylistSort::default());
    o.r.p.edit_songs(true);
    // Depo yanıtı gelmeden art arda üç çıkarma.
    o.r.p.edit_remove(1, "yt:v1");
    o.r.p.edit_remove(1, "yt:v2");
    o.r.p.edit_remove(3, "yt:v5");
    assert_eq!(o.shown(), ["v0", "v3", "v4"]);
    assert_eq!(o.r.ui.global::<DetailState>().get_tracks().row_count(), 3);
    o.run();
    assert_eq!(o.stored(), ["v0", "v3", "v4"]);
    // Son şarkı da çıkınca kip kapanır.
    let calls = edit_calls(&o.r);
    for id in ["v0", "v3", "v4"] {
        o.r.p.edit_remove(0, &format!("yt:{id}"));
    }
    o.r.settle();
    assert_eq!(*calls.borrow(), ["kip false"]);
}

fn found(tracks: Vec<Track>) -> flowy_plugin_api::SearchResults {
    flowy_plugin_api::SearchResults {
        tracks,
        albums: vec![],
        artists: vec![],
        playlists: vec![],
    }
}

/// Boş listeye başlama önerisi yeni şarkıların üstünde kalmaz; istenen zenginleştirme kalır.
#[test]
fn suggestions_step_aside_when_adding_or_editing() {
    let mut o = Own::open(3, PlaylistSort::default());
    let ui = o.r.ui.clone_strong();
    let e = ui.global::<crate::EnrichState>();
    e.set_enrich(false);
    e.set_status(2);
    o.r.p.add_open();
    assert_eq!(e.get_status(), 0);
    o.r.p.add_closed();
    e.set_enrich(true);
    e.set_status(2);
    o.r.p.add_open();
    assert_eq!(e.get_status(), 2);
    o.r.p.add_closed();
    o.r.p.edit_songs(true);
    assert_eq!(e.get_status(), 0);
}

fn added(r: &Rig) -> Vec<(String, bool)> {
    r.ui.global::<crate::AddSheet>()
        .get_rows()
        .iter()
        .map(|x| (x.title.to_string(), x.added))
        .collect()
}

#[test]
fn the_add_sheet_writes_to_the_open_list_and_marks_what_is_there() {
    use super::add_ctl::{AddTarget, membership, set_member, suggestions};
    let mut o = Own::open(3, PlaylistSort::default());
    let all = songs(8);
    // Öneriler: son çalınanlar, sonra beğenilenler; aynı şarkı iki kez çıkmaz.
    for (at, n) in [(10, 1), (20, 6), (30, 1)] {
        o.st.record_play(&all[n], at).unwrap();
    }
    o.st.like_new(&[all[6].clone(), all[7].clone()]).unwrap();
    let (tracks, recent) = suggestions(&o.st);
    let ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!((ids.as_slice(), recent), (["v1", "v6", "v7"].as_slice(), 2));

    o.r.p.add_open();
    let sheet = o.r.ui.global::<crate::AddSheet>();
    assert!(sheet.get_open());
    let target = AddTarget::Local(o.id);
    let marks = membership(&o.st, &target, &tracks);
    o.r.p.add_show(tracks, marks, Some(recent));
    o.r.settle();
    let sections: Vec<i32> = sheet.get_rows().iter().map(|r| r.section).collect();
    assert_eq!(sections, [1, 0, 2]);
    assert_eq!(
        added(&o.r),
        [
            ("Şarkı 001".into(), true),
            ("Şarkı 006".into(), false),
            ("Şarkı 007".into(), false)
        ]
    );
    // Klavye kendiliğinden açılmaz; sayfa satırları dokunulabilir boydadır.
    let row = find(&o.r, AccessibleRole::Checkbox, "Şarkı 006, ").expect("satır");
    assert!(row.size().height >= 48.0);

    o.run();
    // Hızlı ekle-çıkar-ekle: sonuncusu geçerlidir.
    for _ in 0..3 {
        o.r.p.add_toggle(1, "yt:v6");
    }
    assert!(added(&o.r)[1].1);
    o.run();
    assert_eq!(o.stored(), ["v0", "v1", "v2", "v6"]);
    // Yoldaki üyelik okuması dokunulan satırı geri çevirmez.
    o.r.p.add_marks_loaded(&all[6..7], &[Some(false)]);
    assert!(added(&o.r)[1].1);
    o.r.p.add_applied(&target, "yt:v6", 1, Ok(()), Some(false));
    assert!(added(&o.r)[1].1, "eski işlemin sonucu yazıldı");
    o.r.p.add_applied(&target, "yt:v6", 3, Ok(()), Some(true));
    // Tazelemede başka yerden çıkarılan şarkının işareti kalkar.
    o.r.p.add_marks_loaded(&all[6..7], &[Some(false)]);
    assert!(!added(&o.r)[1].1);
    // Listede olan şarkıya dokunmak çıkarır.
    o.r.p.add_toggle(0, "yt:v1");
    o.run();
    assert_eq!(o.stored(), ["v0", "v2", "v6"]);
    // Satır kaymışsa başka şarkı eklenmez.
    o.r.p.add_toggle(2, "yt:v1");
    o.run();
    assert_eq!(o.stored(), ["v0", "v2", "v6"]);
    // Liste arkada tazelenince sayfa açık kalır; başka sayfaya geçilince kapanır.
    o.load(PlaylistSort::default());
    assert!(o.r.ui.global::<crate::AddSheet>().get_open());
    o.r.p.reset_detail(Page::Playlist, "local:99");
    assert!(!o.r.ui.global::<crate::AddSheet>().get_open());
    assert!(added(&o.r).is_empty());
    set_member(&o.st, &target, &all[0], false).unwrap();
    assert_eq!(o.stored(), ["v2", "v6"]);
}

#[test]
fn late_results_never_move_a_row_the_user_has_touched() {
    let mut o = Own::open(1, PlaylistSort::default());
    let all = songs(9);
    o.r.p.add_open();
    o.r.p.add_edited("şarkı");
    let none = |n: usize| vec![Some(false); n];
    // Kendi şarkıların önce gelir; dokunulmadıysa ağ sonucu yerine geçer.
    o.r.p.add_found(all[2..4].to_vec(), none(2), false);
    o.r.p.add_found(all[4..6].to_vec(), none(2), true);
    let names = |o: &Own| -> Vec<String> { added(&o.r).into_iter().map(|x| x.0).collect() };
    assert_eq!(names(&o), ["Şarkı 004", "Şarkı 005"]);
    o.r.p.add_toggle(1, "yt:v5");
    o.r.p.add_found(all[5..8].to_vec(), none(3), true);
    assert_eq!(
        names(&o),
        ["Şarkı 004", "Şarkı 005", "Şarkı 006", "Şarkı 007"]
    );
    // Yazılamayan şarkı gösterilmez.
    o.r.p.add_edited("başka");
    assert!(names(&o).is_empty());
    let sheet = o.r.ui.global::<crate::AddSheet>();
    assert_eq!(sheet.get_status(), 1);
    o.r.p
        .add_found(all[..2].to_vec(), vec![None, Some(true)], true);
    assert_eq!(names(&o), ["Şarkı 001"]);
    // Eski sorgunun yanıtı yok sayılır, sonuçsuz arama bunu söyler.
    o.r.p.add_edited("yok");
    o.r.p.add_results(0, found(all.clone()), true);
    o.run();
    assert!(names(&o).is_empty());
    o.r.p.add_found(vec![], vec![], true);
    assert_eq!(sheet.get_status(), 3);
}
