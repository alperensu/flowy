//! A loopback-only HTTP gateway that turns a mirrored `lan` track into an ordinary
//! `http://127.0.0.1:<port>/<host>/<track>` range input, which the audio layer already plays
//! (it accepts plain http for loopback). The gateway adds the bearer token and speaks to the
//! host over the pinned TLS connection, so the player never sees a credential or a certificate.
//!
//! A complete offline copy is served from disk, so an offline track plays with the host gone.
//!
//! Defences: bound to 127.0.0.1 only; connection cap enforced at accept (before any parsing);
//! header size cap and read/write timeouts; an unguessable per-process secret that travels in
//! the `X-Flowy-Gateway` request header (the player's loopback client never uses a proxy, and
//! URLs hold no secret); the `Host` header must be exactly `127.0.0.1:<port>` (DNS rebinding);
//! no `Origin`; GET/HEAD only; opaque ids only.

use std::convert::Infallible;
use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use flowy_store::{is_uuid_like, split_lan_track_id};
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use rand::rngs::StdRng;
use rand::{RngCore, SeedableRng};
use subtle::ConstantTimeEq;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};

use crate::client::LanError;
use crate::receiver::LanReceiver;
use crate::server::{RangePlan, plan_range};
use crate::stream::{HostBody, TimedIo, pump_reader};
use crate::wire::{MAX_HEADER_BYTES, audio_mime};

/// Concurrent connections the gateway serves; the rest are closed at accept.
const MAX_INFLIGHT: usize = 8;
/// A peer (the player) that makes no progress reading for this long is dropped.
const STALL: Duration = Duration::from_secs(30);
/// Upstream with no progress for this long is cut (readers cannot pile up).
const UPSTREAM_PROGRESS: Duration = Duration::from_secs(30);
/// Header carrying the gateway secret.
pub const GATEWAY_HEADER: &str = "X-Flowy-Gateway";

pub struct LanGateway {
    port: u16,
    secret: String,
    stop: Arc<AtomicBool>,
    shutdown: watch::Sender<bool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

type Resp = Response<HostBody>;

fn status_only(code: StatusCode) -> Resp {
    Response::builder()
        .status(code)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_LENGTH, 0)
        .body(HostBody::Empty)
        .expect("static response")
}

fn hdr(req: &Request<Incoming>, name: header::HeaderName) -> Option<String> {
    req.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

impl LanGateway {
    /// Starts the gateway on a free loopback port.
    pub fn start(receiver: Arc<LanReceiver>) -> anyhow::Result<Self> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|e| anyhow::anyhow!("LAN geçidi başlatılamadı: {e}"))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let mut raw = [0u8; 24];
        StdRng::from_os_rng().fill_bytes(&mut raw);
        let secret = URL_SAFE_NO_PAD.encode(raw);
        let stop = Arc::new(AtomicBool::new(false));
        let (shutdown, rx) = watch::channel(false);
        let thread = {
            let (stop, secret) = (stop.clone(), secret.clone());
            std::thread::Builder::new()
                .name("flowy-lan-gateway".into())
                .spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        return;
                    };
                    rt.block_on(serve(listener, receiver, secret, port, stop, rx));
                    rt.shutdown_timeout(Duration::from_secs(2));
                })?
        };
        Ok(Self {
            port,
            secret,
            stop,
            shutdown,
            thread: Mutex::new(Some(thread)),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The address the audio layer plays for a `lan` track id (`<host>_<track>`). It holds no
    /// secret: that goes in [`LanGateway::stream_headers`].
    pub fn url_for(&self, lan_track_id: &str) -> Option<String> {
        let (host, track) = split_lan_track_id(lan_track_id)?;
        Some(format!("http://127.0.0.1:{}/{host}/{track}", self.port))
    }

    /// Request headers the player must send with every gateway request (the secret).
    pub fn stream_headers(&self) -> Vec<(String, String)> {
        vec![(GATEWAY_HEADER.to_string(), self.secret.clone())]
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.shutdown.send(true);
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
    }
}

impl Drop for LanGateway {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn serve(
    listener: std::net::TcpListener,
    receiver: Arc<LanReceiver>,
    secret: String,
    port: u16,
    stop: Arc<AtomicBool>,
    mut shutdown: watch::Receiver<bool>,
) {
    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
        return;
    };
    let slots = Arc::new(Semaphore::new(MAX_INFLIGHT));
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            accepted = listener.accept() => {
                let Ok((tcp, _)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                // Over the cap: close before reading a byte.
                let Ok(permit) = slots.clone().try_acquire_owned() else {
                    drop(tcp);
                    continue;
                };
                let _ = tcp.set_nodelay(true);
                tokio::spawn(connection(
                    receiver.clone(),
                    secret.clone(),
                    port,
                    stop.clone(),
                    tcp,
                    permit,
                    shutdown.clone(),
                ));
            }
        }
    }
}

