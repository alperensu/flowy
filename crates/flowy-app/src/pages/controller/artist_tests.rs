//! Sanatçı sayfası gerçek pencerede: ağ ve depo yanıtları elle verilir.

use std::path::PathBuf;
use std::time::Duration;

use flowy_plugin_api::{AlbumKind, ArtistRef, ArtistSummary};
use i_slint_backend_testing::{ElementHandle, ElementQuery, mock_elapsed_time};
use slint::platform::WindowEvent;
use slint::{LogicalPosition, LogicalSize};

use super::*;

const ID: &str = "UCsanatci";

type Notice = Option<(f32, f32)>;

struct Rig {
    ui: AppWindow,
    p: PagesCtl,
    _jobs: crossbeam_channel::Receiver<crate::StoreJob>,
    /// `connect` ile kurulan, hiç sürülmeyen çalışma zamanı.
    _net: Option<(tokio::runtime::Runtime, tempfile::TempDir)>,
    /// Listenin bildirimleri, geliş sırasıyla (`None`: ızgara ölçüleri); `run` işler.
    told: std::rc::Rc<std::cell::RefCell<Vec<Notice>>>,
}

fn release(i: usize, year: u16, kind: AlbumKind) -> AlbumSummary {
    AlbumSummary {
        provider: "ytmusic".into(),
        id: format!("MPREb{i}"),
        title: format!("Yayın {i:03}"),
        artists: vec![],
        year: Some(year),
        thumbnails: vec![],
        kind: Some(kind),
    }
}

/// `n` yayın, yeniden eskiye; her üçüncüsü albüm.
fn page(from: usize, n: usize, next: Option<&str>) -> ReleasePage {
    ReleasePage {
        releases: (from..from + n)
            .map(|i| {
                let kind = if i % 3 == 0 {
                    AlbumKind::Album
                } else {
                    AlbumKind::Single
                };
                release(i, 2026 - (i / 12) as u16, kind)
            })
            .collect(),
        next: next.map(Into::into),
        ordered: true,
    }
}

fn song(id: &str) -> Track {
    Track {
        provider: "yt".into(),
        id: id.into(),
        title: format!("Şarkı {id}"),
        artists: vec![ArtistRef {
            id: Some(ID.into()),
            name: "Umay Karan".into(),
        }],
        album: None,
        duration_ms: Some(200_000),
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

fn artist(name: &str) -> Artist {
    Artist {
        subscriber_count: Some(1_200_000),
        summary: ArtistSummary {
            provider: "ytmusic".into(),
            id: ID.into(),
            name: name.into(),
            thumbnails: vec![],
        },
        top_tracks: (0..10).map(|i| song(&format!("p{i}"))).collect(),
        albums: (0..10)
            .map(|i| release(900 + i, 2015, AlbumKind::Album))
            .collect(),
        singles: vec![],
        related: vec![],
        radio_seed: None,
        playlists: vec![],
    }
}

impl Rig {
    fn open(phone: bool) -> Rig {
        i_slint_backend_testing::init_no_event_loop();
        let ui = AppWindow::new().unwrap();
        // Etiketler Türkçe aranır; seçilmezse sistem dili kullanılır.
        slint::select_bundled_translation("tr").unwrap();
        if phone {
            ui.window().set_size(LogicalSize::new(390.0, 844.0));
            ui.global::<crate::Phone>().set_enabled(true);
        } else {
            ui.window().set_size(LogicalSize::new(1280.0, 831.0));
            // Bu sınamalar dört sütunlu ızgarayla konum korumayı ölçer. Klasik'in dar sütunu
            // beşinciyi sığdırır; sütun genişletilerek ızgara aynı tutulur.
            ui.global::<AppState>().set_sidebar_width(296.0);
        }
        ui.show().unwrap();
        let (tx, jobs) = crossbeam_channel::unbounded::<crate::StoreJob>();
        let mut p = PagesCtl::new(ui.as_weak(), tx, PathBuf::new(), 0);
        // Ağ istemcisi yok; şarkı istekleri depoya düşer ve yanıtları elle verilir.
        p.dl.offline = true;
        let told = std::rc::Rc::<std::cell::RefCell<Vec<Notice>>>::default();
        let tell = told.clone();
        ui.global::<DiscoState>()
            .on_viewport(move |y, h| tell.borrow_mut().push(Some((y, h))));
        let tell = told.clone();
        ui.global::<DiscoState>()
            .on_measured(move || tell.borrow_mut().push(None));
        let mut r = Rig {
            ui,
            p,
            _jobs: jobs,
            _net: None,
            told,
        };
        r.go(ID, false);
        r
    }

    /// Ağ istemcisi hazır olur; istekler sıraya girer ama ağa çıkmaz.
    fn connect(&mut self) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let secret = Box::new(keyring::mock::MockCredential::default());
        let yt = flowy_ytmusic::YtMusic::with_keyring_entry(
            dir.path(),
            keyring::Entry::new_with_credential(secret),
        )
        .unwrap();
        let meta = crate::meta::Meta::on(rt.handle().clone(), yt);
        self._net = Some((rt, dir));
        self.p.set_meta(meta);
        self.settle();
    }

    fn reorder(&mut self) {
        self.p.artist_reorder();
        self.settle();
    }

    fn selected(&self) -> Vec<usize> {
        self.p.multi_selection.rows().iter().copied().collect()
    }

    fn d(&self) -> DiscoState<'_> {
        self.ui.global::<DiscoState>()
    }

    fn go(&mut self, id: &str, back: bool) {
        let s = self.ui.global::<AppState>();
        s.set_page(Page::Artist);
        s.set_route_id(id.into());
        s.set_nav_back(back);
        self.p.route_changed();
        self.settle();
    }

    fn view(&mut self, v: ArtistView, back: bool) {
        self.go(&v.route(ID), back);
    }

    fn shelves(&mut self) {
        let vm = artist_vm(&artist("Umay Karan"));
        self.p.detail_loaded(self.p.route_gen, Page::Artist, vm);
        self.settle();
    }

    fn releases(&mut self, first: bool, res: Result<ReleasePage, String>) {
        self.p.artist_page_loaded(self.p.artist.seq, first, res);
        self.settle();
    }

    fn settle(&self) {
        for _ in 0..4 {
            mock_elapsed_time(Duration::from_millis(120));
        }
    }

    fn scroll(&mut self, down: f32) {
        let s = self.ui.window().size();
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(s.width as f32 / 2.0, s.height as f32 * 0.6),
                delta_x: 0.0,
                delta_y: -down,
            });
        self.settle();
        // Uygulamada `viewport` geri çağrısı bunu yapar.
        self.p.artist_viewport(self.d().get_disco_y(), 600.0);
        self.settle();
    }

    /// Uygulamadaki gibi: listenin her bildirimi, gerçek yüksekliğiyle, hemen işlenir.
    fn run(&mut self) {
        for _ in 0..8 {
            mock_elapsed_time(Duration::from_millis(60));
            let told: Vec<_> = self.told.borrow_mut().drain(..).collect();
            for told in told {
                match told {
                    Some((y, h)) => self.p.artist_viewport(y, h),
                    None => self.p.artist_rearrange(true),
                }
            }
        }
    }

    /// Yalnız fare tekerleği; konumu Rust'a listenin kendisi bildirir.
    fn wheel(&mut self, down: f32) {
        let s = self.ui.window().size();
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(s.width as f32 / 2.0, s.height as f32 * 0.6),
                delta_x: 0.0,
                delta_y: -down,
            });
        self.run();
    }

    /// Kayıtlı diskografi yerleşir (`artist_fetch` yanıtı).
    fn saved(&mut self, releases: Vec<AlbumSummary>) {
        let mut d = Discography::default();
        d.append(ReleasePage {
            releases,
            next: None,
            ordered: true,
        });
        let before = self.p.artist.set_disc(d);
        self.p.artist_publish();
        self.p.artist_rearrange_from(Some(before));
        self.run();
    }

    /// Pencerede gerçekten görünen yayınlar ve üst kenarları.
    fn on_screen(&self) -> Vec<(String, f32)> {
        let h = self.ui.window().size().height as f32;
        self.names()
            .into_iter()
            .filter_map(|n| {
                let y = self.label(&n)?.absolute_position().y;
                (y > 0.0 && y < h).then_some((n, y))
            })
            .collect()
    }

    /// Popüler şarkıların altındaki bölümleri görünür alana getirir (görünmeyen öğe sorguda çıkmaz).
    fn show_below(&self) {
        self.d().set_main_y(620.0);
        self.d().set_restore_seq(self.d().get_restore_seq() + 1);
        self.settle();
    }

    fn label(&self, text: &str) -> Option<ElementHandle> {
        ElementQuery::from_root(&self.ui)
            .match_descendants()
            .match_accessible_label(text)
            .find_first()
    }

    /// Öğenin ekrandaki üst kenarı (kaydırma gerçekten uygulandı mı).
    fn top_of(&self, text: &str) -> f32 {
        self.label(text)
            .unwrap_or_else(|| panic!("ekranda yok: {text}"))
            .absolute_position()
            .y
    }

    fn names(&self) -> Vec<String> {
        self.d()
            .get_items()
            .iter()
            .map(|r| r.card.title.to_string())
            .collect()
    }

    fn songs(&mut self, id: &str, n: usize) {
        let g = self.p.artist.queue.generation();
        let tracks = (0..n).map(|i| song(&format!("{id}-{i}"))).collect();
        self.p.release_tracks_loaded(g, id.into(), Some(tracks));
        self.settle();
    }
}

