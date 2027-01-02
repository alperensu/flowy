//! Geri dönünce yer: tema ana sayfaları. Sütun adıyla sıralama. Gerçek uygulama penceresi,
//! örnek veriler.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use i_slint_backend_testing::{ElementHandle, ElementQuery, mock_elapsed_time};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{LogicalPosition, LogicalSize, Model, ModelRc, VecModel};

use super::detail_refresh_tests::{Rig, songs};
use super::*;
use crate::{CardItem, HomeState, Phone, Plakci, Shelf, SidebarItem, Sirt, Theme};

fn settle() {
    for _ in 0..4 {
        mock_elapsed_time(Duration::from_millis(120));
    }
}

/// Adı verilen öğenin yeri.
fn at(ui: &crate::AppWindow, prefix: &str) -> Option<(f32, f32)> {
    let p = prefix.to_string();
    ElementQuery::from_root(ui)
        .match_descendants()
        .match_predicate(move |h: &ElementHandle| {
            h.accessible_label().is_some_and(|l| l.starts_with(&p))
        })
        .find_first()
        .map(|h| (h.absolute_position().x, h.absolute_position().y))
}

fn home(theme: i32, phone: bool) -> crate::AppWindow {
    i_slint_backend_testing::init_no_event_loop();
    let ui = crate::AppWindow::new().unwrap();
    slint::select_bundled_translation("tr").unwrap();
    let (w, h) = if phone {
        (390.0, 844.0)
    } else {
        (1280.0, 800.0)
    };
    ui.window().set_size(LogicalSize::new(w, h));
    ui.global::<Phone>().set_enabled(phone);
    ui.global::<Theme>().set_kind(theme);
    crate::places::wire(&ui);
    let shelves: Vec<Shelf> = (0..12)
        .map(|s| Shelf {
            title: format!("Raf {s:02}").into(),
            items: ModelRc::new(VecModel::from(
                (0..40)
                    .map(|i| CardItem {
                        kind: "album".into(),
                        id: format!("a{s}-{i}").into(),
                        title: format!("Kart {s:02}-{i:02}").into(),
                        ..Default::default()
                    })
                    .collect::<Vec<_>>(),
            )),
        })
        .collect();
    let state = ui.global::<HomeState>();
    state.set_shelves(ModelRc::new(VecModel::from(shelves)));
    state.set_status(1);
    ui.global::<AppState>().set_page(Page::Home);
    ui.show().unwrap();
    settle();
    ui
}

fn wheel(ui: &crate::AppWindow, x: f32, y: f32, dx: f32, dy: f32) {
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(x, y),
        delta_x: dx,
        delta_y: dy,
    });
    // İmleç ayrılır: üzerine gelme kalkması (raftaki sırt) ölçüye karışmaz.
    ui.window().dispatch_event(WindowEvent::PointerExited);
    settle();
}

/// Başka sayfaya gidip geri döner.
fn leave_and_return(ui: &crate::AppWindow) {
    let app = ui.global::<AppState>();
    app.set_page(Page::Statistics);
    settle();
    app.set_nav_back(true);
    app.set_page(Page::Home);
    settle();
}

/// Kaydırır, gidip döner: `label` aynı yerde olmalı (ve başta oradan farklı bir yerde).
fn stays(ui: &crate::AppWindow, label: &str, from: (f32, f32), delta: (f32, f32)) {
    let before = at(ui, label);
    wheel(ui, from.0, from.1, delta.0, delta.1);
    let seen = at(ui, label).unwrap_or_else(|| panic!("{label} görünmüyor"));
    assert_ne!(before, Some(seen), "{label}: kaydırma olmadı");
    leave_and_return(ui);
    assert_eq!(at(ui, label), Some(seen), "{label}: yer korunmadı");
}

#[test]
fn plakci_desktop_shelf_comes_back_where_it_was() {
    let ui = home(1, false);
    let library: Vec<SidebarItem> = (0..60)
        .map(|i| SidebarItem {
            kind: "playlist".into(),
            id: format!("l{i}").into(),
            title: format!("Plak {i:02}").into(),
            ..Default::default()
        })
        .collect();
    let spines: Vec<Sirt> = (0..60)
        .map(|i| Sirt {
            index: i,
            ad: format!("Plak {i:02}").into(),
            sol: i as f32 * 44.0,
            genis: 40.0,
            boy: 180.0,
            sira: -1,
            ..Default::default()
        })
        .collect();
    ui.global::<AppState>()
        .set_library(ModelRc::new(VecModel::from(library)));
    let plakci = ui.global::<Plakci>();
    plakci.set_raf(ModelRc::new(VecModel::from(spines)));
    plakci.set_raf_genislik(60.0 * 44.0);
    settle();
    stays(&ui, "Plak 20", (640.0, 720.0), (-300.0, 0.0));
}

