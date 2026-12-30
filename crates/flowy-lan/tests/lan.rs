//! End-to-end tests of the LAN host and receiver over real TLS on 127.0.0.1.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use flowy_lan::{
    Endpoint, FileTokenStore, FixedApprover, HostConfig, HostIdentity, LanClient, LanError,
    LanGateway, LanHost, LanReceiver, MemoryTokenStore, PairApprover, ReceiverConfig, TokenStore,
};
use flowy_local::LocalLibrary;
use flowy_plugin_api::Track;
use flowy_store::{LanEntry, LocalTrackRecord, Store};
use sha2::{Digest, Sha256};

const LOCALHOST: Ipv4Addr = Ipv4Addr::LOCALHOST;

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Deterministic, non-repeating-looking bytes.
fn payload(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i.wrapping_mul(31).wrapping_add(i >> 8) as u8) ^ seed)
        .collect()
}

struct Fixture {
    _dir: tempfile::TempDir,
    host_store: Store,
    lib: LocalLibrary,
    host: Arc<LanHost>,
    pub_root: PathBuf,
    pub_root_id: String,
    other_root_id: String,
    /// (id, bytes) of the published tracks.
    published: Vec<(String, Vec<u8>)>,
    hidden_id: String,
    recv_store: Store,
    tokens: Arc<MemoryTokenStore>,
    receiver: Arc<LanReceiver>,
    offline_dir: PathBuf,
}

fn record(id: &str, root_id: &str, rel: &str, size: usize, title: &str) -> LocalTrackRecord {
    LocalTrackRecord {
        id: id.to_string(),
        root_id: root_id.to_string(),
        rel_path: rel.to_string(),
        size_bytes: size as u64,
        mtime_ms: 1_700_000_000_000,
        container: "mp3".into(),
        duration_ms: Some(180_000),
        title: title.to_string(),
        artists: vec!["Sanatçı".into()],
        album: Some("Albüm".into()),
        album_artist: None,
        disc_no: None,
        track_no: None,
        year: None,
        tag_sig: format!("sig-{title}"),
        cover_key: None,
        native_file_key: None,
        available: true,
    }
}

impl Fixture {
    fn new() -> Self {
        Self::with(
            HostConfig {
                allow_loopback: true,
                revision_recheck: Duration::ZERO,
                pair_window: Duration::from_secs(60),
                approve_timeout: Duration::from_secs(5),
                stall_timeout: Duration::from_secs(5),
                admit_delay: Duration::ZERO,
            },
            Arc::new(FixedApprover(true)),
            &[1000, 4000],
        )
    }

    fn with(cfg: HostConfig, approver: Arc<dyn PairApprover>, sizes: &[usize]) -> Self {
        Self::with_db(cfg, approver, sizes, false)
    }

    /// `file_db`: the host's store is a database file, so the server's write connection is a
    /// second WAL connection (as in the product), not a clone of the main one.
    fn with_db(
        cfg: HostConfig,
        approver: Arc<dyn PairApprover>,
        sizes: &[usize],
        file_db: bool,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("published");
        let other = dir.path().join("private");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let host_store = if file_db {
            Store::open(&dir.path().join("host.db")).unwrap()
        } else {
            Store::open_in_memory().unwrap()
        };
        let lib = LocalLibrary::new(host_store.clone(), dir.path().join("covers"));
        let pub_root = lib.add_root(&root, Some("Yayın")).unwrap();
        let other_root = lib.add_root(&other, Some("Özel")).unwrap();
        let mut published = Vec::new();
        let mut records = Vec::new();
        for (i, size) in sizes.iter().enumerate() {
            let id = uuid();
            let bytes = payload(*size, i as u8 + 1);
            let rel = format!("p{i}.mp3");
            std::fs::write(root.join(&rel), &bytes).unwrap();
            let mut rec = record(&id, &pub_root.id, &rel, *size, &format!("Şarkı {i}"));
            // The index holds the file's real mtime, as a scan would have recorded it.
            rec.mtime_ms = std::fs::metadata(root.join(&rel))
                .unwrap()
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64;
            rec.native_file_key =
                flowy_local::file_key(&std::fs::File::open(root.join(&rel)).unwrap());
            records.push(rec);
            published.push((id, bytes));
        }
        let hidden_id = uuid();
        std::fs::write(other.join("gizli.mp3"), payload(500, 99)).unwrap();
        records.push(record(
            &hidden_id,
            &other_root.id,
            "gizli.mp3",
            500,
            "Gizli",
        ));
        host_store.local_upsert_tracks(&records).unwrap();
        host_store
            .lan_set_root_published(&pub_root.id, true)
            .unwrap();
        let host = Arc::new(
            LanHost::new(
                host_store.clone(),
                lib.clone(),
                dir.path().join("host-data"),
                approver,
                cfg,
            )
            .unwrap(),
        );
        // A database file, as in the product: offline copies are off on the in-memory fallback.
        let recv_store = Store::open(&dir.path().join("recv.db")).unwrap();
        let tokens = Arc::new(MemoryTokenStore::default());
        let offline_dir = dir.path().join("offline");
        let receiver = Arc::new(LanReceiver::new(
            recv_store.clone(),
            tokens.clone(),
            &offline_dir,
            ReceiverConfig {
                allow_loopback: true,
                ..ReceiverConfig::default()
            },
        ));
        Self {
            _dir: dir,
            host_store,
            lib,
            host,
            pub_root: root,
            pub_root_id: pub_root.id,
            other_root_id: other_root.id,
            published,
            hidden_id,
            recv_store,
            tokens,
            receiver,
            offline_dir,
        }
    }

    fn start(&self) {
        self.host.start(LOCALHOST, Some(0)).unwrap();
    }

    fn pair(&self) -> flowy_store::LanHostRecord {
        let (_offer, s) = self.host.open_pairing().unwrap();
        self.receiver.pair(&s, "Telefon").unwrap()
    }

    fn host_id(&self) -> String {
        self.host.host_id().to_string()
    }

    fn endpoint(&self) -> Endpoint {
        Endpoint {
            address: LOCALHOST.into(),
            port: self.host.local_addr().unwrap().port(),
            fingerprint: self.host.fingerprint().unwrap(),
        }
    }

    fn token(&self) -> String {
        self.tokens.get(&self.host_id()).unwrap().unwrap()
    }
}

#[test]
fn default_has_no_listener() {
    let fx = Fixture::new();
    assert!(!fx.host.is_running());
    assert!(fx.host.local_addr().is_none());
    let state = fx.host_store.lan_host_state("x").unwrap();
    assert!(!state.enabled);
    assert_eq!(state.port, 0);
    assert!(!state.publish_likes);
    // No certificate was made and nothing can be paired while off.
    assert!(!fx._dir.path().join("host-data").exists());
    assert!(fx.host.open_pairing().is_err());
}

#[test]
fn public_addresses_are_refused() {
    let fx = Fixture::new();
    for ip in [[8, 8, 8, 8], [0, 0, 0, 0], [100, 64, 0, 1], [172, 32, 0, 1]] {
        assert!(
            fx.host.start(Ipv4Addr::from(ip), Some(0)).is_err(),
            "{ip:?}"
        );
    }
    assert!(!fx.host.is_running());
}

#[test]
fn loopback_is_refused_in_the_product_config() {
    let fx = Fixture::with(HostConfig::default(), Arc::new(FixedApprover(true)), &[10]);
    assert!(fx.host.start(LOCALHOST, Some(0)).is_err());
}

#[test]
fn stop_closes_the_socket_and_persists_the_port() {
    let fx = Fixture::new();
    fx.start();
    let addr = fx.host.local_addr().unwrap();
    assert!(TcpStream::connect(addr).is_ok());
    let state = fx.host_store.lan_host_state("x").unwrap();
    assert!(state.enabled);
    assert_eq!(state.port, addr.port());
    assert_eq!(state.bind_addr.as_deref(), Some("127.0.0.1"));
    fx.host.stop().unwrap();
    assert!(!fx.host.is_running());
    assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_err());
    assert!(!fx.host_store.lan_host_state("x").unwrap().enabled);
}

#[test]
fn pairing_happy_path() {
    let fx = Fixture::new();
    fx.start();
    let rec = fx.pair();
    assert_eq!(rec.host_id, fx.host_id());
    assert_eq!(rec.address, "127.0.0.1");
    let token = fx.token();
    assert!(token.len() >= 40);
    // The host keeps only the SHA-256 of the token.
    let devices = fx.host.devices().unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].label, "Telefon");
    let digests = fx.host_store.lan_active_device_digests().unwrap();
    let expected: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    assert_eq!(digests[0].1, expected);
    // The window is single-use: the same string pairs nobody else.
    assert!(!fx.host.pairing_open());
    // And the new device can read the catalog.
    let report = fx.receiver.refresh(&fx.host_id()).unwrap();
    assert_eq!(report.tracks, 2);
}

#[test]
fn pairing_needs_owner_approval() {
    let fx = Fixture::with(
        HostConfig {
            allow_loopback: true,
            ..HostConfig::default()
        },
        Arc::new(FixedApprover(false)),
        &[10],
    );
    fx.start();
    let (_o, s) = fx.host.open_pairing().unwrap();
    let err = fx.receiver.pair(&s, "Telefon").unwrap_err();
    assert_eq!(err, LanError::Refused("denied".into()));
    assert!(fx.host.devices().unwrap().is_empty());
    assert!(fx.tokens.get(&fx.host_id()).unwrap().is_none());
}

fn with_code(pairing: &str, code: &str) -> String {
    let (head, _) = pairing.rsplit_once(':').unwrap();
    format!("{head}:{code}")
}

#[test]
fn wrong_code_is_refused_and_the_right_one_still_works() {
    let fx = Fixture::new();
    fx.start();
    let (offer, s) = fx.host.open_pairing().unwrap();
    let wrong = if offer.code == "00000000" {
        "11111111"
    } else {
        "00000000"
    };
    let err = fx.receiver.pair(&with_code(&s, wrong), "T").unwrap_err();
    assert_eq!(err, LanError::Refused("invalid_code".into()));
    assert!(fx.receiver.pair(&s, "T").is_ok());
}

#[test]
fn expired_code_is_refused() {
    let fx = Fixture::with(
        HostConfig {
            allow_loopback: true,
            pair_window: Duration::from_millis(150),
            ..HostConfig::default()
        },
        Arc::new(FixedApprover(true)),
        &[10],
    );
    fx.start();
    let (_o, s) = fx.host.open_pairing().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let err = fx.receiver.pair(&s, "T").unwrap_err();
    assert_eq!(err, LanError::Refused("pairing_closed".into()));
    assert!(fx.host.devices().unwrap().is_empty());
}

#[test]
fn five_wrong_attempts_lock_the_window() {
    let fx = Fixture::new();
    fx.start();
    let (offer, s) = fx.host.open_pairing().unwrap();
    let wrong = if offer.code == "00000000" {
        "11111111"
    } else {
        "00000000"
    };
    for _ in 0..5 {
        let err = fx.receiver.pair(&with_code(&s, wrong), "T").unwrap_err();
        assert_eq!(err, LanError::Refused("invalid_code".into()));
    }
    // The window is closed: even the correct code now fails.
    let err = fx.receiver.pair(&s, "T").unwrap_err();
    assert_eq!(err, LanError::Refused("pairing_closed".into()));
    assert!(fx.host.devices().unwrap().is_empty());
}

#[test]
fn a_different_certificate_is_rejected() {
    let fx = Fixture::new();
    fx.start();
    let (_o, s) = fx.host.open_pairing().unwrap();
    let other = HostIdentity::generate().unwrap();
    let fp_real = fx.host.fingerprint().unwrap();
    assert_ne!(other.fingerprint(), fp_real);
    let forged = s.replace(&fp_real, other.fingerprint());
    let err = fx.receiver.pair(&forged, "T").unwrap_err();
    assert_eq!(err, LanError::FingerprintMismatch);
    // The code was never sent: the real string still pairs.
    assert!(fx.receiver.pair(&s, "T").is_ok());
}

#[test]
fn a_host_that_changes_certificate_is_rejected_after_pairing() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    // Pretend the receiver pinned something else (or the host was replaced).
    let mut rec = fx.recv_store.lan_host(&fx.host_id()).unwrap().unwrap();
    rec.fingerprint = HostIdentity::generate().unwrap().fingerprint().to_string();
    fx.recv_store.lan_host_put(&rec).unwrap();
    assert_eq!(
        fx.receiver.refresh(&fx.host_id()).unwrap_err(),
        LanError::FingerprintMismatch
    );
}

#[test]
fn unauthorized_requests_are_rejected() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    let ep = fx.endpoint();
    let none = LanClient::new(&ep, None).unwrap();
    assert_eq!(
        none.catalog(None, None, 10).unwrap_err(),
        LanError::Unauthorized
    );
    let wrong = LanClient::new(&ep, Some("not-a-token".into())).unwrap();
    assert_eq!(
        wrong.catalog(None, None, 10).unwrap_err(),
        LanError::Unauthorized
    );
    let id = &fx.published[0].0;
    assert_eq!(
        wrong.audio(id, None, None).map(|_| ()).unwrap_err(),
        LanError::Unauthorized
    );
    assert_eq!(wrong.cover(id).unwrap_err(), LanError::Unauthorized);
    // A browser-style request is refused outright.
    let ok = LanClient::new(&ep, Some(fx.token())).unwrap();
    let (status, _) = ok
        .raw(
            "GET",
            "/v1/catalog",
            &[("Origin", "https://evil.example")],
            vec![],
            true,
        )
        .unwrap();
    assert_eq!(status, 403);
}

#[test]
fn revoked_token_is_rejected_and_live_streams_are_cut() {
    let sizes = [24 * 1024 * 1024];
    let fx = Fixture::with(
        HostConfig {
            allow_loopback: true,
            revision_recheck: Duration::ZERO,
            ..HostConfig::default()
        },
        Arc::new(FixedApprover(true)),
        &sizes,
    );
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    let id = fx.published[0].0.clone();
    let client = fx.receiver.stream_client(&hid).unwrap();
    let mut resp = client.audio(&id, None, None).unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let mut first = vec![0u8; 100 * 1024];
    resp.read_exact(&mut first).unwrap();

    let device = fx.host.devices().unwrap()[0].device_id.clone();
    assert!(fx.host.revoke_device(&device).unwrap());

    // The rest of the body never arrives: the connection is cut.
    let mut total = first.len();
    let mut buf = vec![0u8; 64 * 1024];
    let cut = loop {
        match resp.read(&mut buf) {
            Ok(0) => break total < sizes[0],
            Ok(n) => total += n,
            Err(_) => break true,
        }
    };
    assert!(cut, "stream was not cut (read {total} of {})", sizes[0]);
    assert!(total < sizes[0]);
    // The token is dead for everything else too.
    assert_eq!(
        fx.receiver.refresh(&hid).unwrap_err(),
        LanError::Unauthorized
    );
    assert!(
        fx.host_store
            .lan_active_device_digests()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fx.host.devices().unwrap()[0].state,
        flowy_store::DEVICE_REVOKED
    );
}

#[test]
fn only_published_folders_are_visible() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let tracks = fx.receiver.tracks(&hid, None, 100).unwrap();
    let ids: Vec<String> = tracks
        .iter()
        .map(|t| {
            flowy_store::split_lan_track_id(&t.id)
                .unwrap()
                .1
                .to_string()
        })
        .collect();
    assert_eq!(ids.len(), 2);
    for (id, _) in &fx.published {
        assert!(ids.contains(id));
    }
    assert!(!ids.contains(&fx.hidden_id));
    assert!(tracks.iter().all(|t| t.provider == "lan"));
    // The unpublished file is not reachable by its id either.
    let client = fx.receiver.client(&hid).unwrap();
    assert_eq!(
        client
            .audio(&fx.hidden_id, None, None)
            .map(|_| ())
            .unwrap_err(),
        LanError::NotFound
    );
    // Publishing it makes it appear after a refresh; unpublishing removes it again.
    fx.host_store
        .lan_set_root_published(&fx.other_root_id, true)
        .unwrap();
    assert_eq!(fx.receiver.refresh(&hid).unwrap().tracks, 3);
    fx.host_store
        .lan_set_root_published(&fx.other_root_id, false)
        .unwrap();
    assert_eq!(fx.receiver.refresh(&hid).unwrap().tracks, 2);
    assert_eq!(
        client
            .audio(&fx.hidden_id, None, None)
            .map(|_| ())
            .unwrap_err(),
        LanError::NotFound
    );
}

fn local_track(id: &str, title: &str) -> Track {
    Track {
        provider: "local".into(),
        id: id.into(),
        title: title.into(),
        artists: vec![],
        album: None,
        duration_ms: None,
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

fn yt_track(id: &str) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: id.into(),
        title: "Çevrimiçi".into(),
        artists: vec![],
        album: None,
        duration_ms: Some(1000),
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

#[test]
fn likes_are_off_by_default_and_playlists_are_filtered() {
    let fx = Fixture::new();
    let p0 = fx.published[0].0.clone();
    // A like on a published file, one on an unpublished file and one on a YouTube track.
    fx.host_store.like(&local_track(&p0, "Şarkı 0")).unwrap();
    fx.host_store
        .like(&local_track(&fx.hidden_id, "Gizli"))
        .unwrap();
    fx.host_store.like(&yt_track("ytvideo0001")).unwrap();
    // A playlist holding all three kinds.
    let pl = fx.host_store.create_playlist("Karışık", None).unwrap();
    fx.host_store
        .add_to_playlist(
            pl,
            &[
                local_track(&p0, "Şarkı 0"),
                local_track(&fx.hidden_id, "Gizli"),
                yt_track("ytvideo0002"),
            ],
        )
        .unwrap();
    // A playlist that is not published stays invisible.
    let secret = fx.host_store.create_playlist("Sakla", None).unwrap();
    fx.host_store
        .add_to_playlist(secret, &[yt_track("ytvideo0003")])
        .unwrap();
    fx.host_store.lan_set_playlist_published(pl, true).unwrap();

    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    assert!(fx.receiver.liked_tracks(&hid).unwrap().is_empty());
    let lists = fx.receiver.playlists(&hid).unwrap();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].name, "Karışık");
    assert_eq!(lists[0].track_count, 2);
    let tracks = fx
        .receiver
        .playlist_tracks(&hid, &lists[0].playlist_id)
        .unwrap();
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].provider, "lan");
    assert_eq!(tracks[1].provider, "ytmusic");
    assert_eq!(tracks[1].id, "ytvideo0002");

    // Turning likes on is a catalog change; the unpublished like is still filtered out.
    let before = fx.host.catalog_revision().unwrap();
    fx.host_store.lan_set_publish_likes(true).unwrap();
    let after = fx.host.catalog_revision().unwrap();
    assert!(after > before);
    let report = fx.receiver.refresh(&hid).unwrap();
    assert!(!report.unchanged);
    let likes = fx.receiver.liked_tracks(&hid).unwrap();
    assert_eq!(likes.len(), 2);
    assert!(
        likes
            .iter()
            .any(|t| t.provider == "ytmusic" && t.id == "ytvideo0001")
    );
    assert!(likes.iter().all(|t| t.title != "Gizli"));

    // Nothing changed since: the host says so.
    assert!(fx.receiver.refresh(&hid).unwrap().unchanged);
}

#[test]
fn catalog_pages_and_a_revision_change_restarts_paging() {
    let sizes = [10usize; 5];
    let fx = Fixture::with(
        HostConfig {
            allow_loopback: true,
            revision_recheck: Duration::ZERO,
            ..HostConfig::default()
        },
        Arc::new(FixedApprover(true)),
        &sizes,
    );
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    let client = fx.receiver.client(&hid).unwrap();

    let p1 = client.catalog(None, None, 2).unwrap();
    assert_eq!(p1.rows.len(), 2);
    let cursor = p1.next.clone().unwrap();
    let p2 = client.catalog(None, Some(&cursor), 2).unwrap();
    assert_eq!(p2.rows.len(), 2);
    assert_eq!(p2.revision, p1.revision);
    let p3 = client
        .catalog(None, Some(&p2.next.clone().unwrap()), 2)
        .unwrap();
    assert_eq!(p3.rows.len(), 1);
    assert!(p3.next.is_none());

    // The library changes between two pages.
    let extra = uuid();
    std::fs::write(fx.pub_root.join("extra.mp3"), payload(20, 7)).unwrap();
    fx.host_store
        .local_upsert_tracks(&[record(&extra, &fx.pub_root_id, "extra.mp3", 20, "Yeni")])
        .unwrap();
    match client.catalog(None, Some(&cursor), 2) {
        Err(LanError::StaleCursor(rev)) => assert!(rev > p1.revision),
        other => panic!("beklenen eski imleç, gelen {other:?}"),
    }
    // A full refresh still ends with everything, including the new file.
    assert_eq!(fx.receiver.refresh(&hid).unwrap().tracks, 6);
    // Mixed junk cursors are refused.
    assert_eq!(
        client
            .catalog(None, Some("v1.1.t.not-a-uuid"), 2)
            .unwrap_err(),
        LanError::Refused("bad_cursor".into())
    );
}

#[test]
fn range_boundaries() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    let client = fx.receiver.client(&hid).unwrap();
    let (id, bytes) = fx.published[0].clone();
    let len = bytes.len();

    let read = |r: reqwest::blocking::Response| -> Vec<u8> { r.bytes().unwrap().to_vec() };
    let hdr = |r: &reqwest::blocking::Response, n: &str| -> String {
        r.headers()
            .get(n)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    };

    // Whole file.
    let full = client.audio(&id, None, None).unwrap();
    assert_eq!(full.status().as_u16(), 200);
    assert_eq!(hdr(&full, "accept-ranges"), "bytes");
    assert_eq!(hdr(&full, "content-type"), "audio/mpeg");
    let etag = hdr(&full, "etag");
    assert!(etag.starts_with('"') && etag.ends_with('"'));
    assert_eq!(read(full), bytes);
    // HEAD agrees.
    let (hl, he) = client.head_audio(&id).unwrap();
    assert_eq!(hl as usize, len);
    assert_eq!(format!("\"{he}\""), etag);

    // First byte.
    let r = client.audio(&id, Some("bytes=0-0"), None).unwrap();
    assert_eq!(r.status().as_u16(), 206);
    assert_eq!(hdr(&r, "content-range"), format!("bytes 0-0/{len}"));
    assert_eq!(read(r), &bytes[..1]);
    // Last byte.
    let r = client
        .audio(&id, Some(&format!("bytes={}-{}", len - 1, len - 1)), None)
        .unwrap();
    assert_eq!(r.status().as_u16(), 206);
    assert_eq!(read(r), &bytes[len - 1..]);
    // Open-ended and clamped end.
    let r = client
        .audio(&id, Some(&format!("bytes={}-", len - 10)), None)
        .unwrap();
    assert_eq!(read(r), &bytes[len - 10..]);
    let r = client.audio(&id, Some("bytes=990-99999"), None).unwrap();
    assert_eq!(
        hdr(&r, "content-range"),
        format!("bytes 990-{}/{len}", len - 1)
    );
    // Suffix range.
    let r = client.audio(&id, Some("bytes=-25"), None).unwrap();
    assert_eq!(r.status().as_u16(), 206);
    assert_eq!(read(r), &bytes[len - 25..]);
    // Past the end, zero suffix and several ranges are unsatisfiable.
    for bad in [
        format!("bytes={len}-"),
        "bytes=-0".to_string(),
        "bytes=0-1,5-6".to_string(),
    ] {
        let r = client.audio(&id, Some(&bad), None).unwrap();
        assert_eq!(r.status().as_u16(), 416, "{bad}");
        assert_eq!(hdr(&r, "content-range"), format!("bytes */{len}"), "{bad}");
    }
    // If-Range: a matching tag keeps the range, a stale one returns the whole file.
    let r = client.audio(&id, Some("bytes=10-19"), Some(&etag)).unwrap();
    assert_eq!(r.status().as_u16(), 206);
    assert_eq!(read(r), &bytes[10..20]);
    let r = client
        .audio(&id, Some("bytes=10-19"), Some("\"stale\""))
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(read(r), bytes);
}

#[test]
fn only_opaque_ids_are_accepted() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    let client = fx.receiver.client(&fx.host_id()).unwrap();
    let real_file = fx
        .pub_root
        .join("p0.mp3")
        .to_string_lossy()
        .replace('\\', "/");
    for path in [
        "/v1/tracks/..%2F..%2Fetc%2Fpasswd/audio".to_string(),
        "/v1/tracks/C%3A%5CWindows%5Cwin.ini/audio".to_string(),
        format!("/v1/tracks/{}/audio", real_file.replace('/', "%2F")),
        "/v1/tracks/p0.mp3/audio".to_string(),
        "/v1/tracks/0/audio".to_string(),
        "/v1/tracks//audio".to_string(),
        format!("/v1/tracks/{}/audio/extra", fx.published[0].0),
        format!("/v1/tracks/{}/other", fx.published[0].0),
        "/v1/tracks".to_string(),
        "/v1/tracks/".to_string(),
    ] {
        let (status, _) = client.raw("GET", &path, &[], vec![], true).unwrap();
        assert_eq!(status, 404, "{path}");
    }
    // Cover and audio of an id that merely looks right but is unknown.
    let (status, _) = client
        .raw(
            "GET",
            &format!("/v1/tracks/{}/cover", uuid()),
            &[],
            vec![],
            true,
        )
        .unwrap();
    assert_eq!(status, 404);
    // Writes are not part of the API.
    let (status, _) = client
        .raw(
            "DELETE",
            &format!("/v1/tracks/{}/audio", fx.published[0].0),
            &[],
            vec![],
            true,
        )
        .unwrap();
    assert_eq!(status, 405);
    // No path ever appears in the catalog.
    let page = client.catalog(None, None, 50).unwrap();
    let json = serde_json::to_string(&page).unwrap();
    assert!(!json.contains("p0.mp3") && !json.contains("published") && !json.contains('\\'));
}

#[test]
fn request_limits() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    let client = fx.receiver.client(&fx.host_id()).unwrap();
    // Oversized pairing body.
    let (status, _) = client
        .raw("POST", "/v1/pair", &[], vec![b'x'; 8 * 1024], false)
        .unwrap();
    assert_eq!(status, 413);
    // Oversized headers: the host closes the connection or refuses.
    let big = "a".repeat(20 * 1024);
    let res = client.raw("GET", "/v1/catalog", &[("X-Big", &big)], vec![], true);
    assert!(res.is_err() || res.is_ok_and(|(s, _)| s >= 400));
}

