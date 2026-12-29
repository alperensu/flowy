//! LRCLib lyrics provider (https://lrclib.net).

mod words;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
const RATE_LIMIT_DEFAULT: Duration = Duration::from_secs(5 * 60);
const RATE_LIMIT_MIN: Duration = Duration::from_secs(60);
const RATE_LIMIT_MAX: Duration = Duration::from_secs(60 * 60);

pub struct LrcLib {
    client: reqwest::Client,
    base: Url,
    /// Set only by `with_base_url` (tests); relaxes the https/host lock.
    base_overridden: bool,
    /// Monotonic pause for word-timing searches after LRCLib rate-limits the provider.
    enrichment_paused_until: Mutex<Option<Instant>>,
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
            enrichment_paused_until: Mutex::new(None),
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

    fn enrichment_pause(&self) -> Option<Duration> {
        let now = Instant::now();
        let mut until = self.enrichment_paused_until.lock().unwrap();
        match *until {
            Some(deadline) if deadline > now => Some(deadline.duration_since(now)),
            Some(_) => {
                *until = None;
                None
            }
            None => None,
        }
    }

    async fn fetch(&self, url: Url, enrichment: bool) -> ProviderResult<Option<Vec<u8>>> {
        if enrichment && let Some(wait) = self.enrichment_pause() {
            return Err(
                ProviderError::new(ErrorKind::RateLimited, "çok fazla istek")
                    .with_retry_after(Some(wait)),
            );
        }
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
            let wait = retry_after(resp.headers().get(reqwest::header::RETRY_AFTER));
            let deadline = Instant::now() + wait;
            let mut paused_until = self.enrichment_paused_until.lock().unwrap();
            if paused_until.is_none_or(|current| deadline > current) {
                *paused_until = Some(deadline);
            }
            return Err(
                ProviderError::new(ErrorKind::RateLimited, "çok fazla istek")
                    .with_retry_after(Some(wait)),
            );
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
        let Some(body) = self.fetch(url, true).await? else {
            return Ok(None);
        };
        let hits: Vec<Summary> = serde_json::from_slice(&body)
            .map_err(|e| ProviderError::new(ErrorKind::Other, format!("geçersiz yanıt: {e}")))?;
        let duration_ms = duration as f64;
        let Some(hit) = hits
            .into_iter()
            .take(20)
            .filter_map(|h| {
                let hit_ms = h.duration.filter(|d| d.is_finite() && *d > 0.0)? * 1000.0;
                let diff = (hit_ms - duration_ms).abs();
                (h.has_word_sync
                    && !h.instrumental
                    && h.id > 0
                    && identity(&h.track_name) == title
                    && identity(&h.artist_name) == name
                    && diff <= 2000.0)
                    .then_some((h, diff))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(h, _)| h)
        else {
            return Ok(None);
        };
        let url = self.endpoint(&format!("api/get/{}", hit.id))?;
        let Some(body) = self.fetch(url, true).await? else {
            return Ok(None);
        };
        let response = decode(&body)?;
        Ok(response
            .word_lines()
            .filter(|lines| agrees(first, lines))
            .map(Lyrics::Synced))
    }
}

fn retry_after(value: Option<&reqwest::header::HeaderValue>) -> Duration {
    value
        .and_then(|v| v.to_str().ok())
        .and_then(parse_retry_after)
        .unwrap_or(RATE_LIMIT_DEFAULT)
        .clamp(RATE_LIMIT_MIN, RATE_LIMIT_MAX)
}

fn parse_retry_after(value: &str) -> Option<Duration> {
    if let Ok(seconds) = value.trim().parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let (weekday, date) = value.trim().split_once(", ")?;
    if !matches!(
        weekday,
        "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun"
    ) {
        return None;
    }
    let mut parts = date.split_ascii_whitespace();
    let day = parts.next()?.parse::<u32>().ok()?;
    let month = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year = parts.next()?.parse::<i64>().ok()?;
    if !(1601..=9999).contains(&year) {
        return None;
    }
    let mut time = parts.next()?.split(':');
    let hour = time.next()?.parse::<u32>().ok()?;
    let minute = time.next()?.parse::<u32>().ok()?;
    let second = time.next()?.parse::<u32>().ok()?;
    if time.next().is_some() || parts.next()? != "GMT" || parts.next().is_some() {
        return None;
    }
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    let target = i128::from(days) * 86_400
        + i128::from(hour) * 3_600
        + i128::from(minute) * 60
        + i128::from(second);
    let now = i128::from(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs());
    Some(Duration::from_secs(target.saturating_sub(now).max(0) as u64))
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if day == 0 || day > max_day {
        return None;
    }
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let shifted_month = i64::from(month) + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Some(era * 146_097 + day_of_era - 719_468)
}

fn identity(s: &str) -> String {
    words::normalized(s).to_lowercase()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    track_name: String,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    instrumental: bool,
    #[serde(default)]
    has_word_sync: bool,
}

const MAX_AGREE_TOKENS: usize = 3_000;
/// 17 / 20 = 85%.
const AGREE_NUM: usize = 17;
const AGREE_DEN: usize = 20;
const MAX_MEDIAN_DIFF_MS: u64 = 500;
const MIN_TIME_ANCHORS: usize = 3;

fn agrees(first: &Lyrics, lines: &[LyricsLine]) -> bool {
    let mut non_empty = 0usize;
    let mut with_words = 0usize;
    for line in lines {
        if !line.text.trim().is_empty() {
            non_empty += 1;
            if !line.words.is_empty() {
                with_words += 1;
            }
        }
    }
    if non_empty == 0 || with_words * 2 < non_empty {
        return false;
    }

    let first_texts: Vec<&str> = match first {
        Lyrics::Synced(original) => original
            .iter()
            .map(|l| l.text.as_str())
            .filter(|t| !t.trim().is_empty())
            .collect(),
        Lyrics::Plain(text) => text.lines().filter(|t| !t.trim().is_empty()).collect(),
    };
    let other_texts: Vec<&str> = lines
        .iter()
        .map(|l| l.text.as_str())
        .filter(|t| !t.trim().is_empty())
        .collect();

    let char_mode = !has_internal_space(&first_texts) && !has_internal_space(&other_texts);
    let (Some(a_tokens), Some(b_tokens)) = (
        collect_tokens(&first_texts, char_mode),
        collect_tokens(&other_texts, char_mode),
    ) else {
        return false;
    };
    if a_tokens.is_empty() || b_tokens.is_empty() {
        return false;
    }
    let longer = a_tokens.len().max(b_tokens.len());
    let target = (longer * AGREE_NUM).div_ceil(AGREE_DEN);
    if !lcs_at_least(&a_tokens, &b_tokens, target) {
        return false;
    }

    match first {
        Lyrics::Synced(original) => line_times_agree(original, lines, char_mode),
        Lyrics::Plain(_) => true,
    }
}

fn has_internal_space(lines: &[&str]) -> bool {
    lines
        .iter()
        .any(|line| line.trim().chars().any(char::is_whitespace))
}

fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{02BC}')
}

