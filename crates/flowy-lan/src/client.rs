//! The receiver's HTTPS client: pinned certificate, no redirects, no proxy.

use std::io::Read;
use std::net::IpAddr;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use reqwest::redirect::Policy;

use crate::tls::{FINGERPRINT_MISMATCH, pinned_client_config};
use crate::wire::{
    CAP_HANDOFF, CAPS_HEADER, CLIENT_ID_HEADER, CatalogPage, ErrorBody, EventsResponse,
    EventsResponseRaw, HandoffRequestOut, HelloResponse, MAX_CATALOG_BYTES, MAX_COVER_BYTES,
    MAX_EVENTS_BYTES, MAX_HANDOFF_BODY, MAX_PAGE, MAX_PAIR_BODY, MAX_PRESENCE_BYTES,
    MAX_REMOTE_BODY, MAX_SYNC_BODY, OpsRequestBody, OpsResponseBody, PairRequest, PairResponse,
    PresenceReport, RemoteReply, RemoteRequestOut, SyncRequest, SyncResponse,
};

/// Reads at most `limit` bytes of a response body (a longer one is refused before parsing).
pub(crate) fn read_limited(resp: Response, limit: usize) -> Result<Vec<u8>, LanError> {
    if resp.content_length().is_some_and(|n| n > limit as u64) {
        return Err(LanError::Protocol("yanıt çok büyük".into()));
    }
    let mut buf = Vec::new();
    resp.take(limit as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| LanError::Network(e.to_string()))?;
    if buf.len() > limit {
        return Err(LanError::Protocol("yanıt çok büyük".into()));
    }
    Ok(buf)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LanError {
    /// The host cannot be reached (offline, wrong address, timeout, dropped stream).
    #[error("cihaza ulaşılamadı: {0}")]
    Network(String),
    /// The certificate the host presented is not the one pinned at pairing.
    #[error("cihazın sertifikası eşleşmedi (kimlik doğrulanamadı)")]
    FingerprintMismatch,
    /// The token was refused: the device was revoked or never paired.
    #[error("bu cihaz için yetki yok (eşleşme kaldırılmış olabilir)")]
    Unauthorized,
    /// A refusal with the host's own reason (`invalid_code`, `denied`, `busy`, ...).
    #[error("cihaz reddetti: {0}")]
    Refused(String),
    #[error("bulunamadı")]
    NotFound,
    /// The catalog changed while paging; start over (the new revision is given).
    #[error("katalog sayfalama sırasında değişti")]
    StaleCursor(i64),
    /// The file on the host is no longer the revision this device knows.
    #[error("dosya cihazda değişmiş; kitaplığı yenileyin")]
    Changed,
    #[error("beklenmeyen yanıt: {0}")]
    Protocol(String),
    /// The request may have reached the host but no usable answer came back (the connection
    /// broke or timed out after it was sent, or the answer was unreadable): whether the host
    /// acted on it is unknown. Never produced before the request left.
    #[error("cihazdan yanıt alınamadı: {0}")]
    NoAnswer(String),
    #[error("iptal edildi")]
    Cancelled,
    #[error("{0}")]
    Other(String),
}

impl LanError {
    fn from_reqwest(e: reqwest::Error) -> Self {
        let mut text = e.to_string();
        let mut src = std::error::Error::source(&e);
        while let Some(s) = src {
            text.push(' ');
            text.push_str(&s.to_string());
            src = s.source();
        }
        if text.contains(FINGERPRINT_MISMATCH) {
            return LanError::FingerprintMismatch;
        }
        LanError::Network(e.without_url().to_string())
    }

    /// [`LanError::from_reqwest`] for a request whose body went out: anything but a failed
    /// connection means the host may have seen it.
    fn from_reqwest_sent(e: reqwest::Error) -> Self {
        let connect = e.is_connect();
        match Self::from_reqwest(e) {
            LanError::Network(m) if !connect => LanError::NoAnswer(m),
            other => other,
        }
    }
}

/// Where a host is and which certificate it must present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub address: IpAddr,
    pub port: u16,
    pub fingerprint: String,
}

#[derive(Clone)]
pub struct LanClient {
    http: Client,
    base: String,
    token: Option<String>,
    fingerprint: String,
}

