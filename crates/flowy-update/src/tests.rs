//! Offline tests against a local tiny_http server. They live inside the
//! crate so the test-only endpoint/key configuration stays `pub(crate)`.

use std::borrow::Cow;
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;

use sha2::{Digest, Sha256};
use tiny_http::{Header, Response, Server};

use crate::net::Endpoints;
use crate::{CheckOutcome, UpdateError, UpdateInfo, Updater};

/// Test key pairs are generated per test run, never committed.
fn test_keys(slot: usize) -> &'static minisign::KeyPair {
    static KEYS: [OnceLock<minisign::KeyPair>; 2] = [OnceLock::new(), OnceLock::new()];
    KEYS[slot].get_or_init(|| {
        minisign::KeyPair::generate_unencrypted_keypair(minisign::KeyAlgorithm::Ed25519).unwrap()
    })
}

fn test_pub(slot: usize) -> String {
    test_keys(slot).pk.to_box().unwrap().into_string()
}

type Reply = (u16, Vec<(String, String)>, Vec<u8>, Option<usize>);
type Handler = dyn Fn(&str, Option<String>) -> Reply + Send + Sync;

struct TestServer {
    server: Arc<Server>,
    base: String,
    port: u16,
    hits: Arc<AtomicUsize>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.server.unblock();
    }
}

fn serve(handler: impl Fn(&str, Option<String>) -> Reply + Send + Sync + 'static) -> TestServer {
    let server = Arc::new(Server::http("127.0.0.1:0").expect("bind"));
    let port = server.server_addr().to_ip().expect("ip").port();
    let hits = Arc::new(AtomicUsize::new(0));
    let handler: Arc<Handler> = Arc::new(handler);
    {
        let server = server.clone();
        let hits = hits.clone();
        thread::spawn(move || {
            for req in server.incoming_requests() {
                hits.fetch_add(1, Ordering::SeqCst);
                let inm = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("If-None-Match"))
                    .map(|h| h.value.as_str().to_owned());
                let (status, headers, body, declared) = handler(req.url(), inm);
                let len = declared.unwrap_or(body.len());
                let mut resp = Response::new(
                    status.into(),
                    Vec::new(),
                    Cursor::new(body),
                    Some(len),
                    None,
                )
                .with_chunked_threshold(usize::MAX);
                for (k, v) in headers {
                    resp.add_header(Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap());
                }
                let _ = req.respond(resp);
            }
        });
    }
    TestServer {
        base: format!("http://127.0.0.1:{port}"),
        server,
        port,
        hits,
    }
}

fn ok(body: impl Into<Vec<u8>>) -> Reply {
    (200, Vec::new(), body.into(), None)
}

fn status(code: u16) -> Reply {
    (code, Vec::new(), Vec::new(), None)
}

fn updater(base: &str, current: &str, data_dir: &Path) -> Updater {
    updater_with_keys(base, current, data_dir, vec![test_pub(0)])
}

fn updater_with_keys(base: &str, current: &str, data_dir: &Path, keys: Vec<String>) -> Updater {
    Updater::with_config(
        current,
        data_dir.to_path_buf(),
        Endpoints {
            api_url: format!("{base}/latest"),
            allowed_hosts: vec!["127.0.0.1".to_owned()],
            require_https: false,
        },
        keys.into_iter().map(Cow::Owned).collect(),
    )
    .expect("updater")
}

fn sign(data: &[u8], file_name: &str) -> String {
    sign_with(0, data, file_name)
}

fn sign_with(slot: usize, data: &[u8], file_name: &str) -> String {
    let sk = &test_keys(slot).sk;
    let trusted = format!("timestamp:1\tfile:{file_name}");
    minisign::sign(None, sk, Cursor::new(data), Some(&trusted), None)
        .unwrap()
        .to_string()
}

fn sha_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Rel<'a> {
    tag: &'a str,
    draft: bool,
    prerelease: bool,
    installer_len: u64,
    installer_url: String,
    sig_url: Option<String>,
    digest: Option<String>,
}