#[test]
fn plakci_show_all_comes_back_where_it_was() {
    let ui = home(1, false);
    ui.global::<Plakci>().set_hepsi(true);
    settle();
    stays(&ui, "Kart 00-20", (640.0, 400.0), (0.0, -300.0));
}

#[test]
fn plakci_phone_home_comes_back_where_it_was() {
    let ui = home(1, true);
    stays(&ui, "Raf 02", (195.0, 600.0), (0.0, -500.0));
}

/// Geri ile değil yeniden açılan sayfa en üstten başlar; oradan çıkıp dönünce eski, daha
/// aşağıdaki yere atlanmaz.
#[test]
fn a_fresh_visit_forgets_the_older_place() {
    let ui = home(1, true);
    let top = at(&ui, "Raf 00");
    stays(&ui, "Raf 02", (195.0, 600.0), (0.0, -500.0));
    let app = ui.global::<AppState>();
    app.set_page(Page::Statistics);
    settle();
    app.set_nav_back(false);
    app.set_page(Page::Home);
    settle();
    assert_eq!(at(&ui, "Raf 00"), top, "yeni ziyaret en üstte değil");
    leave_and_return(&ui);
    assert_eq!(at(&ui, "Raf 00"), top, "eski yere atlandı");
}

/// Klavyeyle art arda taşıma depo yanıtını beklemez ve seçili blok bir arada kalır.
#[test]
fn a_selected_block_moves_twice_before_the_store_answers() {
    let store = flowy_store::Store::open_in_memory().unwrap();
    let id = store
        .create_playlist_with_tracks("Liste", None, &songs(6))
        .unwrap();
    let entries = store.playlist_entries(id).unwrap();
    let mut r = Rig::open(songs(6));
    r.p.route = (Page::Playlist, format!("local:{id}"));
    r.p.local_view = Some(LocalPlaylistView {
        name: "Liste".into(),
        rows: entries.iter().filter_map(|e| e.entry_ref()).collect(),
        entries,
        sort: PlaylistSort {
            field: SortField::Added,
            descending: false,
        },
    });
    while r.jobs.try_recv().is_ok() {}
    r.p.playlist_selection.click(1, 6, false, false);
    r.p.playlist_selection.click(2, 6, false, true);
    r.p.move_row(2, 1);
    r.p.move_row(3, 1);
    while let Ok(job) = r.jobs.try_recv() {
        job(&store);
    }
    let order: Vec<String> = store
        .playlist_tracks(id)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(order, ["v0", "v3", "v4", "v1", "v2", "v5"]);
    assert_eq!(
        r.p.playlist_selection
            .rows()
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        [3, 4]
    );
}

#[test]
fn flowfy_phone_home_comes_back_where_it_was() {
    phone_home_stays(7);
}

#[test]
fn flowfy_desktop_home_and_side_library_come_back_where_they_were() {
    desktop_home_and_library_stay(7);
}

#[test]
fn flowtube_phone_home_comes_back_where_it_was() {
    phone_home_stays(9);
}

#[test]
fn flowtube_desktop_home_and_side_library_come_back_where_they_were() {
    desktop_home_and_library_stay(9);
}

fn phone_home_stays(theme: i32) {
    let ui = home(theme, true);
    stays(&ui, "Kart 02-00", (195.0, 600.0), (0.0, -500.0));
}

fn desktop_home_and_library_stay(theme: i32) {
    let ui = home(theme, false);
    let library: Vec<SidebarItem> = (0..60)
        .map(|i| SidebarItem {
            kind: "playlist".into(),
            id: format!("l{i}").into(),
            title: format!("Plak {i:02}").into(),
            section: 1,
            ..Default::default()
        })
        .collect();
    ui.global::<AppState>()
        .set_library(ModelRc::new(VecModel::from(library)));
    let rows: Vec<Sirt> = (0..60)
        .map(|i| Sirt {
            index: i,
            ad: format!("Plak {i:02}").into(),
            sira: -1,
            ..Default::default()
        })
        .collect();
    ui.global::<Plakci>()
        .set_raf(ModelRc::new(VecModel::from(rows)));
    settle();
    stays(&ui, "Kart 02-00", (800.0, 500.0), (0.0, -400.0));
    stays(&ui, "Plak 12", (150.0, 500.0), (0.0, -400.0));
}

#[test]
fn sinema_desktop_strip_comes_back_where_it_was() {
    let ui = home(2, false);
    let y = at(&ui, "Kart 00-00").expect("şerit").1;
    stays(&ui, "Kart 00-05", (640.0, y + 30.0), (-300.0, 0.0));
}

#[test]
fn sinema_phone_home_comes_back_where_it_was() {
    let ui = home(2, true);
    ui.global::<HomeState>().set_status(2);
    ui.window().set_size(LogicalSize::new(390.0, 420.0));
    settle();
    stays(&ui, "Yeniden dene", (195.0, 250.0), (0.0, -60.0));
}

