//! Seekable, read-ahead reader over HTTP Range requests (1 MiB chunks, up to 2 chunks ahead).

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, unbounded};
use flowy_plugin_api::{AudioStream, UrlRewriter};
use symphonia::core::io::MediaSource;

/// Size of one Range request.
pub const CHUNK: u64 = 1024 * 1024;
/// How many chunks beyond the current one are fetched in the background.
pub const READAHEAD: u64 = 2;
const MAX_REDIRECTS: usize = 5;
const MAX_FAILOVERS: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum RangeError {
    /// HTTP 403/410: the signed stream URL is no longer valid and must be re-resolved.
    #[error("stream URL expired")]
    Expired,
    #[error("unexpected HTTP status {0}")]
    Http(u16),
    #[error("network error: {0}")]
    Network(String),
    #[error("invalid response: {0}")]
    Protocol(String),
}

impl From<RangeError> for io::Error {
    fn from(e: RangeError) -> Self {
        io::Error::other(e)
    }
}

/// True if `e` carries `RangeError::Expired`.
pub fn is_expired(e: &io::Error) -> bool {
    matches!(
        e.get_ref().and_then(|s| s.downcast_ref::<RangeError>()),
        Some(RangeError::Expired)
    )
}

/// Blocking HTTP client suited for `RangeReader`: short connect timeout (so node failover is quick)
/// and no automatic redirects (the reader follows them itself to learn which host works).
pub fn default_client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_millis(1500))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("reqwest client")
}

fn authority(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    let host = u.host_str()?;
    Some(match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    })
}

struct Shared {
    client: reqwest::blocking::Client,
    rewriter: Arc<dyn UrlRewriter>,
    headers: Vec<(String, String)>,
    url: Mutex<String>,
    expired: Arc<AtomicBool>,
}

struct Fetched {
    data: Vec<u8>,
    total: Option<u64>,
}

impl Shared {
    fn send(
        &self,
        url: &str,
        range: &str,
    ) -> Result<(reqwest::blocking::Response, String), reqwest::Error> {
        let mut url = url.to_string();
        let mut hops = 0;
        loop {
            let mut req = self.client.get(&url).header("Range", range);
            for (k, v) in &self.headers {
                if !k.eq_ignore_ascii_case("range") {
                    req = req.header(k.as_str(), v.as_str());
                }
            }
            let resp = req.send()?;
            if resp.status().is_redirection() && hops < MAX_REDIRECTS {
                let next = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|loc| reqwest::Url::parse(&url).ok()?.join(loc).ok());
                if let Some(next) = next {
                    url = next.to_string();
                    hops += 1;
                    continue;
                }
            }
            return Ok((resp, url));
        }
    }

    fn fetch(&self, start: u64, end_inclusive: u64) -> Result<Fetched, RangeError> {
        let range = format!("bytes={start}-{end_inclusive}");
        let first_url = self.url.lock().unwrap().clone();
        let mut url = first_url.clone();
        let mut failovers = 0;
        let (resp, final_url) = loop {
            match self.send(&url, &range) {
                Ok(r) => break r,
                Err(e) => {
                    if failovers < MAX_FAILOVERS
                        && let Some(alt) = self.rewriter.failover(&url)
                    {
                        failovers += 1;
                        url = alt;
                        continue;
                    }
                    return Err(RangeError::Network(e.to_string()));
                }
            }
        };

        let status = resp.status().as_u16();
        if status == 403 || status == 410 {
            self.expired.store(true, Ordering::SeqCst);
            return Err(RangeError::Expired);
        }
        if !matches!(status, 200 | 206 | 416) {
            return Err(RangeError::Http(status));
        }

        // Remember the reachable host and keep using it for later chunks.
        if let (Some(from), Some(to)) = (authority(&first_url), authority(&final_url))
            && from != to
        {
            self.rewriter.remember(&from, &to);
        }
        *self.url.lock().unwrap() = final_url;

        let content_range = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit('/').next())
            .and_then(|t| t.trim().parse::<u64>().ok());
        if status == 416 {
            return Ok(Fetched {
                data: Vec::new(),
                total: content_range,
            });
        }
        let body = resp
            .bytes()
            .map_err(|e| RangeError::Network(e.to_string()))?;
        if status == 206 {
            Ok(Fetched {
                data: body.to_vec(),
                total: content_range,
            })
        } else {
            // The server ignored the Range header and sent the whole body.
            let total = body.len() as u64;
            let s = (start as usize).min(body.len());
            let e = (end_inclusive as usize + 1).min(body.len());
            Ok(Fetched {
                data: body[s..e].to_vec(),
                total: Some(total),
            })
        }
    }
}

