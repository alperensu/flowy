//! Açık liste tazelenirken yerinde kalır: gerçek uygulama penceresi, telefon boyutu, gerçek
//! ListView. Depo ve ağ yanıtları elle verilir (`detail_loaded`), aradaki hâl de denetlenir.

use std::path::PathBuf;
use std::time::Duration;

use i_slint_backend_testing::{ElementHandle, ElementQuery, mock_elapsed_time};
use slint::platform::WindowEvent;
use slint::{LogicalPosition, LogicalSize};

use super::*;

pub(super) const LIKED: &str = crate::pages::LIKED_ROUTE;
const OTHER: &str = "PLbaska";

fn song(n: usize) -> Track {
    Track {
        provider: "yt".into(),
        id: format!("v{n}"),
        title: format!("Şarkı {n:03}"),
        artists: vec![],
        album: None,
        duration_ms: Some(200_000),
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

pub(super) fn songs(n: usize) -> Vec<Track> {
    (0..n).map(song).collect()
}

pub(super) struct Rig {
    pub(super) ui: crate::AppWindow,
    pub(super) p: PagesCtl,
    pub(super) jobs: crossbeam_channel::Receiver<crate::StoreJob>,
}

impl Rig {
    pub(super) fn open(tracks: Vec<Track>) -> Rig {
        i_slint_backend_testing::init_no_event_loop();
        let ui = crate::AppWindow::new().unwrap();
        ui.window().set_size(LogicalSize::new(390.0, 844.0));
        ui.global::<crate::Phone>().set_enabled(true);
        ui.show().unwrap();
        assert!(ui.global::<crate::Phone>().get_active(), "telefon düzeni");
        wire_list_search(&ui);
        crate::places::wire(&ui);
        let (tx, jobs) = crossbeam_channel::unbounded::<crate::StoreJob>();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        ui.global::<AppState>().set_page(Page::Playlist);
        ui.global::<AppState>().set_route_id(LIKED.into());
        p.route = (Page::Playlist, LIKED.to_string());
        p.load_detail(Page::Playlist, LIKED);
        let mut r = Rig { ui, p, jobs };
        r.arrive(tracks);
        r
    }

    /// Yanıt geldi.
    pub(super) fn arrive(&mut self, tracks: Vec<Track>) {
        let vm = local_vm("Çalma listesi", "Beğenilen şarkılar", tracks);
        self.p.detail_loaded(self.p.route_gen, Page::Playlist, vm);
        self.settle();
    }

    pub(super) fn settle(&self) {
        for _ in 0..4 {
            mock_elapsed_time(Duration::from_millis(120));
        }
    }

    pub(super) fn scroll(&self, down: f32) {
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(195.0, 500.0),
                delta_x: 0.0,
                delta_y: -down,
            });
        self.settle();
    }

    /// Ekranın ortasındaki şarkı satırları (yukarıdan aşağı): ad ve y.
    pub(super) fn rows(&self) -> Vec<(String, f32)> {
        let mut out: Vec<(String, f32)> = ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_predicate(|h: &ElementHandle| {
                h.accessible_label()
                    .is_some_and(|l| l.starts_with("Şarkı "))
            })
            .find_all()
            .into_iter()
            .map(|h| {
                let name: String = h.accessible_label().unwrap().chars().take(9).collect();
                (name, h.absolute_position().y)
            })
            .filter(|(_, y)| (120.0..700.0).contains(y))
            .collect();
        out.sort_by(|a, b| a.1.total_cmp(&b.1));
        out.dedup();
        out
    }

    pub(super) fn first(&self) -> (String, f32) {
        self.rows().first().cloned().expect("görünen satır yok")
    }

    /// Tazeleme başlar; yanıt gelene kadar ekrandaki hiçbir şey değişmez.
    pub(super) fn refresh(&mut self) {
        let before = self.rows();
        assert!(!before.is_empty());
        let title = self.ui.global::<DetailState>().get_title();
        self.p.reload_detail();
        self.settle();
        let d = self.ui.global::<DetailState>();
        assert_eq!(d.get_status(), 1, "tazelerken yükleniyor durumuna düştü");
        assert_eq!(d.get_title(), title);
        assert_eq!(self.rows(), before, "tazelerken liste değişti");
    }
}

