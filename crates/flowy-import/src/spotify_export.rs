//! Parser for the personal data export that Spotify emails on request
//! (Account > Privacy > "Download your data").
//!
//! Pure parsing: no network access and no store writes. The result ([`SpotifyExport`])
//! is handed to the UI/store layers, which write the listens into `listen_events` and
//! resolve playlists/liked tracks to YouTube Music with the existing matcher (see
//! [`SpotifyExport::playlists_for_matching`] / [`SpotifyExport::liked_for_matching`]).
//!
//! Supported files (matched by basename only, case-insensitive; everything else in
//! the archive is never opened):
//! - extended streaming history: `Streaming_History_Audio_*.json`, `endsong_*.json`
//! - account data streaming history: `StreamingHistory_music_*.json`,
//!   `StreamingHistory<N>.json` (minute resolution, no track URI)
//! - `YourLibrary.json`
//! - `Playlist1.json`, `Playlists*.json`, ...
//!
//! # Privacy
//! The raw structs below only declare the fields Flowy needs. Spotify's `ip_addr*`,
//! `conn_country`, `platform`, `user_agent_decrypted`, `username` and friends are never
//! declared, so serde skips them without keeping them; unsupported files such as
//! `Userdata.json`, `Identity.json` or `Payments.json` are not read at all. Nothing in
//! here logs record contents.
//!
//! # Safety
//! The archive is hostile input. It is never extracted to disk; supported entries are
//! streamed through a size-bounded reader into serde_json. See [`Limits`].
//!
//! # Timestamps
//! In the extended history `ts` is the moment playback *stopped*. `started_at_ms` is
//! therefore `end - ms_played` for both formats. Account-data history only has
//! minute resolution (`endTime` is truncated to the minute), so its start times are
//! flagged `approximate_time`.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::de::value::MapAccessDeserializer;
use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::types::{SourceTrack, cap_text};

/// `provider` value of every [`ExportListen`].
pub const PROVIDER: &str = "spotify-export";
/// Listens shorter than this are noise and dropped (counted in `skipped_short`).
pub const MIN_LISTEN_MS: u64 = 5_000;
/// Same play in two formats: end times and `ms_played` may differ by at most this.
const DEDUP_TOLERANCE_MS: u64 = 2_000;
/// The progress callback fires every this many records.
const PROGRESS_EVERY: u64 = 1_000;
const MAX_DIR_DEPTH: usize = 8;
const STOP: &str = "flowy-stop";

/// Hard limits for untrusted input. [`Limits::default`] is the production policy;
/// tests use smaller values.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Max size of the ZIP file itself (2 GiB).
    pub max_archive_bytes: u64,
    /// Max number of entries in the ZIP / files in the folder (10 000).
    pub max_entries: usize,
    /// Max uncompressed size of one supported JSON (512 MiB).
    pub max_file_bytes: u64,
    /// Max uncompressed bytes over all supported JSON files (4 GiB).
    pub max_total_bytes: u64,
    /// Compression ratio above which a big entry is treated as a bomb (200).
    pub max_ratio: u64,
    /// The ratio guard only applies to entries larger than this (64 MiB).
    pub ratio_min_bytes: u64,
    /// Max records over all files (5 000 000).
    pub max_records: u64,
}

impl Default for Limits {
    fn default() -> Self {
        const MIB: u64 = 1024 * 1024;
        Limits {
            max_archive_bytes: 2048 * MIB,
            max_entries: 10_000,
            max_file_bytes: 512 * MIB,
            max_total_bytes: 4096 * MIB,
            max_ratio: 200,
            ratio_min_bytes: 64 * MIB,
            max_records: 5_000_000,
        }
    }
}

/// Parser options.
#[derive(Debug, Clone, Default)]
pub struct ExportOptions {
    /// UTC offset (minutes east of UTC) written to every listen. Spotify exports carry
    /// no time zone, so the caller supplies the user's current offset as a default.
    pub default_utc_offset_min: i32,
    pub limits: Limits,
}

/// Fatal errors. Messages are Turkish and safe to show to the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExportError {
    #[error("Bu dosya bir Spotify veri arşivi gibi görünmüyor")]
    NotAnExport,
    #[error("Arşiv çok büyük ({0})")]
    TooLarge(&'static str),
    #[error("Arşiv şüpheli biçimde sıkıştırılmış; güvenlik nedeniyle durduruldu")]
    Suspicious,
    #[error("Arşivde çok fazla kayıt var (en fazla {0} kayıt okunur)")]
    TooManyRecords(u64),
    #[error("İçe aktarma iptal edildi")]
    Cancelled,
    #[error("Dosya okunamadı")]
    Io,
}

/// Why a listen ended, in `listen_events.ended_reason` terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EndedReason {
    Completed,
    Skipped,
    Stopped,
    Error,
}