type ChunkResult = (u64, Result<Vec<u8>, RangeError>);

pub struct RangeReader {
    shared: Arc<Shared>,
    len: u64,
    pos: u64,
    ready: HashMap<u64, Vec<u8>>,
    inflight: HashSet<u64>,
    tx: Sender<ChunkResult>,
    rx: Mutex<Receiver<ChunkResult>>,
}

impl RangeReader {
    pub fn new(
        client: reqwest::blocking::Client,
        stream: AudioStream,
        rewriter: Arc<dyn UrlRewriter>,
    ) -> io::Result<RangeReader> {
        let url = rewriter.rewrite(&stream.url);
        let shared = Arc::new(Shared {
            client,
            rewriter,
            headers: stream.headers.clone(),
            url: Mutex::new(url),
            expired: Arc::new(AtomicBool::new(false)),
        });
        let (tx, rx) = unbounded();
        let mut ready = HashMap::new();
        let len = match stream.content_length {
            Some(n) => n,
            None => {
                // Unknown size: the first Range response tells us the total length.
                let f = shared.fetch(0, CHUNK - 1)?;
                let total = f.total.ok_or_else(|| {
                    io::Error::from(RangeError::Protocol("unknown content length".into()))
                })?;
                ready.insert(0, f.data);
                total
            }
        };
        Ok(RangeReader {
            shared,
            len,
            pos: 0,
            ready,
            inflight: HashSet::new(),
            tx,
            rx: Mutex::new(rx),
        })
    }

    /// Flag set once the server answered 403/410. Demuxers may swallow the I/O error, so callers
    /// use this to tell "expired" apart from "not a valid file".
    pub fn expired_flag(&self) -> Arc<AtomicBool> {
        self.shared.expired.clone()
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn spawn_fetch(&mut self, idx: u64) {
        self.inflight.insert(idx);
        let shared = self.shared.clone();
        let tx = self.tx.clone();
        let len = self.len;
        std::thread::spawn(move || {
            let start = idx * CHUNK;
            let end = (start + CHUNK - 1).min(len - 1);
            let r = shared.fetch(start, end).map(|f| f.data);
            let _ = tx.send((idx, r));
        });
    }

    fn ensure(&mut self, idx: u64) -> io::Result<()> {
        while !self.ready.contains_key(&idx) {
            if !self.inflight.contains(&idx) {
                self.spawn_fetch(idx);
            }
            let (i, r) = self
                .rx
                .lock()
                .unwrap()
                .recv()
                .map_err(|_| io::Error::other("range worker channel closed"))?;
            self.inflight.remove(&i);
            match r {
                Ok(data) => {
                    self.ready.insert(i, data);
                }
                Err(e) if i == idx => return Err(e.into()),
                Err(_) => {} // a failed read-ahead is simply retried when it is needed
            }
        }
        self.ready.retain(|&k, _| k >= idx && k <= idx + READAHEAD);
        for j in idx + 1..=idx + READAHEAD {
            if j * CHUNK < self.len && !self.ready.contains_key(&j) && !self.inflight.contains(&j) {
                self.spawn_fetch(j);
            }
        }
        Ok(())
    }
}

impl Read for RangeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len || out.is_empty() {
            return Ok(0);
        }
        let idx = self.pos / CHUNK;
        self.ensure(idx)?;
        let chunk = &self.ready[&idx];
        let off = (self.pos - idx * CHUNK) as usize;
        if off >= chunk.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "short range response",
            ));
        }
        let n = out.len().min(chunk.len() - off);
        out[..n].copy_from_slice(&chunk[off..off + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for RangeReader {
    fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
        let np = match p {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(n) => self.len as i128 + n as i128,
            SeekFrom::Current(n) => self.pos as i128 + n as i128,
        };
        if np < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.pos = np as u64;
        Ok(self.pos)
    }
}

impl MediaSource for RangeReader {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}