/// Başka sayfaya gidip geri dönünce liste kaldığı yerden açılır; kısaldıysa sonuna kısılır.
#[test]
fn going_back_returns_to_the_same_place() {
    let mut r = Rig::open(songs(200));
    r.scroll(3000.0);
    let seen = r.first();
    let leave_and_return = |r: &mut Rig, tracks: Vec<Track>| {
        let app = r.ui.global::<AppState>();
        app.set_page(Page::Home);
        r.settle();
        app.set_nav_back(true);
        app.set_page(Page::Playlist);
        r.p.load_detail(Page::Playlist, LIKED);
        r.arrive(tracks);
        r.settle();
    };
    leave_and_return(&mut r, songs(200));
    assert_eq!(r.first(), seen);

    leave_and_return(&mut r, songs(20));
    assert!(!r.rows().is_empty(), "kısalan liste boş kaldı");
}

#[test]
fn refreshing_a_long_list_keeps_what_is_on_screen() {
    let mut r = Rig::open(songs(200));
    r.scroll(3000.0);
    let seen = r.first();
    assert!(seen.0.as_str() > "Şarkı 020", "kaydırılamadı: {seen:?}");

    // İçerik aynı.
    r.refresh();
    r.arrive(songs(200));
    assert_eq!(r.first(), seen);

    // Başa bir şarkı eklendi, görünmeyen bir şarkı silindi.
    r.refresh();
    let mut more = songs(200);
    more.insert(0, song(900));
    r.arrive(more.clone());
    assert_eq!(r.first(), seen);
    r.refresh();
    more.remove(5);
    r.arrive(more.clone());
    assert_eq!(r.first(), seen);

    // Beğeni değişti: yalnız kalp.
    r.refresh();
    r.p.liked.insert("yt:v60".into());
    r.arrive(more);
    assert_eq!(r.first(), seen);

    // Liste çok kısaldı: geçerli son konum, boş ekran değil.
    r.refresh();
    r.arrive(songs(15));
    // Son şarkı ekrandadır (alt çubuğa kadar inebilir, `rows` süzgecinden geniş bakılır).
    let height = r.ui.window().size().height as f32 / r.ui.window().scale_factor();
    let last = ElementQuery::from_root(&r.ui)
        .match_descendants()
        .match_predicate(|h: &ElementHandle| {
            h.accessible_label()
                .is_some_and(|l| l.starts_with("Şarkı 014"))
        })
        .find_first()
        .expect("son şarkı görünmüyor");
    let bottom = last.absolute_position().y + last.size().height;
    assert!(bottom > 120.0 && bottom <= height, "son şarkı: {bottom}");
}

#[test]
fn another_list_opens_from_the_top() {
    let mut r = Rig::open(songs(200));
    let top = r.rows();
    r.scroll(3000.0);
    assert_ne!(r.rows(), top);
    r.ui.global::<AppState>().set_route_id(OTHER.into());
    r.p.route_changed();
    r.settle();
    assert_eq!(r.ui.global::<DetailState>().get_status(), 0);
    r.arrive(songs(200));
    assert_eq!(r.first().0, "Şarkı 000");
}

impl Rig {
    fn selected(&self) -> Vec<String> {
        let d = self.ui.global::<DetailState>();
        d.get_selected()
            .iter()
            .zip(d.get_tracks().iter())
            .filter(|(on, _)| *on)
            .map(|(_, r)| r.title.to_string())
            .collect()
    }

    fn title(&self, i: usize) -> String {
        let d = self.ui.global::<DetailState>();
        d.get_tracks().row_data(i).unwrap().title.to_string()
    }
}

