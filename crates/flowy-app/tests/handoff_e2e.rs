//! Uçtan uca "Bu cihazda devam et": iki uygulama örneği (ayrı veri klasörü, ayrı veritabanı,
//! ayrı `LanService`, ayrı gerçek çekirdek) 127.0.0.1 üzerinde, gerçek iş parçacıklarıyla ve
//! arayüz iş parçacığı olmadan. "Telefon" uygulamanın kendi canlı bağlantısını (`lan_live`)
//! kullanır; "bilgisayar" sunucusuna kendi çekirdeğiyle kurulmuş `AppHandler` takılır.
//!
//! Kanıtlanan: hedefler iki yönde de keşfedilir, devir iki yönde de uygulanır, kaynak yalnız
//! gerçek `Applied` yanıtında duraklar; zaman aşımı, belirsiz sonuç, özel oturum, kapatılmış
//! rıza ve kaldırılmış izin hiçbir yönde duraklatmaz ve (teslimden önce kesildiğinde) uygulamaz.
//!
//! Süreçteki tek uygulama durumu (`lan_live`) telefona aittir: bütün senaryolar tek testte, sırayla
//! çalışır.

#[path = "../../flowy-core/tests/common/mod.rs"]
mod common;

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{FakeAudio, FakeLyrics, FakeMeta, RecordingSink};
use flowy_app::handoff::{self, Ctx, SendEnd};
use flowy_app::lan_live::{self, AppHandler};
use flowy_app::lan_service::{LanService, ServiceConfig};
use flowy_audio::{PlaybackState, PlayerCommand, PlayerEvent};
use flowy_core::{AppCommand, CommandGuard, Controller, ControllerHandle, QueueSource};
use flowy_lan::wire::PresenceReport;
use flowy_lan::{ChannelApprover, HostConfig, ReceiverConfig};
use flowy_local::LocalLibrary;
use flowy_plugin_api::{ArtistRef, Track};
use flowy_store::Store;

const LOCALHOST: Ipv4Addr = Ipv4Addr::LOCALHOST;

struct Instance {
    _dir: tempfile::TempDir,
    store: Store,
    service: Arc<LanService>,
}

