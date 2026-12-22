//! "Bu cihazda devam et": playback handoff between paired devices.
//!
//! A handoff carries the queue as the sender plays it (current track first), the position and
//! whether it was playing. It is not one of the closed [`crate::wire::LanRemoteOp`]s: it has its
//! own route (`POST /v2/handoff`, a device asking the host to take over), its own live event
//! (`LiveEvent::Handoff`, the host asking a device to take over), its own size limits and its
//! own capability (`handoff_v1`, in `hello.caps` from the host and in the
//! [`CAPS_HEADER`] a device sends on `hello`), so a peer that does not know it is never offered
//! one.
//!
//! Everything a handoff names is checked here before it is stored, queued or played: a closed
//! set of providers, the id shape of each, cleaned and bounded text, a bounded track count and a
//! bounded serialized size. The receiver then rebuilds every track from its own store (a `lan`
//! id must be in its mirror, a `local` id in its own library) and drops what it cannot play.

use serde::{Deserialize, Serialize};

/// Capability name of the handoff, in `hello.caps` and in the device's [`CAPS_HEADER`].
pub const CAP_HANDOFF: &str = "handoff_v1";
/// Header a device lists its capabilities in on `hello` (comma separated, bounded).
pub const CAPS_HEADER: &str = "x-flowy-caps";
/// Most tracks one handoff carries (the current one and what comes after it).
pub const MAX_HANDOFF_TRACKS: usize = 100;
/// Largest serialized payload. It lives in the host's per-device event queue (32 KiB), so it
/// stays well under it.
pub const MAX_HANDOFF_BYTES: usize = 16 * 1024;
/// Largest `POST /v2/handoff` body (payload plus envelope).
pub const MAX_HANDOFF_BODY: usize = MAX_HANDOFF_BYTES + 1024;
pub const MAX_HANDOFF_TITLE: usize = 160;
pub const MAX_HANDOFF_ARTIST: usize = 120;
/// Positions and durations are capped at one day.
const MAX_MS: u64 = 86_400_000;

/// One track of a handoff. Provider and id name it; the text is for display until the receiver
/// has rebuilt the track from its own store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffTrack {
    pub provider: String,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// The queue and the playback state handed to another device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffPayload {
    /// In play order; `tracks[index]` is the one to continue.
    pub tracks: Vec<HandoffTrack>,
    #[serde(default)]
    pub index: u32,
    #[serde(default)]
    pub position_ms: u64,
    #[serde(default)]
    pub playing: bool,
    /// `"off"`, `"all"` or `"one"`.
    #[serde(default = "repeat_off")]
    pub repeat: String,
}

fn repeat_off() -> String {
    "off".to_string()
}

fn clean(s: &str, max: usize) -> String {
    // Control characters (tabs too) and bidi/format marks (RTL override etc.) go.
    flowy_store::safe_text(&s.replace('\t', ""), max)
        .trim()
        .to_string()
}

/// The id shape each provider may carry. Anything else (paths, URLs, other providers) is
/// refused.
pub fn handoff_ident_ok(provider: &str, id: &str) -> bool {
    match provider {
        "ytmusic" => flowy_ytmusic::is_valid_video_id(id),
        "local" => flowy_store::is_uuid_like(id),
        "lan" => flowy_store::split_lan_track_id(id).is_some(),
        _ => false,
    }
}

impl HandoffPayload {
    /// The payload as it may be stored, queued and played, or `None` when it is refused: no
    /// tracks or too many, an index outside the list, a malformed id or provider anywhere, an
    /// unknown repeat mode, or a serialized size over [`MAX_HANDOFF_BYTES`]. Text is cleaned
    /// and bounded; positions and durations are capped.
    pub fn validated(mut self) -> Option<Self> {
        if self.tracks.is_empty() || self.tracks.len() > MAX_HANDOFF_TRACKS {
            return None;
        }
        if self.index as usize >= self.tracks.len() {
            return None;
        }
        if !matches!(self.repeat.as_str(), "off" | "all" | "one") {
            return None;
        }
        for t in &mut self.tracks {
            if !handoff_ident_ok(&t.provider, &t.id) {
                return None;
            }
            t.title = clean(&t.title, MAX_HANDOFF_TITLE);
            t.artist = clean(&t.artist, MAX_HANDOFF_ARTIST);
            t.duration_ms = t.duration_ms.map(|d| d.min(MAX_MS));
        }
        self.position_ms = self.position_ms.min(MAX_MS);
        let size = serde_json::to_vec(&self).ok()?.len();
        (size <= MAX_HANDOFF_BYTES).then_some(self)
    }