#[test]
fn a_refresh_keeps_the_sorting_the_search_and_the_selection() {
    let mut r = Rig::open(songs(60));
    // Başlığa göre, tersten.
    r.p.change_playlist_sort(SortField::Title as i32, true);
    r.settle();
    assert_eq!(r.title(0), "Şarkı 059");
    r.p.playlist_selection.click(2, 60, false, false);
    r.p.playlist_selection.click(4, 60, true, false);
    r.p.publish_playlist_selection();
    assert_eq!(r.selected(), ["Şarkı 057", "Şarkı 055"]);
    let d = r.ui.global::<DetailState>();
    d.set_filter_open(true);
    d.set_filter_query("Şarkı".into());
    r.settle();

    r.refresh();
    // 055 silindi, 900 eklendi.
    let mut next = songs(60);
    next.remove(55);
    next.push(song(900));
    r.arrive(next);
    let d = r.ui.global::<DetailState>();
    assert_eq!(r.title(0), "Şarkı 900");
    assert_eq!(
        (d.get_sort_field(), d.get_sort_descending()),
        (SortField::Title as i32, true)
    );
    assert!(d.get_filter_open() && d.get_filter_query() == "Şarkı");
    assert_eq!(r.selected(), ["Şarkı 057"]);
    assert_eq!(d.get_selected_count(), 1);
}

#[test]
fn a_failed_or_late_refresh_leaves_the_list_and_a_deleted_one_closes() {
    let mut r = Rig::open(songs(200));
    r.scroll(3000.0);
    let seen = r.first();
    r.refresh();
    r.p.detail_failed(r.p.route_gen, "ağ yok");
    r.settle();
    assert_eq!(r.first(), seen);

    // İki tazeleme: ilkinin geç gelen yanıtı ikincisini ezmez.
    r.refresh();
    let old = r.p.route_gen;
    r.refresh();
    r.arrive(songs(150));
    let late = local_vm("Çalma listesi", "Beğenilen şarkılar", songs(3));
    r.p.detail_loaded(old, Page::Playlist, late);
    r.settle();
    assert_eq!(
        r.ui.global::<DetailState>().get_tracks().row_count(),
        150,
        "eski yanıt yeniyi ezdi"
    );
    assert_eq!(r.first(), seen);

    r.refresh();
    r.p.detail_gone(r.p.route_gen, "Bu liste artık yok.");
    r.settle();
    assert_eq!(r.ui.global::<DetailState>().get_status(), 2);
    // Hatadan sonra yeniden deneme baştan yükler.
    r.p.reload_detail();
    assert_eq!(r.ui.global::<DetailState>().get_status(), 0);
}

#[test]
fn a_local_playlist_follows_its_rows_and_an_unchanged_one_is_left_alone() {
    let mut r = Rig::open(songs(3));
    r.ui.global::<AppState>().set_route_id("local:7".into());
    r.p.route_changed();
    let entries = |ids: &[usize]| -> Vec<PlaylistEntry> {
        ids.iter()
            .enumerate()
            .map(|(i, n)| PlaylistEntry {
                position: i as i64,
                track: song(n % 1000),
                added_at: None,
                entry_uid: Some(format!("e{n}")),
            })
            .collect()
    };
    fn show(r: &mut Rig, entries: Vec<PlaylistEntry>) {
        let held = r.p.selected_ids();
        r.p.local_view = Some(LocalPlaylistView {
            name: "Liste".into(),
            entries,
            sort: PlaylistSort::default(),
            rows: Vec::new(),
        });
        r.p.show_local_playlist();
        r.p.restore_selected(held);
        r.settle();
    }
    let all: Vec<usize> = (0..120).collect();
    show(&mut r, entries(&all));
    r.scroll(2000.0);
    let seen = r.first();
    // Aynı şarkı listede iki kez: seçilen satır kimliğiyle izlenir (1040 = v40'ın ikinci kopyası).
    let mut twice = all.clone();
    twice.push(1040);
    r.refresh();
    show(&mut r, entries(&twice));
    assert_eq!(r.first(), seen);
    r.p.playlist_selection.click(120, 121, false, false);
    r.p.publish_playlist_selection();

    let model = r.ui.global::<DetailState>().get_tracks();
    r.refresh();
    show(&mut r, entries(&twice));
    assert!(r.ui.global::<DetailState>().get_tracks() == model);
    twice.remove(0);
    r.refresh();
    show(&mut r, entries(&twice));
    assert_eq!(r.first(), seen);
    assert_eq!(
        r.p.playlist_selection
            .rows()
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        [119]
    );
}