#[test]
fn the_page_opens_with_the_shelves_and_the_discography_fills_in() {
    let mut r = Rig::open(false);
    assert_eq!(r.d().get_status(), 0);
    r.shelves();
    // Raflar geldi: sayfa kullanılabilir, en yeni yayın daha söylenmez.
    assert_eq!(r.ui.global::<DetailState>().get_status(), 1);
    assert_eq!(r.d().get_total(), 10);
    assert_eq!(r.d().get_latest_status(), 0);
    r.show_below();
    let before = r.label("Tümünü göster").unwrap().absolute_position();
    r.releases(true, Ok(page(0, 36, None)));
    assert_eq!(r.d().get_status(), 1);
    assert_eq!(r.d().get_latest_status(), 1);
    assert!(r.d().get_latest_certain());
    assert_eq!(r.d().get_latest().title, "Yayın 000");
    assert_eq!(r.d().get_latest().subtitle, "Albüm · 2026");
    assert_eq!(
        (
            r.d().get_total(),
            r.d().get_album_count(),
            r.d().get_single_count()
        ),
        (36, 12, 24)
    );
    let after = r.label("Tümünü göster").unwrap().absolute_position();
    assert_eq!(before.y, after.y, "diskografi gelince sayfa kaydı");
}

#[test]
fn a_failed_discography_leaves_the_page_usable_and_can_be_retried() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Err("ağ yok".into()));
    assert_eq!(r.ui.global::<DetailState>().get_status(), 1);
    assert_eq!((r.d().get_status(), r.d().get_latest_status()), (2, 2));
    assert_eq!(r.d().get_preview().row_count(), 10, "raflar duruyor");
    assert!(r.label("Yeniden dene").is_some());
    r.releases(true, Ok(page(0, 5, None)));
    assert_eq!((r.d().get_status(), r.d().get_latest_status()), (1, 1));
    assert_eq!(r.d().get_total(), 5);
}

#[test]
fn an_offline_page_offers_a_single_retry() {
    let mut r = Rig::open(true);
    r.shelves();
    r.releases(true, Err("ağ yok".into()));
    r.p.artist.saved_at = Some(now_ms() / 1000);
    r.p.artist_note(true);
    r.settle();
    assert!(r.label("Son yayın alınamadı").is_some());
    let buttons = ElementHandle::find_by_accessible_label(&r.ui, "Yeniden dene")
        .filter(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
        .count();
    assert_eq!(buttons, 1);
}

#[test]
fn an_answer_for_another_artist_is_ignored() {
    let mut r = Rig::open(false);
    let old = r.p.artist.seq;
    r.go("UCbaska", false);
    r.p.artist_page_loaded(old, true, Ok(page(0, 5, None)));
    assert_eq!(r.d().get_total(), 0);
}

#[test]
fn filter_sort_and_search_change_the_list() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 40, None)));
    r.view(ArtistView::Discography, false);
    assert_eq!(r.d().get_shown(), 40);
    assert_eq!(r.names()[0], "Yayın 000");
    r.d().set_filter(1);
    r.p.artist_rearrange(false);
    assert_eq!(r.d().get_shown(), 14);
    assert_eq!(r.names()[1], "Yayın 003");
    r.d().set_filter(0);
    r.d().set_sort(1);
    r.p.artist_rearrange(false);
    assert_eq!(r.names()[0], "Yayın 039");
    r.d().set_sort(0);
    r.d().set_query("yayın 017".into());
    r.p.artist_rearrange(false);
    assert_eq!(r.names(), ["Yayın 017"]);
    r.d().set_query("yok".into());
    r.p.artist_rearrange(false);
    r.settle();
    assert_eq!(r.d().get_shown(), 0);
    assert!(r.label("Eşleşen yayın yok").is_some());
}

#[test]
fn the_preview_filter_is_carried_into_the_full_list() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 40, None)));
    r.d().set_preview_filter(2);
    r.p.artist_publish();
    assert_eq!(r.d().get_preview().row_data(0).unwrap().title, "Yayın 001");
    r.view(ArtistView::Discography, false);
    assert_eq!((r.d().get_filter(), r.d().get_shown()), (2, 26));
}

#[test]
fn three_hundred_releases_keep_only_the_visible_ones_and_load_songs_lazily() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 300, None)));
    r.view(ArtistView::Discography, false);
    assert!(r.names().len() < 12, "{}", r.names().len());
    // Yalnız iki istek; ekrandakiler önce.
    assert_eq!(r.p.artist.queue.start(), Vec::<String>::new());
    r.songs("MPREb0", 11);
    let first = r.d().get_items().row_data(0).unwrap();
    assert_eq!((first.status, first.rows, first.first), (1, 11, 0));
    assert!(first.line.contains("11 şarkı"), "{}", first.line);

    let mut seen = 0;
    for _ in 0..30 {
        r.scroll(900.0);
        seen = seen.max(r.names().len());
    }
    assert!(seen < 16, "pencere büyüdü: {seen}");
    assert!(r.names()[0].as_str() > "Yayın 020", "{:?}", r.names());
}

#[test]
fn songs_arriving_above_do_not_move_what_is_on_screen() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 60, None)));
    r.view(ArtistView::Discography, false);
    r.scroll(4000.0);
    let at = |r: &Rig, name: &str| {
        r.d()
            .get_items()
            .iter()
            .find(|i| i.card.title == name)
            .map(|i| i.y - r.d().get_disco_y())
            .unwrap()
    };
    let y = r.d().get_disco_y();
    let name = r
        .d()
        .get_items()
        .iter()
        .find(|i| i.y > y)
        .unwrap()
        .card
        .title
        .to_string();
    let before = at(&r, &name);
    r.songs("MPREb0", 2);
    assert_ne!(r.d().get_disco_y(), y, "üstteki yayın kısaldı");
    assert!((at(&r, &name) - before).abs() < 1.0);
}