impl EndedReason {
    pub fn as_str(self) -> &'static str {
        match self {
            EndedReason::Completed => "completed",
            EndedReason::Skipped => "skipped",
            EndedReason::Stopped => "stopped",
            EndedReason::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportArtist {
    pub id: Option<String>,
    pub name: String,
}

/// One past listen, shaped like a `listen_events` row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportListen {
    /// Always [`PROVIDER`].
    pub provider: String,
    /// Spotify track id from the URI, or `h` + 16 hex chars (stable hash of the
    /// normalized artist and title) when there is no usable URI.
    pub track_id: String,
    pub title: String,
    pub artists: Vec<ExportArtist>,
    pub album_id: Option<String>,
    pub album_name: Option<String>,
    /// Not in the exports.
    pub duration_ms: Option<u64>,
    pub listened_ms: u64,
    /// Unix ms: end of playback minus `listened_ms`.
    pub started_at_ms: i64,
    pub ended_reason: EndedReason,
    /// [`ExportOptions::default_utc_offset_min`].
    pub utc_offset_min: i32,
    /// True for minute-resolution account-data history.
    pub approximate_time: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportTrack {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub spotify_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportAlbum {
    pub title: String,
    pub artist: String,
    pub spotify_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportFollowedArtist {
    pub name: String,
    pub spotify_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPlaylist {
    pub name: String,
    pub description: Option<String>,
    /// As written in the export (`YYYY-MM-DD`), not interpreted.
    pub last_modified: Option<String>,
    pub tracks: Vec<ExportTrack>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportSummary {
    /// Supported files that were opened.
    pub files_read: u32,
    /// Streaming-history records seen (before any filtering).
    pub records: u64,
    /// Podcast / audiobook / title-less records and non-track playlist items.
    pub skipped_non_music: u64,
    /// Listens under [`MIN_LISTEN_MS`].
    pub skipped_short: u64,
    /// Listens dropped as duplicates (same file set or extended vs account data).
    pub duplicates: u64,
    /// Unusable records (wrong shape, missing time or duration).
    pub bad_records: u64,
    /// `(first, last)` `started_at_ms` of the kept listens.
    pub date_range: Option<(i64, i64)>,
    /// Turkish, safe to show.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpotifyExport {
    /// Sorted by `started_at_ms`.
    pub listens: Vec<ExportListen>,
    pub liked_tracks: Vec<ExportTrack>,
    pub saved_albums: Vec<ExportAlbum>,
    pub followed_artists: Vec<ExportFollowedArtist>,
    pub playlists: Vec<ExportPlaylist>,
    pub summary: ExportSummary,
}

/// A playlist ready for the matcher.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistForMatching {
    pub name: String,
    pub description: Option<String>,
    pub tracks: Vec<SourceTrack>,
}

fn source_track(t: &ExportTrack) -> SourceTrack {
    SourceTrack {
        title: cap_text(&t.title),
        artists: if t.artist.trim().is_empty() {
            Vec::new()
        } else {
            vec![cap_text(&t.artist)]
        },
        album: t.album.as_deref().map(cap_text).filter(|a| !a.is_empty()),
        duration_ms: None,
        isrc: None,
    }
}

impl SpotifyExport {
    /// Playlists as [`SourceTrack`] lists, ready for the existing YouTube Music matcher.
    pub fn playlists_for_matching(&self) -> Vec<PlaylistForMatching> {
        self.playlists
            .iter()
            .map(|p| PlaylistForMatching {
                name: p.name.clone(),
                description: p.description.clone(),
                tracks: p.tracks.iter().map(source_track).collect(),
            })
            .collect()
    }

    /// Liked tracks as [`SourceTrack`]s, ready for the matcher.
    pub fn liked_for_matching(&self) -> Vec<SourceTrack> {
        self.liked_tracks.iter().map(source_track).collect()
    }
}

// ---------------------------------------------------------------------------
// Lenient serde helpers: a wrong type never fails the record, it just yields None.
// ---------------------------------------------------------------------------

macro_rules! ignore_scalars {
    ($ok:expr) => {
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok($ok)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok($ok)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok($ok)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok($ok)
        }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
            Ok($ok)
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok($ok)
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok($ok)
        }
    };
}

fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

enum Scalar {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Other,
}

impl<'de> Deserialize<'de> for Scalar {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Scalar;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("any value")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Scalar, E> {
                Ok(Scalar::Str(v.to_owned()))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Scalar, E> {
                Ok(Scalar::Int(v))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Scalar, E> {
                Ok(Scalar::Int(i64::try_from(v).unwrap_or(i64::MAX)))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Scalar, E> {
                Ok(Scalar::Float(v))
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> Result<Scalar, E> {
                Ok(Scalar::Bool(v))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Scalar, E> {
                Ok(Scalar::Other)
            }
            fn visit_none<E: de::Error>(self) -> Result<Scalar, E> {
                Ok(Scalar::Other)
            }
            fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Scalar, D2::Error> {
                d.deserialize_any(self)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Scalar, A::Error> {
                drain_seq(seq).map(|_| Scalar::Other)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Scalar, A::Error> {
                drain_map(map).map(|_| Scalar::Other)
            }
        }
        d.deserialize_any(V)
    }
}

fn opt_str<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match Scalar::deserialize(d)? {
        Scalar::Str(s) => Some(s),
        _ => None,
    })
}

fn opt_u64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(match Scalar::deserialize(d)? {
        Scalar::Int(i) => u64::try_from(i).ok(),
        Scalar::Float(f) if f.is_finite() && f >= 0.0 => Some(f as u64),
        Scalar::Str(s) => s.trim().parse().ok(),
        _ => None,
    })
}

fn opt_bool<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    Ok(match Scalar::deserialize(d)? {
        Scalar::Bool(b) => Some(b),
        Scalar::Str(s) => match s.trim() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

/// A JSON object deserialized as `T`; any other JSON value becomes `None`.
struct Rec<T>(Option<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Rec<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<T>(PhantomData<fn() -> T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = Rec<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Rec<T>, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(|v| Rec(Some(v)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Rec<T>, A::Error> {
                drain_seq(seq).map(|_| Rec(None))
            }
            fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Rec<T>, D2::Error> {
                d.deserialize_any(self)
            }
            ignore_scalars!(Rec(None));
        }
        d.deserialize_any(V(PhantomData))
    }
}

fn lenient_opt<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Rec::<T>::deserialize(d).map(|r| r.0)
}

fn lenient_vec<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct V<T>(PhantomData<fn() -> T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an array")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut out = Vec::new();
            while let Some(Rec(v)) = seq.next_element::<Rec<T>>()? {
                out.extend(v);
            }
            Ok(out)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Vec<T>, A::Error> {
            drain_map(map).map(|_| Vec::new())
        }
        fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Vec<T>, D2::Error> {
            d.deserialize_any(self)
        }
        ignore_scalars!(Vec::new());
    }
    d.deserialize_any(V(PhantomData))
}

/// Streams a JSON array element by element into `f` (`false` stops the stream).
/// Non-arrays are ignored; elements that are not objects arrive as `None`.
struct SeqSink<'f, T, F>(&'f mut F, PhantomData<fn() -> T>);

impl<'f, T, F> SeqSink<'f, T, F> {
    fn new(f: &'f mut F) -> Self {
        SeqSink(f, PhantomData)
    }
}

impl<'de, T, F> Visitor<'de> for SeqSink<'_, T, F>
where
    T: Deserialize<'de>,
    F: FnMut(Option<T>) -> bool,
{
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an array")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(Rec(v)) = seq.next_element::<Rec<T>>()? {
            if !(self.0)(v) {
                return Err(de::Error::custom(STOP));
            }
        }
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<(), A::Error> {
        drain_map(map)
    }
    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
    ignore_scalars!(());
}

impl<'de, T, F> DeserializeSeed<'de> for SeqSink<'_, T, F>
where
    T: Deserialize<'de>,
    F: FnMut(Option<T>) -> bool,
{
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

// ---------------------------------------------------------------------------
// Raw record shapes. Only fields Flowy needs; everything else (ip_addr, username,
// conn_country, platform, user_agent_decrypted, ...) is skipped by serde unseen.
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RawListen {
    #[serde(default, alias = "endTime", deserialize_with = "opt_str")]
    ts: Option<String>,
    #[serde(default, alias = "msPlayed", deserialize_with = "opt_u64")]
    ms_played: Option<u64>,
    #[serde(default, alias = "trackName", deserialize_with = "opt_str")]
    master_metadata_track_name: Option<String>,
    #[serde(default, alias = "artistName", deserialize_with = "opt_str")]
    master_metadata_album_artist_name: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    master_metadata_album_album_name: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    spotify_track_uri: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    reason_end: Option<String>,
    #[serde(default, deserialize_with = "opt_bool")]
    skipped: Option<bool>,
    #[serde(default, deserialize_with = "opt_str")]
    episode_name: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    episode_show_name: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    spotify_episode_uri: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    audiobook_title: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    audiobook_uri: Option<String>,
}

#[derive(Deserialize)]
struct RawLibTrack {
    #[serde(default, deserialize_with = "opt_str")]
    artist: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    album: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    track: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    uri: Option<String>,
}

#[derive(Deserialize)]
struct RawLibAlbum {
    #[serde(default, deserialize_with = "opt_str")]
    artist: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    album: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    uri: Option<String>,
}

#[derive(Deserialize)]
struct RawLibArtist {
    #[serde(default, deserialize_with = "opt_str")]
    name: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    uri: Option<String>,
}

#[derive(Deserialize)]
struct RawPlTrack {
    #[serde(default, rename = "trackName", deserialize_with = "opt_str")]
    track_name: Option<String>,
    #[serde(default, rename = "artistName", deserialize_with = "opt_str")]
    artist_name: Option<String>,
    #[serde(default, rename = "albumName", deserialize_with = "opt_str")]
    album_name: Option<String>,
    #[serde(default, rename = "trackUri", deserialize_with = "opt_str")]
    track_uri: Option<String>,
}

#[derive(Deserialize)]
struct RawPlItem {
    #[serde(default, deserialize_with = "lenient_opt")]
    track: Option<RawPlTrack>,
}

#[derive(Deserialize)]
struct RawPlaylist {
    #[serde(default, deserialize_with = "opt_str")]
    name: Option<String>,
    #[serde(default, deserialize_with = "opt_str")]
    description: Option<String>,
    #[serde(default, rename = "lastModifiedDate", deserialize_with = "opt_str")]
    last_modified: Option<String>,
    #[serde(default, deserialize_with = "lenient_vec")]
    items: Vec<RawPlItem>,
}

// ---------------------------------------------------------------------------
// Small pure helpers
// ---------------------------------------------------------------------------

/// Lowercased alphanumerics separated by single spaces.
fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.extend(c.to_lowercase());
        } else {
            gap = true;
        }
    }
    out
}

fn name_key(artist: &str, title: &str) -> String {
    format!("{}\0{}", normalize(artist), normalize(title))
}

fn hashed_id(key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    let mut s = String::from("h");
    for b in &digest[..8] {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Id out of `spotify:<kind>:<id>` (kind must match) or an open.spotify.com URL.
fn spotify_id(uri: &str, kind: &str) -> Option<String> {
    let uri = uri.trim();
    let id = if let Some(rest) = uri.strip_prefix("spotify:") {
        rest.strip_prefix(kind)?.strip_prefix(':')?
    } else {
        let rest = uri.strip_prefix("https://open.spotify.com/")?;
        rest.strip_prefix(kind)?
            .strip_prefix('/')?
            .split('?')
            .next()?
    };
    let ok = !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_alphanumeric());
    ok.then(|| id.to_owned())
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parses `YYYY-MM-DD[T ]HH:MM[:SS[.fff]][Z|±HH[:]MM]` to unix ms. The flag is true
/// when the string has no seconds (minute resolution).
fn parse_timestamp(s: &str) -> Option<(i64, bool)> {
    let s = s.trim();
    if !s.is_ascii() || s.len() < 16 {
        return None;
    }
    let b = s.as_bytes();
    let num =
        |a: usize, z: usize| -> Option<i64> { s.get(a..z)?.parse::<u32>().ok().map(i64::from) };
    if b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b' ') || b[13] != b':' {
        return None;
    }
    let (y, mo, d, h, mi) = (
        num(0, 4)?,
        num(5, 7)?,
        num(8, 10)?,
        num(11, 13)?,
        num(14, 16)?,
    );
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 {
        return None;
    }
    let mut pos = 16;
    let (mut sec, mut ms, mut minute_only) = (0, 0, true);
    if b.get(pos) == Some(&b':') {
        sec = num(pos + 1, pos + 3)?;
        if sec > 60 {
            return None;
        }
        minute_only = false;
        pos += 3;
        if b.get(pos) == Some(&b'.') {
            let digits = s[pos + 1..].bytes().take_while(u8::is_ascii_digit).count();
            let frac = &s[pos + 1..pos + 1 + digits.min(3)];
            ms = frac.parse::<i64>().unwrap_or(0) * 10_i64.pow(3 - frac.len() as u32);
            pos += 1 + digits;
        }
    }
    let mut offset_min = 0;
    match s.get(pos..) {
        None | Some("") | Some("Z") | Some("z") => {}
        Some(tz) if tz.starts_with('+') || tz.starts_with('-') => {
            let sign = if tz.starts_with('-') { -1 } else { 1 };
            let digits: String = tz[1..].chars().filter(char::is_ascii_digit).collect();
            if digits.len() != 4 {
                return None;
            }
            let hh: i64 = digits[..2].parse().ok()?;
            let mm: i64 = digits[2..].parse().ok()?;
            offset_min = sign * (hh * 60 + mm);
        }
        _ => return None,
    }
    let days = days_from_civil(y, mo, d);
    let secs = days * 86_400 + h * 3600 + mi * 60 + sec - offset_min * 60;
    Some((secs * 1000 + ms, minute_only))
}

fn ended_reason(reason: Option<&str>, skipped: Option<bool>) -> EndedReason {
    let r = reason.map(|r| r.trim().to_ascii_lowercase());
    match r.as_deref() {
        Some("trackdone") => EndedReason::Completed,
        Some("fwdbtn") | Some("backbtn") => EndedReason::Skipped,
        Some("trackerror") => EndedReason::Error,
        _ if skipped == Some(true) => EndedReason::Skipped,
        // endplay, logout, unexpected-exit(-while-paused), unknown values, no reason.
        _ => EndedReason::Stopped,
    }
}

fn nonempty(s: Option<String>) -> Option<String> {
    s.map(|s| cap_text(&s)).filter(|s| !s.is_empty())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Listens,
    Library,
    Playlists,
}

/// Decides by basename only (the archive path is never used).
fn classify(basename: &str) -> Option<Kind> {
    let n = basename.to_ascii_lowercase();
    if !n.ends_with(".json") {
        return None;
    }
    if n.starts_with("streaming_history_audio") || n.starts_with("endsong") {
        return Some(Kind::Listens);
    }
    if let Some(rest) = n.strip_prefix("streaminghistory") {
        // StreamingHistory_podcast_N.json etc. are not music.

        let music = rest.starts_with("_music") || rest.starts_with(|c: char| c.is_ascii_digit());
        return music.then_some(Kind::Listens);
    }
    if n == "yourlibrary.json" {
        return Some(Kind::Library);
    }
    if n.starts_with("playlist") {
        return Some(Kind::Playlists);
    }
    None
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn shown_name(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(80).collect()
}

// ---------------------------------------------------------------------------
// Bounded reader
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    None,
    File,
    Total,
}

/// Counts bytes and fails once the per-file or total budget is exceeded.
struct Bounded<R> {
    inner: R,
    file_left: u64,
    total_left: Rc<Cell<u64>>,
    hit: Rc<Cell<Hit>>,
}

impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let allowed = self.file_left.min(self.total_left.get());
        // Ask for one byte beyond the budget so overflow is detected, not truncated.
        let want = (allowed.saturating_add(1)).min(buf.len() as u64) as usize;
        let n = self.inner.read(&mut buf[..want])?;
        let n64 = n as u64;
        if n64 > self.total_left.get() {
            self.hit.set(Hit::Total);
            return Err(io::Error::other("total limit"));
        }
        if n64 > self.file_left {
            self.hit.set(Hit::File);
            return Err(io::Error::other("file limit"));
        }
        self.file_left -= n64;
        self.total_left.set(self.total_left.get() - n64);
        Ok(n)
    }
}

// ---------------------------------------------------------------------------
// Accumulator
// ---------------------------------------------------------------------------

struct Pending {
    listen: ExportListen,
    end_ms: i64,
    key: String,
}

struct Acc<'a> {
    opts: &'a ExportOptions,
    cancel: &'a AtomicBool,
    progress: &'a dyn Fn(u64),
    summary: ExportSummary,
    pending: Vec<Pending>,
    liked: Vec<ExportTrack>,
    liked_seen: HashSet<String>,
    albums: Vec<ExportAlbum>,
    artists: Vec<ExportFollowedArtist>,
    playlists: Vec<ExportPlaylist>,
    /// Fatal condition; set from inside serde callbacks.
    abort: Option<ExportError>,
    total_left: Rc<Cell<u64>>,
}

