//! Wire types and limits shared by the host and the receiver. JSON over HTTPS.
//!
//! Routes (all but pairing need `Authorization: Bearer <device token>`):
//! - `POST /v1/pair` body [`PairRequest`] -> [`PairResponse`]
//! - `GET /v1/catalog?since=<rev>&cursor=<c>&limit=<n<=200>` -> [`CatalogPage`]
//! - `GET|HEAD /v1/tracks/{id}/audio` (single byte range, `ETag` = media revision)
//! - `GET /v1/tracks/{id}/cover`
//!
//! Ids are opaque UUIDs; a path never travels on the wire.

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

pub use crate::handoff::{
    CAP_HANDOFF, CAPS_HEADER, HandoffPayload, HandoffRequestIn, HandoffRequestOut, HandoffResult,
    HandoffTrack, MAX_HANDOFF_BODY, MAX_HANDOFF_BYTES, MAX_HANDOFF_RESULT_BODY, MAX_HANDOFF_TRACKS,
};
pub use flowy_store::LanEntry;

pub const MAX_PAGE: usize = 200;
pub const DEFAULT_PAGE: usize = 100;
/// Listener limits.
pub const MAX_CONNECTIONS: usize = 16;
/// Of those, at most this many from one address: one peer cannot take the whole pool, and a
/// phone's burst (long poll, two streams, parallel covers) still fits.
pub const MAX_CONNECTIONS_PER_IP: usize = 12;
pub const MAX_STREAMS: usize = 4;
pub const MAX_STREAMS_PER_DEVICE: usize = 2;
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_PAIR_BODY: usize = 4 * 1024;
/// Largest catalog page body (host trims pages to fit; receiver refuses more).
pub const MAX_CATALOG_BYTES: usize = 256 * 1024;
/// Largest cover thumbnail the host serves.
pub const MAX_COVER_BYTES: u64 = 2 * 1024 * 1024;
/// Pairing code: eight digits, valid two minutes, five wrong guesses.
pub const CODE_DIGITS: usize = 8;
pub const MAX_WRONG_CODES: u32 = 5;
pub const PAIR_WINDOW_SECS: u64 = 120;
/// Pairing requests one IP may send per minute (right or wrong).
pub const PAIR_RATE_PER_MIN: usize = 10;

pub const PAIR_PREFIX: &str = "flowy-pair:v1:";

#[derive(Clone, Serialize, Deserialize)]
pub struct PairRequest {
    pub code: String,
    pub label: String,
    /// The phone identity (a UUID the phone keeps); an active device with the same identity
    /// makes the host answer 409 `client_id_in_use`. Old phones send none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PairResponse {
    pub host_id: String,
    pub host_label: String,
    pub device_id: String,
    /// The raw device token; the host keeps only its SHA-256.
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
    /// Set with `stale_cursor`: the catalog revision now current.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
}

/// One row of a catalog page. Tracks come first (ordered by id), then every playlist (header,
/// then its entries) and last the likes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "row", rename_all = "snake_case")]
pub enum CatalogRow {
    Track {
        id: String,
        title: String,
        artists: Vec<String>,
        album: Option<String>,
        duration_ms: Option<u64>,
        container: String,
        size: u64,
        /// Media revision (the ETag of the audio).
        rev: String,
        cover: bool,
    },
    Playlist {
        id: String,
        name: String,
        count: u32,
        /// Account scope only: when the list last changed on the host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_at: Option<i64>,
    },
    PlaylistEntry {
        playlist: String,
        pos: u32,
        entry: LanEntry,
        /// Account scope only: the entry's stable id (what a remove op names).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uid: Option<String>,
    },
    Like {
        pos: u32,
        entry: LanEntry,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogPage {
    pub host_id: String,
    pub revision: i64,
    /// `since` equalled the current revision: nothing changed, `rows` is empty.
    #[serde(default)]
    pub unchanged: bool,
    pub rows: Vec<CatalogRow>,
    /// Cursor of the next page; `None` after the last one.
    pub next: Option<String>,
    /// Account scope only: the host's library generation (changes when the host's account
    /// state was reset, e.g. restored from a backup).
    #[serde(default, rename = "gen", skip_serializing_if = "Option::is_none")]
    pub library_gen: Option<String>,
    /// Account scope only: the highest op sequence of this phone the host has applied, read
    /// before the rows of this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_applied_seq: Option<i64>,
    /// Account scope only: the host cut the list of playlists at its limit.
    #[serde(default)]
    pub truncated: bool,
    /// Account scope only: what the next incremental refresh sends back as `inc` (the host's
    /// clock when this page was made and the publish revision it was made under).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan: Option<String>,
}

/// A parsed `flowy-pair:v1:<ip>:<port>:<host_id>:<fingerprint>:<code>` string.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingString {
    pub address: Ipv4Addr,
    pub port: u16,
    pub host_id: String,
    pub fingerprint: String,
    pub code: String,
}

impl std::fmt::Debug for PairRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairRequest")
            .field("code", &"<gizli>")
            .field("label", &self.label)
            .finish()
    }
}