#[test]
fn leaving_drops_the_song_requests_and_a_failed_one_can_be_retried() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 30, None)));
    r.view(ArtistView::Discography, false);
    let g = r.p.artist.queue.generation();
    r.p.release_tracks_loaded(g, "MPREb0".into(), None);
    r.settle();
    let it = r.d().get_items().row_data(0).unwrap();
    assert_eq!((it.status, it.rows), (2, 1));
    r.p.release_retry(it.index);
    assert_eq!(r.d().get_items().row_data(0).unwrap().status, 0);
    // Geri: süren isteğin yanıtı artık sayılmaz.
    r.view(ArtistView::Main, true);
    r.p.release_tracks_loaded(g, "MPREb1".into(), Some(vec![song("x")]));
    assert!(r.p.artist.book.span("MPREb1").is_none());
}

#[test]
fn the_next_page_is_asked_near_the_end_or_when_the_whole_list_is_needed() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 100, Some("2"))));
    assert!(!r.d().get_latest_certain(), "gelmemiş sayfa var");
    r.view(ArtistView::Discography, false);
    // Test ağsızdır: istek denemesi durumu değiştirmez.
    r.p.artist.page_failed = false;
    r.p.artist.y = 0.0;
    assert!(!r.p.artist.wants_more(false));
    assert!(
        r.p.artist.wants_more(true),
        "ada göre sıralama hepsini ister"
    );
    r.p.artist.y = *r.p.artist.layout.tops.last().unwrap() - 1000.0;
    assert!(r.p.artist.wants_more(false));
    r.releases(false, Ok(page(100, 20, None)));
    assert_eq!(r.d().get_shown(), 120);
    assert!(r.d().get_complete() && r.d().get_latest_certain());
    assert!(!r.p.artist.wants_more(true));
}

#[test]
fn a_failed_next_page_keeps_the_loaded_ones() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 100, Some("2"))));
    r.view(ArtistView::Discography, false);
    r.releases(false, Err("ağ yok".into()));
    assert_eq!((r.d().get_status(), r.d().get_shown()), (1, 100));
    assert!(r.d().get_page_failed());
    assert!(
        !r.p.artist.wants_more(true),
        "kendiliğinden yeniden denemez"
    );
}

#[test]
fn back_returns_to_the_same_scroll_position_on_the_desktop() {
    back_returns(false);
}

#[test]
fn back_returns_to_the_same_scroll_position_on_the_phone() {
    back_returns(true);
}

fn back_returns(phone: bool) {
    let mut r = Rig::open(phone);
    r.shelves();
    r.releases(true, Ok(page(0, 60, None)));
    r.scroll(420.0);
    let main = r.d().get_main_y();
    assert!(main > 200.0, "sayfa kaymadı: {main}");
    let more = r.top_of("Daha fazla göster");
    r.view(ArtistView::Discography, false);
    assert_eq!(r.d().get_disco_y(), 0.0);
    r.scroll(2500.0);
    let disco = r.d().get_disco_y();
    assert!(disco > 1000.0, "liste kaymadı: {disco}");
    let top = r.names()[0].clone();
    let on_screen = r
        .d()
        .get_items()
        .iter()
        .find(|i| i.y > disco + 10.0)
        .unwrap()
        .card
        .title
        .to_string();
    let seen = r.top_of(&on_screen);

    // Albüme girip geri dönmek listeyi bıraktığı yerde açar.
    let s = r.ui.global::<AppState>();
    s.set_page(Page::Album);
    s.set_route_id("MPREb9".into());
    s.set_nav_back(false);
    r.p.route_changed();
    r.settle();
    r.view(ArtistView::Discography, true);
    r.shelves();
    assert!((r.d().get_disco_y() - disco).abs() < 1.0);
    assert_eq!(r.names()[0], top);
    assert!((r.top_of(&on_screen) - seen).abs() < 1.0);

    r.view(ArtistView::Main, true);
    assert!((r.d().get_main_y() - main).abs() < 1.0);
    assert!((r.top_of("Daha fazla göster") - more).abs() < 1.0);

    // Başka yerden yeniden açılış baştan başlar.
    r.go("UCbaska", false);
    r.go(ID, false);
    r.shelves();
    assert_eq!(r.d().get_main_y(), 0.0);
}

#[test]
fn liked_songs_are_counted_and_listed() {
    let mut r = Rig::open(false);
    r.shelves();
    r.p.artist_liked_loaded(vec![song("a"), song("b")]);
    r.settle();
    assert_eq!(r.d().get_liked_count(), 2);
    r.show_below();
    let entry = format!("Beğendiğin parçalar, {}", r.d().get_liked_meta());
    assert!(r.label(&entry).is_some(), "{entry}");
    r.view(ArtistView::Liked, false);
    r.p.artist_liked_loaded(vec![song("a"), song("b")]);
    r.settle();
    assert_eq!(r.d().get_view(), 2);
    assert!(r.label("Karıştırarak çal").is_some());
    assert_eq!(r.p.lists[LIKED_LIST].len(), 2);
}

#[test]
fn old_information_is_labelled_and_never_called_the_newest_for_sure() {
    let mut r = Rig::open(true);
    // Kayıttan açılış: yayınlar sıralı ama bu oturumda alınmadı.
    let mut d = Discography::default();
    d.append(page(0, 24, None));
    r.p.artist.set_disc(d);
    r.p.artist.saved_at = Some(now_ms() / 1000 - 3 * 86_400 - 60);
    r.shelves();
    r.p.artist_note(true);
    r.settle();
    assert!(r.d().get_note().contains("3 gün"), "{}", r.d().get_note());
    assert_eq!(r.d().get_latest_status(), 1);
    assert!(!r.d().get_latest_certain());
    // Ağ yanıtı gelince not kalkar.
    r.p.artist_save(&artist("Umay Karan"), r.p.route_gen);
    r.releases(true, Ok(page(0, 24, None)));
    assert!(r.d().get_note().is_empty() && r.d().get_latest_certain());
}

#[test]
fn the_wide_picture_is_used_only_when_there_is_one_and_falls_back() {
    let thumb = |w: u32, h: u32| flowy_plugin_api::Thumbnail {
        url: format!("https://ornek/{w}x{h}"),
        width: w,
        height: h,
    };
    let wide = [
        thumb(540, 225),
        thumb(1440, 600),
        thumb(1920, 800),
        thumb(2880, 1200),
    ];
    let pick = |t: &[_], phone| crate::pages::artist_hero_art(t, phone).map(|(u, _)| u);
    assert_eq!(pick(&wide, false).unwrap(), "https://ornek/1920x800");
    assert_eq!(pick(&wide, true).unwrap(), "https://ornek/2880x1200");
    assert_eq!(pick(&[thumb(1200, 1200), thumb(540, 225)], false), None);

    let mut r = Rig::open(false);
    let mut a = artist("Umay Karan");
    a.summary.thumbnails = wide.to_vec();
    r.p.detail_loaded(r.p.route_gen, Page::Artist, artist_vm(&a));
    assert!(r.d().get_hero());
    let (url, px) = r.p.detail_art_req.clone();
    r.p.on_thumb(crate::images::ThumbResult {
        url,
        px,
        fallback: false,
        buffer: None,
        accent: None,
    });
    assert!(!r.d().get_hero(), "kare resim geniş başlığa gerilmez");
    assert_eq!(r.p.detail_art_req.1, LARGE_ART_PX);
}

#[test]
fn a_late_answer_for_another_artist_keeps_the_note() {
    let mut r = Rig::open(false);
    r.p.artist.saved_at = Some(now_ms() / 1000);
    r.p.artist_note(true);
    let mut other = artist("Başka");
    other.summary.id = "UCbaska".into();
    r.p.artist_save(&other, r.p.route_gen);
    assert!(!r.d().get_note().is_empty());
}

