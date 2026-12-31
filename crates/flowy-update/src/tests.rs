//! Offline tests against a local tiny_http server. They live inside the
//! crate so the test-only endpoint/key configuration stays `pub(crate)`.

use std::borrow::Cow;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;

use sha2::{Digest, Sha256};
use tiny_http::{Header, Response, Server};

use crate::net::Endpoints;
use crate::{CancelToken, CheckOutcome, DownloadEvent, UpdateError, UpdateInfo, Updater};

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
        .map(|d| {
            d.flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("run-"))
                .count()
        })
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
            reset_unix: Some(1_800_000_000),
            retry_after_secs: None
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
    let mut events = Vec::new();
    let verified = u
        .download(&info, &CancelToken::new(), |e| events.push(e))
        .expect("download");
    assert_eq!(
        events.first(),
        Some(&DownloadEvent::Downloading {
            downloaded: 0,
            total: PAYLOAD.len() as u64
        })
    );
    assert_eq!(events.last(), Some(&DownloadEvent::Verifying));
    assert!(events.contains(&DownloadEvent::Downloading {
        downloaded: PAYLOAD.len() as u64,
        total: PAYLOAD.len() as u64
    }));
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
    let err = u
        .download(&available(&u), &CancelToken::new(), |_| {})
        .unwrap_err();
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
    let err = u
        .download(&available(&u), &CancelToken::new(), |_| {})
        .unwrap_err();
    assert!(matches!(err, UpdateError::SignatureWrongFile), "{err:?}");
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn garbage_signature_is_rejected() {
    let srv = release_server("v0.2.0", PAYLOAD, Some("not a signature".into()), None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let err = u
        .download(&available(&u), &CancelToken::new(), |_| {})
        .unwrap_err();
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
    let err = u.download(&info, &CancelToken::new(), |_| {}).unwrap_err();
    assert!(matches!(err, UpdateError::SignatureMissing));

    // Listed in metadata but 404 on download.
    let mut info = info;
    info.signature = Some(crate::ReleaseAsset {
        name: "x.sig".into(),
        url: format!("{}/dl/sig", srv.base),
        size: 10,
        sha256: None,
    });
    let err = u.download(&info, &CancelToken::new(), |_| {}).unwrap_err();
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
    let err = u
        .download(&available(&u), &CancelToken::new(), |_| {})
        .unwrap_err();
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
    let err = u.download(&info, &CancelToken::new(), |_| {}).unwrap_err();
    assert!(matches!(err, UpdateError::TooLarge { .. }), "{err:?}");
    assert_eq!(srv.hits.load(Ordering::SeqCst), hits);

    // Server sends more bytes than announced: stopped while streaming.
    info.installer.size = 3;
    let err = u.download(&info, &CancelToken::new(), |_| {}).unwrap_err();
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
    let err = u.download(&info, &CancelToken::new(), |_| {}).unwrap_err();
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
    let err = u
        .download(&available(&u), &CancelToken::new(), |_| {})
        .unwrap_err();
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
    let err = u.download(&info, &CancelToken::new(), |_| {}).unwrap_err();
    assert!(matches!(err, UpdateError::DisallowedUrl(_)), "{err:?}");
}

#[test]
fn cancel_deletes_partial_file() {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let token = CancelToken::new();
    token.cancel();
    let err = u.download(&available(&u), &token, |_| {}).unwrap_err();
    assert!(matches!(err, UpdateError::Cancelled));
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn placeholder_key_refuses_before_download() {
    const PLACEHOLDER: &str = "untrusted comment: PLACEHOLDER\nPLACEHOLDER\n";
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let info = available(&updater(&srv.base, "0.1.0", tmp.path()));
    let u = updater_with_keys(&srv.base, "0.1.0", tmp.path(), vec![PLACEHOLDER.to_owned()]);
    let hits = srv.hits.load(Ordering::SeqCst);
    let err = u.check().unwrap_err();
    assert!(matches!(err, UpdateError::KeyNotConfigured));
    assert_eq!(err.to_string(), "Güncelleme imza anahtarı yapılandırılmadı");
    let err = u.download(&info, &CancelToken::new(), |_| {}).unwrap_err();
    assert!(matches!(err, UpdateError::KeyNotConfigured));
    assert!(u.resume_pending().is_err());
    assert_eq!(srv.hits.load(Ordering::SeqCst), hits);
}

#[test]
fn installer_args_match_cargo_packager() {
    use crate::{InstallerUi, installer_args};
    // No `/R`: the helper reopens the app itself.
    assert_eq!(installer_args(InstallerUi::Passive), ["/P"]);
    assert_eq!(installer_args(InstallerUi::Silent), ["/S"]);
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
    let mut child = crate::install::spawn_installer(&exe, tmp.path(), &["/c", "exit", "0"])
        .expect("spawn while locked");
    child.wait().unwrap();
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
    both.download(&available(&both), &CancelToken::new(), |_| {})
        .expect("new key accepted")
        .discard();
    let old_only = updater(&srv.base, "0.1.0", tmp.path());
    let err = old_only
        .download(&available(&old_only), &CancelToken::new(), |_| {})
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
    let info = available(&updater(&srv.base, "0.1.0", tmp.path()));
    let u = updater_with_keys(&srv.base, "0.1.0", tmp.path(), vec![test_pub(0), revoked]);
    assert!(matches!(u.check(), Err(UpdateError::KeyRevoked)));
    let err = u.download(&info, &CancelToken::new(), |_| {}).unwrap_err();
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

// ---------- not-yet-uploaded, rate limit, deferral ----------

#[test]
fn tag_without_installer_is_not_yet_available() {
    let json = serde_json::json!({"tag_name": "v0.2.0", "assets": []}).to_string();
    let srv = serve(move |_, _| ok(json.clone()));
    let tmp = tempfile::tempdir().unwrap();
    let out = updater(&srv.base, "0.1.0", tmp.path()).check().unwrap();
    assert_eq!(
        out,
        CheckOutcome::NotYetAvailable {
            version: "0.2.0".parse().unwrap()
        }
    );
}

#[test]
fn retry_after_is_reported() {
    let srv = serve(|_, _| {
        (
            429,
            vec![("Retry-After".into(), "120".into())],
            Vec::new(),
            None,
        )
    });
    let tmp = tempfile::tempdir().unwrap();
    let err = updater(&srv.base, "0.1.0", tmp.path()).check().unwrap_err();
    assert!(matches!(
        err,
        UpdateError::RateLimited {
            retry_after_secs: Some(120),
            ..
        }
    ));
}

#[test]
fn launched_or_failed_version_is_deferred() {
    let srv = serve(|_, _| ok(simple_release("v0.2.0", "http://127.0.0.1:1")));
    let tmp = tempfile::tempdir().unwrap();
    let updates = tmp.path().join("updates");
    let now = crate::state::now_unix();
    crate::state::UpdateState {
        attempt: Some(crate::state::Stamp {
            version: "0.2.0".into(),
            at: now,
        }),
        ..Default::default()
    }
    .save(&updates)
    .unwrap();
    let out = updater(&srv.base, "0.1.0", tmp.path()).check().unwrap();
    assert!(
        matches!(out, CheckOutcome::Deferred { retry_after_unix, .. } if retry_after_unix > now)
    );

    // Grace elapsed and still on 0.1.0 at the next start: failed, 24 h backoff.
    crate::state::UpdateState {
        attempt: Some(crate::state::Stamp {
            version: "0.2.0".into(),
            at: now - 3600,
        }),
        ..Default::default()
    }
    .save(&updates)
    .unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let out = u.check().unwrap();
    assert!(
        matches!(out, CheckOutcome::Deferred { retry_after_unix, .. } if retry_after_unix >= now - 3600 + 24 * 3600)
    );
    // Once it applied, everything is cleared.
    let _ = updater(&srv.base, "0.2.0", tmp.path());
    assert_eq!(
        crate::state::UpdateState::load(&updates),
        Default::default()
    );
}

// ---------- pending install persistence ----------

#[test]
fn pending_install_survives_restart_and_is_reverified() {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let first = u
        .download(&available(&u), &CancelToken::new(), |_| {})
        .unwrap();
    let path = first.path().to_path_buf();
    drop(first); // e.g. the app crashed before exiting

    // Next start: cleanup keeps the pending dir, resume re-verifies it.
    let u2 = updater(&srv.base, "0.1.0", tmp.path());
    let resumed = u2.resume_pending().unwrap().expect("resumed");
    crate::install::cleanup_stale_downloads_in(tmp.path());
    assert_eq!(resumed.path(), path);
    assert!(path.exists());
    drop(resumed);

    // Tampered file: resume refuses and deletes it.
    std::fs::write(&path, b"MZ evil").unwrap();
    assert!(u2.resume_pending().unwrap().is_none());
    assert!(!path.exists());
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn pending_install_is_dropped_once_current() {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&srv.base, "0.1.0", tmp.path());
    let path = u
        .download(&available(&u), &CancelToken::new(), |_| {})
        .unwrap()
        .path()
        .to_path_buf();
    let u2 = updater(&srv.base, "0.2.0", tmp.path());
    assert!(u2.resume_pending().unwrap().is_none());
    assert!(!path.exists());
}

// ---------- stalled connections ----------

/// Raw server: sends headers + `first` bytes of a `declared`-byte body, then
/// stalls for `stall`.
fn stalling_server(declared: usize, first: &'static [u8], stall: Duration) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            thread::spawn(move || {
                use std::io::{Read, Write};
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(first);
                let _ = stream.flush();
                thread::sleep(stall);
            });
        }
    });
    format!("http://{addr}")
}

