//! Uçtan uca: iki "uygulama örneği" (ayrı veri klasörü, ayrı veritabanı, 127.0.0.1) aynı
//! `LanService` yapısıyla kurulur — masaüstü uygulamasının kullandığı yaşam döngüsü. Paylaş →
//! eşleş (onay, iletişim kutusunun kullandığı `ApprovalRequest::respond` ile) → yenile → listele
//! → çekirdeğin `lan` sağlayıcısıyla akıt ve çöz → çevrimdışı indir → erişimi kaldır.

use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use async_trait::async_trait;
use flowy_app::lan_service::{LanService, Restore, ServiceConfig};
use flowy_audio::decoder::{DurationHints, TrackDecoder};
use flowy_audio::range_reader::{RangeReader, default_client};
use flowy_core::{LibraryFiles, LocalFirstAudio};
use flowy_lan::ReceiverConfig;
use flowy_lan::{ChannelApprover, HostConfig, LanError, LanHost};
use flowy_local::LocalLibrary;
use flowy_plugin_api::{
    AudioProvider, AudioStream, ErrorKind, NoRewrite, ProviderError, ProviderResult, Track,
};
use flowy_store::Store;

const LOCALHOST: Ipv4Addr = Ipv4Addr::LOCALHOST;
const MP3: &[u8] = include_bytes!("../../flowy-audio/tests/fixtures/local/tone.mp3");
const FLAC: &[u8] = include_bytes!("../../flowy-audio/tests/fixtures/local/tone.flac");

/// "Çevrimiçi" sağlayıcı: LAN parçaları buraya hiç gelmemeli.
struct NeverOnline;

#[async_trait]
impl AudioProvider for NeverOnline {
    fn id(&self) -> &str {
        "youtube"
    }

    async fn resolve_streams(&self, _t: &Track) -> ProviderResult<Vec<AudioStream>> {
        Err(ProviderError::new(
            ErrorKind::Internal,
            "LAN parçası çevrimiçi çözüme gitti",
        ))
    }
}

struct Instance {
    _dir: tempfile::TempDir,
    store: Store,
    lib: LocalLibrary,
    service: Arc<LanService>,
}

/// Onay isteklerini iletişim kutusundaki gibi yanıtlar (`respond`), `allow` ile.
fn instance(allow: bool) -> Instance {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("flowy.db")).unwrap();
    let lib = LocalLibrary::new(store.clone(), dir.path().join("covers"));
    let (approver, requests) = ChannelApprover::new(Duration::from_secs(10));
    std::thread::spawn(move || {
        while let Ok(req) = requests.recv() {
            // Arayüzde kullanıcı "İzin ver" / "Reddet" der; burada aynı çağrı.
            assert_eq!(req.info.label, "Salon bilgisayarı");
            req.respond(allow);
        }
    });
    let service = LanService::new(
        store.clone(),
        lib.clone(),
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
        lib,
        service,
    }
}

fn scan(lib: &LocalLibrary, folder: &Path) -> String {
    let root = lib.add_root(folder, None).unwrap();
    let report = lib
        .scan(&root.id, &lib.scan_options(), &mut |_| {})
        .unwrap();
    assert!(report.complete, "tarama tamamlanmadı");
    root.id
}