impl std::fmt::Debug for PairResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairResponse")
            .field("host_id", &self.host_id)
            .field("device_id", &self.device_id)
            .field("token", &"<gizli>")
            .finish()
    }
}

impl std::fmt::Debug for PairingString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingString")
            .field("address", &self.address)
            .field("port", &self.port)
            .field("host_id", &self.host_id)
            .field("code", &"<gizli>")
            .finish()
    }
}

impl PairingString {
    pub fn format(&self) -> String {
        format!(
            "{PAIR_PREFIX}{}:{}:{}:{}:{}",
            self.address, self.port, self.host_id, self.fingerprint, self.code
        )
    }

    pub fn parse(s: &str) -> Option<Self> {
        let rest = s.trim().strip_prefix(PAIR_PREFIX)?;
        let mut it = rest.split(':');
        let address: Ipv4Addr = it.next()?.parse().ok()?;
        let port: u16 = it.next()?.parse().ok()?;
        let host_id = it.next()?.to_string();
        let fingerprint = it.next()?.to_string();
        let code = it.next()?.to_string();
        if it.next().is_some() || port == 0 {
            return None;
        }
        let fp_ok = fingerprint.len() == 43
            && fingerprint
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        let code_ok = code.len() == CODE_DIGITS && code.bytes().all(|b| b.is_ascii_digit());
        (flowy_store::is_uuid_like(&host_id) && fp_ok && code_ok).then_some(Self {
            address,
            port,
            host_id,
            fingerprint,
            code,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// v2 (S1): live events, presence and basic remote control. Nothing here writes to a library.

pub const PROTO_V2: u32 = 2;
/// Largest `POST /v2/presence` body.
pub const MAX_PRESENCE_BYTES: usize = 32 * 1024;
/// Largest `POST /v2/remote` body.
pub const MAX_REMOTE_BODY: usize = 16 * 1024;
/// Largest `GET /v2/events` response, and its event count.
pub const MAX_EVENTS_BYTES: usize = 256 * 1024;
pub const MAX_EVENTS_PER_POLL: usize = 64;
/// Commands waiting for one target device.
pub const MAX_QUEUED_COMMANDS_PER_TARGET: usize = 32;
/// Long polls open at the same time over all devices (the rest of the 16 connections stay free
/// for media and catalog requests).
pub const MAX_LONG_POLLS: usize = 4;
pub const MAX_WAIT_SECS: u64 = 20;
/// A command is dead this long after the host accepted it.
pub const MAX_COMMAND_TTL_MS: u64 = 10_000;
pub const DEFAULT_COMMAND_TTL_MS: u64 = 5_000;
/// UDP announcement: never more than this many bytes.
pub const MAX_UDP_ANNOUNCE: usize = 512;
/// UDP port of the announcement (directed broadcast on the shared interface's subnet).
pub const UDP_ANNOUNCE_PORT: u16 = 47_615;
/// `target` of a command for the host itself.
pub const TARGET_HOST: &str = "host";
/// Device name used in events for the host.
pub const FROM_HOST: &str = "host";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloPerms {
    /// This device may use presence and remote control.
    pub control: bool,
    /// The device may edit the shared account (`POST /v2/library/ops`).
    pub edits: bool,
    /// The device's permission epoch on this host: it moves whenever the host changes or
    /// revokes the device's control permission. Commands carry the epoch they were queued under.
    #[serde(default)]
    pub epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloLimits {
    pub max_presence_bytes: usize,
    pub max_remote_body: usize,
    pub max_events_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloResponse {
    pub proto: u32,
    pub host_id: String,
    pub catalog_revision: i64,
    pub perms: HelloPerms,
    pub caps: Vec<String>,
    pub server_now_ms: u64,
    pub limits: HelloLimits,
    /// Only for devices that may edit: the account change counter and the library generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_revision: Option<i64>,
    #[serde(
        default,
        rename = "library_gen",
        skip_serializing_if = "Option::is_none"
    )]
    pub library_gen: Option<String>,
    /// `conflict` / `mismatch` when this phone's identity could not be bound to this device
    /// (another active device holds it, or the device is bound to a different one). Everything
    /// but the account edits keeps working.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_state: Option<String>,
}

/// What a device is playing. A `private` report carries nothing else about the track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresenceReport {
    #[serde(default)]
    pub private: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<PresenceTrack>,
    #[serde(default)]
    pub position_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub playing: bool,
    /// Playback generation: changes whenever another track starts.
    #[serde(default, rename = "gen")]
    pub playback_gen: u64,
    /// Volume in whole percent as the sender's own scale (0..=200: a phone may boost above 100).
    #[serde(default)]
    pub volume_pct: u32,
    #[serde(default)]
    pub shuffle: bool,
    /// `"off"`, `"all"` or `"one"`.
    #[serde(default = "repeat_off")]
    pub repeat: String,
    /// The sender lets other devices drive its playback.
    #[serde(default)]
    pub accepting_control: bool,
    #[serde(default)]
    pub sent_at_ms: u64,
}

fn repeat_off() -> String {
    "off".to_string()
}

/// A track as presence names it: provider and id only decide the cover (derived locally by the
/// reader), the text is for display. No URL ever travels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresenceTrack {
    pub provider: String,
    pub id: String,
    pub title: String,
    pub artist: String,
}

/// Highest volume a remote command may set; presence may report up to the phone's boost.
pub const MAX_REMOTE_VOLUME_PCT: u64 = 100;
pub const MAX_PRESENCE_VOLUME_PCT: u32 = 200;
pub const MAX_PRESENCE_TITLE: usize = 512;
pub const MAX_PRESENCE_ARTIST: usize = 256;

fn clean_text(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

fn ident_ok(provider: &str, id: &str) -> bool {
    match provider {
        "ytmusic" => flowy_ytmusic::is_valid_video_id(id),
        "local" => flowy_store::is_uuid_like(id),
        // `lan:<host>:<track>` style ids of a mirrored track.
        "lan" => {
            id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
        }
        _ => false,
    }
}

impl PresenceReport {
    /// A report that says nothing but "private".
    pub fn private_only(accepting_control: bool) -> Self {
        Self {
            private: true,
            track: None,
            position_ms: 0,
            duration_ms: None,
            playing: false,
            playback_gen: 0,
            volume_pct: 0,
            shuffle: false,
            repeat: repeat_off(),
            accepting_control,
            sent_at_ms: 0,
        }
    }

    /// The report as the host may store and relay it. A private report is stripped to
    /// `{private: true}`; text is cleaned and bounded; an unknown provider or a malformed id
    /// drops the track. `None` is never returned for a well-formed body: a bad track only
    /// loses the track.
    pub fn sanitized(mut self) -> Self {
        if self.private {
            return Self::private_only(self.accepting_control);
        }
        self.track = self.track.take().and_then(|t| {
            ident_ok(&t.provider, &t.id).then(|| PresenceTrack {
                title: clean_text(&t.title, MAX_PRESENCE_TITLE),
                artist: clean_text(&t.artist, MAX_PRESENCE_ARTIST),
                provider: t.provider,
                id: t.id,
            })
        });
        if let Some(d) = self.duration_ms {
            self.duration_ms = Some(d.min(86_400_000));
        }
        self.position_ms = self.position_ms.min(86_400_000);
        self.volume_pct = self.volume_pct.min(MAX_PRESENCE_VOLUME_PCT);
        if !matches!(self.repeat.as_str(), "off" | "all" | "one") {
            self.repeat = repeat_off();
        }
        self
    }
}

/// Playback commands a paired device may send. A closed set: nothing here can queue, play a
/// chosen track or touch a library.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LanRemoteOp {
    Play,
    Pause,
    TogglePlay,
    Next,
    Prev,
    Seek {
        ms: u64,
    },
    /// Whole percent, 0..=100: a remote device can never raise the volume above 100%.
    SetVolume {
        percent: u8,
    },
    SetShuffle {
        on: bool,
    },
    SetRepeat {
        mode: RepeatWire,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatWire {
    Off,
    All,
    One,
}

impl LanRemoteOp {
    /// Strict parse: the object must hold exactly the fields of its kind. Unknown kinds,
    /// unknown or missing fields and out-of-range values are refused.
    pub fn parse(v: &serde_json::Value) -> Option<Self> {
        let o = v.as_object()?;
        let kind = o.get("kind")?.as_str()?;
        let only = |extra: &[&str]| {
            o.keys().all(|k| k == "kind" || extra.contains(&k.as_str()))
                && extra.iter().all(|e| o.contains_key(*e))
        };
        Some(match kind {
            "play" if only(&[]) => Self::Play,
            "pause" if only(&[]) => Self::Pause,
            "toggle_play" if only(&[]) => Self::TogglePlay,
            "next" if only(&[]) => Self::Next,
            "prev" if only(&[]) => Self::Prev,
            "seek" if only(&["ms"]) => Self::Seek {
                ms: o.get("ms")?.as_u64().filter(|m| *m <= 86_400_000)?,
            },
            "set_volume" if only(&["percent"]) => Self::SetVolume {
                percent: u8::try_from(
                    o.get("percent")?
                        .as_u64()
                        .filter(|p| *p <= MAX_REMOTE_VOLUME_PCT)?,
                )
                .ok()?,
            },
            "set_shuffle" if only(&["on"]) => Self::SetShuffle {
                on: o.get("on")?.as_bool()?,
            },
            "set_repeat" if only(&["mode"]) => Self::SetRepeat {
                mode: match o.get("mode")?.as_str()? {
                    "off" => RepeatWire::Off,
                    "all" => RepeatWire::All,
                    "one" => RepeatWire::One,
                    _ => return None,
                },
            },
            _ => return None,
        })
    }
}

/// `POST /v2/remote` body as a client builds it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RemoteRequestOut {
    pub session: String,
    pub n: u64,
    pub expires_in_ms: u64,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_gen: Option<u64>,
    pub op: LanRemoteOp,
}

/// `POST /v2/remote` body as the host reads it. The sender's identity is never read from it:
/// a `requester` field is accepted and discarded; the host stamps the authenticated device.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteRequestIn {
    pub session: String,
    pub n: u64,
    pub ttl_ms: u64,
    pub target: String,
    pub expect_gen: Option<u64>,
    pub op: LanRemoteOp,
}

impl RemoteRequestIn {
    /// Strict parse of the envelope (any field other than the known ones is a refusal).
    pub fn parse(v: &serde_json::Value) -> Option<Self> {
        let o = v.as_object()?;
        const KNOWN: [&str; 7] = [
            "session",
            "n",
            "expires_in_ms",
            "target",
            "expect_gen",
            "op",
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
            None | Some(serde_json::Value::Null) => DEFAULT_COMMAND_TTL_MS,
            Some(v) => v.as_u64()?.clamp(1, MAX_COMMAND_TTL_MS),
        };
        let expect_gen = match o.get("expect_gen") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(v.as_u64()?),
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
            expect_gen,
            op: LanRemoteOp::parse(o.get("op")?)?,
        })
    }
}