fn build_http(fingerprint: &str, read_timeout: Duration) -> Result<Client, LanError> {
    let cfg = pinned_client_config(fingerprint).map_err(|e| LanError::Other(e.to_string()))?;
    Client::builder()
        .use_preconfigured_tls(cfg)
        .https_only(true)
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .timeout(read_timeout)
        .pool_max_idle_per_host(2)
        .build()
        .map_err(|e| LanError::Other(e.without_url().to_string()))
}

impl LanClient {
    /// `token` is `None` only for pairing.
    pub fn new(endpoint: &Endpoint, token: Option<String>) -> Result<Self, LanError> {
        Self::with_timeout(endpoint, token, Duration::from_secs(30))
    }

    /// A client whose whole-request timeout is `timeout` (audio streams use a long one).
    pub fn with_timeout(
        endpoint: &Endpoint,
        token: Option<String>,
        timeout: Duration,
    ) -> Result<Self, LanError> {
        let host = match endpoint.address {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        Ok(Self {
            http: build_http(&endpoint.fingerprint, timeout)?,
            base: format!("https://{host}:{}", endpoint.port),
            token,
            fingerprint: endpoint.fingerprint.clone(),
        })
    }

    fn authed(&self, rb: reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder {
        match &self.token {
            Some(t) => rb.bearer_auth(t),
            None => rb,
        }
    }

    fn fail(resp: Response) -> LanError {
        let status = resp.status();
        let mut buf = Vec::new();
        let _ = resp.take(4096).read_to_end(&mut buf);
        let body: Option<ErrorBody> = serde_json::from_slice(&buf).ok();
        let code = body.as_ref().map(|b| b.error.clone()).unwrap_or_default();
        match status.as_u16() {
            401 => LanError::Unauthorized,
            404 => LanError::NotFound,
            409 if code == "stale_cursor" => {
                LanError::StaleCursor(body.and_then(|b| b.revision).unwrap_or(0))
            }
            409 if code.starts_with("client_id_") => LanError::Refused(safe_error_code(&code)),
            409 => LanError::Changed,
            _ => LanError::Refused(if code.is_empty() {
                format!("HTTP {}", status.as_u16())
            } else {
                safe_error_code(&code)
            }),
        }
    }

    /// Sends the pairing code. The host asks its owner before it answers, so this can take up
    /// to a minute.
    pub fn pair(&self, code: &str, label: &str) -> Result<PairResponse, LanError> {
        self.pair_with(code, label, None)
    }

    /// [`LanClient::pair`] with the phone identity (`client_id`): an active device on the host
    /// with the same identity makes the host refuse with `client_id_in_use`.
    pub fn pair_with(
        &self,
        code: &str,
        label: &str,
        client_id: Option<&str>,
    ) -> Result<PairResponse, LanError> {
        let resp = self
            .http
            .post(format!("{}/v1/pair", self.base))
            .timeout(Duration::from_secs(90))
            .json(&PairRequest {
                code: code.to_string(),
                label: label.to_string(),
                client_id: client_id.map(str::to_string),
            })
            .send()
            .map_err(LanError::from_reqwest)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        let body = read_limited(resp, MAX_PAIR_BODY)?;
        serde_json::from_slice(&body).map_err(|e| LanError::Protocol(e.to_string()))
    }

    pub fn catalog(
        &self,
        since: Option<i64>,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<CatalogPage, LanError> {
        let mut query = vec![("limit", limit.to_string())];
        if let Some(s) = since {
            query.push(("since", s.to_string()));
        }
        if let Some(c) = cursor {
            query.push(("cursor", c.to_string()));
        }
        let resp = self
            .authed(self.http.get(format!("{}/v1/catalog", self.base)))
            .query(&query)
            .send()
            .map_err(LanError::from_reqwest)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        let body = read_limited(resp, MAX_CATALOG_BYTES)?;
        let page: CatalogPage =
            serde_json::from_slice(&body).map_err(|e| LanError::Protocol(e.to_string()))?;
        if page.rows.len() > MAX_PAGE {
            return Err(LanError::Protocol("sayfa çok uzun".into()));
        }
        Ok(page)
    }

    /// `GET /v1/catalog?scope=account`: the whole account (edit-enabled devices only; `edits_off`
    /// otherwise). `gen` is the library generation the phone last saw.
    pub fn catalog_account(
        &self,
        since: Option<i64>,
        gen_known: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<CatalogPage, LanError> {
        self.catalog_account_inc(since, gen_known, cursor, limit, None)
    }

    /// [`LanClient::catalog_account`] as an incremental refresh: `inc` is the `scan` token of
    /// the previous full or incremental refresh; playlists untouched since then come as
    /// headers only (the phone copies their entries from its own mirror).
    pub fn catalog_account_inc(
        &self,
        since: Option<i64>,
        gen_known: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
        inc: Option<&str>,
    ) -> Result<CatalogPage, LanError> {
        self.catalog_account_with(since, gen_known, cursor, limit, inc, true)
    }

    /// [`LanClient::catalog_account_inc`]; `likes` false leaves the likes out (record sync carries
    /// them). An older host sends them anyway.
    pub fn catalog_account_with(
        &self,
        since: Option<i64>,
        gen_known: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
        inc: Option<&str>,
        likes: bool,
    ) -> Result<CatalogPage, LanError> {
        let mut query = vec![
            ("scope", "account".to_string()),
            ("limit", limit.to_string()),
        ];
        if !likes {
            query.push(("likes", "0".to_string()));
        }
        if let Some(i) = inc {
            query.push(("mode", "incremental".to_string()));
            query.push(("inc", i.to_string()));
        }
        if let Some(s) = since {
            query.push(("since", s.to_string()));
        }
        if let Some(g) = gen_known {
            query.push(("gen", g.to_string()));
        }
        if let Some(c) = cursor {
            query.push(("cursor", c.to_string()));
        }
        let resp = self
            .authed(self.http.get(format!("{}/v1/catalog", self.base)))
            .query(&query)
            .send()
            .map_err(LanError::from_reqwest)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        let body = read_limited(resp, MAX_CATALOG_BYTES)?;
        let page: CatalogPage =
            serde_json::from_slice(&body).map_err(|e| LanError::Protocol(e.to_string()))?;
        if page.rows.len() > MAX_PAGE {
            return Err(LanError::Protocol("sayfa çok uzun".into()));
        }
        Ok(page)
    }

    /// `POST /v2/library/ops`: a batch of account edits.
    pub fn post_ops(&self, body: &OpsRequestBody) -> Result<OpsResponseBody, LanError> {
        let bytes = serde_json::to_vec(body).map_err(|e| LanError::Other(e.to_string()))?;
        if bytes.len() > crate::wire::MAX_OPS_BODY {
            return Err(LanError::Protocol("işlem paketi çok büyük".into()));
        }
        let resp = self
            .authed(self.http.post(format!("{}/v2/library/ops", self.base)))
            .header("Content-Type", "application/json")
            .body(bytes)
            .send()
            .map_err(LanError::from_reqwest_sent)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        // The computer answered success (it acted): an unreadable answer proves nothing.
        let body = read_limited(resp, 256 * 1024).map_err(|e| LanError::NoAnswer(e.to_string()))?;
        serde_json::from_slice(&body).map_err(|e| LanError::NoAnswer(e.to_string()))
    }

    /// `POST /v2/sync`: one step of a record sync round.
    pub fn post_sync(&self, body: &SyncRequest) -> Result<SyncResponse, LanError> {
        let bytes = serde_json::to_vec(body).map_err(|e| LanError::Other(e.to_string()))?;
        if bytes.len() > MAX_SYNC_BODY {
            return Err(LanError::Protocol("eşitleme paketi çok büyük".into()));
        }
        let resp = self
            .authed(self.http.post(format!("{}/v2/sync", self.base)))
            .header("Content-Type", "application/json")
            .body(bytes)
            .send()
            .map_err(LanError::from_reqwest_sent)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        let body = read_limited(resp, MAX_SYNC_BODY)?;
        serde_json::from_slice(&body).map_err(|e| LanError::Protocol(e.to_string()))
    }

    /// [`LanClient::hello`] that also tells the host this phone's identity (it binds on first
    /// use; a different identity on the same device is refused).
    pub fn hello_as(&self, client_id: &str) -> Result<HelloResponse, LanError> {
        let resp = self
            .authed(self.http.get(format!("{}/v2/hello", self.base)))
            .header(CLIENT_ID_HEADER, client_id)
            .header(CAPS_HEADER, CAP_HANDOFF)
            .send()
            .map_err(LanError::from_reqwest)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        let body = read_limited(resp, 16 * 1024)?;
        serde_json::from_slice(&body).map_err(|e| LanError::Protocol(e.to_string()))
    }

    /// `GET /v2/hello`. An older host (v0.4.2) answers 404: [`LanError::NotFound`], and the
    /// caller stays in v1 mode.
    pub fn hello(&self) -> Result<HelloResponse, LanError> {
        let resp = self
            .authed(self.http.get(format!("{}/v2/hello", self.base)))
            .header(CAPS_HEADER, CAP_HANDOFF)
            .send()
            .map_err(LanError::from_reqwest)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        let body = read_limited(resp, 16 * 1024)?;
        serde_json::from_slice(&body).map_err(|e| LanError::Protocol(e.to_string()))
    }

    /// `GET /v2/events`: waits up to `wait` seconds (1..=20) for news after `since`.
    pub fn poll_events(&self, since: u64, wait: u64) -> Result<EventsResponse, LanError> {
        self.poll_events_known(since, wait, None)
    }

    /// Like [`LanClient::poll_events`], also telling the host which permission epoch this
    /// device last heard of: when it is not the current one the host answers at once.
    pub fn poll_events_known(
        &self,
        since: u64,
        wait: u64,
        known_epoch: Option<u64>,
    ) -> Result<EventsResponse, LanError> {
        let mut query = vec![("since", since.to_string()), ("wait", wait.to_string())];
        if let Some(e) = known_epoch {
            query.push(("epoch", e.to_string()));
        }
        let resp = self
            .authed(self.http.get(format!("{}/v2/events", self.base)))
            .query(&query)
            .timeout(Duration::from_secs(wait.min(20) + 15))
            .send()
            .map_err(LanError::from_reqwest)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        let body = read_limited(resp, MAX_EVENTS_BYTES)?;
        serde_json::from_slice::<EventsResponseRaw>(&body)
            .map(EventsResponseRaw::into_known)
            .map_err(|e| LanError::Protocol(e.to_string()))
    }

    /// `POST /v2/presence`: what this device plays (bounded to what the host accepts).
    pub fn post_presence(&self, report: &PresenceReport) -> Result<(), LanError> {
        let body = serde_json::to_vec(report).map_err(|e| LanError::Other(e.to_string()))?;
        if body.len() > MAX_PRESENCE_BYTES {
            return Err(LanError::Protocol("durum çok büyük".into()));
        }
        let resp = self
            .authed(self.http.post(format!("{}/v2/presence", self.base)))
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .map_err(LanError::from_reqwest)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        Ok(())
    }

    /// `POST /v2/remote`: a playback command for the host.
    pub fn post_remote(&self, req: &RemoteRequestOut) -> Result<RemoteReply, LanError> {
        let body = serde_json::to_vec(req).map_err(|e| LanError::Other(e.to_string()))?;
        if body.len() > MAX_REMOTE_BODY {
            return Err(LanError::Protocol("komut çok büyük".into()));
        }
        let resp = self
            .authed(self.http.post(format!("{}/v2/remote", self.base)))
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .map_err(LanError::from_reqwest)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        let body = read_limited(resp, 4 * 1024)?;
        serde_json::from_slice(&body).map_err(|e| LanError::Protocol(e.to_string()))
    }

    /// `POST /v2/handoff`: asks the host to continue this device's playback. The answer is the
    /// outcome at the host's execution point.
    pub fn post_handoff(&self, req: &HandoffRequestOut) -> Result<RemoteReply, LanError> {
        let body = serde_json::to_vec(req).map_err(|e| LanError::Other(e.to_string()))?;
        if body.len() > MAX_HANDOFF_BODY {
            return Err(LanError::Protocol("devir çok büyük".into()));
        }
        let resp = self
            .authed(self.http.post(format!("{}/v2/handoff", self.base)))
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .map_err(LanError::from_reqwest_sent)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        // The host answered with success: it acted. An unreadable answer is no proof it did not.
        let body = read_limited(resp, 4 * 1024).map_err(|e| LanError::NoAnswer(e.to_string()))?;
        serde_json::from_slice(&body).map_err(|e| LanError::NoAnswer(e.to_string()))
    }

    /// `POST /v2/handoff/result`: tells the host what this device did with a handoff the host
    /// sent it (bound to the handoff's session and number). The whole request is bounded by
    /// `timeout` (the host waits only a few seconds for the answer). `Ok(true)`: the host took
    /// the answer; `Ok(false)`: it did not (unknown, undelivered or voided handoff, or the
    /// answer window closed); retrying the same answer is harmless.
    pub fn post_handoff_result(
        &self,
        res: &crate::wire::HandoffResult,
        timeout: Duration,
    ) -> Result<bool, LanError> {
        let body = serde_json::to_vec(res).map_err(|e| LanError::Other(e.to_string()))?;
        let resp = self
            .authed(self.http.post(format!("{}/v2/handoff/result", self.base)))
            .header("Content-Type", "application/json")
            .body(body)
            .timeout(timeout)
            .send()
            .map_err(LanError::from_reqwest)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        #[derive(serde::Deserialize)]
        struct Ack {
            ok: bool,
        }
        let body = read_limited(resp, 1024)?;
        serde_json::from_slice::<Ack>(&body)
            .map(|a| a.ok)
            .map_err(|e| LanError::Protocol(e.to_string()))
    }

    /// Opens the audio stream; the caller reads the body. `range` is a `Range` header value,
    /// `if_range` an entity tag (quoted).
    pub fn audio(
        &self,
        track_id: &str,
        range: Option<&str>,
        if_range: Option<&str>,
    ) -> Result<Response, LanError> {
        self.audio_with(false, track_id, range, if_range)
    }

    /// Like [`LanClient::audio`]; `head` sends a HEAD (status and headers only).
    pub fn audio_with(
        &self,
        head: bool,
        track_id: &str,
        range: Option<&str>,
        if_range: Option<&str>,
    ) -> Result<Response, LanError> {
        if !flowy_store::is_uuid_like(track_id) {
            return Err(LanError::NotFound);
        }
        let url = format!("{}/v1/tracks/{track_id}/audio", self.base);
        let mut rb = self.authed(if head {
            self.http.head(url)
        } else {
            self.http.get(url)
        });
        if let Some(r) = range {
            rb = rb.header("Range", r);
        }
        if let Some(r) = if_range {
            rb = rb.header("If-Range", r);
        }
        let resp = rb.send().map_err(LanError::from_reqwest)?;
        match resp.status().as_u16() {
            200 | 206 | 416 => Ok(resp),
            _ => Err(Self::fail(resp)),
        }
    }

    /// The audio request for the gateway, on the async client: the body is read chunk by chunk
    /// under a progress timeout and stops the moment the caller drops it (no blocking reader
    /// is left behind). `head` sends a HEAD; 200, 206 and 416 come back as responses.
    pub async fn audio_async(
        &self,
        head: bool,
        track_id: &str,
        range: Option<&str>,
        if_range: Option<&str>,
        progress_timeout: Duration,
    ) -> Result<reqwest::Response, LanError> {
        if !flowy_store::is_uuid_like(track_id) {
            return Err(LanError::NotFound);
        }
        let cfg =
            pinned_client_config(&self.fingerprint).map_err(|e| LanError::Other(e.to_string()))?;
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(cfg)
            .https_only(true)
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .read_timeout(progress_timeout)
            .build()
            .map_err(|e| LanError::Other(e.without_url().to_string()))?;
        let url = format!("{}/v1/tracks/{track_id}/audio", self.base);
        let mut rb = if head { http.head(url) } else { http.get(url) };
        if let Some(t) = &self.token {
            rb = rb.bearer_auth(t);
        }
        if let Some(r) = range {
            rb = rb.header("Range", r);
        }
        if let Some(r) = if_range {
            rb = rb.header("If-Range", r);
        }
        let resp = rb.send().await.map_err(LanError::from_reqwest)?;
        match resp.status().as_u16() {
            200 | 206 | 416 => Ok(resp),
            401 => Err(LanError::Unauthorized),
            404 => Err(LanError::NotFound),
            409 => Err(LanError::Changed),
            other => Err(LanError::Refused(format!("HTTP {other}"))),
        }
    }

    pub fn cover(&self, track_id: &str) -> Result<Vec<u8>, LanError> {
        if !flowy_store::is_uuid_like(track_id) {
            return Err(LanError::NotFound);
        }
        let resp = self
            .authed(
                self.http
                    .get(format!("{}/v1/tracks/{track_id}/cover", self.base)),
            )
            .send()
            .map_err(LanError::from_reqwest)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        let mut buf = Vec::new();
        resp.take(MAX_COVER_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| LanError::Network(e.to_string()))?;
        if buf.len() as u64 > MAX_COVER_BYTES {
            return Err(LanError::Protocol("kapak çok büyük".into()));
        }
        Ok(buf)
    }

    /// Length and revision of a track's audio without its body (HEAD).
    pub fn head_audio(&self, track_id: &str) -> Result<(u64, String), LanError> {
        if !flowy_store::is_uuid_like(track_id) {
            return Err(LanError::NotFound);
        }
        let resp = self
            .authed(
                self.http
                    .head(format!("{}/v1/tracks/{track_id}/audio", self.base)),
            )
            .send()
            .map_err(LanError::from_reqwest)?;
        if !resp.status().is_success() {
            return Err(Self::fail(resp));
        }
        let len = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| LanError::Protocol("uzunluk yok".into()))?;
        let etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .trim_matches('"')
            .to_string();
        Ok((len, etag))
    }

    /// Sends an arbitrary request to the host with this client's token (diagnostics and
    /// tests of the host's input checks; the host validates everything).
    #[doc(hidden)]
    pub fn raw(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
        with_token: bool,
    ) -> Result<(u16, Vec<u8>), LanError> {
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|e| LanError::Other(e.to_string()))?;
        let mut rb = self.http.request(method, format!("{}{path}", self.base));
        if with_token {
            rb = self.authed(rb);
        }
        for (k, v) in headers {
            rb = rb.header(*k, *v);
        }
        let resp = rb.body(body).send().map_err(LanError::from_reqwest)?;
        let status = resp.status().as_u16();
        let mut buf = Vec::new();
        let _ = resp.take(64 * 1024).read_to_end(&mut buf);
        Ok((status, buf))
    }
}

#[cfg(test)]
mod limit_tests {
    use super::*;
    use std::io::Write;

    fn serve_once(body: Vec<u8>, chunked: bool) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = l.accept() {
                let mut buf = [0u8; 1024];
                let _ = std::io::Read::read(&mut s, &mut buf);
                if chunked {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
                    let _ = write!(s, "{:x}\r\n", body.len());
                    let _ = s.write_all(&body);
                    let _ = s.write_all(b"\r\n0\r\n\r\n");
                } else {
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(&body);
                }
            }
        });
        format!("http://{addr}/")
    }

    fn get(url: &str) -> Response {
        reqwest::blocking::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(url)
            .send()
            .unwrap()
    }

    #[test]
    fn bodies_over_the_limit_are_refused_before_parsing() {
        // Declared length too long.
        let url = serve_once(vec![b'{'; 5000], false);
        assert!(read_limited(get(&url), 4096).is_err());
        // No declared length (chunked): refused while reading.
        let url = serve_once(vec![b'{'; 5000], true);
        assert!(read_limited(get(&url), 4096).is_err());
        // Within the limit it passes.
        let url = serve_once(vec![b'{'; 100], true);
        assert_eq!(read_limited(get(&url), 4096).unwrap().len(), 100);
    }
}