fn stall_info(base: &str, sig_base: &str) -> UpdateInfo {
    UpdateInfo {
        version: "0.2.0".parse().unwrap(),
        tag: "v0.2.0".into(),
        title: None,
        notes: String::new(),
        html_url: None,
        published_at: None,
        installer: crate::ReleaseAsset {
            name: "Flowy_0.2.0_x64-setup.exe".into(),
            url: format!("{base}/installer"),
            size: 1000,
            sha256: None,
        },
        signature: Some(crate::ReleaseAsset {
            name: "Flowy_0.2.0_x64-setup.exe.sig".into(),
            url: format!("{sig_base}/sig"),
            size: 500,
            sha256: None,
        }),
    }
}

fn sig_server() -> TestServer {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    serve(move |_, _| ok(sig.clone()))
}

use std::time::{Duration, Instant};

#[test]
fn idle_connection_times_out() {
    let base = stalling_server(1000, b"MZ partial", Duration::from_secs(5));
    let sig = sig_server();
    let tmp = tempfile::tempdir().unwrap();
    let mut u = updater(&sig.base, "0.1.0", tmp.path());
    u.idle_timeout = Duration::from_millis(300);
    let started = Instant::now();
    let err = u
        .download(&stall_info(&base, &sig.base), &CancelToken::new(), |_| {})
        .unwrap_err();
    assert!(matches!(err, UpdateError::Network(_)), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(run_dirs(tmp.path()), 0);
}

#[test]
fn cancel_aborts_in_flight_read() {
    let base = stalling_server(1000, b"MZ partial", Duration::from_secs(10));
    let sig = sig_server();
    let tmp = tempfile::tempdir().unwrap();
    let u = updater(&sig.base, "0.1.0", tmp.path());
    let token = CancelToken::new();
    let remote = token.clone();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        remote.cancel();
    });
    let started = Instant::now();
    let mut seen = Vec::new();
    let err = u
        .download(&stall_info(&base, &sig.base), &token, |e| seen.push(e))
        .unwrap_err();
    canceller.join().unwrap();
    assert!(matches!(err, UpdateError::Cancelled), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(!seen.is_empty(), "download had started");
    assert_eq!(run_dirs(tmp.path()), 0);
}

