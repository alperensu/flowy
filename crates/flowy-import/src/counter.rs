//! Flowy-wide listen counter (Cloudflare Worker in `services/sayac`). Only a YouTube
//! channel id and optional video id are sent for a listen.
//! One allowlisted host, 5 s timeout, no redirects, no retry loop.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::Poll;
use std::time::{Duration, Instant};

use reqwest::{Client, redirect};
use serde::Deserialize;
use url::Url;

use crate::error::ImportError;

pub const HOST: &str = "flowy-sayac.alperensu.workers.dev";
const BASE_URL: &str = "https://flowy-sayac.alperensu.workers.dev";
pub const TIMEOUT: Duration = Duration::from_secs(5);
/// Pending reports kept in memory while one is in flight; later ones are dropped.
pub const QUEUE_CAP: usize = 50;
/// One pending listen report: artist channel id and the optional song video id.
type Report = (CounterPermit, String, Option<String>);
const RESPONSE_CAP: usize = 4 * 1024;
pub const FEEDBACK_TEXT_MAX: usize = 2000;

/// Tied to a single uninterrupted period of consent outside a private session.
#[derive(Clone)]
pub struct CounterPermit(Arc<Instant>);

impl CounterPermit {
    pub fn is_current(&self) -> bool {
        COUNTER_ACCESS.is_current(self)
    }
}

#[derive(Default)]
struct CounterAccess(Mutex<Option<CounterPermit>>);

static COUNTER_ACCESS: CounterAccess = CounterAccess(Mutex::new(None));

impl CounterAccess {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<CounterPermit>> {
        self.0.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn set_allowed(&self, allowed: bool) {
        let mut current = self.lock();
        if allowed {
            current.get_or_insert_with(|| CounterPermit(Arc::new(Instant::now())));
        } else {
            *current = None;
        }
    }

    fn is_current(&self, permit: &CounterPermit) -> bool {
        self.lock()
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(&current.0, &permit.0))
    }

    fn permit_for(&self, prepared_at: Instant) -> Option<CounterPermit> {
        self.lock()
            .as_ref()
            .filter(|permit| prepared_at >= *permit.0)
            .cloned()
    }

    async fn start<T>(
        &self,
        permit: &CounterPermit,
        request: impl Future<Output = T>,
    ) -> Option<T> {
        let mut request = pin!(request);
        let mut started = false;
        poll_fn(|cx| {
            if started {
                return request.as_mut().poll(cx).map(Some);
            }
            // Order revocation and the first poll of a request under the same lock.
            let current = self.lock();
            if !current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(&current.0, &permit.0))
            {
                return Poll::Ready(None);
            }
            started = true;
            request.as_mut().poll(cx).map(Some)
        })
        .await
    }
}

pub fn set_allowed(allowed: bool) {
    COUNTER_ACCESS.set_allowed(allowed);
}

pub fn permit() -> Option<CounterPermit> {
    COUNTER_ACCESS.lock().clone()
}

