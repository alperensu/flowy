#![allow(dead_code)]
//! Tiny local HTTP server with Range support for tests.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use flowy_plugin_api::{AudioCodec, AudioStream};
use tiny_http::{Header, Response, Server};

#[derive(Clone)]
pub enum Behavior {
    Normal,
    /// Ignore `Range` and always answer 200 with the whole body.
    IgnoreRange,
    /// Always answer 403 (expired signed URL).
    Forbidden,
    /// Answer 302 to this absolute URL.
    Redirect(String),
    /// Serve the first `n` requests normally, then sleep this long before answering each later one.
    StallAfter(usize, Duration),
    /// Answer 503 while the flag is set, else normally.
    Down(Arc<AtomicBool>),
    /// Answer 206 with a range that was not asked for.
    WrongRange,
}

pub struct TestServer {
    pub base: String,
    pub hits: Arc<AtomicUsize>,
    /// First byte of every range answered with data, in order.
    pub served: Arc<Mutex<Vec<u64>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TestServer {
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }
    /// `host:port` of the server.
    pub fn authority(&self) -> String {
        self.base.trim_start_matches("http://").to_string()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub fn serve(body: Vec<u8>, behavior: Behavior) -> TestServer {
    let server = Server::http("127.0.0.1:0").expect("bind");
    let addr = server.server_addr().to_ip().expect("ip addr");
    let stop = Arc::new(AtomicBool::new(false));
    let hits = Arc::new(AtomicUsize::new(0));
    let served = Arc::new(Mutex::new(Vec::new()));
    let (stop2, hits2, served2) = (stop.clone(), hits.clone(), served.clone());
    let handle = std::thread::spawn(move || {
        while !stop2.load(Ordering::SeqCst) {
            let Ok(Some(rq)) = server.recv_timeout(Duration::from_millis(50)) else {
                continue;
            };
            let nth = hits2.fetch_add(1, Ordering::SeqCst) + 1;
            if let Behavior::StallAfter(n, d) = &behavior
                && nth > *n
            {
                std::thread::sleep(*d);
            }
            match &behavior {
                Behavior::Forbidden => {
                    let _ = rq.respond(Response::empty(403));
                    continue;
                }
                Behavior::Redirect(to) => {
                    let h = Header::from_bytes(&b"Location"[..], to.as_bytes()).unwrap();
                    let _ = rq.respond(Response::empty(302).with_header(h));
                    continue;
                }
                Behavior::Down(down) if down.load(Ordering::SeqCst) => {
                    let _ = rq.respond(Response::empty(503));
                    continue;
                }
                Behavior::WrongRange => {
                    let cr = Header::from_bytes(&b"Content-Range"[..], &b"bytes 7-9/99"[..]);
                    let _ = rq.respond(
                        Response::from_data(vec![0; 3])
                            .with_status_code(206)
                            .with_header(cr.unwrap()),
                    );
                    continue;
                }
                Behavior::Down(_) => {}
                Behavior::Normal | Behavior::StallAfter(..) | Behavior::IgnoreRange => {}
            }
            let total = body.len() as u64;
            let ignore = matches!(behavior, Behavior::IgnoreRange);
            let range = rq
                .headers()
                .iter()
                .find(|h| h.field.equiv("Range"))
                .and_then(|h| h.value.as_str().strip_prefix("bytes=").map(str::to_string))
                .filter(|_| !ignore);
            match range {
                Some(r) => {
                    let (a, b) = r.split_once('-').unwrap();
                    let start: u64 = a.parse().unwrap();
                    served2.lock().unwrap().push(start);
                    let end: u64 = b
                        .parse::<u64>()
                        .map(|e| e.min(total - 1))
                        .unwrap_or(total - 1);
                    let slice = body[start as usize..=end as usize].to_vec();
                    let cr = format!("bytes {start}-{end}/{total}");
                    let resp = Response::from_data(slice)
                        .with_status_code(206)
                        .with_header(
                            Header::from_bytes(&b"Content-Range"[..], cr.as_bytes()).unwrap(),
                        );
                    let _ = rq.respond(resp);
                }
                None => {
                    let _ = rq.respond(Response::from_data(body.clone()));
                }
            }
        }
    });
    TestServer {
        base: format!("http://{addr}"),
        hits,
        served,
        stop,
        handle: Some(handle),
    }
}

pub fn stream(url: String, len: Option<u64>) -> AudioStream {
    AudioStream {
        url,
        codec: AudioCodec::Aac,
        bitrate: 128_000,
        content_length: len,
        expires_at: None,
        loudness_db: None,
        headers: vec![],
    }
}

pub fn fixture() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/tone_44k.m4a"
    ))
    .expect("fixture")
}

/// Deterministic pseudo-random bytes.
pub fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + i / 251) % 256) as u8).collect()
}

pub fn fixture_named(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("fixture")
}
