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
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("published");
        let other = dir.path().join("private");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let host_store = Store::open_in_memory().unwrap();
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
        let recv_store = Store::open_in_memory().unwrap();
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
    fx.host.stop();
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
    fx.host_store
        .lan_set_playlist_published(pl, &uuid(), true)
        .unwrap();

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
    let held: Vec<TcpStream> = (0..16).map(|_| TcpStream::connect(addr).unwrap()).collect();
    std::thread::sleep(Duration::from_millis(300));
    let mut extra = TcpStream::connect(addr).unwrap();
    extra
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut b = [0u8; 1];
    // The 17th connection is closed at once.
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
    fx.host.stop();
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
    fx.host.stop();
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
    fx.host.stop();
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
    // A second pairing with the same host is started and given up before it is approved.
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