// ---------- helper (--apply-update) ----------

fn downloaded(tmp: &Path) -> (TestServer, crate::VerifiedInstaller) {
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let u = updater(&srv.base, "0.1.0", tmp);
    let v = u
        .download(&available(&u), &CancelToken::new(), |_| {})
        .unwrap();
    (srv, v)
}

fn request(path: &Path) -> crate::install::ApplyRequest {
    crate::install::ApplyRequest {
        installer: path.to_path_buf(),
        wait_pid: 1,
        ui: crate::InstallerUi::Silent,
        restart: false,
    }
}

/// Scripted process operations for the helper.
#[derive(Default)]
struct FakeOps {
    app_exits: bool,
    start_error: Option<UpdateError>,
    exit_code: Option<i32>,
    started: Vec<(PathBuf, String)>,
    relaunched: Vec<PathBuf>,
    attempt_seen_at_start: Option<bool>,
    updates: PathBuf,
    helper_exe: Option<PathBuf>,
    app_version: Option<semver::Version>,
}

impl crate::install::ProcessOps for FakeOps {
    fn wait_for_exit(&mut self, _pid: u32, _limit: Duration) -> bool {
        self.app_exits
    }
    fn start_installer(&mut self, path: &Path, _dir: &Path, args: &[&str]) -> crate::Result<()> {
        // The attempt must not be recorded before the installer starts.
        self.attempt_seen_at_start = Some(
            crate::state::UpdateState::load(&self.updates)
                .attempt
                .is_some(),
        );
        if let Some(e) = self.start_error.take() {
            return Err(e);
        }
        self.started.push((path.to_path_buf(), args.join(" ")));
        Ok(())
    }
    fn wait_installer(&mut self, _limit: Duration) -> Option<i32> {
        self.exit_code
    }
    fn relaunch_app(&mut self, exe: &Path) {
        self.relaunched.push(exe.to_path_buf());
    }
    fn helper_exe(&self) -> Option<PathBuf> {
        self.helper_exe.clone()
    }
    fn file_version(&self, _exe: &Path) -> Option<semver::Version> {
        self.app_version.clone()
    }
}