    /// Strict parse of an untrusted JSON value (unknown fields anywhere are a refusal), then
    /// [`HandoffPayload::validated`].
    pub fn parse(v: &serde_json::Value) -> Option<Self> {
        serde_json::from_value::<Self>(v.clone()).ok()?.validated()
    }

    /// Builds a payload that fits: at most [`MAX_HANDOFF_TRACKS`] tracks from `index` on (the
    /// tracks before it are not carried), trimmed from the end until it is under
    /// [`MAX_HANDOFF_BYTES`]. Tracks with an id that may not travel are left out (the index
    /// follows the current track; if the current one cannot travel, `None`). The text is
    /// cleaned the same way the receiver cleans it.
    pub fn fit(
        tracks: Vec<HandoffTrack>,
        index: usize,
        position_ms: u64,
        playing: bool,
        repeat: &str,
    ) -> Option<Self> {
        let current = tracks.get(index)?;
        if !handoff_ident_ok(&current.provider, &current.id) {
            return None;
        }
        let mut kept: Vec<HandoffTrack> = tracks
            .into_iter()
            .skip(index)
            .filter(|t| handoff_ident_ok(&t.provider, &t.id))
            .take(MAX_HANDOFF_TRACKS)
            .map(|mut t| {
                t.title = clean(&t.title, MAX_HANDOFF_TITLE);
                t.artist = clean(&t.artist, MAX_HANDOFF_ARTIST);
                t.duration_ms = t.duration_ms.map(|d| d.min(MAX_MS));
                t
            })
            .collect();
        let repeat = match repeat {
            "all" | "one" => repeat.to_string(),
            _ => repeat_off(),
        };
        loop {
            let p = Self {
                tracks: kept.clone(),
                index: 0,
                position_ms: position_ms.min(MAX_MS),
                playing,
                repeat: repeat.clone(),
            };
            let size = serde_json::to_vec(&p)
                .map(|v| v.len())
                .unwrap_or(usize::MAX);
            if size <= MAX_HANDOFF_BYTES {
                return Some(p);
            }
            if kept.len() <= 1 {
                return None;
            }
            // Cut a quarter at a time: a long queue of long titles converges quickly.
            let cut = (kept.len() / 4).max(1);
            kept.truncate(kept.len() - cut);
        }
    }
}

/// `POST /v2/handoff` body as a device builds it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HandoffRequestOut {
    pub session: String,
    pub n: u64,
    pub expires_in_ms: u64,
    pub target: String,
    pub payload: HandoffPayload,
}

/// `POST /v2/handoff` body as the host reads it. As with remote commands the sender's identity
/// is never read from the body.
#[derive(Debug, Clone, PartialEq)]
pub struct HandoffRequestIn {
    pub session: String,
    pub n: u64,
    pub ttl_ms: u64,
    pub target: String,
    pub payload: HandoffPayload,
}

impl HandoffRequestIn {
    /// Strict parse: only the known envelope fields, a UUID session, a bounded target and a
    /// payload that passes [`HandoffPayload::parse`].
    pub fn parse(v: &serde_json::Value) -> Option<Self> {
        let o = v.as_object()?;
        const KNOWN: [&str; 6] = [
            "session",
            "n",
            "expires_in_ms",
            "target",
            "payload",
            "requester",
        ];
        if !o.keys().all(|k| KNOWN.contains(&k.as_str())) {
            return None;
        }
        let session = o.get("session")?.as_str()?.to_string();
        if !flowy_store::is_uuid_like(&session) {
            return None;
        }
        let ttl_ms = match o.get("expires_in_ms") {
            None | Some(serde_json::Value::Null) => crate::wire::DEFAULT_COMMAND_TTL_MS,
            Some(v) => v.as_u64()?.clamp(1, crate::wire::MAX_COMMAND_TTL_MS),
        };
        let target = o.get("target")?.as_str()?.to_string();
        if target.is_empty() || target.len() > 64 {
            return None;
        }
        Some(Self {
            session,
            n: o.get("n")?.as_u64()?,
            ttl_ms,
            target,
            payload: HandoffPayload::parse(o.get("payload")?)?,
        })
    }
}

