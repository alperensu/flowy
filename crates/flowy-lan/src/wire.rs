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

pub use flowy_store::LanEntry;

pub const MAX_PAGE: usize = 200;
pub const DEFAULT_PAGE: usize = 100;
/// Listener limits.
pub const MAX_CONNECTIONS: usize = 16;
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
    },
    PlaylistEntry {
        playlist: String,
        pos: u32,
        entry: LanEntry,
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