fn ops(tmp: &Path, app_exits: bool, exit_code: Option<i32>) -> FakeOps {
    FakeOps {
        app_exits,
        exit_code,
        updates: tmp.join("updates"),
        // The helper is a copy of the app: same bytes as `set_app_exe`.
        helper_exe: Some(std::env::current_exe().unwrap()),
        ..Default::default()
    }
}

fn state_of(tmp: &Path) -> crate::state::UpdateState {
    crate::state::UpdateState::load(&tmp.join("updates"))
}

/// Records an installed-app exe in state, as `launch_after_exit` does.
#[cfg(windows)]
fn set_app_exe(tmp: &Path) -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let updates = tmp.join("updates");
    let mut st = crate::state::UpdateState::load(&updates);
    st.app_exe = exe.to_str().map(str::to_owned);
    st.save(&updates).unwrap();
    exe
}

fn apply(tmp: &Path, path: &Path, restart: bool, ops: &mut FakeOps) -> crate::Result<()> {
    let mut req = request(path);
    req.restart = restart;
    crate::install::run_apply(&req, "0.1.0", tmp, &[test_pub(0)], ops)
}

#[test]
fn helper_verifies_then_installs_and_records_attempt() {
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    let mut o = ops(tmp.path(), true, Some(0));
    apply(tmp.path(), &path, false, &mut o).expect("applied");
    let (p, args) = &o.started[0];
    assert_eq!(&std::fs::canonicalize(&path).unwrap(), p);
    assert_eq!(args, "/S");
    assert_eq!(o.attempt_seen_at_start, Some(false));
    let st = state_of(tmp.path());
    assert_eq!(st.attempt.unwrap().version, "0.2.0");
    assert!(st.pending.is_some() && st.failed.is_none() && o.relaunched.is_empty());
}

// Windows kurulum yardımcısı ve kayıt defteri yolu.
#[cfg(windows)]
#[test]
fn transient_failures_keep_installer_then_escalate() {
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    drop(v);
    let exe = set_app_exe(tmp.path());
    // Installer exits non-zero ("app is running"): transient, app relaunched.
    let mut o = ops(tmp.path(), true, Some(1));
    assert!(apply(tmp.path(), &path, true, &mut o).is_err());
    let st = state_of(tmp.path());
    assert_eq!(st.transient.as_ref().unwrap().count, 1);
    assert!(st.attempt.is_none() && st.failed.is_none());
    assert!(path.exists(), "pending installer kept");
    assert_eq!(o.relaunched, std::slice::from_ref(&exe));
    // App did not exit in time: transient, installer never started, no relaunch.
    let mut o = ops(tmp.path(), false, Some(0));
    assert!(apply(tmp.path(), &path, true, &mut o).is_err());
    assert!(o.started.is_empty() && o.relaunched.is_empty());
    assert_eq!(state_of(tmp.path()).transient.unwrap().count, 2);
    // Installer still running at the limit: quiet exit, nothing counted,
    // app not reopened next to the running installer.
    let mut o = ops(tmp.path(), true, None);
    apply(tmp.path(), &path, true, &mut o).expect("quiet exit");
    assert_eq!(o.started.len(), 1);
    assert!(o.relaunched.is_empty());
    let st = state_of(tmp.path());
    assert_eq!(st.transient.as_ref().unwrap().count, 2);
    assert_eq!(st.attempt.as_ref().unwrap().version, "0.2.0");
    assert!(st.failed.is_none() && path.exists());
    // Third transient (non-zero exit): escalates to permanent.
    let mut o = ops(tmp.path(), true, Some(2));
    assert!(apply(tmp.path(), &path, false, &mut o).is_err());
    assert!(
        o.relaunched.is_empty(),
        "install-on-exit does not reopen the app"
    );
    let st = state_of(tmp.path());
    assert!(st.failed.is_some() && st.pending.is_none() && st.transient.is_none());
    assert!(!path.exists());
    // ...and the version is now deferred for 24 h.
    let srv = serve(|_, _| ok(simple_release("v0.2.0", "http://127.0.0.1:1")));
    let out = updater(&srv.base, "0.1.0", tmp.path()).check().unwrap();
    assert!(matches!(out, CheckOutcome::Deferred { .. }), "{out:?}");
}