fn instance() -> Instance {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory().unwrap();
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

/// Gerçek bir çekirdek (sahte ses motoru ve sağlayıcılarla), kendi iş parçacığında.
struct Core {
    handle: ControllerHandle,
    events: crossbeam_channel::Receiver<flowy_core::CoreEvent>,
    player: crossbeam_channel::Sender<PlayerEvent>,
    sink: Arc<RecordingSink>,
}

fn core(store: &Store) -> Core {
    let sink = Arc::new(RecordingSink::default());
    let (player, player_rx) = crossbeam_channel::unbounded();
    sink.set_auto_ack(Some(player.clone()));
    let (handle, events) = Controller::new_with_sink(
        Arc::new(FakeMeta),
        FakeAudio::new(),
        Arc::new(FakeLyrics),
        sink.clone(),
        player_rx,
        store.clone(),
    );
    Core {
        handle,
        events,
        player,
        sink,
    }
}

impl Core {
    /// Plays a fresh queue (a new play start) and lets the engine report it as playing.
    fn play(&self, ids: &[&str]) {
        self.handle.send(AppCommand::PlayContext {
            tracks: ids.iter().map(|i| yt(i)).collect(),
            start: 0,
            source: QueueSource::Search,
        });
        let first = format!("{}.m4a", ids[0]);
        wait_until("yükleme", Duration::from_secs(5), || {
            self.loads_of(&first) > 0
        });
        self.player
            .send(PlayerEvent::State(PlaybackState::Playing))
            .unwrap();
        wait_until("çalıyor", Duration::from_secs(5), || {
            lan_live_snapshot(&self.handle).is_some_and(|s| {
                s.playing && s.queue.tracks.first().is_some_and(|t| t.id == ids[0])
            })
        });
    }

    fn pauses(&self) -> usize {
        self.sink
            .snapshot()
            .iter()
            .filter(|c| matches!(c, PlayerCommand::Pause))
            .count()
    }

    fn loads_of(&self, suffix: &str) -> usize {
        self.sink
            .loads()
            .iter()
            .filter(|u| u.ends_with(suffix))
            .count()
    }

    /// Holds the player thread until the returned sender is dropped or sent to: everything sent
    /// to the core meanwhile waits behind it.
    fn stall(&self) -> crossbeam_channel::Sender<()> {
        let (tx, rx) = crossbeam_channel::bounded::<()>(1);
        let (entered_tx, entered) = crossbeam_channel::bounded::<()>(1);
        self.handle.send(AppCommand::Guarded {
            cmd: Box::new(AppCommand::LocalPlaylistChanged),
            guard: CommandGuard(Arc::new(move |_| {
                let _ = entered_tx.send(());
                let _ = rx.recv_timeout(Duration::from_secs(30));
                false
            })),
        });
        entered
            .recv_timeout(Duration::from_secs(5))
            .expect("player thread stalled");
        tx
    }
}

fn lan_live_snapshot(core: &ControllerHandle) -> Option<flowy_core::HandoffSnapshot> {
    lan_live::playback_snapshot(core)
}

fn yt(id: &str) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: id.into(),
        title: format!("Şarkı {id}"),
        artists: vec![ArtistRef {
            id: None,
            name: "Sanatçı".into(),
        }],
        album: None,
        duration_ms: Some(200_000),
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

fn wait_until(what: &str, within: Duration, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + within;
    while !cond() {
        assert!(Instant::now() < end, "zaman aşımı: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn handoff_works_both_ways_and_pauses_only_on_a_real_applied() {
    i_slint_backend_testing::init_no_event_loop();
    let computer = instance();
    let phone = instance();

    // Bilgisayar paylaşımı açar, telefon eşleşir; telefona çalmayı yönetme izni verilir.
    computer.service.enable(LOCALHOST).unwrap();
    let pairing = computer.service.open_pairing().unwrap();
    let rec = phone
        .service
        .receiver()
        .pair(&pairing.text, "Telefon")
        .unwrap();
    let host_id = rec.host_id.clone();
    let device_id = computer.service.host().devices().unwrap()[0]
        .device_id
        .clone();
    computer
        .service
        .host()
        .set_device_control(&device_id, true)
        .unwrap();

    // İki ayrı çekirdek. Telefonun çekirdeği uygulamanın canlı bağlantısına verilir; bilgisayarın
    // sunucusu kendi çekirdeğiyle işleyici alır.
    let pc = core(&computer.store);
    let ph = core(&phone.store);
    lan_live::set_handle(ph.handle.clone());
    {
        let events = ph.events.clone();
        std::thread::spawn(move || {
            while let Ok(ev) = events.recv() {
                lan_live::on_core_event(&ev);
            }
        });
    }
    {
        // Bilgisayarın çekirdek olaylarını tüket (birikmesin).
        let events = pc.events.clone();
        std::thread::spawn(move || while events.recv().is_ok() {});
    }
    lan_live::start(phone.service.clone());
    computer
        .service
        .host()
        .set_remote_handler(Arc::new(AppHandler::with_core(
            computer.store.clone(),
            pc.handle.clone(),
        )));

    pc.play(&["ytcomp00001", "ytcomp00002"]);
    ph.play(&["ytphone0001", "ytphone0002"]);

    // Hedefler, arayüz iş parçacığı olmadan, iki yönde de keşfedilir.
    let to_phone = format!("d:{device_id}");
    let to_computer = format!("h:{host_id}");
    wait_until("hedef keşfi", Duration::from_secs(40), || {
        computer
            .service
            .host()
            .publish_host_presence(PresenceReport::private_only(true));
        let c = handoff::targets(&computer.service);
        let p = handoff::targets(&phone.service);
        c.iter().any(|r| r.key == to_phone) && p.iter().any(|r| r.key == to_computer)
    });
    let ctx_c = Ctx::new(computer.service.clone(), pc.handle.clone());
    let ctx_p = Ctx::new(phone.service.clone(), ph.handle.clone());

    // A. Bilgisayar → telefon: uygulanır, bilgisayar gerçek `Applied` ile duraklar.
    let pauses = pc.pauses();
    let sent = handoff::send(&ctx_c, &to_phone, "Telefon");
    assert_eq!(sent.end, SendEnd::Applied, "{sent:?}");
    wait_until("telefonda yükleme", Duration::from_secs(5), || {
        ph.loads_of("ytcomp00001.m4a") > 0
    });
    wait_until("bilgisayar duraklar", Duration::from_secs(5), || {
        pc.pauses() > pauses
    });

    // B. Telefon → bilgisayar: uygulanır, telefon duraklar.
    ph.play(&["ytphone0003"]);
    let pauses = ph.pauses();
    let sent = handoff::send(&ctx_p, &to_computer, "Bilgisayar");
    assert_eq!(sent.end, SendEnd::Applied, "{sent:?}");
    wait_until("bilgisayarda yükleme", Duration::from_secs(5), || {
        pc.loads_of("ytphone0003.m4a") > 0
    });
    wait_until("telefon duraklar", Duration::from_secs(5), || {
        ph.pauses() > pauses
    });

    // C. Telefon → bilgisayar, bilgisayarın çekirdeği yanıt vermiyor: süre dolar, telefon
    // duraklamaz; çekirdek sonra uyansa da devir uygulanmaz.
    ph.play(&["ytphone0004"]);
    let pauses = ph.pauses();
    let release = pc.stall();
    let sent = handoff::send(&ctx_p, &to_computer, "Bilgisayar");
    assert_eq!(sent.end, SendEnd::NotApplied, "{sent:?}");
    drop(release);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(pc.loads_of("ytphone0004.m4a"), 0);
    assert_eq!(ph.pauses(), pauses);

    // D. Bilgisayar → telefon, telefonun çekirdeği yanıt vermiyor ve bilgisayar beklemeyi
    // bitiriyor: teslim edilmiş devir geri çağrılamaz, sonuç belirsizdir; bilgisayar duraklamaz.
    // Telefonun kendi beklemesi dolduktan sonra çekirdek uyansa da devir uygulanmaz.
    pc.play(&["ytcomp00003"]);
    let pauses = pc.pauses();
    let release = ph.stall();
    let started = Instant::now();
    let short = Ctx {
        confirm_wait: Duration::from_secs(3),
        ..ctx_c.clone()
    };
    let sent = handoff::send(&short, &to_phone, "Telefon");
    assert_eq!(sent.end, SendEnd::Uncertain, "{sent:?}");
    std::thread::sleep(Duration::from_secs(6).saturating_sub(started.elapsed()));
    drop(release);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(ph.loads_of("ytcomp00003.m4a"), 0);
    assert_eq!(pc.pauses(), pauses);

    // E. Özel oturum: başladıysa hiçbir yönde devir yola çıkmaz, hiçbir şey duraklamaz.
    pc.play(&["ytcomp00004"]);
    pc.handle.send(AppCommand::SetPrivateSession(true));
    let pauses = pc.pauses();
    let sent = handoff::send(&ctx_c, &to_phone, "Telefon");
    assert_eq!(sent.end, SendEnd::NotApplied, "{sent:?}");
    pc.handle.send(AppCommand::SetPrivateSession(false));
    ph.play(&["ytphone0005"]);
    ph.handle.send(AppCommand::SetPrivateSession(true));
    let ph_pauses = ph.pauses();
    let sent = handoff::send(&ctx_p, &to_computer, "Bilgisayar");
    assert_eq!(sent.end, SendEnd::NotApplied, "{sent:?}");
    ph.handle.send(AppCommand::SetPrivateSession(false));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(ph.loads_of("ytcomp00004.m4a"), 0);
    assert_eq!(pc.loads_of("ytphone0005.m4a"), 0);
    assert_eq!(pc.pauses(), pauses);
    assert_eq!(ph.pauses(), ph_pauses);
    // Teslim edildikten sonra başlayan özel oturum: kaynak duraklamaz (karşı taraf almış
    // olabilir; sonuç ne olursa olsun bu çalma özel oturumda sürer).
    pc.play(&["ytcomp00005"]);
    let pauses = pc.pauses();
    let release = ph.stall();
    let go_private = {
        let h = pc.handle.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            h.send(AppCommand::SetPrivateSession(true));
        })
    };
    let sent = handoff::send(&ctx_c, &to_phone, "Telefon");
    assert_ne!(sent.end, SendEnd::Applied, "{sent:?}");
    go_private.join().unwrap();
    drop(release);
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(pc.pauses(), pauses);
    pc.handle.send(AppCommand::SetPrivateSession(false));

    // F. Telefonun rızası kapalı: bilgisayarın devri reddedilir (yanıt yok), telefon uygulamaz,
    // bilgisayar duraklamaz.
    pc.play(&["ytcomp00006"]);
    let pauses = pc.pauses();
    lan_live::set_accepting_control(false);
    let sent = handoff::send(&short, &to_phone, "Telefon");
    assert_ne!(sent.end, SendEnd::Applied, "{sent:?}");
    lan_live::set_accepting_control(true);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(ph.loads_of("ytcomp00006.m4a"), 0);
    assert_eq!(pc.pauses(), pauses);

    // G. İzin yoldayken kaldırılır: telefon devri almış ama çekirdeği meşgulken bilgisayar
    // kumandayı kapatır. Telefon yeni dönemi öğrenince devri uygulamaz, bilgisayar duraklamaz.
    pc.play(&["ytcomp00007"]);
    let pauses = pc.pauses();
    let epoch_before = lan_live::host_epoch(&host_id);
    let release = ph.stall();
    let revoke = {
        let (svc, dev) = (computer.service.clone(), device_id.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1000));
            svc.host().set_device_control(&dev, false).unwrap();
        })
    };
    let sent = handoff::send(&short, &to_phone, "Telefon");
    assert_ne!(sent.end, SendEnd::Applied, "{sent:?}");
    revoke.join().unwrap();
    wait_until(
        "telefon yeni izin dönemini öğrenir",
        Duration::from_secs(10),
        || lan_live::host_epoch(&host_id) != epoch_before,
    );
    drop(release);
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(ph.loads_of("ytcomp00007.m4a"), 0);
    assert_eq!(pc.pauses(), pauses);

    // H. Kumanda kapalıyken telefonun devri reddedilir: bilgisayar uygulamaz, telefon duraklamaz.
    ph.play(&["ytphone0006"]);
    let ph_pauses = ph.pauses();
    let sent = handoff::send(&ctx_p, &to_computer, "Bilgisayar");
    assert_eq!(sent.end, SendEnd::NotApplied, "{sent:?}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(pc.loads_of("ytphone0006.m4a"), 0);
    assert_eq!(ph.pauses(), ph_pauses);
}
