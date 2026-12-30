//! Uçtan uca ortak beğeniler: iki uygulama örneği (ayrı veri klasörü, ayrı veritabanı dosyası,
//! ayrı `LanService`) 127.0.0.1 üzerinde. "Telefon" uygulamanın kendi canlı bağlantısını
//! (`lan_live`) kullanır: test hiçbir eşitleme çağrısı yapmaz, beğeniler kendiliğinden geçer.
//!
//! Süreçteki tek uygulama durumu (`lan_live`) telefona aittir: bütün adımlar tek testtedir.

use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use flowy_app::lan_live;
use flowy_app::lan_service::{LanService, ServiceConfig};
use flowy_lan::{ChannelApprover, HostConfig, ReceiverConfig};
use flowy_local::LocalLibrary;
use flowy_plugin_api::Track;
use flowy_store::Store;

struct Instance {
    _dir: tempfile::TempDir,
    store: Store,
    service: Arc<LanService>,
}

fn instance() -> Instance {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("flowy.db")).unwrap();
    let lib = LocalLibrary::new(store.clone(), dir.path().join("covers"));
    let (approver, requests) = ChannelApprover::new(Duration::from_secs(10));
    std::thread::spawn(move || {
        while let Ok(req) = requests.recv() {
            req.respond(true);
        }
    });
    let service = LanService::new(
        store.clone(),
        lib,
        dir.path(),
        Arc::new(approver),
        ServiceConfig {
            host: HostConfig {
                allow_loopback: true,
                revision_recheck: Duration::ZERO,
                ..HostConfig::default()
            },
            receiver: ReceiverConfig {
                allow_loopback: true,
                ..ReceiverConfig::default()
            },
        },
    )
    .unwrap();
    Instance {
        _dir: dir,
        store,
        service,
    }
}

fn song(n: u32) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: format!("abcdefg{n:04}"),
        title: format!("Şarkı {n}"),
        artists: vec![],
        album: None,
        duration_ms: Some(1000),
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

fn likes(store: &Store) -> BTreeSet<String> {
    store.liked().unwrap().into_iter().map(|t| t.id).collect()
}

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !cond() {
        assert!(Instant::now() < end, "zaman aşımı: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn likes_follow_the_user_between_two_running_applications() {
    i_slint_backend_testing::init_no_event_loop();
    let computer = instance();
    let phone = instance();
    computer
        .store
        .like_new(&(0..4).map(song).collect::<Vec<_>>())
        .unwrap();
    phone.store.like(&song(9)).unwrap();

    computer.service.enable(Ipv4Addr::LOCALHOST).unwrap();
    let pairing = computer.service.open_pairing().unwrap();
    let rec = phone
        .service
        .receiver()
        .pair(&pairing.text, "Telefon")
        .unwrap();
    computer
        .service
        .host()
        .set_device_edit(&rec.device_id, true)
        .unwrap();
    lan_live::start(phone.service.clone());

    // Bağlanınca ilk birleştirme kendiliğinden olur.
    wait_until("ilk birleştirme", || {
        phone.store.sync_status(&rec.host_id).on
            && likes(&computer.store).len() == 5
            && likes(&phone.store) == likes(&computer.store)
    });

    // Telefonda kaldırılan bilgisayardan, bilgisayarda beğenilen telefondan görünür.
    phone.store.unlike("ytmusic", &song(0).id).unwrap();
    wait_until("telefonda kaldırılan beğeni", || {
        !likes(&computer.store).contains(&song(0).id)
    });
    computer.store.like(&song(20)).unwrap();
    computer.store.unlike("ytmusic", &song(9).id).unwrap();
    wait_until("bilgisayardaki değişiklik", || {
        likes(&phone.store).contains(&song(20).id) && !likes(&phone.store).contains(&song(9).id)
    });
    assert_eq!(likes(&phone.store), likes(&computer.store));

    // İzin kapanınca telefon kayıt modundan çıkar; kimsenin beğenisi silinmez.
    let before = likes(&computer.store);
    computer
        .service
        .host()
        .set_device_edit(&rec.device_id, false)
        .unwrap();
    wait_until("izin kapandı", || {
        !phone.store.sync_status(&rec.host_id).on
    });
    assert_eq!(likes(&computer.store), before);
    assert_eq!(likes(&phone.store), before);
}