// Windows kurulum yardımcısı ve kayıt defteri yolu.
#[cfg(windows)]
#[test]
fn permanent_failures_delete_and_back_off() {
    // Elevation required.
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    drop(v);
    let mut o = ops(tmp.path(), true, Some(0));
    o.start_error = Some(UpdateError::ElevationRequired);
    let err = apply(tmp.path(), &path, false, &mut o).unwrap_err();
    assert!(matches!(err, UpdateError::ElevationRequired));
    let st = state_of(tmp.path());
    assert!(st.failed.is_some() && st.pending.is_none() && st.attempt.is_none());
    assert!(!path.exists());

    // Tampered bytes: bad signature.
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    drop(v);
    std::fs::write(&path, b"MZ evil").unwrap();
    let exe = set_app_exe(tmp.path());
    let mut o = ops(tmp.path(), true, Some(0));
    let err = apply(tmp.path(), &path, true, &mut o).unwrap_err();
    assert!(matches!(err, UpdateError::SignatureInvalid), "{err:?}");
    assert!(o.started.is_empty());
    assert!(state_of(tmp.path()).failed.is_some());
    assert!(!path.exists());
    assert_eq!(o.relaunched, [exe]);
}

// Windows kurulum yardımcısı ve kayıt defteri yolu.
#[cfg(windows)]
#[test]
fn helper_reopens_app_after_install() {
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    drop(v);
    let exe = set_app_exe(tmp.path());
    // Version not readable: reopened.
    let mut o = ops(tmp.path(), true, Some(0));
    apply(tmp.path(), &path, true, &mut o).expect("installed");
    assert_eq!(o.started[0].1, "/S", "no NSIS /R");
    assert_eq!(o.relaunched, std::slice::from_ref(&exe));
    // Installed exe reports the target (or a newer) version: reopened.
    let mut o = ops(tmp.path(), true, Some(0));
    o.app_version = Some(semver::Version::new(0, 2, 0));
    apply(tmp.path(), &path, true, &mut o).expect("installed");
    assert_eq!(o.relaunched, std::slice::from_ref(&exe));
    // Still the old version: the install did not land, not reopened.
    let mut o = ops(tmp.path(), true, Some(0));
    o.app_version = Some(semver::Version::new(0, 1, 0));
    apply(tmp.path(), &path, true, &mut o).expect("installed");
    assert!(o.relaunched.is_empty());
    // Install on exit: never reopened.
    let mut o = ops(tmp.path(), true, Some(0));
    apply(tmp.path(), &path, false, &mut o).expect("installed");
    assert!(o.relaunched.is_empty());
}

#[test]
fn helper_reopens_only_the_app_it_was_copied_from() {
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    drop(v);
    // state.app_exe points at some other exe (tampered state file).
    let other = tmp.path().join("other.exe");
    std::fs::write(&other, b"MZ other").unwrap();
    let updates = tmp.path().join("updates");
    let mut st = crate::state::UpdateState::load(&updates);
    st.app_exe = other.to_str().map(str::to_owned);
    st.save(&updates).unwrap();
    let mut o = ops(tmp.path(), true, Some(0));
    apply(tmp.path(), &path, true, &mut o).expect("installed");
    assert!(o.relaunched.is_empty(), "success path");
    let mut o = ops(tmp.path(), true, Some(1));
    assert!(apply(tmp.path(), &path, true, &mut o).is_err());
    assert!(o.relaunched.is_empty(), "failure path");
    // Same bytes as the helper but no helper path known: not trusted either.
    set_app_exe(tmp.path());
    let mut o = ops(tmp.path(), true, Some(0));
    o.helper_exe = None;
    apply(tmp.path(), &path, true, &mut o).expect("installed");
    assert!(o.relaunched.is_empty());
}

#[cfg(windows)]
#[test]
fn reads_pe_file_version() {
    let root = std::env::var_os("SystemRoot").expect("SystemRoot");
    let notepad = Path::new(&root).join("System32").join("notepad.exe");
    assert!(crate::install::file_version(&notepad).is_some());
    let tmp = tempfile::tempdir().unwrap();
    let junk = tmp.path().join("junk.exe");
    std::fs::write(&junk, b"MZ not a pe").unwrap();
    assert!(crate::install::file_version(&junk).is_none());
    assert!(crate::install::file_version(&tmp.path().join("missing.exe")).is_none());
}