#[test]
fn at_most_two_streams_per_device() {
    let fx = Fixture::with(
        HostConfig {
            allow_loopback: true,
            ..HostConfig::default()
        },
        Arc::new(FixedApprover(true)),
        &[8 * 1024 * 1024],
    );
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    let id = fx.published[0].0.clone();
    let client = fx.receiver.stream_client(&hid).unwrap();
    let a = client.audio(&id, None, None).unwrap();
    let b = client.audio(&id, None, None).unwrap();
    assert_eq!(
        client.audio(&id, None, None).map(|_| ()).unwrap_err(),
        LanError::Refused("too_many_streams".into())
    );
    drop(a);
    drop(b);
    // Slots come back once the streams are gone.
    let mut ok = false;
    for _ in 0..50 {
        if client.audio(&id, Some("bytes=0-0"), None).is_ok() {
            ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(ok);
}

#[test]
fn connections_are_capped() {
    let fx = Fixture::new();
    fx.start();
    let addr = fx.host.local_addr().unwrap();
    // Tek adres havuzun tamamını alamaz (16'nın en çok 12'si).
    let held: Vec<TcpStream> = (0..12).map(|_| TcpStream::connect(addr).unwrap()).collect();
    std::thread::sleep(Duration::from_millis(300));
    let mut extra = TcpStream::connect(addr).unwrap();
    extra
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut b = [0u8; 1];
    // The 13th connection from this address is closed at once.
    match extra.read(&mut b) {
        Ok(0) | Err(_) => {}
        Ok(_) => panic!("beklenmeyen veri"),
    }
    let _ = extra.write_all(b"x");
    drop(held);
}

#[test]
fn offline_download_verifies_and_resumes() {
    let size = 3 * 1024 * 1024;
    let fx = Fixture::with(
        HostConfig {
            allow_loopback: true,
            revision_recheck: Duration::ZERO,
            ..HostConfig::default()
        },
        Arc::new(FixedApprover(true)),
        &[size],
    );
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let (tid, bytes) = fx.published[0].clone();

    // Stop part-way: the partial file is kept.
    let cancel = AtomicBool::new(false);
    let r = fx.receiver.download(&hid, &tid, &cancel, &mut |done, _| {
        if done > 600 * 1024 {
            cancel.store(true, Ordering::SeqCst);
        }
    });
    assert_eq!(r.unwrap_err(), LanError::Cancelled);
    let row = fx.recv_store.lan_offline_get(&hid, &tid).unwrap().unwrap();
    assert_eq!(row.state, flowy_store::OFFLINE_PARTIAL);
    let part = fx.offline_dir.join(format!("{}.part", row.file_name));
    let have = std::fs::metadata(&part).unwrap().len();
    assert!(have > 0 && have < size as u64);
    assert!(fx.receiver.offline_file(&hid, &tid).is_none());

    // Resume: only the rest travels, the result is byte-identical.
    let mut started_at = None;
    let path = fx
        .receiver
        .download(&hid, &tid, &AtomicBool::new(false), &mut |done, _| {
            started_at.get_or_insert(done);
        })
        .unwrap();
    assert!(started_at.unwrap() > have, "devam etmedi, baştan indirdi");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(!part.exists());
    let row = fx.recv_store.lan_offline_get(&hid, &tid).unwrap().unwrap();
    assert_eq!(row.state, flowy_store::OFFLINE_COMPLETE);
    assert_eq!(row.expected_len, size as u64);

    // A finished copy needs no host.
    fx.host.stop().unwrap();
    let again = fx
        .receiver
        .download(&hid, &tid, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap();
    assert_eq!(again, path);
    let (mut f, len, container) = fx.receiver.open_offline(&hid, &tid).unwrap();
    assert_eq!(len, size as u64);
    assert_eq!(container, "mp3");
    let mut head = [0u8; 16];
    f.read_exact(&mut head).unwrap();
    assert_eq!(&head, &bytes[..16]);

    // Removing it deletes the file and the row.
    fx.receiver.remove_offline(&hid, &tid).unwrap();
    assert!(!path.exists());
    assert!(fx.recv_store.lan_offline_get(&hid, &tid).unwrap().is_none());
}

#[test]
fn a_changed_file_is_not_promoted() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let (tid, _) = fx.published[0].clone();
    // The file on the host changes size after the catalog was taken.
    std::fs::write(fx.pub_root.join("p0.mp3"), payload(1234, 5)).unwrap();
    let err = fx
        .receiver
        .download(&hid, &tid, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap_err();
    assert!(
        matches!(err, LanError::Changed | LanError::Refused(_)),
        "{err:?}"
    );
    assert!(fx.receiver.offline_file(&hid, &tid).is_none());
    // An ETag mismatch removes the `.part`, the row and the reservation together.
    assert!(fx.recv_store.lan_offline_get(&hid, &tid).unwrap().is_none());
    let left: Vec<_> = std::fs::read_dir(&fx.offline_dir)
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "stray files: {left:?}");
    assert!(fx.recv_store.lan_offline_list(None).unwrap().is_empty());
}

#[test]
fn reconcile_cleans_orphans_and_fixes_rows() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let (tid, bytes) = fx.published[0].clone();
    let path = fx
        .receiver
        .download(&hid, &tid, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap();
    std::fs::create_dir_all(&fx.offline_dir).unwrap();
    let orphan = fx.offline_dir.join(format!("{}.audio", uuid()));
    let orphan_part = fx.offline_dir.join(format!("{}.audio.part", uuid()));
    let stranger = fx.offline_dir.join("notlar.txt");
    for p in [&orphan, &orphan_part, &stranger] {
        std::fs::write(p, b"x").unwrap();
    }
    fx.receiver.reconcile_offline().unwrap();
    assert!(!orphan.exists() && !orphan_part.exists());
    assert!(stranger.exists(), "tanınmayan dosyaya dokunulmaz");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    // A truncated "complete" file is dropped with its row.
    std::fs::write(&path, b"short").unwrap();
    fx.receiver.reconcile_offline().unwrap();
    assert!(!path.exists());
    assert!(fx.recv_store.lan_offline_get(&hid, &tid).unwrap().is_none());
}

/// H-03: with the in-memory fallback store nothing in the real offline folder is deleted, and no
/// new copy is made that would be an orphan at the next start.
#[test]
fn the_in_memory_fallback_neither_cleans_nor_downloads() {
    let fx = Fixture::new();
    fx.start();
    std::fs::create_dir_all(&fx.offline_dir).unwrap();
    let done = fx.offline_dir.join(format!("{}.audio", uuid()));
    let part = fx.offline_dir.join(format!("{}.audio.part", uuid()));
    for p in [&done, &part] {
        std::fs::write(p, b"x").unwrap();
    }
    let fallback = LanReceiver::new(
        Store::open_in_memory().unwrap(),
        fx.tokens.clone(),
        &fx.offline_dir,
        ReceiverConfig {
            allow_loopback: true,
            ..ReceiverConfig::default()
        },
    );
    fallback.reconcile_offline().unwrap();
    assert!(done.exists() && part.exists());

    let (_offer, text) = fx.host.open_pairing().unwrap();
    fallback.pair(&text, "Telefon").unwrap();
    let hid = fx.host_id();
    fallback.refresh(&hid).unwrap();
    let r = fallback.download(
        &hid,
        &fx.published[0].0,
        &AtomicBool::new(false),
        &mut |_, _| {},
    );
    assert!(r.is_err());
    assert_eq!(std::fs::read_dir(&fx.offline_dir).unwrap().count(), 2);
}

#[test]
fn forgetting_a_host_removes_token_mirror_and_files() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let (tid, _) = fx.published[0].clone();
    let path = fx
        .receiver
        .download(&hid, &tid, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap();
    fx.receiver.forget(&hid).unwrap();
    assert!(fx.tokens.get(&hid).unwrap().is_none());
    assert!(!path.exists());
    assert!(fx.receiver.hosts().unwrap().is_empty());
    assert!(fx.receiver.tracks(&hid, None, 10).unwrap().is_empty());
}

#[test]
fn gateway_streams_with_ranges_and_serves_offline_copies() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let (tid, bytes) = fx.published[1].clone();
    let lan_id = flowy_store::lan_track_id(&hid, &tid);
    let gw = LanGateway::start(fx.receiver.clone()).unwrap();
    let url = gw.url_for(&lan_id).unwrap();
    assert!(url.starts_with("http://127.0.0.1:"));
    assert!(!url.contains("p1.mp3"));

    let (gw_name, gw_secret) = gw.stream_headers().remove(0);
    assert!(!url.contains(&gw_secret), "the secret is not in the URL");
    let client_with = |secret: Option<&str>| {
        let mut h = reqwest::header::HeaderMap::new();
        if let Some(s) = secret {
            h.insert(
                reqwest::header::HeaderName::from_bytes(gw_name.as_bytes()).unwrap(),
                s.parse().unwrap(),
            );
        }
        reqwest::blocking::Client::builder()
            .no_proxy()
            .default_headers(h)
            .build()
            .unwrap()
    };
    let http = client_with(Some(&gw_secret));
    let r = http
        .get(&url)
        .header("Range", "bytes=100-199")
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 206);
    assert_eq!(r.bytes().unwrap().to_vec(), &bytes[100..200]);
    let r = http.get(&url).send().unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.bytes().unwrap().to_vec(), bytes);
    let r = http
        .get(&url)
        .header("Range", "bytes=99999999-")
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 416);

    // No secret, a wrong secret, a path-looking id and a foreign Host header are all refused.
    assert_eq!(
        client_with(None)
            .get(&url)
            .send()
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        client_with(Some("nope"))
            .get(&url)
            .send()
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    let traversal = format!("http://127.0.0.1:{}/x/..%2F..%2Fetc/passwd", gw.port());
    assert_eq!(http.get(&traversal).send().unwrap().status().as_u16(), 404);
    let mut raw = TcpStream::connect(("127.0.0.1", gw.port())).unwrap();
    let path = url
        .split_once(&format!("127.0.0.1:{}", gw.port()))
        .unwrap()
        .1;
    write!(
        raw,
        "GET {path} HTTP/1.1\r\nHost: evil.example\r\n{gw_name}: {gw_secret}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut out = String::new();
    raw.read_to_string(&mut out).unwrap();
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");
    let r = http
        .get(&url)
        .header("Origin", "http://evil.example")
        .send()
        .unwrap();
    assert_eq!(r.status().as_u16(), 403);

    // Offline copy plays with the host gone.
    fx.receiver
        .download(&hid, &tid, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap();
    fx.host.stop().unwrap();
    let r = http.get(&url).header("Range", "bytes=-50").send().unwrap();
    assert_eq!(r.status().as_u16(), 206);
    assert_eq!(r.bytes().unwrap().to_vec(), &bytes[bytes.len() - 50..]);
    gw.stop();
}

#[test]
fn restart_keeps_identity_and_port_preference() {
    let fx = Fixture::new();
    fx.start();
    let fp = fx.host.fingerprint().unwrap();
    let port = fx.host.local_addr().unwrap().port();
    fx.host.shutdown();
    // Enabled stays set across an app exit; the next start reuses the port.
    assert!(fx.host_store.lan_host_state("x").unwrap().enabled);
    fx.host.start(LOCALHOST, None).unwrap();
    assert_eq!(fx.host.local_addr().unwrap().port(), port);
    assert_eq!(fx.host.fingerprint().unwrap(), fp);
    let _ = &fx.lib;
}

#[test]
fn entries_serialize_without_internal_fields() {
    let e = LanEntry::Local { track_id: uuid() };
    let j = serde_json::to_string(&e).unwrap();
    assert!(j.contains("\"kind\":\"local\""));
}

// ---------------------------------------------------------------------------------------------
// Round 2: review findings

fn fixture_with(stall_ms: u64, admit_ms: u64, sizes: &[usize]) -> Fixture {
    Fixture::with(
        HostConfig {
            allow_loopback: true,
            revision_recheck: Duration::ZERO,
            stall_timeout: Duration::from_millis(stall_ms),
            admit_delay: Duration::from_millis(admit_ms),
            ..HostConfig::default()
        },
        Arc::new(FixedApprover(true)),
        sizes,
    )
}

#[test]
fn revoke_between_authentication_and_the_body_sends_nothing() {
    let fx = fixture_with(5000, 700, &[2 * 1024 * 1024]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    let id = fx.published[0].0.clone();
    let client = fx.receiver.stream_client(&hid).unwrap();
    let worker = std::thread::spawn(move || client.audio(&id, None, None).map(|_| ()));
    // The request is past authentication and waiting inside the admit window.
    std::thread::sleep(Duration::from_millis(250));
    let device = fx.host.devices().unwrap()[0].device_id.clone();
    assert!(fx.host.revoke_device(&device).unwrap());
    assert_eq!(worker.join().unwrap().unwrap_err(), LanError::Unauthorized);
}

#[test]
fn a_stalled_reader_is_dropped_and_its_slot_returns() {
    let fx = fixture_with(400, 0, &[48 * 1024 * 1024]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    let id = fx.published[0].0.clone();
    let client = fx.receiver.stream_client(&hid).unwrap();
    // Two readers that never read: the per-device cap is used up.
    let a = client.audio(&id, None, None).unwrap();
    let b = client.audio(&id, None, None).unwrap();
    assert_eq!(
        client.audio(&id, None, None).map(|_| ()).unwrap_err(),
        LanError::Refused("too_many_streams".into())
    );
    // The host gives up on them after the stall timeout (they are still open on our side).
    let mut ok = false;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(250));
        if client.audio(&id, Some("bytes=0-0"), None).is_ok() {
            ok = true;
            break;
        }
    }
    assert!(ok, "stalled streams kept their slots");
    drop((a, b));
}

#[test]
fn a_file_changed_after_indexing_gets_a_new_etag_and_a_new_revision() {
    let fx = fixture_with(5000, 0, &[1000]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let id = fx.published[0].0.clone();
    let before = fx.host.catalog_revision().unwrap();
    let client = fx.receiver.client(&hid).unwrap();
    let first = client.audio(&id, Some("bytes=0-9"), None).unwrap();
    let old_etag = first.headers()["etag"].to_str().unwrap().to_string();
    drop(first);
    // The file changes under the index (size and mtime).
    std::fs::write(fx.pub_root.join("p0.mp3"), payload(1500, 9)).unwrap();
    let resp = client
        .audio(&id, Some("bytes=0-9"), Some(&old_etag))
        .unwrap();
    // If-Range no longer matches: the whole (new) file, with its own ETag.
    assert_eq!(resp.status().as_u16(), 200);
    let new_etag = resp.headers()["etag"].to_str().unwrap().to_string();
    assert_ne!(new_etag, old_etag);
    assert_eq!(resp.bytes().unwrap().len(), 1500);
    // The catalog is marked stale: receivers see another revision and refresh.
    assert_ne!(fx.host.catalog_revision().unwrap(), before);
}

#[test]
fn head_and_ranges_through_the_gateway() {
    let fx = fixture_with(5000, 0, &[1000, 4000]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let (tid, bytes) = fx.published[1].clone();
    let lan_id = flowy_store::lan_track_id(&hid, &tid);
    let gw = LanGateway::start(fx.receiver.clone()).unwrap();
    let url = gw.url_for(&lan_id).unwrap();
    let (n, v) = gw.stream_headers().remove(0);
    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();
    let send = |m: reqwest::Method, range: Option<&str>| {
        let mut rb = http.request(m, &url).header(n.as_str(), v.as_str());
        if let Some(r) = range {
            rb = rb.header("Range", r);
        }
        rb.send().unwrap()
    };
    let r = send(reqwest::Method::HEAD, None);
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.headers()["content-length"], bytes.len().to_string());
    let r = send(reqwest::Method::HEAD, Some("bytes=10-19"));
    assert_eq!(r.status().as_u16(), 206);
    assert_eq!(r.headers()["content-length"], "10");
    assert!(
        r.headers()["content-range"]
            .to_str()
            .unwrap()
            .starts_with("bytes 10-19/")
    );
    let r = send(reqwest::Method::HEAD, Some("bytes=999999-"));
    assert_eq!(r.status().as_u16(), 416);
    let r = send(reqwest::Method::GET, Some("bytes=999999-"));
    assert_eq!(r.status().as_u16(), 416);
    gw.stop();
}

#[test]
fn gateway_caps_connections_and_headers_before_parsing() {
    let fx = fixture_with(5000, 0, &[100]);
    fx.start();
    fx.pair();
    let gw = LanGateway::start(fx.receiver.clone()).unwrap();
    let addr = ("127.0.0.1", gw.port());
    let held: Vec<TcpStream> = (0..8).map(|_| TcpStream::connect(addr).unwrap()).collect();
    std::thread::sleep(Duration::from_millis(300));
    let mut extra = TcpStream::connect(addr).unwrap();
    extra
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut b = [0u8; 1];
    assert!(matches!(extra.read(&mut b), Ok(0) | Err(_)));
    drop(held);
    std::thread::sleep(Duration::from_millis(300));
    // Endless header lines are cut off, not accumulated.
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let _ = s.write_all(b"GET /x HTTP/1.1\r\nHost: 127.0.0.1\r\n");
    let line = format!("X-Pad: {}\r\n", "a".repeat(1000));
    let mut cut = false;
    for _ in 0..200 {
        if s.write_all(line.as_bytes()).is_err() {
            cut = true;
            break;
        }
    }
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let text = String::from_utf8_lossy(&out);
    assert!(
        cut || text.starts_with("HTTP/1.1 431")
            || text.starts_with("HTTP/1.1 400")
            || out.is_empty(),
        "{text}"
    );
    gw.stop();
}

#[test]
fn two_downloads_near_the_quota_cannot_both_reserve_room() {
    let fx = fixture_with(5000, 0, &[3 * 1024 * 1024, 3 * 1024 * 1024]);
    let receiver = Arc::new(LanReceiver::new(
        fx.recv_store.clone(),
        fx.tokens.clone(),
        &fx.offline_dir,
        ReceiverConfig {
            offline_quota: 4 * 1024 * 1024,
            allow_loopback: true,
            ..ReceiverConfig::default()
        },
    ));
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    receiver.refresh(&hid).unwrap();
    let ids: Vec<String> = fx.published.iter().map(|p| p.0.clone()).collect();
    let handles: Vec<_> = ids
        .into_iter()
        .map(|tid| {
            let (r, h) = (receiver.clone(), hid.clone());
            std::thread::spawn(move || {
                r.download(&h, &tid, &AtomicBool::new(false), &mut |_, _| {})
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    let used: u64 = receiver
        .offline_rows(None)
        .unwrap()
        .iter()
        .map(|r| r.expected_len)
        .sum();
    assert!(used <= 4 * 1024 * 1024);
}

#[test]
fn the_same_track_has_one_writer_and_removal_stops_it() {
    let fx = fixture_with(5000, 0, &[24 * 1024 * 1024]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let tid = fx.published[0].0.clone();
    let (r, h, t) = (fx.receiver.clone(), hid.clone(), tid.clone());
    let first = std::thread::spawn(move || {
        r.download(&h, &t, &AtomicBool::new(false), &mut |_, _| {
            std::thread::sleep(Duration::from_millis(2));
        })
    });
    std::thread::sleep(Duration::from_millis(150));
    // A second writer for the same track is refused.
    assert!(
        fx.receiver
            .download(&hid, &tid, &AtomicBool::new(false), &mut |_, _| {})
            .is_err()
    );
    // Removing the copy stops the first writer and nothing is recreated.
    fx.receiver.remove_offline(&hid, &tid).unwrap();
    assert_eq!(first.join().unwrap().unwrap_err(), LanError::Cancelled);
    assert!(fx.recv_store.lan_offline_get(&hid, &tid).unwrap().is_none());
    assert!(fx.receiver.offline_file(&hid, &tid).is_none());
    let leftovers = std::fs::read_dir(&fx.offline_dir)
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(leftovers, 0);
}

#[test]
fn concurrent_refreshes_leave_one_consistent_mirror() {
    let fx = fixture_with(5000, 0, &[1000, 2000]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let (r, h) = (fx.receiver.clone(), hid.clone());
            std::thread::spawn(move || r.refresh(&h))
        })
        .collect();
    for h in handles {
        h.join().unwrap().unwrap();
    }
    assert_eq!(fx.receiver.tracks(&hid, None, 100).unwrap().len(), 2);
    let host = fx.recv_store.lan_host(&hid).unwrap().unwrap();
    assert!(host.active_snapshot.is_some());
    assert!(!host.stale);
}

#[test]
fn secret_files_are_private_to_the_current_user() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret.bin");
    flowy_lan::write_private(&path, b"x").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"x");
    // Replacing keeps it private and leaves no temp file behind.
    flowy_lan::write_private(&path, b"yy").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"yy");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    #[cfg(windows)]
    {
        let out = std::process::Command::new("icacls")
            .arg(&path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let user = std::env::var("USERNAME").unwrap();
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.contains(":(") || l.contains(":\\"))
            .collect();
        assert!(!lines.is_empty(), "{text}");
        for l in &lines {
            let who = l
                .trim()
                .trim_start_matches(&path.display().to_string())
                .trim();
            assert!(
                who.to_lowercase().contains(&user.to_lowercase()) || who.contains("SYSTEM"),
                "unexpected ACE: {l}"
            );
        }
        assert!(
            !text.contains("Everyone") && !text.contains("BUILTIN\\Users"),
            "{text}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Round 3

/// Gives the first published track a cover file on the host.
fn add_cover(fx: &Fixture) -> String {
    let id = fx.published[0].0.clone();
    let key = "0123456789abcdef0123456789abcdef".to_string();
    let dir = fx._dir.path().join("covers");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{key}.jpg")), payload(500, 3)).unwrap();
    let mut rec = fx.host_store.lan_published_track(&id).unwrap().unwrap();
    rec.cover_key = Some(key);
    fx.host_store.local_upsert_tracks(&[rec]).unwrap();
    id
}

#[test]
fn a_revoke_after_the_check_cuts_the_catalog_body() {
    let fx = fixture_with(5000, 700, &[1000]);
    fx.start();
    fx.pair();
    let client = fx.receiver.client(&fx.host_id()).unwrap();
    // Works before the revoke (so the failure below is the revoke, nothing else).
    assert!(client.catalog(None, None, 10).unwrap().rows.len() == 1);
    let worker = std::thread::spawn(move || client.catalog(None, None, 10).map(|p| p.rows.len()));
    std::thread::sleep(Duration::from_millis(250));
    let device = fx.host.devices().unwrap()[0].device_id.clone();
    assert!(fx.host.revoke_device(&device).unwrap());
    // No protected bytes: the response is cut before its first body byte.
    assert!(worker.join().unwrap().is_err());
}

#[test]
fn a_revoke_after_the_check_cuts_the_cover_body() {
    let fx = fixture_with(5000, 700, &[1000]);
    let id = add_cover(&fx);
    fx.start();
    fx.pair();
    let client = fx.receiver.client(&fx.host_id()).unwrap();
    assert_eq!(client.cover(&id).unwrap().len(), 500);
    let id2 = id.clone();
    let worker = std::thread::spawn(move || client.cover(&id2).map(|b| b.len()));
    std::thread::sleep(Duration::from_millis(250));
    let device = fx.host.devices().unwrap()[0].device_id.clone();
    assert!(fx.host.revoke_device(&device).unwrap());
    assert!(worker.join().unwrap().is_err());
}

#[test]
fn the_stream_slot_is_held_until_the_connection_closes() {
    let fx = fixture_with(5000, 0, &[300 * 1024]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    let id = fx.published[0].0.clone();
    let client = fx.receiver.stream_client(&hid).unwrap();
    // Two readers that do not read: the host has long handed their whole body to the socket.
    let a = client.audio(&id, None, None).unwrap();
    let b = client.audio(&id, None, None).unwrap();
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(
        client.audio(&id, None, None).map(|_| ()).unwrap_err(),
        LanError::Refused("too_many_streams".into())
    );
    // Closing one connection frees its slot.
    drop(a);
    let mut ok = false;
    for _ in 0..40 {
        if client.audio(&id, Some("bytes=0-0"), None).is_ok() {
            ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(ok);
    drop(b);
}

#[test]
fn the_etag_follows_the_file_that_is_opened() {
    let fx = fixture_with(5000, 0, &[1000]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let id = fx.published[0].0.clone();
    let client = fx.receiver.client(&hid).unwrap();
    let etag_of = || {
        let r = client.audio(&id, Some("bytes=0-0"), None).unwrap();
        r.headers()["etag"].to_str().unwrap().to_string()
    };
    let before = etag_of();
    // Another file, same size, same mtime, put in the same place.
    let path = fx.pub_root.join("p0.mp3");
    let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
    let other = fx.pub_root.join("p0.new");
    std::fs::write(&other, payload(1000, 77)).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::rename(&other, &path).unwrap();
    assert_ne!(etag_of(), before);
}

#[test]
fn re_pairing_between_refreshes_keeps_the_mirror_consistent() {
    let fx = fixture_with(5000, 0, &[1000, 2000]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let first = fx.recv_store.lan_host(&hid).unwrap().unwrap().device_id;
    fx.pair();
    let second = fx.recv_store.lan_host(&hid).unwrap().unwrap().device_id;
    assert_ne!(first, second);
    let handles: Vec<_> = (0..3)
        .map(|_| {
            let (r, h) = (fx.receiver.clone(), hid.clone());
            std::thread::spawn(move || r.refresh(&h))
        })
        .collect();
    for h in handles {
        h.join().unwrap().unwrap();
    }
    assert_eq!(fx.receiver.tracks(&hid, None, 10).unwrap().len(), 2);
}

#[test]
fn deleting_an_offline_copy_while_it_starts_leaves_no_stray_state() {
    let fx = fixture_with(5000, 0, &[1024 * 1024]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let tid = fx.published[0].0.clone();
    for round in 0..12u64 {
        let (r, h, t) = (fx.receiver.clone(), hid.clone(), tid.clone());
        let dl =
            std::thread::spawn(move || r.download(&h, &t, &AtomicBool::new(false), &mut |_, _| {}));
        std::thread::sleep(Duration::from_millis(round * 3));
        fx.receiver.remove_offline(&hid, &tid).unwrap();
        let _ = dl.join().unwrap();
        // Either the copy is complete and owned by its row, or nothing is left at all; never
        // a file without a row or a row without its file.
        let row = fx.recv_store.lan_offline_get(&hid, &tid).unwrap();
        let files: Vec<String> = std::fs::read_dir(&fx.offline_dir)
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        match row {
            None => assert!(files.is_empty(), "round {round}: stray {files:?}"),
            Some(r) => {
                assert!(
                    files.iter().all(|f| f.starts_with(&r.file_name)),
                    "round {round}: {files:?} vs {}",
                    r.file_name
                );
                // And it is counted against the quota.
                assert!(r.expected_len > 0);
            }
        }
        fx.receiver.remove_offline(&hid, &tid).unwrap();
    }
}

#[test]
fn closing_the_player_connection_stops_the_upstream_reader() {
    let fx = fixture_with(5000, 0, &[24 * 1024 * 1024]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let tid = fx.published[0].0.clone();
    let lan_id = flowy_store::lan_track_id(&hid, &tid);
    let gw = LanGateway::start(fx.receiver.clone()).unwrap();
    let url = gw.url_for(&lan_id).unwrap();
    let (n, v) = gw.stream_headers().remove(0);
    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();
    let mut resp = http
        .get(&url)
        .header(n.as_str(), v.as_str())
        .send()
        .unwrap();
    let mut buf = vec![0u8; 100 * 1024];
    resp.read_exact(&mut buf).unwrap();
    assert!(flowy_lan::upstream_readers() >= 1);
    drop(resp);
    let mut gone = false;
    for _ in 0..100 {
        if flowy_lan::upstream_readers() == 0 {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(gone, "upstream reader outlived the player connection");
    gw.stop();
}

#[cfg(windows)]
#[test]
fn a_loosened_token_file_is_tightened_through_its_handle() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileTokenStore::new(dir.path());
    let host = "11111111-1111-4111-8111-111111111111";
    store.set(host, "tok").unwrap();
    let path = dir.path().join(format!("lan-token-{host}.txt"));
    let run = |args: &[&str]| {
        let o = std::process::Command::new("icacls")
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    // Someone widens the file's access.
    run(&[path.to_str().unwrap(), "/grant", "*S-1-1-0:R"]);
    assert!(
        run(&[path.to_str().unwrap()]).contains("Everyone")
            || run(&[path.to_str().unwrap()]).contains("Herkes")
    );
    assert_eq!(store.get(host).unwrap().as_deref(), Some("tok"));
    let after = run(&[path.to_str().unwrap()]);
    assert!(
        !after.contains("Everyone") && !after.contains("Herkes"),
        "{after}"
    );
}

// ---------------------------------------------------------------------------------------------
// Round 4

#[test]
fn unpublishing_after_the_check_cuts_the_catalog_body() {
    let fx = fixture_with(5000, 700, &[1000]);
    fx.start();
    fx.pair();
    let client = fx.receiver.client(&fx.host_id()).unwrap();
    assert_eq!(client.catalog(None, None, 10).unwrap().rows.len(), 1);
    let worker = std::thread::spawn(move || client.catalog(None, None, 10).map(|p| p.rows.len()));
    // Past the final check, inside the admit window.
    std::thread::sleep(Duration::from_millis(250));
    fx.host.set_root_published(&fx.pub_root_id, false).unwrap();
    assert!(worker.join().unwrap().is_err(), "no protected bytes");
    // The next page reflects the new scope.
    let client = fx.receiver.client(&fx.host_id()).unwrap();
    assert!(client.catalog(None, None, 10).unwrap().rows.is_empty());
}

#[test]
fn unpublishing_after_the_check_cuts_the_cover_body() {
    let fx = fixture_with(5000, 700, &[1000]);
    let id = add_cover(&fx);
    fx.start();
    fx.pair();
    let client = fx.receiver.client(&fx.host_id()).unwrap();
    assert_eq!(client.cover(&id).unwrap().len(), 500);
    let id2 = id.clone();
    let worker = std::thread::spawn(move || client.cover(&id2).map(|b| b.len()));
    std::thread::sleep(Duration::from_millis(250));
    fx.host.set_root_published(&fx.pub_root_id, false).unwrap();
    assert!(worker.join().unwrap().is_err());
    // And the cover is simply gone afterwards.
    let client = fx.receiver.client(&fx.host_id()).unwrap();
    assert!(client.cover(&id).is_err());
}

#[test]
fn a_scope_change_that_lands_before_the_check_is_seen_by_it() {
    let fx = fixture_with(5000, 0, &[1000]);
    fx.start();
    fx.pair();
    let client = fx.receiver.client(&fx.host_id()).unwrap();
    assert_eq!(client.catalog(None, None, 10).unwrap().rows.len(), 1);
    fx.host.set_root_published(&fx.pub_root_id, false).unwrap();
    assert!(client.catalog(None, None, 10).unwrap().rows.is_empty());
    fx.host.set_root_published(&fx.pub_root_id, true).unwrap();
    assert_eq!(client.catalog(None, None, 10).unwrap().rows.len(), 1);
}

/// Reads a small range to its end and then asks for the catalog on the same client (so, on the
/// same keep-alive connection).
fn read_range_then_catalog(client: &LanClient, id: &str) {
    let resp = client.audio(id, Some("bytes=0-99"), None).unwrap();
    assert_eq!(resp.bytes().unwrap().len(), 100);
    assert_eq!(client.catalog(None, None, 10).unwrap().rows.len(), 1);
}

#[test]
fn a_finished_media_response_releases_its_permit_and_an_open_one_holds_it() {
    let fx = fixture_with(5000, 0, &[8 * 1024 * 1024]);
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    let id = fx.published[0].0.clone();
    let a = fx.receiver.stream_client(&hid).unwrap();
    let b = fx.receiver.stream_client(&hid).unwrap();
    let c = fx.receiver.stream_client(&hid).unwrap();
    // Two responses that are not read to the end hold both permits: a third is refused.
    let ra = a.audio(&id, None, None).unwrap();
    let rb = b.audio(&id, None, None).unwrap();
    assert_eq!(
        c.audio(&id, None, None).map(|_| ()).unwrap_err(),
        LanError::Refused("too_many_streams".into())
    );
    // Finishing them (the connection ends with the response) gives the permits back, with no
    // other request needed.
    assert_eq!(ra.bytes().unwrap().len(), 8 * 1024 * 1024);
    assert_eq!(rb.bytes().unwrap().len(), 8 * 1024 * 1024);
    let mut ok = false;
    for _ in 0..40 {
        if c.audio(&id, Some("bytes=0-0"), None).is_ok() {
            ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ok, "permit not returned when the response finished");
    // The same holds for a short range followed by a catalog request on the same client.
    read_range_then_catalog(&a, &id);
    read_range_then_catalog(&b, &id);
    assert!(c.audio(&id, Some("bytes=0-0"), None).is_ok());
}

// ---------------------------------------------------------------------------------------------
// Round 2 (independent review)

/// Approves only when released; reports that it is waiting.
struct GatedApprover {
    waiting: std::sync::mpsc::Sender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<bool>>,
    /// Approvals that go through without waiting.
    auto: std::sync::atomic::AtomicUsize,
}

impl PairApprover for GatedApprover {
    fn approve(&self, _r: &flowy_lan::PairApproval) -> bool {
        let left = self.auto.load(Ordering::SeqCst);
        if left > 0 {
            self.auto.store(left - 1, Ordering::SeqCst);
            return true;
        }
        let _ = self.waiting.send(());
        self.release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(20))
            .unwrap_or(false)
    }
}

fn gated_fixture() -> (
    Fixture,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<bool>,
) {
    gated_fixture_with(0)
}

/// Started and already paired once; the next pairing waits for release.
fn gated_fixture_pre_paired() -> (
    Fixture,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<bool>,
) {
    let (fx, w, r) = gated_fixture_with(1);
    fx.start();
    fx.pair();
    (fx, w, r)
}

fn gated_fixture_with(
    auto: usize,
) -> (
    Fixture,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<bool>,
) {
    let (wtx, wrx) = std::sync::mpsc::channel();
    let (rtx, rrx) = std::sync::mpsc::channel();
    let fx = Fixture::with(
        HostConfig {
            allow_loopback: true,
            approve_timeout: Duration::from_secs(20),
            ..HostConfig::default()
        },
        Arc::new(GatedApprover {
            waiting: wtx,
            release: std::sync::Mutex::new(rrx),
            auto: std::sync::atomic::AtomicUsize::new(auto),
        }),
        &[10],
    );
    (fx, wrx, rtx)
}

#[test]
fn an_approval_that_lands_after_the_host_stopped_leaves_no_device() {
    let (fx, waiting, release) = gated_fixture();
    fx.start();
    let (_o, s) = fx.host.open_pairing().unwrap();
    let receiver = fx.receiver.clone();
    let t = std::thread::spawn(move || receiver.pair(&s, "Telefon"));
    waiting.recv_timeout(Duration::from_secs(10)).unwrap();
    // The owner turns sharing off while the dialog is open, then clicks "İzin ver".
    fx.host.stop().unwrap();
    release.send(true).unwrap();
    assert!(t.join().unwrap().is_err());
    std::thread::sleep(Duration::from_millis(300));
    assert!(fx.host.devices().unwrap().is_empty());
    assert!(fx.tokens.get(&fx.host_id()).unwrap().is_none());
    assert!(fx.recv_store.lan_hosts().unwrap().is_empty());
}

#[test]
fn a_pairing_the_client_gave_up_leaves_no_token_or_host_row() {
    let (fx, waiting, release) = gated_fixture();
    fx.start();
    let (_o, s) = fx.host.open_pairing().unwrap();
    let receiver = fx.receiver.clone();
    let cancel = flowy_lan::PairCancel::default();
    let c2 = cancel.clone();
    let t = std::thread::spawn(move || receiver.pair_cancellable(&s, "Telefon", &c2));
    waiting.recv_timeout(Duration::from_secs(10)).unwrap();
    // "Vazgeç", then the other side approves late.
    cancel.cancel();
    release.send(true).unwrap();
    assert_eq!(t.join().unwrap().unwrap_err(), LanError::Cancelled);
    assert!(fx.tokens.get(&fx.host_id()).unwrap().is_none());
    assert!(fx.recv_store.lan_hosts().unwrap().is_empty());
}

#[test]
fn the_receiver_refuses_public_and_loopback_hosts_before_any_request() {
    let fx = Fixture::new();
    fx.start();
    let (_o, s) = fx.host.open_pairing().unwrap();
    // Same receiver settings as the product (loopback not allowed).
    let strict = LanReceiver::new(
        Store::open_in_memory().unwrap(),
        Arc::new(MemoryTokenStore::default()),
        fx._dir.path().join("strict-offline"),
        ReceiverConfig::default(),
    );
    // The fixture host listens on 127.0.0.1.
    assert!(strict.pair(&s, "T").is_err());
    assert!(
        fx.host.devices().unwrap().is_empty(),
        "no request reached the host"
    );
    let public = s.replacen("127.0.0.1", "8.8.8.8", 1);
    assert!(strict.pair(&public, "T").is_err());
}

#[test]
fn a_host_answering_with_arbitrary_text_is_not_echoed() {
    use std::io::{Read, Write};
    // A fake "host" that answers every request with an error naming a secret.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let mut s = s;
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf);
            let body = r#"{"error":"Bearer SECRET-TOKEN-123"}"#;
            let _ = write!(
                s,
                "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    // Plain HTTP is not spoken by the client, so this checks the mapping through the unit
    // test in client.rs; here we only make sure the pinned-TLS client never reports the text.
    let fx = Fixture::new();
    let ep = Endpoint {
        address: LOCALHOST.into(),
        port,
        fingerprint: "00".repeat(32),
    };
    if let Ok(c) = LanClient::new(&ep, None)
        && let Err(e) = c.pair("12345678", "T")
    {
        assert!(!format!("{e:?} {e}").contains("SECRET"));
    }
    drop(fx);
}

#[test]
fn a_cancelled_queued_download_reserves_nothing_and_leaves_no_part() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let (tid, _) = fx.published[0].clone();
    // Removed while still queued: the flag is already set when the worker gets to it.
    let err = fx
        .receiver
        .download(&hid, &tid, &AtomicBool::new(true), &mut |_, _| {})
        .unwrap_err();
    assert_eq!(err, LanError::Cancelled);
    assert!(fx.recv_store.lan_offline_list(None).unwrap().is_empty());
    let left: Vec<_> = std::fs::read_dir(&fx.offline_dir)
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "stray files: {left:?}");
}

/// Rewrites published track `i` on the host (new size) and re-indexes it, so the catalog
/// carries a new revision.
fn change_published(fx: &Fixture, i: usize, size: usize) {
    let rel = format!("p{i}.mp3");
    let path = fx.pub_root.join(&rel);
    std::fs::write(&path, payload(size, 77)).unwrap();
    let mut rec = record(
        &fx.published[i].0,
        &fx.pub_root_id,
        &rel,
        size,
        &format!("Şarkı {i}"),
    );
    rec.mtime_ms = std::fs::metadata(&path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    rec.native_file_key = flowy_local::file_key(&std::fs::File::open(&path).unwrap());
    rec.tag_sig = format!("sig-new-{size}");
    fx.host_store.local_upsert_tracks(&[rec]).unwrap();
    fx.host.invalidate_catalog();
}

#[test]
fn a_newer_version_that_does_not_fit_keeps_the_old_copy() {
    let fx = Fixture::with(
        HostConfig {
            allow_loopback: true,
            revision_recheck: Duration::ZERO,
            ..HostConfig::default()
        },
        Arc::new(FixedApprover(true)),
        &[2 * 1024 * 1024, 2 * 1024 * 1024],
    );
    let receiver = Arc::new(LanReceiver::new(
        fx.recv_store.clone(),
        fx.tokens.clone(),
        &fx.offline_dir,
        ReceiverConfig {
            offline_quota: 5 * 1024 * 1024,
            allow_loopback: true,
            ..ReceiverConfig::default()
        },
    ));
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    receiver.refresh(&hid).unwrap();
    let (a, a_bytes) = fx.published[0].clone();
    let (b, _) = fx.published[1].clone();
    let path = receiver
        .download(&hid, &a, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap();
    receiver
        .download(&hid, &b, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap();
    // Track a becomes 4 MiB: 2 (b) + 4 > 5 MiB.
    change_published(&fx, 0, 4 * 1024 * 1024);
    receiver.refresh(&hid).unwrap();
    let err = receiver
        .download(&hid, &a, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap_err();
    assert!(matches!(err, LanError::Other(_)), "{err:?}");
    // The old copy and its row are intact.
    assert_eq!(std::fs::read(&path).unwrap(), a_bytes);
    let row = fx.recv_store.lan_offline_get(&hid, &a).unwrap().unwrap();
    assert_eq!(row.expected_len, 2 * 1024 * 1024);
    assert_eq!(row.state, "complete");
}

#[test]
fn a_newer_version_that_fits_replaces_the_old_copy() {
    let fx = Fixture::new();
    fx.start();
    fx.pair();
    let hid = fx.host_id();
    fx.receiver.refresh(&hid).unwrap();
    let (a, _) = fx.published[0].clone();
    let old = fx
        .receiver
        .download(&hid, &a, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap();
    change_published(&fx, 0, 1500);
    fx.receiver.refresh(&hid).unwrap();
    let new = fx
        .receiver
        .download(&hid, &a, &AtomicBool::new(false), &mut |_, _| {})
        .unwrap();
    assert_ne!(old, new);
    assert!(
        !old.exists(),
        "the old copy goes once the new one is reserved"
    );
    assert_eq!(std::fs::read(&new).unwrap(), payload(1500, 77));
}

#[test]
fn cancelling_a_re_pairing_keeps_the_existing_connection() {
    let (fx, waiting, release) = gated_fixture_pre_paired();
    let hid = fx.host_id();
    let before = fx.tokens.get(&hid).unwrap().unwrap();
    // A second pairing with the same host is started and given up before it is approved. (It
    // announces another phone identity, so it replaces nobody: an approved pairing that DOES
    // announce a held identity revokes that device, see the replacement tests.)
    fx.recv_store
        .set("lan.client_secret", &"ab".repeat(32))
        .unwrap();
    let (_o, s) = fx.host.open_pairing().unwrap();
    let receiver = fx.receiver.clone();
    let cancel = flowy_lan::PairCancel::default();
    let c2 = cancel.clone();
    let t = std::thread::spawn(move || receiver.pair_cancellable(&s, "Telefon", &c2));
    waiting.recv_timeout(Duration::from_secs(10)).unwrap();
    cancel.cancel();
    release.send(true).unwrap();
    assert_eq!(t.join().unwrap().unwrap_err(), LanError::Cancelled);
    assert_eq!(fx.tokens.get(&hid).unwrap().unwrap(), before);
    assert_eq!(fx.recv_store.lan_hosts().unwrap().len(), 1);
    assert!(
        fx.receiver.refresh(&hid).is_ok(),
        "the old token still works"
    );
}

// ---------------------------------------------------------------------------------------------
// S1: live events, presence, remote control, rediscovery

mod live {
    use super::*;
    use flowy_lan::discovery::Discovery;
    use flowy_lan::wire::{
        CmdOutcome, EventsResponse, HandoffPayload, HandoffRequestOut, HandoffTrack, LanRemoteOp,
        LiveEvent, PresenceReport, PresenceTrack, RemoteRequestOut,
    };
    use flowy_lan::{CoreCheck, RemoteExec, RemoteHandler, execute_at_core};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, AtomicUsize};
    use std::sync::mpsc;

    /// A stand-in for the application's player thread: it judges every command at its own
    /// pace, with its own playback generation, exactly where the real core does.
    struct SimCore {
        tx: Mutex<mpsc::Sender<CoreCheck>>,
        executed: Arc<AtomicUsize>,
        delay_ms: Arc<AtomicU64>,
        gen_now: Arc<AtomicU64>,
        requesters: Arc<Mutex<Vec<String>>>,
        handoffs: Mutex<Vec<HandoffPayload>>,
    }

    impl SimCore {
        fn new() -> Arc<Self> {
            let (tx, rx) = mpsc::channel::<CoreCheck>();
            let core = Arc::new(Self {
                tx: Mutex::new(tx),
                executed: Arc::default(),
                delay_ms: Arc::default(),
                gen_now: Arc::new(AtomicU64::new(1)),
                requesters: Arc::default(),
                handoffs: Mutex::default(),
            });
            let (ex, dl, g, rq) = (
                core.executed.clone(),
                core.delay_ms.clone(),
                core.gen_now.clone(),
                core.requesters.clone(),
            );
            std::thread::spawn(move || {
                for check in rx {
                    std::thread::sleep(Duration::from_millis(dl.load(Ordering::SeqCst)));
                    rq.lock().unwrap().push(check.requester().to_string());
                    if check.run(g.load(Ordering::SeqCst)) {
                        ex.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
            core
        }

        fn executed(&self) -> usize {
            self.executed.load(Ordering::SeqCst)
        }
    }

    impl RemoteHandler for SimCore {
        fn execute(&self, exec: RemoteExec) -> CmdOutcome {
            execute_at_core(exec, Duration::from_secs(3), |c| {
                self.tx.lock().unwrap().send(c).is_ok()
            })
        }

        /// The handoff runs through the same execution point; what was applied is recorded.
        fn handoff(&self, exec: RemoteExec, payload: HandoffPayload) -> CmdOutcome {
            let out = execute_at_core(exec, Duration::from_secs(3), |c| {
                self.tx.lock().unwrap().send(c).is_ok()
            });
            if out == CmdOutcome::Applied {
                self.handoffs.lock().unwrap().push(payload);
            }
            out
        }
    }

    struct Live {
        fx: Fixture,
        core: Arc<SimCore>,
        client: LanClient,
        device: String,
    }

    fn live() -> Live {
        let fx = Fixture::new();
        fx.start();
        let rec = fx.pair();
        let core = SimCore::new();
        fx.host.set_remote_handler(core.clone());
        let client = fx.receiver.client(&rec.host_id).unwrap();
        Live {
            device: rec.device_id.clone(),
            fx,
            core,
            client,
        }
    }

    fn session() -> String {
        uuid()
    }

    fn remote(
        client: &LanClient,
        session: &str,
        n: u64,
        ttl: u64,
        expect_gen: Option<u64>,
        op: LanRemoteOp,
    ) -> Result<CmdOutcome, LanError> {
        client
            .post_remote(&RemoteRequestOut {
                session: session.into(),
                n,
                expires_in_ms: ttl,
                target: "host".into(),
                expect_gen,
                op,
            })
            .map(|r| r.outcome)
    }

    fn post_raw(client: &LanClient, path: &str, body: &str) -> u16 {
        client
            .raw(
                "POST",
                path,
                &[("Content-Type", "application/json")],
                body.as_bytes().to_vec(),
                true,
            )
            .unwrap()
            .0
    }

    fn playing(title: &str) -> PresenceReport {
        PresenceReport {
            private: false,
            track: Some(PresenceTrack {
                provider: "ytmusic".into(),
                id: "ytvideo0001".into(),
                title: title.into(),
                artist: "Sanatçı".into(),
            }),
            position_ms: 12_000,
            duration_ms: Some(200_000),
            playing: true,
            playback_gen: 3,
            volume_pct: 80,
            shuffle: false,
            repeat: "off".into(),
            accepting_control: true,
            sent_at_ms: 1,
        }
    }

    fn only_hint_or_keepalive(r: &EventsResponse) -> bool {
        r.events
            .iter()
            .all(|e| matches!(e, LiveEvent::CatalogHint { .. } | LiveEvent::Keepalive))
    }

    #[test]
    fn hello_reports_permissions_and_old_paths_still_work() {
        let l = live();
        let h = l.client.hello().unwrap();
        assert_eq!(h.proto, 2);
        assert_eq!(h.host_id, l.fx.host_id());
        assert!(h.perms.control && !h.perms.edits);
        // v1 is untouched.
        assert!(l.client.catalog(None, None, 10).is_ok());
        l.fx.host.set_device_control(&l.device, false).unwrap();
        assert!(!l.client.hello().unwrap().perms.control);
    }

    #[test]
    fn control_off_refuses_presence_and_remote_and_filters_events() {
        let l = live();
        // The queue exists before anything is pushed.
        l.client.poll_events(0, 1).unwrap();
        l.fx.host.set_device_control(&l.device, false).unwrap();
        assert_eq!(
            l.client.post_presence(&playing("x")),
            Err(LanError::Refused("control_off".into()))
        );
        assert_eq!(
            remote(&l.client, &session(), 1, 5000, None, LanRemoteOp::Next),
            Err(LanError::Refused("control_off".into()))
        );
        assert_eq!(post_raw(&l.client, "/v2/presence", "{}"), 403);
        l.fx.host.publish_host_presence(playing("Gizli çalan"));
        l.fx.host.notify_catalog_changed();
        let r = l.client.poll_events(0, 1).unwrap();
        assert!(only_hint_or_keepalive(&r), "{r:?}");
        assert_eq!(l.core.executed(), 0);
        // Back on: the same device now sees the player and may post.
        l.fx.host.set_device_control(&l.device, true).unwrap();
        l.client.post_presence(&playing("y")).unwrap();
        let r = l.client.poll_events(0, 1).unwrap();
        assert!(
            r.events
                .iter()
                .any(|e| matches!(e, LiveEvent::Player { .. }))
                || r.resync
        );
    }

    #[test]
    fn a_revoke_or_control_off_while_a_command_is_in_flight_executes_nothing() {
        for revoke in [true, false] {
            let l = live();
            l.core.delay_ms.store(500, Ordering::SeqCst);
            let (c, s) = (l.client.clone(), session());
            let t = std::thread::spawn(move || remote(&c, &s, 1, 8000, None, LanRemoteOp::Next));
            std::thread::sleep(Duration::from_millis(150));
            if revoke {
                assert!(l.fx.host.revoke_device(&l.device).unwrap());
            } else {
                l.fx.host.set_device_control(&l.device, false).unwrap();
            }
            let out = t.join().unwrap();
            assert_eq!(out, Ok(CmdOutcome::Denied), "revoke={revoke}");
            std::thread::sleep(Duration::from_millis(700));
            assert_eq!(l.core.executed(), 0, "revoke={revoke}");
            // Afterwards the door stays shut.
            assert!(remote(&l.client, &session(), 1, 5000, None, LanRemoteOp::Next).is_err());
        }
    }

    /// M6: control switched off and on again while a command waits is a new grant: the request
    /// accepted under the old one is refused at its execution point.
    #[test]
    fn a_control_toggled_off_and_on_while_a_command_is_in_flight_executes_nothing() {
        let l = live();
        l.core.delay_ms.store(600, Ordering::SeqCst);
        let (c, s) = (l.client.clone(), session());
        let t = std::thread::spawn(move || remote(&c, &s, 1, 8000, None, LanRemoteOp::Next));
        std::thread::sleep(Duration::from_millis(150));
        l.fx.host.set_device_control(&l.device, false).unwrap();
        l.fx.host.set_device_control(&l.device, true).unwrap();
        assert_eq!(t.join().unwrap(), Ok(CmdOutcome::Denied));
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(l.core.executed(), 0);
        // A request made after the new grant works.
        l.core.delay_ms.store(0, Ordering::SeqCst);
        assert_eq!(
            remote(&l.client, &session(), 1, 5000, None, LanRemoteOp::Next),
            Ok(CmdOutcome::Applied)
        );
    }

    #[test]
    fn a_revoke_closes_an_open_long_poll_at_once() {
        let l = live();
        let c = l.client.clone();
        let t = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            (c.poll_events(0, 20), start.elapsed())
        });
        std::thread::sleep(Duration::from_millis(300));
        l.fx.host.revoke_device(&l.device).unwrap();
        let (res, took) = t.join().unwrap();
        assert!(took < Duration::from_secs(5), "{took:?}");
        // The poll was cut by the revoke: refused or an empty answer, never news.
        if let Ok(r) = res {
            assert!(only_hint_or_keepalive(&r));
        }
    }

    #[test]
    fn the_requester_is_the_authenticated_device_and_bad_bodies_are_refused() {
        let l = live();
        // The command budget counts every request, bad ones too (it is taken before the body is
        // read), so the burst is paced under it.
        let paced = |c: &LanClient, path: &str, b: &str| {
            std::thread::sleep(Duration::from_millis(120));
            post_raw(c, path, b)
        };
        let s = session();
        let body = |extra: &str, op: &str| {
            format!(
                r#"{{"session":"{s}","n":{n},"target":"host","op":{op}{extra}}}"#,
                n = 1 + l.core.executed() as u64 + COUNTER.fetch_add(1, Ordering::SeqCst),
            )
        };
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        // A spoofed requester field is accepted and thrown away.
        let ok = body(r#","requester":"somebody-else""#, r#"{"kind":"next"}"#);
        assert_eq!(paced(&l.client, "/v2/remote", &ok), 200);
        assert_eq!(l.core.requesters.lock().unwrap().last(), Some(&l.device));
        // Unknown op, unknown envelope field, extra field on every op shape, missing field,
        // out-of-range values: all 400.
        for bad in [
            body("", r#"{"kind":"launch_missiles"}"#),
            body(r#","admin":true"#, r#"{"kind":"next"}"#),
            body("", r#"{"kind":"next","ms":1}"#),
            body("", r#"{"kind":"play","x":1}"#),
            body("", r#"{"kind":"pause","x":1}"#),
            body("", r#"{"kind":"toggle_play","x":1}"#),
            body("", r#"{"kind":"prev","x":1}"#),
            body("", r#"{"kind":"seek"}"#),
            body("", r#"{"kind":"seek","ms":1,"x":1}"#),
            body("", r#"{"kind":"seek","ms":99999999999}"#),
            body("", r#"{"kind":"set_volume","percent":101}"#),
            body("", r#"{"kind":"set_volume","percent":50,"x":1}"#),
            body("", r#"{"kind":"set_shuffle"}"#),
            body("", r#"{"kind":"set_repeat","mode":"sometimes"}"#),
            body("", r#"{"kind":"set_repeat","mode":"all","x":1}"#),
            body("", r#""next""#),
            body("", r#"{"kind":"next"}"#).replace(&s, "not-a-uuid"),
            body("", r#"{"kind":"next"}"#).replace("\"host\"", "\"other-device\""),
        ] {
            assert_eq!(paced(&l.client, "/v2/remote", &bad), 400, "{bad}");
        }
        // Every accepted op shape.
        for op in [
            r#"{"kind":"play"}"#,
            r#"{"kind":"pause"}"#,
            r#"{"kind":"toggle_play"}"#,
            r#"{"kind":"prev"}"#,
            r#"{"kind":"seek","ms":5000}"#,
            r#"{"kind":"set_volume","percent":100}"#,
            r#"{"kind":"set_shuffle","on":true}"#,
            r#"{"kind":"set_repeat","mode":"one"}"#,
        ] {
            assert_eq!(paced(&l.client, "/v2/remote", &body("", op)), 200, "{op}");
        }
        assert_eq!(paced(&l.client, "/v2/remote", "not json"), 400);
    }

    #[test]
    fn replays_out_of_order_stale_and_expired_commands() {
        let l = live();
        let s = session();
        assert_eq!(
            remote(&l.client, &s, 2, 5000, None, LanRemoteOp::Next),
            Ok(CmdOutcome::Applied)
        );
        assert_eq!(l.core.executed(), 1);
        // The same n again: the recorded answer, no second execution.
        assert_eq!(
            remote(&l.client, &s, 2, 5000, None, LanRemoteOp::Next),
            Ok(CmdOutcome::Applied)
        );
        // An older n arriving late never runs.
        assert_eq!(
            remote(&l.client, &s, 1, 5000, None, LanRemoteOp::Prev),
            Ok(CmdOutcome::Stale)
        );
        assert_eq!(l.core.executed(), 1);
        // The sender saw another track.
        assert_eq!(
            remote(&l.client, &s, 3, 5000, Some(99), LanRemoteOp::Next),
            Ok(CmdOutcome::Stale)
        );
        assert_eq!(
            remote(&l.client, &s, 4, 5000, Some(1), LanRemoteOp::Next),
            Ok(CmdOutcome::Applied)
        );
        // The player is slow and the deadline passes before it judges the command.
        l.core.delay_ms.store(300, Ordering::SeqCst);
        let before = l.core.executed();
        assert_eq!(
            remote(&l.client, &s, 5, 20, None, LanRemoteOp::Next),
            Ok(CmdOutcome::Expired)
        );
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(l.core.executed(), before);
    }

    #[test]
    fn private_presence_leaks_no_track_information() {
        let l = live();
        let mut p = playing("Gizli şarkı");
        p.private = true;
        l.client.post_presence(&p).unwrap();
        let stored = l.fx.host.device_presence(&l.device).unwrap().report;
        assert!(stored.private && stored.track.is_none());
        assert_eq!(stored.position_ms, 0);
        assert!(!stored.playing && stored.duration_ms.is_none());
        // The host's own report is stripped the same way before it is relayed.
        l.client.poll_events(0, 1).unwrap();
        l.fx.host.publish_host_presence(p);
        let r = l.client.poll_events(0, 1).unwrap();
        let text = serde_json::to_string(&r).unwrap();
        assert!(
            !text.contains("Gizli şarkı") && !text.contains("ytvideo0001"),
            "{text}"
        );
        assert!(text.contains("\"private\":true"));
        // Text from a device is cleaned and bounded; a foreign provider loses its track.
        let mut q = playing(&format!("A\u{7}{}", "b".repeat(2000)));
        q.track.as_mut().unwrap().id = "../etc".into();
        l.client.post_presence(&q).unwrap();
        assert!(
            l.fx.host
                .device_presence(&l.device)
                .unwrap()
                .report
                .track
                .is_none()
        );
        let mut q = playing(&format!("A\u{7}{}", "b".repeat(2000)));
        q.volume_pct = 9999;
        l.client.post_presence(&q).unwrap();
        let rep = l.fx.host.device_presence(&l.device).unwrap().report;
        let t = rep.track.unwrap();
        assert!(t.title.chars().count() <= 512 && !t.title.contains('\u{7}'));
        assert_eq!(rep.volume_pct, 200);
    }

    #[test]
    fn oversized_and_malformed_bodies_are_refused() {
        let l = live();
        let big = format!(r#"{{"private":false,"x":"{}"}}"#, "a".repeat(40 * 1024));
        assert_eq!(post_raw(&l.client, "/v2/presence", &big), 413);
        let big = format!(r#"{{"session":"{}"}}"#, "a".repeat(20 * 1024));
        assert_eq!(post_raw(&l.client, "/v2/remote", &big), 413);
        assert_eq!(
            post_raw(&l.client, "/v2/presence", r#"{"surprise":1}"#),
            400
        );
        // Wrong method.
        let (st, _) = l
            .client
            .raw("GET", "/v2/remote", &[], vec![], true)
            .unwrap();
        assert_eq!(st, 405);
        // No token, no answer.
        let (st, _) = l
            .client
            .raw("GET", "/v2/events", &[], vec![], false)
            .unwrap();
        assert_eq!(st, 401);
    }

    #[test]
    fn a_library_write_reaches_the_device_as_a_catalog_hint_without_any_notify() {
        let fx = Fixture::new();
        fx.host_store.lan_set_publish_likes(true).unwrap();
        fx.start();
        let rec = fx.pair();
        let client = fx.receiver.client(&rec.host_id).unwrap();
        let first = client.poll_events(0, 1).unwrap();
        let since = first.seq;
        let c = client.clone();
        let t = std::thread::spawn(move || {
            let at = std::time::Instant::now();
            loop {
                let r = c.poll_events(since, 5).unwrap();
                if r.events
                    .iter()
                    .any(|e| matches!(e, LiveEvent::CatalogHint { .. }))
                {
                    return at.elapsed();
                }
                if at.elapsed() > Duration::from_secs(12) {
                    return at.elapsed();
                }
            }
        });
        std::thread::sleep(Duration::from_millis(400));
        // A store-only write: no host call, no event, like the MCP or an import would do.
        let rev = fx.host.catalog_revision().unwrap();
        fx.host_store.like(&yt_track("ytvideo0009")).unwrap();
        let took = t.join().unwrap();
        assert!(took < Duration::from_secs(4), "{took:?}");
        assert!(fx.host.catalog_revision().unwrap() > rev);
    }

    #[test]
    fn a_since_the_host_does_not_know_gets_an_explicit_resync() {
        let l = live();
        l.fx.host.publish_host_presence(playing("Şimdi"));
        let r = l.client.poll_events(987_654, 1).unwrap();
        assert!(r.resync);
        assert!(
            r.events
                .iter()
                .any(|e| matches!(e, LiveEvent::CatalogHint { .. }))
        );
    }

    #[test]
    fn long_polls_are_capped_and_leave_room_for_media_and_catalog() {
        let fx = Fixture::new();
        fx.start();
        fx.pair();
        let mut clients = vec![fx.receiver.client(&fx.host_id()).unwrap()];
        for _ in 0..5 {
            let rx = Arc::new(LanReceiver::new(
                Store::open_in_memory().unwrap(),
                Arc::new(MemoryTokenStore::default()),
                fx._dir.path().join(uuid()),
                ReceiverConfig {
                    allow_loopback: true,
                    ..ReceiverConfig::default()
                },
            ));
            let (_o, s) = fx.host.open_pairing().unwrap();
            let rec = rx.pair(&s, "Başka").unwrap();
            clients.push(rx.client(&rec.host_id).unwrap());
        }
        let mut threads = Vec::new();
        for c in clients.iter().take(4) {
            let c = c.clone();
            threads.push(std::thread::spawn(move || c.poll_events(0, 3)));
        }
        std::thread::sleep(Duration::from_millis(700));
        // The fifth long poll finds no slot.
        assert_eq!(
            clients[4].poll_events(0, 1),
            Err(LanError::Refused("busy".into()))
        );
        // Media and catalog requests still get through while four polls are open.
        assert!(clients[5].catalog(None, None, 10).is_ok());
        let id = fx.published[0].0.clone();
        assert!(clients[5].head_audio(&id).is_ok());
        for t in threads {
            assert!(t.join().unwrap().is_ok());
        }
    }

    /// C1/F1/F3 (host side): a control flip kills the commands queued under the old epoch even
    /// when the permission looks the same again, and the device is told the new epoch.
    #[test]
    fn a_command_queued_before_a_control_flip_never_reaches_the_device() {
        let l = live();
        let first = l.client.poll_events(0, 1).unwrap();
        assert!(first.control);
        l.fx.host
            .send_command(&l.device, LanRemoteOp::Next, None)
            .unwrap();
        // Off and on again: same permission as before, a different epoch.
        l.fx.host.set_device_control(&l.device, false).unwrap();
        l.fx.host.set_device_control(&l.device, true).unwrap();
        let after = l.client.poll_events(first.seq, 1).unwrap();
        assert!(
            after
                .events
                .iter()
                .all(|e| !matches!(e, LiveEvent::Command { .. })),
            "{:?}",
            after.events
        );
        assert!(after.control);
        assert_ne!(after.perm_epoch, first.perm_epoch);
        assert_eq!(
            l.client.hello().unwrap().perms.epoch,
            after.perm_epoch,
            "hello and events agree on the epoch"
        );
        // A command queued now carries the new epoch.
        l.fx.host
            .send_command(&l.device, LanRemoteOp::Next, None)
            .unwrap();
        let again = l.client.poll_events(after.seq, 1).unwrap();
        match again.events.as_slice() {
            [LiveEvent::Command { perm_epoch, .. }] => assert_eq!(*perm_epoch, after.perm_epoch),
            other => panic!("{other:?}"),
        }
    }

    /// C2/F1: a permission change wakes the open poll at once and the answer says what the
    /// device may do now (the phone refreshes its cached permission from it).
    #[test]
    fn a_control_change_closes_the_open_poll_and_tells_the_device() {
        let l = live();
        let first = l.client.poll_events(0, 1).unwrap();
        assert!(first.control);
        let mut since = first.seq;
        let mut epoch = first.perm_epoch;
        for allow in [false, true] {
            let c = l.client.clone();
            let s = since;
            let t = std::thread::spawn(move || {
                let start = std::time::Instant::now();
                (c.poll_events(s, 20), start.elapsed())
            });
            std::thread::sleep(Duration::from_millis(300));
            l.fx.host.set_device_control(&l.device, allow).unwrap();
            let (res, took) = t.join().unwrap();
            assert!(took < Duration::from_secs(5), "{took:?}");
            let r = res.unwrap();
            assert_eq!(r.control, allow);
            assert_ne!(r.perm_epoch, epoch);
            assert!(
                r.events
                    .iter()
                    .all(|e| !matches!(e, LiveEvent::Command { .. }))
            );
            since = r.seq;
            epoch = r.perm_epoch;
        }
    }

    /// F2: a device holds one poll slot however many polls it opens: each newer poll wakes and
    /// replaces the older one, and none of them is refused as busy.
    #[test]
    fn one_device_holds_one_poll_slot_and_a_newer_poll_replaces_the_older() {
        let l = live();
        let first = l.client.poll_events(0, 1).unwrap();
        let mut threads = Vec::new();
        for _ in 0..6 {
            let c = l.client.clone();
            let since = first.seq;
            threads.push(std::thread::spawn(move || {
                let start = std::time::Instant::now();
                (c.poll_events(since, 20), start.elapsed())
            }));
            std::thread::sleep(Duration::from_millis(150));
        }
        let last = threads.pop().unwrap();
        for t in threads {
            let (res, took) = t.join().unwrap();
            assert!(res.is_ok(), "{res:?}");
            assert!(took < Duration::from_secs(5), "{took:?}");
        }
        // The newest poll is the one still waiting; a permission change ends it.
        l.fx.host.set_device_control(&l.device, false).unwrap();
        let (res, took) = last.join().unwrap();
        assert!(res.is_ok(), "{res:?}");
        assert!(took < Duration::from_secs(5), "{took:?}");
    }

    /// F5: the budget (and the sender's reader slots) are taken before a body is read, so bad
    /// bodies cost the budget like good ones.
    #[test]
    fn the_budget_is_taken_before_a_body_is_read() {
        let l = live();
        let mut limited = 0;
        for _ in 0..40 {
            match post_raw(&l.client, "/v2/remote", "garbage") {
                429 => limited += 1,
                other => assert_eq!(other, 400),
            }
        }
        assert!(limited >= 5, "limited={limited}");
    }

    /// F1 (High): a permission change that lands after the events answer was made, before its
    /// first byte, cuts that body (it is a guarded body, not a plain one).
    #[test]
    fn a_control_off_after_the_events_answer_was_made_cuts_its_body() {
        for revoke in [false, true] {
            let fx = fixture_with(5000, 600, &[1000]);
            fx.start();
            let rec = fx.pair();
            let client = fx.receiver.client(&rec.host_id).unwrap();
            // An unknown `since` is answered at once (a resync) and then held back.
            let c = client.clone();
            let worker = std::thread::spawn(move || c.poll_events(u64::MAX, 1));
            std::thread::sleep(Duration::from_millis(250));
            if revoke {
                fx.host.revoke_device(&rec.device_id).unwrap();
            } else {
                fx.host.set_device_control(&rec.device_id, false).unwrap();
            }
            assert!(worker.join().unwrap().is_err(), "revoke={revoke}");
        }
    }

    /// F1: with control off neither a woken poll nor a resync snapshot shows what the host plays.
    #[test]
    fn control_off_hides_the_hosts_player_in_a_woken_poll_and_in_a_snapshot() {
        let l = live();
        l.fx.host.publish_host_presence(playing("Gizli şarkı"));
        let has_player = |r: &EventsResponse| {
            r.events
                .iter()
                .any(|e| matches!(e, LiveEvent::Player { .. }))
        };
        let snap = l.client.poll_events(u64::MAX, 1).unwrap();
        assert!(snap.resync && has_player(&snap));
        let c = l.client.clone();
        let since = snap.seq;
        let t = std::thread::spawn(move || c.poll_events(since, 20));
        std::thread::sleep(Duration::from_millis(300));
        l.fx.host.set_device_control(&l.device, false).unwrap();
        let woken = t.join().unwrap().unwrap();
        assert!(!woken.control && !has_player(&woken), "{:?}", woken.events);
        let snap = l.client.poll_events(u64::MAX, 1).unwrap();
        assert!(snap.resync && !snap.control && !has_player(&snap));
    }

    /// C1/C2: a permission change while no poll was open is noticed by the next poll at once,
    /// through the epoch the device says it last heard of.
    #[test]
    fn a_change_while_no_poll_was_open_answers_the_next_poll_at_once() {
        let l = live();
        let first = l.client.poll_events(0, 1).unwrap();
        l.fx.host.set_device_control(&l.device, false).unwrap();
        let t = std::time::Instant::now();
        let r = l
            .client
            .poll_events_known(first.seq, 20, Some(first.perm_epoch))
            .unwrap();
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        assert!(!r.control && r.perm_epoch != first.perm_epoch);
        // Knowing the current epoch, the poll waits as usual.
        let t = std::time::Instant::now();
        let r2 = l
            .client
            .poll_events_known(r.seq, 1, Some(r.perm_epoch))
            .unwrap();
        assert!(t.elapsed() >= Duration::from_millis(800));
        assert_eq!(r2.perm_epoch, r.perm_epoch);
    }

    struct NoControlApprover;

    impl PairApprover for NoControlApprover {
        fn approve(&self, _r: &flowy_lan::PairApproval) -> bool {
            true
        }
        fn decide(&self, _r: &flowy_lan::PairApproval) -> flowy_lan::PairDecision {
            flowy_lan::PairDecision {
                approved: true,
                allow_control: false,
                allow_edit: false,
            }
        }
    }

    /// F8: the owner's choice in the approval dialog is the device's control permission from its
    /// first moment on.
    #[test]
    fn the_owner_can_pair_a_device_without_the_control_permission() {
        let fx = Fixture::with(
            HostConfig {
                allow_loopback: true,
                revision_recheck: Duration::ZERO,
                ..HostConfig::default()
            },
            Arc::new(NoControlApprover),
            &[1000],
        );
        fx.start();
        let rec = fx.pair();
        let client = fx.receiver.client(&rec.host_id).unwrap();
        assert!(!client.hello().unwrap().perms.control);
        assert!(!fx.host.devices().unwrap()[0].allow_control);
        assert_eq!(
            fx.host
                .send_command(&rec.device_id, LanRemoteOp::Next, None),
            Err(flowy_lan::SendError::Denied)
        );
    }

    #[test]
    fn the_host_can_queue_commands_for_a_connected_device_only() {
        let l = live();
        // Nobody polls yet.
        assert_eq!(
            l.fx.host.send_command(&l.device, LanRemoteOp::Next, None),
            Err(flowy_lan::SendError::Offline)
        );
        l.client.poll_events(0, 1).unwrap();
        l.fx.host
            .send_command(&l.device, LanRemoteOp::SetVolume { percent: 40 }, Some(2))
            .unwrap();
        let r = l.client.poll_events(0, 1).unwrap();
        assert!(r.events.iter().any(|e| matches!(
            e,
            LiveEvent::Command {
                op: LanRemoteOp::SetVolume { percent: 40 },
                expect_gen: Some(2),
                ..
            }
        )));
        // The queue is bounded.
        let mut busy = false;
        for _ in 0..40 {
            if l.fx.host.send_command(&l.device, LanRemoteOp::Next, None)
                == Err(flowy_lan::SendError::Busy)
            {
                busy = true;
            }
        }
        assert!(busy);
        // Control off: nothing more can be sent, and what was queued is gone.
        l.fx.host.set_device_control(&l.device, false).unwrap();
        assert_eq!(
            l.fx.host.send_command(&l.device, LanRemoteOp::Next, None),
            Err(flowy_lan::SendError::Denied)
        );
        let r = l.client.poll_events(r.seq, 1).unwrap();
        assert!(only_hint_or_keepalive(&r));
    }

    // ----- handoff ("Bu cihazda devam et") -----

    fn handoff_payload() -> HandoffPayload {
        let t = |id: &str, title: &str| HandoffTrack {
            provider: "ytmusic".into(),
            id: id.into(),
            title: title.into(),
            artist: "Sanatçı".into(),
            duration_ms: Some(200_000),
        };
        HandoffPayload {
            tracks: vec![
                t("ytvideo0001", "Şu an"),
                t("ytvideo0002", "Sonraki"),
                t("ytvideo0003", "En son"),
            ],
            index: 0,
            position_ms: 61_500,
            playing: true,
            repeat: "all".into(),
        }
    }

    fn handoff(
        client: &LanClient,
        session: &str,
        n: u64,
        payload: HandoffPayload,
    ) -> Result<CmdOutcome, LanError> {
        client
            .post_handoff(&HandoffRequestOut {
                session: session.into(),
                n,
                expires_in_ms: 5_000,
                target: "host".into(),
                payload,
            })
            .map(|r| r.outcome)
    }

    #[test]
    fn a_device_hands_its_queue_and_position_to_the_host() {
        let l = live();
        let h = l.client.hello().unwrap();
        assert!(h.caps.iter().any(|c| c == "handoff_v1"));
        let sent = handoff_payload();
        assert_eq!(
            handoff(&l.client, &session(), 1, sent.clone()),
            Ok(CmdOutcome::Applied)
        );
        let got = l.core.handoffs.lock().unwrap().clone();
        // Queue order, current track, position, playing and repeat arrive unchanged.
        assert_eq!(got, vec![sent]);
        assert_eq!(l.core.requesters.lock().unwrap().last(), Some(&l.device));
    }

    #[test]
    fn a_handoff_from_an_unpaired_revoked_or_control_off_device_is_refused() {
        // Unpaired: no token at all.
        let l = live();
        let s = session();
        let body = serde_json::json!({
            "session": s, "n": 1, "target": "host", "payload": handoff_payload()
        })
        .to_string();
        let status = l
            .client
            .raw(
                "POST",
                "/v2/handoff",
                &[("Content-Type", "application/json")],
                body.into_bytes(),
                false,
            )
            .unwrap()
            .0;
        assert_eq!(status, 401);
        // Control off.
        l.fx.host.set_device_control(&l.device, false).unwrap();
        assert_eq!(
            handoff(&l.client, &session(), 1, handoff_payload()),
            Err(LanError::Refused("control_off".into()))
        );
        l.fx.host.set_device_control(&l.device, true).unwrap();
        // Revoked.
        assert!(l.fx.host.revoke_device(&l.device).unwrap());
        assert_eq!(
            handoff(&l.client, &session(), 1, handoff_payload()),
            Err(LanError::Unauthorized)
        );
        assert!(l.core.handoffs.lock().unwrap().is_empty());
        assert_eq!(l.core.executed(), 0);
    }

    #[test]
    fn a_revoke_while_a_handoff_is_in_flight_applies_nothing() {
        for revoke in [true, false] {
            let l = live();
            l.core.delay_ms.store(500, Ordering::SeqCst);
            let (c, s) = (l.client.clone(), session());
            let t = std::thread::spawn(move || handoff(&c, &s, 1, handoff_payload()));
            std::thread::sleep(Duration::from_millis(150));
            if revoke {
                assert!(l.fx.host.revoke_device(&l.device).unwrap());
            } else {
                l.fx.host.set_device_control(&l.device, false).unwrap();
            }
            assert_eq!(t.join().unwrap(), Ok(CmdOutcome::Denied), "revoke={revoke}");
            std::thread::sleep(Duration::from_millis(700));
            assert!(
                l.core.handoffs.lock().unwrap().is_empty(),
                "revoke={revoke}"
            );
        }
    }

    #[test]
    fn malformed_or_oversized_handoffs_are_refused_before_the_core() {
        let l = live();
        let paced = |b: String| {
            std::thread::sleep(Duration::from_millis(120));
            post_raw(&l.client, "/v2/handoff", &b)
        };
        let envelope = |payload: serde_json::Value| {
            serde_json::json!({
                "session": session(), "n": 1, "target": "host", "payload": payload
            })
            .to_string()
        };
        let good = serde_json::to_value(handoff_payload()).unwrap();
        let mut bad_id = good.clone();
        bad_id["tracks"][1]["id"] = serde_json::json!("../../etc/passwd");
        let mut bad_provider = good.clone();
        bad_provider["tracks"][0]["provider"] = serde_json::json!("file");
        let mut extra = good.clone();
        extra["tracks"][0]["url"] = serde_json::json!("https://evil.example/a.mp3");
        let mut index = good.clone();
        index["index"] = serde_json::json!(3);
        let mut empty = good.clone();
        empty["tracks"] = serde_json::json!([]);
        for bad in [bad_id, bad_provider, extra, index, empty] {
            assert_eq!(paced(envelope(bad.clone())), 400, "{bad}");
        }
        // Another target than the host.
        let other = envelope(good.clone()).replace("\"host\"", "\"other-device\"");
        assert_eq!(paced(other), 400);
        // Over the body limit: refused while reading.
        let mut big = good.clone();
        big["tracks"][0]["title"] = serde_json::json!("x".repeat(40_000));
        assert_eq!(paced(envelope(big)), 413);
        // An oversized but well-formed queue is refused by the client before it is sent.
        let mut huge = handoff_payload();
        huge.tracks = (0..400).map(|_| huge.tracks[0].clone()).collect();
        assert!(handoff(&l.client, &session(), 9, huge).is_err());
        assert!(l.core.handoffs.lock().unwrap().is_empty());
    }

    #[test]
    fn the_host_hands_off_only_to_a_capable_connected_permitted_device() {
        let l = live();
        // The device has not said it can take a handoff (no hello yet).
        l.client.poll_events(0, 1).unwrap();
        assert_eq!(
            l.fx.host.send_handoff(&l.device, handoff_payload()),
            Err(flowy_lan::SendError::Unsupported)
        );
        l.client.hello().unwrap();
        assert!(l.fx.host.device_takes_handoff(&l.device));
        let sent = handoff_payload();
        l.fx.host.send_handoff(&l.device, sent.clone()).unwrap();
        let r = l.client.poll_events(0, 1).unwrap();
        let got: Vec<_> = r
            .events
            .iter()
            .filter_map(|e| match e {
                LiveEvent::Handoff {
                    payload, ttl_ms, ..
                } => Some((payload.clone(), *ttl_ms)),
                _ => None,
            })
            .collect();
        assert_eq!(got.len(), 1, "{r:?}");
        assert_eq!(got[0].0, sent);
        assert!(got[0].1 > 0 && got[0].1 <= 5_000);
        // An invalid payload never reaches the queue.
        let mut bad = handoff_payload();
        bad.index = 7;
        assert_eq!(
            l.fx.host.send_handoff(&l.device, bad),
            Err(flowy_lan::SendError::Invalid)
        );
        // Control off: refused, and the queued handoff is gone.
        l.fx.host
            .send_handoff(&l.device, handoff_payload())
            .unwrap();
        l.fx.host.set_device_control(&l.device, false).unwrap();
        assert_eq!(
            l.fx.host.send_handoff(&l.device, handoff_payload()),
            Err(flowy_lan::SendError::Denied)
        );
        let r = l.client.poll_events(r.seq, 1).unwrap();
        assert!(
            r.events
                .iter()
                .all(|e| !matches!(e, LiveEvent::Handoff { .. })),
            "{r:?}"
        );
        // Revoked: refused, and the capability is forgotten with the device.
        l.fx.host.set_device_control(&l.device, true).unwrap();
        assert!(l.fx.host.revoke_device(&l.device).unwrap());
        assert!(!l.fx.host.device_takes_handoff(&l.device));
        assert_eq!(
            l.fx.host.send_handoff(&l.device, handoff_payload()),
            Err(flowy_lan::SendError::Denied)
        );
    }

    /// Y5/Z3: the device's real result for a handoff is bound to the host's session, the
    /// handoff's number, its delivery and the device's permission epoch; wrong session,
    /// unknown number, undelivered handoffs, other outcomes and answers across a permission
    /// change are refused; the same answer again is a harmless retry.
    #[test]
    fn a_devices_handoff_result_is_bound_to_the_handoff_session_number_and_delivery() {
        use flowy_lan::wire::HandoffResult;
        let l = live();
        let r0 = l.client.poll_events(0, 1).unwrap();
        l.client.hello().unwrap();
        let t =
            l.fx.host
                .send_handoff(&l.device, handoff_payload())
                .unwrap();
        let other =
            l.fx.host
                .send_handoff(&l.device, handoff_payload())
                .unwrap();
        assert_eq!(l.fx.host.handoff_result(&t), None);
        let post = |session: &str, n: u64, outcome| {
            l.client.post_handoff_result(
                &HandoffResult {
                    session: session.into(),
                    n,
                    outcome,
                },
                Duration::from_secs(2),
            )
        };
        // Z3: not delivered yet: the host does not take it (and says so).
        assert_eq!(post(&t.session, t.n, CmdOutcome::Applied), Ok(false));
        assert_eq!(l.fx.host.handoff_result(&t), None);
        // The other handoff is withdrawn before any poll; the first one is delivered.
        assert!(l.fx.host.cancel_handoff(&other));
        let r = l.client.poll_events(r0.seq, 1).unwrap();
        assert!(
            r.events
                .iter()
                .any(|e| matches!(e, LiveEvent::Handoff { n, .. } if *n == t.n))
        );
        // Delivered: it can no longer be withdrawn.
        assert!(!l.fx.host.cancel_handoff(&t));
        // Another session, an unknown number and an outcome a device cannot give.
        assert!(post(&session(), t.n, CmdOutcome::Applied).is_err());
        assert!(post(&t.session, t.n, CmdOutcome::Expired).is_err());
        assert!(post(&t.session, t.n, CmdOutcome::Uncertain).is_err());
        assert_eq!(post(&t.session, t.n + 100, CmdOutcome::Applied), Ok(false));
        assert_eq!(l.fx.host.handoff_result(&t), None);
        // The real one; the same one again is a retry, another one is refused.
        assert_eq!(post(&t.session, t.n, CmdOutcome::Unplayable), Ok(true));
        assert_eq!(post(&t.session, t.n, CmdOutcome::Unplayable), Ok(true));
        assert_eq!(post(&t.session, t.n, CmdOutcome::Applied), Ok(false));
        assert_eq!(l.fx.host.handoff_result(&t), Some(CmdOutcome::Unplayable));
        assert_eq!(l.fx.host.handoff_result(&t), None);
        // The withdrawn one never takes an answer.
        assert_eq!(
            post(&other.session, other.n, CmdOutcome::Applied),
            Ok(false)
        );
        assert_eq!(l.fx.host.handoff_result(&other), None);

        // Z3: control turned off and on again after delivery: neither the pending answer nor a
        // recorded one counts any more. (A second's pause keeps the posts under the device's
        // command rate.)
        std::thread::sleep(Duration::from_millis(1100));
        let a =
            l.fx.host
                .send_handoff(&l.device, handoff_payload())
                .unwrap();
        let b =
            l.fx.host
                .send_handoff(&l.device, handoff_payload())
                .unwrap();
        let r = l.client.poll_events(r.seq, 1).unwrap();
        assert_eq!(
            r.events
                .iter()
                .filter(|e| matches!(e, LiveEvent::Handoff { .. }))
                .count(),
            2
        );
        assert_eq!(post(&a.session, a.n, CmdOutcome::Applied), Ok(true));
        l.fx.host.set_device_control(&l.device, false).unwrap();
        l.fx.host.set_device_control(&l.device, true).unwrap();
        assert_eq!(l.fx.host.handoff_result(&a), None);
        let late = post(&b.session, b.n, CmdOutcome::Applied);
        assert_eq!(late, Ok(false));
        assert_eq!(l.fx.host.handoff_result(&b), None);
    }

    /// Z5: a handoff whose sender started a private session before the device's poll took it
    /// is never delivered; refused at once when the guard is already closed when it is queued.
    #[test]
    fn a_handoff_whose_sender_went_private_is_never_delivered() {
        let l = live();
        let r0 = l.client.poll_events(0, 1).unwrap();
        l.client.hello().unwrap();
        let open = Arc::new(AtomicBool::new(false));
        let o = open.clone();
        assert_eq!(
            l.fx.host.send_handoff_guarded(
                &l.device,
                handoff_payload(),
                Arc::new(move || o.load(Ordering::SeqCst))
            ),
            Err(flowy_lan::SendError::Withdrawn)
        );
        open.store(true, Ordering::SeqCst);
        let o = open.clone();
        let t =
            l.fx.host
                .send_handoff_guarded(
                    &l.device,
                    handoff_payload(),
                    Arc::new(move || o.load(Ordering::SeqCst)),
                )
                .unwrap();
        open.store(false, Ordering::SeqCst);
        let r = l.client.poll_events(r0.seq, 1).unwrap();
        assert!(
            r.events
                .iter()
                .all(|e| !matches!(e, LiveEvent::Handoff { .. })),
            "{r:?}"
        );
        assert_eq!(l.fx.host.handoff_result(&t), None);
    }

    // ----- rediscovery -----

    fn other_host(data_dir: PathBuf, device: Option<(&str, [u8; 32])>) -> (Arc<LanHost>, Store) {
        let store = Store::open_in_memory().unwrap();
        let lib = LocalLibrary::new(store.clone(), data_dir.join("covers"));
        if let Some((id, digest)) = device {
            store.lan_add_device(id, "kopya", &digest).unwrap();
        }
        let h = Arc::new(
            LanHost::new(
                store.clone(),
                lib,
                data_dir.join("host-data"),
                Arc::new(FixedApprover(true)),
                HostConfig {
                    allow_loopback: true,
                    ..HostConfig::default()
                },
            )
            .unwrap(),
        );
        h.start(LOCALHOST, Some(0)).unwrap();
        (h, store)
    }

    #[test]
    fn a_candidate_is_believed_only_after_pinned_tls_and_the_host_id_match() {
        let fx = Fixture::new();
        fx.start();
        let rec = fx.pair();
        let hid = rec.host_id.clone();
        let real_port = fx.host.local_addr().unwrap().port();
        // The stored address is stale (the host moved).
        fx.receiver.set_endpoint(&hid, LOCALHOST.into(), 1).unwrap();
        let stored = || fx.receiver.hosts().unwrap()[0].clone();

        // 1. A different certificate (an impostor) at the announced address.
        let dir_b = tempfile::tempdir().unwrap();
        let (b, _) = other_host(dir_b.path().to_path_buf(), None);
        let bp = b.local_addr().unwrap().port();
        assert_eq!(
            fx.receiver
                .verify_and_set_endpoint(&hid, LOCALHOST.into(), bp),
            Err(LanError::FingerprintMismatch)
        );
        assert_eq!((stored().address.as_str(), stored().port), ("127.0.0.1", 1));

        // 2. The right certificate but another host id (a copy of the identity files).
        let dir_c = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir_c.path().join("host-data")).unwrap();
        for e in std::fs::read_dir(fx._dir.path().join("host-data")).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_file() {
                std::fs::copy(e.path(), dir_c.path().join("host-data").join(e.file_name()))
                    .unwrap();
            }
        }
        let digest = fx.host_store.lan_active_device_digests().unwrap()[0].1;
        let (c, _) = other_host(
            dir_c.path().to_path_buf(),
            Some((rec.device_id.as_str(), digest)),
        );
        let cp = c.local_addr().unwrap().port();
        assert_ne!(c.host_id(), hid);
        assert!(matches!(
            fx.receiver
                .verify_and_set_endpoint(&hid, LOCALHOST.into(), cp),
            Err(LanError::Protocol(_))
        ));
        assert_eq!(stored().port, 1);

        // 3. A public address is refused before any connection.
        assert!(
            fx.receiver
                .verify_and_set_endpoint(&hid, "8.8.8.8".parse().unwrap(), 4000)
                .is_err()
        );

        // 4. The real host: verified, then stored.
        assert_eq!(
            fx.receiver
                .verify_and_set_endpoint(&hid, LOCALHOST.into(), real_port),
            Ok(true)
        );
        assert_eq!(stored().port, real_port);
        assert_eq!(
            fx.receiver
                .verify_and_set_endpoint(&hid, LOCALHOST.into(), real_port),
            Ok(false)
        );
    }

    #[test]
    fn a_udp_announcement_moves_the_address_only_when_it_is_the_real_host() {
        let fx = Fixture::new();
        fx.start();
        let rec = fx.pair();
        let hid = rec.host_id.clone();
        let real_port = fx.host.local_addr().unwrap().port();
        fx.receiver.set_endpoint(&hid, LOCALHOST.into(), 1).unwrap();
        let changed = Arc::new(AtomicUsize::new(0));
        let c2 = changed.clone();
        let d = Discovery::start(
            fx.receiver.clone(),
            LOCALHOST,
            0,
            true,
            Arc::new(move |_| {
                c2.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .unwrap();
        let sock = std::net::UdpSocket::bind((LOCALHOST, 0)).unwrap();
        let send = |host: &str, port: u16| {
            let a = serde_json::json!({"v":1,"host_id":host,"port":port}).to_string();
            sock.send_to(a.as_bytes(), (LOCALHOST, d.port())).unwrap();
        };
        // A spoof: right id, a port nobody (or somebody else) serves. Then oversized junk.
        send(&hid, 2);
        sock.send_to(&vec![b'x'; 2000], (LOCALHOST, d.port()))
            .unwrap();
        std::thread::sleep(Duration::from_millis(800));
        assert_eq!(fx.receiver.hosts().unwrap()[0].port, 1);
        assert_eq!(changed.load(Ordering::SeqCst), 0);
        // The real one (the gate lets the next verification through after its spacing).
        std::thread::sleep(Duration::from_millis(2200));
        send(&hid, real_port);
        let mut ok = false;
        for _ in 0..40 {
            if fx.receiver.hosts().unwrap()[0].port == real_port {
                ok = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(ok);
        // The address is stored before the listener hears about it.
        for _ in 0..40 {
            if changed.load(Ordering::SeqCst) > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(changed.load(Ordering::SeqCst), 1);
        d.stop();
    }
}

/// Shared account ("ortak hesap"): the computer is the account home, the phone edits it through
/// an outbox and an optimistic overlay (slices 1a and 1b).
mod account {
    use super::*;
    use flowy_lan::wire::{
        Anchor, LibraryOp, OpEntryAdd, OpStatus, OpTrack, OpTrackKey, OpsRequestBody, RawOp,
    };
    use flowy_lan::{LanClient, LibraryEditHandler};
    use flowy_store::{LanHostRecord, LibraryEditSummary};
    use std::sync::Mutex;

    fn yt(n: u32) -> OpTrack {
        OpTrack::Ytmusic {
            id: format!("abcdefg{n:04}"),
            title: format!("Şarkı {n}"),
            artists: vec!["Sanatçı".into()],
            album: None,
            duration_ms: Some(1000),
        }
    }

    fn yt_id(n: u32) -> String {
        format!("abcdefg{n:04}")
    }

    fn key(n: u32) -> OpTrackKey {
        OpTrackKey::Ytmusic {
            id: format!("abcdefg{n:04}"),
        }
    }

    fn track(n: u32) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: format!("abcdefg{n:04}"),
            title: format!("Şarkı {n}"),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn uid_n(n: u32) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    /// A started host, a paired phone that may edit, hello done, first refresh done.
    fn editable() -> (Fixture, String, String) {
        let fx = Fixture::new();
        fx.start();
        let rec = fx.pair();
        fx.host.set_device_edit(&rec.device_id, true).unwrap();
        let (hello, out) = fx.receiver.hello(&rec.host_id).unwrap();
        assert!(hello.perms.edits && out.edits && out.is_home);
        assert!(hello.caps.iter().any(|c| c == "library_ops_v1"));
        fx.receiver.refresh(&rec.host_id).unwrap();
        (fx, rec.host_id, rec.device_id)
    }

    fn liked_ids(fx: &Fixture, host: &str) -> Vec<String> {
        fx.receiver
            .liked_tracks(host)
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect()
    }

    fn enqueue(fx: &Fixture, host: &str, ops: Vec<LibraryOp>) {
        fx.recv_store
            .lan_outbox_enqueue(host, ops)
            .unwrap()
            .unwrap();
    }

    fn raw_ops(n: usize) -> Vec<RawOp> {
        (0..n)
            .map(|i| RawOp {
                op_id: uid_n(10_000 + i as u32),
                base_revision: 0,
                client_ts_ms: 0,
                op: serde_json::to_value(LibraryOp::LikeUnset {
                    track: key(i as u32),
                })
                .unwrap(),
            })
            .collect()
    }

    #[test]
    #[allow(non_snake_case)]
    fn T2_single_write_conn_taste_invalidation_and_watcher_no_double_hint() {
        let (fx, hid, _) = editable();
        struct Counter(Mutex<Vec<LibraryEditSummary>>);
        impl LibraryEditHandler for Counter {
            fn on_library_edit(&self, s: &LibraryEditSummary) {
                self.0.lock().unwrap().push(s.clone());
            }
        }
        let seen = Arc::new(Counter(Mutex::default()));
        fx.host.set_library_edit_handler(seen.clone());
        let client = fx.receiver.client(&hid).unwrap();
        let hello = client.hello().unwrap();
        let before = hello.account_revision.unwrap();
        // Many small batches through the one write connection never deadlock.
        for n in 0..5 {
            enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(n) }]);
            let r = fx.receiver.flush_outbox(&hid).unwrap();
            assert_eq!(r.acked, 1);
        }
        assert_eq!(fx.host_store.liked_count().unwrap(), 5);
        {
            let calls = seen.0.lock().unwrap();
            assert_eq!(calls.len(), 5);
            assert!(
                calls
                    .iter()
                    .all(|s| s.likes_changed && s.device_label == "Telefon")
            );
        }
        // The account counter moved once per applied batch...
        let after = client.hello().unwrap().account_revision.unwrap();
        assert_eq!(after, before + 5);
        // ...and the watcher (which sees the library change too) does not count it again.
        let mut since = 0;
        let mut hints = Vec::new();
        for _ in 0..4 {
            let r = client.poll_events(since, 1).unwrap();
            since = r.seq;
            for e in r.events {
                if let flowy_lan::wire::LiveEvent::CatalogHint {
                    account_revision, ..
                } = e
                {
                    hints.push(account_revision);
                }
            }
        }
        assert!(hints.iter().flatten().all(|r| *r <= after), "{hints:?}");
        assert_eq!(client.hello().unwrap().account_revision.unwrap(), after);
        // A device without the permission never learns the counter.
        fx.host
            .set_device_edit(&fx.receiver.hosts().unwrap()[0].device_id, false)
            .unwrap();
        let plain = client.poll_events(0, 1).unwrap();
        for e in plain.events {
            if let flowy_lan::wire::LiveEvent::CatalogHint {
                account_revision, ..
            } = e
            {
                assert_eq!(account_revision, None);
            }
        }
        assert!(!plain.edits);
    }

    #[test]
    #[allow(non_snake_case)]
    fn T5_mid_batch_revoke_caps_weighted_rate_limit_and_anchor_validation() {
        let (fx, hid, device) = editable();
        let client = fx.receiver.client(&hid).unwrap();
        let cid = fx.recv_store.lan_client_id(&hid).unwrap();
        let body = |ops: Vec<RawOp>| OpsRequestBody {
            client_id: cid.clone(),
            acked_through: 0,
            ops,
        };
        // 51 ops: over the per-request cap.
        let err = client.post_ops(&body(raw_ops(51))).unwrap_err();
        assert_eq!(err, LanError::Refused("bad_request".into()));
        // The body cap is enforced by the client before sending.
        let fat = RawOp {
            op_id: uid_n(1),
            base_revision: 0,
            client_ts_ms: 0,
            op: serde_json::json!({"kind":"like_unset","pad":"x".repeat(300 * 1024)}),
        };
        assert!(matches!(
            client.post_ops(&body(vec![fat])),
            Err(LanError::Protocol(_))
        ));
        // Weighted rate limit: 300 ops a minute however they are packed (6 x 50 pass, the next
        // request does not), and the refusal is a 429 the sender backs off from.
        for i in 0..6u32 {
            let ops: Vec<RawOp> = (0..50)
                .map(|k| RawOp {
                    op_id: uid_n(20_000 + i * 100 + k),
                    base_revision: 0,
                    client_ts_ms: 0,
                    op: serde_json::to_value(LibraryOp::LikeUnset { track: key(k) }).unwrap(),
                })
                .collect();
            let r = client.post_ops(&body(ops)).unwrap();
            assert_eq!(r.results.len(), 50);
        }
        assert_eq!(
            client.post_ops(&body(raw_ops(1))).unwrap_err(),
            LanError::Refused("rate_limited".into())
        );
        // An unsupported anchor and an unknown kind are per-op rejections.
        let (fx2, hid2, _) = editable();
        let client2 = fx2.receiver.client(&hid2).unwrap();
        let cid2 = fx2.recv_store.lan_client_id(&hid2).unwrap();
        let pl = fx2.host_store.create_playlist("L", None).unwrap();
        let public = fx2
            .host_store
            .lan_account_playlist_public(pl)
            .unwrap()
            .unwrap();
        let ops = vec![
            RawOp {
                op_id: uid_n(1),
                base_revision: 0,
                client_ts_ms: 0,
                // An anchor that is not an entry id is refused (slice 2 knows every anchor).
                op: serde_json::json!({"kind":"entries_add","playlist_id":public,
                    "items":[{"entry_uid":uid_n(5),"track":serde_json::to_value(yt(1)).unwrap()}],
                    "anchor":{"pos":"after","entry_uid":"junk"}}),
            },
            RawOp {
                op_id: uid_n(2),
                base_revision: 0,
                client_ts_ms: 0,
                op: serde_json::json!({"kind":"teleport","playlist_id":public}),
            },
        ];
        let r = client2
            .post_ops(&OpsRequestBody {
                client_id: cid2,
                acked_through: 0,
                ops,
            })
            .unwrap();
        assert_eq!(r.results[0].status, OpStatus::Rejected);
        assert_eq!(r.results[0].code.as_deref(), Some("bad_op"));
        assert_eq!(r.results[1].code.as_deref(), Some("unsupported_kind"));
        assert_eq!(fx2.host_store.playlist_entries(pl).unwrap().len(), 0);
        // Revoked mid-session: the next batch is refused as a whole and nothing is applied.
        fx.host.revoke_device(&device).unwrap();
        assert_eq!(
            client.post_ops(&body(raw_ops(1))).unwrap_err(),
            LanError::Unauthorized
        );
    }

    #[test]
    fn account_scope_needs_the_edit_permission_and_hello_tells_the_state() {
        let fx = Fixture::new();
        fx.start();
        let rec = fx.pair();
        let client = fx.receiver.client(&rec.host_id).unwrap();
        // No edit permission: no account catalog, no counter, `edits` false.
        assert_eq!(
            client.catalog_account(None, None, None, 50).unwrap_err(),
            LanError::Refused("edits_off".into())
        );
        let h = client.hello().unwrap();
        assert!(!h.perms.edits && h.account_revision.is_none() && h.library_gen.is_none());
        assert!(h.caps.iter().any(|c| c == "library_ops_v1"));
        let cid = fx.recv_store.lan_client_id(&rec.host_id).unwrap();
        assert_eq!(
            client
                .post_ops(&OpsRequestBody {
                    client_id: cid,
                    acked_through: 0,
                    ops: vec![]
                })
                .unwrap_err(),
            LanError::Refused("edits_off".into())
        );
        // Turned on: it works; turned off again: refused at once.
        fx.host.set_device_edit(&rec.device_id, true).unwrap();
        let page = client.catalog_account(None, None, None, 50).unwrap();
        assert!(page.library_gen.is_some() && page.device_applied_seq == Some(0));
        fx.host.set_device_edit(&rec.device_id, false).unwrap();
        assert_eq!(
            client.catalog_account(None, None, None, 50).unwrap_err(),
            LanError::Refused("edits_off".into())
        );
    }

    #[test]
    fn pairing_again_with_owner_approval_moves_the_identity_in_one_write() {
        let (fx, hid, first) = editable();
        let cid = fx.recv_store.lan_client_id(&hid).unwrap();
        let bound = |id: &str| {
            fx.host_store
                .lan_devices()
                .unwrap()
                .into_iter()
                .find(|d| d.device_id == id)
        };
        assert_eq!(
            bound(&first).unwrap().client_id.as_deref(),
            Some(cid.as_str())
        );
        // The phone pairs again and the owner approves the dialog (which names the older
        // record): in that one write the older record is revoked and the identity moves.
        let (_o, s) = fx.host.open_pairing().unwrap();
        let again = fx.receiver.pair(&s, "Telefon").unwrap();
        assert_ne!(first, again.device_id);
        let old = bound(&first).unwrap();
        assert_eq!(old.state, "revoked");
        assert!(!old.allow_edit);
        assert_eq!(
            bound(&again.device_id).unwrap().client_id.as_deref(),
            Some(cid.as_str())
        );
        fx.host.set_device_edit(&again.device_id, true).unwrap();
        let (hello, out) = fx.receiver.hello(&hid).unwrap();
        assert!(hello.perms.edits && out.edits && hello.client_state.is_none());
        assert_eq!(
            fx.host_store
                .lan_devices()
                .unwrap()
                .iter()
                .filter(|d| d.state == "active" && d.client_id.is_some())
                .count(),
            1
        );
        // Editing works under the same identity and the old history (the host's log) is kept.
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(1) }]);
        assert_eq!(fx.receiver.flush_outbox(&hid).unwrap().acked, 1);
        assert_eq!(fx.host_store.liked_count().unwrap(), 1);
    }

    #[test]
    fn a_failed_identity_binding_never_breaks_hello() {
        let (fx, hid, first) = editable();
        let cid = fx.recv_store.lan_client_id(&hid).unwrap();
        // Another active device (no identity yet) sends the identity the first one holds.
        let token = "t".repeat(48);
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        let other = uuid();
        fx.host_store
            .lan_add_device_with_perms(&other, "Başka", &digest, true, true, None)
            .unwrap();
        let client = LanClient::new(&fx.endpoint(), Some(token.clone())).unwrap();
        let h = client.hello_as(&cid).unwrap();
        assert_eq!(h.client_state.as_deref(), Some("conflict"));
        assert!(!h.perms.edits && h.account_revision.is_none() && h.library_gen.is_none());
        // Ops stay refused with 409; the first device is untouched.
        let body = OpsRequestBody {
            client_id: cid.clone(),
            acked_through: 0,
            ops: raw_ops(1),
        };
        assert_eq!(
            client.post_ops(&body).unwrap_err(),
            LanError::Refused("client_id_conflict".into())
        );
        assert!(fx.receiver.hello(&hid).unwrap().0.perms.edits);
        // The first device holding a different identity: hello still answers (mismatch).
        let wrong = uuid();
        let h = LanClient::new(&fx.endpoint(), Some(fx.token()))
            .unwrap()
            .hello_as(&wrong)
            .unwrap();
        assert_eq!(h.client_state.as_deref(), Some("mismatch"));
        assert!(!h.perms.edits);
        let _ = first;
    }

    #[test]
    #[allow(non_snake_case)]
    fn T7_account_catalog_tolerant_keyset_unchanged_seq_revoke_cut_and_max_playlists() {
        let (fx, hid, device) = editable();
        let client = fx.receiver.client(&hid).unwrap();
        // 12 playlists with entries and likes, paged in small pages.
        for i in 0..12 {
            let tracks: Vec<Track> = (0..3).map(|k| track(i * 10 + k)).collect();
            fx.host_store
                .create_playlist_with_tracks(&format!("Liste {i}"), None, &tracks)
                .unwrap();
        }
        for n in 100..105 {
            fx.host_store.like(&track(n)).unwrap();
        }
        let mut rows = Vec::new();
        let mut cursor: Option<String> = None;
        let mut first = None;
        let mut pages = 0;
        loop {
            let page = client
                .catalog_account(None, None, cursor.as_deref(), 7)
                .unwrap();
            first.get_or_insert((page.revision, page.library_gen.clone()));
            assert_eq!(
                Some(page.revision),
                first.as_ref().map(|f| f.0),
                "pages carry the start revision"
            );
            pages += 1;
            // A write between two pages never makes the cursor stale.
            if pages == 2 {
                let pl = fx.host_store.playlists().unwrap()[3].id;
                fx.host_store.delete_playlist(pl).unwrap();
                fx.host_store.like(&track(500)).unwrap();
            }
            rows.extend(page.rows);
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        assert!(pages >= 5);
        let lists = rows
            .iter()
            .filter(|r| matches!(r, flowy_lan::wire::CatalogRow::Playlist { .. }))
            .count();
        assert!(lists >= 11);
        // Entries of the account scope carry their ids.
        assert!(rows.iter().any(|r| matches!(
            r,
            flowy_lan::wire::CatalogRow::PlaylistEntry { uid: Some(_), .. }
        )));
        // Unchanged only with the same counter AND the same generation.
        let head = client.catalog_account(None, None, None, 5).unwrap();
        let same = client
            .catalog_account(Some(head.revision), head.library_gen.as_deref(), None, 5)
            .unwrap();
        assert!(same.unchanged && same.rows.is_empty() && same.device_applied_seq.is_some());
        let other_gen = client
            .catalog_account(Some(head.revision), Some(&uid_n(9)), None, 5)
            .unwrap();
        assert!(!other_gen.unchanged);
        // A junk cursor is a 400, never a 409.
        assert_eq!(
            client
                .catalog_account(None, None, Some("v2.a.1.zz.1"), 5)
                .unwrap_err(),
            LanError::Refused("bad_cursor".into())
        );
        // A revoke cuts it.
        fx.host.revoke_device(&device).unwrap();
        assert_eq!(
            client.catalog_account(None, None, None, 5).unwrap_err(),
            LanError::Unauthorized
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn T8_single_account_home_and_minimal_hybrid_view_dual_unlike() {
        let (fx, hid, _) = editable();
        // One account home per phone: another host taking it takes it from the first.
        let second = LanHostRecord {
            host_id: "22222222-2222-4222-8222-222222222222".into(),
            label: "Öteki".into(),
            address: "127.0.0.1".into(),
            port: 1,
            fingerprint: "fp".into(),
            device_id: "d2".into(),
            paired_at: 1,
            active_snapshot: None,
            catalog_revision: 0,
            refreshed_at: None,
            stale: false,
        };
        fx.recv_store.lan_host_put(&second).unwrap();
        assert_eq!(
            fx.recv_store.lan_account_home().unwrap().as_deref(),
            Some(hid.as_str())
        );
        fx.recv_store.lan_set_account_home(&second.host_id).unwrap();
        assert!(
            !fx.recv_store
                .lan_host_sync(&hid)
                .unwrap()
                .unwrap()
                .account_home
        );
        // ...and the first host keeps working as a plain read-only mirror (no ops accepted).
        assert!(matches!(
            fx.recv_store
                .lan_outbox_enqueue(&hid, vec![LibraryOp::LikeSet { track: yt(1) }])
                .unwrap(),
            Err(flowy_store::EnqueueError::NotAccountHome)
        ));
        fx.recv_store.lan_set_account_home(&hid).unwrap();
        // A like shows at once, before anything was sent.
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(1) }]);
        assert_eq!(liked_ids(&fx, &hid), vec!["abcdefg0001"]);
        assert_eq!(fx.recv_store.lan_mirror_likes_count(&hid).unwrap(), 1);
        // Dual unlike: unliking a track whose like never left the phone cancels the pending like,
        // and nothing is ever sent.
        enqueue(&fx, &hid, vec![LibraryOp::LikeUnset { track: key(1) }]);
        assert!(liked_ids(&fx, &hid).is_empty());
        assert!(fx.recv_store.lan_outbox_list(&hid).unwrap().is_empty());
        // Unliking a track the computer holds is a real op, hidden from the view at once.
        fx.host_store.like(&track(2)).unwrap();
        fx.receiver.refresh(&hid).unwrap();
        assert_eq!(liked_ids(&fx, &hid), vec!["abcdefg0002"]);
        enqueue(&fx, &hid, vec![LibraryOp::LikeUnset { track: key(2) }]);
        assert!(liked_ids(&fx, &hid).is_empty());
        let r = fx.receiver.flush_outbox(&hid).unwrap();
        assert_eq!(r.acked, 1);
        assert_eq!(fx.host_store.liked_count().unwrap(), 0);
        assert!(liked_ids(&fx, &hid).is_empty());
    }

    #[test]
    #[allow(non_snake_case)]
    fn T9_overlay_rebase_without_flicker_unchanged_ack_cleanup_and_confirmed_seq() {
        let (fx, hid, _) = editable();
        let store = &fx.recv_store;
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(7) }]);
        assert_eq!(liked_ids(&fx, &hid), vec!["abcdefg0007"]);
        // Send by hand so the in-between states can be looked at.
        let client = fx.receiver.client(&hid).unwrap();
        let cid = store.lan_client_id(&hid).unwrap();
        let batch = store.lan_outbox_take_batch(&hid, 50, 100_000).unwrap();
        let ids: Vec<String> = batch.iter().map(|o| o.op_id.clone()).collect();
        assert_eq!(
            liked_ids(&fx, &hid),
            vec!["abcdefg0007"],
            "sending still shows"
        );
        let resp = client
            .post_ops(&OpsRequestBody {
                client_id: cid,
                acked_through: 0,
                ops: batch.into_iter().map(|o| o.raw).collect(),
            })
            .unwrap();
        let sync = store.lan_host_sync(&hid).unwrap().unwrap();
        assert_eq!(sync.confirmed_seq, 0);
        let applied = store
            .lan_outbox_apply_response(
                &hid,
                &ids,
                &resp.results,
                resp.device_applied_seq,
                &resp.library_gen,
                resp.account_revision,
            )
            .unwrap();
        assert_eq!(
            (applied.acked, applied.cleaned),
            (1, false),
            "the mirror does not have it yet"
        );
        let sync = store.lan_host_sync(&hid).unwrap().unwrap();
        assert_eq!(sync.confirmed_seq, resp.results[0].host_seq.unwrap());
        // Acknowledged but not in the mirror: still shown (no flicker)...
        assert_eq!(liked_ids(&fx, &hid), vec!["abcdefg0007"]);
        assert_eq!(store.lan_outbox_list(&hid).unwrap()[0].state, "acked");
        // ...and after the refresh the mirror has it and the op is gone, still shown once.
        fx.receiver.refresh(&hid).unwrap();
        assert_eq!(liked_ids(&fx, &hid), vec!["abcdefg0007"]);
        assert!(store.lan_outbox_list(&hid).unwrap().is_empty());
        let after = store.lan_host_sync(&hid).unwrap().unwrap();
        assert_eq!(after.device_applied_seq, resp.device_applied_seq);
        assert_eq!(
            after.confirmed_seq, sync.confirmed_seq,
            "a page never moves confirmed_seq"
        );
        // An op the computer already had changes nothing there: cleaned at once, no refresh.
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(7) }]);
        // (re-liking an already shown like is absorbed by the view; make it a real, repeated op)
        let before_rev = store.lan_host(&hid).unwrap().unwrap().catalog_revision;
        let r = fx.receiver.flush_outbox(&hid).unwrap();
        let _ = before_rev;
        assert_eq!(
            r.acked, 1,
            "an op the computer already had is acknowledged, not lost"
        );
        assert!(store.lan_outbox_list(&hid).unwrap().is_empty());
        assert_eq!(fx.host_store.liked_count().unwrap(), 1);
        // Entries: add shows with its id, remove hides it, both survive the round trip.
        let pl = fx.host_store.create_playlist("Ortak", None).unwrap();
        let public = fx
            .host_store
            .lan_account_playlist_public(pl)
            .unwrap()
            .unwrap();
        fx.receiver.refresh(&hid).unwrap();
        enqueue(
            &fx,
            &hid,
            vec![LibraryOp::EntriesAdd {
                playlist_id: public.clone(),
                items: vec![OpEntryAdd {
                    entry_uid: uid_n(42),
                    track: yt(3),
                }],
                anchor: Anchor::End,
            }],
        );
        let shown = store
            .lan_mirror_playlist_entries_effective(&hid, &public)
            .unwrap();
        assert_eq!(shown.len(), 1);
        assert!(shown[0].pending && shown[0].uid.as_deref() == Some(uid_n(42).as_str()));
        fx.receiver.flush_outbox(&hid).unwrap();
        let shown = store
            .lan_mirror_playlist_entries_effective(&hid, &public)
            .unwrap();
        assert_eq!(shown.len(), 1);
        assert!(!shown[0].pending);
        assert_eq!(fx.host_store.playlist_entries(pl).unwrap().len(), 1);
        enqueue(
            &fx,
            &hid,
            vec![LibraryOp::EntryRemove {
                playlist_id: public.clone(),
                entry_uid: uid_n(42),
                track_hint: Some(key(3)),
            }],
        );
        assert!(
            store
                .lan_mirror_playlist_entries_effective(&hid, &public)
                .unwrap()
                .is_empty()
        );
        fx.receiver.flush_outbox(&hid).unwrap();
        assert!(fx.host_store.playlist_entries(pl).unwrap().is_empty());
        assert!(
            store
                .lan_mirror_playlist_entries_effective(&hid, &public)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn T10_paused_stays_in_overlay_resume_triggers_and_read_only_account_mirror() {
        let (fx, hid, device) = editable();
        let store = &fx.recv_store;
        fx.host_store.like(&track(1)).unwrap();
        fx.receiver.refresh(&hid).unwrap();
        // The owner turns editing off without the phone knowing.
        fx.host.set_device_edit(&device, false).unwrap();
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(2) }]);
        let err = fx.receiver.flush_outbox(&hid).unwrap_err();
        assert_eq!(err, LanError::Refused("edits_off".into()));
        let op = &store.lan_outbox_list(&hid).unwrap()[0];
        assert_eq!(op.state, "paused");
        // Paused ops stay in the overlay and the mirror stays an (read-only) account mirror.
        assert!(liked_ids(&fx, &hid).contains(&"abcdefg0002".to_string()));
        let r = fx.receiver.refresh(&hid).unwrap();
        assert!(r.unchanged);
        let sync = store.lan_host_sync(&hid).unwrap().unwrap();
        assert_eq!(sync.mirror_scope, "account");
        assert!(sync.account_home);
        assert!(liked_ids(&fx, &hid).contains(&"abcdefg0001".to_string()));
        // hello says edits are off: nothing resumes, and a waiting op would be paused too.
        let (_, out) = fx.receiver.hello(&hid).unwrap();
        assert!(!out.edits && out.resumed == 0);
        assert_eq!(store.lan_outbox_list(&hid).unwrap()[0].state, "paused");
        assert_eq!(fx.host_store.liked_count().unwrap(), 1);
        // Edits back on: hello resumes (a trigger), the next flush sends it.
        fx.host.set_device_edit(&device, true).unwrap();
        let (_, out) = fx.receiver.hello(&hid).unwrap();
        assert_eq!(out.resumed, 1);
        assert_eq!(store.lan_outbox_list(&hid).unwrap()[0].state, "pending");
        let r = fx.receiver.flush_outbox(&hid).unwrap();
        assert_eq!(r.acked, 1);
        assert_eq!(fx.host_store.liked_count().unwrap(), 2);
        // A 'paused for a full disk' op is resumed by the user's "Tekrar dene" path too.
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(3) }]);
        store.lan_outbox_pause(&hid, "quota").unwrap();
        assert_eq!(store.lan_outbox_summary(&hid).unwrap().paused, 1);
        assert_eq!(store.lan_outbox_resume(&hid).unwrap(), 1);
    }

    #[test]
    #[allow(non_snake_case)]
    fn T11_library_gen_change_resets_acked_to_pending_and_outbox_recovery() {
        let (fx, hid, _) = editable();
        let store = &fx.recv_store;
        // An acknowledged op the mirror does not contain yet.
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(4) }]);
        let client = fx.receiver.client(&hid).unwrap();
        let cid = store.lan_client_id(&hid).unwrap();
        let batch = store.lan_outbox_take_batch(&hid, 50, 100_000).unwrap();
        let ids: Vec<String> = batch.iter().map(|o| o.op_id.clone()).collect();
        let resp = client
            .post_ops(&OpsRequestBody {
                client_id: cid,
                acked_through: 0,
                ops: batch.into_iter().map(|o| o.raw).collect(),
            })
            .unwrap();
        store
            .lan_outbox_apply_response(
                &hid,
                &ids,
                &resp.results,
                resp.device_applied_seq,
                &resp.library_gen,
                resp.account_revision,
            )
            .unwrap();
        assert_eq!(store.lan_outbox_list(&hid).unwrap()[0].state, "acked");
        assert!(store.lan_host_sync(&hid).unwrap().unwrap().confirmed_seq > 0);
        // The host's account is reset (restored from a backup): the next refresh notices.
        fx.host_store.lan_regen_library_gen().unwrap();
        fx.receiver.refresh(&hid).unwrap();
        let op = &store.lan_outbox_list(&hid).unwrap();
        assert_eq!(op.len(), 1, "it is not lost");
        assert_eq!(op[0].state, "pending");
        assert_eq!(op[0].acked_host_seq, None);
        assert_eq!(store.lan_host_sync(&hid).unwrap().unwrap().confirmed_seq, 0);
        assert_eq!(
            liked_ids(&fx, &hid),
            vec!["abcdefg0004"],
            "still shown meanwhile"
        );
        // It is sent again; the host's log still knows the id, so nothing is applied twice.
        let r = fx.receiver.flush_outbox(&hid).unwrap();
        assert_eq!(r.acked, 1);
        assert_eq!(fx.host_store.liked_count().unwrap(), 1);
        // Outbox recovery: what was being sent when the app died is sent again.
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(5) }]);
        let taken = store.lan_outbox_take_batch(&hid, 50, 100_000).unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(
            store.lan_outbox_list(&hid).unwrap().last().unwrap().state,
            "sending"
        );
        assert_eq!(store.lan_outbox_recover().unwrap(), 1);
        assert_eq!(
            store.lan_outbox_list(&hid).unwrap().last().unwrap().state,
            "pending"
        );
        // A changed identity (the host holds another for this device) pauses instead of
        // looping; hello keeps working and names the reason.
        let first_id = store.lan_client_id(&hid).unwrap();
        store.set("lan.client_secret", &"cd".repeat(32)).unwrap();
        assert_ne!(store.lan_client_id(&hid).unwrap(), first_id);
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(6) }]);
        assert_eq!(
            fx.receiver.flush_outbox(&hid).unwrap_err(),
            LanError::Refused("client_id_mismatch".into())
        );
        let list = store.lan_outbox_list(&hid).unwrap();
        let last = list.last().unwrap();
        assert_eq!(last.state, "paused");
        assert_eq!(last.last_error.as_deref(), Some("client_id_mismatch"));
        assert_eq!(
            store.lan_outbox_pause_reason(&hid).unwrap().as_deref(),
            Some("client_id_mismatch")
        );
        let sent_before = fx.host_store.liked_count().unwrap();
        let r = fx.receiver.flush_outbox(&hid).unwrap();
        assert_eq!(r.sent, 0, "a paused outbox sends nothing");
        let (h, out) = fx.receiver.hello(&hid).unwrap();
        assert_eq!(h.client_state.as_deref(), Some("mismatch"));
        assert!(!h.perms.edits && !out.edits && out.resumed == 0);
        assert_eq!(fx.host_store.liked_count().unwrap(), sent_before);
    }

    // ---- review fixes: the gaps of the first test round ----

    fn db_fixture() -> Fixture {
        Fixture::with_db(
            HostConfig {
                allow_loopback: true,
                revision_recheck: Duration::ZERO,
                pair_window: Duration::from_secs(60),
                approve_timeout: Duration::from_secs(5),
                stall_timeout: Duration::from_secs(5),
                admit_delay: Duration::ZERO,
            },
            Arc::new(FixedApprover(true)),
            &[1000],
            true,
        )
    }

    #[test]
    #[allow(non_snake_case)]
    fn T2b_file_database_second_connection_counts_each_change_once() {
        let fx = db_fixture();
        fx.start();
        let rec = fx.pair();
        fx.host.set_device_edit(&rec.device_id, true).unwrap();
        let hid = rec.host_id.clone();
        let (hello, _) = fx.receiver.hello(&hid).unwrap();
        fx.receiver.refresh(&hid).unwrap();
        let client = fx.receiver.client(&hid).unwrap();
        let before = hello.account_revision.unwrap();
        // The server writes through its own second WAL connection while the desktop writes
        // through the main one in between.
        for n in 0..5 {
            enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(n) }]);
            assert_eq!(fx.receiver.flush_outbox(&hid).unwrap().acked, 1);
            if n == 2 {
                fx.host_store.like(&track(900)).unwrap();
            }
        }
        assert_eq!(fx.host_store.liked_count().unwrap(), 6);
        let after = client.hello().unwrap().account_revision.unwrap();
        // Five batches and one desktop write, each counted exactly once.
        assert_eq!(after, before + 6);
        let mut since = 0;
        let mut hints: Vec<i64> = Vec::new();
        for _ in 0..4 {
            let r = client.poll_events(since, 1).unwrap();
            since = r.seq;
            for e in r.events {
                if let flowy_lan::wire::LiveEvent::CatalogHint {
                    account_revision: Some(rev),
                    ..
                } = e
                {
                    hints.push(rev);
                }
            }
        }
        let mut unique = hints.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), hints.len(), "no hint twice: {hints:?}");
        assert!(hints.iter().all(|r| *r <= after));
        assert_eq!(client.hello().unwrap().account_revision.unwrap(), after);
    }

    /// Whoever looks at the library while a batch is being applied (a hello, the watcher) must
    /// not count that batch as a desktop write on top of its own count.
    #[test]
    fn a_look_at_the_library_during_a_batch_does_not_count_it_twice() {
        let fx = db_fixture();
        fx.start();
        let rec = fx.pair();
        fx.host.set_device_edit(&rec.device_id, true).unwrap();
        let hid = rec.host_id.clone();
        let (hello, _) = fx.receiver.hello(&hid).unwrap();
        fx.receiver.refresh(&hid).unwrap();
        let before = hello.account_revision.unwrap();
        let done = std::sync::atomic::AtomicBool::new(false);
        const BATCHES: u32 = 25;
        std::thread::scope(|t| {
            for _ in 0..3 {
                let client = fx.receiver.client(&hid).unwrap();
                let done = &done;
                t.spawn(move || {
                    while !done.load(std::sync::atomic::Ordering::SeqCst) {
                        let _ = client.hello();
                    }
                });
            }
            for n in 0..BATCHES {
                enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(n) }]);
                let sent = fx.receiver.flush_outbox(&hid);
                if !matches!(&sent, Ok(r) if r.acked == 1) {
                    done.store(true, std::sync::atomic::Ordering::SeqCst);
                    panic!("batch {n}: {sent:?}");
                }
            }
            done.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        let client = fx.receiver.client(&hid).unwrap();
        assert_eq!(
            client.hello().unwrap().account_revision.unwrap(),
            before + i64::from(BATCHES)
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn T3b_a_lost_answer_keeps_the_log_and_the_replay_is_not_applied_twice() {
        let (fx, hid, _) = editable();
        let client = fx.receiver.client(&hid).unwrap();
        let cid = fx.recv_store.lan_client_id(&hid).unwrap();
        let op = |n: u32| RawOp {
            op_id: uid_n(7000 + n),
            base_revision: 0,
            client_ts_ms: 0,
            op: serde_json::to_value(LibraryOp::LikeSet { track: yt(n) }).unwrap(),
        };
        // The answer to the first batch never reaches the phone (it applies nothing).
        let lost = client
            .post_ops(&OpsRequestBody {
                client_id: cid.clone(),
                acked_through: 0,
                ops: vec![op(1)],
            })
            .unwrap();
        let seq = lost.results[0].host_seq.unwrap();
        // The phone only knows what it confirmed (0): the next batch cannot prune the lost one.
        client
            .post_ops(&OpsRequestBody {
                client_id: cid.clone(),
                acked_through: 0,
                ops: vec![op(2)],
            })
            .unwrap();
        let replay = client
            .post_ops(&OpsRequestBody {
                client_id: cid.clone(),
                acked_through: 0,
                ops: vec![op(1)],
            })
            .unwrap();
        assert_eq!(replay.results[0].status, OpStatus::AlreadyApplied);
        assert_eq!(replay.results[0].host_seq, Some(seq));
        assert_eq!(fx.host_store.liked_count().unwrap(), 2);
        // An answer that did arrive is pruned only by the next batch's ack.
        client
            .post_ops(&OpsRequestBody {
                client_id: cid.clone(),
                acked_through: seq,
                ops: vec![],
            })
            .unwrap();
        let after = client
            .post_ops(&OpsRequestBody {
                client_id: cid,
                acked_through: 0,
                ops: vec![op(1)],
            })
            .unwrap();
        assert_eq!(
            after.results[0].status,
            OpStatus::AlreadyApplied,
            "the like is already there"
        );
        assert_eq!(fx.host_store.liked_count().unwrap(), 2);
    }

    #[test]
    fn a_refused_quota_fails_only_its_own_op_and_never_blocks_the_rest() {
        let (fx, hid, _) = editable();
        let store = &fx.recv_store;
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(1) }]);
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(2) }]);
        let batch = store.lan_outbox_take_batch(&hid, 50, 100_000).unwrap();
        let ids: Vec<String> = batch.iter().map(|o| o.op_id.clone()).collect();
        let gen_ = store.lan_host_sync(&hid).unwrap().unwrap().library_gen;
        let results = vec![
            flowy_lan::wire::OpResult {
                op_id: ids[0].clone(),
                status: OpStatus::Rejected,
                host_seq: None,
                added: None,
                skipped: None,
                reason: None,
                code: Some("quota".into()),
                mapped_playlist_id: None,
            },
            flowy_lan::wire::OpResult {
                op_id: ids[1].clone(),
                status: OpStatus::Applied,
                host_seq: Some(1),
                added: None,
                skipped: None,
                reason: None,
                code: None,
                mapped_playlist_id: None,
            },
        ];
        let applied = store
            .lan_outbox_apply_response(&hid, &ids, &results, 1, &gen_, 0)
            .unwrap();
        assert_eq!((applied.failed, applied.paused), (1, 0));
        let sum = store.lan_outbox_summary(&hid).unwrap();
        assert_eq!((sum.failed, sum.paused), (1, 0));
        assert!(sum.failed_quota);
        // Later edits (for other lists) still go out.
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(3) }]);
        assert_eq!(
            store
                .lan_outbox_take_batch(&hid, 50, 100_000)
                .unwrap()
                .len(),
            1
        );
        // A refusal the host gave on purpose is not retried by "page opened"; a protocol
        // failure is.
        assert_eq!(store.lan_outbox_retry_failed(&hid).unwrap(), 0);
    }

    #[test]
    fn a_lower_applied_seq_under_the_same_generation_resets_the_account_state() {
        let (fx, hid, _) = editable();
        let store = &fx.recv_store;
        enqueue(
            &fx,
            &hid,
            vec![
                LibraryOp::LikeSet { track: yt(1) },
                LibraryOp::LikeSet { track: yt(3) },
            ],
        );
        assert_eq!(fx.receiver.flush_outbox(&hid).unwrap().acked, 2);
        let sync = store.lan_host_sync(&hid).unwrap().unwrap();
        assert!(sync.confirmed_seq > 0 && sync.device_applied_seq > 1);
        // The host answers with a counter below what it told before, the generation unchanged
        // (a restored backup).
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(2) }]);
        let batch = store.lan_outbox_take_batch(&hid, 50, 100_000).unwrap();
        let ids: Vec<String> = batch.iter().map(|o| o.op_id.clone()).collect();
        // A well-formed answer (one result per sent op): a reply that does not match the sent
        // ops is refused before anything, the reset included.
        let results: Vec<flowy_lan::wire::OpResult> = ids
            .iter()
            .map(|id| flowy_lan::wire::OpResult {
                op_id: id.clone(),
                status: OpStatus::Applied,
                host_seq: Some(1),
                added: None,
                skipped: None,
                reason: None,
                code: None,
                mapped_playlist_id: None,
            })
            .collect();
        assert!(
            store
                .lan_outbox_apply_response(&hid, &ids, &[], 0, &sync.library_gen, 0)
                .is_err()
        );
        let applied = store
            .lan_outbox_apply_response(&hid, &ids, &results, 1, &sync.library_gen, 0)
            .unwrap();
        assert!(applied.gen_reset);
        let after = store.lan_host_sync(&hid).unwrap().unwrap();
        assert_eq!((after.confirmed_seq, after.device_applied_seq), (0, 0));
        // Nothing is lost: what was in flight is pending again.
        assert!(
            store
                .lan_outbox_list(&hid)
                .unwrap()
                .iter()
                .all(|o| o.state != "sending")
        );
    }

    #[test]
    fn a_revoked_phone_pauses_and_a_new_pairing_resumes_the_outbox() {
        let (fx, hid, device) = editable();
        let store = &fx.recv_store;
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(1) }]);
        fx.host.revoke_device(&device).unwrap();
        assert_eq!(
            fx.receiver.flush_outbox(&hid).unwrap_err(),
            LanError::Unauthorized
        );
        assert_eq!(store.lan_outbox_list(&hid).unwrap()[0].state, "paused");
        assert_eq!(
            store.lan_outbox_pause_reason(&hid).unwrap().as_deref(),
            Some("revoked")
        );
        assert_eq!(fx.host_store.liked_count().unwrap(), 0);
        // The owner approves a new pairing and the edit permission again.
        let (_o, s) = fx.host.open_pairing().unwrap();
        let again = fx.receiver.pair(&s, "Telefon").unwrap();
        fx.host.set_device_edit(&again.device_id, true).unwrap();
        let (_, out) = fx.receiver.hello(&hid).unwrap();
        assert_eq!(out.resumed, 1);
        assert_eq!(fx.receiver.flush_outbox(&hid).unwrap().acked, 1);
        assert_eq!(fx.host_store.liked_count().unwrap(), 1);
        assert!(store.lan_outbox_list(&hid).unwrap().len() <= 1);
    }

    #[test]
    fn a_rate_limited_batch_backs_off_and_the_ops_stay_pending() {
        let (fx, hid, _) = editable();
        let store = &fx.recv_store;
        let client = fx.receiver.client(&hid).unwrap();
        let cid = store.lan_client_id(&hid).unwrap();
        let mut limited = false;
        for _ in 0..40 {
            let r = client.post_ops(&OpsRequestBody {
                client_id: cid.clone(),
                acked_through: 0,
                ops: vec![],
            });
            if r == Err(LanError::Refused("rate_limited".into())) {
                limited = true;
                break;
            }
        }
        assert!(limited, "the batch budget runs out");
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(1) }]);
        assert_eq!(
            fx.receiver.flush_outbox(&hid).unwrap_err(),
            LanError::Refused("rate_limited".into())
        );
        let op = &store.lan_outbox_list(&hid).unwrap()[0];
        assert_eq!(op.state, "pending");
        assert_eq!(op.attempts, 1);
        // The backoff holds it back: nothing is taken right away.
        assert!(
            store
                .lan_outbox_take_batch(&hid, 50, 100_000)
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.lan_outbox_summary(&hid).unwrap().failed, 0);
    }

    #[test]
    fn the_events_answer_carries_the_edit_permission_and_resumes_paused_edits() {
        let (fx, hid, device) = editable();
        let store = &fx.recv_store;
        let client = fx.receiver.client(&hid).unwrap();
        fx.host.set_device_edit(&device, false).unwrap();
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(1) }]);
        assert!(fx.receiver.flush_outbox(&hid).is_err());
        assert_eq!(store.lan_outbox_list(&hid).unwrap()[0].state, "paused");
        let off = client.poll_events(0, 1).unwrap();
        assert!(!off.edits);
        fx.host.set_device_edit(&device, true).unwrap();
        let on = client.poll_events(0, 1).unwrap();
        assert!(on.edits);
        // The phone acts on the events answer, not only on hello.
        let out = fx.receiver.note_edits(&hid, on.edits, None, None).unwrap();
        assert_eq!(out.resumed, 1);
        assert_eq!(fx.receiver.flush_outbox(&hid).unwrap().acked, 1);
    }

    /// The phone adds to a computer list before any computer confirmed edits (it picked the
    /// computer as a provisional home): the ops wait; a hello with edits off keeps them paused
    /// (`edits_off`, nothing lost); once edits are on they go out in order.
    #[test]
    fn adds_made_before_the_home_is_confirmed_wait_and_go_out_once_edits_are_allowed() {
        let fx = Fixture::new();
        fx.start();
        let rec = fx.pair();
        let hid = rec.host_id.clone();
        let store = &fx.recv_store;
        let pl = fx.host_store.create_playlist("Ortak", None).unwrap();
        let public = fx
            .host_store
            .lan_account_playlist_public(pl)
            .unwrap()
            .unwrap();
        // Paired, edits never allowed: not an account home, enqueue is refused as before.
        assert!(store.lan_account_home().unwrap().is_none());
        assert!(
            store
                .lan_outbox_enqueue(&hid, vec![LibraryOp::LikeSet { track: yt(1) }])
                .unwrap()
                .is_err()
        );
        // The picker designates the host provisionally, then queues the adds.
        store.lan_set_account_home(&hid).unwrap();
        for n in [1u32, 2, 3] {
            enqueue(
                &fx,
                &hid,
                vec![LibraryOp::EntriesAdd {
                    playlist_id: public.clone(),
                    items: vec![OpEntryAdd {
                        entry_uid: uid_n(500 + n),
                        track: yt(n),
                    }],
                    anchor: Anchor::End,
                }],
            );
        }
        // Edits are off on the computer: hello pauses (never drops) the waiting adds.
        let (hello, out) = fx.receiver.hello(&hid).unwrap();
        assert!(!hello.perms.edits && !out.edits);
        assert_eq!(out.paused, 3);
        let ops = store.lan_outbox_list(&hid).unwrap();
        assert_eq!(ops.len(), 3);
        assert!(ops.iter().all(|o| o.state == "paused"));
        assert_eq!(
            store.lan_outbox_pause_reason(&hid).unwrap().as_deref(),
            Some("edits_off")
        );
        assert!(fx.host_store.playlist_entries(pl).unwrap().is_empty());
        // The owner turns edits on: the next hello confirms the home, resumes, and the ops are
        // applied on the computer in the order they were made.
        fx.host.set_device_edit(&rec.device_id, true).unwrap();
        let (hello, out) = fx.receiver.hello(&hid).unwrap();
        assert!(hello.perms.edits && out.edits && out.is_home);
        assert_eq!(out.resumed, 3);
        assert_eq!(fx.receiver.flush_outbox(&hid).unwrap().acked, 3);
        let uids: Vec<String> = fx
            .host_store
            .playlist_entries(pl)
            .unwrap()
            .into_iter()
            .filter_map(|e| e.entry_uid)
            .collect();
        assert_eq!(uids, vec![uid_n(501), uid_n(502), uid_n(503)]);
        assert!(store.lan_outbox_list(&hid).unwrap().is_empty());
    }

    /// Ops sent before any hello and refused with `edits_off` were never applied: the owner can
    /// drop them (they count as discardable although they left the phone once), after which
    /// another computer that allows edits becomes the account home.
    #[test]
    fn refused_ops_of_an_unproven_home_can_be_discarded_and_another_computer_takes_over() {
        let fx = Fixture::new();
        fx.start();
        let rec = fx.pair();
        let hid = rec.host_id.clone();
        let store = &fx.recv_store;
        let pl = fx.host_store.create_playlist("Ortak", None).unwrap();
        let public = fx
            .host_store
            .lan_account_playlist_public(pl)
            .unwrap()
            .unwrap();
        store.lan_set_account_home(&hid).unwrap();
        enqueue(
            &fx,
            &hid,
            vec![LibraryOp::EntriesAdd {
                playlist_id: public,
                items: vec![OpEntryAdd {
                    entry_uid: uid_n(601),
                    track: yt(1),
                }],
                anchor: Anchor::End,
            }],
        );
        // Sent before any hello: the computer refuses (edits off) without applying anything.
        assert!(fx.receiver.flush_outbox(&hid).is_err());
        let ops = store.lan_outbox_list(&hid).unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].state, "paused");
        assert_eq!(ops[0].last_error.as_deref(), Some("edits_off"));
        assert!(fx.host_store.playlist_entries(pl).unwrap().is_empty());
        assert_eq!(store.lan_outbox_discardable(&hid), 1);
        assert!(store.lan_outbox_stranded(&hid));
        // Another computer that allows edits cannot take over while those ops wait.
        let other = "44444444-4444-4444-8444-444444444444";
        store
            .lan_host_put(&flowy_store::LanHostRecord {
                host_id: other.into(),
                label: "PC2".into(),
                address: "10.0.0.9".into(),
                port: 1,
                fingerprint: String::new(),
                device_id: "dev-other".into(),
                paired_at: 0,
                active_snapshot: None,
                catalog_revision: 0,
                refreshed_at: None,
                stale: false,
            })
            .unwrap();
        fx.receiver.note_edits(other, true, None, None).unwrap();
        assert_eq!(
            store.lan_account_home().unwrap().as_deref(),
            Some(hid.as_str())
        );
        // The owner discards them explicitly; the next grant makes the other computer the home.
        assert_eq!(store.lan_outbox_discard_unsent(&hid).unwrap(), 1);
        assert!(store.lan_outbox_list(&hid).unwrap().is_empty());
        let out = fx.receiver.note_edits(other, true, None, None).unwrap();
        assert!(out.is_home);
        assert_eq!(store.lan_account_home().unwrap().as_deref(), Some(other));
        // Setting the first home is conditional: it never drops an existing one.
        assert!(!store.lan_set_account_home_if_none(&hid).unwrap());
        assert_eq!(store.lan_account_home().unwrap().as_deref(), Some(other));
    }

    /// A like made on the phone before any computer confirmed edits (the provisional home the
    /// first like designates, as list adds do): with edits off it is paused and nothing is
    /// applied; once edits are on it goes out in order, an unlike made after a like that was
    /// already sent goes after it, and the computer ends with the last word.
    #[test]
    fn a_like_made_before_the_home_is_confirmed_waits_and_goes_out_in_order() {
        let fx = Fixture::new();
        fx.start();
        let rec = fx.pair();
        let hid = rec.host_id.clone();
        let store = &fx.recv_store;
        // Not a home yet: the outbox refuses; the conditional write designates the computer.
        assert!(
            store
                .lan_outbox_enqueue(&hid, vec![LibraryOp::LikeSet { track: yt(1) }])
                .unwrap()
                .is_err()
        );
        assert!(store.lan_set_account_home_if_none(&hid).unwrap());
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(1) }]);
        // Edits off on the computer: hello pauses the like, nothing is applied.
        let (hello, out) = fx.receiver.hello(&hid).unwrap();
        assert!(!hello.perms.edits && !out.edits);
        assert_eq!(out.paused, 1);
        assert_eq!(store.lan_outbox_list(&hid).unwrap()[0].state, "paused");
        assert!(fx.host_store.liked().unwrap().is_empty());
        // Edits on: the home is confirmed, the like resumes and is applied.
        fx.host.set_device_edit(&rec.device_id, true).unwrap();
        let (_, out) = fx.receiver.hello(&hid).unwrap();
        assert!(out.edits && out.is_home);
        assert_eq!(out.resumed, 1);
        assert_eq!(fx.receiver.flush_outbox(&hid).unwrap().acked, 1);
        assert_eq!(fx.host_store.liked().unwrap().len(), 1);
        // Like 2 leaves the phone but its answer is lost; the unlike made meanwhile must not
        // overtake it (nor fold into it): both go in the order they were made.
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(2) }]);
        let taken = store.lan_outbox_take_batch(&hid, 50, 1 << 20).unwrap();
        assert_eq!(taken.len(), 1);
        store
            .lan_outbox_retry_later(&hid, &[taken[0].op_id.clone()], false, true)
            .unwrap();
        enqueue(&fx, &hid, vec![LibraryOp::LikeUnset { track: key(2) }]);
        let kinds: Vec<String> = store
            .lan_outbox_list(&hid)
            .unwrap()
            .into_iter()
            .map(|o| o.kind)
            .collect();
        assert_eq!(kinds, ["like_set", "like_unset"], "no folding after a send");
        // The lost one waits out its short network backoff, then both go together.
        for _ in 0..120 {
            if fx.receiver.flush_outbox(&hid).is_ok_and(|r| r.acked > 0) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let ids: Vec<String> = fx
            .host_store
            .liked()
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, vec![yt_id(1)], "like 2 was undone, like 1 stays");
    }

    /// 0.5.1 review D1: a send whose answer was lost may be applied; when edits are then turned
    /// off the paused op is not offered as "not applied" for the owner to drop, and once edits
    /// are on again the computer answers `already_applied` (the like exists exactly once).
    #[test]
    fn an_op_whose_answer_was_lost_is_not_discardable_after_edits_go_off() {
        let fx = Fixture::new();
        fx.start();
        let rec = fx.pair();
        let hid = rec.host_id.clone();
        let store = &fx.recv_store;
        assert!(store.lan_set_account_home_if_none(&hid).unwrap());
        // A never-sent op of the same unproven home stays discardable next to it.
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(1) }]);
        // The first send reaches the computer (edits on), but its answer never comes back.
        fx.host.set_device_edit(&rec.device_id, true).unwrap();
        let taken = store.lan_outbox_take_batch(&hid, 50, 1 << 20).unwrap();
        assert_eq!(taken.len(), 1);
        let client = fx.receiver.client(&hid).unwrap();
        let cid = store.lan_client_id(&hid).unwrap();
        client
            .post_ops(&OpsRequestBody {
                client_id: cid,
                acked_through: 0,
                ops: taken.iter().map(|o| o.raw.clone()).collect(),
            })
            .unwrap();
        assert_eq!(fx.host_store.liked().unwrap().len(), 1);
        store
            .lan_outbox_retry_later(&hid, &[taken[0].op_id.clone()], false, true)
            .unwrap();
        // The owner turns edits off; the phone's hello pauses the op.
        fx.host.set_device_edit(&rec.device_id, false).unwrap();
        let (_, out) = fx.receiver.hello(&hid).unwrap();
        assert_eq!(out.paused, 1);
        let ops = store.lan_outbox_list(&hid).unwrap();
        assert_eq!(
            (ops[0].state.as_str(), ops[0].last_error.as_deref()),
            ("paused", Some("edits_off"))
        );
        assert_eq!(
            store.lan_outbox_discardable(&hid),
            0,
            "the computer may have applied it"
        );
        assert!(!store.lan_outbox_stranded(&hid));
        assert_eq!(store.lan_outbox_discard_unsent(&hid).unwrap(), 0);
        assert_eq!(store.lan_outbox_list(&hid).unwrap().len(), 1);
        // Edits on again: the resent op is answered `already_applied`; one like on the computer.
        fx.host.set_device_edit(&rec.device_id, true).unwrap();
        let (_, out) = fx.receiver.hello(&hid).unwrap();
        assert_eq!(out.resumed, 1);
        let mut acked = 0;
        for _ in 0..120 {
            acked += fx.receiver.flush_outbox(&hid).map_or(0, |r| r.acked);
            if acked > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(acked, 1);
        assert_eq!(fx.host_store.liked().unwrap().len(), 1);
    }

    #[test]
    fn the_account_catalog_is_cut_at_ten_thousand_playlists() {
        let (fx, hid, _) = editable();
        let client = fx.receiver.client(&hid).unwrap();
        for i in 0..10_001 {
            fx.host_store
                .create_playlist(&format!("Liste {i}"), None)
                .unwrap();
        }
        let mut lists = 0usize;
        let mut truncated = false;
        let mut cursor: Option<String> = None;
        loop {
            let page = client
                .catalog_account(None, None, cursor.as_deref(), 1000)
                .unwrap();
            truncated |= page.truncated;
            lists += page
                .rows
                .iter()
                .filter(|r| matches!(r, flowy_lan::wire::CatalogRow::Playlist { .. }))
                .count();
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        assert!(truncated);
        assert_eq!(lists, 10_000);
    }

    /// A second paired, edit-enabled phone of the same host: `(receiver, its store, host id)`.
    fn second_phone(fx: &Fixture) -> (Arc<LanReceiver>, Store, String) {
        let (_offer, pairing) = fx.host.open_pairing().unwrap();
        let store = Store::open_in_memory().unwrap();
        let receiver = Arc::new(LanReceiver::new(
            store.clone(),
            Arc::new(MemoryTokenStore::default()),
            fx._dir.path().join("offline2"),
            ReceiverConfig {
                allow_loopback: true,
                ..ReceiverConfig::default()
            },
        ));
        let rec = receiver.pair(&pairing, "Telefon 2").unwrap();
        fx.host.set_device_edit(&rec.device_id, true).unwrap();
        let (_, out) = receiver.hello(&rec.host_id).unwrap();
        assert!(out.edits);
        receiver.refresh(&rec.host_id).unwrap();
        (receiver, store, rec.host_id)
    }

    fn mirror_lists(store: &Store, host: &str) -> Vec<(String, u32)> {
        let mut v: Vec<(String, u32)> = store
            .lan_mirror_playlists(host)
            .unwrap()
            .into_iter()
            .map(|p| (p.name, p.track_count))
            .collect();
        v.sort();
        v
    }

    #[test]
    #[allow(non_snake_case)]
    fn T14_two_phones_concurrent_edits_and_tolerant_refresh_under_load() {
        let (fx, hid, _) = editable();
        let (r2, store2, hid2) = second_phone(&fx);
        let shared = fx.host_store.create_playlist("Ortak", None).unwrap();
        fx.host_store.add_to_playlist(shared, &[track(1)]).unwrap();
        fx.receiver.refresh(&hid).unwrap();
        r2.refresh(&hid2).unwrap();
        let shared_public = fx
            .host_store
            .lan_account_playlist_public(shared)
            .unwrap()
            .unwrap();

        // Both phones edit offline: each makes its own list and both add to the shared one.
        let (l1, l2) = (uid_n(901), uid_n(902));
        enqueue(
            &fx,
            &hid,
            vec![
                LibraryOp::PlaylistCreate {
                    client_uid: l1.clone(),
                    name: "Birinci".into(),
                },
                LibraryOp::EntriesAdd {
                    playlist_id: l1.clone(),
                    items: vec![OpEntryAdd {
                        entry_uid: uid_n(11),
                        track: yt(11),
                    }],
                    anchor: Anchor::End,
                },
                LibraryOp::EntriesAdd {
                    playlist_id: shared_public.clone(),
                    items: vec![OpEntryAdd {
                        entry_uid: uid_n(12),
                        track: yt(12),
                    }],
                    anchor: Anchor::Start,
                },
            ],
        );
        store2
            .lan_outbox_enqueue(
                &hid2,
                vec![
                    LibraryOp::PlaylistCreate {
                        client_uid: l2.clone(),
                        name: "İkinci".into(),
                    },
                    LibraryOp::EntriesAdd {
                        playlist_id: l2.clone(),
                        items: vec![OpEntryAdd {
                            entry_uid: uid_n(21),
                            track: yt(21),
                        }],
                        anchor: Anchor::End,
                    },
                    LibraryOp::EntriesAdd {
                        playlist_id: shared_public.clone(),
                        items: vec![OpEntryAdd {
                            entry_uid: uid_n(22),
                            track: yt(22),
                        }],
                        anchor: Anchor::End,
                    },
                ],
            )
            .unwrap()
            .unwrap();
        // The overlay shows each phone its own new list at once, before anything was sent.
        assert!(
            mirror_lists(&fx.recv_store, &hid)
                .iter()
                .any(|(n, c)| n == "Birinci" && *c == 1)
        );
        assert!(
            !mirror_lists(&fx.recv_store, &hid)
                .iter()
                .any(|(n, _)| n == "İkinci")
        );
        fx.receiver.flush_outbox(&hid).unwrap();
        r2.flush_outbox(&hid2).unwrap();
        fx.receiver.refresh(&hid).unwrap();
        r2.refresh(&hid2).unwrap();
        // Converged: both phones see the same lists with the same sizes, and the host agrees.
        assert_eq!(
            mirror_lists(&fx.recv_store, &hid),
            mirror_lists(&store2, &hid2)
        );
        let names: Vec<String> = mirror_lists(&fx.recv_store, &hid)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert!(names.contains(&"Birinci".to_string()) && names.contains(&"İkinci".to_string()));
        let entries = |s: &Store, h: &str| -> Vec<String> {
            s.lan_mirror_playlist_entries_effective(h, &shared_public)
                .unwrap()
                .into_iter()
                .filter_map(|e| e.uid)
                .collect()
        };
        let a = entries(&fx.recv_store, &hid);
        assert_eq!(a, entries(&store2, &hid2));
        assert_eq!(a.len(), 3);
        assert_eq!(a.first(), Some(&uid_n(12)), "the Start add is first");
        assert_eq!(a.last(), Some(&uid_n(22)), "the End add is last");
        assert_eq!(
            fx.recv_store.lan_outbox_summary(&hid).unwrap().waiting,
            0,
            "nothing is left in the outbox"
        );

        // A multi-page refresh under heavy writes ends (never a stale cursor, no livelock).
        let client = fx.receiver.client(&hid).unwrap();
        for i in 0..30 {
            fx.host_store
                .create_playlist_with_tracks(&format!("Yük {i}"), None, &[track(100 + i)])
                .unwrap();
        }
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        let mut seen = 0usize;
        loop {
            let page = client
                .catalog_account(None, None, cursor.as_deref(), 4)
                .unwrap();
            pages += 1;
            assert!(pages < 200, "the walk must end");
            // Every page a write lands: a new list and a removed one.
            let pl = fx
                .host_store
                .create_playlist(&format!("Yazım {pages}"), None)
                .unwrap();
            fx.host_store
                .add_to_playlist(pl, &[track(300 + pages)])
                .unwrap();
            seen += page
                .rows
                .iter()
                .filter(|r| matches!(r, flowy_lan::wire::CatalogRow::Playlist { .. }))
                .count();
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        assert!(seen >= 30);
    }

    #[test]
    #[allow(non_snake_case)]
    fn T14b_incremental_refresh_copies_untouched_lists_and_falls_back_to_full() {
        let (fx, hid, _) = editable();
        for i in 0..6u32 {
            let tracks: Vec<Track> = (0..3).map(|k| track(i * 10 + k)).collect();
            fx.host_store
                .create_playlist_with_tracks(&format!("Liste {i}"), None, &tracks)
                .unwrap();
        }
        // Lists must be older than the refresh that records the token.
        std::thread::sleep(Duration::from_millis(1100));
        let first = fx.receiver.refresh(&hid).unwrap();
        assert_eq!(first.copied_lists, 0, "the first refresh is a full one");
        std::thread::sleep(Duration::from_millis(1100));
        // One list changes, the rest stays: the next refresh copies the others.
        let touched = fx.host_store.playlists().unwrap()[2].id;
        fx.host_store
            .add_to_playlist(touched, &[track(900)])
            .unwrap();
        let before = mirror_lists(&fx.recv_store, &hid);
        let second = fx.receiver.refresh(&hid).unwrap();
        assert!(!second.unchanged);
        assert_eq!(second.copied_lists, 5, "{second:?}");
        let after = mirror_lists(&fx.recv_store, &hid);
        assert_ne!(before, after);
        assert_eq!(after.iter().map(|(_, c)| *c).sum::<u32>(), 19);
        // Every list still has all its entries after the copy.
        for p in fx.recv_store.lan_mirror_playlists(&hid).unwrap() {
            let n = fx
                .recv_store
                .lan_mirror_playlist_entries_effective(&hid, &p.playlist_id)
                .unwrap()
                .len();
            assert_eq!(n as u32, p.track_count, "{}", p.name);
        }
        // A token that does not belong to this host state is treated as a full refresh.
        fx.recv_store
            .lan_scan_token_put(&hid, "1-999999", false, 1_700_000_000);
        std::thread::sleep(Duration::from_millis(1100));
        fx.host_store
            .add_to_playlist(touched, &[track(901)])
            .unwrap();
        let third = fx.receiver.refresh(&hid).unwrap();
        assert_eq!(third.copied_lists, 0, "{third:?}");
    }

    fn mig_env() -> flowy_store::MigEnv {
        fn valid(id: &str) -> bool {
            id.len() == 11
        }
        flowy_store::MigEnv {
            valid_video_id: valid,
        }
    }

    /// Sends everything the phone has queued, until nothing is left (the sender loop).
    fn drain(fx: &Fixture, hid: &str, peak: &mut (i64, i64)) {
        for _ in 0..400 {
            let rep = fx.recv_store.lan_migration_pump(&mig_env()).unwrap();
            let s = fx.recv_store.lan_outbox_summary(hid).unwrap();
            let waiting = i64::try_from(s.waiting + s.paused + s.failed).unwrap();
            peak.0 = peak.0.max(waiting);
            let bytes: i64 = fx
                .recv_store
                .lan_outbox_list(hid)
                .unwrap()
                .iter()
                .map(|o| i64::try_from(serde_json::to_string(&o.raw).unwrap().len()).unwrap())
                .sum();
            peak.1 = peak.1.max(bytes);
            let sent = fx.receiver.flush_outbox(hid).unwrap();
            if rep.ops == 0 && !rep.finished && sent.acked == 0 && waiting == 0 {
                break;
            }
        }
    }

    #[test]
    #[allow(non_snake_case)]
    fn T15_chunked_likes_import_exceeding_outbox_cap_and_restart_resume() {
        let (fx, hid, _) = editable();
        // 5 200 likes: far more than the outbox may hold (2 000 ops / 4 MiB) if sent as ops of
        // one song each, and 104 chunks of 50.
        for n in 0..5_200u32 {
            fx.recv_store.like(&track(n)).unwrap();
        }
        let list_tracks: Vec<Track> = (6_000..6_120).map(track).collect();
        fx.recv_store
            .create_playlist_with_tracks("Uzun", None, &list_tracks)
            .unwrap();
        let preview = fx
            .recv_store
            .lan_migration_preview(&hid, &mig_env())
            .unwrap();
        assert_eq!(preview.likes_transferable, 5_200);
        assert_eq!(preview.playlists.len(), 1);
        let choice = flowy_store::MigSelection {
            include_likes: true,
            playlists: vec![(preview.playlists[0].local_id, false)],
        };
        let job = fx
            .recv_store
            .lan_migration_start(&hid, &choice, &mig_env())
            .unwrap();
        assert_eq!(job.total_items, 5_320);
        // A second job while one runs is refused.
        assert!(
            fx.recv_store
                .lan_migration_start(&hid, &choice, &mig_env())
                .is_err()
        );

        // The pacer alone never fills the outbox, whatever the sender does or does not.
        let r = fx.recv_store.lan_migration_pump(&mig_env()).unwrap();
        assert!(r.ops > 0 && !r.finished);
        let s = fx.recv_store.lan_outbox_summary(&hid).unwrap();
        assert!(s.waiting <= 101, "{s:?}");
        let before_restart = fx.recv_store.lan_outbox_list(&hid).unwrap().len();
        // Half way: the app "restarts": nothing but the database is left. The same ops are not
        // queued twice and the job goes on from where it was.
        let mut peak = (0i64, 0i64);
        for _ in 0..1 {
            fx.recv_store.lan_migration_pump(&mig_env()).unwrap();
            fx.receiver.flush_outbox(&hid).unwrap();
        }
        let mid = fx.recv_store.lan_migration_state().unwrap().unwrap();
        assert!(
            mid.enqueued_items > 0 && mid.enqueued_items < mid.total_items,
            "{mid:?}"
        );
        assert!(before_restart > 0);
        fx.recv_store.lan_outbox_recover().unwrap();
        drain(&fx, &hid, &mut peak);
        let done = fx.recv_store.lan_migration_state().unwrap().unwrap();
        assert_eq!(done.state, "done");
        assert_eq!(done.enqueued_items, done.total_items);
        assert!(peak.0 <= 102, "outbox peak {peak:?}");
        assert!(peak.1 < 512 * 1024 + 70 * 1024, "outbox bytes {peak:?}");
        assert_eq!(fx.host_store.liked().unwrap().len(), 5_200);
        let uzun: Vec<_> = fx
            .host_store
            .playlists()
            .unwrap()
            .into_iter()
            .filter(|p| p.name == "Uzun")
            .collect();
        assert_eq!(uzun.len(), 1);
        assert_eq!(
            fx.host_store.playlist_entries(uzun[0].id).unwrap().len(),
            120
        );

        // A run that starts from zero again (the progress was lost) repeats the very same ids:
        // the host answers `already_applied` and nothing is made twice.
        fx.recv_store.lan_migration_reset_flag().unwrap();
        fx.recv_store
            .lan_migration_start(&hid, &choice, &mig_env())
            .unwrap();
        drain(&fx, &hid, &mut peak);
        assert_eq!(fx.host_store.liked().unwrap().len(), 5_200);
        assert_eq!(
            fx.host_store
                .playlists()
                .unwrap()
                .iter()
                .filter(|p| p.name.starts_with("Uzun"))
                .count(),
            1
        );
        assert_eq!(
            fx.host_store.playlist_entries(uzun[0].id).unwrap().len(),
            120
        );
    }

    #[test]
    #[allow(non_snake_case)]
    fn T16_migration_lan_to_host_local_partial_skip_unselected_suffix_and_global_flag() {
        let (fx, hid, _) = editable();
        let host_track = fx.published[0].0.clone();
        let lan_track = |host: &str, id: &str| Track {
            provider: flowy_store::LAN_PROVIDER.into(),
            id: format!("{host}_{id}"),
            title: "Bilgisayar şarkısı".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        let phone_file = Track {
            provider: "local".into(),
            id: "telefon-dosyasi".into(),
            title: "Telefon dosyası".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        let foreign = lan_track(&uid_n(77), &uid_n(78));
        // The computer already has "Yol" and "Yol (Telefon)".
        fx.host_store.create_playlist("Yol", None).unwrap();
        fx.host_store
            .create_playlist("Yol (Telefon)", None)
            .unwrap();
        fx.receiver.refresh(&hid).unwrap();
        // Phone side: a partly transferable list, a list with nothing transferable, likes.
        fx.recv_store
            .create_playlist_with_tracks(
                "Yol",
                None,
                &[
                    lan_track(&hid, &host_track),
                    track(5),
                    phone_file.clone(),
                    foreign.clone(),
                ],
            )
            .unwrap();
        fx.recv_store
            .create_playlist_with_tracks("Yalnız telefon", None, std::slice::from_ref(&phone_file))
            .unwrap();
        fx.recv_store.like(&phone_file).unwrap();
        fx.recv_store.like(&foreign).unwrap();
        fx.recv_store.like(&track(9)).unwrap();
        assert!(fx.recv_store.lan_migration_due());

        let preview = fx
            .recv_store
            .lan_migration_preview(&hid, &mig_env())
            .unwrap();
        assert_eq!(
            preview.playlists.len(),
            1,
            "no empty list for the 0-transferable one"
        );
        assert_eq!(preview.skipped, vec!["Yalnız telefon".to_string()]);
        assert_eq!(preview.playlists[0].transferable, 2);
        assert_eq!(preview.playlists[0].target_name, "Yol (Telefon 2)");
        assert_eq!(preview.likes_total, 3);
        assert_eq!(preview.likes_transferable, 1);
        assert_eq!(preview.stays_on_phone(), 2 + 2);
        // Only the list is chosen: likes stay out.
        fx.recv_store
            .lan_migration_start(
                &hid,
                &flowy_store::MigSelection {
                    include_likes: false,
                    playlists: vec![(preview.playlists[0].local_id, false)],
                },
                &mig_env(),
            )
            .unwrap();
        let mut peak = (0, 0);
        drain(&fx, &hid, &mut peak);

        let lists = fx.host_store.playlists().unwrap();
        assert!(!lists.iter().any(|p| p.name == "Yalnız telefon"));
        let made = lists.iter().find(|p| p.name == "Yol (Telefon 2)").unwrap();
        let entries = fx.host_store.playlist_entries(made.id).unwrap();
        assert_eq!(entries.len(), 2, "the host file and the YouTube song only");
        assert!(entries.iter().any(|e| e.track.id == "abcdefg0005"));
        assert!(
            entries.iter().any(
                |e| e.track.provider == flowy_store::LOCAL_PROVIDER || e.track.id == host_track
            ),
            "the computer's own file became a host_local entry: {entries:?}"
        );
        assert_eq!(
            fx.host_store.liked().unwrap().len(),
            0,
            "unselected likes do not go"
        );
        // What stays is still on the phone and visible; the flag is phone-wide.
        assert_eq!(fx.recv_store.liked().unwrap().len(), 3);
        assert!(
            fx.recv_store
                .playlists()
                .unwrap()
                .iter()
                .any(|p| p.name == "Yalnız telefon")
        );
        assert!(
            fx.recv_store
                .playlists()
                .unwrap()
                .iter()
                .any(|p| p.name == "Yol"),
            "a list with songs that stay is not hidden"
        );
        assert!(!fx.recv_store.lan_migration_due());
        // Nothing was hidden: the one list that moved still has songs that stay on the phone.
        fx.receiver.refresh(&hid).unwrap();
        assert_eq!(fx.recv_store.lan_migration_sweep(&hid).unwrap(), 0);
        assert_eq!(fx.recv_store.lan_migration_hidden_count(), 0);
        // The account moves to a second computer: the wizard does not come back by itself.
        let host2 = uid_n(4242);
        fx.recv_store.lan_set_account_home(&host2).ok();
        assert!(!fx.recv_store.lan_migration_due());
    }

    #[test]
    #[allow(non_snake_case)]
    fn T16b_whole_lists_are_hidden_only_after_the_computer_shows_them_and_can_come_back() {
        let (fx, hid, _) = editable();
        fx.recv_store
            .create_playlist_with_tracks("Hepsi", None, &[track(1), track(2), track(3)])
            .unwrap();
        let preview = fx
            .recv_store
            .lan_migration_preview(&hid, &mig_env())
            .unwrap();
        // The wizard's default: a separate list (no merge into a same-named one).
        fx.recv_store
            .lan_migration_start(
                &hid,
                &flowy_store::MigSelection {
                    include_likes: false,
                    playlists: vec![(preview.playlists[0].local_id, false)],
                },
                &mig_env(),
            )
            .unwrap();
        // Everything is queued but the computer has not answered: the list stays visible.
        for _ in 0..10 {
            fx.recv_store.lan_migration_pump(&mig_env()).unwrap();
        }
        assert!(fx.recv_store.lan_outbox_summary(&hid).unwrap().waiting > 0);
        assert_eq!(fx.recv_store.lan_migration_sweep(&hid).unwrap(), 0);
        let visible = |fx: &Fixture| {
            fx.recv_store
                .playlists()
                .unwrap()
                .iter()
                .any(|p| p.name == "Hepsi")
        };
        assert!(visible(&fx));
        // The computer takes the ops and the next mirror shows them: now it is hidden.
        let mut peak = (0, 0);
        drain(&fx, &hid, &mut peak);
        fx.receiver.refresh(&hid).unwrap();
        assert_eq!(fx.recv_store.lan_migration_sweep(&hid).unwrap(), 1);
        assert!(!visible(&fx));
        assert_eq!(fx.recv_store.lan_migration_hidden_count(), 1);
        // "Yeniden göster" brings it back and it stays visible.
        assert_eq!(fx.recv_store.lan_migration_unhide().unwrap(), 1);
        assert!(visible(&fx));
        assert_eq!(fx.recv_store.lan_migration_sweep(&hid).unwrap(), 0);
        assert!(visible(&fx));
    }

    /// H-04: an add the computer applied, given up on the phone without a readable answer. While
    /// its outcome is unknown nothing the phone sends lets the computer forget it, so sending it
    /// again later does not bring back a song the owner removed meanwhile.
    #[test]
    fn a_given_up_op_with_an_unknown_outcome_is_never_applied_twice() {
        let (fx, hid, _) = editable();
        let store = &fx.recv_store;
        let pl = fx.host_store.create_playlist("Orta", None).unwrap();
        let public = fx
            .host_store
            .lan_account_playlist_public(pl)
            .unwrap()
            .unwrap();
        fx.receiver.refresh(&hid).unwrap();
        enqueue(
            &fx,
            &hid,
            vec![LibraryOp::EntriesAdd {
                playlist_id: public,
                items: vec![OpEntryAdd {
                    entry_uid: uid_n(701),
                    track: yt(1),
                }],
                anchor: Anchor::End,
            }],
        );
        let post = |acked: i64| {
            let taken = store.lan_outbox_take_batch(&hid, 50, 1 << 20).unwrap();
            let ids: Vec<String> = taken.iter().map(|o| o.op_id.clone()).collect();
            fx.receiver
                .client(&hid)
                .unwrap()
                .post_ops(&OpsRequestBody {
                    client_id: store.lan_client_id(&hid).unwrap(),
                    acked_through: acked,
                    ops: taken.into_iter().map(|o| o.raw).collect(),
                })
                .unwrap();
            ids
        };
        let ids = post(0);
        // Too many unreadable answers: given up.
        for _ in 0..flowy_store::MAX_ATTEMPTS {
            store
                .lan_outbox_retry_later(&hid, &ids, true, true)
                .unwrap();
            // (the backoff is skipped: the row is simply marked in flight again)
            store.lan_outbox_mark_sending_for_test(&ids[0]);
        }
        assert_eq!(store.lan_outbox_list(&hid).unwrap()[0].state, "failed");
        assert!(store.lan_outbox_has_unconfirmed_sent(&hid, &[]).unwrap());
        // Other edits go through and are confirmed, twice, so the confirmed sequence moves on.
        for n in 2..4 {
            enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(n) }]);
            assert_eq!(fx.receiver.flush_outbox(&hid).unwrap().acked, 1);
        }
        // The owner removes the song on the computer; the phone tries the old op again, and
        // that answer is lost as well before the next try gets through.
        assert_eq!(fx.host_store.playlist_entries(pl).unwrap().len(), 1);
        fx.host_store
            .remove_tracks_from_playlist(pl, &[track(1)])
            .unwrap();
        assert_eq!(store.lan_outbox_retry_failed(&hid).unwrap(), 1);
        let again = store.lan_outbox_take_batch(&hid, 50, 1 << 20).unwrap();
        assert_eq!(again[0].op_id, ids[0]);
        assert!(
            store.lan_outbox_has_unconfirmed_sent(&hid, &ids).unwrap(),
            "also while it is in the batch being sent"
        );
        store
            .lan_outbox_retry_later(&hid, &ids, false, true)
            .unwrap();
        for _ in 0..120 {
            if fx.receiver.flush_outbox(&hid).is_ok_and(|r| r.acked > 0) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(fx.host_store.playlist_entries(pl).unwrap().is_empty());
        // Settled: the log may be pruned again.
        assert!(!store.lan_outbox_has_unconfirmed_sent(&hid, &[]).unwrap());
    }

    /// M-02: 0.5.1/0.5.2 stopped in the middle of a list it was making; the user then moved a
    /// song that had not left to the front. The job goes on by what really left.
    #[test]
    #[allow(non_snake_case)]
    fn T16f_a_half_sent_create_job_of_an_older_build_loses_no_song_after_a_reorder() {
        let (fx, hid, _) = editable();
        let n = 3_400u32;
        let tracks: Vec<Track> = (0..n).map(track).collect();
        let local = fx
            .recv_store
            .create_playlist_with_tracks("Yarım", None, &tracks)
            .unwrap();
        fx.recv_store
            .lan_migration_start(
                &hid,
                &flowy_store::MigSelection {
                    include_likes: false,
                    playlists: vec![(local, false)],
                },
                &mig_env(),
            )
            .unwrap();
        fx.recv_store.lan_migration_pump(&mig_env()).unwrap();
        let mid = fx.recv_store.lan_migration_state().unwrap().unwrap();
        assert!(mid.enqueued_items > 0 && mid.enqueued_items < i64::from(n));
        fx.recv_store.lan_migration_rewrite_as_legacy().unwrap();
        // One unsent song to the front, one sent song to the very end.
        let mut order: Vec<i64> = vec![i64::from(n) - 1];
        order.extend(1..i64::from(n) - 1);
        order.push(0);
        fx.recv_store.reorder_playlist(local, &order).unwrap();
        drain(&fx, &hid, &mut (0, 0));
        let made = fx
            .host_store
            .playlists()
            .unwrap()
            .into_iter()
            .find(|p| p.name == "Yarım")
            .unwrap();
        let ids: Vec<String> = fx
            .host_store
            .playlist_entries(made.id)
            .unwrap()
            .into_iter()
            .map(|e| e.track.id)
            .collect();
        let unique: std::collections::HashSet<&String> = ids.iter().collect();
        assert_eq!((ids.len(), unique.len()), (n as usize, n as usize));
    }

    /// M-03: a song skipped in a merge because a waiting add seemed to bring it, and that add
    /// never arrived: the local list stays until the computer really holds every song.
    #[test]
    #[allow(non_snake_case)]
    fn T16g_a_merged_list_is_hidden_only_when_the_skipped_songs_are_there_too() {
        let (fx, hid, _) = editable();
        let store = &fx.recv_store;
        let orta = fx.host_store.create_playlist("Orta", None).unwrap();
        fx.receiver.refresh(&hid).unwrap();
        let target = fx
            .host_store
            .lan_account_playlist_public(orta)
            .unwrap()
            .unwrap();
        let waiting = store
            .lan_outbox_enqueue(
                &hid,
                vec![LibraryOp::EntriesAdd {
                    playlist_id: target,
                    items: vec![OpEntryAdd {
                        entry_uid: uid_n(801),
                        track: yt(5),
                    }],
                    anchor: Anchor::End,
                }],
            )
            .unwrap()
            .unwrap();
        let local = store
            .create_playlist_with_tracks("Orta", None, &[track(5), track(6)])
            .unwrap();
        store
            .lan_migration_start(
                &hid,
                &flowy_store::MigSelection {
                    include_likes: false,
                    playlists: vec![(local, true)],
                },
                &mig_env(),
            )
            .unwrap();
        assert!(store.lan_outbox_cancel(&hid, &waiting[0]).unwrap());
        drain(&fx, &hid, &mut (0, 0));
        fx.receiver.refresh(&hid).unwrap();
        assert_eq!(fx.host_store.playlist_entries(orta).unwrap().len(), 1);
        assert_eq!(store.lan_migration_sweep(&hid).unwrap(), 0);
        assert!(store.playlists().unwrap().iter().any(|p| p.id == local));
        // The missing song arrives some other way: now it may go.
        fx.host_store.add_to_playlist(orta, &[track(5)]).unwrap();
        fx.receiver.refresh(&hid).unwrap();
        assert_eq!(store.lan_migration_sweep(&hid).unwrap(), 1);
    }

    /// 0.5.0 review Y-L4: in merge mode the songs the computer already holds are skipped by
    /// their local entry id, not their position: reordering the phone's list while the job runs
    /// cannot make a song the computer lacks vanish or the one it has go twice.
    #[test]
    #[allow(non_snake_case)]
    fn T16c_a_merge_skips_by_entry_not_by_position_when_the_list_is_reordered() {
        let (fx, hid, _) = editable();
        let orta = fx.host_store.create_playlist("Orta", None).unwrap();
        fx.host_store.add_to_playlist(orta, &[track(5)]).unwrap();
        fx.receiver.refresh(&hid).unwrap();
        let local = fx
            .recv_store
            .create_playlist_with_tracks("Orta", None, &[track(5), track(6)])
            .unwrap();
        let preview = fx
            .recv_store
            .lan_migration_preview(&hid, &mig_env())
            .unwrap();
        let p = preview
            .playlists
            .iter()
            .find(|p| p.existing.is_some())
            .unwrap();
        fx.recv_store
            .lan_migration_start(
                &hid,
                &flowy_store::MigSelection {
                    include_likes: false,
                    playlists: vec![(p.local_id, true)],
                },
                &mig_env(),
            )
            .unwrap();
        // The user reorders while the job is queued: the already-present song now sits where
        // the missing one was.
        fx.recv_store.reorder_playlist(local, &[1, 0]).unwrap();
        let mut peak = (0, 0);
        drain(&fx, &hid, &mut peak);
        let ids: Vec<String> = fx
            .host_store
            .playlist_entries(orta)
            .unwrap()
            .into_iter()
            .map(|e| e.track.id)
            .collect();
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert_eq!(ids.iter().filter(|i| **i == yt_id(5)).count(), 1, "{ids:?}");
        assert_eq!(ids.iter().filter(|i| **i == yt_id(6)).count(), 1, "{ids:?}");
    }

    /// 0.5.2 review M5: the order of a list is frozen when its sending starts; a song moved to
    /// the front after the first chunk left (the cursor is past its old place) is still sent
    /// exactly once.
    #[test]
    #[allow(non_snake_case)]
    fn T16d_a_reorder_between_chunks_neither_skips_nor_repeats_a_song() {
        let (fx, hid, _) = editable();
        let tracks: Vec<Track> = (0..6_000).map(track).collect();
        let local = fx
            .recv_store
            .create_playlist_with_tracks("Uzun sıra", None, &tracks)
            .unwrap();
        let preview = fx
            .recv_store
            .lan_migration_preview(&hid, &mig_env())
            .unwrap();
        fx.recv_store
            .lan_migration_start(
                &hid,
                &flowy_store::MigSelection {
                    include_likes: false,
                    playlists: vec![(preview.playlists[0].local_id, false)],
                },
                &mig_env(),
            )
            .unwrap();
        let r = fx.recv_store.lan_migration_pump(&mig_env()).unwrap();
        assert!(r.ops > 0 && !r.finished);
        let mid = fx.recv_store.lan_migration_state().unwrap().unwrap();
        assert!(mid.enqueued_items > 0 && mid.enqueued_items < mid.total_items);
        // The last song (not queued yet) goes to the very front.
        let n = 6_000i64;
        let mut order: Vec<i64> = vec![n - 1];
        order.extend(0..n - 1);
        fx.recv_store.reorder_playlist(local, &order).unwrap();
        let mut peak = (0, 0);
        drain(&fx, &hid, &mut peak);
        let made: Vec<_> = fx
            .host_store
            .playlists()
            .unwrap()
            .into_iter()
            .filter(|p| p.name == "Uzun sıra")
            .collect();
        assert_eq!(made.len(), 1);
        let ids: Vec<String> = fx
            .host_store
            .playlist_entries(made[0].id)
            .unwrap()
            .into_iter()
            .map(|e| e.track.id)
            .collect();
        let unique: std::collections::HashSet<&String> = ids.iter().collect();
        assert_eq!((ids.len(), unique.len()), (6_000, 6_000));
        assert!(ids.contains(&yt_id(5_999)));
    }

    /// 0.5.2 review M6: a merge job a 0.5.1 build planned by position is re-derived from what
    /// the computer holds before it goes on; the reordered list loses and repeats nothing, and
    /// the local list is not hidden while a song is missing on the computer.
    #[test]
    #[allow(non_snake_case)]
    fn T16e_a_positional_plan_from_an_older_build_is_rederived_before_it_goes_on() {
        let (fx, hid, _) = editable();
        let orta = fx.host_store.create_playlist("Eski", None).unwrap();
        fx.host_store.add_to_playlist(orta, &[track(5)]).unwrap();
        fx.receiver.refresh(&hid).unwrap();
        let local = fx
            .recv_store
            .create_playlist_with_tracks("Eski", None, &[track(5), track(6)])
            .unwrap();
        let preview = fx
            .recv_store
            .lan_migration_preview(&hid, &mig_env())
            .unwrap();
        let p = preview
            .playlists
            .iter()
            .find(|p| p.existing.is_some())
            .unwrap();
        fx.recv_store
            .lan_migration_start(
                &hid,
                &flowy_store::MigSelection {
                    include_likes: false,
                    playlists: vec![(p.local_id, true)],
                },
                &mig_env(),
            )
            .unwrap();
        // What 0.5.1 stored: "skip position 0". Then the user reordered: B A.
        fx.recv_store.lan_migration_rewrite_as_legacy().unwrap();
        fx.recv_store.reorder_playlist(local, &[1, 0]).unwrap();
        let mut peak = (0, 0);
        drain(&fx, &hid, &mut peak);
        let ids: Vec<String> = fx
            .host_store
            .playlist_entries(orta)
            .unwrap()
            .into_iter()
            .map(|e| e.track.id)
            .collect();
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert!(
            ids.contains(&yt_id(5)) && ids.contains(&yt_id(6)),
            "{ids:?}"
        );
    }

    /// Records what the owner was shown and answers as told.
    struct Rec {
        answer: AtomicBool,
        seen: std::sync::Mutex<Vec<Option<String>>>,
    }

    impl PairApprover for Rec {
        fn approve(&self, r: &flowy_lan::PairApproval) -> bool {
            self.seen.lock().unwrap().push(r.replaces.clone());
            self.answer.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn a_stolen_client_id_revokes_nobody_unless_the_owner_approves_a_dialog_naming_the_victim() {
        let rec = Arc::new(Rec {
            answer: AtomicBool::new(true),
            seen: Default::default(),
        });
        let fx = Fixture::with(
            HostConfig {
                allow_loopback: true,
                revision_recheck: Duration::ZERO,
                pair_window: Duration::from_secs(60),
                approve_timeout: Duration::from_secs(5),
                stall_timeout: Duration::from_secs(5),
                admit_delay: Duration::ZERO,
            },
            rec.clone(),
            &[10],
        );
        fx.start();
        let victim = fx.pair();
        let stolen = fx.recv_store.lan_client_id(&victim.host_id).unwrap();
        assert_eq!(rec.seen.lock().unwrap().as_slice(), &[None]);
        let state = |id: &str| {
            fx.host_store
                .lan_devices()
                .unwrap()
                .into_iter()
                .find(|d| d.device_id == id)
                .unwrap()
        };
        let attacker = |label: &str| {
            let (_o, s) = fx.host.open_pairing().unwrap();
            let p = flowy_lan::wire::PairingString::parse(&s).unwrap();
            LanClient::new(&fx.endpoint(), None)
                .unwrap()
                .pair_with(&p.code, label, Some(&stolen))
        };
        // The owner declines: nothing changes, and no pending state is left behind.
        rec.answer.store(false, Ordering::SeqCst);
        assert!(attacker("Saldırgan").is_err());
        assert_eq!(
            rec.seen.lock().unwrap().last().unwrap().as_deref(),
            Some(victim_label(&fx, &victim.device_id).as_str()),
            "the dialog names the device that would be replaced"
        );
        assert_eq!(state(&victim.device_id).state, "active");
        assert_eq!(fx.host_store.lan_devices().unwrap().len(), 1);
        // A new device that announces the identity, hello or not, takes nothing either.
        rec.answer.store(true, Ordering::SeqCst);
        let resp = attacker("Saldırgan").unwrap();
        // The owner approved a dialog that named the victim: only then is it revoked, in the
        // same write that registered the new device (which holds the identity at once).
        assert_eq!(state(&victim.device_id).state, "revoked");
        assert_eq!(
            state(&resp.device_id).client_id.as_deref(),
            Some(stolen.as_str())
        );
        assert!(rec.seen.lock().unwrap().last().unwrap().is_some());
    }

    fn victim_label(fx: &Fixture, id: &str) -> String {
        fx.host_store
            .lan_devices()
            .unwrap()
            .into_iter()
            .find(|d| d.device_id == id)
            .unwrap()
            .label
    }

    #[test]
    fn the_client_identity_comes_from_a_fresh_secret_and_differs_per_host_and_install() {
        let a = Store::open_in_memory().unwrap();
        let b = Store::open_in_memory().unwrap();
        let (h1, h2) = (uid_n(1), uid_n(2));
        assert_ne!(a.lan_client_id(&h1).unwrap(), a.lan_client_id(&h2).unwrap());
        assert_ne!(a.lan_client_id(&h1).unwrap(), b.lan_client_id(&h1).unwrap());
        assert_eq!(a.lan_client_id(&h1).unwrap(), a.lan_client_id(&h1).unwrap());
        // An id an older version once sent (the old setting) is never the secret.
        let old = uid_n(99);
        a.set("lan.client_id", &old).unwrap();
        let derived = a.lan_client_id(&h1).unwrap();
        assert_ne!(derived, old);
        let c = Store::open_in_memory().unwrap();
        c.set("lan.client_id", &old).unwrap();
        assert_ne!(c.lan_client_id(&h1).unwrap(), derived);
    }

    #[test]
    fn pausing_again_updates_the_reason_of_rows_that_are_already_paused() {
        let (fx, hid, _) = editable();
        enqueue(&fx, &hid, vec![LibraryOp::LikeSet { track: yt(1) }]);
        fx.recv_store.lan_outbox_pause(&hid, "edits_off").unwrap();
        assert_eq!(
            fx.recv_store
                .lan_outbox_pause_reason(&hid)
                .unwrap()
                .as_deref(),
            Some("edits_off")
        );
        fx.recv_store.lan_outbox_pause(&hid, "revoked").unwrap();
        assert_eq!(
            fx.recv_store
                .lan_outbox_pause_reason(&hid)
                .unwrap()
                .as_deref(),
            Some("revoked")
        );
    }
}

/// Record sync (`POST /v2/sync`) between two devices over the real transport.
mod record_sync {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    use flowy_lan::SyncReport;
    use flowy_lan::wire::{CAP_SYNC_RECORDS, MAX_SYNC_RECORDS, SyncRequest};
    use flowy_store::{LanHostRecord, LibraryOp, OpTrack, SyncSince};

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

    fn songs(range: std::ops::Range<u32>) -> Vec<Track> {
        range.map(song).collect()
    }

    fn ids(store: &Store) -> Vec<String> {
        let mut v: Vec<String> = store.liked().unwrap().into_iter().map(|t| t.id).collect();
        v.sort();
        v
    }

    fn cfg(admit_ms: u64) -> HostConfig {
        HostConfig {
            allow_loopback: true,
            revision_recheck: Duration::ZERO,
            pair_window: Duration::from_secs(60),
            approve_timeout: Duration::from_secs(5),
            stall_timeout: Duration::from_secs(5),
            admit_delay: Duration::from_millis(admit_ms),
        }
    }

    /// Both databases are files, as in the product.
    fn fixture(admit_ms: u64) -> Fixture {
        let fx = Fixture::with_db(cfg(admit_ms), Arc::new(FixedApprover(true)), &[1000], true);
        fx.start();
        fx
    }

    /// Pairs, allows edits and says hello, as the application does.
    fn join(fx: &Fixture, receiver: &LanReceiver) -> LanHostRecord {
        let (_offer, s) = fx.host.open_pairing().unwrap();
        let rec = receiver.pair(&s, "Telefon").unwrap();
        fx.host.set_device_edit(&rec.device_id, true).unwrap();
        let (hello, _) = receiver.hello(&rec.host_id).unwrap();
        assert!(hello.caps.iter().any(|c| c == CAP_SYNC_RECORDS));
        rec
    }

    fn second_phone(fx: &Fixture) -> (Store, LanReceiver) {
        let store = Store::open(&fx._dir.path().join("recv2.db")).unwrap();
        let receiver = LanReceiver::new(
            store.clone(),
            Arc::new(MemoryTokenStore::default()),
            fx._dir.path().join("offline2"),
            ReceiverConfig {
                allow_loopback: true,
                ..ReceiverConfig::default()
            },
        );
        (store, receiver)
    }

    #[test]
    fn two_devices_end_with_the_same_likes_both_ways() {
        let fx = fixture(0);
        fx.host_store.like_new(&songs(0..700)).unwrap();
        fx.recv_store.like_new(&songs(690..705)).unwrap();
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.as_str();
        fx.receiver.refresh(hid).unwrap();
        let first = fx.receiver.sync_round(hid).unwrap();
        assert!(first.merged_now && first.changed);
        assert_eq!(ids(&fx.host_store).len(), 705);
        assert_eq!(ids(&fx.recv_store), ids(&fx.host_store));
        assert_eq!(fx.receiver.liked_tracks(hid).unwrap().len(), 705);
        // Phone to computer, computer to phone.
        fx.recv_store.unlike("ytmusic", &song(1).id).unwrap();
        fx.host_store.unlike("ytmusic", &song(2).id).unwrap();
        fx.host_store.like(&song(900)).unwrap();
        assert!(fx.receiver.sync_round(hid).unwrap().changed);
        assert!(!fx.host_store.is_liked("ytmusic", &song(1).id).unwrap());
        assert!(!fx.recv_store.is_liked("ytmusic", &song(2).id).unwrap());
        assert!(fx.recv_store.is_liked("ytmusic", &song(900).id).unwrap());
        assert_eq!(ids(&fx.recv_store), ids(&fx.host_store));
        // Nothing left to say.
        assert_eq!(fx.receiver.sync_round(hid).unwrap(), SyncReport::default());
        // The catalog no longer brings likes, and what is shown stays the same.
        fx.host_store.create_playlist("Liste", None).unwrap();
        fx.receiver.refresh(hid).unwrap();
        assert_eq!(fx.recv_store.lan_mirror_likes(hid).unwrap().len(), 0);
        assert_eq!(fx.receiver.liked_tracks(hid).unwrap().len(), 704);
    }

    #[test]
    fn events_tell_how_far_the_records_go() {
        let fx = fixture(0);
        fx.host_store.like(&song(1)).unwrap();
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.as_str();
        fx.receiver.sync_round(hid).unwrap();
        let client = fx.receiver.client(hid).unwrap();
        let seq = client.poll_events(0, 1).unwrap().sync_seq.unwrap();
        assert!(!fx.recv_store.sync_client_behind(hid, seq));
        fx.host_store.like(&song(2)).unwrap();
        let seq = client.poll_events(0, 1).unwrap().sync_seq.unwrap();
        assert!(fx.recv_store.sync_client_behind(hid, seq));
        fx.receiver.sync_round(hid).unwrap();
        assert!(!fx.recv_store.sync_client_behind(hid, seq));
        // Without a permission the counter is not told.
        fx.host.set_device_edit(&rec.device_id, false).unwrap();
        assert_eq!(client.poll_events(0, 1).unwrap().sync_seq, None);
    }

    #[test]
    fn without_the_permission_nothing_is_given_or_taken_and_the_phone_goes_back() {
        let fx = fixture(0);
        fx.host_store.like_new(&songs(0..3)).unwrap();
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.as_str();
        fx.receiver.sync_round(hid).unwrap();
        assert!(fx.recv_store.sync_likes_by_records(hid));
        let client = fx.receiver.client(hid).unwrap();
        fx.host.set_device_edit(&rec.device_id, false).unwrap();
        fx.recv_store.unlike("ytmusic", &song(0).id).unwrap();
        fx.host_store.like(&song(50)).unwrap();
        let body = SyncRequest {
            client_id: fx.recv_store.lan_client_id(hid).unwrap(),
            ..Default::default()
        };
        assert_eq!(
            client.post_sync(&body).unwrap_err(),
            LanError::Refused("sync_off".into())
        );
        fx.receiver.sync_round(hid).unwrap();
        assert!(!fx.recv_store.sync_likes_by_records(hid));
        assert!(fx.host_store.is_liked("ytmusic", &song(0).id).unwrap());
        assert!(!fx.recv_store.is_liked("ytmusic", &song(50).id).unwrap());
        // The phone keeps its own likes.
        assert_eq!(ids(&fx.recv_store).len(), 2);
        // The wider permission carries the likes too, and is taken back the same way.
        fx.host.set_device_sync(&rec.device_id, true).unwrap();
        assert!(!client.post_sync(&body).unwrap().records.is_empty());
        fx.host.set_device_sync(&rec.device_id, false).unwrap();
        assert_eq!(
            client.post_sync(&body).unwrap_err(),
            LanError::Refused("sync_off".into())
        );
        // A removed device is refused outright.
        fx.host.revoke_device(&rec.device_id).unwrap();
        assert_eq!(client.post_sync(&body).unwrap_err(), LanError::Unauthorized);
    }

    #[test]
    fn a_permission_taken_back_during_a_round_cuts_the_answer() {
        let fx = Arc::new(fixture(600));
        fx.host_store.like_new(&songs(0..5)).unwrap();
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.clone();
        let running = {
            let (fx, hid) = (fx.clone(), hid.clone());
            std::thread::spawn(move || fx.receiver.sync_round(&hid))
        };
        std::thread::sleep(Duration::from_millis(250));
        fx.host.revoke_device(&rec.device_id).unwrap();
        assert!(running.join().unwrap().is_err());
        assert_eq!(ids(&fx.recv_store).len(), 0, "yanıt kesilmedi");
        assert_eq!(ids(&fx.host_store).len(), 5);
    }

    #[test]
    fn an_older_computer_keeps_the_old_way() {
        let fx = fixture(0);
        fx.host_store.like_new(&songs(0..3)).unwrap();
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.as_str();
        let old: Vec<String> = fx
            .recv_store
            .lan_host_caps(hid)
            .into_iter()
            .filter(|c| c != CAP_SYNC_RECORDS)
            .collect();
        fx.recv_store.lan_host_caps_put(hid, &old);
        fx.receiver.refresh(hid).unwrap();
        assert_eq!(fx.receiver.sync_round(hid).unwrap(), SyncReport::default());
        assert!(!fx.recv_store.sync_likes_by_records(hid));
        // The likes come with the mirror and a phone edit goes as an operation.
        assert_eq!(fx.receiver.liked_tracks(hid).unwrap().len(), 3);
        // The computer is updated: records take over.
        fx.receiver.hello(hid).unwrap();
        assert!(fx.receiver.sync_round(hid).unwrap().merged_now);
        assert_eq!(fx.receiver.liked_tracks(hid).unwrap().len(), 3);
        // And put back to the older version: the mirror is shown again, no like is lost.
        fx.recv_store.lan_host_caps_put(hid, &old);
        assert!(fx.receiver.sync_round(hid).unwrap().changed);
        assert!(!fx.recv_store.sync_likes_by_records(hid));
        assert_eq!(fx.receiver.liked_tracks(hid).unwrap().len(), 3);
        assert_eq!(ids(&fx.host_store).len(), 3);
    }

    /// Clearing what a finished step did because a later one failed would leave the screen stale.
    #[test]
    fn a_round_that_breaks_off_reports_what_it_did() {
        let fx = Arc::new(fixture(400));
        fx.host_store.like_new(&songs(0..700)).unwrap();
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.clone();
        let running = {
            let (fx, hid) = (fx.clone(), hid.clone());
            std::thread::spawn(move || fx.receiver.sync_round(&hid))
        };
        let end = Instant::now() + Duration::from_secs(20);
        while ids(&fx.recv_store).is_empty() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        fx.host.revoke_device(&rec.device_id).unwrap();
        let report = running.join().unwrap().unwrap();
        assert!(report.changed && report.broke_off, "{report:?}");
        assert!(!report.merged_now);
    }

    #[test]
    fn a_folder_taken_back_during_a_round_cuts_the_answer() {
        let fx = Arc::new(fixture(600));
        let file = fx.published[0].0.clone();
        let track = fx.host_store.local_track(&file).unwrap().unwrap();
        fx.host_store.like(&track.to_track()).unwrap();
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.clone();
        let running = {
            let (fx, hid) = (fx.clone(), hid.clone());
            std::thread::spawn(move || fx.receiver.sync_round(&hid))
        };
        std::thread::sleep(Duration::from_millis(250));
        fx.host.set_root_published(&fx.pub_root_id, false).unwrap();
        assert!(running.join().unwrap().is_err(), "yanıt kesilmedi");
        assert_eq!(fx.recv_store.liked().unwrap().len(), 0);
    }

    /// The like of a file that comes back (a drive, a scan) goes out without an edit.
    #[test]
    fn a_file_that_is_available_again_tells_the_phones() {
        let fx = fixture(0);
        let file = fx.published[0].0.clone();
        let track = fx.host_store.local_track(&file).unwrap().unwrap();
        fx.host_store.like(&track.to_track()).unwrap();
        let scan = fx.host_store.local_begin_scan(&fx.pub_root_id).unwrap();
        fx.host_store
            .local_commit_scan(
                &fx.pub_root_id,
                scan,
                &[],
                &[],
                std::slice::from_ref(&file),
                &|| false,
            )
            .unwrap();
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.as_str();
        fx.receiver.sync_round(hid).unwrap();
        assert_eq!(fx.recv_store.liked().unwrap().len(), 0);
        let client = fx.receiver.client(hid).unwrap();
        let first = client.poll_events(0, 1).unwrap();
        fx.host_store.local_upsert_tracks(&[track]).unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        let mut since = first.seq;
        loop {
            let r = client.poll_events(since, 2).unwrap();
            since = r.seq;
            if fx.recv_store.sync_client_behind(hid, r.sync_seq.unwrap()) {
                break;
            }
            assert!(Instant::now() < end, "telefon haber almadı");
        }
        fx.receiver.sync_round(hid).unwrap();
        assert_eq!(fx.recv_store.liked().unwrap().len(), 1);
    }

    /// A computer that went back to a version without `/v2/sync`: the phone stops asking and
    /// takes the likes from the catalog again.
    #[test]
    fn a_computer_without_the_records_is_remembered_as_such() {
        let fx = fixture(0);
        fx.host_store.like_new(&songs(0..3)).unwrap();
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.as_str();
        fx.receiver.sync_round(hid).unwrap();
        assert!(fx.recv_store.sync_likes_by_records(hid));
        fx.host.refuse_v2_for_tests(true);
        assert_eq!(fx.receiver.hello(hid).unwrap_err(), LanError::NotFound);
        let caps = fx.recv_store.lan_host_caps(hid);
        assert!(!caps.is_empty() && !caps.iter().any(|c| c == CAP_SYNC_RECORDS));
        assert!(!fx.recv_store.sync_likes_by_records(hid));
        fx.host.refuse_v2_for_tests(false);
        fx.receiver.hello(hid).unwrap();
        assert!(fx.receiver.sync_round(hid).unwrap().merged_now);
        // Only the sync route is gone.
        fx.host.refuse_v2_for_tests(true);
        fx.receiver.sync_round(hid).unwrap();
        assert!(
            !fx.recv_store
                .lan_host_caps(hid)
                .iter()
                .any(|c| c == CAP_SYNC_RECORDS)
        );
        assert!(!fx.recv_store.sync_likes_by_records(hid));
        assert_eq!(ids(&fx.recv_store).len(), 3);
    }

    struct Told(std::sync::atomic::AtomicUsize);

    impl flowy_lan::LibraryEditHandler for Told {
        fn on_library_edit(&self, _: &flowy_store::LibraryEditSummary) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// The server stops while the news of a round still waits: neither that news nor any later
    /// one of the same phone is lost.
    #[test]
    fn a_restarted_server_still_tells_about_new_likes() {
        let fx = fixture(0);
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.as_str();
        fx.receiver.sync_round(hid).unwrap();
        let told = Arc::new(Told(Default::default()));
        fx.host.set_library_edit_handler(told.clone());
        let count = || told.0.load(std::sync::atomic::Ordering::SeqCst);
        let wait_for = |n: usize, what: &str| {
            let end = Instant::now() + Duration::from_secs(20);
            while count() < n {
                assert!(Instant::now() < end, "{what}");
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        fx.recv_store.like(&song(1)).unwrap();
        fx.receiver.sync_round(hid).unwrap();
        fx.host.stop().unwrap();
        fx.host.start(LOCALHOST, None).unwrap();
        wait_for(1, "durdurulurken bekleyen haber kayboldu");
        fx.recv_store.like(&song(2)).unwrap();
        fx.receiver.sync_round(hid).unwrap();
        assert!(fx.host_store.is_liked("ytmusic", &song(2).id).unwrap());
        wait_for(2, "yeniden başlayan sunucu haber vermiyor");
    }

    /// The server stops while a sync request is still being answered: what it wrote is told.
    #[test]
    fn a_server_stopped_during_a_request_still_tells_about_it() {
        let fx = Arc::new(fixture(600));
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.clone();
        fx.receiver.sync_round(&hid).unwrap();
        let told = Arc::new(Told(Default::default()));
        fx.host.set_library_edit_handler(told.clone());
        fx.recv_store.like(&song(1)).unwrap();
        let running = {
            let (fx, hid) = (fx.clone(), hid.clone());
            std::thread::spawn(move || drop(fx.receiver.sync_round(&hid)))
        };
        let end = Instant::now() + Duration::from_secs(20);
        while !fx.host_store.is_liked("ytmusic", &song(1).id).unwrap() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        fx.host.stop().unwrap();
        running.join().unwrap();
        while told.0.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(Instant::now() < end, "haber kayboldu");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Both sides say yes to sharing the listening history.
    fn share_history(fx: &Fixture, rec: &LanHostRecord) {
        fx.host.set_device_sync(&rec.device_id, true).unwrap();
        assert!(fx.recv_store.lan_set_host_sync(&rec.host_id, true).unwrap());
    }

    fn plays(store: &Store) -> usize {
        store.recent_plays(usize::MAX).unwrap().len()
    }

    fn unix_now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    #[test]
    fn listening_history_goes_both_ways_and_is_told() {
        let fx = fixture(0);
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.as_str();
        let t = unix_now();
        fx.host_store.record_play(&song(1), t - 10).unwrap();
        fx.recv_store.record_play(&song(2), t - 20).unwrap();
        fx.receiver.sync_round(hid).unwrap();
        let client = fx.receiver.client(hid).unwrap();
        assert_eq!(client.poll_events(0, 1).unwrap().sync_events_seq, None);
        assert_eq!((plays(&fx.host_store), plays(&fx.recv_store)), (1, 1));
        let told = Arc::new(Told(Default::default()));
        fx.host.set_library_edit_handler(told.clone());
        share_history(&fx, &rec);
        let seq = client.poll_events(0, 1).unwrap().sync_events_seq.unwrap();
        assert!(fx.recv_store.sync_events_behind(hid, seq));
        let r = fx.receiver.sync_round(hid).unwrap();
        assert!(r.history && !r.changed, "{r:?}");
        assert_eq!((plays(&fx.host_store), plays(&fx.recv_store)), (2, 2));
        let seq = client.poll_events(0, 1).unwrap().sync_events_seq.unwrap();
        assert!(!fx.recv_store.sync_events_behind(hid, seq));
        assert_eq!(fx.receiver.sync_round(hid).unwrap(), SyncReport::default());
        let end = Instant::now() + Duration::from_secs(20);
        while told.0.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(Instant::now() < end, "bilgisayarın ekranı haber almadı");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The computer said no while nobody told the phone: nothing is put on the wire.
    #[test]
    fn no_listening_event_is_sent_before_the_yes_of_the_computer() {
        let fx = fixture(0);
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.as_str();
        fx.receiver.sync_round(hid).unwrap();
        let t = unix_now();
        fx.recv_store.record_play(&song(1), t - 10).unwrap();
        assert!(fx.recv_store.lan_set_host_sync(hid, true).unwrap());
        assert_eq!(fx.receiver.sync_round(hid).unwrap().events_sent, 0);
        fx.host.set_device_sync(&rec.device_id, true).unwrap();
        assert_eq!(fx.receiver.sync_round(hid).unwrap().events_sent, 1);
        fx.host.set_device_sync(&rec.device_id, false).unwrap();
        fx.recv_store.record_play(&song(2), t - 5).unwrap();
        assert_eq!(fx.receiver.sync_round(hid).unwrap().events_sent, 0);
        fx.host.set_device_sync(&rec.device_id, true).unwrap();
        assert_eq!(fx.receiver.sync_round(hid).unwrap().events_sent, 1);
        assert_eq!(plays(&fx.host_store), 2);
    }

    /// The paired computer is replaced by one that gives `answer` to every sync request; returns how
    /// often it was asked.
    fn fake_computer(
        fx: &Fixture,
        rec: &LanHostRecord,
        answer: impl Fn(&SyncRequest) -> serde_json::Value + Send + 'static,
    ) -> Arc<AtomicU64> {
        let id = HostIdentity::generate().unwrap();
        let tls = id.server_config().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(AtomicU64::new(0));
        let count = asked.clone();
        std::thread::spawn(move || {
            for tcp in listener.incoming().flatten() {
                let conn = rustls::ServerConnection::new(tls.clone()).unwrap();
                let mut s = rustls::StreamOwned::new(conn, tcp);
                let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
                let body: SyncRequest = loop {
                    let n = s.read(&mut buf).unwrap();
                    assert!(n > 0, "istek yarıda kesildi");
                    got.extend_from_slice(&buf[..n]);
                    let end = got.windows(4).position(|w| w == b"\r\n\r\n");
                    if let Some(Ok(b)) = end.map(|e| serde_json::from_slice(&got[e + 4..])) {
                        break b;
                    }
                };
                count.fetch_add(1, Ordering::SeqCst);
                let answer = answer(&body).to_string();
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
                s.conn.send_close_notify();
                let _ = s.flush();
            }
        });
        fx.recv_store
            .lan_host_put(&LanHostRecord {
                port,
                fingerprint: id.fingerprint().to_string(),
                ..rec.clone()
            })
            .unwrap();
        asked
    }

    const FAKE_GEN: &str = "0b2f7c1e-7a53-4f6e-9a41-0123456789ab";

    /// A computer that promises more in every answer and never sends anything: the round ends early
    /// and says so, so the caller waits instead of asking again at once.
    #[test]
    fn a_computer_that_only_promises_more_is_asked_later() {
        let fx = fixture(0);
        let rec = join(&fx, &fx.receiver);
        fx.receiver.sync_round(&rec.host_id).unwrap();
        fx.recv_store.like(&song(1)).unwrap();
        let asked = fake_computer(&fx, &rec, |body| {
            serde_json::json!({
                "gen": FAKE_GEN,
                "next": body.since.state + 1,
                "more": true,
                "server_now_ms": unix_now() * 1000,
            })
        });
        let rep = fx.receiver.sync_round(&rec.host_id).unwrap();
        assert!(rep.more && rep.stalled && !rep.broke_off, "{rep:?}");
        // The first step carried the like, which is progress; then twenty empty ones.
        assert_eq!(asked.load(Ordering::SeqCst), 21);
    }

    /// The same with a listening event the computer never takes: sending it again is no progress.
    #[test]
    fn an_event_that_is_never_taken_is_no_progress() {
        let fx = fixture(0);
        let rec = join(&fx, &fx.receiver);
        share_history(&fx, &rec);
        fx.receiver.sync_round(&rec.host_id).unwrap();
        fx.recv_store
            .record_play(&song(1), unix_now() - 10)
            .unwrap();
        let asked = fake_computer(&fx, &rec, |body| {
            let streams: Vec<_> = body
                .streams
                .iter()
                .map(|s| {
                    serde_json::json!({
                        "name": s.name, "next": s.since + 1, "more": true, "skewed": true,
                        "last": s.since + 9,
                    })
                })
                .collect();
            serde_json::json!({
                "gen": FAKE_GEN,
                "next": body.since.state,
                "server_now_ms": unix_now() * 1000,
                "streams": streams,
            })
        });
        let rep = fx.receiver.sync_round(&rec.host_id).unwrap();
        assert!(rep.more && rep.stalled && rep.events_sent > 1, "{rep:?}");
        assert_eq!(asked.load(Ordering::SeqCst), 20);
    }

    /// The narrower permission (likes) stays: only the history stops, and the answer that was on
    /// its way with it never arrives.
    #[test]
    fn history_permission_taken_back_during_a_round_cuts_the_answer() {
        let fx = Arc::new(fixture(600));
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.clone();
        fx.receiver.sync_round(&hid).unwrap();
        fx.host_store.record_play(&song(1), unix_now()).unwrap();
        share_history(&fx, &rec);
        let running = {
            let (fx, hid) = (fx.clone(), hid.clone());
            std::thread::spawn(move || fx.receiver.sync_round(&hid))
        };
        std::thread::sleep(Duration::from_millis(250));
        fx.host.set_device_sync(&rec.device_id, false).unwrap();
        assert!(running.join().unwrap().is_err());
        assert_eq!(plays(&fx.recv_store), 0, "yanıt kesilmedi");
        fx.host_store.like(&song(5)).unwrap();
        fx.receiver.sync_round(&hid).unwrap();
        assert_eq!(plays(&fx.recv_store), 0);
        assert!(fx.recv_store.is_liked("ytmusic", &song(5).id).unwrap());
    }

    /// Years of history come in several rounds; the lock of the computer is free in between and
    /// turning the switch off on the phone ends it where it is.
    #[test]
    fn a_long_history_comes_in_rounds_and_can_be_stopped() {
        const ALL: i64 = 60_000;
        let fx = fixture(0);
        let t = unix_now() * 1000;
        let events = (0..ALL).map(|n| {
            let song = song((n % 900) as u32);
            flowy_store::ListenEvent::from_track(
                &song,
                60_000,
                t - n * 200_000,
                flowy_store::EndedReason::Completed,
                180,
            )
        });
        let go = std::sync::atomic::AtomicBool::new(false);
        fx.host_store
            .import_listen_events(events, 180, |_| {}, &go)
            .unwrap();
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.as_str();
        share_history(&fx, &rec);
        let first = fx.receiver.sync_round(hid).unwrap();
        assert!(first.more && first.history, "{first:?}");
        let some = fx.recv_store.listen_event_count().unwrap();
        assert!(some > 0 && some < ALL as u64, "{some}");
        fx.recv_store.lan_set_host_sync(hid, false).unwrap();
        assert!(!fx.receiver.sync_round(hid).unwrap().more);
        assert_eq!(fx.recv_store.listen_event_count().unwrap(), some);
        fx.recv_store.lan_set_host_sync(hid, true).unwrap();
        let (at, mut rounds) = (Instant::now(), 1);
        while fx.receiver.sync_round(hid).unwrap().more {
            rounds += 1;
        }
        println!(
            "kalan {} olay: {rounds} tur, {:?}",
            ALL as u64 - some,
            at.elapsed()
        );
        assert_eq!(fx.recv_store.listen_event_count().unwrap(), ALL as u64);
    }

    /// The whole allowance over the real HTTP path: one phone brings 50,000 likes, a second one
    /// takes them, each in one round. Prints the times (`--nocapture`).
    #[test]
    #[ignore = "uzun: 50.000 beğeni iki kez taşınır"]
    fn fifty_thousand_likes_in_one_go() {
        const ALL: u32 = 50_000;
        let fx = fixture(0);
        fx.host.set_publish_likes(true).unwrap();
        let told = Arc::new(Told(Default::default()));
        fx.host.set_library_edit_handler(told.clone());
        let named = |text: &str| flowy_plugin_api::ArtistRef {
            id: None,
            name: text.into(),
        };
        let all: Vec<Track> = (0..ALL)
            .map(|n| Track {
                id: format!("abcde{n:06}"),
                title: format!("Örnek Şarkı Adı {n} (Canlı Kayıt, Uzun Sürüm)"),
                artists: vec![named("Örnek Sanatçı"), named("Konuk Örnek Sanatçı")],
                ..song(0)
            })
            .collect();
        fx.recv_store.like_new(&all).unwrap();
        let rec = join(&fx, &fx.receiver);
        let at = Instant::now();
        let first = fx.receiver.sync_round(&rec.host_id).unwrap();
        let up = at.elapsed();
        assert!(
            first.merged_now && !first.broke_off && !first.more,
            "{first:?}"
        );
        assert_eq!(fx.host_store.liked_count().unwrap(), ALL as usize);
        let (store, second) = second_phone(&fx);
        let rec = join(&fx, &second);
        let at = Instant::now();
        let r = second.sync_round(&rec.host_id).unwrap();
        let down = at.elapsed();
        assert!(r.merged_now && !r.broke_off && !r.more, "{r:?}");
        assert_eq!(ids(&store), ids(&fx.host_store));
        assert_eq!(
            fx.receiver.sync_round(&rec.host_id).unwrap(),
            SyncReport::default()
        );
        std::thread::sleep(Duration::from_secs(3));
        let told = told.0.load(std::sync::atomic::Ordering::SeqCst);
        println!("50.000 beğeni: gönderme {up:?}, alma {down:?}, bildirim {told}");
        assert!(told as u64 <= up.as_secs() / 4 + 3, "{told} bildirim");
    }

    #[test]
    fn an_older_phone_and_a_new_one_see_the_same_likes() {
        let fx = fixture(0);
        fx.host_store.like_new(&songs(0..3)).unwrap();
        let new = join(&fx, &fx.receiver);
        fx.receiver.sync_round(&new.host_id).unwrap();
        // This one never calls `/v2/sync`: catalog and operations only.
        let (old_store, old) = second_phone(&fx);
        let old_rec = join(&fx, &old);
        let hid = old_rec.host_id.as_str();
        old.refresh(hid).unwrap();
        let old_likes = || {
            let mut v: Vec<String> = old
                .liked_tracks(hid)
                .unwrap()
                .into_iter()
                .map(|t| t.id)
                .collect();
            v.sort();
            v
        };
        assert_eq!(old_likes().len(), 3);
        old_store
            .lan_outbox_enqueue(
                hid,
                vec![LibraryOp::LikeSet {
                    track: OpTrack::Ytmusic {
                        id: song(7).id,
                        title: "Şarkı 7".into(),
                        artists: vec![],
                        album: None,
                        duration_ms: None,
                    },
                }],
            )
            .unwrap()
            .unwrap();
        old.flush_outbox(hid).unwrap();
        fx.recv_store.unlike("ytmusic", &song(0).id).unwrap();
        fx.receiver.sync_round(&new.host_id).unwrap();
        old.refresh(hid).unwrap();
        assert_eq!(ids(&fx.recv_store), ids(&fx.host_store));
        assert_eq!(old_likes(), ids(&fx.host_store));
        assert!(old_likes().contains(&song(7).id) && !old_likes().contains(&song(0).id));
    }

    #[test]
    fn requests_out_of_bounds_are_refused_as_a_whole() {
        let fx = fixture(0);
        let rec = join(&fx, &fx.receiver);
        let hid = rec.host_id.as_str();
        let client = fx.receiver.client(hid).unwrap();
        let good = SyncRequest {
            client_id: fx.recv_store.lan_client_id(hid).unwrap(),
            ..Default::default()
        };
        let bad = [
            SyncRequest {
                client_id: "x".into(),
                ..good.clone()
            },
            SyncRequest {
                generation: "x".into(),
                ..good.clone()
            },
            SyncRequest {
                since: SyncSince { state: -1 },
                ..good.clone()
            },
            SyncRequest {
                pushed: 5,
                upto: 4,
                ..good.clone()
            },
            SyncRequest {
                records: vec![serde_json::json!({}); MAX_SYNC_RECORDS + 1],
                ..good.clone()
            },
        ];
        for b in &bad {
            assert_eq!(
                client.post_sync(b).unwrap_err(),
                LanError::Refused("bad_request".into())
            );
        }
        // Too many bytes are stopped before they leave.
        let fat = SyncRequest {
            records: vec![serde_json::json!({"pad": "x".repeat(300 * 1024)})],
            ..good.clone()
        };
        assert!(matches!(client.post_sync(&fat), Err(LanError::Protocol(_))));
        // Another identity on the same device is refused.
        client.post_sync(&good).unwrap();
        let other = SyncRequest {
            client_id: uuid(),
            ..good
        };
        assert!(matches!(
            client.post_sync(&other),
            Err(LanError::Refused(_))
        ));
        assert_eq!(ids(&fx.host_store).len(), 0);
    }
}
