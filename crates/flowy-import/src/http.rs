//! Guarded HTTP for the Spotify pages: https only, one allowlisted host, per-request
//! timeout, capped body, generic user agent, no cookies.

use std::time::Duration;

use reqwest::{Client, StatusCode, redirect};
use url::Url;

use crate::error::ImportError;

/// The only host contacted for Spotify links.
pub const SPOTIFY_HOST: &str = "open.spotify.com";
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
pub const BODY_CAP: usize = 5 * 1024 * 1024;
/// Generic browser user agent without version or personal data. With this agent
/// open.spotify.com serves server-rendered pages (embed JSON, `music:song_count`).
pub const USER_AGENT: &str = "Mozilla/5.0";

/// A client suited for [`crate::Importer::new`]: no cookie store (the workspace reqwest
/// has no cookie feature), timeouts, and redirects followed only inside the allowlist.
pub fn default_client() -> reqwest::Result<Client> {
    Client::builder()
        .https_only(true)
        .timeout(REQUEST_TIMEOUT)
        .connect_timeout(REQUEST_TIMEOUT)
        .user_agent(USER_AGENT)
        .redirect(redirect::Policy::custom(|a| {
            if a.previous().len() >= 5 {
                a.stop()
            } else if is_allowed(a.url()) {
                a.follow()
            } else {
                a.stop()
            }
        }))
        .build()
}

pub fn is_allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some(SPOTIFY_HOST)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

/// Longest `Retry-After` honoured.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Response of [`get_page`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    Body(String),
    NotFound,
    /// HTTP 429; the server's `Retry-After` (seconds form), capped at
    /// [`MAX_RETRY_AFTER`].
    RateLimited(Option<Duration>),
}

/// Reads a `Retry-After` header value in seconds (the HTTP-date form is ignored).
pub fn retry_after(v: Option<&str>) -> Option<Duration> {
    let secs: u64 = v?.trim().parse().ok()?;
    Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER))
}

/// GET returning the body as UTF-8 text. `Ok(None)` for 404.
pub async fn get_text(client: &Client, url: &str) -> Result<Option<String>, ImportError> {
    match get_page(client, url).await? {
        Page::Body(b) => Ok(Some(b)),
        Page::NotFound => Ok(None),
        Page::RateLimited(_) => Err(ImportError::Network(
            "Spotify çok fazla istek bildirdi, biraz sonra yeniden deneyin".into(),
        )),
    }
}

/// GET with the allowlist, timeout and body cap; 404 and 429 are reported, not errors.
pub async fn get_page(client: &Client, url: &str) -> Result<Page, ImportError> {
    let parsed = Url::parse(url).map_err(|_| ImportError::Network("geçersiz adres".into()))?;
    if !is_allowed(&parsed) {
        return Err(ImportError::Network("izin verilmeyen adres".into()));
    }
    let fut = async {
        let mut resp = client
            .get(parsed)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .header(reqwest::header::ACCEPT, "text/html")
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(net_err)?;
        if !is_allowed(resp.url()) {
            return Err(ImportError::Network(
                "izin verilmeyen adrese yönlendirildi".into(),
            ));
        }
        match resp.status() {
            StatusCode::NOT_FOUND => return Ok(Page::NotFound),
            StatusCode::TOO_MANY_REQUESTS => {
                let after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok());
                return Ok(Page::RateLimited(retry_after(after)));
            }
            s if !s.is_success() => {
                return Err(ImportError::Network(format!(
                    "Spotify yanıtı {}",
                    s.as_u16()
                )));
            }
            _ => {}
        }
        if resp.content_length().is_some_and(|n| n > BODY_CAP as u64) {
            return Err(too_big());
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(net_err)? {
            if body.len() + chunk.len() > BODY_CAP {
                return Err(too_big());
            }
            body.extend_from_slice(&chunk);
        }
        String::from_utf8(body)
            .map(Page::Body)
            .map_err(|_| ImportError::Parse("yanıt UTF-8 değil".into()))
    };
    // Hard upper bound even if the injected client ignores per-request timeouts.
    match tokio::time::timeout(REQUEST_TIMEOUT + Duration::from_secs(2), fut).await {
        Ok(r) => r,
        Err(_) => Err(ImportError::Network("zaman aşımı".into())),
    }
}

fn too_big() -> ImportError {
    ImportError::Network("yanıt çok büyük".into())
}

fn net_err(e: reqwest::Error) -> ImportError {
    if e.is_timeout() {
        ImportError::Network("zaman aşımı".into())
    } else if e.is_redirect() {
        ImportError::Network("izin verilmeyen yönlendirme".into())
    } else {
        ImportError::Network("Spotify'a ulaşılamadı".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist() {
        assert!(is_allowed(
            &Url::parse("https://open.spotify.com/embed/playlist/x").unwrap()
        ));
        for bad in [
            "http://open.spotify.com/embed/playlist/x",
            "https://api.spotify.com/v1/x",
            "https://open.spotify.com.evil.com/",
            "https://open.spotify.com:444/",
            "https://a@open.spotify.com/",
        ] {
            assert!(!is_allowed(&Url::parse(bad).unwrap()), "{bad}");
        }
    }

    #[test]
    fn retry_after_seconds_capped() {
        assert_eq!(retry_after(Some("7")), Some(Duration::from_secs(7)));
        assert_eq!(retry_after(Some("3600")), Some(MAX_RETRY_AFTER));
        assert_eq!(retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")), None);
        assert_eq!(retry_after(None), None);
    }

    #[test]
    fn default_client_builds() {
        assert!(default_client().is_ok());
    }
}