impl<'a> Acc<'a> {
    fn new(opts: &'a ExportOptions, cancel: &'a AtomicBool, progress: &'a dyn Fn(u64)) -> Self {
        Acc {
            opts,
            cancel,
            progress,
            summary: ExportSummary::default(),
            pending: Vec::new(),
            liked: Vec::new(),
            liked_seen: HashSet::new(),
            albums: Vec::new(),
            artists: Vec::new(),
            playlists: Vec::new(),
            abort: None,
            total_left: Rc::new(Cell::new(opts.limits.max_total_bytes)),
        }
    }

    fn warn(&mut self, msg: String) {
        // A hostile archive could produce thousands of warnings.
        if self.summary.warnings.len() < 50 {
            self.summary.warnings.push(msg);
        }
    }

    /// Counts one record; false means stop (cancelled or over the record limit).
    fn tick(&mut self) -> bool {
        if self.abort.is_some() {
            return false;
        }
        if self.cancel.load(Ordering::Relaxed) {
            self.abort = Some(ExportError::Cancelled);
            return false;
        }
        if self.summary.records >= self.opts.limits.max_records {
            self.abort = Some(ExportError::TooManyRecords(self.opts.limits.max_records));
            return false;
        }
        self.summary.records += 1;
        if self.summary.records.is_multiple_of(PROGRESS_EVERY) {
            (self.progress)(self.summary.records);
        }
        true
    }