fn release_json(r: &Rel) -> String {
    let version = r.tag.trim_start_matches('v');
    let name = format!("Flowy_{version}_x64-setup.exe");
    let mut assets = vec![serde_json::json!({
        "name": name,
        "browser_download_url": r.installer_url,
        "size": r.installer_len,
        "digest": r.digest,
    })];
    if let Some(sig) = &r.sig_url {
        assets.push(serde_json::json!({
            "name": format!("{name}.sig"),
            "browser_download_url": sig,
            "size": 400,
        }));
    }
    serde_json::json!({
        "tag_name": r.tag,
        "name": format!("Flowy {version}"),
        "body": "notlar",
        "draft": r.draft,
        "prerelease": r.prerelease,
        "html_url": "https://github.com/alperensu/flowy/releases/tag/x",
        "assets": assets,
    })
    .to_string()
}

fn simple_release(tag: &str, base: &str) -> String {
    release_json(&Rel {
        tag,
        draft: false,
        prerelease: false,
        installer_len: 5,
        installer_url: format!("{base}/dl/installer"),
        sig_url: Some(format!("{base}/dl/sig")),
        digest: None,
    })
}

/// Serves `/latest` with `json`, and installer + signature assets.
fn release_server(
    tag: &'static str,
    payload: &'static [u8],
    signature: Option<String>,
    digest: Option<String>,
) -> TestServer {
    // Port is only known after binding, so the JSON is built lazily.
    let sig = Arc::new(signature);
    let digest = Arc::new(digest);
    let port_cell = Arc::new(std::sync::OnceLock::<u16>::new());
    let pc = port_cell.clone();
    let srv = serve(move |url, _| {
        let base = format!("http://127.0.0.1:{}", pc.get().copied().unwrap_or(0));
        match url {
            "/latest" => ok(release_json(&Rel {
                tag,
                draft: false,
                prerelease: false,
                installer_len: payload.len() as u64,
                // Exercise an allowed redirect hop on the way to the file.
                installer_url: format!("{base}/dl/installer"),
                sig_url: sig.as_ref().as_ref().map(|_| format!("{base}/dl/sig")),
                digest: digest.as_ref().clone(),
            })),
            "/dl/installer" => (
                302,
                vec![("Location".into(), format!("{base}/cdn/installer"))],
                Vec::new(),
                None,
            ),
            "/cdn/installer" => ok(payload),
            "/dl/sig" => match sig.as_ref() {
                Some(s) => ok(s.clone()),
                None => status(404),
            },
            _ => status(404),
        }
    });
    port_cell.set(srv.port).unwrap();
    srv
}

fn available(u: &Updater) -> UpdateInfo {
    match u.check().expect("check") {
        CheckOutcome::Available(info) => *info,
        other => panic!("expected update, got {other:?}"),
    }
}

fn run_dirs(data_dir: &Path) -> usize {
    std::fs::read_dir(data_dir.join("updates"))
        .map(|d| d.count())
        .unwrap_or(0)
}

// ---------- check ----------

#[test]
fn newer_version_is_available() {
    let srv = serve(|url, _| match url {
        "/latest" => ok(simple_release("v0.2.0", "http://127.0.0.1:1")),
        _ => status(404),
    });
    let tmp = tempfile::tempdir().unwrap();
    let info = available(&updater(&srv.base, "0.1.0", tmp.path()));
    assert_eq!(info.version.to_string(), "0.2.0");
    assert_eq!(info.installer.name, "Flowy_0.2.0_x64-setup.exe");
    assert_eq!(
        info.signature.unwrap().name,
        "Flowy_0.2.0_x64-setup.exe.sig"
    );
}

#[test]
fn older_and_equal_versions_are_up_to_date() {
    for (tag, current) in [("v0.1.0", "0.2.0"), ("v0.2.0", "0.2.0"), ("0.2.0", "0.2.0")] {
        let srv = serve(move |_, _| ok(simple_release(tag, "http://127.0.0.1:1")));
        let tmp = tempfile::tempdir().unwrap();
        let out = updater(&srv.base, current, tmp.path()).check().unwrap();
        assert!(
            matches!(out, CheckOutcome::UpToDate { latest: Some(_) }),
            "{tag} vs {current}: {out:?}"
        );
    }
}

