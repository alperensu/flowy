//! LRCLib lyrics provider (https://lrclib.net).

mod words;

use std::time::Duration;

use async_trait::async_trait;
use flowy_plugin_api::{
    ErrorKind, Lyrics, LyricsLine, LyricsProvider, ProviderError, ProviderResult, Track,
    with_timeout,
};
use serde::Deserialize;
use url::Url;

const DEFAULT_BASE: &str = "https://lrclib.net";
const ALLOWED_HOST: &str = "lrclib.net";
const ENRICHMENT_TIMEOUT: Duration = Duration::from_millis(350);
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
            .user_agent(concat!(
                "Flowy/",
                env!("CARGO_PKG_VERSION"),
                " (https://github.com/alperensu/flowy)"
            ))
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

    fn endpoint(&self, path: &str) -> ProviderResult<Url> {
        let url = self
            .base
            .join(path)
            .map_err(|e| ProviderError::new(ErrorKind::Other, e.to_string()))?;
        if !self.base_overridden
            && (url.scheme() != "https" || url.host_str() != Some(ALLOWED_HOST))
        {
            return Err(ProviderError::new(
                ErrorKind::Other,
                "izin verilmeyen sözler sunucusu",
            ));
        }
        Ok(url)
    }

    fn request_url(&self, track: &Track) -> ProviderResult<Url> {
        let mut url = self.endpoint("api/get")?;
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
                q.append_pair("duration", &(ms.saturating_add(500) / 1000).to_string());
            }
        }
        Ok(url)
    }

    async fn fetch(&self, url: Url) -> ProviderResult<Option<Vec<u8>>> {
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
        Ok(Some(body))
    }

    async fn sibling(&self, track: &Track, first: &Lyrics) -> ProviderResult<Option<Lyrics>> {
        let Some((artist, duration)) = track.artists.first().zip(track.duration_ms) else {
            return Ok(None);
        };
        let title = identity(&track.title);
        let name = identity(&artist.name);
        if title.is_empty() || name.is_empty() {
            return Ok(None);
        }
        let mut url = self.endpoint("api/v2/search")?;
        url.query_pairs_mut()
            .append_pair("track_name", &track.title)
            .append_pair("artist_name", &artist.name);
        let Some(body) = self.fetch(url).await? else {
            return Ok(None);
        };
        let Some(hit) = serde_json::from_slice::<Vec<Summary>>(&body)
            .ok()
            .into_iter()
            .flatten()
            .take(20)
            .find(|h| {
                h.has_word_sync
                    && !h.instrumental
                    && h.id > 0
                    && identity(&h.track_name) == title
                    && identity(&h.artist_name) == name
                    && h.duration > 0.0
                    && (h.duration * 1000.0 - duration as f64).abs() <= 2000.0
            })
        else {
            return Ok(None);
        };
        let url = self.endpoint(&format!("api/get/{}", hit.id))?;
        let Some(body) = self.fetch(url).await? else {
            return Ok(None);
        };
        let response = decode(&body)?;
        Ok(response
            .word_lines()
            .filter(|lines| agrees(first, lines))
            .map(Lyrics::Synced))
    }
}

fn identity(s: &str) -> String {
    words::normalized(s).to_lowercase()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    id: u64,
    track_name: String,
    artist_name: String,
    duration: f64,
    #[serde(default)]
    instrumental: bool,
    has_word_sync: bool,
}

fn agrees(first: &Lyrics, lines: &[LyricsLine]) -> bool {
    if !lines.iter().any(|l| !l.words.is_empty()) {
        return false;
    }
    let actual = lines.iter().filter(|l| !l.text.trim().is_empty());
    match first {
        Lyrics::Synced(original) => {
            let expected = original.iter().filter(|l| !l.text.trim().is_empty());
            expected.clone().count() == actual.clone().count()
                && expected.zip(actual).all(|(a, b)| {
                    a.start_ms.abs_diff(b.start_ms) <= 500
                        && words::normalized(&a.text) == words::normalized(&b.text)
                })
        }
        Lyrics::Plain(text) => {
            let joined = actual
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            words::normalized(text) == words::normalized(&joined)
        }
    }
}

#[derive(Deserialize)]
struct LrcResponse {
    #[serde(rename = "syncedLyrics")]
    synced: Option<String>,
    #[serde(rename = "plainLyrics")]
    plain: Option<String>,
    #[serde(rename = "hasWordSync", default)]
    has_word_sync: serde_json::Value,
    #[serde(default)]
    lyricsfile: serde_json::Value,
}

fn decode(body: &[u8]) -> ProviderResult<LrcResponse> {
    if body.len() > MAX_BODY {
        return Err(ProviderError::new(ErrorKind::Other, "yanıt çok büyük"));
    }
    serde_json::from_slice(body)
        .map_err(|e| ProviderError::new(ErrorKind::Other, format!("geçersiz yanıt: {e}")))
}

impl LrcResponse {
    fn word_lines(&self) -> Option<Vec<LyricsLine>> {
        if self.has_word_sync.as_bool() != Some(true) {
            return None;
        }
        words::parse(self.lyricsfile.as_str()?)
    }

    fn lyrics(self) -> Option<Lyrics> {
        if let Some(lines) = self.word_lines() {
            return Some(Lyrics::Synced(lines));
        }
        if let Some(s) = self.synced.as_deref() {
            let lines = parse_lrc(s);
            if lines.iter().any(|l| !l.text.trim().is_empty()) {
                return Some(Lyrics::Synced(lines));
            }
        }
        self.plain
            .filter(|p| !p.trim().is_empty())
            .map(Lyrics::Plain)
    }
}

pub fn parse_response(body: &[u8]) -> ProviderResult<Option<Lyrics>> {
    Ok(decode(body)?.lyrics())
}

#[async_trait]
impl LyricsProvider for LrcLib {
    fn id(&self) -> &str {
        "lrclib"
    }

    async fn lyrics(&self, track: &Track) -> ProviderResult<Option<Lyrics>> {
        let Some(body) = self.fetch(self.request_url(track)?).await? else {
            return Ok(None);
        };
        let response = decode(&body)?;
        let has_word_sync = response.has_word_sync.as_bool() == Some(true);
        let Some(first) = response.lyrics() else {
            return Ok(None);
        };
        if has_word_sync {
            return Ok(Some(first));
        }
        // Çekirdek tek sonuç bekliyor. İki ek istek aynı süreyi paylaşır.
        let enriched = with_timeout(ENRICHMENT_TIMEOUT, self.sibling(track, &first)).await;
        Ok(Some(enriched.ok().flatten().unwrap_or(first)))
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
                words: Vec::new(),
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