    fn on_listen(&mut self, rec: Option<RawListen>) -> bool {
        if !self.tick() {
            return false;
        }
        let Some(r) = rec else {
            self.summary.bad_records += 1;
            return true;
        };
        let non_music = r.episode_name.is_some()
            || r.episode_show_name.is_some()
            || r.spotify_episode_uri.is_some()
            || r.audiobook_title.is_some()
            || r.audiobook_uri.is_some();
        let Some(title) = nonempty(r.master_metadata_track_name).filter(|_| !non_music) else {
            self.summary.skipped_non_music += 1;
            return true;
        };
        let (Some(ms), Some(ts)) = (r.ms_played, r.ts.as_deref().and_then(parse_timestamp)) else {
            self.summary.bad_records += 1;
            return true;
        };
        if ms < MIN_LISTEN_MS {
            self.summary.skipped_short += 1;
            return true;
        }
        let (end_ms, minute_only) = ts;
        let artist = nonempty(r.master_metadata_album_artist_name).unwrap_or_default();
        let key = name_key(&artist, &title);
        let track_id = r
            .spotify_track_uri
            .as_deref()
            .and_then(|u| spotify_id(u, "track"))
            .unwrap_or_else(|| hashed_id(&key));
        let listen = ExportListen {
            provider: PROVIDER.to_owned(),
            track_id,
            title,
            artists: if artist.is_empty() {
                Vec::new()
            } else {
                vec![ExportArtist {
                    id: None,
                    name: artist,
                }]
            },
            album_id: None,
            album_name: nonempty(r.master_metadata_album_album_name),
            duration_ms: None,
            listened_ms: ms,
            started_at_ms: end_ms.saturating_sub(i64::try_from(ms).unwrap_or(i64::MAX)),
            ended_reason: ended_reason(r.reason_end.as_deref(), r.skipped),
            utc_offset_min: self.opts.default_utc_offset_min,
            approximate_time: minute_only,
        };
        self.pending.push(Pending {
            listen,
            end_ms,
            key,
        });
        true
    }

    fn on_lib_track(&mut self, rec: Option<RawLibTrack>) -> bool {
        if !self.tick() {
            return false;
        }
        let Some(r) = rec else {
            self.summary.bad_records += 1;
            return true;
        };
        let Some(title) = nonempty(r.track) else {
            self.summary.bad_records += 1;
            return true;
        };
        let track = ExportTrack {
            artist: nonempty(r.artist).unwrap_or_default(),
            album: nonempty(r.album),
            spotify_id: r.uri.as_deref().and_then(|u| spotify_id(u, "track")),
            title,
        };
        let key = track
            .spotify_id
            .clone()
            .unwrap_or_else(|| name_key(&track.artist, &track.title));
        if self.liked_seen.insert(key) {
            self.liked.push(track);
        } else {
            self.summary.duplicates += 1;
        }
        true
    }

    fn on_lib_album(&mut self, rec: Option<RawLibAlbum>) -> bool {
        if !self.tick() {
            return false;
        }
        match rec.and_then(|r| {
            Some(ExportAlbum {
                artist: nonempty(r.artist).unwrap_or_default(),
                spotify_id: r.uri.as_deref().and_then(|u| spotify_id(u, "album")),
                title: nonempty(r.album)?,
            })
        }) {
            Some(a) => self.albums.push(a),
            None => self.summary.bad_records += 1,
        }
        true
    }

    fn on_lib_artist(&mut self, rec: Option<RawLibArtist>) -> bool {
        if !self.tick() {
            return false;
        }
        match rec.and_then(|r| {
            Some(ExportFollowedArtist {
                spotify_id: r.uri.as_deref().and_then(|u| spotify_id(u, "artist")),
                name: nonempty(r.name)?,
            })
        }) {
            Some(a) => self.artists.push(a),
            None => self.summary.bad_records += 1,
        }
        true
    }

    fn on_playlist(&mut self, rec: Option<RawPlaylist>) -> bool {
        if !self.tick() {
            return false;
        }
        let Some(p) = rec else {
            self.summary.bad_records += 1;
            return true;
        };
        let mut tracks = Vec::with_capacity(p.items.len());
        for item in p.items {
            if !self.tick() {
                return false;
            }
            let t = item.track.and_then(|t| {
                Some(ExportTrack {
                    artist: nonempty(t.artist_name).unwrap_or_default(),
                    album: nonempty(t.album_name),
                    spotify_id: t.track_uri.as_deref().and_then(|u| spotify_id(u, "track")),
                    title: nonempty(t.track_name)?,
                })
            });
            match t {
                Some(t) => tracks.push(t),
                // Episodes, local files without metadata, removed items.
                None => self.summary.skipped_non_music += 1,
            }
        }
        self.playlists.push(ExportPlaylist {
            name: nonempty(p.name).unwrap_or_else(|| "Adsız çalma listesi".to_owned()),
            description: nonempty(p.description),
            last_modified: nonempty(p.last_modified),
            tracks,
        });
        true
    }

