//! SponsorBlock "müzik dışı bölüm" (`music_offtopic`) atlama: gizliliği koruyan istemci ve
//! atlama kararı mantığı (https://sponsor.ajay.app).
//!
//! Sunucuya hiçbir zaman tam video kimliği gitmez: yalnız SHA-256 özetinin ilk 4 onaltılık
//! hanesi sorulur, dönen liste yerelde video kimliğine göre süzülür. Kullanıcı kimliği,
//! gönderim veya oylama yoktur.

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;

const DEFAULT_BASE: &str = "https://sponsor.ajay.app";
const ALLOWED_HOST: &str = "sponsor.ajay.app";
/// Whole request budget.
pub const TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum accepted response body.
const MAX_BODY: usize = 512 * 1024;
/// The only category ever asked for.
pub const CATEGORY: &str = "music_offtopic";
/// Number of hex characters of the hash sent to the server.
pub const PREFIX_LEN: usize = 4;

/// A segment to skip, in seconds from the start of the track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
}

/// First [`PREFIX_LEN`] hex characters of the SHA-256 of the video id.
pub fn hash_prefix(video_id: &str) -> String {
    let digest = Sha256::digest(video_id.as_bytes());
    let mut s = String::with_capacity(PREFIX_LEN);
    for b in digest.iter().take(PREFIX_LEN / 2) {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[derive(Deserialize)]
struct VideoEntry {
    #[serde(rename = "videoID")]
    video_id: String,
    #[serde(default)]
    segments: Vec<RawSegment>,
}

#[derive(Deserialize)]
struct RawSegment {
    #[serde(default)]
    category: String,
    #[serde(rename = "actionType", default)]
    action_type: Option<String>,
    #[serde(default)]
    segment: Vec<f64>,
}

/// Picks the skippable segments of `video_id` out of a prefix-search response: other videos
/// that share the prefix, other categories and non-skip actions are dropped, and so are
/// segments that are not a finite `0 <= start < end` range.
pub fn parse_segments(body: &[u8], video_id: &str) -> Result<Vec<Segment>, String> {
    let entries: Vec<VideoEntry> =
        serde_json::from_slice(body).map_err(|e| format!("geçersiz yanıt: {e}"))?;
    let mut out = Vec::new();
    for entry in entries.into_iter().filter(|e| e.video_id == video_id) {
        for raw in entry.segments {
            if raw.category != CATEGORY {
                continue;
            }
            if raw.action_type.as_deref().is_some_and(|a| a != "skip") {
                continue;
            }
            let [start, end] = raw.segment[..] else {
                continue;
            };
            if start.is_finite() && end.is_finite() && start >= 0.0 && end > start {
                out.push(Segment { start, end });
            }
        }
    }
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(out)
}

/// Where segments come from (the real server, or a fake in tests).
#[async_trait]
pub trait SegmentSource: Send + Sync {
    /// The skippable segments of the video; empty when there are none.
    async fn segments(&self, video_id: &str) -> Result<Vec<Segment>, String>;
}

pub struct SponsorBlock {
    client: reqwest::Client,
    base: Url,
    base_overridden: bool,
}

impl Default for SponsorBlock {
    fn default() -> Self {
        Self::new()
    }
}

impl SponsorBlock {
    pub fn new() -> Self {
        Self::build(Url::parse(DEFAULT_BASE).expect("static url"), false)
    }

    /// Points the client at another server. For tests only: the host and scheme lock is lifted.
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
        SponsorBlock {
            client,
            base,
            base_overridden,
        }
    }

    /// `/api/skipSegments/<hash prefix>?categories=["music_offtopic"]`; only the prefix of the
    /// hash is part of the URL.
    pub fn request_url(&self, video_id: &str) -> Result<Url, String> {
        let mut url = self
            .base
            .join(&format!("api/skipSegments/{}", hash_prefix(video_id)))
            .map_err(|e| e.to_string())?;
        if !self.base_overridden
            && (url.scheme() != "https" || url.host_str() != Some(ALLOWED_HOST))
        {
            return Err("izin verilmeyen SponsorBlock sunucusu".into());
        }
        url.query_pairs_mut()
            .append_pair("categories", &format!("[\"{CATEGORY}\"]"));
        Ok(url)
    }
}

#[async_trait]
impl SegmentSource for SponsorBlock {
    async fn segments(&self, video_id: &str) -> Result<Vec<Segment>, String> {
        let url = self.request_url(video_id)?;
        let mut resp = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        // 404: nothing submitted for any video with this prefix.
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !status.is_success() {
            return Err(format!("sunucu yanıtı: {status}"));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err("yanıt çok büyük".into());
            }
            body.extend_from_slice(&chunk);
        }
        parse_segments(&body, video_id)
    }
}