#[test]
fn hifi_home_keeps_its_page() {
    let ui = home(3, false);
    let first = at(&ui, "Kart 00-00").expect("ilk kart");
    ElementQuery::from_root(&ui)
        .match_descendants()
        .match_predicate(|h: &ElementHandle| h.accessible_label().as_deref() == Some("Sonraki"))
        .find_first()
        .expect("Sonraki")
        .invoke_accessible_default_action();
    settle();
    assert_ne!(at(&ui, "Kart 00-00"), Some(first), "sayfa çevrilmedi");
    let seen = ElementQuery::from_root(&ui)
        .match_descendants()
        .match_predicate(|h: &ElementHandle| {
            h.accessible_label().is_some_and(|l| l.starts_with("Kart "))
        })
        .find_first()
        .and_then(|h| h.accessible_label())
        .expect("kart");
    let place = at(&ui, &seen);
    leave_and_return(&ui);
    assert_eq!(at(&ui, &seen), place);
}

#[test]
fn clicking_a_column_name_sorts_the_list() {
    let mut r = Rig::open(songs(40));
    slint::select_bundled_translation("tr").unwrap();
    r.ui.global::<Phone>().set_enabled(false);
    r.ui.window().set_size(LogicalSize::new(1280.0, 800.0));
    settle();
    // Yapışan başlık ilk başlıkla aynı yatay yerde durur (ekrandaki her eşleşme denetlenir).
    let heads = |r: &Rig| -> Vec<(f32, f32)> {
        ElementQuery::from_root(&r.ui)
            .match_descendants()
            .match_predicate(|h: &ElementHandle| {
                h.accessible_label()
                    .is_some_and(|l| l.starts_with("Başlık"))
                    && h.size().width > 150.0
                    && h.size().height == 32.0
            })
            .find_all()
            .iter()
            .map(|h| (h.absolute_position().x, h.absolute_position().y))
            .filter(|(_, y)| (0.0..800.0).contains(y))
            .collect()
    };
    let first = heads(&r).first().copied().expect("sütun başlığı");
    wheel(&r.ui, 640.0, 500.0, 0.0, -1200.0);
    let stuck = heads(&r);
    assert!(!stuck.is_empty(), "başlık yapışmadı");
    for (x, y) in stuck {
        assert_eq!(x, first.0, "yapışan başlık yana kaydı");
        assert!(y < first.1, "başlık yukarıda yapışmadı");
    }
    wheel(&r.ui, 640.0, 500.0, 0.0, 5000.0);
    let asked: Rc<Cell<Option<(i32, bool)>>> = Rc::default();
    let hear = asked.clone();
    r.ui.global::<DetailState>()
        .on_change_sort(move |field, descending| hear.set(Some((field, descending))));
    let click = |r: &mut Rig| {
        // Sütun adı geniş başlık hücresidir; aynı adlı sıralama çipi dardır.
        let head = ElementQuery::from_root(&r.ui)
            .match_descendants()
            .match_predicate(|h: &ElementHandle| {
                h.accessible_label()
                    .is_some_and(|l| l.starts_with("Başlık"))
            })
            .find_all()
            .into_iter()
            .max_by(|a, b| a.size().width.total_cmp(&b.size().width))
            .expect("sütun başlığı");
        let (p, s) = (head.absolute_position(), head.size());
        let position = LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0);
        let window = r.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        window.dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
        settle();
        let (field, descending) = asked.take().expect("tıklama sıralama istemedi");
        r.p.change_playlist_sort(field, descending);
        settle();
        let titles: Vec<String> =
            r.ui.global::<DetailState>()
                .get_tracks()
                .iter()
                .map(|t| t.title.to_string())
                .collect();
        (field, descending, titles)
    };
    let (field, descending, titles) = click(&mut r);
    assert_eq!((field, descending), (1, false));
    assert_eq!(titles.first().map(String::as_str), Some("Şarkı 000"));
    let (field, descending, titles) = click(&mut r);
    assert_eq!((field, descending), (1, true));
    assert_eq!(titles.first().map(String::as_str), Some("Şarkı 039"));

    // "Yerel müzik" süreye göre sıralanmaz: saat başlığı tıklanamaz.
    let clock = |r: &Rig| {
        ElementQuery::from_root(&r.ui)
            .match_descendants()
            .match_predicate(|h: &ElementHandle| {
                h.accessible_label().is_some_and(|l| l.starts_with("Süre"))
                    && h.size().width == 44.0
            })
            .find_first()
            .expect("süre başlığı")
            .accessible_enabled()
    };
    assert_eq!(clock(&r), Some(true));
    r.ui.global::<DetailState>().set_kind("locallib".into());
    settle();
    assert_eq!(clock(&r), Some(false));
}