#[test]
fn two_instances_share_pair_stream_download_and_revoke() {
    let host = instance(true);
    let guest = instance(true);

    // Sunucu örneğinin klasörleri: biri yayında, biri özel.
    let music = host._dir.path().join("müzik");
    let private = host._dir.path().join("özel");
    std::fs::create_dir_all(&music).unwrap();
    std::fs::create_dir_all(&private).unwrap();
    std::fs::write(music.join("Ton.mp3"), MP3).unwrap();
    std::fs::write(music.join("Ton.flac"), FLAC).unwrap();
    std::fs::write(private.join("Gizli.mp3"), MP3).unwrap();
    let shared_root = scan(&host.lib, &music);
    let _private_root = scan(&host.lib, &private);

    // Varsayılan: kapalı. Açılınca yalnız seçilen adreste dinler.
    assert!(host.service.running_addr().is_none());
    let addr = host.service.enable(LOCALHOST).unwrap();
    assert!(addr.ip().is_loopback());
    // Kapsam yalnız host üzerinden değişir.
    host.service
        .host()
        .set_root_published(&shared_root, true)
        .unwrap();

    // Eşleş: onay, iletişim kutusunun kullandığı yanıtla.
    let pairing = host.service.open_pairing().unwrap();
    let rec = guest
        .service
        .receiver()
        .pair(&pairing.text, "Salon bilgisayarı")
        .unwrap();
    assert_eq!(rec.host_id, host.service.host().host_id());
    assert_eq!(host.service.host().devices().unwrap().len(), 1);

    // Yenile ve listele: yalnız yayındaki klasör görünür.
    let hid = rec.host_id.clone();
    let report = guest.service.receiver().refresh(&hid).unwrap();
    assert_eq!(report.tracks, 2);
    let tracks = guest.service.receiver().tracks(&hid, None, 50).unwrap();
    assert_eq!(tracks.len(), 2);
    assert!(tracks.iter().all(|t| t.provider == "lan"));
    assert!(tracks.iter().all(|t| !t.title.is_empty()));

    // Çekirdeğin `lan` sağlayıcısıyla akıt ve birkaç kare çöz.
    guest.service.install_audio().unwrap();
    let core = LocalFirstAudio::new(
        Arc::new(NeverOnline),
        Arc::new(LibraryFiles::new(guest.store.clone())),
    );
    let mp3 = tracks
        .iter()
        .find(|t| t.id.ends_with(&mp3_id(&guest, &hid)))
        .cloned()
        .unwrap_or_else(|| tracks[0].clone());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let streams = rt.block_on(core.resolve_streams(&mp3)).unwrap();
    assert_eq!(streams.len(), 1);
    let reader = RangeReader::new(default_client(), streams[0].clone(), Arc::new(NoRewrite))
        .expect("akış açılamadı");
    let mut dec = TrackDecoder::open(reader, DurationHints::default()).expect("çözülemedi");
    let mut out = Vec::new();
    let mut frames = 0usize;
    for _ in 0..8 {
        let Some((rate, ch)) = dec.next_samples(&mut out).unwrap() else {
            break;
        };
        assert!(rate >= 8000 && ch >= 1);
        assert!(out.iter().any(|s| *s != 0.0), "sessiz kare");
        frames += out.len() / ch;
    }
    assert!(frames > 1000, "az kare çözüldü: {frames}");

    // Çevrimdışı indir: ilerleme bildirilir, kopya sunucudan bağımsız çalar.
    let target = tracks.iter().find(|t| t.id != mp3.id).unwrap().clone();
    let (_, target_id) = flowy_store::split_lan_track_id(&target.id).unwrap();
    let mut last = (0, 0);
    let path = guest
        .service
        .receiver()
        .download(&hid, target_id, &AtomicBool::new(false), &mut |d, t| {
            last = (d, t)
        })
        .unwrap();
    assert!(path.exists());
    assert_eq!(last.0, last.1);
    assert!(
        guest
            .service
            .receiver()
            .offline_file(&hid, target_id)
            .is_some()
    );

    // Erişimi kaldır: sunucu cihazı iptal eder; yenileme ve akış durur, indirilen kopya kalır.
    let device = host.service.host().devices().unwrap()[0].device_id.clone();
    assert!(host.service.host().revoke_device(&device).unwrap());
    assert_eq!(
        guest.service.receiver().refresh(&hid).unwrap_err(),
        LanError::Unauthorized
    );
    let after = rt.block_on(core.resolve_streams(&mp3)).unwrap();
    let denied = RangeReader::new(default_client(), after[0].clone(), Arc::new(NoRewrite))
        .map(|r| TrackDecoder::open(r, DurationHints::default()).map(|_| ()));
    assert!(
        !matches!(denied, Ok(Ok(()))),
        "iptal edilen cihaz hâlâ akıtabiliyor"
    );
    assert!(
        guest
            .service
            .receiver()
            .offline_file(&hid, target_id)
            .is_some()
    );

    // Kapatınca dinleyici kalmaz.
    host.service.disable().unwrap();
    assert!(host.service.running_addr().is_none());
    guest.service.shutdown();
}

/// İlk yayınlanan mp3 parçasının kimliği (konuk tarafında).
fn mp3_id(guest: &Instance, hid: &str) -> String {
    guest
        .service
        .receiver()
        .store()
        .lan_mirror_tracks(hid, None, 50)
        .unwrap()
        .into_iter()
        .find(|t| t.container == "mp3")
        .map(|t| t.track_id)
        .unwrap_or_default()
}