/// `POST /v2/handoff/result`: what a device did with a handoff the host sent it, bound to the
/// handoff's session and number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffResult {
    pub session: String,
    pub n: u64,
    pub outcome: crate::wire::CmdOutcome,
}

impl HandoffResult {
    /// Only the answers a device can give: taken, nothing playable, refused.
    pub fn valid(&self) -> bool {
        flowy_store::is_uuid_like(&self.session)
            && matches!(
                self.outcome,
                crate::wire::CmdOutcome::Applied
                    | crate::wire::CmdOutcome::Unplayable
                    | crate::wire::CmdOutcome::Denied
            )
    }
}

/// Body limit of the result post.
pub const MAX_HANDOFF_RESULT_BODY: usize = 1024;

/// Whether a capability list (the [`CAPS_HEADER`] value) names the handoff.
pub fn caps_have_handoff(header: &str) -> bool {
    header.len() <= 256 && header.split(',').any(|c| c.trim() == CAP_HANDOFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "11111111-1111-4111-8111-111111111111";
    const B: &str = "22222222-2222-4222-8222-222222222222";

    fn yt(id: &str) -> HandoffTrack {
        HandoffTrack {
            provider: "ytmusic".into(),
            id: id.into(),
            title: "Şarkı".into(),
            artist: "Sanatçı".into(),
            duration_ms: Some(180_000),
        }
    }

    fn payload(tracks: Vec<HandoffTrack>, index: u32) -> HandoffPayload {
        HandoffPayload {
            tracks,
            index,
            position_ms: 42_000,
            playing: true,
            repeat: "all".into(),
        }
    }

    #[test]
    fn a_good_payload_survives_validation_unchanged() {
        let p = payload(vec![yt("ytvideo0001"), yt("ytvideo0002")], 1);
        assert_eq!(p.clone().validated(), Some(p));
        let local = HandoffTrack {
            provider: "local".into(),
            id: A.into(),
            ..yt("x")
        };
        let lan = HandoffTrack {
            provider: "lan".into(),
            id: format!("{A}_{B}"),
            ..yt("x")
        };
        assert!(payload(vec![local, lan], 0).validated().is_some());
    }

    #[test]
    fn malformed_payloads_are_refused() {
        let bad_id = |provider: &str, id: &str| HandoffTrack {
            provider: provider.into(),
            id: id.into(),
            ..yt("x")
        };
        assert!(payload(vec![], 0).validated().is_none());
        assert!(payload(vec![yt("ytvideo0001")], 1).validated().is_none());
        for t in [
            bad_id("ytmusic", "../../etc"),
            bad_id("ytmusic", "https://x.y"),
            bad_id("local", "C:\\music\\a.mp3"),
            bad_id("lan", A),
            bad_id("lan", &format!("{A}_../x")),
            bad_id("spotify", "4uLU6hMCjMI75M1A2tKUQC"),
            bad_id("", ""),
        ] {
            assert!(
                payload(vec![yt("ytvideo0001"), t.clone()], 0)
                    .validated()
                    .is_none(),
                "{t:?}"
            );
        }
        let mut p = payload(vec![yt("ytvideo0001")], 0);
        p.repeat = "sometimes".into();
        assert!(p.validated().is_none());
        let many = (0..=MAX_HANDOFF_TRACKS)
            .map(|_| yt("ytvideo0001"))
            .collect();
        assert!(payload(many, 0).validated().is_none());
    }

    #[test]
    fn text_is_cleaned_and_numbers_capped() {
        let mut t = yt("ytvideo0001");
        t.title = format!("  a\u{0007}b{}", "x".repeat(500));
        t.duration_ms = Some(u64::MAX);
        let mut p = payload(vec![t], 0);
        p.position_ms = u64::MAX;
        let v = p.validated().unwrap();
        assert!(v.tracks[0].title.starts_with("ab"));
        assert_eq!(v.tracks[0].title.chars().count(), MAX_HANDOFF_TITLE - 2);
        assert_eq!(v.tracks[0].duration_ms, Some(MAX_MS));
        assert_eq!(v.position_ms, MAX_MS);
        // Bidi overrides and other format marks are stripped too.
        let mut t = yt("ytvideo0001");
        t.title = "a\u{202E}b\u{2066}c\u{200B}d\te".into();
        let v = payload(vec![t], 0).validated().unwrap();
        assert_eq!(v.tracks[0].title, "abcde");
    }

    #[test]
    fn unknown_fields_are_refused_in_the_payload_and_its_tracks() {
        let ok = serde_json::json!({
            "tracks": [{"provider": "ytmusic", "id": "ytvideo0001", "title": "t"}],
            "index": 0, "position_ms": 5, "playing": true, "repeat": "off"
        });
        assert!(HandoffPayload::parse(&ok).is_some());
        let mut extra = ok.clone();
        extra["admin"] = serde_json::json!(true);
        assert!(HandoffPayload::parse(&extra).is_none());
        let mut extra_track = ok.clone();
        extra_track["tracks"][0]["url"] = serde_json::json!("file:///x");
        assert!(HandoffPayload::parse(&extra_track).is_none());
    }

    #[test]
    fn fit_starts_at_the_current_track_and_stays_under_the_size_limit() {
        let mut tracks: Vec<HandoffTrack> = (0..300)
            .map(|i| {
                let mut t = yt("ytvideo0001");
                t.title = format!("{i:03}{}", "ş".repeat(150));
                t
            })
            .collect();
        tracks[3].provider = "spotify".into();
        let p = HandoffPayload::fit(tracks, 2, 9_000, true, "one").unwrap();
        assert_eq!(p.index, 0);
        assert!(p.tracks[0].title.starts_with("002"));
        // The track that may not travel was left out, the order kept.
        assert!(p.tracks[1].title.starts_with("004"));
        assert!(p.tracks.len() < MAX_HANDOFF_TRACKS);
        assert!(serde_json::to_vec(&p).unwrap().len() <= MAX_HANDOFF_BYTES);
        assert_eq!(p.clone().validated(), Some(p));
    }

    #[test]
    fn fit_refuses_a_current_track_that_cannot_travel() {
        let mut t = yt("ytvideo0001");
        t.provider = "spotify".into();
        assert!(HandoffPayload::fit(vec![t, yt("ytvideo0002")], 0, 0, true, "off").is_none());
        assert!(HandoffPayload::fit(vec![yt("ytvideo0002")], 3, 0, true, "off").is_none());
    }

    #[test]
    fn the_envelope_is_strict() {
        let payload = serde_json::json!({
            "tracks": [{"provider": "ytmusic", "id": "ytvideo0001", "title": "t"}],
            "index": 0
        });
        let ok = serde_json::json!({
            "session": A, "n": 1, "target": "host", "payload": payload,
            "requester": "spoofed"
        });
        let r = HandoffRequestIn::parse(&ok).unwrap();
        assert_eq!(r.ttl_ms, crate::wire::DEFAULT_COMMAND_TTL_MS);
        let mut extra = ok.clone();
        extra["op"] = serde_json::json!({"kind": "next"});
        assert!(HandoffRequestIn::parse(&extra).is_none());
        let mut bad_session = ok.clone();
        bad_session["session"] = serde_json::json!("x");
        assert!(HandoffRequestIn::parse(&bad_session).is_none());
        let mut no_payload = ok;
        no_payload.as_object_mut().unwrap().remove("payload");
        assert!(HandoffRequestIn::parse(&no_payload).is_none());
    }

    #[test]
    fn caps_header_is_read_strictly() {
        assert!(caps_have_handoff("handoff_v1"));
        assert!(caps_have_handoff("x, handoff_v1"));
        assert!(!caps_have_handoff("handoff_v10"));
        assert!(!caps_have_handoff(&format!(
            "{},handoff_v1",
            "a".repeat(300)
        )));
    }
}