#[test]
fn helper_refuses_hostile_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    drop(v);
    let run = |path: &Path, current: &str, key: usize| {
        let mut o = ops(tmp.path(), true, Some(0));
        let r = crate::install::run_apply(
            &request(path),
            current,
            tmp.path(),
            &[test_pub(key)],
            &mut o,
        );
        assert!(o.started.is_empty(), "must not launch");
        r.unwrap_err()
    };
    // Same app version: no reinstall/downgrade.
    assert!(matches!(
        run(&path, "0.2.0", 0),
        UpdateError::InvalidMetadata(_)
    ));
    // A correctly signed file outside updates/run-*: refused, state untouched.
    let outside = tmp.path().join("Flowy_0.2.0_x64-setup.exe");
    std::fs::write(&outside, PAYLOAD).unwrap();
    std::fs::write(
        crate::verify::sig_path(&outside),
        sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe"),
    )
    .unwrap();
    let before = state_of(tmp.path());
    assert!(matches!(
        run(&outside, "0.1.0", 0),
        UpdateError::InvalidDataDir
    ));
    assert_eq!(state_of(tmp.path()), before);
    // Unknown key, on a fresh download (each permanent failure deletes it).
    let tmp2 = tempfile::tempdir().unwrap();
    let (_srv2, v2) = downloaded(tmp2.path());
    let path2 = v2.path().to_path_buf();
    drop(v2);
    let mut o = ops(tmp2.path(), true, Some(0));
    let err = crate::install::run_apply(
        &request(&path2),
        "0.1.0",
        tmp2.path(),
        &[test_pub(1)],
        &mut o,
    )
    .unwrap_err();
    assert!(o.started.is_empty());
    assert!(matches!(err, UpdateError::SignatureInvalid), "{err:?}");
}

#[test]
fn helper_args_roundtrip() {
    use crate::install::{helper_args, parse_apply_args};
    let p = Path::new(r"C:\x\run-1\Flowy_0.2.0_x64-setup.exe");
    let mut argv = vec![std::ffi::OsString::from("flowy.exe")];
    argv.extend(helper_args(p, 42, crate::InstallerUi::Passive, true));
    let req = parse_apply_args(&argv).unwrap().unwrap();
    assert_eq!(req.installer, p);
    assert_eq!(req.wait_pid, 42);
    assert_eq!(req.ui, crate::InstallerUi::Passive);
    assert!(req.restart);
    assert!(parse_apply_args(&["flowy.exe".into()]).is_none());
    assert!(
        parse_apply_args(&["flowy.exe".into(), "--apply-update".into()])
            .unwrap()
            .is_err()
    );
}

#[test]
fn failed_helper_launch_returns_the_installer() {
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    // Missing source exe: copy fails.
    let err = v
        .launch_with_helper(
            &tmp.path().join("does-not-exist.exe"),
            crate::InstallerUi::Passive,
            true,
            |_, _| panic!("must not spawn"),
        )
        .unwrap_err();
    assert_eq!(err.installer.path(), path);
    // Spawn failure: installer handed back, helper copy removed.
    let source = tmp.path().join("app.exe");
    std::fs::write(&source, b"MZ app bytes").unwrap();
    let err = err
        .installer
        .launch_with_helper(&source, crate::InstallerUi::Passive, true, |_, _| {
            Err(UpdateError::Launch("x".into()))
        })
        .unwrap_err();
    assert!(matches!(err.error, UpdateError::Launch(_)));
    assert_eq!(err.installer.path(), path);
    assert!(!path.with_file_name(crate::HELPER_EXE_NAME).exists());
    #[cfg(windows)]
    assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err());
    assert!(state_of(tmp.path()).attempt.is_none());
}

#[test]
fn helper_runs_from_a_verified_locked_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    let source = tmp.path().join("app.exe");
    std::fs::write(&source, b"MZ app bytes").unwrap();
    let mut spawned = None;
    let launched = v
        .launch_with_helper(&source, crate::InstallerUi::Silent, false, |exe, args| {
            spawned = Some((exe.to_path_buf(), args.to_vec()));
            Ok(())
        })
        .expect("launched");
    let (exe, args) = spawned.unwrap();
    assert_eq!(exe, path.with_file_name(crate::HELPER_EXE_NAME));
    assert_eq!(std::fs::read(&exe).unwrap(), b"MZ app bytes");
    #[cfg(windows)]
    assert!(std::fs::OpenOptions::new().write(true).open(&exe).is_err());
    let req = crate::install::parse_apply_args(&args).unwrap().unwrap();
    assert_eq!(req.installer, path);
    assert_eq!(req.wait_pid, std::process::id());
    assert!(!req.restart);
    let st = state_of(tmp.path());
    assert_eq!(st.app_exe.as_deref(), source.to_str());
    assert!(
        st.attempt.is_none(),
        "attempt is recorded by the helper, not at spawn"
    );
    drop(launched);
}

#[test]
fn cancel_token_is_reusable() {
    let t = CancelToken::new();
    t.cancel();
    assert!(t.is_cancelled());
    t.reset();
    assert!(!t.is_cancelled());
}

