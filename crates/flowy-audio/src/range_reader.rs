//! Seekable, read-ahead reader over HTTP Range requests (1 MiB chunks, up to 2 chunks ahead).

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, unbounded};
use flowy_plugin_api::{AudioStream, UrlRewriter};
use symphonia::core::io::MediaSource;

use crate::cache::{CacheEntry, ReadingChunk, fill_with};

/// Size of one Range request.
pub const CHUNK: u64 = 1024 * 1024;
/// How many chunks beyond the current one are fetched in the background.
pub const READAHEAD: u64 = 2;
const MAX_REDIRECTS: usize = 5;
const MAX_FAILOVERS: usize = 4;
/// How many replacement addresses one request accepts after refusals (403/410). The provider
/// has its own, stricter bounds; this one only guarantees an end.
const MAX_RENEWALS: usize = 5;
/// Largest stream we accept (a 10-minute 256 kbps AAC track is ~20 MB).
pub const MAX_STREAM_LEN: u64 = 1 << 30;
/// Largest whole body kept in memory when a server ignores the Range header (status 200).
pub const MAX_FULL_BODY: u64 = 64 * 1024 * 1024;
/// Upper bound on how long one `ensure` waits for a chunk before failing.
const DEFAULT_WAIT: Duration = Duration::from_secs(90);
/// Background cache fill starts this many 100 ms steps after the reader opened.
pub(crate) const FILL_DELAY_STEPS: u32 = 30;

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

/// Error text without URLs: signed stream URLs (with `ip=`, `sig=`) must not reach logs or the UI.
fn redact(msg: impl std::fmt::Display) -> String {
    msg.to_string()
        .split_whitespace()
        .map(|w| if w.contains("://") { "<url>" } else { w })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Reads at most `limit` bytes of `r`; errors if the source holds more.
fn read_capped(r: &mut impl Read, limit: u64) -> Result<Vec<u8>, RangeError> {
    let mut buf = Vec::new();
    r.take(limit.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| RangeError::Network(redact(e)))?;
    if buf.len() as u64 > limit {
        return Err(RangeError::Protocol(format!(
            "response body exceeds {limit} bytes"
        )));
    }
    Ok(buf)
}

/// `bytes S-E/T` -> (S, T). `T` is `None` for `*`.
fn parse_content_range(v: &str) -> Option<(u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let start = range.split_once('-')?.0.trim().parse().ok()?;
    Some((start, total.trim().parse().ok()))
}

/// https only; plain http is tolerated solely for loopback (local test servers).
fn scheme_ok(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else {
        return false;
    };
    match u.scheme() {
        "https" => true,
        "http" => matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    }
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

/// The client for loopback addresses (the LAN gateway): it never uses a proxy, whatever the
/// environment or the system says, so a gateway request cannot leave the machine.
pub fn loopback_client() -> reqwest::blocking::Client {
    static CLIENT: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .connect_timeout(Duration::from_millis(1500))
                .timeout(Duration::from_secs(20))
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .expect("reqwest loopback client")
        })
        .clone()
}

fn is_loopback_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| {
        u.scheme() == "http" && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    })
}

/// A rewritten or failover URL is used only if it stays on the stream's policy: https (or loopback
/// http) and either a `*.googlevideo.com` host or the original stream host.
fn allowed_rewrite(original: &str, candidate: &str) -> bool {
    scheme_ok(candidate)
        && host_of(candidate).is_some_and(|h| {
            h.ends_with(".googlevideo.com") || host_of(original).is_some_and(|o| o == h)
        })
}

/// `url` as the rewriter wants it, if that stays within the policy.
fn rewritten(rewriter: &dyn UrlRewriter, url: &str) -> String {
    let out = rewriter.rewrite(url);
    if allowed_rewrite(url, &out) {
        out
    } else {
        url.to_string()
    }
}

/// One process-wide player client: the engine, prefetch and downloads share its keep-alive
/// connections (a warmed connection is then used by the next track).
pub fn shared_client() -> reqwest::blocking::Client {
    static CLIENT: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(default_client).clone()
}

fn authority(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    let host = u.host_str()?;
    Some(match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    })
}

fn host_of(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()?
        .host_str()
        .map(str::to_ascii_lowercase)
}