#[test]
fn prereleases_drafts_and_missing_releases_are_ignored() {
    let cases: Vec<String> = vec![
        release_json(&Rel {
            tag: "v9.0.0",
            draft: false,
            prerelease: true,
            installer_len: 5,
            installer_url: "http://127.0.0.1:1/x".into(),
            sig_url: None,
            digest: None,
        }),
        release_json(&Rel {
            tag: "v9.0.0",
            draft: true,
            prerelease: false,
            installer_len: 5,
            installer_url: "http://127.0.0.1:1/x".into(),
            sig_url: None,
            digest: None,
        }),
        simple_release("v9.0.0-beta.1", "http://127.0.0.1:1"),
    ];
    for json in cases {
        let srv = serve(move |_, _| ok(json.clone()));
        let tmp = tempfile::tempdir().unwrap();
        let out = updater(&srv.base, "0.1.0", tmp.path()).check().unwrap();
        assert_eq!(out, CheckOutcome::UpToDate { latest: None });
    }
    let srv = serve(|_, _| status(404));
    let tmp = tempfile::tempdir().unwrap();
    let out = updater(&srv.base, "0.1.0", tmp.path()).check().unwrap();
    assert_eq!(out, CheckOutcome::UpToDate { latest: None });
}

#[test]
fn rate_limit_is_typed() {
    let srv = serve(|_, _| {
        (
            403,
            vec![
                ("x-ratelimit-remaining".into(), "0".into()),
                ("x-ratelimit-reset".into(), "1800000000".into()),
            ],
            Vec::new(),
            None,
        )
    });
    let tmp = tempfile::tempdir().unwrap();
    let err = updater(&srv.base, "0.1.0", tmp.path()).check().unwrap_err();
    assert!(matches!(
        err,
        UpdateError::RateLimited {
            reset_unix: Some(1_800_000_000)
        }
    ));
}

