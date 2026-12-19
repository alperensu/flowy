//! A loopback-only HTTP gateway that turns a mirrored `lan` track into an ordinary
//! `http://127.0.0.1:<port>/...` range input, which the audio layer already plays (it accepts
//! plain http for loopback). The gateway adds the bearer token and speaks to the host over the
//! pinned TLS connection, so the player never sees a credential or a certificate.
//!
//! A complete offline copy is served from disk, so an offline track plays with the host gone.
//!
//! Defences: loopback bind only; an unguessable per-process path secret; the `Host` header must
//! be exactly `127.0.0.1:<port>` (DNS rebinding); no `Origin`; GET/HEAD only; opaque ids only.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flowy_store::{is_uuid_like, split_lan_track_id};
use rand::rngs::StdRng;
use rand::{RngCore, SeedableRng};
use subtle::ConstantTimeEq;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::client::LanError;
use crate::receiver::LanReceiver;
use crate::wire::audio_mime;

/// Concurrent requests the gateway serves (each has its own thread).
const MAX_INFLIGHT: usize = 8;

pub struct LanGateway {
    port: u16,
    secret: String,
    server: Arc<Server>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

fn header(name: &str, value: &str) -> Option<Header> {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).ok()
}

fn status_only(code: u16) -> Response<std::io::Empty> {
    Response::new(
        StatusCode(code),
        header("Cache-Control", "no-store").into_iter().collect(),
        std::io::empty(),
        Some(0),
        None,
    )
}

fn req_header(req: &Request, name: &str) -> Option<String> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str().to_string())
}

