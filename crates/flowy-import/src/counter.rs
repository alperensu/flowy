//! Flowy-wide listen counter (Cloudflare Worker in `services/sayac`). Only a YouTube
//! channel id ever leaves the machine: no account, IP-derived value, track or cookie.
//! One allowlisted host, 5 s timeout, no redirects, no retry loop.

use std::sync::OnceLock;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::time::Duration;

use reqwest::{Client, redirect};
use serde::Deserialize;
use url::Url;

use crate::error::ImportError;

pub const HOST: &str = "flowy-sayac.alperensu.workers.dev";
const BASE_URL: &str = "https://flowy-sayac.alperensu.workers.dev";
pub const TIMEOUT: Duration = Duration::from_secs(5);
/// Pending reports kept in memory while one is in flight; later ones are dropped.
pub const QUEUE_CAP: usize = 50;
const RESPONSE_CAP: usize = 4 * 1024;
pub const FEEDBACK_TEXT_MAX: usize = 2000;

/// A YouTube channel id: `UC` plus 22 URL-safe base64 characters.
pub fn is_channel_id(id: &str) -> bool {
    id.len() == 24
        && id.starts_with("UC")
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

fn body_for(id: &str) -> Option<String> {
    is_channel_id(id).then(|| format!(r#"{{"sanatci":"{id}"}}"#))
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

async fn post_listen(client: &Client, id: &str) -> Result<(), ImportError> {
    let (url, body) = (listen_url(), body_for(id).ok_or_else(bad_id)?);
    if !is_allowed(&url) {
        return Err(ImportError::Network("izin verilmeyen adres".into()));
    }
    let resp = client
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
        Err(ImportError::Network("sayaç yanıtı başarısız".into()))
    }
}

fn bad_id() -> ImportError {
    ImportError::Parse("geçersiz sanatçı kimliği".into())
}

/// Queues one listen report and returns at once. Invalid ids and a full queue (50) drop
/// the report; a failed request is dropped too (no retry).
pub fn submit(artist_id: &str) {
    if !is_channel_id(artist_id) {
        return;
    }
    static TX: OnceLock<Option<SyncSender<String>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = sync_channel::<String>(QUEUE_CAP);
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
                while let Ok(id) = rx.recv() {
                    let _ = rt.block_on(post_listen(&client, &id));
                }
            });
        worker.ok().map(|_| tx)
    });
    if let Some(tx) = tx
        && let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) =
            tx.try_send(artist_id.to_owned())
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
pub async fn month_count(channel_id: &str) -> Result<Option<u64>, ImportError> {
    let url = artist_url(channel_id).ok_or_else(bad_id)?;
    if !is_allowed(&url) {
        return Err(ImportError::Network("izin verilmeyen adres".into()));
    }
    let client = client().map_err(net)?;
    let mut resp = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(net)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "UCabcdefghijklmnopqrstuv";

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
        assert_eq!(body_for(ID).unwrap(), format!(r#"{{"sanatci":"{ID}"}}"#));
        for bad in ["", "x", "UCabc\"}{\"a\":\"b", "UCabcdefghijklmnopqrstu/"] {
            assert!(body_for(bad).is_none(), "{bad}");
            assert!(artist_url(bad).is_none(), "{bad}");
        }
        submit("geçersiz");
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
}