/// Protocol error codes a host may answer with. Anything else a (possibly hostile) host sends
/// is replaced by `"unknown"`: remote text is never kept, logged or shown.
const KNOWN_ERROR_CODES: &[&str] = &[
    "bad_cursor",
    "bad_record",
    "bad_request",
    "batch_conflict",
    "busy",
    "client_id_conflict",
    "client_id_in_use",
    "client_id_mismatch",
    "clock_skew",
    "control_off",
    "denied",
    "edits_off",
    "expired",
    "generation",
    "forbidden",
    "internal",
    "invalid_code",
    "method",
    "not_found",
    "pairing_closed",
    "quota",
    "rate_limited",
    "stale",
    "stale_cursor",
    "stopped",
    "sync_off",
    "timeout",
    "too_large",
    "too_many_streams",
    "unauthorized",
];

fn safe_error_code(code: &str) -> String {
    if KNOWN_ERROR_CODES.contains(&code) {
        code.to_string()
    } else {
        "unknown".to_string()
    }
}

#[cfg(test)]
mod safe_code_tests {
    use super::*;

    #[test]
    fn only_protocol_codes_pass() {
        assert_eq!(safe_error_code("invalid_code"), "invalid_code");
        assert_eq!(safe_error_code("too_many_streams"), "too_many_streams");
        assert_eq!(safe_error_code("Bearer abc123secret"), "unknown");
        assert_eq!(safe_error_code(""), "unknown");
    }
}