/// The address in use, always swapped as a pair.
#[derive(Clone)]
struct Address {
    /// As the provider issued it (what [`UrlRewriter::renew`] is asked about).
    issued: String,
    /// What requests go to: rewritten, failed over or redirected.
    current: String,
}

pub(crate) struct Shared {
    client: reqwest::blocking::Client,
    /// The stream URL as resolved (policy anchor for rewrites and failovers).
    origin: String,
    /// Set when the reader is dropped or gave up waiting: background fetches stop retrying.
    cancel: AtomicBool,
    rewriter: Arc<dyn UrlRewriter>,
    headers: Vec<(String, String)>,
    address: Mutex<Address>,
    expired: Arc<AtomicBool>,
    /// Hosts that may receive the stream headers and be redirected to (origin and failover hosts;
    /// `*.googlevideo.com` is always trusted).
    trusted: Mutex<Vec<String>>,
    /// Whole body, kept when a server ignores the Range header (status 200) so it is downloaded once.
    full: Mutex<Option<Arc<Vec<u8>>>>,
    /// How often a well-delivered but wrong answer (length, range) is asked for again.
    pub(crate) protocol_retries: u32,
}

pub(crate) struct Fetched {
    pub(crate) data: Vec<u8>,
    pub(crate) total: Option<u64>,
}

enum SendError {
    Net(reqwest::Error),
    Untrusted(String),
}

const RETRIES: u32 = 3;

/// No cancel condition besides [`Shared::cancel`].
fn never() -> bool {
    false
}

impl Shared {
    /// Shared state for one stream: the URL rewritten only within the stream's host policy,
    /// its host trusted.
    pub(crate) fn new(
        client: reqwest::blocking::Client,
        stream: &AudioStream,
        rewriter: Arc<dyn UrlRewriter>,
    ) -> Shared {
        let url = rewritten(&*rewriter, &stream.url);
        let shared = Shared {
            client,
            origin: stream.url.clone(),
            cancel: AtomicBool::new(false),
            rewriter,
            headers: stream.headers.clone(),
            address: Mutex::new(Address {
                issued: stream.url.clone(),
                current: url.clone(),
            }),
            expired: Arc::new(AtomicBool::new(false)),
            trusted: Mutex::new(Vec::new()),
            full: Mutex::new(None),
            protocol_retries: RETRIES,
        };
        shared.trust(&url);
        shared
    }

    /// A copy for a background job (cache fill): same URL and trust, own expiry and cancel
    /// flags, so its failures never look like the playback stream's.
    fn fork(&self) -> Shared {
        Shared {
            client: self.client.clone(),
            origin: self.origin.clone(),
            cancel: AtomicBool::new(false),
            rewriter: self.rewriter.clone(),
            headers: self.headers.clone(),
            address: Mutex::new(self.address.lock().unwrap().clone()),
            expired: Arc::new(AtomicBool::new(false)),
            trusted: Mutex::new(self.trusted.lock().unwrap().clone()),
            full: Mutex::new(None),
            protocol_retries: self.protocol_retries,
        }
    }

    /// [`Shared::fetch`] with the default overall wait; no new attempt once `stopped`.
    pub(crate) fn fetch_now(
        &self,
        start: u64,
        end_inclusive: u64,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Fetched, RangeError> {
        self.fetch_with(
            start,
            end_inclusive,
            std::time::Instant::now() + DEFAULT_WAIT,
            false,
            stopped,
        )
    }

    fn trust(&self, url: &str) {
        if let Some(h) = host_of(url) {
            let mut t = self.trusted.lock().unwrap();
            if !t.contains(&h) {
                t.push(h);
            }
        }
    }

    fn is_trusted(&self, url: &str) -> bool {
        scheme_ok(url)
            && host_of(url).is_some_and(|h| {
                h == "googlevideo.com"
                    || h.ends_with(".googlevideo.com")
                    || self.trusted.lock().unwrap().contains(&h)
            })
    }

    fn send(
        &self,
        url: &str,
        range: &str,
    ) -> Result<(reqwest::blocking::Response, String), SendError> {
        let mut url = url.to_string();
        let mut hops = 0;
        if !scheme_ok(&url) {
            return Err(SendError::Untrusted(url));
        }
        loop {
            let client = if is_loopback_url(&url) {
                loopback_client()
            } else {
                self.client.clone()
            };
            let mut req = client.get(&url).header("Range", range);
            // Stream headers (user agent, cookies, ...) only go to trusted hosts.
            if self.is_trusted(&url) {
                for (k, v) in &self.headers {
                    if !k.eq_ignore_ascii_case("range") {
                        req = req.header(k.as_str(), v.as_str());
                    }
                }
            }
            let resp = req.send().map_err(SendError::Net)?;
            if resp.status().is_redirection() && hops < MAX_REDIRECTS {
                let next = resp
                    .headers()
                    .get("location")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|loc| reqwest::Url::parse(&url).ok()?.join(loc).ok());
                if let Some(next) = next {
                    let next = next.to_string();
                    if !scheme_ok(&next) || !self.is_trusted(&next) {
                        return Err(SendError::Untrusted(next));
                    }
                    url = next;
                    hops += 1;
                    continue;
                }
            }
            return Ok((resp, url));
        }
    }

