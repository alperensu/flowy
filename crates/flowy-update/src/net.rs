//! HTTP client with an https + host allowlist enforced on the first request
//! and on every redirect hop.

use std::fmt;
use std::time::Duration;

use reqwest::Url;
use reqwest::blocking::Client;
use reqwest::redirect::{Attempt, Policy};

use crate::error::{UpdateError, short};

/// Hosts the updater may talk to in production.
pub const ALLOWED_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// GitHub endpoint for the newest published, non-draft, non-prerelease release.
pub const LATEST_RELEASE_API: &str = "https://api.github.com/repos/alperensu/flowy/releases/latest";

const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Where requests go and which URLs are acceptable. Only the GitHub
/// configuration is constructible outside this crate; tests build a local one.
#[derive(Debug, Clone)]
pub(crate) struct Endpoints {
    pub api_url: String,
    pub allowed_hosts: Vec<String>,
    pub require_https: bool,
}

impl Endpoints {
    pub fn github() -> Self {
        Self {
            api_url: LATEST_RELEASE_API.to_owned(),
            allowed_hosts: ALLOWED_HOSTS.iter().map(|h| (*h).to_owned()).collect(),
            require_https: true,
        }
    }

    /// Validates a URL against the scheme and host allowlist.
    pub fn check(&self, url: &Url) -> Result<(), UpdateError> {
        url_allowed(url, &self.allowed_hosts, self.require_https)
            .then_some(())
            .ok_or_else(|| UpdateError::DisallowedUrl(short(redact(url))))
    }

    pub fn parse_checked(&self, raw: &str) -> Result<Url, UpdateError> {
        let url =
            Url::parse(raw).map_err(|_| UpdateError::DisallowedUrl("geçersiz adres".to_owned()))?;
        self.check(&url)?;
        Ok(url)
    }
}

fn url_allowed(url: &Url, hosts: &[String], require_https: bool) -> bool {
    let scheme_ok = match url.scheme() {
        "https" => true,
        "http" => !require_https,
        _ => false,
    };
    // In production only the default https port is acceptable.
    let port_ok = !require_https || url.port().is_none();
    let no_userinfo = url.username().is_empty() && url.password().is_none();
    let host_ok = url
        .host_str()
        .map(|h| hosts.iter().any(|a| a.eq_ignore_ascii_case(h)))
        .unwrap_or(false);
    scheme_ok && port_ok && no_userinfo && host_ok
}

/// Scheme + host + path only (signed asset URLs carry tokens in the query).
fn redact(url: &Url) -> String {
    format!(
        "{}://{}{}",
        url.scheme(),
        url.host_str().unwrap_or("?"),
        url.path()
    )
}

/// Marker error returned from the redirect policy so it can be recognised
/// in the reqwest error source chain.
#[derive(Debug)]
struct BlockedRedirect(String);

impl fmt::Display for BlockedRedirect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "blocked redirect to {}", self.0)
    }
}

impl std::error::Error for BlockedRedirect {}

fn redirect_policy(ep: &Endpoints) -> Policy {
    let hosts = ep.allowed_hosts.clone();
    let require_https = ep.require_https;
    Policy::custom(move |attempt: Attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            let target = redact(attempt.url());
            return attempt.error(BlockedRedirect(target));
        }
        if url_allowed(attempt.url(), &hosts, require_https) {
            attempt.follow()
        } else {
            let target = redact(attempt.url());
            attempt.error(BlockedRedirect(target))
        }
    })
}

const USER_AGENT: &str = concat!("Flowy-Updater/", env!("CARGO_PKG_VERSION"));

/// Async client for downloads (same allowlist and redirect policy).
pub(crate) fn build_async_client(ep: &Endpoints) -> Result<reqwest::Client, UpdateError> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .redirect(redirect_policy(ep))
        .https_only(ep.require_https)
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .map_err(|e| UpdateError::Network(short(e.to_string())))
}

pub(crate) fn build_client(ep: &Endpoints) -> Result<Client, UpdateError> {
    let require_https = ep.require_https;
    let policy = redirect_policy(ep);
    Client::builder()
        .user_agent(USER_AGENT)
        .redirect(policy)
        .https_only(require_https)
        .connect_timeout(CONNECT_TIMEOUT)
        // Per-request timeouts are set by callers; the blocking default (30 s
        // total) would kill large installer downloads.
        .timeout(None::<Duration>)
        .build()
        .map_err(|e| UpdateError::Network(e.to_string()))
}

/// Maps a reqwest error, surfacing allowlist violations as `DisallowedUrl`.
pub(crate) fn map_reqwest(err: reqwest::Error) -> UpdateError {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&err);
    while let Some(e) = source {
        if let Some(blocked) = e.downcast_ref::<BlockedRedirect>() {
            return UpdateError::DisallowedUrl(short(&blocked.0));
        }
        source = e.source();
    }
    if err.is_timeout() {
        return UpdateError::Network("zaman aşımı".to_owned());
    }
    // Strip the URL (it may carry signed query tokens).
    UpdateError::Network(short(err.without_url().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_allowlist() {
        let ep = Endpoints::github();
        for ok in [
            "https://api.github.com/repos/x",
            "https://github.com/alperensu/flowy/releases/download/v1/a.exe",
            "https://objects.githubusercontent.com/x",
            "https://release-assets.githubusercontent.com/x?sig=1",
        ] {
            assert!(ep.parse_checked(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://github.com/x",
            "https://evil.com/x",
            "https://github.com.evil.com/x",
            "https://github.com:8443/x",
            "https://user:pw@github.com/x",
            "file:///C:/x.exe",
        ] {
            assert!(ep.parse_checked(bad).is_err(), "{bad}");
        }
    }
}