/// How a command ended at its execution point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CmdOutcome {
    Applied,
    /// The playing track is not the one the sender saw, or an older `n` arrived late.
    Stale,
    /// The deadline passed before the command could run.
    Expired,
    /// Permission was gone, the target does not accept control, or a guest lock applies.
    Denied,
    TargetOffline,
    /// A handoff arrived and was allowed, but the player found nothing playable in it (every
    /// track blocked or hidden): nothing started, the sender keeps playing.
    Unplayable,
    /// A handoff passed its last check and was being applied, but no result came in time: it
    /// may or may not have been taken. Never a reason for the sender to stop playing. Only a
    /// handoff's answer carries it (ordinary commands are decided in one step).
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteReply {
    pub outcome: CmdOutcome,
    #[serde(default, rename = "gen", skip_serializing_if = "Option::is_none")]
    pub playback_gen: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LiveEvent {
    /// The host's catalog changed: refresh the mirror.
    CatalogHint {
        revision: i64,
        /// Only sent to devices that may edit: the account change counter.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_revision: Option<i64>,
    },
    /// What the host (`from == "host"`) is playing.
    Player {
        from: String,
        presence: PresenceReport,
    },
    /// The host asks this device to run a command. `ttl_ms` is what was left of the deadline
    /// when the event was written; the receiver counts it from the moment it arrives.
    Command {
        session: String,
        n: u64,
        ttl_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expect_gen: Option<u64>,
        /// The host's permission epoch for this device when the command was queued: the
        /// receiver runs it only while that is still the epoch it last heard of.
        #[serde(default)]
        perm_epoch: u64,
        op: LanRemoteOp,
    },
    /// The host asks this device to continue its playback ("Bu cihazda devam et"). Queued,
    /// expired, epoch-checked and permission-filtered exactly like `Command`; only sent to a
    /// device that announced [`crate::handoff::CAP_HANDOFF`] on `hello`.
    Handoff {
        session: String,
        n: u64,
        ttl_ms: u64,
        #[serde(default)]
        perm_epoch: u64,
        payload: HandoffPayload,
    },
    Keepalive,
}

/// [`EventsResponse`] as read off the wire: events are kept as raw values so one event kind this
/// build does not know (a newer host) drops only that event, not the whole answer.
#[derive(Debug, Clone, Deserialize)]
pub struct EventsResponseRaw {
    pub seq: u64,
    #[serde(default)]
    pub resync: bool,
    pub events: Vec<serde_json::Value>,
    #[serde(default)]
    pub perm_epoch: u64,
    #[serde(default)]
    pub control: bool,
    #[serde(default)]
    pub edits: bool,
    #[serde(default)]
    pub sync_seq: Option<i64>,
    #[serde(default)]
    pub sync_events_seq: Option<i64>,
}

impl EventsResponseRaw {
    /// The known events in order; an unknown or malformed one is skipped.
    pub fn into_known(self) -> EventsResponse {
        EventsResponse {
            seq: self.seq,
            resync: self.resync,
            events: self
                .events
                .into_iter()
                .filter_map(|v| serde_json::from_value::<LiveEvent>(v).ok())
                .collect(),
            perm_epoch: self.perm_epoch,
            control: self.control,
            edits: self.edits,
            sync_seq: self.sync_seq,
            sync_events_seq: self.sync_events_seq,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventsResponse {
    /// Pass this as `since` next time.
    pub seq: u64,
    /// `since` was older than what the host still holds (or newer than it knows): the events
    /// are a fresh snapshot, not a continuation.
    #[serde(default)]
    pub resync: bool,
    pub events: Vec<LiveEvent>,
    /// The device's permission epoch on the host at the time of this answer.
    #[serde(default)]
    pub perm_epoch: u64,
    /// Whether the device may drive playback right now (the receiver's cached permission).
    #[serde(default)]
    pub control: bool,
    /// Whether the device may edit the shared account right now.
    #[serde(default)]
    pub edits: bool,
    /// How far the host's synced records go ([`CAP_SYNC_RECORDS`]); absent without the permission
    /// and on older hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_seq: Option<i64>,
    /// The same for its listening history; absent unless this device may share it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_events_seq: Option<i64>,
}

// ---------------------------------------------------------------------------------------------
// Shared account ("ortak hesap"): `POST /v2/library/ops`.

pub use flowy_store::{
    Anchor, LibraryOp, MAX_ITEMS_PER_OP, MAX_OPS_BODY, MAX_OPS_PER_BATCH, MAX_PACK_BYTES,
    MAX_SINGLE_OP_BYTES, OpEntryAdd, OpResult, OpStatus, OpTrack, OpTrackKey, RawOp,
};

/// Capability name of the account ops in `hello.caps`.
pub const CAP_LIBRARY_OPS: &str = "library_ops_v1";
/// Slice 2: playlist create / rename / delete, entry move, entries at an anchor.
pub const CAP_LIBRARY_PLAYLISTS: &str = "library_playlists_v1";
/// Slice 3: `likes_import`.
pub const CAP_LIBRARY_LIKES_IMPORT: &str = "library_likes_import_v1";
/// Record sync (`POST /v2/sync`): likes and listening events, later more kinds. See `flowy_store`'s `sync`.
pub const CAP_SYNC_RECORDS: &str = "sync_records_v1";
pub use flowy_store::{
    MAX_SYNC_BODY, MAX_SYNC_EVENTS, MAX_SYNC_RECORDS, SyncRequest, SyncResponse,
};
/// Header a phone sends its identity in on `hello`.
pub const CLIENT_ID_HEADER: &str = "x-flowy-client-id";
/// Playlists one account catalog holds at most.
pub const MAX_ACCOUNT_PLAYLISTS: usize = 10_000;

/// `POST /v2/library/ops` body as a phone builds it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpsRequestBody {
    pub client_id: String,
    /// Highest `host_seq` the phone has seen answered; the host forgets log rows up to it.
    #[serde(default)]
    pub acked_through: i64,
    pub ops: Vec<RawOp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpsResponseBody {
    pub results: Vec<OpResult>,
    pub device_applied_seq: i64,
    #[serde(rename = "gen")]
    pub library_gen: String,
    pub account_revision: i64,
}

/// The UDP announcement a host broadcasts: who it is and where its server listens. It is only a
/// hint; the receiver verifies the candidate over pinned TLS before it believes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Announce {
    pub v: u32,
    pub host_id: String,
    pub port: u16,
}

/// Content type of a served audio file by container.
pub fn audio_mime(container: &str) -> &'static str {
    match container {
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

/// True for the address ranges a host may bind: 10/8, 172.16/12, 192.168/16, 169.254/16.
pub fn is_private_lan_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 169 && o[1] == 254)
}

/// Cleans a device or host label: no control characters, bounded, never empty.
pub fn clean_label(label: &str, fallback: &str) -> String {
    let s: String = label
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(48)
        .collect();
    if s.is_empty() {
        fallback.to_string()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_hides_secrets() {
        let r = PairResponse {
            host_id: "h".into(),
            host_label: "x".into(),
            device_id: "d".into(),
            token: "SECRET-TOKEN".into(),
        };
        let q = PairRequest {
            code: "12345678".into(),
            label: "T".into(),
            client_id: None,
        };
        let text = format!("{r:?} {q:?}");
        assert!(!text.contains("SECRET-TOKEN") && !text.contains("12345678"));
    }

    #[test]
    fn pairing_string_round_trips() {
        let p = PairingString {
            address: Ipv4Addr::new(192, 168, 1, 20),
            port: 5000,
            host_id: "11111111-1111-4111-8111-111111111111".into(),
            fingerprint: "A".repeat(43),
            code: "12345678".into(),
        };
        assert_eq!(PairingString::parse(&p.format()), Some(p));
    }

    #[test]
    fn malformed_pairing_strings_are_rejected() {
        for bad in [
            "",
            "flowy-pair:v1:",
            "flowy-pair:v2:1.2.3.4:5:x:y:z",
            "flowy-pair:v1:1.2.3.4:0:11111111-1111-4111-8111-111111111111:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA:12345678",
            "flowy-pair:v1:1.2.3.4:5:11111111-1111-4111-8111-111111111111:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA:1234567",
            "flowy-pair:v1:1.2.3.4:5:11111111-1111-4111-8111-111111111111:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA:12345678:x",
        ] {
            assert!(PairingString::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn an_unknown_event_kind_drops_only_itself() {
        let body = serde_json::json!({
            "seq": 7,
            "events": [
                {"kind": "keepalive"},
                {"kind": "teleport", "x": 1},
                {"kind": "catalog_hint", "revision": 3}
            ],
            "perm_epoch": 2,
            "control": true
        });
        let raw: EventsResponseRaw = serde_json::from_value(body).unwrap();
        let r = raw.into_known();
        assert_eq!(r.seq, 7);
        assert_eq!(r.events.len(), 2);
        assert!(r.control && !r.edits && !r.resync);
        assert_eq!(r.perm_epoch, 2);
    }

    #[test]
    fn only_private_ranges_are_lan() {
        for ok in [
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.1",
            "192.168.1.1",
            "169.254.1.1",
        ] {
            assert!(is_private_lan_ipv4(ok.parse().unwrap()), "{ok}");
        }
        for bad in [
            "8.8.8.8",
            "172.32.0.1",
            "172.15.0.1",
            "192.169.0.1",
            "127.0.0.1",
            "0.0.0.0",
            "100.64.0.1",
        ] {
            assert!(!is_private_lan_ipv4(bad.parse().unwrap()), "{bad}");
        }
    }
}
