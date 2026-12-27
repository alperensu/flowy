//! Bilgisayardaki listelerin bu cihazda sıralanması: gerçek pencere, bellekteki depo ve ayna.
//! Yenilemeler elle verilir (`open` / `reload`), ağa çıkılmaz.

use std::sync::Arc;

use flowy_store::Store;
use slint::Model;

use super::detail_refresh_tests::{Rig, songs};
use super::lan_ctl::read_lan_page;
use super::*;
use crate::lan_service::{LanService, ServiceConfig};
use crate::pages::LanView;

const PC: &str = "11111111-1111-4111-8111-111111111111";
const PC2: &str = "44444444-4444-4444-8444-444444444444";
const LIST: &str = "22222222-2222-4222-8222-222222222222";

/// (ad, sanatçı, saniye, satır kimliği)
type Row = (&'static str, &'static str, u64, &'static str);

/// Aynı şarkı ("Bora") iki kez: ilk ve son satır.
const ROWS: [Row; 5] = [
    ("Bora", "Zeki", 300, "u-bora-1"),
    ("Deniz", "Ayla", 100, "u-deniz"),
    ("Çınar", "Mert", 200, "u-cinar"),
    ("Ada", "Ayla", 400, "u-ada"),
    ("Bora", "Zeki", 300, "u-bora-2"),
];

/// Addan üretilen 11 karakterlik şarkı kimliği: aynı ad aynı şarkıdır.
fn vid(title: &str) -> String {
    let ascii = title.to_lowercase().replace('ç', "c").replace('ı', "i");
    format!("{ascii:_<11}")
}

fn key(title: &str) -> String {
    format!("ytmusic:{}", vid(title))
}

struct Pc {
    r: Rig,
    st: Store,
    _dir: tempfile::TempDir,
}

fn mirror(st: &Store, host: &str, rows: &[Row]) {
    let snap = st.lan_mirror_begin(host).unwrap();
    st.lan_mirror_put_playlist(
        host,
        snap,
        &flowy_store::MirrorPlaylist {
            playlist_id: LIST.into(),
            name: "Yolculuk".into(),
            track_count: rows.len() as u32,
        },
    )
    .unwrap();
    for (i, (title, artist, secs, uid)) in rows.iter().enumerate() {
        let json = serde_json::json!({
            "kind": "ref", "provider": "ytmusic", "id": vid(title), "title": title,
            "artists": [artist], "album": null, "duration_ms": secs * 1000
        });
        st.lan_mirror_put_entry_uid(host, snap, LIST, i as i64, &json.to_string(), Some(uid))
            .unwrap();
    }
    st.lan_mirror_activate(host, snap, 1, "dev").unwrap();
}

impl Pc {
    fn open(rows: &[Row]) -> Pc {
        let mut r = Rig::open(songs(3));
        slint::select_bundled_translation("tr").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let st = Store::open_in_memory().unwrap();
        for host in [PC, PC2] {
            st.lan_host_put(&flowy_store::LanHostRecord {
                host_id: host.into(),
                label: "Masaüstü".into(),
                address: "10.0.0.2".into(),
                port: 1,
                fingerprint: String::new(),
                device_id: "dev".into(),
                paired_at: 0,
                active_snapshot: None,
                catalog_revision: 0,
                refreshed_at: None,
                stale: false,
            })
            .unwrap();
            use flowy_lan::wire::{CAP_LIBRARY_OPS, CAP_LIBRARY_PLAYLISTS};
            st.lan_host_caps_put(
                host,
                &[
                    CAP_LIBRARY_OPS.to_string(),
                    CAP_LIBRARY_PLAYLISTS.to_string(),
                ],
            );
        }
        st.lan_set_account_home(PC).unwrap();
        mirror(&st, PC, rows);
        mirror(&st, PC2, rows);
        let (approver, _requests) = flowy_lan::ChannelApprover::new(Duration::from_secs(1));
        r.p.test_lan = Some(
            LanService::new(
                st.clone(),
                flowy_local::LocalLibrary::new(st.clone(), dir.path().join("covers")),
                dir.path(),
                Arc::new(approver),
                ServiceConfig::default(),
            )
            .unwrap(),
        );
        let mut pc = Pc { r, st, _dir: dir };
        pc.go(PC);
        pc
    }

    /// Bu bilgisayarın listesi açılır (sayfa değişir, sonra satırlar gelir).
    fn go(&mut self, host: &str) {
        let id = LanView::Playlist(LIST.into()).route_id(host);
        self.r
            .ui
            .global::<AppState>()
            .set_route_id(id.as_str().into());
        self.r.p.route_changed();
        self.arrive();
    }

    fn arrive(&mut self) {
        let Some(PlaylistRoute::Lan { host, view }) = PlaylistRoute::parse(&self.r.p.route.1)
        else {
            panic!("bilgisayar sayfası değil")
        };
        let service = self.r.p.test_lan.clone().unwrap();
        let key = lan_sort_setting(&self.r.p.route.1);
        let page = read_lan_page(service.receiver(), &host, &view, &key).unwrap();
        let rec = self.st.lan_host(&host).unwrap().unwrap();
        let seq = self.r.p.route_gen;
        self.r.p.show_lan_page(seq, rec, view, page, HashMap::new());
        self.r.settle();
    }

    /// Arka planda yenileme.
    fn reload(&mut self) {
        self.r.p.reload_detail();
        self.arrive();
    }

    fn sort(&mut self, field: SortField, descending: bool) {
        self.r.p.change_playlist_sort(field as i32, descending);
        self.r.settle();
        self.run();
    }

    fn run(&self) {
        for job in self.r.jobs.try_iter() {
            job(&self.st);
        }
    }

    /// Ekrandaki satırlar; çalma da bu listeden başlar. Pencere modeli ve satır kimlikleri aynı
    /// sırada olmalı.
    fn shown(&self) -> Vec<String> {
        let ids: Vec<String> = self.r.p.lists["detail"]
            .iter()
            .map(|t| t.title.clone())
            .collect();
        let d = self.r.ui.global::<DetailState>();
        let titles: Vec<String> = d.get_tracks().iter().map(|t| t.title.into()).collect();
        assert_eq!(titles, ids, "ekran ve çalma sırası ayrıldı");
        if let Some(a) = &self.r.p.account_rows {
            let keys: Vec<String> = a.rows.iter().map(|(k, _)| k.clone()).collect();
            let want: Vec<String> = self.r.p.lists["detail"].iter().map(track_key).collect();
            assert_eq!(keys, want, "satır kimlikleri başka sırada");
        }
        ids
    }

    fn uids(&self) -> Vec<String> {
        let a = self.r.p.account_rows.as_ref().expect("hesap satırları");
        a.rows.iter().map(|(_, u)| u.clone().unwrap()).collect()
    }

    /// Bilgisayara gidecek işlemler: tür ve satır kimliği.
    fn sent(&self) -> Vec<(String, String)> {
        let ops = self.st.lan_outbox_list(PC).unwrap();
        ops.into_iter()
            .map(|o| {
                let uid = o.raw.op["entry_uid"].as_str().unwrap_or("").to_string();
                (o.kind, uid)
            })
            .collect()
    }

    /// Satırın menüsündeki eylemler.
    fn menu(&mut self, i: usize) -> (MenuCtx, Vec<i32>) {
        let key = track_key(&self.r.p.lists["detail"][i]);
        self.r
            .p
            .row_menu("detail".into(), i as i32, &key, 10.0, 10.0);
        let m = self.r.ui.global::<MenuState>();
        let actions = m.get_entries().iter().map(|e| e.action).collect();
        (self.r.p.menu.clone().expect("menü"), actions)
    }
}

const OWN: [&str; 5] = ["Bora", "Deniz", "Çınar", "Ada", "Bora"];
const BY_TITLE: [&str; 5] = ["Ada", "Bora", "Bora", "Çınar", "Deniz"];

#[test]
fn a_computer_list_sorts_by_every_field_and_never_writes_to_the_computer() {
    let mut pc = Pc::open(&ROWS);
    assert_eq!(pc.shown(), OWN);
    pc.sort(SortField::Title, false);
    assert_eq!(pc.shown(), BY_TITLE);
    assert_eq!(
        pc.uids(),
        ["u-ada", "u-bora-1", "u-bora-2", "u-cinar", "u-deniz"]
    );
    pc.sort(SortField::Title, true);
    assert_eq!(pc.shown(), ["Deniz", "Çınar", "Bora", "Bora", "Ada"]);
    // Eşitlikte liste sırası azalan görünümde de korunur.
    assert_eq!(pc.uids()[2..4], ["u-bora-1", "u-bora-2"]);
    pc.sort(SortField::Artist, false);
    assert_eq!(pc.shown(), ["Deniz", "Ada", "Çınar", "Bora", "Bora"]);
    pc.sort(SortField::Duration, false);
    assert_eq!(pc.shown(), ["Deniz", "Çınar", "Bora", "Bora", "Ada"]);
    pc.sort(SortField::Added, true);
    assert_eq!(pc.shown(), ["Bora", "Ada", "Çınar", "Deniz", "Bora"]);
    assert_eq!(pc.uids()[0], "u-bora-2");
    pc.sort(SortField::Added, false);
    assert_eq!(pc.shown(), OWN);
    assert!(pc.sent().is_empty(), "sıralama bilgisayara gitti");
}

#[test]
fn the_sorting_is_remembered_per_list_and_per_computer() {
    let mut pc = Pc::open(&ROWS);
    pc.sort(SortField::Title, false);
    // Aynı liste kimliği başka bilgisayarda: kendi sırasında.
    pc.go(PC2);
    assert_eq!(pc.shown(), OWN);
    pc.sort(SortField::Duration, true);
    assert_eq!(pc.shown()[0], "Ada");
    pc.go(PC);
    assert_eq!(pc.shown(), BY_TITLE);
    let d = pc.r.ui.global::<DetailState>();
    assert_eq!(
        (d.get_sort_field(), d.get_sort_descending()),
        (SortField::Title as i32, false)
    );
    // Beğeniler ve "tüm şarkılar" ayrı anahtarlardır; bu cihazın listeleriyle çakışmaz.
    let keys: HashSet<String> = [LanView::All, LanView::Likes, LanView::Playlist(LIST.into())]
        .iter()
        .flat_map(|v| [PC, PC2].map(|h| lan_sort_setting(&v.route_id(h))))
        .chain([sort_setting(1)])
        .collect();
    assert_eq!(keys.len(), 7);
    // Başka bir sayfaya sıralama taşınmaz.
    pc.r.ui
        .global::<AppState>()
        .set_route_id(crate::pages::LIKED_ROUTE.into());
    pc.r.p.route_changed();
    pc.r.arrive(songs(3));
    assert_eq!(pc.r.ui.global::<DetailState>().get_sort_field(), 0);
}

#[test]
fn removing_under_a_sort_takes_the_touched_copy_only() {
    let mut pc = Pc::open(&ROWS);
    pc.sort(SortField::Added, true);
    // Azalan sırada ilk "Bora", bilgisayardaki listenin SON satırıdır.
    let (ctx, actions) = pc.menu(0);
    assert!(actions.contains(&(MenuAction::RemoveFromPlaylist as i32)));
    let MenuCtx::Track { track, acct, .. } = ctx else {
        panic!("şarkı menüsü")
    };
    assert!(pc.r.p.account_remove_row(&acct.unwrap(), &track));
    assert_eq!(
        pc.sent(),
        [("entry_remove".to_string(), "u-bora-2".to_string())]
    );
    pc.reload();
    assert_eq!(pc.shown(), ["Ada", "Çınar", "Deniz", "Bora"]);
    assert_eq!(pc.uids().last().unwrap(), "u-bora-1");

    // Menü açıkken sıralama değişirse eski dizindeki başka satır çıkarılmaz.
    let (ctx, _) = pc.menu(0);
    let MenuCtx::Track { track, acct, .. } = ctx else {
        panic!("şarkı menüsü")
    };
    pc.sort(SortField::Title, true);
    assert!(!pc.r.p.account_remove_row(&acct.unwrap(), &track));
    assert_eq!(pc.sent().len(), 1);
}

#[test]
fn editing_shows_the_lists_own_order_and_gives_the_sorting_back() {
    let mut pc = Pc::open(&ROWS);
    pc.sort(SortField::Title, false);
    pc.r.p.edit_songs(true);
    assert_eq!(pc.shown(), OWN);
    // Düzenlerken yenileme kendi sırasını bozmaz.
    pc.reload();
    assert_eq!(pc.shown(), OWN);
    pc.r.p.edit_remove(4, &key("Bora"));
    assert_eq!(
        pc.sent(),
        [("entry_remove".to_string(), "u-bora-2".to_string())]
    );
    assert_eq!(pc.shown(), ["Bora", "Deniz", "Çınar", "Ada"]);
    // Yeni liste gelmeden kip kapanır: çıkarılan satır geri görünmez, sıralama döner.
    pc.r.p.edit_songs(false);
    assert_eq!(pc.shown(), ["Ada", "Bora", "Çınar", "Deniz"]);
    assert_eq!(pc.uids(), ["u-ada", "u-bora-1", "u-cinar", "u-deniz"]);
    pc.run();
    pc.go(PC);
    assert_eq!(
        pc.shown(),
        ["Ada", "Bora", "Çınar", "Deniz"],
        "kayıt değişti"
    );
}

#[test]
fn moving_is_offered_and_done_only_in_the_lists_own_order() {
    let mut pc = Pc::open(&ROWS);
    assert!(pc.menu(2).1.contains(&ACCT_MOVE_UP));
    for (field, down) in [(SortField::Title, false), (SortField::Added, true)] {
        pc.sort(field, down);
        assert!(!pc.menu(2).1.contains(&ACCT_MOVE_UP));
        // Menü yolu dışından gelse de yazılmaz.
        let track = pc.r.p.lists["detail"][2].clone();
        let row = pc.r.p.account_row_at(2, &track).unwrap();
        pc.r.p.account_move_row(2, ACCT_MOVE_TOP, Some(row), &track);
        assert!(pc.sent().is_empty());
    }
    // Düzenleme kipinde taşımak kendi sırasında yazar ve o sırayı kayıtlı görünüm yapar.
    pc.r.p.edit_songs(true);
    pc.r.p.edit_grab(3, &key("Ada"));
    pc.r.p.edit_drop(0);
    assert_eq!(pc.sent().len(), 1);
    assert_eq!(pc.sent()[0].1, "u-ada");
    let moved = ["Ada", "Bora", "Deniz", "Çınar", "Bora"];
    assert_eq!(pc.shown(), moved);
    pc.r.p.edit_songs(false);
    assert_eq!(pc.shown(), moved);
    pc.run();
    pc.go(PC);
    assert_eq!(pc.shown(), moved);
    assert_eq!(pc.uids()[4], "u-bora-2");
}

#[test]
fn a_background_refresh_keeps_the_sort_the_search_and_the_selected_copy() {
    let mut pc = Pc::open(&ROWS);
    pc.sort(SortField::Title, false);
    // İkinci "Bora" seçilir.
    pc.r.p.playlist_selection.click(2, 5, false, false);
    pc.r.p.publish_playlist_selection();
    let d = pc.r.ui.global::<DetailState>();
    d.set_filter_open(true);
    d.set_filter_query("bo".into());
    // Bilgisayarda ilk "Bora" silindi, başa yeni bir şarkı geldi.
    let mut next = ROWS.to_vec();
    next.remove(0);
    next.insert(0, ("Aras", "Ayla", 50, "u-aras"));
    mirror(&pc.st, PC, &next);
    pc.reload();
    assert_eq!(pc.shown(), ["Ada", "Aras", "Bora", "Çınar", "Deniz"]);
    assert_eq!(pc.uids()[2], "u-bora-2");
    let picked: Vec<usize> = pc.r.p.playlist_selection.rows().iter().copied().collect();
    assert_eq!(picked, [2]);
    let d = pc.r.ui.global::<DetailState>();
    assert!(d.get_filter_open() && d.get_filter_query() == "bo");
    assert_eq!(d.get_sort_field(), SortField::Title as i32);
    // Arama açıkken sıralama değişince arama yerinde kalır.
    pc.sort(SortField::Title, true);
    let d = pc.r.ui.global::<DetailState>();
    assert!(d.get_filter_open() && d.get_filter_query() == "bo");
}

/// Sayfa kapanırken geç gelen sıralama seçimi ne yeni sayfaya ne de ayarlara yazılır.
#[test]
fn a_late_sort_choice_does_not_reach_the_next_page() {
    let mut pc = Pc::open(&ROWS);
    let lan = pc.r.p.route.1.clone();
    for page in [Page::Library, Page::Home] {
        pc.r.ui.global::<AppState>().set_page(page);
        pc.r.ui.global::<AppState>().set_route_id("".into());
        pc.r.p.route_changed();
        assert!(pc.r.p.lan_view.is_none() && pc.r.p.account_rows.is_none());
        pc.sort(SortField::Title, true);
        assert!(pc.r.p.detail_shown.is_none());
        for id in ["", lan.as_str()] {
            let saved: Option<PlaylistSort> = pc.st.get(&lan_sort_setting(id));
            assert!(saved.is_none(), "{id:?} için sıralama yazıldı");
        }
    }
}
