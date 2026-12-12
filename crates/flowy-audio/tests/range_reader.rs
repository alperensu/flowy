mod common;

use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

use common::{Behavior, pattern, serve, stream};
use flowy_audio::range_reader::{RangeError, RangeReader, default_client, is_expired};
use flowy_plugin_api::{NoRewrite, UrlRewriter};

const THREE_MIB: usize = 3 * 1024 * 1024;

#[test]
fn reads_whole_body_and_seeks() {
    let body = pattern(THREE_MIB);
    let srv = serve(body.clone(), Behavior::Normal);
    let mut r = RangeReader::new(
        default_client(),
        stream(srv.url("/a.m4a"), Some(body.len() as u64)),
        Arc::new(NoRewrite),
    )
    .unwrap();

    let mut got = Vec::new();
    r.read_to_end(&mut got).unwrap();
    assert_eq!(got.len(), body.len());
    assert!(got == body, "sequential read mismatch");

    assert_eq!(r.seek(SeekFrom::Start(2_500_000)).unwrap(), 2_500_000);
    let mut buf = vec![0u8; 4096];
    r.read_exact(&mut buf).unwrap();
    assert_eq!(buf, body[2_500_000..2_500_000 + 4096]);

    // Seeking back works too, and a read straddling a chunk boundary is contiguous.
    r.seek(SeekFrom::Start(1_048_576 - 10)).unwrap();
    let mut buf = vec![0u8; 20];
    r.read_exact(&mut buf).unwrap();
    assert_eq!(buf, body[1_048_576 - 10..1_048_576 + 10]);
}

#[test]
fn learns_length_from_content_range_when_unknown() {
    let body = pattern(THREE_MIB);
    let srv = serve(body.clone(), Behavior::Normal);
    let r = RangeReader::new(
        default_client(),
        stream(srv.url("/a.m4a"), None),
        Arc::new(NoRewrite),
    )
    .unwrap();
    assert_eq!(r.len(), body.len() as u64);
}

#[derive(Default)]
struct Recording {
    failover_to: Mutex<Option<String>>,
    remembered: Mutex<Vec<(String, String)>>,
}

impl UrlRewriter for Recording {
    fn rewrite(&self, url: &str) -> String {
        url.to_string()
    }
    fn failover(&self, _url: &str) -> Option<String> {
        self.failover_to.lock().unwrap().take()
    }
    fn remember(&self, from_host: &str, to_host: &str) {
        self.remembered
            .lock()
            .unwrap()
            .push((from_host.to_string(), to_host.to_string()));
    }
}

#[test]
fn fails_over_when_first_host_is_unreachable() {
    let body = pattern(300_000);
    let srv = serve(body.clone(), Behavior::Normal);
    // An unused port: bind, note it, release it.
    let dead = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let rw = Arc::new(Recording::default());
    *rw.failover_to.lock().unwrap() = Some(srv.url("/a.m4a"));

    let mut r = RangeReader::new(
        default_client(),
        stream(format!("http://{dead}/a.m4a"), Some(body.len() as u64)),
        rw.clone(),
    )
    .unwrap();
    let mut got = Vec::new();
    r.read_to_end(&mut got).unwrap();
    assert!(got == body);

    let remembered = rw.remembered.lock().unwrap().clone();
    assert_eq!(remembered, vec![(dead.to_string(), srv.authority())]);
}

#[test]
fn follows_redirect_but_does_not_remember_its_host() {
    let body = pattern(100_000);
    let target = serve(body.clone(), Behavior::Normal);
    let front = serve(Vec::new(), Behavior::Redirect(target.url("/real.m4a")));
    let rw = Arc::new(Recording::default());
    let mut r = RangeReader::new(
        default_client(),
        stream(front.url("/a.m4a"), Some(body.len() as u64)),
        rw.clone(),
    )
    .unwrap();
    let mut got = Vec::new();
    r.read_to_end(&mut got).unwrap();
    assert!(got == body);
    // A redirect target is valid only with its own signed query; it must not be applied to
    // other tracks' URLs (googlevideo answers 400).
    assert!(rw.remembered.lock().unwrap().is_empty());
}

/// Regression: dead ISP cache node -> `mn` failover node -> 302 -> CDN node. Only the failover
/// host is remembered; remembering the redirect target made every later track fail with 400.
#[test]
fn failover_then_redirect_remembers_failover_host_only() {
    let body = pattern(300_000);
    let target = serve(body.clone(), Behavior::Normal);
    let front = serve(Vec::new(), Behavior::Redirect(target.url("/real.m4a")));
    let dead = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let rw = Arc::new(Recording::default());
    *rw.failover_to.lock().unwrap() = Some(front.url("/a.m4a"));
    let mut r = RangeReader::new(
        default_client(),
        stream(format!("http://{dead}/a.m4a"), Some(body.len() as u64)),
        rw.clone(),
    )
    .unwrap();
    let mut got = Vec::new();
    r.read_to_end(&mut got).unwrap();
    assert!(got == body);
    assert_eq!(
        rw.remembered.lock().unwrap().clone(),
        vec![(dead.to_string(), front.authority())]
    );
}

#[test]
fn forbidden_response_is_reported_as_expired() {
    let srv = serve(Vec::new(), Behavior::Forbidden);
    let mut r = RangeReader::new(
        default_client(),
        stream(srv.url("/a.m4a"), Some(1000)),
        Arc::new(NoRewrite),
    )
    .unwrap();
    let mut buf = [0u8; 16];
    let err = r.read(&mut buf).unwrap_err();
    assert!(is_expired(&err));
    let inner = err.get_ref().and_then(|e| e.downcast_ref::<RangeError>());
    assert!(matches!(inner, Some(RangeError::Expired)));
}