async fn send(
    permit: &CounterPermit,
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, ImportError> {
    COUNTER_ACCESS
        .start(permit, async move { request.send().await })
        .await
        .ok_or_else(|| ImportError::Network("sayaç izni kapalı".into()))?
        .map_err(net)
}

/// A YouTube channel id: `UC` plus 22 URL-safe base64 characters.
pub fn is_channel_id(id: &str) -> bool {
    id.len() == 24
        && id.starts_with("UC")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A YouTube video id: exactly 11 URL-safe base64 characters.
pub fn is_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn is_allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some(HOST)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

fn listen_url() -> Url {
    Url::parse(&format!("{BASE_URL}/v1/dinleme")).expect("sabit adres")
}

fn artist_url(id: &str) -> Option<Url> {
    is_channel_id(id)
        .then(|| Url::parse(&format!("{BASE_URL}/v1/sanatci/{id}")).expect("sabit adres"))
}

fn body_for(artist: &str, song: Option<&str>) -> Option<String> {
    if !is_channel_id(artist) {
        return None;
    }
    match song {
        Some(song) if is_video_id(song) => {
            Some(format!(r#"{{"sanatci":"{artist}","sarki":"{song}"}}"#))
        }
        // An invalid song id is dropped; the artist still counts.
        _ => Some(format!(r#"{{"sanatci":"{artist}"}}"#)),
    }
}

fn client() -> reqwest::Result<Client> {
    Client::builder()
        .https_only(true)
        .timeout(TIMEOUT)
        .connect_timeout(TIMEOUT)
        .user_agent("Flowy")
        .redirect(redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
}

fn net(_: reqwest::Error) -> ImportError {
    ImportError::Network("sayaca ulaşılamadı".into())
}

async fn post_listen(
    permit: &CounterPermit,
    client: &Client,
    id: &str,
    song: Option<&str>,
) -> Result<(), ImportError> {
    let (url, body) = (listen_url(), body_for(id, song).ok_or_else(bad_id)?);
    if !is_allowed(&url) {
        return Err(ImportError::Network("izin verilmeyen adres".into()));
    }
    let request = client
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .timeout(TIMEOUT);
    let resp = send(permit, request).await?;
    listen_outcome(resp.status())
}

/// 503 is the worker's "kapasite" (daily write budget spent) or a brief outage: the report
/// is skipped silently, like any dropped report. Other failures stay errors.
fn listen_outcome(status: reqwest::StatusCode) -> Result<(), ImportError> {
    if status.is_success() || status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
        Ok(())
    } else {
        Err(ImportError::Network("sayaç yanıtı başarısız".into()))
    }
}

fn bad_id() -> ImportError {
    ImportError::Parse("geçersiz sanatçı kimliği".into())
}

/// Queues one listen report and returns at once. Invalid ids and a full queue (50) drop
/// the report; a failed request is dropped too (no retry).
pub fn submit(artist_id: &str, song_id: Option<&str>, prepared_at: Instant) {
    if !is_channel_id(artist_id) {
        return;
    }
    let Some(permit) = COUNTER_ACCESS.permit_for(prepared_at) else {
        return;
    };
    static TX: OnceLock<Option<SyncSender<Report>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = sync_channel::<Report>(QUEUE_CAP);
        let worker = std::thread::Builder::new()
            .name("flowy-sayac".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                let Ok(client) = client() else { return };
                while let Ok((permit, id, song)) = rx.recv() {
                    let _ = rt.block_on(post_listen(&permit, &client, &id, song.as_deref()));
                }
            });
        worker.ok().map(|_| tx)
    });
    if let Some(tx) = tx
        && let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) =
            tx.try_send((permit, artist_id.to_owned(), song_id.map(str::to_owned)))
    {
        // Dropped on purpose.
    }
}

/// Feedback body, or `None` when the rating is outside 1..=5 or the text/version are too long.
fn feedback_body(rating: u8, text: &str, version: &str) -> Option<String> {
    let text = text.trim();
    let version_ok = !version.is_empty()
        && version.len() <= 20
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'_' | b'-'));
    if !(1..=5).contains(&rating) || text.chars().count() > FEEDBACK_TEXT_MAX || !version_ok {
        return None;
    }
    serde_json::to_string(&serde_json::json!({ "puan": rating, "metin": text, "surum": version }))
        .ok()
}

/// Sends one explicit feedback (never queued or retried: the user presses the button).
pub async fn send_feedback(rating: u8, text: &str, version: &str) -> Result<(), ImportError> {
    let body = feedback_body(rating, text, version)
        .ok_or_else(|| ImportError::Parse("geçersiz geri bildirim".into()))?;
    let url = Url::parse(&format!("{BASE_URL}/v1/geri-bildirim")).expect("sabit adres");
    if !is_allowed(&url) {
        return Err(ImportError::Network("izin verilmeyen adres".into()));
    }
    let resp = client()
        .map_err(net)?
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(net)?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(ImportError::Network("geri bildirim gönderilemedi".into()))
    }
}