    /// Streams one supported file. Never fails the import except for fatal limits.
    fn process_file<R: Read>(&mut self, kind: Kind, name: &str, size_hint: u64, reader: R) {
        let shown = shown_name(name);
        if size_hint > self.opts.limits.max_file_bytes {
            self.warn(format!("{shown} dosyası çok büyük olduğu için atlandı"));
            return;
        }
        let hit = Rc::new(Cell::new(Hit::None));
        let bounded = Bounded {
            inner: reader,
            file_left: self.opts.limits.max_file_bytes,
            total_left: self.total_left.clone(),
            hit: hit.clone(),
        };
        let mut buf = BufReader::with_capacity(64 * 1024, bounded);
        // A UTF-8 byte order mark would make serde_json reject the file.
        if let Ok(head) = buf.fill_buf()
            && head.starts_with(&[0xEF, 0xBB, 0xBF])
        {
            buf.consume(3);
        }
        self.summary.files_read += 1;
        let mut de = serde_json::Deserializer::from_reader(buf);
        let result = match kind {
            Kind::Listens => {
                let mut f = |r| self.on_listen(r);
                (&mut de).deserialize_any(SeqSink::new(&mut f))
            }
            Kind::Library => (&mut de).deserialize_any(LibraryVisitor { acc: self }),
            Kind::Playlists => (&mut de).deserialize_any(PlaylistsVisitor { acc: self }),
        };
        if self.abort.is_some() {
            return;
        }
        match hit.get() {
            Hit::Total => {
                self.abort = Some(ExportError::TooLarge("toplam veri sınırı aşıldı"));
            }
            Hit::File => {
                self.warn(format!(
                    "{shown} dosyası çok büyük olduğu için kısmen okundu"
                ));
            }
            Hit::None => {
                if result.is_err() {
                    self.warn(format!(
                        "{shown} dosyası bozuk veya beklenmeyen biçimde; okunabilen kayıtlar alındı"
                    ));
                }
            }
        }
        (self.progress)(self.summary.records);
    }

    fn finish(mut self) -> SpotifyExport {
        // Plays present in an extended file, by (minute of end, name, ms).
        let mut extended: HashMap<(i64, &str), Vec<u64>> = HashMap::new();
        for p in self.pending.iter().filter(|p| !p.listen.approximate_time) {
            extended
                .entry((p.end_ms.div_euclid(60_000), p.key.as_str()))
                .or_default()
                .push(p.listen.listened_ms);
        }
        let mut seen: HashSet<(i64, &str, u64)> = HashSet::new();
        let mut keep = vec![true; self.pending.len()];
        let mut duplicates = 0;
        for (i, p) in self.pending.iter().enumerate() {
            let approx = p.listen.approximate_time;
            // Minute-resolution plays can legitimately share a minute: include ms.
            let exact = (
                p.end_ms,
                p.listen.track_id.as_str(),
                if approx { p.listen.listened_ms } else { 0 },
            );
            let mut dup = !seen.insert(exact);
            if !dup && approx {
                // Account-data `endTime` is the extended `ts` truncated to the minute.
                dup = extended
                    .get(&(p.end_ms.div_euclid(60_000), p.key.as_str()))
                    .is_some_and(|v| {
                        v.iter()
                            .any(|ms| ms.abs_diff(p.listen.listened_ms) <= DEDUP_TOLERANCE_MS)
                    });
            }
            if dup {
                keep[i] = false;
                duplicates += 1;
            }
        }
        let mut listens: Vec<ExportListen> = std::mem::take(&mut self.pending)
            .into_iter()
            .zip(keep)
            .filter_map(|(p, k)| k.then_some(p.listen))
            .collect();
        listens.sort_by_key(|l| l.started_at_ms);
        self.summary.duplicates += duplicates;
        self.summary.date_range = match (listens.first(), listens.last()) {
            (Some(a), Some(b)) => Some((a.started_at_ms, b.started_at_ms)),
            _ => None,
        };
        SpotifyExport {
            listens,
            liked_tracks: self.liked,
            saved_albums: self.albums,
            followed_artists: self.artists,
            playlists: self.playlists,
            summary: self.summary,
        }
    }
}

struct LibraryVisitor<'a, 'b> {
    acc: &'a mut Acc<'b>,
}

impl<'de> Visitor<'de> for LibraryVisitor<'_, '_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a library object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let acc = self.acc;
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "tracks" => map.next_value_seed(SeqSink::new(&mut |r| acc.on_lib_track(r)))?,
                "albums" => map.next_value_seed(SeqSink::new(&mut |r| acc.on_lib_album(r)))?,
                "artists" => map.next_value_seed(SeqSink::new(&mut |r| acc.on_lib_artist(r)))?,
                // `shows` (podcasts) and anything else.
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> {
        drain_seq(seq)
    }
    ignore_scalars!(());
}

struct PlaylistsVisitor<'a, 'b> {
    acc: &'a mut Acc<'b>,
}