// ---- hostile server behavior ----

/// Serves every request with `respond(request_index)` -> (status, extra headers, body).
fn hostile(
    respond: impl Fn(usize) -> (u16, Vec<(&'static str, String)>, Vec<u8>) + Send + 'static,
) -> (String, Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::Ordering;
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop2 = stop.clone();
    std::thread::spawn(move || {
        let mut n = 0;
        while !stop2.load(Ordering::SeqCst) {
            let Ok(Some(rq)) = server.recv_timeout(std::time::Duration::from_millis(50)) else {
                continue;
            };
            let (status, headers, body) = respond(n);
            n += 1;
            let mut resp = tiny_http::Response::from_data(body).with_status_code(status);
            for (k, v) in headers {
                resp = resp.with_header(
                    tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap(),
                );
            }
            let _ = rq.respond(resp);
        }
    });
    (format!("http://{addr}/a.m4a"), stop)
}

fn first_read_err(url: String, len: u64) -> std::io::Error {
    let mut r = RangeReader::new(
        default_client(),
        stream(url, Some(len)),
        Arc::new(NoRewrite),
    )
    .unwrap();
    let mut buf = [0u8; 16];
    r.read(&mut buf).unwrap_err()
}

#[test]
fn oversized_206_body_is_rejected() {
    let (url, stop) = hostile(|_| {
        (
            206,
            vec![("Content-Range", "bytes 0-1048575/2097152".into())],
            vec![7u8; 2 * 1024 * 1024],
        )
    });
    let e = first_read_err(url, 2 * 1024 * 1024);
    assert!(
        e.to_string().contains("larger") || e.to_string().contains("exceeds"),
        "{e}"
    );
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[test]
fn wrong_content_range_start_is_rejected() {
    let (url, stop) = hostile(|_| {
        (
            206,
            vec![("Content-Range", "bytes 5-1048580/1048581".into())],
            vec![7u8; 1048576],
        )
    });
    let e = first_read_err(url, 1048581);
    assert!(e.to_string().contains("content-range starts"), "{e}");
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[test]
fn oversized_200_body_is_rejected() {
    let (url, stop) = hostile(|_| (200, vec![], vec![1u8; 65 * 1024 * 1024]));
    let e = first_read_err(url, 1024 * 1024);
    assert!(
        e.to_string().contains("too large") || e.to_string().contains("exceeds"),
        "{e}"
    );
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[test]
fn absurd_length_is_rejected() {
    let r = RangeReader::new(
        default_client(),
        stream("http://127.0.0.1:9/a.m4a".into(), Some(3 << 30)),
        Arc::new(NoRewrite),
    );
    assert!(r.is_err());
}

#[test]
fn non_https_redirect_to_googlevideo_is_refused() {
    let srv = serve(
        pattern(1000),
        Behavior::Redirect("http://rr1---sn-a.googlevideo.com/x".into()),
    );
    let e = first_read_err(srv.url("/a.m4a"), 1000);
    assert!(e.to_string().contains("untrusted"), "{e}");
}

#[test]
fn stalled_server_times_out_instead_of_blocking_forever() {
    let (url, stop) = hostile(|_| {
        std::thread::sleep(std::time::Duration::from_secs(3));
        (200, vec![], vec![0u8; 10])
    });
    let mut r =
        RangeReader::new(default_client(), stream(url, Some(10)), Arc::new(NoRewrite)).unwrap();
    r.set_wait_timeout(std::time::Duration::from_millis(300));
    let t = std::time::Instant::now();
    let e = r.read(&mut [0u8; 4]).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
    assert!(t.elapsed() < std::time::Duration::from_secs(2));
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Rewrites/failovers leaving the stream policy (https `*.googlevideo.com` or the stream's own
/// host) are ignored: the reader neither uses nor trusts them.
struct Hostile;

impl UrlRewriter for Hostile {
    fn rewrite(&self, _url: &str) -> String {
        "https://evil.example.com/a.m4a".into()
    }
    fn failover(&self, _url: &str) -> Option<String> {
        Some("https://evil.example.com/b.m4a".into())
    }
    fn remember(&self, _from: &str, _to: &str) {}
}

#[test]
fn hostile_rewrite_is_ignored_and_original_url_is_used() {
    let body = pattern(100_000);
    let srv = serve(body.clone(), Behavior::Normal);
    let mut r = RangeReader::new(
        default_client(),
        stream(srv.url("/a.m4a"), Some(body.len() as u64)),
        Arc::new(Hostile),
    )
    .unwrap();
    let mut got = Vec::new();
    r.read_to_end(&mut got).unwrap();
    assert!(got == body);
}

#[test]
fn hostile_failover_is_refused_and_errors_carry_no_url() {
    let dead = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let mut r = RangeReader::new(
        default_client(),
        stream(format!("http://{dead}/a.m4a?sig=SECRET"), Some(1000)),
        Arc::new(Hostile),
    )
    .unwrap();
    let mut buf = [0u8; 16];
    let err = r.read(&mut buf).unwrap_err().to_string();
    assert!(!err.contains("://"), "{err}");
    assert!(!err.contains("SECRET"), "{err}");
    assert!(!err.contains("evil"), "{err}");
}