#[cfg(windows)]
#[test]
fn helper_lock_coexists_with_app_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    let second = crate::verify::open_locked(&path).expect("helper lock while app holds one");
    assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err());
    drop(v);
    // The helper's lock alone still blocks writers once the app is gone.
    assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err());
    assert!(std::fs::remove_file(&path).is_err());
    drop(second);
}

#[cfg(windows)]
#[test]
fn wait_for_pid_behaviour() {
    use crate::install::wait_for_pid;
    // Our own process does not exit: times out.
    assert!(!wait_for_pid(
        std::process::id(),
        Duration::from_millis(100)
    ));
    // A process that already exited (pid no longer valid): returns at once.
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--list")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    drop(child);
    assert!(wait_for_pid(pid, Duration::from_secs(5)));
}

// Windows kurulum yardımcısı ve kayıt defteri yolu.
#[cfg(windows)]
#[test]
fn portable_detection() {
    use crate::InstallKind::{Installed, Portable};
    use crate::portable::{PORTABLE_MARKER, classify, parse_install_location};
    let tmp = tempfile::tempdir().unwrap();
    let install = tmp.path().join("Flowy");
    std::fs::create_dir_all(install.join("bin")).unwrap();
    let exe = install.join("flowy.exe");
    std::fs::write(&exe, b"MZ").unwrap();
    assert_eq!(classify(&exe, Some(&install)), Installed);
    assert_eq!(
        classify(&install.join("bin").join("x.exe"), Some(&install)),
        Installed
    );
    // Outside the install dir, or a sibling dir sharing the prefix.
    let other = tmp.path().join("Flowy-old");
    std::fs::create_dir_all(&other).unwrap();
    assert_eq!(classify(&other.join("flowy.exe"), Some(&install)), Portable);
    assert_eq!(
        classify(&tmp.path().join("flowy.exe"), Some(&install)),
        Portable
    );
    // Unknown or missing install dir.
    assert_eq!(classify(&exe, None), Portable);
    assert_eq!(classify(&exe, Some(&tmp.path().join("missing"))), Portable);
    // The marker wins even inside the install dir.
    std::fs::write(install.join(PORTABLE_MARKER), b"").unwrap();
    assert_eq!(classify(&exe, Some(&install)), Portable);
    // Registry value cleanup (NSIS writes it quoted).
    assert_eq!(
        parse_install_location("\"C:\\Users\\a\\AppData\\Local\\Flowy\"\0"),
        Some(PathBuf::from(r"C:\Users\a\AppData\Local\Flowy"))
    );
    assert_eq!(parse_install_location("\"\""), None);
    assert_eq!(parse_install_location("relative\\dir"), None);
}

#[test]
fn portable_copy_reports_but_does_not_install() {
    let tmp = tempfile::tempdir().unwrap();
    let sig = sign(PAYLOAD, "Flowy_0.2.0_x64-setup.exe");
    let srv = release_server("v0.2.0", PAYLOAD, Some(sig), None);
    let mut u = updater(&srv.base, "0.1.0", tmp.path());
    u.install_kind = crate::InstallKind::Portable;
    assert_eq!(u.install_kind(), crate::InstallKind::Portable);
    // check() still reports the new version.
    let info = available(&u);
    assert_eq!(info.version, semver::Version::new(0, 2, 0));
    let hits = srv.hits.load(Ordering::SeqCst);
    let err = u.download(&info, &CancelToken::new(), |_| {}).unwrap_err();
    assert!(matches!(err, UpdateError::PortableUnsupported), "{err:?}");
    assert_eq!(srv.hits.load(Ordering::SeqCst), hits, "no download traffic");
    assert!(matches!(
        u.resume_pending(),
        Err(UpdateError::PortableUnsupported)
    ));
    assert_eq!(
        UpdateError::PortableUnsupported.to_string(),
        "Taşınabilir sürümde otomatik güncelleme yok; yeni sürümü GitHub sayfasından indir."
    );
}

#[test]
fn launch_refuses_in_portable_copy() {
    // The test binary lives in target/, outside the per-user install dir.
    assert_eq!(crate::InstallKind::detect(), crate::InstallKind::Portable);
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    let Err(err) = v.launch_after_exit(crate::InstallerUi::Passive, true) else {
        panic!("portable copy must not launch");
    };
    assert!(matches!(err.error, UpdateError::PortableUnsupported));
    assert_eq!(err.installer.path(), path);
    assert!(!path.parent().unwrap().join(crate::HELPER_EXE_NAME).exists());
}