async fn connection(
    receiver: Arc<LanReceiver>,
    secret: String,
    port: u16,
    stop: Arc<AtomicBool>,
    tcp: tokio::net::TcpStream,
    // Held until the connection closes.
    _permit: OwnedSemaphorePermit,
    mut shutdown: watch::Receiver<bool>,
) {
    let service = service_fn(move |req: Request<Incoming>| {
        let (receiver, secret, stop) = (receiver.clone(), secret.clone(), stop.clone());
        async move { Ok::<_, Infallible>(handle(receiver, secret, port, stop, req).await) }
    });
    let conn = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(10))
        .max_buf_size(MAX_HEADER_BYTES)
        // One request per connection: the slot is free again as soon as the body is sent.
        .keep_alive(false)
        .serve_connection(TokioIo::new(TimedIo::new(tcp, STALL)), service);
    tokio::pin!(conn);
    tokio::select! {
        _ = &mut conn => {}
        _ = shutdown.changed() => {}
    }
}

async fn handle(
    receiver: Arc<LanReceiver>,
    secret: String,
    port: u16,
    stop: Arc<AtomicBool>,
    req: Request<Incoming>,
) -> Resp {
    let head = req.method() == Method::HEAD;
    if !head && req.method() != Method::GET {
        return status_only(StatusCode::METHOD_NOT_ALLOWED);
    }
    if req.headers().contains_key(header::ORIGIN) {
        return status_only(StatusCode::FORBIDDEN);
    }
    if hdr(&req, header::HOST).as_deref() != Some(format!("127.0.0.1:{port}").as_str()) {
        return status_only(StatusCode::FORBIDDEN);
    }
    let given = req
        .headers()
        .get(GATEWAY_HEADER)
        .map(HeaderValue::as_bytes)
        .unwrap_or_default();
    if !bool::from(given.ct_eq(secret.as_bytes())) {
        return status_only(StatusCode::NOT_FOUND);
    }
    let path = req.uri().path().to_string();
    let parts: Vec<&str> = path.split('/').collect();
    let ["", host, track] = parts.as_slice() else {
        return status_only(StatusCode::NOT_FOUND);
    };
    if !is_uuid_like(host) || !is_uuid_like(track) {
        return status_only(StatusCode::NOT_FOUND);
    }
    let (host, track) = (host.to_string(), track.to_string());
    let range = hdr(&req, header::RANGE);
    let if_range = hdr(&req, header::IF_RANGE);
    // A complete offline copy wins: it plays with the host away.
    let offline = {
        let (receiver, host, track) = (receiver.clone(), host.clone(), track.clone());
        tokio::task::spawn_blocking(move || receiver.offline_file(&host, &track))
            .await
            .ok()
            .flatten()
    };
    if let Some((path, row)) = offline
        && let Ok(file) = File::open(path)
    {
        return serve_file(
            file,
            row.expected_len,
            &row.container,
            &row.media_rev,
            range,
            if_range,
            head,
            &stop,
        );
    }
    proxy(&receiver, &host, &track, range, if_range, head, &stop).await
}

fn put(b: hyper::http::response::Builder, name: &str, v: &str) -> hyper::http::response::Builder {
    b.header(name, v)
}