/// Kitaplık kartları yenilenince liste yıkılmaz: kaydırma kendiliğinden korunur.
#[test]
fn reloading_the_library_does_not_move_its_list() {
    let r = Rig::open(songs(3));
    let l = r.ui.global::<LibraryState>();
    let cards = || {
        vec_model(
            (0..120)
                .map(|n| CardItem {
                    kind: "playlist".into(),
                    id: n.to_string().into(),
                    title: format!("Şarkı {n:03}").into(),
                    ..CardItem::default()
                })
                .collect(),
        )
    };
    for density in [1, 3] {
        l.set_density(density);
        l.set_status(1);
        l.set_items(cards());
        r.ui.global::<AppState>().set_page(Page::Library);
        r.settle();
        r.scroll(1500.0);
        let seen = r.first();
        assert!(seen.0.as_str() > "Şarkı 005", "kaydırılamadı: {seen:?}");
        l.set_items(cards());
        r.settle();
        assert_eq!(r.first(), seen, "yoğunluk {density}");
    }
}

/// Sıra değişince (şarkı ilerler, sona ekleme olur) açık panel gösterdiği şarkılarda kalır.
#[test]
fn a_changed_queue_does_not_move_the_open_panel() {
    let r = Rig::open(songs(3));
    let app = r.ui.global::<AppState>();
    let show = |old: &[Track], new: &[Track]| {
        let items = new
            .iter()
            .map(|t| crate::QueueItem {
                title: t.title.as_str().into(),
                ..Default::default()
            })
            .collect();
        crate::bridge::show_queue(&app, old, new, items);
        r.settle();
    };
    let all = songs(150);
    show(&[], &all);
    app.set_queue_open(true);
    r.settle();
    r.settle();
    r.scroll(2500.0);
    let seen = r.first();
    assert!(seen.0.as_str() > "Şarkı 010", "kaydırılamadı: {seen:?}");
    show(&all, &all);
    assert_eq!(r.first(), seen);
    let mut next = all[1..].to_vec();
    next.push(song(900));
    show(&all, &next);
    assert_eq!(r.first(), seen);
}

/// Listesi artık olmayan sayfaya geç gelen sıralama, gideni ekrana geri getirmez.
#[test]
fn a_late_sort_choice_does_not_bring_a_gone_list_back() {
    let mut r = Rig::open(songs(3));
    assert!(r.p.unsorted_detail.is_some());
    r.p.detail_gone(r.p.route_gen, "Bu liste artık yok.");
    r.p.change_playlist_sort(SortField::Title as i32, true);
    r.settle();
    assert_eq!(r.ui.global::<DetailState>().get_status(), 2);
    assert!(r.p.detail_shown.is_none() && r.p.unsorted_detail.is_none());
}

/// Gösterilemeyen yerel müzik sayfasına geç gelen sıralama eski satırları geri getirmez.
#[test]
fn a_late_sort_choice_does_not_bring_a_failed_local_library_back() {
    let mut r = Rig::open(songs(3));
    let route = crate::pages::LOCAL_LIBRARY_ROUTE;
    r.ui.global::<AppState>().set_route_id(route.into());
    r.p.route = (Page::Playlist, route.to_string());
    r.p.local_lib = Some(Default::default());
    r.p.detail_gone(r.p.route_gen, "Bu liste artık yok.");
    r.p.change_playlist_sort(1, false);
    r.settle();
    assert_eq!(r.ui.global::<DetailState>().get_status(), 2);
    assert!(r.p.detail_shown.is_none());
}

/// Kapanan beğenilenler ya da albüm sayfasından geç gelen sıralama yeni sayfaya yazılmaz.
#[test]
fn a_late_sort_choice_does_not_bring_the_closed_page_back() {
    let mut r = Rig::open(songs(3));
    assert!(r.p.unsorted_detail.is_some());
    r.ui.global::<AppState>().set_page(Page::Library);
    r.ui.global::<AppState>().set_route_id("".into());
    r.p.route_changed();
    r.p.change_playlist_sort(SortField::Title as i32, true);
    assert!(r.p.detail_shown.is_none() && r.p.unsorted_detail.is_none());
}