#[test]
fn a_song_with_several_artists_offers_a_choice() {
    let mut t = song("x");
    t.artists.push(ArtistRef {
        id: Some("UC2".into()),
        name: "Kerem Aytun".into(),
    });
    t.artists.push(ArtistRef {
        id: None,
        name: "Kimliksiz".into(),
    });
    let ids: Vec<String> = crate::pages::track_artists(&t)
        .into_iter()
        .map(|a| a.0)
        .collect();
    assert_eq!(ids, [ID, "UC2"]);
    let (entries, subs) = crate::pages::menu_entries_with(&t, false, false, 0, None);
    let go = |e: &[crate::MenuEntry]| {
        e.iter()
            .position(|e| e.action == MenuAction::GoArtist.index())
            .unwrap()
    };
    let at = go(&entries);
    assert!(entries[at].submenu);
    let labels: Vec<&str> = subs[at].iter().map(|e| e.label.as_str()).collect();
    assert_eq!(labels, ["Umay Karan", "Kerem Aytun"]);
    // Tek sanatçıda doğrudan gidilir.
    let (entries, _) = crate::pages::menu_entries_with(&song("y"), false, false, 0, None);
    assert!(!entries[go(&entries)].submenu);
}

#[test]
fn a_page_opened_before_the_network_client_still_gets_its_discography() {
    let mut r = Rig::open(false);
    r.p.dl.offline = false;
    assert!(!r.p.artist.page_loading);
    // İstemci, depo yanıtından önce hazır olur; sayfanın kendisi sonra dolar.
    r.connect();
    assert!(r.p.artist.page_loading, "diskografi istenmedi");
    let first = r.p.artist.page_task.clone().unwrap().id();
    r.shelves();
    r.p.artist_core_settled();
    let now = r.p.artist.page_task.clone().unwrap().id();
    assert_eq!(first, now, "ikinci istek açıldı");
    r.releases(true, Ok(page(0, 12, None)));
    r.p.artist_core_settled();
    assert!(
        !r.p.artist.page_loading,
        "gelen diskografi yeniden istenmez"
    );
}

#[test]
fn songs_wait_for_the_network_client_instead_of_failing() {
    let mut r = Rig::open(false);
    r.p.dl.offline = false;
    let mut d = Discography::default();
    d.append(page(0, 12, None));
    r.p.artist.set_disc(d);
    r.shelves();
    r.view(ArtistView::Discography, false);
    assert!(r.p.artist.track_tasks.is_empty());
    assert_eq!(r.d().get_items().row_data(0).unwrap().status, 0);
    r.connect();
    assert_eq!(r.p.artist.track_tasks.len(), 2);
}

#[test]
fn a_changed_list_never_keeps_the_old_layout() {
    // Kayıtlı uzun liste, ardından kısa taze liste; ikisi de diskografi görünümündeyken.
    let mut r = Rig::open(false);
    let mut d = Discography::default();
    d.append(page(0, 60, None));
    r.p.artist.set_disc(d);
    r.shelves();
    r.view(ArtistView::Discography, false);
    r.scroll(4000.0);
    r.releases(true, Ok(page(0, 3, None)));
    assert_eq!(r.d().get_shown(), 3);
    assert_eq!(r.names(), ["Yayın 000", "Yayın 001", "Yayın 002"]);
    // Başka sanatçının diskografisi doğrudan açılır: öncekinin yayınları görünmez.
    r.go(&ArtistView::Discography.route("UCbaska"), false);
    assert_eq!((r.d().get_shown(), r.names().len()), (0, 0));
    assert_eq!(r.d().get_content_h(), 0.0);
    r.p.artist_viewport(0.0, 600.0);
    // Raflar gelince liste onlarla dolar.
    let mut other = artist("Başka");
    other.summary.id = "UCbaska".into();
    other.albums.truncate(2);
    let vm = artist_vm(&other);
    r.p.detail_loaded(r.p.route_gen, Page::Artist, vm);
    r.settle();
    assert_eq!((r.d().get_shown(), r.names().len()), (2, 2));
}

#[test]
fn a_replaced_list_is_safe_before_it_is_laid_out() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 60, None)));
    r.view(ArtistView::Discography, false);
    r.scroll(4000.0);
    let mut d = Discography::default();
    d.append(page(0, 3, None));
    r.p.artist.set_disc(d);
    // Kaydırma ve seçim, yeni diziliş kurulmadan gelebilir.
    r.p.artist_viewport(4000.0, 600.0);
    assert!(r.p.artist.shown_rows().is_empty());
    // Başka sanatçının ana sayfası: öncekinin dizilişi kalmaz.
    r.p.artist_rearrange(false);
    r.go("UCbaska", false);
    assert!(r.p.artist.layout.order.is_empty() && r.p.artist.layout.items.is_none());
}

#[test]
fn an_answer_after_leaving_the_artist_is_ignored() {
    let mut r = Rig::open(false);
    r.shelves();
    let old = r.p.artist.seq;
    let s = r.ui.global::<AppState>();
    s.set_page(Page::Album);
    s.set_route_id("MPREb9".into());
    r.p.route_changed();
    r.p.artist_page_loaded(old, true, Err("yarıda kaldı".into()));
    assert!(!r.p.artist.page_failed);
    r.p.artist_page_loaded(old, true, Ok(page(0, 5, None)));
    assert!(!r.p.artist.fresh);
}

#[test]
fn selection_covers_only_the_rows_on_screen() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 6, None)));
    r.view(ArtistView::Discography, false);
    // Yükleme sırası ekran sırasından farklı: 1 (single), 0 (albüm), 3 (albüm).
    for id in ["MPREb1", "MPREb0", "MPREb3"] {
        r.p.artist.queue.retry(id);
        r.songs(id, 2);
    }
    assert_eq!(r.p.artist.shown_rows(), [2, 3, 0, 1, 4, 5]);
    // Aralık ekrandaki sırayı izler: 0. yayının ilk şarkısından 1. yayının ilkine.
    r.p.select_multi(RELEASE_LIST, Some(2), false, false);
    r.p.select_multi(RELEASE_LIST, Some(0), false, true);
    assert_eq!(r.selected(), [0, 2, 3]);
    // Albüm süzgeci 1. yayını gizler: seçimden düşer, Ctrl+A da onu almaz.
    r.d().set_filter(1);
    r.reorder();
    assert_eq!(r.selected(), [2, 3]);
    r.p.select_multi(RELEASE_LIST, None, false, false);
    assert_eq!(r.selected(), [2, 3, 4, 5]);
    // Diskografiden çıkınca görünmeyen seçim kalmaz.
    r.view(ArtistView::Main, true);
    assert!(r.selected().is_empty());
}

#[test]
fn a_new_order_starts_from_the_top() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 60, None)));
    r.view(ArtistView::Discography, false);
    r.scroll(4000.0);
    r.d().set_sort(1);
    r.reorder();
    assert_eq!(r.p.artist.y, 0.0);
    assert_eq!(r.names()[0], "Yayın 059");
}

#[test]
fn searching_an_unfinished_list_waits_and_offers_a_retry() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 100, Some("2"))));
    r.view(ArtistView::Discography, false);
    r.d().set_query("yayın 150".into());
    r.p.artist.page_loading = true;
    r.reorder();
    r.p.artist_publish();
    r.settle();
    assert_eq!(r.d().get_shown(), 0);
    assert!(r.label("Eşleşen yayın yok").is_none(), "daha aranıyor");
    r.releases(false, Err("ağ yok".into()));
    assert!(r.label("Eşleşen yayın yok").is_none());
    assert!(r.label("Diskografinin devamı alınamadı").is_some());
    assert!(r.label("Yeniden dene").is_some());
    r.releases(false, Ok(page(100, 60, None)));
    assert_eq!(r.names(), ["Yayın 150"]);
}