impl<'de> Visitor<'de> for PlaylistsVisitor<'_, '_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a playlists object or array")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let acc = self.acc;
        while let Some(key) = map.next_key::<String>()? {
            if key == "playlists" {
                map.next_value_seed(SeqSink::new(&mut |r| acc.on_playlist(r)))?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let acc = self.acc;
        while let Some(Rec(v)) = seq.next_element::<Rec<RawPlaylist>>()? {
            if !acc.on_playlist(v) {
                return Err(de::Error::custom(STOP));
            }
        }
        Ok(())
    }
    ignore_scalars!(());
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Reads a Spotify data export from a ZIP file or an extracted folder.
///
/// `cancel` is polled for every record; `progress` receives the number of records
/// parsed so far (every 1000 records and after each file). Individual bad files or
/// records only add warnings to the summary; limit violations, cancellation and
/// non-Spotify input return an error.
pub fn read_spotify_export(
    path: &Path,
    opts: &ExportOptions,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Result<SpotifyExport, ExportError> {
    let mut acc = Acc::new(opts, cancel, progress);
    let meta = std::fs::metadata(path).map_err(|_| ExportError::NotAnExport)?;
    if meta.is_dir() {
        read_dir(path, &mut acc)?;
    } else {
        if meta.len() > opts.limits.max_archive_bytes {
            return Err(ExportError::TooLarge("en fazla 2 GiB"));
        }
        read_zip(path, &mut acc)?;
    }
    if let Some(e) = acc.abort.take() {
        return Err(e);
    }
    if acc.summary.files_read == 0 && acc.summary.warnings.is_empty() {
        return Err(ExportError::NotAnExport);
    }
    Ok(acc.finish())
}

fn read_zip(path: &Path, acc: &mut Acc) -> Result<(), ExportError> {
    let file = File::open(path).map_err(|_| ExportError::Io)?;
    let mut archive =
        zip::ZipArchive::new(BufReader::new(file)).map_err(|_| ExportError::NotAnExport)?;
    if archive.len() > acc.opts.limits.max_entries {
        return Err(ExportError::TooLarge("çok fazla dosya içeriyor"));
    }
    let mut supported = 0;
    for i in 0..archive.len() {
        // Header only; the entry path is reduced to its basename and never used
        // as a filesystem path.
        let (kind, name, size, compressed) = {
            let Ok(entry) = archive.by_index_data(i) else {
                continue;
            };
            let Ok(full) = entry.name() else { continue };
            let base = basename(&full).to_owned();
            if entry.is_dir() {
                continue;
            }
            let Some(kind) = classify(&base) else {
                continue;
            };
            (kind, base, entry.size(), entry.compressed_size())
        };
        supported += 1;
        let limits = &acc.opts.limits;
        if size > limits.ratio_min_bytes && size / compressed.max(1) > limits.max_ratio {
            return Err(ExportError::Suspicious);
        }
        let entry = match archive.by_index(i) {
            Ok(e) => e,
            Err(_) => {
                acc.warn(format!("{} dosyası açılamadı", shown_name(&name)));
                continue;
            }
        };
        acc.process_file(kind, &name, size, entry);
        if let Some(e) = acc.abort.take() {
            return Err(e);
        }
    }
    if supported == 0 {
        return Err(ExportError::NotAnExport);
    }
    Ok(())
}

fn read_dir(root: &Path, acc: &mut Acc) -> Result<(), ExportError> {
    let mut files: Vec<(Kind, PathBuf, String)> = Vec::new();
    let mut seen = 0usize;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            seen += 1;
            if seen > acc.opts.limits.max_entries {
                return Err(ExportError::TooLarge("çok fazla dosya içeriyor"));
            }
            // `file_type` does not follow symlinks: links are skipped entirely.
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if depth < MAX_DIR_DEPTH {
                    stack.push((entry.path(), depth + 1));
                }
            } else if ft.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(kind) = classify(&name) {
                    files.push((kind, entry.path(), name));
                }
            }
        }
    }
    if files.is_empty() {
        return Err(ExportError::NotAnExport);
    }
    files.sort_by(|a, b| a.1.cmp(&b.1));
    for (kind, p, name) in files {
        let Ok(f) = File::open(&p) else {
            acc.warn(format!("{} dosyası açılamadı", shown_name(&name)));
            continue;
        };
        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
        acc.process_file(kind, &name, size, f);
        if let Some(e) = acc.abort.take() {
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::AtomicBool;

    const EXT: &str = r#"[
      {"ts":"2021-03-04T12:31:42Z","username":"secret_user","platform":"Windows 10","ms_played":200000,
       "conn_country":"TR","ip_addr_decrypted":"203.0.113.77","user_agent_decrypted":"UA-SECRET",
       "master_metadata_track_name":"Song A","master_metadata_album_artist_name":"Artist A",
       "master_metadata_album_album_name":"Album A","spotify_track_uri":"spotify:track:4uLU6hMCjMI75M1A2tKUQC",
       "episode_name":null,"episode_show_name":null,"spotify_episode_uri":null,
       "reason_start":"trackdone","reason_end":"trackdone","shuffle":true,"skipped":false,"offline":false},
      {"ts":"2021-03-04T12:40:00Z","ms_played":30000,"master_metadata_track_name":"Song B",
       "master_metadata_album_artist_name":"Artist B","spotify_track_uri":"spotify:track:0000000000000000000002",
       "reason_end":"fwdbtn","skipped":true,"ip_addr_decrypted":"198.51.100.9"},
      {"ts":"2021-03-04T12:41:00Z","ms_played":1200,"master_metadata_track_name":"Short","master_metadata_album_artist_name":"X",
       "spotify_track_uri":"spotify:track:0000000000000000000003","reason_end":"fwdbtn"},
      {"ts":"2021-03-04T13:00:00Z","ms_played":900000,"master_metadata_track_name":null,
       "episode_name":"Pod ep","episode_show_name":"Pod","spotify_episode_uri":"spotify:episode:abc","reason_end":"trackdone"},
      {"ts":"2021-03-04T14:00:00Z","ms_played":600000,"master_metadata_track_name":null,
       "audiobook_title":"Book","audiobook_uri":"spotify:show:xyz"},
      {"ts":"2021-03-04T15:00:00Z","ms_played":60000,"master_metadata_track_name":"No Uri","master_metadata_album_artist_name":"Artist N",
       "spotify_track_uri":null,"reason_end":"endplay"}
    ]"#;

    const BASIC: &str = r#"[
      {"endTime":"2021-03-04 12:31","artistName":"Artist A","trackName":"Song A","msPlayed":200000},
      {"endTime":"2021-03-04 16:00","artistName":"Artist C","trackName":"Song C","msPlayed":120000},
      {"endTime":"2021-03-04 16:00","artistName":"Artist C","trackName":"Song C","msPlayed":120000}
    ]"#;

    fn run(path: &Path) -> Result<SpotifyExport, ExportError> {
        read_spotify_export(
            path,
            &ExportOptions::default(),
            &AtomicBool::new(false),
            &|_| {},
        )
    }

    fn make_zip(dir: &Path, name: &str, entries: &[(&str, &[u8])]) -> PathBuf {
        let p = dir.join(name);
        let mut z = zip::ZipWriter::new(File::create(&p).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (n, data) in entries {
            z.start_file(*n, opts).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
        p
    }

    #[test]
    fn extended_history_fields_and_filters() {
        let d = tempfile::tempdir().unwrap();
        let z = make_zip(
            d.path(),
            "e.zip",
            &[(
                "Spotify Extended Streaming History/Streaming_History_Audio_2021_0.json",
                EXT.as_bytes(),
            )],
        );
        let ex = run(&z).unwrap();
        assert_eq!(ex.summary.records, 6);
        assert_eq!(ex.summary.skipped_non_music, 2);
        assert_eq!(ex.summary.skipped_short, 1);
        assert_eq!(ex.listens.len(), 3);
        let a = &ex.listens[0];
        assert_eq!(a.provider, "spotify-export");
        assert_eq!(a.track_id, "4uLU6hMCjMI75M1A2tKUQC");
        assert_eq!(a.ended_reason, EndedReason::Completed);
        assert_eq!(a.title, "Song A");
        assert_eq!(a.artists[0].name, "Artist A");
        assert_eq!(a.album_name.as_deref(), Some("Album A"));
        assert!(!a.approximate_time);
        // 2021-03-04T12:31:42Z = 1614861102 s; start = end - 200 s.
        assert_eq!(a.started_at_ms, (1_614_861_102 - 200) * 1000);
        assert_eq!(ex.listens[1].ended_reason, EndedReason::Skipped);
        let n = &ex.listens[2];
        assert_eq!(n.ended_reason, EndedReason::Stopped);
        assert!(n.track_id.starts_with('h') && n.track_id.len() == 17);
        assert_eq!(
            ex.summary.date_range,
            Some((a.started_at_ms, n.started_at_ms))
        );
    }

    #[test]
    fn account_history_is_approximate() {
        let d = tempfile::tempdir().unwrap();
        let z = make_zip(
            d.path(),
            "b.zip",
            &[("StreamingHistory_music_0.json", BASIC.as_bytes())],
        );
        let ex = run(&z).unwrap();
        assert_eq!(ex.listens.len(), 2, "exact duplicate dropped");
        assert_eq!(ex.summary.duplicates, 1);
        assert!(ex.listens.iter().all(|l| l.approximate_time));
        // 2021-03-04 12:31 UTC = 1614861060 s; start = end - 200 s.
        assert_eq!(ex.listens[0].started_at_ms, (1_614_861_060 - 200) * 1000);
        assert!(ex.listens[0].track_id.starts_with('h'));
        assert_eq!(ex.listens[0].ended_reason, EndedReason::Stopped);
    }

    #[test]
    fn same_play_in_both_formats_counts_once() {
        let d = tempfile::tempdir().unwrap();
        let z = make_zip(
            d.path(),
            "both.zip",
            &[
                ("a/Streaming_History_Audio_0.json", EXT.as_bytes()),
                ("b/StreamingHistory_music_0.json", BASIC.as_bytes()),
            ],
        );
        let ex = run(&z).unwrap();
        // Song A (both), Song B, No Uri, Song C = 4 plays; basic Song A and the
        // repeated Song C are duplicates.
        assert_eq!(ex.listens.len(), 4);
        assert_eq!(ex.summary.duplicates, 2);
        let a: Vec<_> = ex.listens.iter().filter(|l| l.title == "Song A").collect();
        assert_eq!(a.len(), 1);
        assert!(!a[0].approximate_time, "extended record is preferred");
        assert_eq!(ex.summary.files_read, 2);
    }

    #[test]
    fn privacy_fields_never_retained() {
        let d = tempfile::tempdir().unwrap();
        let z = make_zip(
            d.path(),
            "p.zip",
            &[
                ("Streaming_History_Audio_0.json", EXT.as_bytes()),
                (
                    "Userdata.json",
                    br#"{"username":"secret_user","email":"leak@example.com"}"#,
                ),
                ("Identity.json", b"not even json"),
                ("Payments.json", br#"{"card":"4111111111111111"}"#),
            ],
        );
        let ex = run(&z).unwrap();
        let dump = format!("{ex:?}");
        for needle in [
            "203.0.113.77",
            "198.51.100.9",
            "secret_user",
            "UA-SECRET",
            "Windows 10",
            "conn_country",
            "leak@example.com",
            "4111",
        ] {
            assert!(!dump.contains(needle), "{needle} leaked");
        }
        assert_eq!(ex.summary.files_read, 1);
        assert!(
            ex.summary.warnings.is_empty(),
            "unsupported files must not be opened"
        );
    }

    #[test]
    fn traversal_names_use_basename_only() {
        let d = tempfile::tempdir().unwrap();
        let z = make_zip(
            d.path(),
            "t.zip",
            &[
                ("../../evil/Streaming_History_Audio_0.json", EXT.as_bytes()),
                ("..\\..\\x\\StreamingHistory_music_9.json", BASIC.as_bytes()),
                ("/etc/passwd", b"root:x:0:0"),
                ("C:/Windows/Userdata.json", b"{}"),
            ],
        );
        let ex = run(&z).unwrap();
        assert_eq!(ex.summary.files_read, 2);
        assert!(ex.summary.warnings.is_empty());
        assert!(!d.path().join("..").join("..").join("evil").exists());
    }

    #[test]
    fn not_a_spotify_archive() {
        let d = tempfile::tempdir().unwrap();
        let junk = d.path().join("junk.zip");
        std::fs::write(&junk, b"definitely not a zip").unwrap();
        assert_eq!(run(&junk), Err(ExportError::NotAnExport));
        let z = make_zip(
            d.path(),
            "other.zip",
            &[("photo.jpg", b"x"), ("readme.txt", b"y")],
        );
        assert_eq!(run(&z), Err(ExportError::NotAnExport));
        assert_eq!(
            run(&d.path().join("missing")),
            Err(ExportError::NotAnExport)
        );
        assert_eq!(
            ExportError::NotAnExport.to_string(),
            "Bu dosya bir Spotify veri arşivi gibi görünmüyor"
        );
    }

    #[test]
    fn limits_oversize_and_entry_count() {
        let d = tempfile::tempdir().unwrap();
        let z = make_zip(
            d.path(),
            "e.zip",
            &[("Streaming_History_Audio_0.json", EXT.as_bytes())],
        );
        let mut o = ExportOptions::default();
        o.limits.max_archive_bytes = 10;
        assert!(matches!(
            read_spotify_export(&z, &o, &AtomicBool::new(false), &|_| {}),
            Err(ExportError::TooLarge(_))
        ));
        let mut o = ExportOptions::default();
        o.limits.max_entries = 1;
        let z2 = make_zip(d.path(), "e2.zip", &[("a.txt", b"1"), ("b.txt", b"2")]);
        assert!(matches!(
            read_spotify_export(&z2, &o, &AtomicBool::new(false), &|_| {}),
            Err(ExportError::TooLarge(_))
        ));
        // Per-file limit: file skipped with a warning, import continues.
        let mut o = ExportOptions::default();
        o.limits.max_file_bytes = 100;
        let ex = read_spotify_export(&z, &o, &AtomicBool::new(false), &|_| {}).unwrap();
        assert!(ex.listens.is_empty());
        assert!(ex.summary.warnings[0].contains("çok büyük"));
        // Total limit is fatal.
        let mut o = ExportOptions::default();
        o.limits.max_total_bytes = 100;
        assert!(matches!(
            read_spotify_export(&z, &o, &AtomicBool::new(false), &|_| {}),
            Err(ExportError::TooLarge(_))
        ));
    }

    #[test]
    fn compression_bomb_is_rejected() {
        let d = tempfile::tempdir().unwrap();
        let mut bomb = vec![b' '; 512 * 1024];
        bomb[0] = b'[';
        *bomb.last_mut().unwrap() = b']';
        let z = make_zip(
            d.path(),
            "bomb.zip",
            &[("Streaming_History_Audio_0.json", &bomb)],
        );
        let mut o = ExportOptions::default();
        o.limits.ratio_min_bytes = 64 * 1024;
        assert_eq!(
            read_spotify_export(&z, &o, &AtomicBool::new(false), &|_| {}),
            Err(ExportError::Suspicious)
        );
        // Default policy only guards entries over 64 MiB: this small one is fine.
        assert!(run(&z).is_ok());
    }

    #[test]
    fn malformed_records_and_files_are_tolerated() {
        let d = tempfile::tempdir().unwrap();
        let bad = r#"[
          42, null, "text", [1,2], {"ts":"garbage","ms_played":100000,"master_metadata_track_name":"T"},
          {"ts":"2021-03-04T12:31:42Z","ms_played":"abc","master_metadata_track_name":"T"},
          {"ts":"2021-03-04T12:31:42Z","ms_played":"90000","master_metadata_track_name":{"nested":1},"skipped":"yes"},
          {"ts":"2021-03-04T12:31:42Z","ms_played":90000.0,"master_metadata_track_name":"Good","master_metadata_album_artist_name":["x"]}
        ]"#;
        let truncated = br#"[{"ts":"2021-03-05T10:00:00Z","ms_played":60000,"master_metadata_track_name":"Cut","master_metadata_album_artist_name":"A"}, {"ts":"2021"#;
        let z = make_zip(
            d.path(),
            "m.zip",
            &[
                ("Streaming_History_Audio_0.json", bad.as_bytes()),
                ("Streaming_History_Audio_1.json", truncated),
                ("Streaming_History_Audio_2.json", b"\xEF\xBB\xBF[]"),
                ("Playlist1.json", b"[[[ not json"),
            ],
        );
        let ex = run(&z).unwrap();
        let titles: Vec<_> = ex.listens.iter().map(|l| l.title.as_str()).collect();
        assert_eq!(titles, ["Good", "Cut"]);
        assert_eq!(ex.summary.bad_records, 6);
        assert_eq!(ex.summary.skipped_non_music, 1);
        assert_eq!(ex.summary.warnings.len(), 2, "{:?}", ex.summary.warnings);
        assert!(ex.summary.warnings.iter().all(|w| w.contains("dosyası")));
    }

    #[test]
    fn cancellation_stops_the_import() {
        let d = tempfile::tempdir().unwrap();
        let mut body = String::from("[");
        for i in 0..2500 {
            if i > 0 {
                body.push(',');
            }
            body.push_str(&format!(
                r#"{{"ts":"2021-03-04T12:{:02}:{:02}Z","ms_played":60000,"master_metadata_track_name":"T{i}","master_metadata_album_artist_name":"A"}}"#,
                (i / 60) % 60,
                i % 60
            ));
        }
        body.push(']');
        let z = make_zip(
            d.path(),
            "c.zip",
            &[("Streaming_History_Audio_0.json", body.as_bytes())],
        );
        // Already cancelled.
        assert_eq!(
            read_spotify_export(
                &z,
                &ExportOptions::default(),
                &AtomicBool::new(true),
                &|_| {}
            ),
            Err(ExportError::Cancelled)
        );
        // Cancelled from the progress callback.
        let cancel = AtomicBool::new(false);
        let calls = Cell::new(0u64);
        let r = read_spotify_export(&z, &ExportOptions::default(), &cancel, &|n| {
            calls.set(n);
            cancel.store(true, Ordering::Relaxed);
        });
        assert_eq!(r, Err(ExportError::Cancelled));
        assert_eq!(calls.get(), 1000);
        // Without cancelling, progress ends at the full count.
        let last = Cell::new(0);
        let ex = read_spotify_export(
            &z,
            &ExportOptions::default(),
            &AtomicBool::new(false),
            &|n| last.set(n),
        )
        .unwrap();
        assert_eq!(ex.listens.len(), 2500);
        assert_eq!(last.get(), 2500);
        // Record limit.
        let mut o = ExportOptions::default();
        o.limits.max_records = 10;
        assert_eq!(
            read_spotify_export(&z, &o, &AtomicBool::new(false), &|_| {}),
            Err(ExportError::TooManyRecords(10))
        );
    }

    #[test]
    fn library_and_playlists_with_matching_helpers() {
        let d = tempfile::tempdir().unwrap();
        let lib = r#"{"tracks":[
            {"artist":"Artist A","album":"Album A","track":"Song A","uri":"spotify:track:4uLU6hMCjMI75M1A2tKUQC"},
            {"artist":"Artist A","album":"Album A","track":"Song A","uri":"spotify:track:4uLU6hMCjMI75M1A2tKUQC"},
            {"artist":"Artist Z","album":"","track":"No Uri","uri":""},
            {"artist":"x","track":null}
          ],
          "albums":[{"artist":"Artist A","album":"Album A","uri":"spotify:album:1111"}],
          "artists":[{"name":"Artist A","uri":"spotify:artist:2222"}],
          "shows":[{"name":"A Podcast","publisher":"P","uri":"spotify:show:3"}]}"#;
        let pls = r#"{"playlists":[
            {"name":"Road","lastModifiedDate":"2021-01-02","description":"d","numberOfFollowers":3,
             "items":[
               {"track":{"trackName":"Song A","artistName":"Artist A","albumName":"Album A","trackUri":"spotify:track:4uLU6hMCjMI75M1A2tKUQC"},"episode":null,"localTrack":null,"addedDate":"2021-01-01"},
               {"track":null,"episode":{"name":"ep"}},
               {"track":{"trackName":"Local","artistName":"","albumName":"","trackUri":"spotify:local:::Local:100"}}
             ]},
            {"name":"Empty","items":[]}
          ]}"#;
        let z = make_zip(
            d.path(),
            "l.zip",
            &[
                ("Spotify Account Data/YourLibrary.json", lib.as_bytes()),
                ("Spotify Account Data/Playlist1.json", pls.as_bytes()),
            ],
        );
        let ex = run(&z).unwrap();
        assert_eq!(ex.liked_tracks.len(), 2);
        assert_eq!(ex.summary.duplicates, 1);
        assert_eq!(ex.saved_albums[0].spotify_id.as_deref(), Some("1111"));
        assert_eq!(ex.followed_artists[0].name, "Artist A");
        assert_eq!(ex.playlists.len(), 2);
        assert_eq!(ex.playlists[0].tracks.len(), 2);
        assert_eq!(ex.playlists[0].last_modified.as_deref(), Some("2021-01-02"));
        assert!(ex.playlists[0].tracks[1].spotify_id.is_none());
        let m = ex.playlists_for_matching();
        assert_eq!(m[0].name, "Road");
        assert_eq!(m[0].tracks[0].artists, ["Artist A"]);
        assert_eq!(m[0].tracks[0].album.as_deref(), Some("Album A"));
        assert!(m[0].tracks[1].artists.is_empty());
        let liked = ex.liked_for_matching();
        assert_eq!(liked.len(), 2);
        assert_eq!(liked[1].title, "No Uri");
        assert!(liked[1].album.is_none());
        assert!(ex.listens.is_empty());
    }

    #[test]
    fn folder_input_is_supported() {
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("Spotify Extended Streaming History");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("endsong_0.json"), EXT).unwrap();
        std::fs::write(d.path().join("Userdata.json"), "{}").unwrap();
        let ex = run(d.path()).unwrap();
        assert_eq!(ex.listens.len(), 3);
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(run(empty.path()), Err(ExportError::NotAnExport));
    }

    #[test]
    fn utc_offset_default_is_applied() {
        let d = tempfile::tempdir().unwrap();
        let z = make_zip(d.path(), "o.zip", &[("endsong_0.json", EXT.as_bytes())]);
        let o = ExportOptions {
            default_utc_offset_min: 180,
            ..Default::default()
        };
        let ex = read_spotify_export(&z, &o, &AtomicBool::new(false), &|_| {}).unwrap();
        assert!(ex.listens.iter().all(|l| l.utc_offset_min == 180));
    }

    #[test]
    fn classify_names() {
        for n in [
            "Streaming_History_Audio_2019-2021_3.json",
            "endsong_12.json",
            "StreamingHistory_music_0.json",
            "StreamingHistory0.json",
        ] {
            assert!(classify(n) == Some(Kind::Listens), "{n}");
        }
        assert!(classify("YourLibrary.json") == Some(Kind::Library));
        assert!(classify("Playlist1.json") == Some(Kind::Playlists));
        for n in [
            "StreamingHistory_podcast_0.json",
            "Streaming_History_Video_2021.json",
            "Userdata.json",
            "Identity.json",
            "Payments.json",
            "Inferences.json",
            "SearchQueries.json",
            "Streaming_History_Audio_0.txt",
        ] {
            assert!(classify(n).is_none(), "{n}");
        }
    }

    #[test]
    fn timestamp_parsing() {
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z"), Some((0, false)));
        assert_eq!(
            parse_timestamp("1970-01-02 00:01"),
            Some((86_460_000, true))
        );
        assert_eq!(
            parse_timestamp("1970-01-01T00:00:01.250Z"),
            Some((1250, false))
        );
        assert_eq!(
            parse_timestamp("1970-01-01T03:00:00+03:00"),
            Some((0, false))
        );
        assert_eq!(
            parse_timestamp("2024-02-29T00:00:00Z").map(|t| t.0 / 1000),
            Some(1_709_164_800)
        );
        for bad in [
            "",
            "2021",
            "2021-13-01T00:00:00Z",
            "2021-01-01T25:00:00Z",
            "ünicode-ünicode-xxx",
            "2021-01-01T00:00:00junk",
        ] {
            assert!(parse_timestamp(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn ended_reason_mapping() {
        assert_eq!(
            ended_reason(Some("trackdone"), None),
            EndedReason::Completed
        );
        assert_eq!(
            ended_reason(Some("fwdbtn"), Some(false)),
            EndedReason::Skipped
        );
        assert_eq!(ended_reason(Some("backbtn"), None), EndedReason::Skipped);
        assert_eq!(
            ended_reason(Some("endplay"), Some(true)),
            EndedReason::Skipped
        );
        assert_eq!(ended_reason(Some("logout"), None), EndedReason::Stopped);
        assert_eq!(
            ended_reason(Some("unexpected-exit-while-paused"), None),
            EndedReason::Stopped
        );
        assert_eq!(ended_reason(Some("trackerror"), None), EndedReason::Error);
        assert_eq!(ended_reason(None, None), EndedReason::Stopped);
    }
}