/// Flowy-wide listens of one song: this month and all time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SongCount {
    pub month: u64,
    pub total: u64,
}

pub const SONG_BATCH_MAX: usize = 50;

fn songs_url(ids: &[String]) -> Option<Url> {
    if ids.is_empty() || ids.len() > SONG_BATCH_MAX || !ids.iter().all(|i| is_video_id(i)) {
        return None;
    }
    Url::parse(&format!("{BASE_URL}/v1/sarkilar?idler={}", ids.join(","))).ok()
}

#[derive(Deserialize)]
struct SongsBody {
    sarkilar: std::collections::HashMap<String, SongEntry>,
}

#[derive(Deserialize)]
struct SongEntry {
    dinlenme: u64,
    toplam: u64,
}

fn parse_songs(body: &[u8]) -> Option<std::collections::HashMap<String, SongCount>> {
    let parsed: SongsBody = serde_json::from_slice(body).ok()?;
    Some(
        parsed
            .sarkilar
            .into_iter()
            .filter(|(id, _)| is_video_id(id))
            .map(|(id, e)| {
                (
                    id,
                    SongCount {
                        month: e.dinlenme,
                        total: e.toplam,
                    },
                )
            })
            .collect(),
    )
}

/// Flowy-wide counts for up to 50 songs in one request. Songs without any listen are absent.
pub async fn song_counts(
    permit: &CounterPermit,
    ids: &[String],
) -> Result<std::collections::HashMap<String, SongCount>, ImportError> {
    let url = songs_url(ids).ok_or_else(bad_id)?;
    if !is_allowed(&url) {
        return Err(ImportError::Network("izin verilmeyen adres".into()));
    }
    let body = get_capped(permit, url).await?;
    parse_songs(&body).ok_or_else(|| ImportError::Parse("sayaç yanıtı okunamadı".into()))
}