#[test]
fn a_played_release_card_records_its_artist() {
    let mut r = Rig::open(false);
    r.shelves();
    r.releases(true, Ok(page(0, 3, None)));
    let card = r.d().get_latest();
    assert_eq!(r.p.release_card_artist(&card).unwrap(), "Umay Karan");
    let other = CardItem {
        id: "MPREbaska".into(),
        ..card
    };
    assert_eq!(r.p.release_card_artist(&other), None);
}

fn wide_artist() -> Artist {
    let mut a = artist("Umay Karan");
    a.summary.thumbnails = vec![flowy_plugin_api::Thumbnail {
        url: "https://ornek/genis".into(),
        width: 1920,
        height: 800,
    }];
    a
}

fn thumb_result(px: u32, ok: bool) -> crate::images::ThumbResult {
    crate::images::ThumbResult {
        url: "https://ornek/genis".into(),
        px,
        fallback: false,
        buffer: ok.then(|| slint::SharedPixelBuffer::new(4, 2)),
        accent: None,
    }
}

#[test]
fn a_refresh_asks_again_for_the_wide_picture_that_failed() {
    let mut r = Rig::open(false);
    let show = |r: &mut Rig| {
        r.p.detail_loaded(r.p.route_gen, Page::Artist, artist_vm(&wide_artist()));
        r.settle();
    };
    show(&mut r);
    r.p.on_thumb(thumb_result(1920, false));
    assert!(!r.d().get_hero());
    show(&mut r);
    assert!(r.d().get_hero());
    assert_eq!(r.p.detail_art_req.1, 1920);
}

#[test]
fn a_late_wide_picture_does_not_fill_the_small_picture_cache() {
    let mut r = Rig::open(true);
    r.p.art.set_limit(1 << 20);
    r.p.on_thumb(thumb_result(1920, true));
    let has = |r: &Rig, px| {
        r.p.art
            .map
            .contains_key(&("https://ornek/genis".to_string(), px))
    };
    assert!(!has(&r, 1920));
    r.p.on_thumb(thumb_result(crate::images::PHONE_CARD_REQUEST_PX, true));
    assert!(has(&r, 512), "telefon kartı önbelleğe girer");
}

#[test]
fn a_fallback_photo_does_not_hide_a_later_large_photo_in_the_ui_cache() {
    let mut r = Rig::open(true);
    r.p.art.set_limit(1 << 20);
    let mut old = thumb_result(crate::images::PHONE_CARD_REQUEST_PX, true);
    old.url = crate::images::photo_key("https://lh3.googleusercontent.com/sanatci=w160-h160");
    let key = (old.url.clone(), old.px);
    old.fallback = true;
    r.p.on_thumb(old);
    assert!(r.p.art.get(&key).is_none());
    let mut large = thumb_result(key.1, true);
    large.url = key.0.clone();
    r.p.on_thumb(large);
    assert!(r.p.art.get(&key).is_some());
}

#[test]
fn hero_ratio_does_not_overflow() {
    let huge = [flowy_plugin_api::Thumbnail {
        url: "https://ornek/x".into(),
        width: u32::MAX,
        height: u32::MAX,
    }];
    assert!(crate::pages::artist_hero_art(&huge, false).is_none());
}

#[test]
fn the_square_picture_and_the_wide_one_never_swap_places() {
    let mut r = Rig::open(false);
    let show = |r: &mut Rig, wide: bool, square: &str| {
        let mut a = if wide {
            wide_artist()
        } else {
            artist("Umay Karan")
        };
        a.summary.thumbnails.push(flowy_plugin_api::Thumbnail {
            url: square.into(),
            width: 540,
            height: 540,
        });
        r.p.detail_loaded(r.p.route_gen, Page::Artist, artist_vm(&a));
        r.settle();
    };
    let has = |r: &Rig| (r.d().get_hero(), r.ui.global::<DetailState>().get_has_art());
    // Kare resim ekranda; tazelemede hem kare hem geniş görsel yeni geliyor.
    show(&mut r, false, "https://ornek/kare1");
    r.p.show_detail_art(Image::default(), None);
    assert_eq!(has(&r), (false, true));
    show(&mut r, true, "https://ornek/kare2");
    assert_eq!(has(&r), (true, false), "kare resim geniş başlığa gerildi");
    // Geniş görsel geldi; sonraki tazelemede kaldırılmış.
    r.p.on_thumb(thumb_result(1920, true));
    assert_eq!(has(&r), (true, true));
    show(&mut r, true, "https://ornek/kare2");
    assert_eq!(has(&r), (true, true), "aynı bilgi görseli söndürmez");
    show(&mut r, false, "https://ornek/kare2");
    assert_eq!(has(&r), (false, false), "eski geniş görsel kaldı");
    assert_eq!(r.p.detail_art_req.1, LARGE_ART_PX);
}

#[test]
fn a_late_answer_of_an_earlier_visit_keeps_the_note() {
    let mut r = Rig::open(false);
    let old = r.p.route_gen;
    r.go("UCbaska", false);
    r.go(ID, true);
    r.shelves();
    r.p.artist.saved_at = Some(now_ms() / 1000);
    r.p.artist_note(true);
    r.p.detail_net_settled(r.p.route_gen, true);
    let done = r.p.detail_net_done;
    let jobs = r._jobs.len();
    let late = || RawDetail::Artist(artist("Umay Karan"));
    r.p.detail_arrived(old, Page::Artist, ID.into(), late());
    assert!(!r.d().get_note().is_empty(), "not silindi");
    assert!(r.p.artist.saved_at.is_some());
    assert_eq!((r.p.detail_net_done, r.p.detail_net_down), (done, true));
    assert!(r._jobs.len() > jobs, "yeni bilgi yine kaydedilir");
    // Bu ziyaretin yanıtı notu kaldırır.
    r.p.detail_arrived(r.p.route_gen, Page::Artist, ID.into(), late());
    assert!(r.d().get_note().is_empty() && !r.p.detail_net_down);
}

/// Ağ istemcisi gelince açık sayfanın depo işleri (yeniden yükleme) sayılır.
fn jobs_after_connect(r: &mut Rig) -> usize {
    while r._jobs.try_recv().is_ok() {}
    r.connect();
    r._jobs.len()
}

#[test]
fn a_page_that_waited_for_the_network_does_not_reload_the_next_one() {
    fn open(page: Page, id: &str) -> Rig {
        let mut r = Rig::open(false);
        r.p.dl.offline = false;
        // Albüm, ağ istemcisi olmadan açıldı ve onu bekliyor.
        let go = |r: &mut Rig, page, id: &str| {
            let s = r.ui.global::<AppState>();
            s.set_page(page);
            s.set_route_id(id.into());
            s.set_nav_back(false);
            r.p.route_changed();
            r.settle();
        };
        go(&mut r, Page::Album, "MPREbekleyen");
        let seq = r.p.route_gen;
        r.p.load_detail_net(seq, Page::Album, "MPREbekleyen".into(), None);
        assert!(r.p.detail_waiting);
        go(&mut r, page, id);
        r
    }
    // Test penceresi iş parçacığı başına bir kez kurulabilir.
    let alone = |f: fn(Page, &str), page, id: &'static str| {
        std::thread::spawn(move || f(page, id)).join().unwrap();
    };
    for (page, id) in [
        (Page::Artist, "UCbaska"),
        (Page::Album, "MPREb7"),
        (Page::Playlist, "PLuzak"),
        (Page::Playlist, "local:1"),
        (Page::Playlist, crate::pages::LIKED_ROUTE),
    ] {
        // Depo yanıtı yolda: istemci gelince sayfa ikinci kez yüklenmez.
        let check = |page, id: &str| {
            let mut r = open(page, id);
            assert!(!r.p.detail_waiting, "{id}");
            assert_eq!(jobs_after_connect(&mut r), 0, "{id} iki kez yüklendi");
        };
        alone(check, page, id);
    }
    for (page, id) in [
        (Page::Artist, "UCbaska"),
        (Page::Album, "MPREb7"),
        (Page::Playlist, "PLuzak"),
    ] {
        // Depo yanıtı istemciden önce geldi: sayfa bekler ve bir kez yüklenir.
        let check = |page, id: &str| {
            let mut r = open(page, id);
            r.p.load_detail_net(r.p.route_gen, page, id.into(), None);
            assert!(r.p.detail_waiting, "{id}");
            assert_eq!(jobs_after_connect(&mut r), 1, "{id}");
            r.p.route_changed();
            assert_eq!(r._jobs.len(), 1, "{id} yeniden yüklendi");
        };
        alone(check, page, id);
    }
}