/// A segment is not skipped when less than this is left of it.
const MIN_SKIP_SECS: f64 = 1.0;
/// A segment this close to the end of the track (or past it) moves on to the next track.
const END_MARGIN_SECS: f64 = 0.5;
/// Segments reaching further than this past the duration are malformed.
const DURATION_SLACK_SECS: f64 = 5.0;
/// Manual seek targets remembered per play.
const MANUAL_MAX: usize = 32;

/// What to do at a playback position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Decision {
    Nothing,
    /// Seek to this position (milliseconds).
    SeekTo(u64),
    /// The segment runs to the end of the track: play the next one.
    NextTrack,
}

/// Per-play skip state: each segment is skipped at most once, and one the user seeked into
/// is left alone.
#[derive(Debug, Default)]
pub struct SkipTracker {
    segments: Vec<Segment>,
    /// Parallel to `segments`: already skipped (or deliberately left).
    done: Vec<bool>,
    /// Positions the user (or a restore) jumped to, in seconds.
    manual: Vec<f64>,
}

impl SkipTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets everything (a new play).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Forgets the segments but keeps the manual positions (the setting was turned off).
    pub fn clear_segments(&mut self) {
        self.segments.clear();
        self.done.clear();
    }

    pub fn has_segments(&self) -> bool {
        !self.segments.is_empty()
    }

    pub fn set_segments(&mut self, segments: Vec<Segment>) {
        let mut segments: Vec<Segment> = segments
            .into_iter()
            .filter(|s| {
                s.start.is_finite() && s.end.is_finite() && s.start >= 0.0 && s.end > s.start
            })
            .collect();
        segments.sort_by(|a, b| a.start.total_cmp(&b.start));
        self.done = vec![false; segments.len()];
        self.segments = segments;
    }

    /// The user (or a restore) positioned playback at `ms`: a segment containing it is not
    /// skipped again during this play.
    pub fn note_manual_seek(&mut self, ms: u64) {
        if self.manual.len() >= MANUAL_MAX {
            self.manual.remove(0);
        }
        self.manual.push(ms as f64 / 1000.0);
    }

    fn contains(s: &Segment, pos: f64) -> bool {
        s.start <= pos && pos < s.end
    }

    fn left_alone(&self, s: &Segment) -> bool {
        self.manual.iter().any(|&p| Self::contains(s, p))
    }

    /// Decision for playback at `ms` of a track lasting `duration_ms` (unknown duration:
    /// nothing is skipped, since malformed segments cannot be told apart).
    pub fn on_position(&mut self, ms: u64, duration_ms: Option<u64>) -> Decision {
        let Some(duration) = duration_ms.filter(|&d| d > 0).map(|d| d as f64 / 1000.0) else {
            return Decision::Nothing;
        };
        let pos = ms as f64 / 1000.0;
        let valid = |s: &Segment| s.end <= duration + DURATION_SLACK_SECS;
        let mut end: Option<f64> = None;
        for i in 0..self.segments.len() {
            let s = self.segments[i];
            if self.done[i] || !valid(&s) || !Self::contains(&s, pos) {
                continue;
            }
            self.done[i] = true;
            if !self.left_alone(&s) {
                end = Some(end.map_or(s.end, |e: f64| e.max(s.end)));
            }
        }
        let Some(mut end) = end else {
            return Decision::Nothing;
        };
        // Overlapping segments: land after the last of the chain, in one jump.
        loop {
            let mut grew = false;
            for i in 0..self.segments.len() {
                let s = self.segments[i];
                if !self.done[i]
                    && valid(&s)
                    && s.start <= end
                    && end < s.end
                    && !self.left_alone(&s)
                {
                    self.done[i] = true;
                    end = s.end;
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        if end >= duration - END_MARGIN_SECS {
            Decision::NextTrack
        } else if end - pos > MIN_SKIP_SECS {
            Decision::SeekTo((end * 1000.0).round() as u64)
        } else {
            Decision::Nothing
        }
    }
}