async fn get_capped(permit: &CounterPermit, url: Url) -> Result<Vec<u8>, ImportError> {
    let request = client()
        .map_err(net)?
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(TIMEOUT);
    let mut resp = send(permit, request).await?;
    if !resp.status().is_success() {
        return Err(ImportError::Network("sayaç yanıtı başarısız".into()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(net)? {
        if body.len() + chunk.len() > 16 * 1024 {
            return Err(ImportError::Parse("yanıt çok büyük".into()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Deserialize)]
struct CountBody {
    dinlenme: u64,
}

fn parse_count(body: &[u8]) -> Option<u64> {
    serde_json::from_slice::<CountBody>(body)
        .ok()
        .map(|b| b.dinlenme)
}

/// This month's Flowy-wide listen count of a channel. `Ok(None)` when the service answers
/// with something unusable.
pub async fn month_count(
    permit: &CounterPermit,
    channel_id: &str,
) -> Result<Option<u64>, ImportError> {
    let url = artist_url(channel_id).ok_or_else(bad_id)?;
    if !is_allowed(&url) {
        return Err(ImportError::Network("izin verilmeyen adres".into()));
    }
    let client = client().map_err(net)?;
    let request = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(TIMEOUT);
    let mut resp = send(permit, request).await?;
    if !resp.status().is_success() {
        return Err(ImportError::Network("sayaç yanıtı başarısız".into()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(net)? {
        if body.len() + chunk.len() > RESPONSE_CAP {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(parse_count(&body))
}

// --- Çökme ve donma raporları ---

/// Sunucu gövde sınırının (40 KB) altında kalan gönderim sınırı.
pub const CRASH_BODY_MAX: usize = 39 * 1024;
/// Yığın ve günlük kuyruğu en çok bu kadar bayt (sunucu 16 KB karakter kabul eder).
pub const CRASH_FIELD_MAX: usize = 16 * 1024;
/// Sunucunun beklediği sürümlü onay beyanı (`/v1/cokme`).
pub const CRASH_CONSENT: &str = "cokme-v1";
const CRASH_MESSAGE_MAX: usize = 4000;
const CRASH_OS_MAX: usize = 100;

/// Gönderilecek çökme/donma raporu (alanlar istemcide maskelenmiştir).
#[derive(Debug, Clone, Copy)]
pub struct CrashPayload<'a> {
    pub version: &'a str,
    pub os: &'a str,
    /// `"cokme"` ya da `"donma"`.
    pub kind: &'a str,
    pub message: &'a str,
    pub backtrace: &'a str,
    pub log_tail: &'a str,
}

fn head_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn head_bytes(s: &str, max: usize) -> &str {
    let mut cut = max.min(s.len());
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    &s[..cut]
}

fn tail_bytes(s: &str, max: usize) -> &str {
    let mut start = s.len().saturating_sub(max);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

/// JSON gövdesi: yığının başı ve günlüğün sonu korunur; kaçışlarla büyüyen gövde
/// `CRASH_BODY_MAX` altına inene kadar ikisi kırpılır. Geçersiz sürüm/tür: `None`.
pub fn crash_body(p: &CrashPayload<'_>) -> Option<String> {
    let version_ok = !p.version.is_empty()
        && p.version.len() <= 20
        && p.version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'_' | b'-'));
    if !version_ok || !matches!(p.kind, "cokme" | "donma") {
        return None;
    }
    let os = head_chars(p.os, CRASH_OS_MAX);
    let message = head_chars(p.message, CRASH_MESSAGE_MAX);
    let mut bt_max = CRASH_FIELD_MAX;
    let mut log_max = CRASH_FIELD_MAX;
    loop {
        let body = serde_json::to_string(&serde_json::json!({
            "version": p.version,
            "os": os,
            "kind": p.kind,
            // Sürümlü onay beyanı: sunucu bu olmadan raporu kabul etmez. Rapor yalnız kullanıcı
            // onayıyla ("Gönder" ya da "Her zaman") gönderilir.
            "consent": CRASH_CONSENT,
            "message": message,
            "backtrace": head_bytes(p.backtrace, bt_max),
            "log_tail": tail_bytes(p.log_tail, log_max),
        }))
        .ok()?;
        if body.len() <= CRASH_BODY_MAX {
            return Some(body);
        }
        if bt_max == 0 && log_max == 0 {
            return None;
        }
        bt_max = bt_max * 3 / 4;
        log_max = log_max * 3 / 4;
    }
}

fn crash_url() -> Url {
    Url::parse(&format!("{BASE_URL}/v1/cokme")).expect("sabit adres")
}

/// Bir çökme raporunu gönderir (kullanıcı onayıyla; sayaç izninden bağımsızdır). Kuyruk ya da
/// yeniden deneme yok: başarısız rapor yerelde gönderilmemiş kalır.
pub async fn send_crash_report(p: &CrashPayload<'_>) -> Result<(), ImportError> {
    let body = crash_body(p).ok_or_else(|| ImportError::Parse("geçersiz rapor".into()))?;
    let url = crash_url();
    if !is_allowed(&url) {
        return Err(ImportError::Network("izin verilmeyen adres".into()));
    }
    let resp = client()
        .map_err(net)?
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(net)?;
    crash_outcome(resp.status())
}

/// Yanıtın sonucu: başarı `Ok`; kalıcı red (404, 408 ve 429 dışındaki 4xx; 400 ve 403 dahil)
/// `Unsupported`, yani aynı rapor yeniden denenmez. Ağ hatası, 5xx, 429, 408 ve 404 `Network`:
/// rapor bekler ve sonra yeniden denenir (404: Worker henüz yayımlanmamış olabilir).
pub fn crash_outcome(status: reqwest::StatusCode) -> Result<(), ImportError> {
    if status.is_success() {
        Ok(())
    } else if status.is_client_error() && !matches!(status.as_u16(), 404 | 408 | 429) {
        Err(ImportError::Unsupported("sunucu raporu reddetti".into()))
    } else {
        Err(ImportError::Network("rapor gönderilemedi".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload<'a>(bt: &'a str, log: &'a str) -> CrashPayload<'a> {
        CrashPayload {
            version: "0.2.3",
            os: "Windows 10.0.26300.1",
            kind: "cokme",
            message: "index out of bounds",
            backtrace: bt,
            log_tail: log,
        }
    }

    #[test]
    fn crash_body_fits_the_worker_limit_even_with_escapes() {
        // Ters bölü ve satır sonları kaçışla iki katına çıkar.
        let bt = "C:\\a\\b\n".repeat(10_000);
        let log = "\"x\"\\\n".repeat(10_000);
        let body = crash_body(&payload(&bt, &log)).unwrap();
        assert!(body.len() <= CRASH_BODY_MAX, "{}", body.len());
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(v["backtrace"].as_str().unwrap().starts_with("C:\\a\\b"));
        assert!(v["log_tail"].as_str().unwrap().ends_with("\"x\"\\\n"));
        assert_eq!(v["kind"], "cokme");
        assert_eq!(v["consent"], CRASH_CONSENT);
        assert_eq!(
            v.as_object().unwrap().keys().cloned().collect::<Vec<_>>(),
            [
                "backtrace",
                "consent",
                "kind",
                "log_tail",
                "message",
                "os",
                "version"
            ]
        );
        // Kısa rapor olduğu gibi gider; çok baytlı karakterler bölünmez.
        let body = crash_body(&payload("ş".repeat(9000).as_str(), "kısa")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(v["backtrace"].as_str().unwrap().len() <= CRASH_FIELD_MAX);
        assert_eq!(v["log_tail"], "kısa");
    }

    #[test]
    fn crash_body_rejects_bad_version_or_kind() {
        let mut p = payload("", "");
        p.version = "1 2";
        assert!(crash_body(&p).is_none());
        let mut p = payload("", "");
        p.kind = "baska";
        assert!(crash_body(&p).is_none());
        let mut p = payload("", "");
        p.kind = "donma";
        assert!(crash_body(&p).is_some());
        assert!(is_allowed(&crash_url()));
    }

    #[test]
    fn permanent_4xx_is_a_rejection_but_transient_failures_are_retried_later() {
        use reqwest::StatusCode;
        assert!(crash_outcome(StatusCode::NO_CONTENT).is_ok());
        for code in [
            StatusCode::BAD_REQUEST,
            StatusCode::FORBIDDEN,
            StatusCode::PAYLOAD_TOO_LARGE,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ] {
            assert!(matches!(
                crash_outcome(code),
                Err(ImportError::Unsupported(_))
            ));
        }
        for code in [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::NOT_FOUND,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            assert!(matches!(crash_outcome(code), Err(ImportError::Network(_))));
        }
    }

    const ID: &str = "UCabcdefghijklmnopqrstuv";

    #[test]
    fn capacity_503_is_a_silent_skip_but_other_failures_are_errors() {
        use reqwest::StatusCode;
        assert!(listen_outcome(StatusCode::NO_CONTENT).is_ok());
        assert!(listen_outcome(StatusCode::SERVICE_UNAVAILABLE).is_ok());
        for code in [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            assert!(listen_outcome(code).is_err());
        }
    }

    #[tokio::test]
    async fn revoking_consent_drops_prepared_and_queued_counter_requests() {
        let access = CounterAccess::default();
        assert!(access.permit_for(Instant::now()).is_none());
        access.set_allowed(true);
        let prepared_at = Instant::now();
        let old = access.permit_for(prepared_at).unwrap();
        access.set_allowed(true);
        assert!(access.is_current(&old));
        access.set_allowed(false);
        assert!(!access.is_current(&old));
        assert!(access.permit_for(prepared_at).is_none());
        access.set_allowed(true);
        assert!(
            access
                .permit_for(*old.0 - Duration::from_nanos(1))
                .is_none()
        );
        assert_eq!(
            access
                .start(&old, async { panic!("eski istek başladı") })
                .await,
            None::<()>
        );
        let new = access.permit_for(Instant::now()).unwrap();
        assert_eq!(access.start(&new, async { 1 }).await, Some(1));
    }

    #[test]
    fn only_the_counter_host_is_allowed() {
        assert!(is_allowed(&listen_url()));
        assert!(is_allowed(&artist_url(ID).unwrap()));
        for bad in [
            "http://flowy-sayac.alperensu.workers.dev/v1/dinleme",
            "https://flowy-sayac.alperensu.workers.dev.evil.test/v1/dinleme",
            "https://evil.test/v1/dinleme",
            "https://flowy-sayac.alperensu.workers.dev:8443/v1/dinleme",
            "https://a@flowy-sayac.alperensu.workers.dev/v1/dinleme",
        ] {
            assert!(!is_allowed(&Url::parse(bad).unwrap()), "{bad}");
        }
    }

    #[test]
    fn body_has_only_the_channel_id_and_bad_ids_are_refused() {
        assert_eq!(
            body_for(ID, None).unwrap(),
            format!(r#"{{"sanatci":"{ID}"}}"#)
        );
        assert_eq!(
            body_for(ID, Some("dQw4w9WgXcQ")).unwrap(),
            format!(r#"{{"sanatci":"{ID}","sarki":"dQw4w9WgXcQ"}}"#)
        );
        // A malformed song id never reaches the body.
        assert_eq!(
            body_for(ID, Some("x\"y")).unwrap(),
            format!(r#"{{"sanatci":"{ID}"}}"#)
        );
        for bad in ["", "x", "UCabc\"}{\"a\":\"b", "UCabcdefghijklmnopqrstu/"] {
            assert!(body_for(bad, None).is_none(), "{bad}");
            assert!(artist_url(bad).is_none(), "{bad}");
        }
        submit("geçersiz", None, Instant::now());
    }

    #[test]
    fn parses_the_month_count() {
        assert_eq!(parse_count(br#"{"ay":"2026-12","dinlenme":42}"#), Some(42));
        assert_eq!(parse_count(br#"{"ay":"2026-12"}"#), None);
        assert_eq!(parse_count(b"<html>"), None);
        assert_eq!(parse_count(br#"{"dinlenme":-1}"#), None);
    }

    #[test]
    fn feedback_body_is_validated() {
        let ok = feedback_body(5, "  Süper  ", "0.1.1").unwrap();
        assert_eq!(ok, r#"{"metin":"Süper","puan":5,"surum":"0.1.1"}"#);
        assert!(feedback_body(0, "", "1").is_none());
        assert!(feedback_body(6, "", "1").is_none());
        assert!(feedback_body(3, &"a".repeat(2001), "1").is_none());
        assert!(feedback_body(3, &"ş".repeat(2000), "1").is_some());
        assert!(feedback_body(3, "", "").is_none());
        assert!(feedback_body(3, "", "a b").is_none());
        assert!(feedback_body(3, "", &"1".repeat(21)).is_none());
    }

    #[test]
    fn song_requests_and_answers_are_validated() {
        let ids = vec!["dQw4w9WgXcQ".to_string(), "abc_DEF-123".to_string()];
        let url = songs_url(&ids).unwrap();
        assert!(is_allowed(&url));
        assert_eq!(url.query(), Some("idler=dQw4w9WgXcQ,abc_DEF-123"));
        assert!(songs_url(&[]).is_none());
        assert!(songs_url(&["kisa".to_string()]).is_none());
        assert!(songs_url(&["dQw4w9WgXc,&".to_string()]).is_none());
        assert!(songs_url(&vec!["dQw4w9WgXcQ".to_string(); 51]).is_none());
        let parsed = parse_songs(
            br#"{"ay":"2026-12","sarkilar":{"dQw4w9WgXcQ":{"dinlenme":3,"toplam":10},"kotu id":{"dinlenme":1,"toplam":1}}}"#,
        )
        .unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed["dQw4w9WgXcQ"],
            SongCount {
                month: 3,
                total: 10
            }
        );
        assert!(parse_songs(b"{}").is_none());
        assert!(parse_songs(b"<html>").is_none());
    }
}