#[test]
fn back_to_a_discography_that_loads_again_keeps_the_place_on_the_desktop() {
    back_to_a_reloaded_discography(false);
}

#[test]
fn back_to_a_discography_that_loads_again_keeps_the_place_on_the_phone() {
    back_to_a_reloaded_discography(true);
}

fn back_to_a_reloaded_discography(phone: bool) {
    let saved = || {
        let mut d = Discography::default();
        d.append(page(0, 60, None));
        d
    };
    // `artist_fetch` yanıtı: kayıtlı diskografi yerleşir.
    let arrive = |r: &mut Rig, d: Discography| {
        let before = r.p.artist.set_disc(d);
        r.p.artist_publish();
        r.p.artist_rearrange_from(Some(before));
        r.settle();
    };
    // Çevrimdışı: diskografi yalnız kayıttan, oturumda tutulmaz.
    let mut r = Rig::open(phone);
    arrive(&mut r, saved());
    r.shelves();
    r.view(ArtistView::Discography, false);
    // Üstteki bir yayının şarkıları yüklü: dönüşte yükseklikler başka olacak.
    r.songs("MPREb0", 1);
    r.scroll(3000.0);
    let y = r.d().get_disco_y();
    assert!(y > 1500.0, "kaymadı: {y}");
    let name = r
        .d()
        .get_items()
        .iter()
        .find(|i| i.y > y + 10.0)
        .unwrap()
        .card
        .title
        .to_string();
    let seen = r.top_of(&name);

    r.go("UCbaska", false);
    r.view(ArtistView::Discography, true);
    assert_eq!(r.d().get_shown(), 0, "liste daha gelmedi");
    // Gelmeden yeniden çıkıp dönmek de yeri unutturmaz.
    r.go("UCbaska", false);
    r.view(ArtistView::Discography, true);
    arrive(&mut r, saved());
    r.shelves();
    let now = r.top_of(&name);
    assert!((now - seen).abs() < 2.0, "{name}: {seen} yerine {now}");
    assert!(r.p.artist.returning.is_none());

    // Döndükten sonra kaydırılan yer, gelen taze listeyle geri çekilmez.
    r.scroll(600.0);
    let y = r.d().get_disco_y();
    r.releases(true, Ok(page(0, 60, None)));
    assert!((r.d().get_disco_y() - y).abs() < 1.0);
}

#[test]
fn retrying_the_client_takes_the_discography_out_of_the_error() {
    let mut r = Rig::open(false);
    r.p.dl.offline = false;
    r.p.set_meta_failed();
    r.view(ArtistView::Discography, false);
    assert!(r.d().get_page_failed());
    assert_eq!(r.d().get_status(), 2);
    r.p.set_core_retry(std::rc::Rc::new(|| {}));
    r.p.artist_retry();
    assert_eq!((r.d().get_page_failed(), r.d().get_status()), (false, 0));
    // Yine kurulamazsa hata geri gelir.
    r.p.set_meta_failed();
    assert!(r.d().get_page_failed());
}

#[test]
fn a_failed_refresh_of_a_saved_discography_offers_one_retry() {
    let mut r = Rig::open(false);
    let mut d = Discography::default();
    d.append(page(0, 24, None));
    r.p.artist.set_disc(d);
    r.shelves();
    let buttons = |r: &Rig, y: f32| {
        r.d().set_main_y(y);
        r.d().set_restore_seq(r.d().get_restore_seq() + 1);
        r.settle();
        ElementHandle::find_by_accessible_label(&r.ui, "Yeniden dene")
            .filter(|e| {
                e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button)
            })
            .count()
    };
    assert_eq!(buttons(&r, 900.0), 0);
    r.releases(true, Err("ağ yok".into()));
    assert_eq!(r.d().get_status(), 1, "kayıtlı liste duruyor");
    assert_eq!(buttons(&r, 900.0), 1);
    // Çevrimdışı notu varken yalnız onun düğmesi kalır.
    r.p.artist.saved_at = Some(now_ms() / 1000);
    r.p.artist_note(true);
    r.settle();
    assert_eq!((buttons(&r, 0.0), buttons(&r, 900.0)), (1, 0));
}

/// Diskografide aşağı inilir, başka sanatçıya gidilip geri dönülür; liste daha gelmemiştir.
/// Çıkmadan önce ekranda görünenler de döndürülür.
fn leave_and_come_back(phone: bool, grid: bool) -> (Rig, Vec<(String, f32)>) {
    let mut r = Rig::open(phone);
    r.saved(page(0, 120, None).releases);
    r.shelves();
    r.d().set_grid(grid);
    r.view(ArtistView::Discography, false);
    r.run();
    r.wheel(3030.0);
    let seen = r.on_screen();
    assert!(!seen.is_empty());
    assert!(seen.iter().all(|(n, _)| n != "Yayın 000"), "kaymadı");
    r.go("UCbaska", false);
    r.run();
    r.view(ArtistView::Discography, true);
    r.run();
    assert_eq!(r.d().get_shown(), 0, "liste daha gelmedi");
    (r, seen)
}

/// Yükseklikler hiç değişmese de (şarkı yüklenmemiş) liste gerçekten eski yerine iner.
fn back_shows_the_same_screen(phone: bool, grid: bool) {
    let (mut r, seen) = leave_and_come_back(phone, grid);
    r.saved(page(0, 120, None).releases);
    assert_eq!(r.on_screen(), seen);
    assert!(r.p.artist.returning.is_none());
}

#[test]
fn back_shows_the_same_screen_in_the_list_on_the_desktop() {
    back_shows_the_same_screen(false, false);
}

#[test]
fn back_shows_the_same_screen_in_the_grid_on_the_desktop() {
    back_shows_the_same_screen(false, true);
}

#[test]
fn back_shows_the_same_screen_in_the_list_on_the_phone() {
    back_shows_the_same_screen(true, false);
}

#[test]
fn back_shows_the_same_screen_in_the_grid_on_the_phone() {
    back_shows_the_same_screen(true, true);
}

#[test]
fn back_to_a_grid_with_a_new_release_keeps_the_offset_inside_the_row() {
    let (mut r, seen) = leave_and_come_back(false, true);
    let place = r.p.artist.returning.clone().unwrap().at.unwrap();
    assert!(place.down > 5.0, "{place:?}");
    // Bir yeni yayın her kartı bir ileri iter: satırın son kartı sonraki satırın başına geçer.
    let mut now = vec![release(500, 2027, AlbumKind::Single)];
    now.extend(page(0, 120, None).releases);
    r.saved(now);
    // Kartlar bir kaydı ama satırlar ekranda aynı yükseklikte duruyor.
    let tops = |v: &[(String, f32)]| {
        let mut t: Vec<f32> = v.iter().map(|x| x.1).collect();
        t.dedup();
        t
    };
    assert_eq!(tops(&r.on_screen()), tops(&seen));
}

