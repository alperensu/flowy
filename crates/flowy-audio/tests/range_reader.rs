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
fn follows_redirect_and_remembers_host() {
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
    assert_eq!(
        rw.remembered.lock().unwrap().clone(),
        vec![(front.authority(), target.authority())]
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