impl LanGateway {
    /// Starts the gateway on a free loopback port.
    pub fn start(receiver: Arc<LanReceiver>) -> anyhow::Result<Self> {
        let server = Server::http("127.0.0.1:0")
            .map_err(|e| anyhow::anyhow!("LAN geçidi başlatılamadı: {e}"))?;
        let port = match server.server_addr() {
            tiny_http::ListenAddr::IP(SocketAddr::V4(a)) => a.port(),
            _ => anyhow::bail!("LAN geçidi beklenmeyen adreste"),
        };
        let mut raw = [0u8; 24];
        StdRng::from_os_rng().fill_bytes(&mut raw);
        let secret = URL_SAFE_NO_PAD.encode(raw);
        let server = Arc::new(server);
        let stop = Arc::new(AtomicBool::new(false));
        let inflight = Arc::new(AtomicUsize::new(0));
        let thread = {
            let (server, stop, secret) = (server.clone(), stop.clone(), secret.clone());
            std::thread::Builder::new()
                .name("flowy-lan-gateway".into())
                .spawn(move || {
                    while !stop.load(Ordering::SeqCst) {
                        let Ok(Some(req)) = server.recv_timeout(Duration::from_millis(200)) else {
                            continue;
                        };
                        if inflight.fetch_add(1, Ordering::SeqCst) >= MAX_INFLIGHT {
                            inflight.fetch_sub(1, Ordering::SeqCst);
                            let _ = req.respond(status_only(503));
                            continue;
                        }
                        let (receiver, secret, inflight) =
                            (receiver.clone(), secret.clone(), inflight.clone());
                        let spawned = std::thread::Builder::new()
                            .name("flowy-lan-gw-req".into())
                            .spawn({
                                let inflight = inflight.clone();
                                move || {
                                    handle(&receiver, &secret, port, req);
                                    inflight.fetch_sub(1, Ordering::SeqCst);
                                }
                            });
                        if spawned.is_err() {
                            inflight.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                })?
        };
        Ok(Self {
            port,
            secret,
            server,
            stop,
            thread: Mutex::new(Some(thread)),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The address the audio layer plays for a `lan` track id (`<host>_<track>`).
    pub fn url_for(&self, lan_track_id: &str) -> Option<String> {
        let (host, track) = split_lan_track_id(lan_track_id)?;
        Some(format!(
            "http://127.0.0.1:{}/{}/{host}/{track}",
            self.port, self.secret
        ))
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.server.unblock();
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

fn handle(receiver: &LanReceiver, secret: &str, port: u16, req: Request) {
    let head = *req.method() == Method::Head;
    if !head && *req.method() != Method::Get {
        let _ = req.respond(status_only(405));
        return;
    }
    if req_header(&req, "Origin").is_some() {
        let _ = req.respond(status_only(403));
        return;
    }
    if req_header(&req, "Host").as_deref() != Some(format!("127.0.0.1:{port}").as_str()) {
        let _ = req.respond(status_only(403));
        return;
    }
    let url = req.url().split('?').next().unwrap_or("").to_string();
    let parts: Vec<&str> = url.split('/').collect();
    let ["", given, host, track] = parts.as_slice() else {
        let _ = req.respond(status_only(404));
        return;
    };
    if !bool::from(given.as_bytes().ct_eq(secret.as_bytes()))
        || !is_uuid_like(host)
        || !is_uuid_like(track)
    {
        let _ = req.respond(status_only(404));
        return;
    }
    let (host, track) = (host.to_string(), track.to_string());
    let range = req_header(&req, "Range");
    let if_range = req_header(&req, "If-Range");
    // A complete offline copy wins: it plays with the host away.
    if let Some((path, row)) = receiver.offline_file(&host, &track)
        && let Ok(file) = File::open(path)
    {
        serve_file(
            req,
            file,
            row.expected_len,
            &row.container,
            &row.media_rev,
            range,
            if_range,
            head,
        );
        return;
    }
    proxy(receiver, req, &host, &track, range, if_range, head);
}

#[allow(clippy::too_many_arguments)]
fn serve_file(
    req: Request,
    mut file: File,
    len: u64,
    container: &str,
    rev: &str,
    range: Option<String>,
    if_range: Option<String>,
    head: bool,
) {
    let etag = format!("\"{rev}\"");
    let plan = crate::server::plan_range(range.as_deref(), if_range.as_deref(), &etag, len);
    let mut headers: Vec<Header> = ["Accept-Ranges: bytes", "Cache-Control: no-store"]
        .iter()
        .filter_map(|h| {
            let (k, v) = h.split_once(": ")?;
            header(k, v)
        })
        .collect();
    headers.extend(header("ETag", &etag));
    headers.extend(header("Content-Type", audio_mime(container)));
    let (status, start, count) = match plan {
        crate::server::RangePlan::Unsatisfiable => {
            let mut h = headers;
            h.extend(header("Content-Range", &format!("bytes */{len}")));
            let _ = req.respond(Response::new(
                StatusCode(416),
                h,
                std::io::empty(),
                Some(0),
                None,
            ));
            return;
        }
        crate::server::RangePlan::Full => (200, 0, len),
        crate::server::RangePlan::Partial(a, b) => (206, a, b - a + 1),
    };
    if status == 206 {
        headers.extend(header(
            "Content-Range",
            &format!("bytes {start}-{}/{len}", start + count - 1),
        ));
    }
    if head || count == 0 {
        let _ = req.respond(Response::new(
            StatusCode(status),
            headers,
            std::io::empty(),
            Some(usize::try_from(count).unwrap_or(0)),
            None,
        ));
        return;
    }
    if file.seek(SeekFrom::Start(start)).is_err() {
        let _ = req.respond(status_only(500));
        return;
    }
    let Ok(size) = usize::try_from(count) else {
        let _ = req.respond(status_only(500));
        return;
    };
    let _ = req.respond(Response::new(
        StatusCode(status),
        headers,
        file.take(count),
        Some(size),
        None,
    ));
}

fn proxy(
    receiver: &LanReceiver,
    req: Request,
    host: &str,
    track: &str,
    range: Option<String>,
    if_range: Option<String>,
    head: bool,
) {
    // The host has no HEAD of its own through the client: a HEAD asks for the first byte.
    let (range_to_send, want_head) = if head {
        (Some("bytes=0-0".to_string()), true)
    } else {
        (range, false)
    };
    let upstream = receiver
        .stream_client(host)
        .and_then(|c| c.audio(track, range_to_send.as_deref(), if_range.as_deref()));
    let resp = match upstream {
        Ok(r) => r,
        Err(LanError::NotFound) => return drop(req.respond(status_only(404))),
        Err(LanError::Unauthorized) => return drop(req.respond(status_only(401))),
        Err(LanError::Changed) => return drop(req.respond(status_only(409))),
        Err(_) => return drop(req.respond(status_only(502))),
    };
    let status = resp.status().as_u16();
    let mut headers = Vec::new();
    for name in ["Content-Type", "Content-Range", "Accept-Ranges", "ETag"] {
        if let Some(v) = resp.headers().get(name).and_then(|v| v.to_str().ok()) {
            headers.extend(header(name, v));
        }
    }
    headers.extend(header("Cache-Control", "no-store"));
    if want_head {
        // Report the full length the way a HEAD would, from Content-Range's total.
        let total = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit('/').next())
            .and_then(|t| t.parse::<usize>().ok());
        let _ = req.respond(Response::new(
            StatusCode(200),
            headers
                .into_iter()
                .filter(|h| {
                    !h.field
                        .as_str()
                        .as_str()
                        .eq_ignore_ascii_case("Content-Range")
                })
                .collect(),
            std::io::empty(),
            total,
            None,
        ));
        return;
    }
    let len = resp.content_length().and_then(|l| usize::try_from(l).ok());
    let _ = req.respond(Response::new(StatusCode(status), headers, resp, len, None));
}
