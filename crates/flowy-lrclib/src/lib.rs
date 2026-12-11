//! LRCLib lyrics provider (https://lrclib.net).

use std::time::Duration;

use async_trait::async_trait;
use flowy_plugin_api::{
    ErrorKind, Lyrics, LyricsLine, LyricsProvider, ProviderError, ProviderResult, Track,
};
use serde::Deserialize;
use url::Url;

const DEFAULT_BASE: &str = "https://lrclib.net";
const ALLOWED_HOST: &str = "lrclib.net";
const TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum accepted response body.
const MAX_BODY: usize = 1024 * 1024;

pub struct LrcLib {
    client: reqwest::Client,
    base: Url,
    /// Set only by `with_base_url` (tests); relaxes the https/host lock.
    base_overridden: bool,
}

impl Default for LrcLib {
    fn default() -> Self {
        Self::new()
    }
}

impl LrcLib {
    pub fn new() -> Self {
        Self::build(Url::parse(DEFAULT_BASE).expect("static url"), false)
    }

    /// Points the provider at another server. For tests only: the host and scheme lock is lifted.
    #[doc(hidden)]
    pub fn with_base_url(base: &str) -> Self {
        Self::build(Url::parse(base).expect("valid test url"), true)
    }

    fn build(base: Url, base_overridden: bool) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(concat!("Flowy/", env!("CARGO_PKG_VERSION")))
            .timeout(TIMEOUT)
            // A redirect could leave the allowed host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("http client");
        LrcLib {
            client,
            base,
            base_overridden,
        }
    }

    fn request_url(&self, track: &Track) -> ProviderResult<Url> {
        let mut url = self
            .base
            .join("api/get")
            .map_err(|e| ProviderError::new(ErrorKind::Other, e.to_string()))?;
        if !self.base_overridden
            && (url.scheme() != "https" || url.host_str() != Some(ALLOWED_HOST))
        {
            return Err(ProviderError::new(
                ErrorKind::Other,
                "izin verilmeyen sözler sunucusu",
            ));
        }
        {
            let mut q = url.query_pairs_mut();
            let artist = track
                .artists
                .first()
                .map(|a| a.name.as_str())
                .unwrap_or_default();
            q.append_pair("artist_name", artist);
            q.append_pair("track_name", &track.title);
            if let Some(album) = &track.album {
                q.append_pair("album_name", &album.name);
            }
            if let Some(ms) = track.duration_ms {
                q.append_pair("duration", &((ms + 500) / 1000).to_string());
            }
        }
        Ok(url)
    }
}

#[derive(Deserialize)]
struct LrcResponse {
    #[serde(rename = "syncedLyrics")]
    synced: Option<String>,
    #[serde(rename = "plainLyrics")]
    plain: Option<String>,
}

/// Picks synced lyrics when present, else plain; `None` if neither has content.
pub fn parse_response(body: &[u8]) -> ProviderResult<Option<Lyrics>> {
    let r: LrcResponse = serde_json::from_slice(body)
        .map_err(|e| ProviderError::new(ErrorKind::Other, format!("geçersiz yanıt: {e}")))?;
    if let Some(s) = r.synced.as_deref() {
        let lines = parse_lrc(s);
        if lines.iter().any(|l| !l.text.trim().is_empty()) {
            return Ok(Some(Lyrics::Synced(lines)));
        }
    }
    Ok(r.plain.filter(|p| !p.trim().is_empty()).map(Lyrics::Plain))
}

#[async_trait]
impl LyricsProvider for LrcLib {
    fn id(&self) -> &str {
        "lrclib"
    }

    async fn lyrics(&self, track: &Track) -> ProviderResult<Option<Lyrics>> {
        let url = self.request_url(track)?;
        let mut resp = self.client.get(url).send().await.map_err(|e| {
            let kind = if e.is_timeout() {
                ErrorKind::Timeout
            } else {
                ErrorKind::Network
            };
            ProviderError::new(kind, e.to_string())
        })?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(ProviderError::new(
                ErrorKind::RateLimited,
                "çok fazla istek",
            ));
        }
        if !status.is_success() {
            return Err(ProviderError::new(
                ErrorKind::Other,
                format!("sunucu yanıtı: {status}"),
            ));
        }
        if resp.content_length().is_some_and(|l| l > MAX_BODY as u64) {
            return Err(ProviderError::new(ErrorKind::Other, "yanıt çok büyük"));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| ProviderError::new(ErrorKind::Network, e.to_string()))?
        {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(ProviderError::new(ErrorKind::Other, "yanıt çok büyük"));
            }
            body.extend_from_slice(&chunk);
        }
        parse_response(&body)
    }
}

/// Hard limits against hostile (crowd-published) lyrics.
const MAX_STAMPS_PER_LINE: usize = 64;
const MAX_LINES: usize = 5_000;
const MAX_LINE_CHARS: usize = 1_000;

/// Parses LRC text (`[mm:ss.xx]` tags, several per line allowed) into time-sorted lines.
/// Metadata tags such as `[ar:...]` are ignored.
pub fn parse_lrc(s: &str) -> Vec<LyricsLine> {
    let mut out = Vec::new();
    'lines: for raw in s.lines() {
        let mut rest = raw.trim_start_matches('\u{feff}').trim();
        let mut stamps = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            match parse_timestamp(&stripped[..end]) {
                Some(ms) => {
                    // Extra tags beyond the cap are consumed but ignored.
                    if stamps.len() < MAX_STAMPS_PER_LINE {
                        stamps.push(ms);
                    }
                }
                // Metadata tag or garbage: stop collecting stamps.
                None => {
                    if stamps.is_empty() {
                        rest = "";
                    }
                    break;
                }
            }
            rest = stripped[end + 1..].trim_start();
        }
        if stamps.is_empty() {
            continue;
        }
        let text: String = rest.trim_end().chars().take(MAX_LINE_CHARS).collect();
        for ms in stamps {
            if out.len() >= MAX_LINES {
                break 'lines;
            }
            out.push(LyricsLine {
                start_ms: ms,
                text: text.clone(),
            });
        }
    }
    // Stable: equal stamps keep their file order.
    out.sort_by_key(|l| l.start_ms);
    out
}

fn parse_timestamp(tag: &str) -> Option<u64> {
    let (min, rest) = tag.split_once(':')?;
    let (sec, frac) = match rest.split_once(['.', ':']) {
        Some((s, f)) => (s, f),
        None => (rest, ""),
    };
    if min.is_empty() || sec.is_empty() {
        return None;
    }
    let all_digits = |x: &str| x.chars().all(|c| c.is_ascii_digit());
    if !all_digits(min) || !all_digits(sec) || !all_digits(frac) {
        return None;
    }
    let min: u64 = min.parse().ok()?;
    let sec: u64 = sec.parse().ok()?;
    let frac_ms: u64 = if frac.is_empty() {
        0
    } else {
        // 1 digit = tenths, 2 = hundredths, 3+ = milliseconds (extra digits dropped).
        let digits: String = frac.chars().take(3).collect();
        let n: u64 = digits.parse().ok()?;
        n * 10u64.pow(3 - digits.len() as u32)
    };
    min.checked_mul(60_000)?
        .checked_add(sec.checked_mul(1000)?)?
        .checked_add(frac_ms)
}