#[test]
fn a_release_that_is_gone_does_not_hold_the_scroll_position() {
    let (mut r, _) = leave_and_come_back(false, false);
    let gone = r.p.artist.returning.clone().unwrap().at.unwrap().id;
    let mut left = page(0, 120, None).releases;
    left.retain(|x| x.id != gone);
    // Kayıtlı listede yok ama ağ yanıtı bekleniyor: daha gelebilir.
    r.saved(left.clone());
    assert!(r.p.artist.returning.is_some());
    let last = ReleasePage {
        releases: left,
        next: None,
        ordered: true,
    };
    r.p.artist_page_loaded(r.p.artist.seq, true, Ok(last));
    r.run();
    assert!(r.p.artist.returning.is_none(), "başka sayfa gelmeyecek");
    stays_while_songs_arrive(&mut r);
}

#[test]
fn a_failed_page_ends_the_search_for_the_old_place() {
    let (mut r, _) = leave_and_come_back(false, false);
    // Kısa liste: aranan yayın yok.
    r.saved(page(0, 6, None).releases);
    assert!(r.p.artist.returning.is_some());
    r.p.artist_page_loaded(r.p.artist.seq, true, Err("ağ yok".into()));
    r.run();
    assert!(r.p.artist.returning.is_none());
    stays_while_songs_arrive(&mut r);
}

/// Biraz (bildirim adımından az) yukarı kaydırılır; üstteki yayının şarkıları gelip yüksekliği
/// değiştirince ekrandakiler yerinden oynamaz.
fn stays_while_songs_arrive(r: &mut Rig) {
    r.wheel(-30.0);
    let seen = r.on_screen();
    assert!(!seen.is_empty());
    let g = r.p.artist.queue.generation();
    r.p.release_tracks_loaded(g, "MPREb0".into(), Some(vec![song("tek")]));
    r.run();
    assert_eq!(r.on_screen(), seen);
}

#[test]
fn a_place_on_a_later_page_is_looked_for() {
    let (mut r, _) = leave_and_come_back(false, false);
    // İlk sayfada yok, devamı var: ekran sona yakın olmasa da istenir.
    let mut first = page(0, 120, Some("D"));
    let gone = r.p.artist.returning.clone().unwrap().at.unwrap().id;
    first.releases.retain(|x| x.id != gone);
    r.p.artist_page_loaded(r.p.artist.seq, true, Ok(first));
    assert!(r.p.artist.returning.is_some());
    assert!(r.p.artist.wants_more(false));
}

/// Oturumda hatırlanan listeye dönüş: sayfa kurulurken ölçü bildirimi yeri bozmaz.
fn back_to_a_remembered_list(phone: bool, grid: bool) {
    let mut r = Rig::open(phone);
    r.releases(true, Ok(page(0, 120, None)));
    r.shelves();
    r.d().set_grid(grid);
    r.view(ArtistView::Discography, false);
    r.run();
    r.wheel(3030.0);
    let seen = r.on_screen();
    assert!(!seen.is_empty());
    r.go("UCbaska", false);
    r.run();
    r.view(ArtistView::Discography, true);
    r.run();
    assert_eq!(r.on_screen(), seen);
}

#[test]
fn back_to_a_remembered_grid_on_the_desktop() {
    back_to_a_remembered_list(false, true);
}

#[test]
fn back_to_a_remembered_list_on_the_phone() {
    back_to_a_remembered_list(true, false);
}

/// Masaüstü ızgarasında tam bir satır başına inilip çıkılır. Geri dönüş başlar ama sayfa daha
/// çizilmez: liste ondan önce gelebilir.
fn come_back_before_the_page_is_drawn() -> (Rig, Vec<(String, f32)>) {
    let mut r = Rig::open(false);
    r.saved(page(0, 120, None).releases);
    r.shelves();
    r.d().set_grid(true);
    r.view(ArtistView::Discography, false);
    r.run();
    r.wheel(10.0 * r.d().get_cell_h());
    let seen = r.on_screen();
    assert_eq!(seen[0].0, "Yayın 040");
    r.go("UCbaska", false);
    r.run();
    let s = r.ui.global::<AppState>();
    s.set_route_id(ArtistView::Discography.route(ID).into());
    s.set_nav_back(true);
    r.p.route_changed();
    assert!(r.p.artist.returning.is_some());
    (r, seen)
}

#[test]
fn a_place_that_is_now_the_top_is_shown_at_the_top() {
    let (mut r, seen) = come_back_before_the_page_is_drawn();
    let first = r.p.artist.returning.clone().unwrap().at.unwrap();
    assert_eq!((first.id.as_str(), first.down), ("MPREb43", 0.0));
    r.saved(page(43, 77, None).releases);
    assert_eq!(r.on_screen()[0], ("Yayın 043".to_string(), seen[0].1));
}

#[test]
fn a_short_list_before_the_page_is_drawn_does_not_forget_the_place() {
    let (mut r, seen) = come_back_before_the_page_is_drawn();
    // Bir satırlık kayıt: aranan yayın yok, liste kaymıyor.
    r.saved(page(0, 4, None).releases);
    assert_eq!(r.on_screen()[0].0, "Yayın 000");
    assert!(r.p.artist.returning.is_some(), "kimse kaydırmadı");
    r.p.artist_page_loaded(r.p.artist.seq, true, Ok(page(0, 120, None)));
    r.run();
    assert_eq!(r.on_screen(), seen);
}

#[test]
fn a_new_column_count_with_the_same_card_size_is_measured() {
    let mut r = Rig::open(true);
    r.saved(page(0, 120, None).releases);
    r.shelves();
    r.d().set_grid(true);
    r.view(ArtistView::Discography, false);
    r.run();
    let cell = r.d().get_cell_h();
    assert_eq!((r.d().get_cols(), r.d().get_content_h()), (2, 60.0 * cell));
    // 390 ve 756 pikselde kart eni aynıdır: (350 + 16) / 2 = (716 + 16) / 4.
    r.ui.window().set_size(LogicalSize::new(756.0, 844.0));
    r.run();
    assert_eq!(r.d().get_cell_h(), cell);
    assert_eq!((r.d().get_cols(), r.d().get_content_h()), (4, 30.0 * cell));
}

fn saved_grid(phone: bool) -> Rig {
    let mut r = Rig::open(phone);
    r.saved(page(0, 120, None).releases);
    r.shelves();
    r.d().set_grid(true);
    r.view(ArtistView::Discography, false);
    r.run();
    r
}

#[test]
fn back_keeps_the_pixels_between_grid_notifications_on_the_desktop() {
    back_between_grid_notifications(false);
}

#[test]
fn back_keeps_the_pixels_between_grid_notifications_on_the_phone() {
    back_between_grid_notifications(true);
}

fn back_between_grid_notifications(phone: bool) {
    let mut r = saved_grid(phone);
    r.wheel(3040.0);
    r.wheel(70.0);
    let seen = r.on_screen();
    assert_eq!(r.d().get_disco_y(), 3110.0);
    assert_eq!(r.p.artist.y, 3040.0);
    r.go("UCbaska", false);
    r.run();
    r.view(ArtistView::Discography, true);
    r.run();
    r.saved(page(0, 120, None).releases);
    assert_eq!(r.d().get_disco_y(), 3110.0);
    assert_eq!(r.on_screen(), seen);
}

#[test]
fn a_clipped_restore_reports_the_visible_position() {
    let mut r = saved_grid(false);
    r.d().set_disco_target(50000.0);
    r.d().set_restore_seq(r.d().get_restore_seq() + 1);
    r.run();
    let end = r.d().get_content_h() + 80.0 - r.p.artist.h;
    assert_eq!(r.d().get_disco_y(), end);
    assert_eq!(r.p.artist.y, end);
    assert_eq!(r.d().get_disco_target(), 50000.0);
}