/// Every file under `dir` with its bytes.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push((p.clone(), std::fs::read(&p).unwrap()));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn portable_leaves_installed_state_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let (srv, v) = downloaded(tmp.path());
    drop(v);
    let updates = tmp.path().join("updates");
    // The installed copy launched 0.2.0 long ago (grace elapsed) and has a
    // stale run dir: reconcile/cleanup would rewrite or delete all of it.
    let mut st = crate::state::UpdateState::load(&updates);
    st.attempt = Some(crate::state::Stamp {
        version: "0.2.0".into(),
        at: 1,
    });
    st.save(&updates).unwrap();
    let stale = updates.join("run-stale");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("x.tmp"), b"x").unwrap();
    let before = snapshot(tmp.path());
    let u = Updater::with_config_kind(
        "0.1.0",
        tmp.path().to_path_buf(),
        Endpoints {
            api_url: format!("{}/latest", srv.base),
            allowed_hosts: vec!["127.0.0.1".to_owned()],
            require_https: false,
        },
        vec![Cow::Owned(test_pub(0))],
        crate::InstallKind::Portable,
    )
    .unwrap();
    // Reported as available, not deferred by the installed copy's state.
    let info = available(&u);
    assert!(u.download(&info, &CancelToken::new(), |_| {}).is_err());
    assert!(u.resume_pending().is_err());
    crate::cleanup_stale_downloads(tmp.path()); // test binary is portable
    drop(u);
    assert_eq!(snapshot(tmp.path()), before);
    // Control: an installed updater does rewrite it.
    let _ = updater(&srv.base, "0.1.0", tmp.path());
    assert_ne!(snapshot(tmp.path()), before);
}

#[test]
fn helper_gets_app_local_runtime_dlls() {
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    let app = tmp.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    let source = app.join("Flowy.exe");
    std::fs::write(&source, b"MZ app bytes").unwrap();
    // Two of the three runtime DLLs, plus files that must never be copied.
    std::fs::write(app.join("msvcp140.dll"), b"msvcp").unwrap();
    std::fs::write(app.join("vcruntime140.dll"), b"vcrt").unwrap();
    std::fs::write(app.join("evil.dll"), b"x").unwrap();
    std::fs::write(app.join("version.dll"), b"x").unwrap();
    let run = path.parent().unwrap().to_path_buf();
    let launched = v
        .launch_with_helper(&source, crate::InstallerUi::Silent, false, |_, _| Ok(()))
        .expect("launched");
    assert_eq!(std::fs::read(run.join("msvcp140.dll")).unwrap(), b"msvcp");
    assert_eq!(
        std::fs::read(run.join("vcruntime140.dll")).unwrap(),
        b"vcrt"
    );
    assert!(!run.join("vcruntime140_1.dll").exists());
    assert!(!run.join("evil.dll").exists() && !run.join("version.dll").exists());
    #[cfg(windows)]
    assert!(
        std::fs::OpenOptions::new()
            .write(true)
            .open(run.join("vcruntime140.dll"))
            .is_err(),
        "DLL copy is locked"
    );
    drop(launched);
}

#[test]
fn failed_dll_copy_hands_installer_back() {
    let tmp = tempfile::tempdir().unwrap();
    let (_srv, v) = downloaded(tmp.path());
    let path = v.path().to_path_buf();
    let run = path.parent().unwrap().to_path_buf();
    let app = tmp.path().join("app");
    std::fs::create_dir_all(&app).unwrap();
    let source = app.join("Flowy.exe");
    std::fs::write(&source, b"MZ app bytes").unwrap();
    std::fs::write(app.join("msvcp140.dll"), b"msvcp").unwrap();
    // Present but not a copyable file.
    std::fs::create_dir_all(app.join("vcruntime140_1.dll")).unwrap();
    let err = v
        .launch_with_helper(&source, crate::InstallerUi::Passive, true, |_, _| {
            panic!("must not spawn")
        })
        .unwrap_err();
    assert!(
        matches!(err.error, UpdateError::Launch(_)),
        "{:?}",
        err.error
    );
    assert_eq!(err.installer.path(), path);
    assert!(!run.join(crate::HELPER_EXE_NAME).exists());
    assert!(!run.join("msvcp140.dll").exists());
    assert!(!run.join("vcruntime140_1.dll").exists());
    // Spawn failure also removes the DLL copies.
    std::fs::remove_dir(app.join("vcruntime140_1.dll")).unwrap();
    let err = err
        .installer
        .launch_with_helper(&source, crate::InstallerUi::Passive, true, |_, _| {
            Err(UpdateError::Launch("x".into()))
        })
        .unwrap_err();
    assert_eq!(err.installer.path(), path);
    assert!(!run.join(crate::HELPER_EXE_NAME).exists());
    assert!(!run.join("msvcp140.dll").exists());
}