    /// One chunk with bounded retries on transient failures (not on expiry or 4xx).
    /// Gives up (without a new attempt) once `deadline` passes or the reader is cancelled.
    fn fetch(
        &self,
        start: u64,
        end_inclusive: u64,
        deadline: std::time::Instant,
    ) -> Result<Fetched, RangeError> {
        self.fetch_with(start, end_inclusive, deadline, false, &never)
    }

    /// Like [`Shared::fetch_now`], but refuses a full-body (non-206) answer: a server that
    /// ignores `Range` never makes the prefetch download a whole track.
    pub(crate) fn fetch_range_only_now(
        &self,
        start: u64,
        end_inclusive: u64,
    ) -> Result<Fetched, RangeError> {
        self.fetch_with(
            start,
            end_inclusive,
            std::time::Instant::now() + DEFAULT_WAIT,
            true,
            &never,
        )
    }

    fn fetch_with(
        &self,
        start: u64,
        end_inclusive: u64,
        deadline: std::time::Instant,
        range_only: bool,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Fetched, RangeError> {
        let mut attempt = 0;
        loop {
            if self.cancel.load(Ordering::SeqCst)
                || stopped()
                || std::time::Instant::now() >= deadline
            {
                return Err(RangeError::Network(
                    "range request cancelled or timed out".into(),
                ));
            }
            match self.fetch_once(start, end_inclusive, range_only, stopped) {
                Err(RangeError::Expired) => return Err(RangeError::Expired),
                Err(RangeError::Http(c)) if c < 500 => return Err(RangeError::Http(c)),
                Err(e @ RangeError::Protocol(_)) if e.to_string().contains("untrusted") => {
                    return Err(e);
                }
                // The server ignores Range: retrying cannot change that.
                Err(e @ RangeError::Protocol(_)) if range_only => return Err(e),
                Err(e @ RangeError::Protocol(_)) if attempt >= self.protocol_retries => {
                    return Err(e);
                }
                Err(e) if attempt < RETRIES => {
                    let _ = e;
                    std::thread::sleep(Duration::from_millis(200 << attempt));
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    /// One request. An address the server refuses is replaced by the provider's next one and the
    /// same range asked again, so playback, cache fill, preload and downloads all go on in place;
    /// `Expired` comes back only when the provider has no replacement.
    fn fetch_once(
        &self,
        start: u64,
        end_inclusive: u64,
        range_only: bool,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Fetched, RangeError> {
        let given_up = || self.cancel.load(Ordering::SeqCst) || stopped();
        let mut renewals = 0;
        loop {
            let address = self.address.lock().unwrap().clone();
            match self.fetch_at(&address, start, end_inclusive, range_only) {
                Err(RangeError::Expired) => {
                    if renewals < MAX_RENEWALS
                        && !given_up()
                        && self.renew(&address.issued, &given_up)
                        && !given_up()
                    {
                        renewals += 1;
                        continue;
                    }
                    self.expired.store(true, Ordering::SeqCst);
                    return Err(RangeError::Expired);
                }
                other => return other,
            }
        }
    }

    /// Swaps the refused address for a new one of the same file. True if there is one to try
    /// (also when another request of this stream has just done it).
    fn renew(&self, refused: &str, given_up: &dyn Fn() -> bool) -> bool {
        if self.address.lock().unwrap().issued != refused {
            return true;
        }
        let Some(issued) = self
            .rewriter
            .renew(refused, given_up)
            .filter(|u| u != refused && allowed_rewrite(&self.origin, u))
        else {
            return false;
        };
        let current = rewritten(&*self.rewriter, &issued);
        self.trust(&current);
        let mut address = self.address.lock().unwrap();
        if address.issued == refused {
            *address = Address { issued, current };
        }
        true
    }

    fn fetch_at(
        &self,
        address: &Address,
        start: u64,
        end_inclusive: u64,
        range_only: bool,
    ) -> Result<Fetched, RangeError> {
        if let Some(full) = self.full.lock().unwrap().clone() {
            let s = (start as usize).min(full.len());
            let e = (end_inclusive as usize + 1).min(full.len());
            return Ok(Fetched {
                data: full[s..e].to_vec(),
                total: Some(full.len() as u64),
            });
        }
        let range = format!("bytes={start}-{end_inclusive}");
        let first_url = &address.current;
        let mut url = first_url.clone();
        let mut failovers = 0;
        let (resp, final_url) = loop {
            match self.send(&url, &range) {
                Ok(r) => break r,
                Err(SendError::Untrusted(u)) => {
                    return Err(RangeError::Protocol(format!(
                        "redirect to untrusted host: {}",
                        host_of(&u).unwrap_or_default()
                    )));
                }
                Err(SendError::Net(e)) => {
                    if failovers < MAX_FAILOVERS
                        && !self.cancel.load(Ordering::SeqCst)
                        && let Some(alt) = self.rewriter.failover(&url)
                        && allowed_rewrite(&self.origin, &alt)
                    {
                        failovers += 1;
                        self.trust(&alt);
                        url = alt;
                        continue;
                    }
                    return Err(RangeError::Network(redact(e.without_url())));
                }
            }
        };

        let status = resp.status().as_u16();
        if status == 403 || status == 410 {
            return Err(RangeError::Expired);
        }
        if !matches!(status, 200 | 206 | 416) {
            return Err(RangeError::Http(status));
        }
        if range_only && status != 206 {
            return Err(RangeError::Protocol(
                "prefetch requires a partial response".into(),
            ));
        }

        // Remember the failover host for later tracks. Only the failover host, never a redirect
        // target: a redirect `Location` carries its own signed query (`cms_redirect`, `rrc`, ...),
        // so swapping just its host into another track's URL gets HTTP 400 from googlevideo.
        if failovers > 0
            && let (Some(from), Some(to)) = (authority(first_url), authority(&url))
            && from != to
        {
            self.rewriter.remember(&from, &to);
        }
        // This reader keeps the full final URL (redirect included): it is valid for this stream.
        // Not when the address was replaced while this answer was on its way.
        {
            let mut now = self.address.lock().unwrap();
            if now.issued == address.issued {
                now.current = final_url;
            }
        }

        let cr = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range);
        let content_range = cr.and_then(|(_, t)| t);
        if status == 416 {
            return Ok(Fetched {
                data: Vec::new(),
                total: content_range,
            });
        }
        let mut resp = resp;
        if status == 206 {
            if let Some((cr_start, _)) = cr
                && cr_start != start
            {
                return Err(RangeError::Protocol(format!(
                    "content-range starts at {cr_start}, requested {start}"
                )));
            }
            let requested = end_inclusive - start + 1;
            if resp.content_length().is_some_and(|l| l > requested) {
                return Err(RangeError::Protocol(
                    "range body larger than requested".into(),
                ));
            }
            let body = read_capped(&mut resp, requested)?;
            if let Some(total) = content_range {
                let expected = (end_inclusive + 1).min(total).saturating_sub(start);
                if (body.len() as u64) < expected {
                    return Err(RangeError::Protocol(format!(
                        "short range body: {} of {expected} bytes",
                        body.len()
                    )));
                }
            }
            Ok(Fetched {
                data: body,
                total: content_range,
            })
        } else {
            // The server ignored the Range header and sent the whole body: keep it, download once.
            if resp.content_length().is_some_and(|l| l > MAX_FULL_BODY) {
                return Err(RangeError::Protocol("full body too large".into()));
            }
            let full = Arc::new(read_capped(&mut resp, MAX_FULL_BODY)?);
            let s = (start as usize).min(full.len());
            let e = (end_inclusive as usize + 1).min(full.len());
            let out = Fetched {
                data: full[s..e].to_vec(),
                total: Some(full.len() as u64),
            };
            *self.full.lock().unwrap() = Some(full);
            Ok(out)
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
    wait: Duration,
    /// Disk cache of this stream: chunks are read from it first and written to it after a fetch.
    cache: Option<Arc<CacheEntry>>,
    /// Stops the background fill when the reader is dropped.
    stop: Arc<AtomicBool>,
}

impl RangeReader {
    pub fn new(
        client: reqwest::blocking::Client,
        stream: AudioStream,
        rewriter: Arc<dyn UrlRewriter>,
    ) -> io::Result<RangeReader> {
        Self::open(client, stream, rewriter, None, false)
    }

    /// Like [`RangeReader::new`], backed by a disk cache entry: held chunks never touch the
    /// network (a complete entry plays fully offline), fetched chunks are written to it, and a
    /// background fill completes the file while the reader is alive.
    pub fn with_cache(
        client: reqwest::blocking::Client,
        stream: AudioStream,
        rewriter: Arc<dyn UrlRewriter>,
        cache: Option<Arc<CacheEntry>>,
    ) -> io::Result<RangeReader> {
        Self::open(client, stream, rewriter, cache, false)
    }

    /// Warms only the first range, leaving decoding and read-ahead for playback. A first chunk
    /// already held by the disk cache entry is not fetched again.
    pub(crate) fn prime(
        client: reqwest::blocking::Client,
        stream: AudioStream,
        rewriter: Arc<dyn UrlRewriter>,
        cache: Option<Arc<CacheEntry>>,
    ) -> io::Result<Self> {
        Self::open(client, stream, rewriter, cache, true)
    }

    fn open(
        client: reqwest::blocking::Client,
        stream: AudioStream,
        rewriter: Arc<dyn UrlRewriter>,
        cache: Option<Arc<CacheEntry>>,
        prime: bool,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared::new(client, &stream, rewriter));
        let (tx, rx) = unbounded();
        let mut ready = HashMap::new();
        // The stream's own length wins (a stale partial of another length is discarded); a
        // complete entry played offline carries its length in `content_length` anyway.
        let cached_len = cache.as_ref().and_then(|c| c.total());
        let len = match stream.content_length.or(cached_len) {
            Some(n) if n > MAX_STREAM_LEN => {
                return Err(RangeError::Protocol("stream too large".into()).into());
            }
            Some(n) => {
                let held = cache
                    .as_ref()
                    .is_some_and(|c| c.total() == Some(n) && c.has_chunk(0));
                if prime && n > 0 && !held {
                    let first = shared.fetch_once(0, (n - 1).min(CHUNK - 1), true, &never)?;
                    ready.insert(0, first.data);
                }
                n
            }
            None => {
                // Unknown size: the first Range response tells us the total length.
                let f = if prime {
                    shared.fetch_once(0, CHUNK - 1, true, &never)?
                } else {
                    shared.fetch(0, CHUNK - 1, std::time::Instant::now() + DEFAULT_WAIT)?
                };
                let total = f.total.ok_or_else(|| {
                    io::Error::from(RangeError::Protocol("unknown content length".into()))
                })?;
                if total > MAX_STREAM_LEN {
                    return Err(RangeError::Protocol("stream too large".into()).into());
                }
                ready.insert(0, f.data);
                total
            }
        };
        let mut r = RangeReader {
            shared,
            len,
            pos: 0,
            ready,
            inflight: HashSet::new(),
            tx,
            rx: Mutex::new(rx),
            wait: DEFAULT_WAIT,
            cache: None,
            stop: Arc::new(AtomicBool::new(false)),
        };
        if let Some(entry) = cache
            && entry.init_total(len).is_ok()
        {
            if let Some(data) = r.ready.get(&0)
                && data.len() as u64 == CHUNK.min(len)
            {
                let _ = entry.write_chunk(0, data);
            }
            // A primed reader holds only the first chunk until playback adopts it.
            if !prime {
                r.start_fill(&entry);
            }
            r.cache = Some(entry);
        }
        Ok(r)
    }

    /// Starts the background cache fill of a primed reader once playback adopts it.
    pub(crate) fn adopt(&self) {
        if let Some(entry) = &self.cache {
            self.start_fill(entry);
        }
    }

    /// Completes the cache file in the background (one chunk at a time, after the start of
    /// the stream is in) on a forked [`Shared`].
    fn start_fill(&self, entry: &Arc<CacheEntry>) {
        if entry.is_complete() {
            return;
        }
        entry.set_fill_owner(self.stop.clone());
        if entry.filling.swap(true, Ordering::SeqCst) {
            return; // a running fill continues under this reader
        }
        let fill = self.shared.fork();
        let (entry, len) = (entry.clone(), self.len);
        let spawned = std::thread::Builder::new()
            .name("flowy-cache-fill".into())
            .spawn({
                let entry = entry.clone();
                move || {
                    // Let playback take the first chunks before competing for bandwidth.
                    for _ in 0..FILL_DELAY_STEPS {
                        if entry.fill_stopped() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    if !entry.fill_stopped() {
                        let _ = fill_with(
                            &fill,
                            Some(len),
                            &entry,
                            &|| entry.fill_stopped(),
                            &mut |_, _| {},
                        );
                    }
                    entry.filling.store(false, Ordering::SeqCst);
                }
            });
        if spawned.is_err() {
            entry.filling.store(false, Ordering::SeqCst);
        }
    }

    /// Overall bound on how long a read waits for one chunk (tests shorten it).
    #[doc(hidden)]
    pub fn set_wait_timeout(&mut self, d: Duration) {
        self.wait = d;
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
        let deadline = std::time::Instant::now() + self.wait;
        let cache = self.cache.clone();
        // Held until the chunk is on disk (or the request failed).
        let claim = cache.clone().map(|c| ReadingChunk::new(c, idx));
        std::thread::spawn(move || {
            let _claim = claim;
            crate::realtime::raise_producer_thread();
            let start = idx * CHUNK;
            let end = (start + CHUNK - 1).min(len - 1);
            let r = shared.fetch(start, end, deadline).map(|f| f.data);
            // Playback first; the disk write (fsync) follows off the reader's critical path.
            let copy = match (&cache, &r) {
                (Some(_), Ok(data)) => Some(data.clone()),
                _ => None,
            };
            let _ = tx.send((idx, r));
            if let (Some(c), Some(data)) = (&cache, copy) {
                let _ = c.write_chunk(idx, &data);
            }
        });
    }

    fn ensure(&mut self, idx: u64) -> io::Result<()> {
        let deadline = std::time::Instant::now() + self.wait;
        while !self.ready.contains_key(&idx) {
            if !self.inflight.contains(&idx)
                && let Some(data) = self.cache.as_ref().and_then(|c| c.read_chunk(idx))
            {
                self.ready.insert(idx, data);
                continue;
            }
            if !self.inflight.contains(&idx) {
                self.spawn_fetch(idx);
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let (i, r) = self
                .rx
                .lock()
                .unwrap()
                .recv_timeout(remaining)
                .map_err(|e| match e {
                    crossbeam_channel::RecvTimeoutError::Timeout => {
                        // The reader is failed now: stop the background retries too.
                        self.shared.cancel.store(true, Ordering::SeqCst);
                        io::Error::new(io::ErrorKind::TimedOut, "range request timed out")
                    }
                    _ => io::Error::other("range worker channel closed"),
                })?;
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
                if self.cache.as_ref().is_some_and(|c| c.has_chunk(j)) {
                    continue; // read from disk when needed
                }
                self.spawn_fetch(j);
            }
        }
        Ok(())
    }
}

impl Drop for RangeReader {
    fn drop(&mut self) {
        // Orphaned read-ahead threads stop retrying once their reader is gone.
        self.shared.cancel.store(true, Ordering::SeqCst);
        self.stop.store(true, Ordering::Relaxed);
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
            return Err(RangeError::Protocol("short range response".into()).into());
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