#[test]
fn a_restore_past_the_end_from_the_end_reports_the_visible_position() {
    let mut r = saved_grid(false);
    r.wheel(100_000.0);
    let end = r.d().get_disco_y();
    r.d().set_disco_target(50000.0);
    r.d().set_restore_seq(r.d().get_restore_seq() + 1);
    r.run();
    assert_eq!(r.d().get_disco_y(), end);
}

/// Sütun sayısı değişince liste kısalır. Kaydırma alanı Rust'ın yeni yerini uygulamadan önce
/// kendi alt sınırını bildirebilir: bu, kullanıcının kaydırması değildir.
fn a_clamp_reported_before_the_new_place_is_applied(grown: f32) {
    let mut r = saved_grid(false);
    r.wheel(27.0 * r.d().get_cell_h());
    r.releases(true, Ok(page(0, 40, Some("2"))));
    r.run();
    assert!(r.p.artist.returning.is_some());
    let (y, h) = (r.d().get_disco_y(), r.p.artist.h);
    r.d().set_cols(r.d().get_cols() + 3);
    r.p.artist_rearrange(true);
    let h = h + grown;
    let max = r.d().get_content_h() + 80.0 - h;
    assert!(max < y);
    r.p.artist_viewport(max, h);
    assert!(r.p.artist.returning.is_some(), "kimse kaydırmadı");
    r.run();
    assert!(r.p.artist.returning.is_some(), "yeni yer uygulandı");
}

#[test]
fn a_clamp_before_the_new_place_keeps_the_return_at_the_same_height() {
    a_clamp_reported_before_the_new_place_is_applied(0.0);
}

#[test]
fn a_clamp_before_the_new_place_keeps_the_return_in_a_taller_window() {
    a_clamp_reported_before_the_new_place_is_applied(350.0);
}

#[test]
fn reconnecting_on_the_same_discography_keeps_the_pending_return() {
    let (mut r, seen) = leave_and_come_back(false, true);
    r.connect();
    assert!(r.p.artist.returning.is_some());
    r.releases(true, Ok(page(0, 120, None)));
    r.run();
    assert_eq!(r.on_screen(), seen);
}

#[test]
fn a_refresh_follows_the_visible_release_across_pages_and_resize() {
    let mut r = saved_grid(false);
    let y = 27.0 * r.d().get_cell_h() + 30.0;
    r.wheel(y);
    let seen = r.on_screen();
    let h = r.p.artist.h;
    r.releases(true, Ok(page(0, 100, Some("2"))));
    r.run();
    assert!(r.p.artist.returning.is_some());
    assert!(r.p.artist.wants_more(false));
    r.ui.window().set_size(LogicalSize::new(1280.0, 1181.0));
    r.run();
    assert!(r.p.artist.h > h);
    assert!(r.d().get_disco_y() < 25.0 * r.d().get_cell_h() - h);
    assert!(r.p.artist.returning.is_some());
    r.releases(false, Ok(page(100, 20, None)));
    r.run();
    assert_eq!(r.d().get_disco_y(), y);
    assert!(r.on_screen().starts_with(&seen));
    assert!(r.p.artist.returning.is_none());
}

/// Dönülecek yayın sonraki sayfadayken pencere büyür: alt sınırdaki kırpma kaydırma sayılmaz.
fn pending_return_survives_a_resize(phone: bool, grid: bool, size: LogicalSize) {
    let (mut r, seen) = leave_and_come_back(phone, grid);
    r.saved(page(0, 120, None).releases);
    assert_eq!(r.on_screen(), seen);
    let y = r.d().get_disco_y();
    let id = seen[0].0.clone();
    r.go("UCbaska", false);
    r.run();
    r.view(ArtistView::Discography, true);
    r.run();
    // Kayıtlı liste kalınan yerden kısa: liste sona yaslanır.
    let back = r.p.artist.returning.clone().unwrap();
    let short = if grid { 40 } else { 6 };
    r.releases(true, Ok(page(0, short, Some("2"))));
    r.run();
    assert!(r.p.artist.returning.is_some());
    assert!(r.d().get_disco_y() > 0.0 && r.d().get_disco_y() < back.y);
    r.ui.window().set_size(size);
    r.run();
    assert!(r.p.artist.returning.is_some(), "kimse kaydırmadı");
    r.releases(false, Ok(page(short, 120 - short, None)));
    r.run();
    if !grid {
        assert_eq!(r.d().get_disco_y(), y);
    }
    assert!(r.on_screen().iter().any(|(n, _)| *n == id), "{id}");
}

#[test]
fn a_pending_return_survives_a_taller_window() {
    pending_return_survives_a_resize(false, false, LogicalSize::new(1280.0, 1181.0));
}

#[test]
fn a_pending_return_survives_a_maximized_window_in_the_grid() {
    pending_return_survives_a_resize(false, true, LogicalSize::new(1920.0, 1181.0));
}

#[test]
fn a_pending_return_survives_a_taller_phone_screen() {
    pending_return_survives_a_resize(true, false, LogicalSize::new(390.0, 1194.0));
}

#[test]
fn scrolling_while_waiting_for_a_later_page_cancels_the_return() {
    let mut r = saved_grid(false);
    r.wheel(27.0 * r.d().get_cell_h());
    r.releases(true, Ok(page(0, 100, Some("2"))));
    r.run();
    assert!(r.p.artist.returning.is_some());
    r.wheel(-20.0);
    let y = r.d().get_disco_y();
    r.releases(false, Ok(page(100, 20, None)));
    r.run();
    assert_eq!(r.d().get_disco_y(), y);
    assert!(r.p.artist.returning.is_none());
}

#[test]
fn leaving_for_an_album_between_notifications_keeps_the_new_position() {
    let mut r = saved_grid(false);
    r.wheel(27.0 * r.d().get_cell_h());
    r.releases(true, Ok(page(0, 100, Some("2"))));
    r.run();
    assert!(r.p.artist.returning.is_some());
    let before = r.p.artist.y;
    let down = if before % 80.0 >= 20.0 { -20.0 } else { 20.0 };
    r.wheel(down);
    let y = r.d().get_disco_y();
    assert_eq!(y, before + down);
    assert_eq!(r.p.artist.y, before);
    let seen = r.on_screen();
    let s = r.ui.global::<AppState>();
    s.set_page(Page::Album);
    let album = r
        .d()
        .get_items()
        .iter()
        .find(|i| i.card.title == seen[0].0)
        .unwrap();
    s.set_route_id(album.card.id);
    s.set_nav_back(false);
    r.p.route_changed();
    r.run();
    r.view(ArtistView::Discography, true);
    r.run();
    assert_eq!(r.d().get_disco_y(), y);
    assert_eq!(r.on_screen(), seen);
    assert!(r.p.artist.returning.is_none());
}

#[test]
fn two_steps_back_through_the_artist_keep_the_release_anchor() {
    let mut r = saved_grid(false);
    r.wheel(10.0 * r.d().get_cell_h());
    let top = r.top_of("Yayın 043");
    r.view(ArtistView::Main, false);
    r.go("UCbaska", false);
    r.view(ArtistView::Main, true);
    r.run();
    r.view(ArtistView::Discography, true);
    r.run();
    let back = r.p.artist.returning.as_ref().unwrap();
    assert_eq!(back.at.as_ref().unwrap().id, "MPREb43");
    let mut now = vec![release(500, 2027, AlbumKind::Single)];
    now.extend(page(0, 120, None).releases);
    r.saved(now);
    assert_eq!(r.top_of("Yayın 043"), top);
}