fn is_no_space_script(c: char) -> bool {
    matches!(
        c,
        '\u{3040}'..='\u{309F}'
            | '\u{30A0}'..='\u{30FF}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF66}'..='\u{FF9F}'
            | '\u{20000}'..='\u{2FA1F}'
    )
}

fn push_line_tokens(line: &str, char_mode: bool, out: &mut Vec<String>) {
    let mut word = String::new();
    for c in line.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            if char_mode || is_no_space_script(c) {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
                out.push(c.to_string());
            } else {
                word.push(c);
            }
        } else if !char_mode && (is_combining_mark(c) || is_apostrophe(c)) {
            // Combining marks (such as U+0307 from `'İ'.to_lowercase()`) and apostrophes
            // inside contractions are dropped without splitting the word.
        } else if !word.is_empty() {
            out.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
}

fn collect_tokens(lines: &[&str], char_mode: bool) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for &line in lines {
        push_line_tokens(line, char_mode, &mut out);
        if out.len() > MAX_AGREE_TOKENS {
            return None;
        }
    }
    Some(out)
}

fn normalized_line(text: &str, char_mode: bool) -> String {
    let mut tokens = Vec::new();
    push_line_tokens(text, char_mode, &mut tokens);
    tokens.join(" ")
}

/// Banded LCS check: returns whether `LCS(a, b) >= target`.
/// Any common subsequence of length `>= target` can skip at most `a.len() - target` tokens on `a`
/// and `b.len() - target` tokens on `b`, so its DP path stays inside that diagonal band.
fn lcs_at_least(a: &[String], b: &[String], target: usize) -> bool {
    let n = a.len();
    let m = b.len();
    if target == 0 {
        return true;
    }
    if n < target || m < target {
        return false;
    }
    let mut ids: HashMap<&str, u32> = HashMap::with_capacity(n.min(m));
    let mut next_id = 0u32;
    let a_ids: Vec<u32> = a
        .iter()
        .map(|s| {
            *ids.entry(s.as_str()).or_insert_with(|| {
                let id = next_id;
                next_id += 1;
                id
            })
        })
        .collect();
    let b_ids: Vec<u32> = b
        .iter()
        .map(|s| {
            *ids.entry(s.as_str()).or_insert_with(|| {
                let id = next_id;
                next_id += 1;
                id
            })
        })
        .collect();

    let max_skip_a = n - target;
    let max_skip_b = m - target;
    let mut prev = vec![0u16; m + 1];
    let mut curr = vec![0u16; m + 1];
    for (idx, &av) in a_ids.iter().enumerate() {
        let i = idx + 1;
        let j_lo = i.saturating_sub(max_skip_a).max(1);
        let j_hi = (i + max_skip_b).min(m);
        let prev_hi = (idx + max_skip_b).min(m);
        if j_hi > prev_hi {
            prev[j_hi] = 0;
        }
        curr[j_lo - 1] = 0;
        for j in j_lo..=j_hi {
            curr[j] = if av == b_ids[j - 1] {
                prev[j - 1] + 1
            } else {
                prev[j].max(curr[j - 1])
            };
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    usize::from(prev[m]) >= target
}

fn line_times_agree(original: &[LyricsLine], other: &[LyricsLine], char_mode: bool) -> bool {
    let first_unique = unique_line_times(original, char_mode);
    let other_unique = unique_line_times(other, char_mode);
    let mut diffs: Vec<u64> = first_unique
        .iter()
        .filter_map(|(text, &a)| {
            let a = a?;
            let b = (*other_unique.get(text)?)?;
            Some(a.abs_diff(b))
        })
        .collect();
    if diffs.len() < MIN_TIME_ANCHORS {
        return false;
    }
    diffs.sort_unstable();
    let mid = diffs.len() / 2;
    if diffs.len() % 2 == 1 {
        diffs[mid] <= MAX_MEDIAN_DIFF_MS
    } else {
        u128::from(diffs[mid - 1]) + u128::from(diffs[mid]) <= u128::from(MAX_MEDIAN_DIFF_MS) * 2
    }
}

fn unique_line_times(lines: &[LyricsLine], char_mode: bool) -> HashMap<String, Option<u64>> {
    let mut map: HashMap<String, Option<u64>> = HashMap::new();
    for line in lines {
        let key = normalized_line(&line.text, char_mode);
        if key.is_empty() {
            continue;
        }
        map.entry(key)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(line.start_ms));
    }
    map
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
        let Some(body) = self.fetch(self.request_url(track)?, false).await? else {
            return Ok(None);
        };
        Ok(decode(&body)?.lyrics())
    }

    async fn word_timed(&self, track: &Track, first: &Lyrics) -> ProviderResult<Option<Lyrics>> {
        if first.has_words() {
            return Ok(None);
        }
        self.sibling(track, first).await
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

#[cfg(test)]
mod agree_tests {
    use flowy_plugin_api::LyricWord;

    use super::*;

    fn plain_line(start_ms: u64, text: &str) -> LyricsLine {
        LyricsLine {
            start_ms,
            text: text.into(),
            words: Vec::new(),
        }
    }

    fn word_line(start_ms: u64, text: &str) -> LyricsLine {
        let len = text.chars().count();
        LyricsLine {
            start_ms,
            text: text.into(),
            words: if len == 0 {
                Vec::new()
            } else {
                vec![LyricWord {
                    start_char: 0,
                    end_char: len,
                    start_ms,
                    end_ms: start_ms + 400,
                }]
            },
        }
    }

    #[test]
    fn differently_split_and_punctuated_lines_agree() {
        let first = Lyrics::Synced(vec![
            plain_line(1_000, "Walking down the quiet street tonight"),
            plain_line(4_000, "Lanterns glow along the rain"),
            plain_line(7_000, "Don't look back, the morning comes"),
            plain_line(10_000, "İstanbul'da rüzgar eser"),
            plain_line(13_000, "Hold the melody inside"),
        ]);
        let sibling = vec![
            word_line(1_100, "Walking down the"),
            word_line(2_500, "quiet street tonight!"),
            word_line(4_300, "Lanterns glow along the rain."),
            word_line(7_200, "Dont look back the morning comes"),
            word_line(9_800, "istanbulda rüzgar eser"),
            word_line(13_400, "Hold the melody inside"),
        ];
        assert!(agrees(&first, &sibling));
    }

    #[test]
    fn japanese_without_spaces_agrees_on_characters() {
        let first = Lyrics::Synced(vec![
            plain_line(1_000, "静かな夜に星が降る"),
            plain_line(4_000, "風の音が遠く響く"),
            plain_line(7_000, "君の声を探していた"),
            plain_line(10_000, "朝が来るまで歩こう"),
        ]);
        let sibling = vec![
            word_line(1_200, "静かな夜に、星が降る。"),
            word_line(4_100, "風の音が遠く響く"),
            word_line(7_300, "君の声を 探していた"),
            word_line(10_000, "朝が来るまで"),
            word_line(11_500, "歩こう"),
        ];
        assert!(agrees(&first, &sibling));
    }

    #[test]
    fn rejects_different_song_and_three_second_shift() {
        let first = Lyrics::Synced(vec![
            plain_line(1_000, "Silver river meets the bay"),
            plain_line(4_000, "Paper boats drift far away"),
            plain_line(7_000, "Shadows stretch across the pier"),
            plain_line(10_000, "Calling out so you can hear"),
        ]);
        let other_song = vec![
            word_line(1_000, "Thunder rolls across the plain"),
            word_line(4_000, "Heavy clouds bring summer rain"),
            word_line(7_000, "Footsteps echo down the hall"),
            word_line(10_000, "Nothing left here after all"),
        ];
        assert!(!agrees(&first, &other_song));

        let shifted = vec![
            word_line(4_000, "Silver river meets the bay"),
            word_line(7_000, "Paper boats drift far away"),
            word_line(10_000, "Shadows stretch across the pier"),
            word_line(13_000, "Calling out so you can hear"),
        ];
        assert!(!agrees(&first, &shifted));
    }

    #[test]
    fn median_time_handles_outliers_and_requires_three_unique_lines() {
        let first = Lyrics::Synced(vec![
            plain_line(1_000, "Chorus line"),
            plain_line(3_000, "Unique alpha line"),
            plain_line(6_000, "Chorus line"),
            plain_line(9_000, "Unique beta line"),
            plain_line(12_000, "Unique gamma line"),
            plain_line(15_000, "Unique delta line"),
        ]);
        // 4 unique anchors with diffs [100, 400, 600, 2000] -> median 500 ms -> accepts.
        let ok = vec![
            word_line(1_000, "Chorus line"),
            word_line(3_100, "Unique alpha line"),
            word_line(6_000, "Chorus line"),
            word_line(9_400, "Unique beta line"),
            word_line(12_600, "Unique gamma line"),
            word_line(17_000, "Unique delta line"),
        ];
        assert!(agrees(&first, &ok));

        // 4 unique anchors with diffs [100, 401, 600, 2000] -> median 500.5 ms -> declines.
        let too_far = vec![
            word_line(1_000, "Chorus line"),
            word_line(3_100, "Unique alpha line"),
            word_line(6_000, "Chorus line"),
            word_line(9_401, "Unique beta line"),
            word_line(12_600, "Unique gamma line"),
            word_line(17_000, "Unique delta line"),
        ];
        assert!(!agrees(&first, &too_far));

        // Only 2 unique lines -> declines even when texts and times match.
        let two_unique = Lyrics::Synced(vec![
            plain_line(1_000, "Repeated hook"),
            plain_line(3_000, "Repeated hook"),
            plain_line(5_000, "Only one unique"),
            plain_line(7_000, "Only two unique"),
        ]);
        let two_sibling = vec![
            word_line(1_000, "Repeated hook"),
            word_line(3_000, "Repeated hook"),
            word_line(5_000, "Only one unique"),
            word_line(7_000, "Only two unique"),
        ];
        assert!(!agrees(&two_unique, &two_sibling));
    }

    #[test]
    fn requires_at_least_half_non_empty_lines_with_words() {
        let first = Lyrics::Plain("one two\nthree four\nfive six".into());
        let one_of_three = vec![
            word_line(1_000, "one two"),
            plain_line(2_000, "three four"),
            plain_line(3_000, "five six"),
            plain_line(4_000, "   "),
        ];
        assert!(!agrees(&first, &one_of_three));

        let two_of_three = vec![
            word_line(1_000, "one two"),
            word_line(2_000, "three four"),
            plain_line(3_000, "five six"),
            plain_line(4_000, "   "),
        ];
        assert!(agrees(&first, &two_of_three));
    }

    #[test]
    fn declines_more_than_3000_tokens_and_checks_85_percent_threshold() {
        let big_text: String = (0..3_001)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let big_first = Lyrics::Plain(big_text.clone());
        let big_sibling = vec![word_line(1_000, &big_text)];
        assert!(!agrees(&big_first, &big_sibling));

        let twenty: Vec<String> = (0..20).map(|i| format!("tok{i}")).collect();
        let plain_twenty = Lyrics::Plain(twenty.join(" "));
        // 17 / 20 = 85% -> agrees.
        let seventeen = vec![word_line(1_000, &twenty[..17].join(" "))];
        assert!(agrees(&plain_twenty, &seventeen));
        // 16 / 20 = 80% -> declines.
        let sixteen = vec![word_line(1_000, &twenty[..16].join(" "))];
        assert!(!agrees(&plain_twenty, &sixteen));
    }
}