#[allow(clippy::too_many_arguments)]
fn serve_file(
    mut file: File,
    len: u64,
    container: &str,
    rev: &str,
    range: Option<String>,
    if_range: Option<String>,
    head: bool,
    stop: &Arc<AtomicBool>,
) -> Resp {
    // The copy on disk must still be the size the row promised.
    if file.metadata().map(|m| m.len()).ok() != Some(len) {
        return status_only(StatusCode::NOT_FOUND);
    }
    let etag = format!("\"{rev}\"");
    let plan = plan_range(range.as_deref(), if_range.as_deref(), &etag, len);
    let base = |status: StatusCode| {
        Response::builder()
            .status(status)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CACHE_CONTROL, "no-store")
            .header(header::ETAG, etag.as_str())
            .header(header::CONTENT_TYPE, audio_mime(container))
    };
    let (status, start, count) = match plan {
        RangePlan::Unsatisfiable => {
            return base(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .header(header::CONTENT_LENGTH, 0)
                .body(HostBody::Empty)
                .expect("static response");
        }
        RangePlan::Full => (StatusCode::OK, 0, len),
        RangePlan::Partial(a, b) => (StatusCode::PARTIAL_CONTENT, a, b - a + 1),
    };
    let mut b = base(status).header(header::CONTENT_LENGTH, count);
    if status == StatusCode::PARTIAL_CONTENT {
        b = b.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{len}", start + count - 1),
        );
    }
    // HEAD: the same status and headers a GET would have, no body.
    if head || count == 0 {
        return b.body(HostBody::Empty).expect("static response");
    }
    if file.seek(SeekFrom::Start(start)).is_err() {
        return status_only(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(2);
    let cancel = [stop.clone()];
    std::thread::spawn(move || pump_reader(file, count, &tx, &cancel, STALL));
    b.body(HostBody::stream(rx, None)).expect("static response")
}

#[allow(clippy::too_many_arguments)]
async fn proxy(
    receiver: &Arc<LanReceiver>,
    host: &str,
    track: &str,
    range: Option<String>,
    if_range: Option<String>,
    head: bool,
    stop: &Arc<AtomicBool>,
) -> Resp {
    let client = {
        let (receiver, host) = (receiver.clone(), host.to_string());
        match tokio::task::spawn_blocking(move || receiver.stream_client(&host)).await {
            Ok(Ok(c)) => c,
            Ok(Err(LanError::NotFound)) => return status_only(StatusCode::NOT_FOUND),
            Ok(Err(LanError::Unauthorized)) => return status_only(StatusCode::UNAUTHORIZED),
            _ => return status_only(StatusCode::BAD_GATEWAY),
        }
    };
    // HEAD goes upstream as a HEAD: the host answers it with the same status and headers a
    // GET would carry (206/416 included), so nothing is invented here.
    let upstream = client
        .audio_async(
            head,
            track,
            range.as_deref(),
            if_range.as_deref(),
            UPSTREAM_PROGRESS,
        )
        .await;
    let mut resp = match upstream {
        Ok(r) => r,
        Err(LanError::NotFound) => return status_only(StatusCode::NOT_FOUND),
        Err(LanError::Unauthorized) => return status_only(StatusCode::UNAUTHORIZED),
        Err(LanError::Changed) => return status_only(StatusCode::CONFLICT),
        Err(_) => return status_only(StatusCode::BAD_GATEWAY),
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut b = Response::builder()
        .status(status)
        .header(header::CACHE_CONTROL, "no-store");
    for name in [
        "Content-Type",
        "Content-Range",
        "Accept-Ranges",
        "ETag",
        "Content-Length",
    ] {
        if let Some(v) = resp.headers().get(name).and_then(|v| v.to_str().ok()) {
            b = put(b, name, v);
        }
    }
    let count: u64 = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if head || count == 0 || status == StatusCode::RANGE_NOT_SATISFIABLE {
        return b.body(HostBody::Empty).expect("static response");
    }
    let (tx, rx) = mpsc::channel::<io::Result<Bytes>>(2);
    let stop = stop.clone();
    UPSTREAM_READERS.fetch_add(1, Ordering::SeqCst);
    tokio::spawn(async move {
        let mut left = count;
        // Ends when the player's connection goes away (the body, and with it `rx`, is
        // dropped), when upstream makes no progress for the timeout, or on stop.
        loop {
            if left == 0 || stop.load(Ordering::SeqCst) {
                break;
            }
            let chunk = tokio::select! {
                _ = tx.closed() => break,
                c = tokio::time::timeout(UPSTREAM_PROGRESS, resp.chunk()) => c,
            };
            match chunk {
                Ok(Ok(Some(c))) if c.len() as u64 <= left => {
                    left -= c.len() as u64;
                    if tx.send(Ok(c)).await.is_err() {
                        break;
                    }
                }
                Ok(Ok(None)) if left == 0 => break,
                _ => {
                    let _ = tx.send(Err(io::Error::other("upstream"))).await;
                    break;
                }
            }
        }
        UPSTREAM_READERS.fetch_sub(1, Ordering::SeqCst);
    });
    b.body(HostBody::stream(rx, None)).expect("static response")
}

/// Upstream readers alive right now (tests check that closing the client ends them).
static UPSTREAM_READERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[doc(hidden)]
pub fn upstream_readers() -> usize {
    UPSTREAM_READERS.load(Ordering::SeqCst)
}