#[test]
fn etag_304_reuses_cached_release() {
    let srv = serve(|_, inm| {
        if inm.as_deref() == Some("\"abc\"") {
            (304, Vec::new(), Vec::new(), None)
        } else {
            (
                200,
                vec![("ETag".into(), "\"abc\"".into())],
                simple_release("v0.3.0", "http://127.0.0.1:1").into_bytes(),
                None,
            )
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let first = u.check().unwrap();
    let second = u.check().unwrap();
    assert_eq!(first, second);
    assert_eq!(srv.hits.load(Ordering::SeqCst), 2);

    // A persisted snapshot makes the first check of a new session a 304 too.
    let snapshot = u.cache_snapshot().expect("snapshot");
    let u2 = updater(&srv.base, "0.1.0", tmp.path());
    assert!(u2.restore_cache(&snapshot));
    assert_eq!(u2.check().unwrap(), first);
    assert!(!u2.restore_cache("not json"));
}

// ---------- download + verify ----------

const PAYLOAD: &[u8] = b"MZ fake installer payload";

#[test]
fn valid_signature_downloads_and_locks() {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server(
        "v0.2.0",
        PAYLOAD,
        Some(sig),
        Some(format!("sha256:{}", sha_hex(PAYLOAD))),
    );
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let info = available(&u);
    let mut last = None;
    let verified = u
        .download(&info, |p| {
            last = Some(p);
            true
        })
        .expect("download");
    assert_eq!(last.unwrap().downloaded, PAYLOAD.len() as u64);
    assert_eq!(std::fs::read(verified.path()).unwrap(), PAYLOAD);
    assert_eq!(verified.version().to_string(), "0.2.0");
    #[cfg(windows)]
    {
        // TOCTOU: nobody can rewrite or delete the verified file while held.
        assert!(
            std::fs::OpenOptions::new()
                .write(true)
                .open(verified.path())
                .is_err()
        );
        assert!(std::fs::remove_file(verified.path()).is_err());
    }
    let path = verified.path().to_path_buf();
    verified.discard();
    assert!(!path.exists());
}

#[test]
fn bad_signature_is_rejected_and_file_deleted() {
    let sig = sign(b"something else", "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let err = u.download(&available(&u), |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::SignatureInvalid), "{err:?}");
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn signature_for_other_file_is_rejected() {
    // Validly signed bytes, but signed as an older release (rollback attempt).
    let sig = sign(PAYLOAD, "Flowy_0.1.5_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let err = u.download(&available(&u), |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::SignatureWrongFile), "{err:?}");
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn garbage_signature_is_rejected() {
    let srv = release_server("v0.2.0", PAYLOAD, Some("not a signature".into()), None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let err = u.download(&available(&u), |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::SignatureInvalid), "{err:?}");
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn missing_signature_is_rejected() {
    let srv = release_server("v0.2.0", PAYLOAD, None, None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let info = available(&u);
    assert!(info.signature.is_none());
    let err = u.download(&info, |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::SignatureMissing));

    // Listed in metadata but 404 on download.
    let mut info = info;
    info.signature = Some(crate::ReleaseAsset {
        name: "x.sig".into(),
        url: format!("{}/dl/sig", srv.base),
        size: 10,
        sha256: None,
    });
    let err = u.download(&info, |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::SignatureMissing), "{err:?}");
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn sha256_mismatch_is_rejected() {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let wrong = format!("sha256:{}", sha_hex(b"other"));
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), Some(wrong));
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let err = u.download(&available(&u), |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::HashMismatch), "{err:?}");
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn oversize_is_rejected() {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let mut info = available(&u);

    // Announced size above the cap: refused before any request.
    let hits = srv.hits.load(Ordering::SeqCst);
    info.installer.size = crate::MAX_INSTALLER_BYTES + 1;
    let err = u.download(&info, |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::TooLarge { .. }), "{err:?}");
    assert_eq!(srv.hits.load(Ordering::SeqCst), hits);

    // Server sends more bytes than announced: stopped while streaming.
    info.installer.size = 3;
    let err = u.download(&info, |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::SizeMismatch), "{err:?}");
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn oversize_content_length_is_rejected() {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let declared = (crate::MAX_INSTALLER_BYTES + 1) as usize;
    let sig2 = sig.clone();
    let srv = serve(move |url, _| match url {
        "/sig" => ok(sig2.clone()),
        "/big" => (200, Vec::new(), PAYLOAD.to_vec(), Some(declared)),
        _ => status(404),
    });
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let info = UpdateInfo {
        version: "0.2.0".parse().unwrap(),
        tag: "v0.2.0".into(),
        title: None,
        notes: String::new(),
        html_url: None,
        published_at: None,
        installer: crate::ReleaseAsset {
            name: "Flowy_0.2.0_x64-setup.exe".into(),
            url: format!("{}/big", srv.base),
            size: PAYLOAD.len() as u64,
            sha256: None,
        },
        signature: Some(crate::ReleaseAsset {
            name: "Flowy_0.2.0_x64-setup.exe.sig".into(),
            url: format!("{}/sig", srv.base),
            size: sig.len() as u64,
            sha256: None,
        }),
    };
    let err = u.download(&info, |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::TooLarge { .. }), "{err:?}");
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn redirect_to_disallowed_host_is_rejected() {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let port_cell = Arc::new(std::sync::OnceLock::<u16>::new());
    let pc = port_cell.clone();
    let srv = serve(move |url, _| {
        let port = pc.get().copied().unwrap_or(0);
        match url {
            "/latest" => ok(release_json(&Rel {
                tag: "v0.2.0",
                draft: false,
                prerelease: false,
                installer_len: PAYLOAD.len() as u64,
                installer_url: format!("http://127.0.0.1:{port}/dl/installer"),
                sig_url: Some(format!("http://127.0.0.1:{port}/dl/sig")),
                digest: None,
            })),
            "/dl/sig" => ok(sig.clone()),
            // Same machine, but "localhost" is not on the allowlist.
            "/dl/installer" => (
                302,
                vec![("Location".into(), format!("http://localhost:{port}/cdn"))],
                Vec::new(),
                None,
            ),
            "/cdn" => ok(PAYLOAD),
            _ => status(404),
        }
    });
    port_cell.set(srv.port).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let err = u.download(&available(&u), |_| true).unwrap_err();
    assert!(
        matches!(err, UpdateError::DisallowedUrl(ref h) if h.contains("localhost")),
        "{err:?}"
    );
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn disallowed_asset_url_in_metadata_is_rejected() {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let mut info = available(&u);
    info.installer.url = "https://evil.example/Flowy_0.2.0_x64-setup.exe".into();
    let err = u.download(&info, |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::DisallowedUrl(_)), "{err:?}");
}

#[test]
fn cancel_deletes_partial_file() {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let err = u.download(&available(&u), |_| false).unwrap_err();
    assert!(matches!(err, UpdateError::Cancelled));
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn placeholder_key_refuses_before_download() {
    const PLACEHOLDER: &str = "untrusted comment: PLACEHOLDER\nPLACEHOLDER\n";
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater_with_keys(&srv.base, "0.1.0", tmp.path(), vec![PLACEHOLDER.to_owned()]);
    let info = available(&u);
    let hits = srv.hits.load(Ordering::SeqCst);
    let err = u.download(&info, |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::KeyNotConfigured));
    assert_eq!(err.to_string(), "Güncelleme imza anahtarı yapılandırılmadı");
    assert_eq!(srv.hits.load(Ordering::SeqCst), hits);
}

#[test]
fn installer_args_match_cargo_packager() {
    use crate::{InstallerUi, installer_args};
    assert_eq!(installer_args(InstallerUi::Passive, true), ["/P", "/R"]);
    assert_eq!(installer_args(InstallerUi::Silent, false), ["/S"]);
}

#[cfg(windows)]
#[test]
fn locked_installer_can_still_be_launched() {
    // The verification lock (read handle, FILE_SHARE_READ only) must not stop
    // CreateProcess from mapping the image, yet must keep blocking writers.
    let tmp = tempfile::tempdir().unwrap();
    let exe = tmp.path().join("probe.exe");
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    std::fs::copy(Path::new(&system_root).join(r"System32\cmd.exe"), &exe).unwrap();
    let lock = crate::verify::open_locked(&exe).unwrap();
    crate::install::spawn(&exe, tmp.path(), &["/c", "exit", "0"]).expect("spawn while locked");
    assert!(std::fs::OpenOptions::new().write(true).open(&exe).is_err());
    drop(lock);
}

#[test]
fn rotation_accepts_any_listed_key_and_rejects_unlisted() {
    let sig = sign_with(1, PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let both = updater_with_keys(
        &srv.base,
        "0.1.0",
        tmp.path(),
        vec![test_pub(0), test_pub(1)],
    );
    both.download(&available(&both), |_| true)
        .expect("new key accepted")
        .discard();
    let old_only = updater(&srv.base, "0.1.0", tmp.path());
    let err = old_only
        .download(&available(&old_only), |_| true)
        .unwrap_err();
    assert!(matches!(err, UpdateError::SignatureInvalid), "{err:?}");
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn revoked_key_in_list_fails_closed() {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let revoked = format!("untrusted comment: x\n{}\n", crate::REVOKED_PUBLIC_KEYS[0]);
    let u = updater_with_keys(&srv.base, "0.1.0", tmp.path(), vec![test_pub(0), revoked]);
    let err = u.download(&available(&u), |_| true).unwrap_err();
    assert!(matches!(err, UpdateError::KeyRevoked), "{err:?}");
}

#[test]
fn build_metadata_tag_is_not_an_update() {
    let srv = serve(|_, _| ok(simple_release("v0.2.0+rebuild", "http://127.0.0.1:1")));
    let tmp = tempfile::tempdir().unwrap();
    let out = updater(&srv.base, "0.2.0", tmp.path()).check().unwrap();
    assert!(matches!(out, CheckOutcome::UpToDate { .. }), "{out:?}");
}

#[test]
fn release_text_is_sanitised_for_ui() {
    let json = serde_json::json!({
        "tag_name": "v0.2.0",
        "name": "Flowy\u{0007} 0.2.0",
        "body": "Yenilikler https://evil.example/indir",
        "html_url": "https://evil.example/releases",
        "assets": [{"name": "Flowy_0.2.0_x64-setup.exe", "browser_download_url": "http://127.0.0.1:1/x", "size": 1}],
    })
    .to_string();
    let srv = serve(move |_, _| ok(json.clone()));
    let tmp = tempfile::tempdir().unwrap();
    let info = available(&updater(&srv.base, "0.1.0", tmp.path()));
    assert_eq!(info.html_url, None);
    assert!(!info.notes.contains("evil"));
    assert!(!info.title.unwrap().contains('\u{0007}'));
}

#[cfg(windows)]
#[test]
fn data_dir_must_be_under_local_app_data() {
    let local = std::env::var_os("LOCALAPPDATA").unwrap();
    assert!(matches!(
        Updater::new("0.1.0", Path::new(&local)),
        Err(UpdateError::InvalidDataDir)
    ));
    let tmp = tempfile::tempdir().unwrap();
    if tmp.path().starts_with(Path::new(&local)) {
        Updater::new("0.1.0", tmp.path()).expect("per-user dir accepted");
    }
}