#[test]
fn a_refused_pairing_creates_no_device() {
    let host = instance(false);
    let guest = instance(true);
    host.service.enable(LOCALHOST).unwrap();
    let pairing = host.service.open_pairing().unwrap();
    let err = guest
        .service
        .receiver()
        .pair(&pairing.text, "Salon bilgisayarı")
        .unwrap_err();
    assert!(
        matches!(err, LanError::Refused(_) | LanError::Unauthorized),
        "{err:?}"
    );
    assert!(host.service.host().devices().unwrap().is_empty());
    assert!(guest.service.receiver().hosts().unwrap().is_empty());
}

#[test]
fn restore_follows_the_saved_state_and_revalidates_the_address() {
    let a = instance(true);
    // Hiç açılmadı: kapalı.
    assert_eq!(a.service.restore(&[LOCALHOST]), Restore::Off);
    let addr = a.service.enable(LOCALHOST).unwrap();
    a.store
        .lan_add_device("33333333-3333-4333-8333-333333333333", "Telefon", &[7; 32])
        .unwrap();
    // Uygulama çıkışı ayarı korur, dinleyiciyi kapatır.
    a.service.shutdown();
    assert!(a.service.running_addr().is_none());
    // Adres hâlâ varsa aynı adreste yeniden başlar.
    match a.service.restore(&[LOCALHOST]) {
        Restore::Running(s) => assert_eq!(s.ip(), addr.ip()),
        other => panic!("{other:?}"),
    }
    a.service.shutdown();
    // Adres artık yoksa beklenir; ayar açık kalır.
    assert!(matches!(
        a.service.restore(&[Ipv4Addr::new(10, 9, 9, 9)]),
        Restore::Waiting(_)
    ));
    assert!(a.service.running_addr().is_none());
    // Eşleşmiş cihaz kalmadıysa kayıtlı adres yerinde olsa da başlamaz; "kapalı" KALICI yazılır.
    a.service
        .revoke_device("33333333-3333-4333-8333-333333333333")
        .unwrap();
    assert_eq!(a.service.restore(&[LOCALHOST]), Restore::Off);
    assert!(a.service.running_addr().is_none());
    assert!(
        !a.store
            .lan_host_state(a.service.host().host_id())
            .unwrap()
            .enabled
    );
    a.service.remember_address(LOCALHOST).unwrap();
    assert_eq!(a.service.restore(&[LOCALHOST]), Restore::Off);
    assert!(a.service.running_addr().is_none());
    // Kapanmış hizmet açma isteğini reddeder; yeni açılışta çalışır.
    assert!(a.service.enable(LOCALHOST).is_err());
    assert!(a.service.begin_boot());
    // Kullanıcı kapatınca ayar da kapanır.
    a.service.enable(LOCALHOST).unwrap();
    a.service.disable().unwrap();
    assert_eq!(a.service.restore(&[LOCALHOST]), Restore::Off);
    let _: Option<&LanHost> = None;
    let _ = &a.store;
}

#[test]
fn restore_after_a_manual_start_is_success_and_never_turns_the_setting_off() {
    let a = instance(true);
    let addr = a.service.enable(LOCALHOST).unwrap();
    // The startup restore arrives after the user already turned sharing on (even with a
    // list that no longer names the address): the host runs, nothing is written.
    assert_eq!(a.service.restore(&[LOCALHOST]), Restore::Running(addr));
    assert_eq!(
        a.service.restore(&[Ipv4Addr::new(10, 9, 9, 9)]),
        Restore::Running(addr)
    );
    let state = a.store.lan_host_state(a.service.host().host_id()).unwrap();
    assert!(state.enabled);
    assert_eq!(state.bind_addr.as_deref(), Some("127.0.0.1"));
    // A network picked while the host runs is not remembered over the bound one.
    a.service
        .remember_address(Ipv4Addr::new(10, 9, 9, 9))
        .unwrap();
    let state = a.store.lan_host_state(a.service.host().host_id()).unwrap();
    assert_eq!(state.bind_addr.as_deref(), Some("127.0.0.1"));
    assert!(a.service.running_addr().is_some());
}
