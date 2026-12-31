//! Shared account ("ortak hesap"), host side: the op executor.
//!
//! A paired phone with the edit permission sends small, idempotent ops (like, unlike, add an
//! entry, remove an entry). The host applies each one in its own short `BEGIN IMMEDIATE`
//! transaction on its long-lived write store, records the result in `lan_op_log` (so a replayed
//! `op_id` gets the old answer and nothing is applied twice) and advances the per-client
//! `applied_seq` that the phone uses to retire its optimistic overlay.
//!
//! Inside a transaction nothing here calls a `Store` method: the write store may be the main
//! store's own clone (in-memory databases), which shares one connection mutex.

use std::collections::HashSet;

use flowy_plugin_api::{AlbumRef, ArtistRef, Thumbnail, Track};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Store;
use crate::lan::is_uuid_like;
use crate::library::{
    EntryMove, EntryRemoval, add_entries_with_uids_in, create_playlist_with_id_in,
    delete_playlist_in, insert_entries_at_in, like_in, move_entry_in, playlist_by_public_in,
    playlist_has_track_in, remove_entry_by_uid_in,
};
use crate::list_tools::{SnapshotReason, current_json, current_uids_json};
use crate::local_library::LOCAL_PROVIDER;
use crate::text::{clean_playlist_name, safe_text};

pub const MAX_OPS_PER_BATCH: usize = 50;
/// Largest body of one `POST /v2/library/ops`.
pub const MAX_OPS_BODY: usize = 256 * 1024;
/// Largest single op (serialized).
pub const MAX_SINGLE_OP_BYTES: usize = 64 * 1024;
/// Most items one `entries_add` carries.
pub const MAX_ITEMS_PER_OP: usize = 50;
/// A pack the phone sends stays below this (`< MAX_OPS_BODY`).
pub const MAX_PACK_BYTES: usize = 220 * 1024;
const MAX_TITLE: usize = 256;
const MAX_ARTISTS: usize = 8;
const MAX_ARTIST: usize = 128;
const MAX_ALBUM: usize = 256;
/// Playlists the account may hold (a `playlist_create` beyond it is `rejected (quota)`).
pub const MAX_ACCOUNT_LISTS: i64 = 2_000;
/// How long a deleted playlist's backup (and its `public_id` reservation) lives.
pub const DELETED_BACKUP_SECS: i64 = 14 * 86_400;
/// A playlist under this many entries and younger than [`TEMP_LIST_SECS`] is never backed up.
const TEMP_LIST_ENTRIES: i64 = 3;
const TEMP_LIST_SECS: i64 = 60;
/// Deleted-list backups: per client, in total, and bytes.
pub const BACKUPS_PER_CLIENT: i64 = 20;
pub const BACKUPS_TOTAL: i64 = 50;
pub const BACKUPS_MAX_BYTES: i64 = 16 * 1024 * 1024;
/// One phone may hold at most a quarter of the backup space, and one backup may not be bigger
/// than this (a bigger list is refused for deletion from a phone: it can only be deleted on the
/// computer).
pub const BACKUPS_CLIENT_BYTES: i64 = BACKUPS_MAX_BYTES / 4;
pub const BACKUP_MAX_ONE_BYTES: i64 = 3 * 1024 * 1024;
/// Audit rows kept at most (the last 24 hours are kept only up to this ceiling).
pub const AUDIT_MAX_ROWS: i64 = 10_000;
/// Lists deleted by phones within the window before the owner is warned (host wide).
pub const DESTRUCTIVE_DELETED_LISTS_LIMIT: i64 = 5;
/// Window of the destructive-rate warning.
pub const DESTRUCTIVE_WINDOW_SECS: i64 = 600;
/// Entries one list may lose from a phone within the window before the owner is warned.
pub const DESTRUCTIVE_REMOVED_LIMIT: i64 = 50;
const OP_LOG_CEILING_AGE_SECS: i64 = 90 * 86_400;
const OP_LOG_CLIENT_CEILING: i64 = 20_000;
const OP_LOG_GLOBAL_CEILING: i64 = 100_000;
/// Age-independent hard caps (a client that never acknowledges cannot fill the disk).
const OP_LOG_CLIENT_HARD: i64 = 50_000;
const OP_LOG_GLOBAL_HARD: i64 = 200_000;
/// Longest track duration the host stores (a day); anything above is a lie.
const MAX_DURATION_MS: u64 = 24 * 3_600_000;

// ---- wire shapes of the ops ---------------------------------------------------------------

/// Where an entry goes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "pos", rename_all = "snake_case")]
pub enum Anchor {
    Start,
    #[default]
    End,
    After {
        entry_uid: String,
    },
}

/// A track as an op names it. The host builds the stored track from it itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpTrack {
    Ytmusic {
        id: String,
        title: String,
        #[serde(default)]
        artists: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        album: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    /// A file the host itself shares (resolved against its published folders).
    HostLocal { track_id: String },
}

/// Identity of a track (enough for an unlike or a removal hint).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OpTrackKey {
    Ytmusic { id: String },
    HostLocal { track_id: String },
}

impl OpTrack {
    pub fn key(&self) -> OpTrackKey {
        match self {
            OpTrack::Ytmusic { id, .. } => OpTrackKey::Ytmusic { id: id.clone() },
            OpTrack::HostLocal { track_id } => OpTrackKey::HostLocal {
                track_id: track_id.clone(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpEntryAdd {
    pub entry_uid: String,
    pub track: OpTrack,
}

/// The ops. Anything else is answered `rejected (unsupported_kind)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LibraryOp {
    LikeSet {
        track: OpTrack,
    },
    LikeUnset {
        track: OpTrackKey,
    },
    EntriesAdd {
        playlist_id: String,
        items: Vec<OpEntryAdd>,
        #[serde(default)]
        anchor: Anchor,
    },
    EntryRemove {
        playlist_id: String,
        entry_uid: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track_hint: Option<OpTrackKey>,
    },
    /// Slice 2: a playlist made on the phone. `client_uid` becomes the list's `public_id`.
    PlaylistCreate {
        client_uid: String,
        name: String,
    },
    PlaylistDelete {
        playlist_id: String,
    },
    PlaylistRename {
        playlist_id: String,
        name: String,
    },
    EntryMove {
        playlist_id: String,
        entry_uid: String,
        anchor: Anchor,
    },
    /// Slice 3: many likes at once (the local library's migration).
    LikesImport {
        items: Vec<OpTrack>,
    },
}

impl LibraryOp {
    pub fn kind(&self) -> &'static str {
        match self {
            LibraryOp::LikeSet { .. } => "like_set",
            LibraryOp::LikeUnset { .. } => "like_unset",
            LibraryOp::EntriesAdd { .. } => "entries_add",
            LibraryOp::EntryRemove { .. } => "entry_remove",
            LibraryOp::PlaylistCreate { .. } => "playlist_create",
            LibraryOp::PlaylistDelete { .. } => "playlist_delete",
            LibraryOp::PlaylistRename { .. } => "playlist_rename",
            LibraryOp::EntryMove { .. } => "entry_move",
            LibraryOp::LikesImport { .. } => "likes_import",
        }
    }
}

/// One op as it arrives: the envelope is typed, the op itself stays a `Value` so an unknown
/// `kind` drops only its own slot.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct RawOp {
    pub op_id: String,
    #[serde(default)]
    pub base_revision: i64,
    #[serde(default)]
    pub client_ts_ms: i64,
    pub op: Value,
}

// ---- results ------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpStatus {
    Applied,
    AlreadyApplied,
    Dropped,
    Rejected,
    NotProcessed,
}

/// The answer for one op (`op_id` matches the request slot).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpResult {
    pub op_id: String,
    pub status: OpStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// `playlist_create`: the id the list has on the host (its `client_uid`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapped_playlist_id: Option<String>,
}

impl OpResult {
    fn bare(op_id: &str, status: OpStatus) -> Self {
        Self {
            op_id: op_id.to_string(),
            status,
            host_seq: None,
            added: None,
            skipped: None,
            reason: None,
            code: None,
            mapped_playlist_id: None,
        }
    }

    fn rejected(op_id: &str, code: &str) -> Self {
        Self {
            code: Some(code.to_string()),
            ..Self::bare(op_id, OpStatus::Rejected)
        }
    }

    fn not_processed(op_id: &str, code: &str) -> Self {
        Self {
            code: Some(code.to_string()),
            ..Self::bare(op_id, OpStatus::NotProcessed)
        }
    }
}

/// What a batch changed, for the desktop (refresh, toast, warning).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryEditSummary {
    /// Cleaned label of the device that sent the batch.
    pub device_label: String,
    pub likes_changed: bool,
    /// Local playlists (row ids) whose entries changed.
    pub playlists_changed: Vec<i64>,
    pub entries_added: u32,
    pub entries_removed: u32,
    /// A playlist was made, renamed, deleted or reordered (the catalog changed).
    pub lists_changed: bool,
    /// Playlists a phone deleted in this batch (each with a backup the owner can restore).
    pub lists_deleted: Vec<DeletedList>,
    /// A `playlist_delete` was held back because the backup space is full.
    pub backup_quota_full: bool,
    /// Ops that were valid but whose target is gone.
    pub dropped: u32,
    /// Set when one list lost more than [`DESTRUCTIVE_REMOVED_LIMIT`] entries to a phone in
    /// the last [`DESTRUCTIVE_WINDOW_SECS`].
    pub destructive: Option<DestructiveWarning>,
    /// Set when phones deleted more than [`DESTRUCTIVE_DELETED_LISTS_LIMIT`] lists within the
    /// window (the count).
    pub mass_deleted_lists: Option<i64>,
    /// Record sync: deletions of this device that wait for the owner's answer (`sync`).
    pub deletions_held: usize,
    /// Record sync: the listening history or the statistics changed.
    pub history_changed: bool,
    /// Record sync: a clearing or removals of this device that wait for the owner's answer.
    pub history_held: usize,
}

/// A playlist a phone deleted, with the backup that can bring it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedList {
    pub backup_id: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestructiveWarning {
    pub playlist_name: String,
    pub removed: i64,
}

/// Why a whole request is refused (the HTTP layer maps these).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpsError {
    /// The device is revoked or unknown.
    Unauthorized,
    /// The device may not edit.
    EditsOff,
    /// Another active device owns this `client_id`.
    ClientConflict,
    /// The device is bound to a different `client_id`.
    ClientMismatch,
    /// The database failed (a transient condition: the phone backs off and retries).
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpsOutcome {
    pub results: Vec<OpResult>,
    /// Highest apply sequence of this client (never lowered by pruning).
    pub device_applied_seq: i64,
    pub summary: LibraryEditSummary,
    pub error: Option<OpsError>,
    /// A database error ended the batch early: `results` and `summary` cover what committed
    /// before it, the caller still reports that and then answers with an internal error.
    pub db_failed: bool,
}

/// Outside knowledge the executor needs (the YouTube Music crate is not a dependency of the
/// store).
#[derive(Clone, Copy)]
pub struct OpEnv {
    pub valid_video_id: fn(&str) -> bool,
    pub video_thumbnails: fn(&str) -> Vec<Thumbnail>,
}

/// Request of one batch.
pub struct OpsRequest<'a> {
    pub device_id: &'a str,
    /// `client_id` the phone sent in the body (or `hello` header).
    pub client_id: Option<&'a str>,
    /// Highest `host_seq` the phone has seen answered; the log is pruned up to it.
    pub acked_through: i64,
    pub ops: &'a [RawOp],
}

/// A pairing that would take a phone identity an active device holds, without the owner having
/// been shown that device (or it changed meanwhile): nothing is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairConflict;

// ---- client binding -----------------------------------------------------------------------

/// Binds (or checks) the phone identity of a device inside the caller's transaction; returns
/// the key every client table uses (the `client_id` once bound, else the device id).
///
/// The binding device must be active with a valid token inside this same transaction (a
/// device revoked a moment ago can never complete a bind). An identity an older active device
/// holds is always a conflict here: moving it to a new pairing needs the owner's approval at
/// pairing time ([`Store::lan_pair_device`]).
pub(crate) fn bind_client_in(
    tx: &rusqlite::Transaction<'_>,
    device_id: &str,
    claimed: Option<&str>,
    now: i64,
) -> Result<String, OpsError> {
    let db = |_: rusqlite::Error| OpsError::Internal;
    let stored: Option<(Option<String>, bool)> = tx
        .query_row(
            "SELECT client_id, (state = 'active' AND token_digest IS NOT NULL)
             FROM lan_devices WHERE device_id = ?1",
            [device_id],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
        )
        .optional()
        .map_err(db)?;
    let Some((stored, valid)) = stored else {
        return Err(OpsError::Unauthorized);
    };
    if !valid {
        return Err(OpsError::Unauthorized);
    }
    match (stored, claimed) {
        (Some(s), Some(c)) if s != c => Err(OpsError::ClientMismatch),
        (Some(s), _) => Ok(s),
        (None, None) => Ok(device_id.to_string()),
        (None, Some(c)) => {
            if !is_uuid_like(c) {
                return Err(OpsError::ClientMismatch);
            }
            let held: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM lan_devices
                     WHERE client_id = ?1 AND state = 'active' AND device_id != ?2)",
                    params![c, device_id],
                    |r| r.get(0),
                )
                .map_err(db)?;
            if held {
                return Err(OpsError::ClientConflict);
            }
            tx.execute(
                "UPDATE lan_devices SET client_id = ?1 WHERE device_id = ?2 AND client_id IS NULL",
                params![c, device_id],
            )
            .map_err(db)?;
            // What was recorded under the fallback key (the device id) moves to the identity.
            tx.execute(
                "UPDATE OR IGNORE lan_op_log SET client_id = ?1 WHERE client_id = ?2",
                params![c, device_id],
            )
            .map_err(db)?;
            tx.execute("DELETE FROM lan_op_log WHERE client_id = ?1", [device_id])
                .map_err(db)?;
            tx.execute(
                "UPDATE OR IGNORE lan_client_uid_map SET client_id = ?1 WHERE client_id = ?2",
                params![c, device_id],
            )
            .map_err(db)?;
            tx.execute(
                "DELETE FROM lan_client_uid_map WHERE client_id = ?1",
                [device_id],
            )
            .map_err(db)?;
            let old: Option<i64> = tx
                .query_row(
                    "SELECT applied_seq FROM lan_client_state WHERE client_id = ?1",
                    [device_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(db)?;
            if let Some(old) = old {
                tx.execute(
                    "INSERT INTO lan_client_state (client_id, applied_seq, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(client_id) DO UPDATE SET
                         applied_seq = MAX(applied_seq, excluded.applied_seq),
                         updated_at = excluded.updated_at",
                    params![c, old, now],
                )
                .map_err(db)?;
                tx.execute(
                    "DELETE FROM lan_client_state WHERE client_id = ?1",
                    [device_id],
                )
                .map_err(db)?;
            }
            Ok(c.to_string())
        }
    }
}

// ---- parsing and validation ---------------------------------------------------------------

fn clean_list(items: &[String], max_items: usize, max_len: usize) -> Vec<String> {
    items
        .iter()
        .map(|s| safe_text(s, max_len).trim().to_string())
        .filter(|s| !s.is_empty())
        .take(max_items)
        .collect()
}

/// Parses one op. `Err(code)` is the `rejected` code.
fn parse_op(v: &Value, env: &OpEnv) -> Result<LibraryOp, &'static str> {
    let Some(kind) = v.get("kind").and_then(Value::as_str) else {
        return Err("bad_op");
    };
    if !matches!(
        kind,
        "like_set"
            | "like_unset"
            | "entries_add"
            | "entry_remove"
            | "playlist_create"
            | "playlist_delete"
            | "playlist_rename"
            | "entry_move"
            | "likes_import"
    ) {
        return Err("unsupported_kind");
    }
    if serde_json::to_vec(v).map_or(usize::MAX, |b| b.len()) > MAX_SINGLE_OP_BYTES {
        return Err("bad_op");
    }
    // A track of another computer (`lan`) is recognised before the strict parse, so it gets
    // its own code instead of a generic one.
    let foreign = |t: Option<&Value>| {
        t.and_then(|t| t.get("kind"))
            .and_then(Value::as_str)
            .is_some_and(|k| k == "lan")
    };
    match kind {
        "like_set" | "like_unset" if foreign(v.get("track")) => return Err("foreign_lan_track"),
        "entries_add"
            if v.get("items")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|i| foreign(i.get("track")))) =>
        {
            return Err("foreign_lan_track");
        }
        "likes_import"
            if v.get("items")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|i| foreign(Some(i)))) =>
        {
            return Err("foreign_lan_track");
        }
        _ => {}
    }
    let op: LibraryOp = serde_json::from_value(v.clone()).map_err(|_| "bad_op")?;
    match &op {
        LibraryOp::LikeSet { track } => check_track(track, env)?,
        LibraryOp::LikeUnset { track } => check_key(track, env)?,
        LibraryOp::EntriesAdd {
            playlist_id,
            items,
            anchor,
        } => {
            if !is_uuid_like(playlist_id) || items.is_empty() || items.len() > MAX_ITEMS_PER_OP {
                return Err("bad_op");
            }
            let mut seen = HashSet::new();
            for i in items {
                if !is_uuid_like(&i.entry_uid) || !seen.insert(i.entry_uid.as_str()) {
                    return Err("bad_op");
                }
                check_track(&i.track, env)?;
            }
            check_anchor(anchor)?;
        }
        LibraryOp::EntryRemove {
            playlist_id,
            entry_uid,
            track_hint,
        } => {
            if !is_uuid_like(playlist_id) || !is_uuid_like(entry_uid) {
                return Err("bad_op");
            }
            if let Some(h) = track_hint {
                check_key(h, env)?;
            }
        }
        LibraryOp::PlaylistCreate { client_uid, name } => {
            if !is_uuid_like(client_uid) || clean_playlist_name(name).is_none() {
                return Err("bad_op");
            }
        }
        LibraryOp::PlaylistDelete { playlist_id } => {
            if !is_uuid_like(playlist_id) {
                return Err("bad_op");
            }
        }
        LibraryOp::PlaylistRename { playlist_id, name } => {
            if !is_uuid_like(playlist_id) || clean_playlist_name(name).is_none() {
                return Err("bad_op");
            }
        }
        LibraryOp::EntryMove {
            playlist_id,
            entry_uid,
            anchor,
        } => {
            if !is_uuid_like(playlist_id) || !is_uuid_like(entry_uid) {
                return Err("bad_op");
            }
            check_anchor(anchor)?;
        }
        LibraryOp::LikesImport { items } => {
            if items.is_empty() || items.len() > MAX_ITEMS_PER_OP {
                return Err("bad_op");
            }
            for t in items {
                check_track(t, env)?;
            }
        }
    }
    Ok(op)
}

fn check_anchor(a: &Anchor) -> Result<(), &'static str> {
    match a {
        Anchor::After { entry_uid } if !is_uuid_like(entry_uid) => Err("bad_op"),
        _ => Ok(()),
    }
}

fn check_key(k: &OpTrackKey, env: &OpEnv) -> Result<(), &'static str> {
    match k {
        OpTrackKey::Ytmusic { id } if (env.valid_video_id)(id) => Ok(()),
        OpTrackKey::HostLocal { track_id } if is_uuid_like(track_id) => Ok(()),
        _ => Err("bad_op"),
    }
}

fn check_track(t: &OpTrack, env: &OpEnv) -> Result<(), &'static str> {
    match t {
        OpTrack::Ytmusic { id, .. } if (env.valid_video_id)(id) => Ok(()),
        OpTrack::HostLocal { track_id } if is_uuid_like(track_id) => Ok(()),
        _ => Err("bad_op"),
    }
}

/// What turning an op's track into a stored track found.
#[allow(clippy::large_enum_variant)]
enum Resolved {
    Track(Track),
    /// The file is no longer published (or never was).
    Unavailable,
}

fn resolve_track(
    tx: &rusqlite::Transaction<'_>,
    t: &OpTrack,
    env: &OpEnv,
) -> anyhow::Result<Resolved> {
    Ok(match t {
        OpTrack::Ytmusic {
            id,
            title,
            artists,
            album,
            duration_ms,
        } => {
            let title = safe_text(title, MAX_TITLE).trim().to_string();
            let album = album
                .as_deref()
                .map(|a| safe_text(a, MAX_ALBUM).trim().to_string())
                .filter(|a| !a.is_empty());
            Resolved::Track(Track {
                provider: "ytmusic".to_string(),
                id: id.clone(),
                title: if title.is_empty() { id.clone() } else { title },
                artists: clean_list(artists, MAX_ARTISTS, MAX_ARTIST)
                    .into_iter()
                    .map(|name| ArtistRef { id: None, name })
                    .collect(),
                album: album.map(|name| AlbumRef {
                    id: String::new(),
                    name,
                }),
                duration_ms: duration_ms.filter(|d| *d <= MAX_DURATION_MS),
                thumbnails: (env.video_thumbnails)(id),
                explicit: false,
                view_count: None,
            })
        }
        OpTrack::HostLocal { track_id } => match crate::lan::published_track_in(tx, track_id)? {
            Some(rec) => Resolved::Track(rec.to_track()),
            None => Resolved::Unavailable,
        },
    })
}

/// Stored `(provider, id)` of a key.
fn key_pair(k: &OpTrackKey) -> (&'static str, &str) {
    match k {
        OpTrackKey::Ytmusic { id } => ("ytmusic", id),
        OpTrackKey::HostLocal { track_id } => (LOCAL_PROVIDER, track_id),
    }
}

// ---- execution ----------------------------------------------------------------------------

/// What one op did, before it is logged.
enum Done {
    /// The op cannot run now (nothing was written for it); the batch stops here and the
    /// phone pauses this op and the ones behind it.
    NotProcessed(&'static str),
    /// A change was made.
    Applied {
        added: Option<u32>,
        skipped: Option<u32>,
    },
    /// Nothing to do (the intent already holds).
    Already,
    Dropped(&'static str),
    Rejected(&'static str),
}

struct BatchState {
    device_id: String,
    snapshotted: HashSet<(i64, &'static str)>,
    summary: LibraryEditSummary,
    /// `playlist_create`: the id the answer reports.
    mapped: Option<String>,
}

fn run_op(
    tx: &rusqlite::Transaction<'_>,
    op: &LibraryOp,
    env: &OpEnv,
    st: &mut BatchState,
    key: &str,
    label: &str,
    now: i64,
) -> anyhow::Result<Done> {
    Ok(match op {
        LibraryOp::LikeSet { track } => {
            let t = match resolve_track(tx, track, env)? {
                Resolved::Track(t) => t,
                Resolved::Unavailable => return Ok(Done::Dropped("track_unavailable")),
            };
            let count: i64 = tx.query_row("SELECT COUNT(*) FROM liked", [], |r| r.get(0))?;
            let exists = tx
                .query_row(
                    "SELECT 1 FROM liked WHERE provider = ?1 AND id = ?2",
                    params![t.provider, t.id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !exists && count >= Store::MAX_MIRROR_LIKES as i64 {
                return Ok(Done::Rejected("quota"));
            }
            if like_in(tx, &t, now)? {
                st.summary.likes_changed = true;
                audit_in(tx, now, key, label, Audit::code("like_set", 1))?;
                Done::Applied {
                    added: None,
                    skipped: None,
                }
            } else {
                Done::Already
            }
        }
        LibraryOp::LikeUnset { track } => {
            let (provider, id) = key_pair(track);
            if crate::sync::remote_unlike_in(tx, &st.device_id, provider, id)? {
                st.summary.likes_changed = true;
                audit_in(tx, now, key, label, Audit::code("like_unset", 1))?;
                Done::Applied {
                    added: None,
                    skipped: None,
                }
            } else {
                Done::Already
            }
        }
        LibraryOp::EntriesAdd {
            playlist_id,
            items,
            anchor,
        } => {
            let Some(pl) = playlist_by_public_in(tx, playlist_id)? else {
                return Ok(Done::Dropped("playlist_deleted"));
            };
            let mut tracks: Vec<(String, Track)> = Vec::new();
            let mut unavailable = 0u32;
            for i in items {
                match resolve_track(tx, &i.track, env)? {
                    Resolved::Track(t) => tracks.push((i.entry_uid.clone(), t)),
                    Resolved::Unavailable => unavailable += 1,
                }
            }
            if tracks.is_empty() {
                return Ok(Done::Dropped("track_unavailable"));
            }
            let have: i64 = tx.query_row(
                "SELECT COUNT(*) FROM playlist_tracks WHERE playlist_id = ?1",
                [pl],
                |r| r.get(0),
            )?;
            if have + tracks.len() as i64 > Store::MAX_MIRROR_LIST_ENTRIES as i64 {
                return Ok(Done::Rejected("quota"));
            }
            // A phone's bulk add is a remote edit: its copy goes to the remote budget (never
            // the ordinary FIFO the desktop's own snapshots live in), one per list and batch.
            let bulk = (tracks.len() > 1 && st.snapshotted.insert((pl, "remote_edit")))
                .then_some(SnapshotReason::RemoteEdit);
            let (added, skipped) = insert_entries_at_in(tx, pl, &tracks, anchor, bulk, now)?;
            let skipped = skipped + unavailable;
            if added > 0 {
                st.summary.entries_added += added;
                if !st.summary.playlists_changed.contains(&pl) {
                    st.summary.playlists_changed.push(pl);
                }
                audit_in(
                    tx,
                    now,
                    key,
                    label,
                    Audit::code("entries_add", i64::from(added))
                        .list(playlist_id, &list_name(tx, pl)?),
                )?;
                Done::Applied {
                    added: Some(added),
                    skipped: Some(skipped),
                }
            } else {
                Done::Already
            }
        }
        LibraryOp::EntryRemove {
            playlist_id,
            entry_uid,
            track_hint,
        } => {
            let Some(pl) = playlist_by_public_in(tx, playlist_id)? else {
                return Ok(Done::Dropped("playlist_deleted"));
            };
            // At most one RemoteEdit snapshot per list and batch; the right is spent only by a
            // removal that really took a row (a no-op removal must not leave a later real one
            // without its snapshot).
            let snapshot = (!st.snapshotted.contains(&(pl, "remote_edit")))
                .then_some(SnapshotReason::RemoteEdit);
            match remove_entry_by_uid_in(tx, pl, entry_uid, snapshot, now)? {
                EntryRemoval::Removed { .. } => {
                    st.snapshotted.insert((pl, "remote_edit"));
                    st.summary.entries_removed += 1;
                    if !st.summary.playlists_changed.contains(&pl) {
                        st.summary.playlists_changed.push(pl);
                    }
                    let name: String =
                        tx.query_row("SELECT name FROM playlists WHERE id = ?1", [pl], |r| {
                            r.get(0)
                        })?;
                    tx.execute(
                        "INSERT INTO lan_audit_log
                             (at, client_id, device_label, summary_code, count, removed_count,
                              playlist_public_id, target_name)
                         VALUES (?1, ?2, ?3, 'entry_remove', 1, 1, ?4, ?5)",
                        params![
                            now,
                            key,
                            safe_text(label, 48),
                            playlist_id,
                            safe_text(&name, 100)
                        ],
                    )?;
                    Done::Applied {
                        added: None,
                        skipped: None,
                    }
                }
                EntryRemoval::Missing => {
                    // The row is gone. If the phone's hint still sits in the list the entry was
                    // replaced (a snapshot restore); removing "the same song" would take the
                    // wrong copy, so nothing is removed.
                    let hint_present = match track_hint {
                        Some(h) => {
                            let (p, i) = key_pair(h);
                            playlist_has_track_in(tx, pl, p, i)?
                        }
                        None => false,
                    };
                    if hint_present {
                        Done::Dropped("entry_replaced")
                    } else {
                        Done::Already
                    }
                }
            }
        }
        LibraryOp::PlaylistCreate { client_uid, name } => {
            let Some(name) = clean_playlist_name(name) else {
                return Ok(Done::Rejected("bad_op"));
            };
            let mapped: Option<String> = tx
                .query_row(
                    "SELECT public_id FROM lan_client_uid_map WHERE client_id = ?1 AND client_uid = ?2",
                    params![key, client_uid],
                    |r| r.get(0),
                )
                .optional()?;
            let live = playlist_by_public_in(tx, client_uid)?;
            if live.is_some() {
                // The same phone asked for it before: nothing to do. Anyone else's list (a
                // desktop list, another phone's) with this id is a conflict, never a merge.
                if mapped.is_some() {
                    st.mapped = Some(client_uid.clone());
                    return Ok(Done::Already);
                }
                return Ok(Done::Rejected("uid_conflict"));
            }
            let reserved = tx
                .query_row(
                    "SELECT 1 FROM lan_deleted_playlist_snapshots
                     WHERE public_id = ?1 AND restored_at IS NULL AND expires_at > ?2",
                    params![client_uid, now],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if reserved {
                return Ok(Done::Rejected("uid_conflict"));
            }
            let lists: i64 = tx.query_row("SELECT COUNT(*) FROM playlists", [], |r| r.get(0))?;
            if lists >= MAX_ACCOUNT_LISTS {
                return Ok(Done::Rejected("quota"));
            }
            create_playlist_with_id_in(tx, &name, client_uid, now)?;
            tx.execute(
                "INSERT OR REPLACE INTO lan_client_uid_map (client_id, client_uid, public_id, created_at)
                 VALUES (?1, ?2, ?2, ?3)",
                params![key, client_uid, now],
            )?;
            st.mapped = Some(client_uid.clone());
            st.summary.lists_changed = true;
            audit_in(
                tx,
                now,
                key,
                label,
                Audit::code("playlist_create", 1).list(client_uid, &name),
            )?;
            Done::Applied {
                added: None,
                skipped: None,
            }
        }
        LibraryOp::PlaylistRename { playlist_id, name } => {
            let Some(pl) = playlist_by_public_in(tx, playlist_id)? else {
                return Ok(Done::Dropped("playlist_deleted"));
            };
            let Some(name) = clean_playlist_name(name) else {
                return Ok(Done::Rejected("bad_op"));
            };
            if list_name(tx, pl)? == name {
                return Ok(Done::Already);
            }
            crate::library::rename_playlist_in(tx, pl, &name, now)?;
            st.summary.lists_changed = true;
            audit_in(
                tx,
                now,
                key,
                label,
                Audit::code("playlist_rename", 1).list(playlist_id, &name),
            )?;
            Done::Applied {
                added: None,
                skipped: None,
            }
        }
        LibraryOp::EntryMove {
            playlist_id,
            entry_uid,
            anchor,
        } => {
            let Some(pl) = playlist_by_public_in(tx, playlist_id)? else {
                return Ok(Done::Dropped("playlist_deleted"));
            };
            match move_entry_in(tx, pl, entry_uid, anchor, now)? {
                EntryMove::Moved => {
                    if !st.summary.playlists_changed.contains(&pl) {
                        st.summary.playlists_changed.push(pl);
                    }
                    audit_in(
                        tx,
                        now,
                        key,
                        label,
                        Audit::code("entry_move", 1).list(playlist_id, &list_name(tx, pl)?),
                    )?;
                    Done::Applied {
                        added: None,
                        skipped: None,
                    }
                }
                EntryMove::InPlace => Done::Already,
                EntryMove::Missing => Done::Dropped("entry_deleted"),
            }
        }
        LibraryOp::PlaylistDelete { playlist_id } => {
            let Some(pl) = playlist_by_public_in(tx, playlist_id)? else {
                // Already gone: the intent holds.
                return Ok(Done::Already);
            };
            let (name, created_at): (String, i64) = tx.query_row(
                "SELECT name, created_at FROM playlists WHERE id = ?1",
                [pl],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let entries: i64 = tx.query_row(
                "SELECT COUNT(*) FROM playlist_tracks WHERE playlist_id = ?1",
                [pl],
                |r| r.get(0),
            )?;
            // A scratch list (a few entries, made a minute ago) is not worth a backup.
            let scratch =
                entries < TEMP_LIST_ENTRIES && now.saturating_sub(created_at) < TEMP_LIST_SECS;
            let mut backup_id = None;
            if !scratch {
                // What expired or was restored goes first, and only that: a protected backup is
                // never pushed out to make room. Nothing is deleted before this check passes.
                prune_deleted_backups_in(tx, now)?;
                let tracks = format!("[{}]", current_json(tx, pl)?.join(","));
                let uids = current_uids_json(tx, pl)?;
                let size = i64::try_from(tracks.len() + uids.len()).unwrap_or(i64::MAX);
                if size > BACKUP_MAX_ONE_BYTES {
                    // Too big to keep a backup of: the phone may not delete it (nothing is
                    // written); the owner can delete it on the computer.
                    return Ok(Done::Rejected("backup_too_large"));
                }
                // Sizes are bytes (`LENGTH` of a text counts characters).
                let (mine, total, bytes, my_bytes): (i64, i64, i64, i64) = tx.query_row(
                    "SELECT
                       COALESCE(SUM(client_id = ?1), 0),
                       COUNT(*),
                       COALESCE(SUM(LENGTH(CAST(tracks_json AS BLOB))
                                    + LENGTH(CAST(entry_uids_json AS BLOB))), 0),
                       COALESCE(SUM(CASE WHEN client_id = ?1 THEN
                                    LENGTH(CAST(tracks_json AS BLOB))
                                    + LENGTH(CAST(entry_uids_json AS BLOB)) ELSE 0 END), 0)
                     FROM lan_deleted_playlist_snapshots",
                    [key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )?;
                if mine >= BACKUPS_PER_CLIENT
                    || total >= BACKUPS_TOTAL
                    || bytes.saturating_add(size) > BACKUPS_MAX_BYTES
                    || my_bytes.saturating_add(size) > BACKUPS_CLIENT_BYTES
                {
                    return Ok(Done::NotProcessed("backup_quota_full"));
                }
                tx.execute(
                    "INSERT INTO lan_deleted_playlist_snapshots
                         (public_id, name, client_id, device_label, taken_at, expires_at,
                          track_count, tracks_json, entry_uids_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        playlist_id,
                        name,
                        key,
                        safe_text(label, 48),
                        now,
                        now + DELETED_BACKUP_SECS,
                        entries,
                        tracks,
                        uids
                    ],
                )?;
                backup_id = Some(tx.last_insert_rowid());
            }
            delete_playlist_in(tx, pl)?;
            if scratch {
                tx.execute(
                    "DELETE FROM lan_client_uid_map WHERE public_id = ?1",
                    [playlist_id],
                )?;
            }
            st.summary.lists_changed = true;
            if let Some(backup_id) = backup_id {
                st.summary.lists_deleted.push(DeletedList {
                    backup_id,
                    name: safe_text(&name, 100),
                });
            }
            audit_in(
                tx,
                now,
                key,
                label,
                Audit::code("playlist_delete", 1)
                    .list(playlist_id, &name)
                    .deleted_lists(1),
            )?;
            Done::Applied {
                added: None,
                skipped: None,
            }
        }
        LibraryOp::LikesImport { items } => {
            let mut tracks = Vec::new();
            let mut skipped = 0u32;
            for it in items {
                match resolve_track(tx, it, env)? {
                    Resolved::Track(t) => tracks.push(t),
                    Resolved::Unavailable => skipped += 1,
                }
            }
            if tracks.is_empty() {
                return Ok(Done::Dropped("track_unavailable"));
            }
            let mut count: i64 = tx.query_row("SELECT COUNT(*) FROM liked", [], |r| r.get(0))?;
            let mut added = 0u32;
            let mut full = false;
            for t in &tracks {
                let exists = tx
                    .query_row(
                        "SELECT 1 FROM liked WHERE provider = ?1 AND id = ?2",
                        params![t.provider, t.id],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if exists {
                    skipped += 1;
                } else if count >= Store::MAX_MIRROR_LIKES as i64 {
                    full = true;
                    skipped += 1;
                } else if like_in(tx, t, now)? {
                    count += 1;
                    added += 1;
                }
            }
            if added == 0 {
                return Ok(if full {
                    Done::Rejected("quota")
                } else {
                    Done::Already
                });
            }
            st.summary.likes_changed = true;
            audit_in(
                tx,
                now,
                key,
                label,
                Audit::code("likes_import", i64::from(added)),
            )?;
            Done::Applied {
                added: Some(added),
                skipped: Some(skipped),
            }
        }
    })
}

fn list_name(tx: &rusqlite::Transaction<'_>, pl: i64) -> anyhow::Result<String> {
    Ok(
        tx.query_row("SELECT name FROM playlists WHERE id = ?1", [pl], |r| {
            r.get(0)
        })?,
    )
}

/// One row of the audit log (what the Devices screen lists and the warnings count).
struct Audit<'a> {
    code: &'a str,
    count: i64,
    removed: i64,
    deleted_lists: i64,
    list: Option<(&'a str, &'a str)>,
}

impl<'a> Audit<'a> {
    fn code(code: &'a str, count: i64) -> Self {
        Self {
            code,
            count,
            removed: 0,
            deleted_lists: 0,
            list: None,
        }
    }

    fn list(mut self, public_id: &'a str, name: &'a str) -> Self {
        self.list = Some((public_id, name));
        self
    }

    fn deleted_lists(mut self, n: i64) -> Self {
        self.deleted_lists = n;
        self
    }
}

fn audit_in(
    tx: &rusqlite::Transaction<'_>,
    now: i64,
    key: &str,
    label: &str,
    a: Audit<'_>,
) -> anyhow::Result<()> {
    let (public, name) = a
        .list
        .map_or((None, None), |(p, n)| (Some(p), Some(safe_text(n, 100))));
    tx.execute(
        "INSERT INTO lan_audit_log
             (at, client_id, device_label, summary_code, count, removed_count,
              deleted_playlists_count, playlist_public_id, target_name)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            now,
            key,
            safe_text(label, 48),
            a.code,
            a.count,
            a.removed,
            a.deleted_lists,
            public,
            name
        ],
    )?;
    Ok(())
}

/// The likes a phone changed by record sync, as one row of the audit log.
pub(crate) fn audit_sync_in(
    tx: &rusqlite::Transaction<'_>,
    now: i64,
    key: &str,
    label: &str,
    changed: usize,
) -> anyhow::Result<()> {
    let n = i64::try_from(changed)?;
    audit_in(tx, now, key, label, Audit::code("like_sync", n))?;
    prune_audit_in(tx, now)
}

/// Backups that expired (14 days) or were restored are dropped, and the `client_uid` rows of
/// lists that are neither alive nor backed up go with them.
fn prune_deleted_backups_in(tx: &rusqlite::Transaction<'_>, now: i64) -> anyhow::Result<()> {
    tx.execute(
        "DELETE FROM lan_deleted_playlist_snapshots
         WHERE expires_at <= ?1 OR restored_at IS NOT NULL",
        [now],
    )?;
    tx.execute(
        "DELETE FROM lan_client_uid_map
         WHERE public_id NOT IN (SELECT public_id FROM playlists WHERE public_id IS NOT NULL)
           AND public_id NOT IN (SELECT public_id FROM lan_deleted_playlist_snapshots)",
        [],
    )?;
    Ok(())
}

/// Lists phones deleted within the window, host wide; `Some(n)` when over the limit.
fn mass_deleted_in(tx: &rusqlite::Transaction<'_>, now: i64) -> anyhow::Result<Option<i64>> {
    let n: i64 = tx.query_row(
        "SELECT COALESCE(SUM(deleted_playlists_count), 0) FROM lan_audit_log WHERE at >= ?1",
        [now - DESTRUCTIVE_WINDOW_SECS],
        |r| r.get(0),
    )?;
    Ok((n > DESTRUCTIVE_DELETED_LISTS_LIMIT).then_some(n))
}

fn device_state_in(
    tx: &rusqlite::Transaction<'_>,
    device_id: &str,
) -> rusqlite::Result<Option<(bool, bool, String)>> {
    tx.query_row(
        "SELECT (state = 'active' AND token_digest IS NOT NULL), allow_edit, label
         FROM lan_devices WHERE device_id = ?1",
        [device_id],
        |r| {
            Ok((
                r.get::<_, i64>(0)? != 0,
                r.get::<_, i64>(1)? != 0,
                r.get::<_, String>(2)?,
            ))
        },
    )
    .optional()
}

impl Store {
    /// Binds (or checks) the phone identity of a device outside an op batch (`hello`). Returns
    /// the key the client tables use.
    pub fn lan_bind_client(
        &self,
        device_id: &str,
        claimed: &str,
    ) -> anyhow::Result<Result<String, OpsError>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let r = bind_client_in(&tx, device_id, Some(claimed), now);
        if r.is_ok() {
            tx.commit()?;
        }
        Ok(r)
    }

    /// The active device that holds a phone identity: `(device_id, label)`.
    pub fn lan_client_holder(&self, client_id: &str) -> anyhow::Result<Option<(String, String)>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT device_id, label FROM lan_devices
                 WHERE client_id = ?1 AND state = 'active' LIMIT 1",
                [client_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Registers a newly approved device in ONE write transaction. `client_id` is the phone
    /// identity it announced. When an active device holds it, the pairing goes through only if
    /// the owner was shown exactly that device (`replace` = its id) and it still is the holder
    /// and active now: it is revoked and the identity moves to the new device. Otherwise
    /// nothing is written and the answer is `Err(PairConflict)`. Returns the ids revoked.
    #[allow(clippy::too_many_arguments)]
    pub fn lan_pair_device(
        &self,
        device_id: &str,
        label: &str,
        token_digest: &[u8; 32],
        allow_control: bool,
        allow_edit: bool,
        client_id: Option<&str>,
        replace: Option<&str>,
    ) -> anyhow::Result<Result<Vec<String>, PairConflict>> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut revoked = Vec::new();
        if let Some(c) = client_id {
            let holders: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT device_id FROM lan_devices WHERE client_id = ?1 AND state = 'active'",
                )?;
                stmt.query_map([c], |r| r.get(0))?
                    .collect::<Result<_, _>>()?
            };
            match (holders.as_slice(), replace) {
                ([], _) => {}
                ([one], Some(shown)) if one == shown => {
                    tx.execute(
                        "UPDATE lan_devices SET state = 'revoked', token_digest = NULL,
                                revoked_at = ?1, allow_edit = 0, allow_sync = 0
                         WHERE device_id = ?2 AND state = 'active' AND client_id = ?3",
                        params![now, one, c],
                    )?;
                    crate::sync::forget_peer_in(&tx, one)?;
                    revoked.push(one.clone());
                }
                _ => return Ok(Err(PairConflict)),
            }
        }
        tx.execute(
            "INSERT INTO lan_devices
                 (device_id, label, token_digest, state, created_at, allow_control, allow_edit,
                  client_id)
             VALUES (?1, ?2, ?3, 'active', ?4, ?5, ?6, ?7)",
            params![
                device_id,
                label,
                &token_digest[..],
                now,
                i64::from(allow_control),
                i64::from(allow_edit),
                client_id
            ],
        )?;
        tx.commit()?;
        Ok(Ok(revoked))
    }

    /// Applies a batch (see the module doc). Never panics on hostile input; a database error
    /// ends the batch with `Err` (ops already committed stay, their results are lost to the
    /// caller, and the phone replays them: the log answers `already_applied`).
    pub fn apply_library_ops(
        &self,
        req: &OpsRequest<'_>,
        env: &OpEnv,
    ) -> anyhow::Result<OpsOutcome> {
        self.apply_library_ops_with(req, env, &mut |_| {})
    }

    /// [`Store::apply_library_ops`] with a hook called (no lock held) before each op's
    /// transaction; tests use it to change a permission mid-batch.
    pub fn apply_library_ops_with(
        &self,
        req: &OpsRequest<'_>,
        env: &OpEnv,
        before_op: &mut dyn FnMut(usize),
    ) -> anyhow::Result<OpsOutcome> {
        let mut st = BatchState {
            device_id: req.device_id.to_string(),
            snapshotted: HashSet::new(),
            summary: LibraryEditSummary::default(),
            mapped: None,
        };
        let mut results: Vec<OpResult> = Vec::with_capacity(req.ops.len());
        let mut client_key = req.device_id.to_string();
        let mut error = None;
        let mut stopped: Option<&'static str> = None;
        let mut held_lists: Vec<String> = Vec::new();
        let mut db_failed = false;
        let mut applied_before: Option<i64> = None;
        // A database error ends the batch but keeps what already committed (and reports it).
        macro_rules! tri {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(_) => {
                        db_failed = true;
                        break;
                    }
                }
            };
        }
        // Who is asking comes before what they ask: permission and identity are checked before any
        // op is looked at, also for a batch that is empty or holds nothing valid.
        {
            let mut conn = self.conn();
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let refused = match device_state_in(&tx, req.device_id)? {
                Some((true, true, label)) => {
                    st.summary.device_label = safe_text(&label, 48);
                    match bind_client_in(&tx, req.device_id, req.client_id, self.now()) {
                        Ok(key) => {
                            client_key = key;
                            None
                        }
                        Err(e) => Some(e),
                    }
                }
                Some((true, false, _)) => Some(OpsError::EditsOff),
                _ => Some(OpsError::Unauthorized),
            };
            if refused.is_some() {
                return Ok(OpsOutcome {
                    results,
                    device_applied_seq: 0,
                    summary: st.summary,
                    error: refused,
                    db_failed: false,
                });
            }
            tx.commit()?;
        }
        for (i, raw) in req.ops.iter().enumerate() {
            if let Some(code) = stopped {
                results.push(OpResult::not_processed(&raw.op_id, code));
                continue;
            }
            if !is_uuid_like(&raw.op_id) {
                results.push(OpResult::rejected(&raw.op_id, "bad_op"));
                continue;
            }
            let parsed = match parse_op(&raw.op, env) {
                Ok(p) => p,
                Err(code) => {
                    results.push(OpResult::rejected(&raw.op_id, code));
                    continue;
                }
            };
            if crate::lan_outbox::op_list(&parsed)
                .is_some_and(|l| held_lists.iter().any(|h| h == l))
            {
                // A later op of a list whose deletion waits for backup space: it waits too (the
                // order of one list's ops is kept).
                results.push(OpResult::not_processed(&raw.op_id, "backup_quota_full"));
                continue;
            }
            before_op(i);
            let mut conn = self.conn();
            let tx = tri!(conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate));
            // The clock is read once the write lock is held: a catalog page made while this op
            // waited for the lock can never be newer than the change's `updated_at`.
            let now = self.now();
            // Authority is re-read inside the write transaction (no check-then-act gap).
            let (active, edit, label) =
                tri!(device_state_in(&tx, req.device_id)).unwrap_or_default();
            if !active || !edit {
                let code = if active { "edits_off" } else { "revoked" };
                drop(tx);
                drop(conn);
                stopped = Some(code);
                // Nothing was done for the device in this batch: it is turned away as a whole. Once
                // an op was applied the answer has to say so.
                let done_any = results.iter().any(|r| {
                    matches!(
                        r.status,
                        OpStatus::Applied | OpStatus::AlreadyApplied | OpStatus::Dropped
                    )
                });
                if !done_any {
                    error = Some(if active {
                        OpsError::EditsOff
                    } else {
                        OpsError::Unauthorized
                    });
                }
                results.push(OpResult::not_processed(&raw.op_id, code));
                continue;
            }
            client_key = match bind_client_in(&tx, req.device_id, req.client_id, now) {
                Ok(k) => k,
                Err(e) => {
                    drop(tx);
                    drop(conn);
                    error = Some(e);
                    break;
                }
            };
            st.summary.device_label = safe_text(&label, 48);
            if applied_before.is_none() {
                // Before this batch's first apply: the prune below never goes past it.
                applied_before = Some(
                    tri!(
                        tx.query_row(
                            "SELECT applied_seq FROM lan_client_state WHERE client_id = ?1",
                            [&client_key],
                            |r| r.get::<_, i64>(0),
                        )
                        .optional()
                    )
                    .unwrap_or(0),
                );
            }
            // Replay: the log answers.
            let logged: Option<(i64, String)> = tri!(
                tx.query_row(
                    "SELECT seq, status_json FROM lan_op_log WHERE client_id = ?1 AND op_id = ?2",
                    params![client_key, raw.op_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
            );
            if let Some((seq, json)) = logged {
                let mut r: OpResult = serde_json::from_str(&json)
                    .unwrap_or_else(|_| OpResult::bare(&raw.op_id, OpStatus::AlreadyApplied));
                r.op_id = raw.op_id.clone();
                if r.status == OpStatus::Applied {
                    r.status = OpStatus::AlreadyApplied;
                }
                r.host_seq = Some(seq);
                // The binding made above stays even when the op itself is a replay.
                tri!(tx.commit());
                drop(conn);
                results.push(r);
                continue;
            }
            let done = tri!(run_op(&tx, &parsed, env, &mut st, &client_key, &label, now));
            let (mut result, mutated) = match done {
                Done::NotProcessed(code) => {
                    // Nothing was written for it (the check comes before any change); the
                    // client binding made above is kept.
                    tri!(tx.commit());
                    drop(conn);
                    if code == "backup_quota_full" {
                        // Only this op (and later ops naming the same list) waits: the rest of
                        // the batch, about other lists and likes, goes on.
                        st.summary.backup_quota_full = true;
                        if let Some(l) = crate::lan_outbox::op_list(&parsed) {
                            held_lists.push(l.to_string());
                        }
                    } else {
                        // The batch stops: the phone pauses this op and the ones behind it.
                        stopped = Some(code);
                    }
                    results.push(OpResult::not_processed(&raw.op_id, code));
                    continue;
                }
                Done::Rejected(code) => {
                    // Nothing was written for it (a rejection returns before any write); the
                    // client binding made above is kept.
                    tri!(tx.commit());
                    drop(conn);
                    results.push(OpResult::rejected(&raw.op_id, code));
                    continue;
                }
                Done::Applied { added, skipped } => (
                    OpResult {
                        added,
                        skipped,
                        ..OpResult::bare(&raw.op_id, OpStatus::Applied)
                    },
                    true,
                ),
                Done::Already => (OpResult::bare(&raw.op_id, OpStatus::AlreadyApplied), false),
                Done::Dropped(reason) => {
                    st.summary.dropped += 1;
                    (
                        OpResult {
                            reason: Some(reason.to_string()),
                            ..OpResult::bare(&raw.op_id, OpStatus::Dropped)
                        },
                        false,
                    )
                }
            };
            result.mapped_playlist_id = st.mapped.take();
            let written = (|| -> anyhow::Result<i64> {
                tx.execute(
                    "INSERT INTO lan_op_log (client_id, op_id, applied_at, status_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![client_key, raw.op_id, now, serde_json::to_string(&result)?],
                )?;
                let seq = tx.last_insert_rowid();
                result.host_seq = Some(seq);
                // The stored status carries the seq too (a replay answers with it).
                tx.execute(
                    "UPDATE lan_op_log SET status_json = ?1 WHERE seq = ?2",
                    params![serde_json::to_string(&result)?, seq],
                )?;
                tx.execute(
                    "INSERT INTO lan_client_state (client_id, applied_seq, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(client_id) DO UPDATE SET
                         applied_seq = MAX(applied_seq, excluded.applied_seq),
                         updated_at = excluded.updated_at",
                    params![client_key, seq, now],
                )?;
                if mutated {
                    tx.execute(
                        "UPDATE lan_host_state SET library_seq = library_seq + 1 WHERE id = 1",
                        [],
                    )?;
                }
                Ok(seq)
            })();
            tri!(written);
            tri!(tx.commit());
            drop(conn);
            results.push(result);
        }
        // Once per batch: prune what the phone confirmed, the destructive-rate check.
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if error.is_none() && !db_failed {
            // What the phone confirmed is pruned, but never past what this host had applied
            // for it before the batch: a host that went back in time (a restored backup) must
            // keep the log of what it applies now, or a lost answer would apply twice.
            let before = match applied_before {
                Some(v) => v,
                // No op was processed: the counter is still what it was before the batch.
                None => tx
                    .query_row(
                        "SELECT applied_seq FROM lan_client_state WHERE client_id = ?1",
                        [&client_key],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?
                    .unwrap_or(0),
            };
            let upto = req.acked_through.min(before);
            if upto > 0 {
                tx.execute(
                    "DELETE FROM lan_op_log WHERE client_id = ?1 AND seq <= ?2",
                    params![client_key, upto],
                )?;
            }
            prune_op_log_ceiling_in(&tx, &client_key, now)?;
            prune_deleted_backups_in(&tx, now)?;
            if st.summary.entries_removed > 0 {
                st.summary.destructive = destructive_in(&tx, &client_key, now)?;
            }
            if !st.summary.lists_deleted.is_empty() {
                st.summary.mass_deleted_lists = mass_deleted_in(&tx, now)?;
            }
        }
        let applied: i64 = tx
            .query_row(
                "SELECT applied_seq FROM lan_client_state WHERE client_id = ?1",
                [&client_key],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        tx.commit()?;
        drop(conn);
        Ok(OpsOutcome {
            results,
            device_applied_seq: applied,
            summary: st.summary,
            error,
            db_failed,
        })
    }
}

/// One line of the edit history the Devices screen shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    pub id: i64,
    pub at: i64,
    pub device_label: String,
    /// `like_set`, `entries_add`, `playlist_delete` ...
    pub code: String,
    pub count: i64,
    pub target_name: Option<String>,
}

/// A deleted playlist's backup (alive: not restored, not expired).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedBackup {
    pub id: i64,
    pub public_id: String,
    pub name: String,
    pub device_label: String,
    pub taken_at: i64,
    pub expires_at: i64,
    pub track_count: i64,
}

impl Store {
    /// The newest edits phones made, newest first.
    pub fn lan_audit_recent(&self, limit: usize) -> anyhow::Result<Vec<AuditEntry>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, at, device_label, summary_code, count, target_name
             FROM lan_audit_log
             WHERE id IN (SELECT id FROM lan_audit_log ORDER BY id DESC LIMIT ?1)
                OR id IN (SELECT id FROM lan_audit_log WHERE deleted_playlists_count > 0
                          ORDER BY id DESC LIMIT 20)
             ORDER BY id DESC",
        )?;
        Ok(stmt
            .query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
                Ok(AuditEntry {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    device_label: r.get(2)?,
                    code: r.get(3)?,
                    count: r.get(4)?,
                    target_name: r.get(5)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    /// Backups of playlists phones deleted that can still be restored, newest first.
    pub fn lan_deleted_backups(&self) -> anyhow::Result<Vec<DeletedBackup>> {
        let now = self.now();
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, public_id, name, device_label, taken_at, expires_at, track_count
             FROM lan_deleted_playlist_snapshots
             WHERE restored_at IS NULL AND expires_at > ?1 ORDER BY id DESC",
        )?;
        Ok(stmt
            .query_map([now], |r| {
                Ok(DeletedBackup {
                    id: r.get(0)?,
                    public_id: r.get(1)?,
                    name: r.get(2)?,
                    device_label: r.get(3)?,
                    taken_at: r.get(4)?,
                    expires_at: r.get(5)?,
                    track_count: r.get(6)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    /// Brings a deleted playlist back with the very `public_id` and entry ids it had (phones
    /// that still hold ops for it, or a mirror of it, find it again). The backup row is marked
    /// restored. This is a desktop write: the host's watcher counts it like any other.
    pub fn lan_restore_deleted_playlist(&self, backup_id: i64) -> anyhow::Result<i64> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let row: Option<(String, String, String, String)> = tx
            .query_row(
                "SELECT public_id, name, tracks_json, entry_uids_json
                 FROM lan_deleted_playlist_snapshots
                 WHERE id = ?1 AND restored_at IS NULL AND expires_at > ?2",
                params![backup_id, now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((public_id, name, tracks_json, uids_json)) = row else {
            anyhow::bail!("yedek bulunamadı ya da süresi doldu");
        };
        if playlist_by_public_in(&tx, &public_id)?.is_some() {
            anyhow::bail!("bu liste zaten var");
        }
        let tracks: Vec<Track> = serde_json::from_str(&tracks_json)?;
        let uids: Vec<Option<String>> = serde_json::from_str(&uids_json).unwrap_or_default();
        let id = create_playlist_with_id_in(&tx, &name, &public_id, now)?;
        if !tracks.is_empty() {
            add_entries_with_uids_in(&tx, id, &tracks, Some(&uids), now)?;
        }
        tx.execute(
            "UPDATE lan_deleted_playlist_snapshots SET restored_at = ?1 WHERE id = ?2",
            params![now, backup_id],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Frees the backup space: drops every backup (or the one given) for good.
    pub fn lan_discard_deleted_backups(&self, only: Option<i64>) -> anyhow::Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = match only {
            Some(id) => tx.execute(
                "DELETE FROM lan_deleted_playlist_snapshots WHERE id = ?1",
                [id],
            )?,
            None => tx.execute("DELETE FROM lan_deleted_playlist_snapshots", [])?,
        };
        tx.execute(
            "DELETE FROM lan_client_uid_map
             WHERE public_id NOT IN (SELECT public_id FROM playlists WHERE public_id IS NOT NULL)
               AND public_id NOT IN (SELECT public_id FROM lan_deleted_playlist_snapshots)",
            [],
        )?;
        tx.commit()?;
        Ok(n)
    }
}

/// The only safety ceiling against dead clients: a row older than 90 days AND the client over
/// 20 000 rows or the table over 100 000. `applied_seq` is a separate row and is never touched.
fn prune_op_log_ceiling_in(
    tx: &rusqlite::Transaction<'_>,
    client_key: &str,
    now: i64,
) -> anyhow::Result<()> {
    let old = now - OP_LOG_CEILING_AGE_SECS;
    let per_client: i64 = tx.query_row(
        "SELECT COUNT(*) FROM lan_op_log WHERE client_id = ?1",
        [client_key],
        |r| r.get(0),
    )?;
    if per_client > OP_LOG_CLIENT_CEILING {
        tx.execute(
            "DELETE FROM lan_op_log WHERE client_id = ?1 AND applied_at < ?2",
            params![client_key, old],
        )?;
    }
    if per_client > OP_LOG_CLIENT_HARD {
        // Whatever the age: the oldest rows beyond the hard cap go.
        tx.execute(
            "DELETE FROM lan_op_log WHERE client_id = ?1 AND seq <=
             (SELECT seq FROM lan_op_log WHERE client_id = ?1 ORDER BY seq DESC LIMIT 1 OFFSET ?2)",
            params![client_key, OP_LOG_CLIENT_HARD],
        )?;
    }
    let total: i64 = tx.query_row("SELECT COUNT(*) FROM lan_op_log", [], |r| r.get(0))?;
    if total > OP_LOG_GLOBAL_CEILING {
        tx.execute("DELETE FROM lan_op_log WHERE applied_at < ?1", [old])?;
    }
    if total > OP_LOG_GLOBAL_HARD {
        tx.execute(
            "DELETE FROM lan_op_log WHERE seq <=
             (SELECT seq FROM lan_op_log ORDER BY seq DESC LIMIT 1 OFFSET ?1)",
            [OP_LOG_GLOBAL_HARD],
        )?;
    }
    prune_audit_in(tx, now)
}

/// The audit log keeps the last 200 rows plus the last 24 hours, but never more than
/// `AUDIT_MAX_ROWS` rows (a phone cannot grow it without bound).
fn prune_audit_in(tx: &rusqlite::Transaction<'_>, now: i64) -> anyhow::Result<()> {
    tx.execute(
        "DELETE FROM lan_audit_log WHERE at < ?1 AND id NOT IN
         (SELECT id FROM lan_audit_log ORDER BY id DESC LIMIT 200)",
        [now - 86_400],
    )?;
    tx.execute(
        "DELETE FROM lan_audit_log WHERE id <=
         (SELECT id FROM lan_audit_log ORDER BY id DESC LIMIT 1 OFFSET ?1)",
        [AUDIT_MAX_ROWS],
    )?;
    Ok(())
}

/// A list that lost more than the limit to remote removals in the window (persistent: it
/// counts rows of earlier batches and earlier runs too).
fn destructive_in(
    tx: &rusqlite::Transaction<'_>,
    client_key: &str,
    now: i64,
) -> anyhow::Result<Option<DestructiveWarning>> {
    let row: Option<(String, i64)> = tx
        .query_row(
            "SELECT COALESCE(MAX(target_name), ''), SUM(removed_count) AS n FROM lan_audit_log
             WHERE at >= ?1 AND playlist_public_id IS NOT NULL AND client_id = ?3
             GROUP BY playlist_public_id HAVING n > ?2 ORDER BY n DESC LIMIT 1",
            params![
                now - DESTRUCTIVE_WINDOW_SECS,
                DESTRUCTIVE_REMOVED_LIMIT,
                client_key
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.map(|(playlist_name, removed)| DestructiveWarning {
        playlist_name,
        removed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) const DEV: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    pub(crate) const CLIENT: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";

    pub(crate) fn env() -> OpEnv {
        fn valid(id: &str) -> bool {
            id.len() == 11
        }
        fn thumbs(_: &str) -> Vec<Thumbnail> {
            Vec::new()
        }
        OpEnv {
            valid_video_id: valid,
            video_thumbnails: thumbs,
        }
    }

    pub(crate) fn uid(n: u32) -> String {
        format!("00000000-0000-4000-8000-{n:012}")
    }

    pub(crate) fn yt(n: u32) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: format!("abcdefg{n:04}"),
            title: format!("Şarkı {n}"),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    pub(crate) fn optrack(n: u32) -> Value {
        json!({"kind": "ytmusic", "id": format!("abcdefg{n:04}"), "title": format!("Şarkı {n}")})
    }

    pub(crate) fn raw(n: u32, op: Value) -> RawOp {
        RawOp {
            op_id: uid(1000 + n),
            base_revision: 0,
            client_ts_ms: 0,
            op,
        }
    }

    /// A store with one active, edit-enabled device.
    pub(crate) fn store_with_device(edit: bool) -> Store {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_state("11111111-1111-4111-8111-111111111111")
            .unwrap();
        s.lan_add_device_with_perms(DEV, "Telefon", &[7u8; 32], true, edit, None)
            .unwrap();
        s
    }

    pub(crate) fn run(s: &Store, client: Option<&str>, acked: i64, ops: &[RawOp]) -> OpsOutcome {
        s.apply_library_ops(
            &OpsRequest {
                device_id: DEV,
                client_id: client,
                acked_through: acked,
                ops,
            },
            &env(),
        )
        .unwrap()
    }

    fn count(s: &Store, sql: &str) -> i64 {
        s.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    #[allow(non_snake_case)]
    fn T1_fresh_db_and_migration_backfill_and_versioned_triggers() {
        // Fresh database: every playlist and every entry gets an id from the triggers.
        let s = Store::open_in_memory().unwrap();
        let a = s
            .create_playlist_with_tracks("A", None, &[yt(1), yt(2)])
            .unwrap();
        let b = s.create_playlist("B", None).unwrap();
        s.add_to_playlist(b, &[yt(3)]).unwrap();
        assert_eq!(
            count(&s, "SELECT COUNT(*) FROM playlists WHERE public_id IS NULL"),
            0
        );
        assert_eq!(
            count(
                &s,
                "SELECT COUNT(*) FROM playlist_tracks WHERE entry_uid IS NULL"
            ),
            0
        );
        let e = s.playlist_entries(a).unwrap();
        assert!(
            e.iter()
                .all(|e| is_uuid_like(e.entry_uid.as_deref().unwrap()))
        );
        assert_ne!(e[0].entry_uid, e[1].entry_uid);
        // The library generation exists from the first host row on.
        let (_, gen_a) = {
            s.lan_host_state("11111111-1111-4111-8111-111111111111")
                .unwrap();
            s.lan_library_seq_gen().unwrap()
        };
        assert!(is_uuid_like(&gen_a));

        // Migration of an "old" database: columns exist but are empty; the published id is
        // adopted, the rest is filled, and a second migration changes nothing.
        let mut conn = s.conn();
        conn.execute_batch(
            "DROP TRIGGER playlists_public_id_ai_v1; DROP TRIGGER playlist_tracks_uid_ai_v1;
             DROP INDEX playlists_public_id_uq; DROP INDEX playlist_tracks_uid_uq;
             UPDATE playlists SET public_id = NULL; UPDATE playlist_tracks SET entry_uid = NULL;
             UPDATE lan_host_state SET library_gen = '';",
        )
        .unwrap();
        let published = "5a1c0de0-0000-4000-8000-0000000000a1";
        conn.execute(
            "INSERT INTO lan_published_playlists (playlist_id, public_id) VALUES (?1, ?2)",
            params![a, published],
        )
        .unwrap();
        crate::schema::migrate(&mut conn).unwrap();
        let pid: String = conn
            .query_row("SELECT public_id FROM playlists WHERE id = ?1", [a], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(
            pid, published,
            "a published list keeps the id its receivers see"
        );
        let before: Vec<String> = conn
            .prepare("SELECT public_id FROM playlists ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let gen_b: String = conn
            .query_row("SELECT library_gen FROM lan_host_state", [], |r| r.get(0))
            .unwrap();
        assert!(is_uuid_like(&gen_b));
        crate::schema::migrate(&mut conn).unwrap();
        let after: Vec<String> = conn
            .prepare("SELECT public_id FROM playlists ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(before, after, "migrating twice is a no-op");
        // The triggers are back and versioned: a new row gets an id again.
        conn.execute(
            "INSERT INTO playlists (name, created_at, updated_at) VALUES ('C', 1, 1)",
            [],
        )
        .ok();
        let missing: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM playlists WHERE public_id IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(missing, 0);
        let triggers: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name LIKE '%_v1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(triggers, 2);
    }

    #[test]
    #[allow(non_snake_case)]
    fn T3_op_log_dedup_confirmed_seq_prune_and_monotonic_client_state() {
        let s = store_with_device(true);
        let pl = s.create_playlist("L", None).unwrap();
        let pub_id = s
            .playlists()
            .unwrap()
            .into_iter()
            .find(|p| p.id == pl)
            .unwrap();
        let _ = pub_id;
        let public: String = s
            .conn()
            .query_row("SELECT public_id FROM playlists WHERE id = ?1", [pl], |r| {
                r.get(0)
            })
            .unwrap();
        let ops = vec![
            raw(1, json!({"kind":"like_set","track":optrack(1)})),
            raw(
                2,
                json!({"kind":"entries_add","playlist_id":public,
                       "items":[{"entry_uid":uid(1),"track":optrack(2)}],"anchor":{"pos":"end"}}),
            ),
        ];
        let first = run(&s, None, 0, &ops);
        assert_eq!(first.results[0].status, OpStatus::Applied);
        assert_eq!(first.results[1].status, OpStatus::Applied);
        let s1 = first.results[0].host_seq.unwrap();
        let s2 = first.results[1].host_seq.unwrap();
        assert!(s2 > s1);
        assert_eq!(first.device_applied_seq, s2);
        assert_eq!(s.liked_count().unwrap(), 1);
        assert_eq!(s.playlist_entries(pl).unwrap().len(), 1);
        let seq_before = s.lan_library_seq_gen().unwrap().0;
        assert_eq!(seq_before, 2);

        // Replay: the log answers, nothing is applied twice, library_seq does not move.
        let replay = run(&s, None, 0, &ops);
        assert!(
            replay
                .results
                .iter()
                .all(|r| r.status == OpStatus::AlreadyApplied)
        );
        assert_eq!(replay.results[1].host_seq, Some(s2));
        assert_eq!(s.playlist_entries(pl).unwrap().len(), 1);
        assert_eq!(s.lan_library_seq_gen().unwrap().0, seq_before);

        // Acking prunes the log but never lowers the client's applied_seq.
        let pruned = run(&s, None, s2, &[]);
        assert_eq!(pruned.device_applied_seq, s2);
        assert_eq!(count(&s, "SELECT COUNT(*) FROM lan_op_log"), 0);
        let after = run(
            &s,
            None,
            0,
            &[raw(
                3,
                json!({"kind":"like_unset","track":{"kind":"ytmusic","id":"abcdefg0001"}}),
            )],
        );
        assert!(
            after.results[0].host_seq.unwrap() > s2,
            "seq stays monotonic past pruning"
        );
        assert_eq!(after.device_applied_seq, after.results[0].host_seq.unwrap());
        // A no-op (already unliked) still logs, but does not bump library_seq.
        let seq_now = s.lan_library_seq_gen().unwrap().0;
        let noop = run(
            &s,
            None,
            0,
            &[raw(
                4,
                json!({"kind":"like_unset","track":{"kind":"ytmusic","id":"abcdefg0001"}}),
            )],
        );
        assert_eq!(noop.results[0].status, OpStatus::AlreadyApplied);
        assert_eq!(s.lan_library_seq_gen().unwrap().0, seq_now);

        // A malformed op of a known kind (here a create without its uid) and a truly unknown
        // kind are per-op rejections, the rest goes on; a Start anchor is valid since slice 2.
        let mixed = run(
            &s,
            None,
            0,
            &[
                raw(5, json!({"kind":"playlist_create","name":"x"})),
                raw(
                    6,
                    json!({"kind":"entries_add","playlist_id":public,
                           "items":[{"entry_uid":uid(2),"track":optrack(3)}],"anchor":{"pos":"start"}}),
                ),
                raw(7, json!({"kind":"like_set","track":optrack(4)})),
            ],
        );
        assert_eq!(mixed.results[0].code.as_deref(), Some("bad_op"));
        assert_eq!(mixed.results[1].status, OpStatus::Applied);
        let unknown = run(&s, None, 0, &[raw(8, json!({"kind":"teleport"}))]);
        assert_eq!(unknown.results[0].code.as_deref(), Some("unsupported_kind"));
        assert_eq!(mixed.results[2].status, OpStatus::Applied);
    }

    /// G4: who asks is checked before what is asked, also when nothing valid is.
    #[test]
    fn a_batch_without_a_valid_op_still_needs_permission_and_identity() {
        let bad = || raw(1, json!({"kind":"no_such_kind"}));
        let good = || raw(2, json!({"kind":"like_set","track":optrack(1)}));
        let s = store_with_device(true);
        assert_eq!(run(&s, Some(CLIENT), 0, &[]).error, None);
        let wrong = Some("eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee");
        for ops in [vec![], vec![bad()]] {
            let r = run(&s, wrong, 0, &ops);
            assert_eq!(r.error, Some(OpsError::ClientMismatch));
            assert!(r.results.is_empty());
        }
        // Permission goes between a bad op and a good one: nothing was done, so no answer.
        let mut hook = |i: usize| {
            if i == 1 {
                s.lan_set_device_edit(DEV, false).unwrap();
            }
        };
        let r = s
            .apply_library_ops_with(
                &OpsRequest {
                    device_id: DEV,
                    client_id: Some(CLIENT),
                    acked_through: 0,
                    ops: &[bad(), good()],
                },
                &env(),
                &mut hook,
            )
            .unwrap();
        assert_eq!(r.error, Some(OpsError::EditsOff));
        for ops in [vec![], vec![bad()], vec![good()]] {
            assert_eq!(
                run(&s, Some(CLIENT), 0, &ops).error,
                Some(OpsError::EditsOff)
            );
        }
        s.lan_revoke_device(DEV).unwrap();
        for ops in [vec![], vec![bad()], vec![good()]] {
            assert_eq!(
                run(&s, Some(CLIENT), 0, &ops).error,
                Some(OpsError::Unauthorized)
            );
        }
        assert_eq!(s.liked_count().unwrap(), 0);
    }

    #[test]
    #[allow(non_snake_case)]
    fn T4_client_id_lazy_bind_and_hijack_rejection() {
        let s = store_with_device(true);
        // Before a client id is known the device id is the key; the first claim binds it and
        // moves what was recorded.
        let r = run(
            &s,
            None,
            0,
            &[raw(1, json!({"kind":"like_set","track":optrack(1)}))],
        );
        let seq = r.results[0].host_seq.unwrap();
        assert_eq!(
            count(
                &s,
                &format!("SELECT COUNT(*) FROM lan_client_state WHERE client_id = '{DEV}'")
            ),
            1
        );
        let r = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(1, json!({"kind":"like_set","track":optrack(1)}))],
        );
        assert_eq!(r.results[0].status, OpStatus::AlreadyApplied);
        assert_eq!(r.results[0].host_seq, Some(seq));
        assert_eq!(
            count(
                &s,
                &format!("SELECT COUNT(*) FROM lan_client_state WHERE client_id = '{DEV}'")
            ),
            0
        );
        assert_eq!(r.device_applied_seq, seq);
        // A different claim on the same device is a mismatch.
        let bad = run(
            &s,
            Some("eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee"),
            0,
            &[raw(2, json!({"kind":"like_set","track":optrack(2)}))],
        );
        assert_eq!(bad.error, Some(OpsError::ClientMismatch));
        assert_eq!(s.liked_count().unwrap(), 1);
        // A second active device cannot take a bound identity.
        let other = "ffffffff-ffff-4fff-8fff-ffffffffffff";
        s.lan_add_device_with_perms(other, "Başka", &[8u8; 32], true, true, None)
            .unwrap();
        let hijack = s
            .apply_library_ops(
                &OpsRequest {
                    device_id: other,
                    client_id: Some(CLIENT),
                    acked_through: 0,
                    ops: &[raw(3, json!({"kind":"like_set","track":optrack(3)}))],
                },
                &env(),
            )
            .unwrap();
        assert_eq!(hijack.error, Some(OpsError::ClientConflict));
        assert_eq!(s.liked_count().unwrap(), 1);
        // Pairing refuses an identity that an active device holds; a revoked one is free.
        assert!(s.lan_client_id_in_use(CLIENT).unwrap());
        s.lan_revoke_device(DEV).unwrap();
        assert!(!s.lan_client_id_in_use(CLIENT).unwrap());
    }

    fn public_of(s: &Store, pl: i64) -> String {
        s.conn()
            .query_row("SELECT public_id FROM playlists WHERE id = ?1", [pl], |r| {
                r.get(0)
            })
            .unwrap()
    }

    #[test]
    fn mid_batch_revoke_stops_the_rest_and_anchors_are_validated() {
        // A permission change between two ops of one batch stops the rest: every op re-reads
        // the permission inside its own transaction.
        let s = store_with_device(true);
        let ops: Vec<RawOp> = (1..=4)
            .map(|n| raw(n, json!({"kind":"like_set","track":optrack(n)})))
            .collect();
        let out = s
            .apply_library_ops_with(
                &OpsRequest {
                    device_id: DEV,
                    client_id: None,
                    acked_through: 0,
                    ops: &ops,
                },
                &env(),
                &mut |i| {
                    if i == 2 {
                        s.lan_set_device_edit(DEV, false).unwrap();
                    }
                },
            )
            .unwrap();
        let st: Vec<OpStatus> = out.results.iter().map(|r| r.status).collect();
        assert_eq!(
            st,
            vec![
                OpStatus::Applied,
                OpStatus::Applied,
                OpStatus::NotProcessed,
                OpStatus::NotProcessed
            ]
        );
        assert_eq!(out.results[2].code.as_deref(), Some("edits_off"));
        assert_eq!(s.liked_count().unwrap(), 2);
        assert_eq!(
            out.error, None,
            "a batch that had begun is answered op by op"
        );
        // A request that arrives with edits already off is refused as a whole.
        let off = run(
            &s,
            None,
            0,
            &[raw(9, json!({"kind":"like_set","track":optrack(9)}))],
        );
        assert_eq!(off.error, Some(OpsError::EditsOff));
        assert_eq!(s.liked_count().unwrap(), 2);
        s.lan_set_device_edit(DEV, true).unwrap();

        // An anchor entry that is not (or no longer) in the list means the end (slice 2), a
        // malformed anchor and a bad item list are refused per op.
        let pl = s.create_playlist("L", None).unwrap();
        let public = public_of(&s, pl);
        let bad = run(
            &s,
            None,
            0,
            &[
                raw(
                    10,
                    json!({"kind":"entries_add","playlist_id":public,"items":[{"entry_uid":uid(1),"track":optrack(1)}],"anchor":{"pos":"after","entry_uid":uid(7)}}),
                ),
                raw(
                    11,
                    json!({"kind":"entries_add","playlist_id":public,"items":[],"anchor":{"pos":"end"}}),
                ),
                raw(
                    12,
                    json!({"kind":"entries_add","playlist_id":public,"items":[{"entry_uid":uid(1),"track":optrack(1)},{"entry_uid":uid(1),"track":optrack(2)}]}),
                ),
                raw(
                    13,
                    json!({"kind":"entries_add","playlist_id":public,"items":[{"entry_uid":uid(1),"track":{"kind":"lan","id":"x"}}]}),
                ),
                raw(
                    14,
                    json!({"kind":"like_set","track":{"kind":"ytmusic","id":"short","title":"x"}}),
                ),
            ],
        );
        let codes: Vec<_> = bad
            .results
            .iter()
            .map(|r| r.code.clone().unwrap_or_default())
            .collect();
        assert_eq!(
            codes,
            ["", "bad_op", "bad_op", "foreign_lan_track", "bad_op"]
        );
        assert_eq!(
            s.playlist_entries(pl).unwrap().len(),
            1,
            "only the valid first add landed"
        );
        // Over the item cap of one op.
        let many: Vec<Value> = (0..=MAX_ITEMS_PER_OP as u32)
            .map(|n| json!({"entry_uid": uid(100 + n), "track": optrack(n)}))
            .collect();
        let big = run(
            &s,
            None,
            0,
            &[raw(
                20,
                json!({"kind":"entries_add","playlist_id":public,"items":many}),
            )],
        );
        assert_eq!(big.results[0].code.as_deref(), Some("bad_op"));
    }

    #[test]
    #[allow(non_snake_case)]
    fn T6_offline_conflicts_entry_replaced_track_unavailable_and_batch_snapshot_throttle() {
        let s = store_with_device(true);
        let pl = s
            .create_playlist_with_tracks("L", None, &[yt(1), yt(2), yt(3)])
            .unwrap();
        let public = public_of(&s, pl);
        let uids: Vec<String> = s
            .playlist_entries(pl)
            .unwrap()
            .into_iter()
            .map(|e| e.entry_uid.unwrap())
            .collect();
        // Three removals in one batch: ONE remote_edit snapshot for the list.
        let out = run(
            &s,
            None,
            0,
            &(0..3)
                .map(|i| {
                    raw(
                        i as u32 + 1,
                        json!({"kind":"entry_remove","playlist_id":public,"entry_uid":uids[i]}),
                    )
                })
                .collect::<Vec<_>>(),
        );
        assert!(out.results.iter().all(|r| r.status == OpStatus::Applied));
        assert!(s.playlist_entries(pl).unwrap().is_empty());
        let remote = |s: &Store| {
            s.playlist_snapshots(pl)
                .unwrap()
                .into_iter()
                .filter(|i| i.reason == SnapshotReason::RemoteEdit)
                .count()
        };
        assert_eq!(remote(&s), 1);
        // Removing an entry that is gone: nothing to do.
        let again = run(
            &s,
            None,
            0,
            &[raw(
                4,
                json!({"kind":"entry_remove","playlist_id":public,"entry_uid":uids[0]}),
            )],
        );
        assert_eq!(again.results[0].status, OpStatus::AlreadyApplied);
        // The entry was replaced (a restore gave the list new entry ids for the same song): the
        // phone's id is gone but its hint is still in the list, so nothing is removed.
        s.add_to_playlist(pl, &[yt(1)]).unwrap();
        let replaced = run(
            &s,
            None,
            0,
            &[raw(
                5,
                json!({"kind":"entry_remove","playlist_id":public,"entry_uid":uid(55),
                            "track_hint":{"kind":"ytmusic","id":"abcdefg0001"}}),
            )],
        );
        assert_eq!(replaced.results[0].status, OpStatus::Dropped);
        assert_eq!(
            replaced.results[0].reason.as_deref(),
            Some("entry_replaced")
        );
        assert_eq!(s.playlist_entries(pl).unwrap().len(), 1);
        // Unpublished host file: dropped, not an error.
        let missing_local = "99999999-9999-4999-8999-999999999999";
        let gone = run(
            &s,
            None,
            0,
            &[raw(
                6,
                json!({"kind":"entries_add","playlist_id":public,
                            "items":[{"entry_uid":uid(60),"track":{"kind":"host_local","track_id":missing_local}}]}),
            )],
        );
        assert_eq!(gone.results[0].status, OpStatus::Dropped);
        assert_eq!(gone.results[0].reason.as_deref(), Some("track_unavailable"));
        // The list was deleted meanwhile.
        let nolist = run(
            &s,
            None,
            0,
            &[raw(
                7,
                json!({"kind":"entries_add","playlist_id":uid(77),
                            "items":[{"entry_uid":uid(61),"track":optrack(9)}]}),
            )],
        );
        assert_eq!(
            nolist.results[0].reason.as_deref(),
            Some("playlist_deleted")
        );
        // Two bulk adds to one list in one batch: ONE snapshot, in the remote budget.
        let before = s.playlist_snapshots(pl).unwrap().len();
        let remote_before = remote(&s);
        let add = |n: u32, base: u32| {
            raw(
                n,
                json!({"kind":"entries_add","playlist_id":public,"items":[
                    {"entry_uid":uid(base),"track":optrack(base)},
                    {"entry_uid":uid(base + 1),"track":optrack(base + 1)}]}),
            )
        };
        let bulk = run(&s, None, 0, &[add(8, 200), add(9, 300)]);
        assert!(bulk.results.iter().all(|r| r.status == OpStatus::Applied));
        assert_eq!(remote(&s) - remote_before, 1);
        assert!(s.playlist_snapshots(pl).unwrap().len() <= before + 2);
        // Replaying an add with the same entry id does not duplicate it.
        let replay = run(
            &s,
            None,
            0,
            &[raw(
                30,
                json!({"kind":"entries_add","playlist_id":public,"items":[{"entry_uid":uid(200),"track":optrack(200)}]}),
            )],
        );
        assert_eq!(replay.results[0].status, OpStatus::AlreadyApplied);
    }

    // ---- review fixes ----

    #[test]
    fn a_no_op_removal_does_not_spend_the_snapshot_of_a_real_one() {
        let s = store_with_device(true);
        let pl = s
            .create_playlist_with_tracks("L", None, &[yt(1), yt(2)])
            .unwrap();
        let public = public_of(&s, pl);
        let live = s.playlist_entries(pl).unwrap()[0]
            .entry_uid
            .clone()
            .unwrap();
        // First op removes an entry that is already gone, the second a real one.
        let out = run(
            &s,
            None,
            0,
            &[
                raw(
                    1,
                    json!({"kind":"entry_remove","playlist_id":public,"entry_uid":uid(77)}),
                ),
                raw(
                    2,
                    json!({"kind":"entry_remove","playlist_id":public,"entry_uid":live}),
                ),
            ],
        );
        assert_eq!(out.results[0].status, OpStatus::AlreadyApplied);
        assert_eq!(out.results[1].status, OpStatus::Applied);
        let remote = s
            .playlist_snapshots(pl)
            .unwrap()
            .into_iter()
            .filter(|i| i.reason == SnapshotReason::RemoteEdit)
            .count();
        assert_eq!(remote, 1, "the real removal has its pre-edit copy");
    }

    #[test]
    fn a_phones_bulk_add_uses_the_remote_budget_and_duration_is_clamped() {
        let s = store_with_device(true);
        let pl = s.create_playlist_with_tracks("L", None, &[yt(1)]).unwrap();
        let public = public_of(&s, pl);
        let items: Vec<Value> = (2..5)
            .map(|n| {
                let mut t = optrack(n);
                t["duration_ms"] = json!(u64::MAX);
                json!({"entry_uid": uid(500 + n), "track": t})
            })
            .collect();
        let out = run(
            &s,
            None,
            0,
            &[raw(
                1,
                json!({"kind":"entries_add","playlist_id":public,"items":items}),
            )],
        );
        assert_eq!(out.results[0].status, OpStatus::Applied);
        let snaps = s.playlist_snapshots(pl).unwrap();
        assert!(snaps.iter().any(|i| i.reason == SnapshotReason::RemoteEdit));
        assert!(!snaps.iter().any(|i| i.reason == SnapshotReason::BulkAdd));
        for e in s.playlist_entries(pl).unwrap().iter().skip(1) {
            assert_eq!(e.track.duration_ms, None, "an absurd duration is dropped");
        }
    }

    #[test]
    fn the_log_is_never_pruned_past_what_the_host_applied_before_the_batch() {
        let s = store_with_device(true);
        let first = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(1, json!({"kind":"like_set","track":optrack(1)}))],
        );
        let seq = first.results[0].host_seq.unwrap();
        // The host went back in time: its counter for this phone is lower than the phone thinks.
        s.conn()
            .execute(
                "UPDATE lan_client_state SET applied_seq = 0 WHERE client_id = ?1",
                [CLIENT],
            )
            .unwrap();
        let second = run(
            &s,
            Some(CLIENT),
            seq + 1000,
            &[raw(2, json!({"kind":"like_set","track":optrack(2)}))],
        );
        assert_eq!(second.results[0].status, OpStatus::Applied);
        let logged: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM lan_op_log WHERE client_id = ?1",
                [CLIENT],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(logged, 2, "nothing pruned: a lost answer would apply twice");
        // The replay is answered from the log.
        let replay = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(1, json!({"kind":"like_set","track":optrack(1)}))],
        );
        assert_eq!(replay.results[0].status, OpStatus::AlreadyApplied);
        assert_eq!(replay.results[0].host_seq, Some(seq));
    }

    #[test]
    fn the_log_has_a_hard_cap_whatever_the_age() {
        let s = store_with_device(true);
        s.conn()
            .execute_batch(&format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {})
                 INSERT INTO lan_op_log (client_id, op_id, applied_at, status_json)
                 SELECT 'greedy', 'op-' || i, 1000000000, '{{}}' FROM n;",
                OP_LOG_CLIENT_HARD + 100
            ))
            .unwrap();
        let mut conn = s.conn();
        let tx = conn.transaction().unwrap();
        prune_op_log_ceiling_in(&tx, "greedy", 1_000_000_100).unwrap();
        tx.commit().unwrap();
        drop(conn);
        let n: i64 = s
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM lan_op_log WHERE client_id = 'greedy'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, OP_LOG_CLIENT_HARD);
    }

    #[test]
    fn a_destructive_warning_belongs_to_the_batch_that_removed_and_to_its_phone() {
        let s = store_with_device(true);
        let tracks: Vec<Track> = (0..60).map(yt).collect();
        let pl = s
            .create_playlist_with_tracks("Büyük", None, &tracks)
            .unwrap();
        let public = public_of(&s, pl);
        let uids: Vec<String> = s
            .playlist_entries(pl)
            .unwrap()
            .into_iter()
            .map(|e| e.entry_uid.unwrap())
            .collect();
        let ops: Vec<RawOp> = (0..55)
            .map(|i| {
                raw(
                    i as u32 + 1,
                    json!({"kind":"entry_remove","playlist_id":public,"entry_uid":uids[i]}),
                )
            })
            .collect();
        let big = run(&s, None, 0, &ops[..50]);
        assert!(big.summary.destructive.is_none());
        let more = run(&s, None, 0, &ops[50..]);
        assert!(more.summary.destructive.is_some(), "this batch removed");
        // A batch that only likes does not repeat the warning.
        let likes = run(
            &s,
            None,
            0,
            &[raw(900, json!({"kind":"like_set","track":optrack(900)}))],
        );
        assert!(likes.summary.destructive.is_none());
    }

    // ----- slice 2 -----

    fn clocked_store() -> (Store, std::sync::Arc<std::sync::atomic::AtomicI64>) {
        use std::sync::atomic::{AtomicI64, Ordering};
        let now = std::sync::Arc::new(AtomicI64::new(1_700_000_000));
        let c = now.clone();
        let s = store_with_device(true)
            .with_clock(std::sync::Arc::new(move || c.load(Ordering::SeqCst)));
        (s, now)
    }

    fn order(s: &Store, public: &str) -> Vec<String> {
        let pl: i64 = s
            .conn()
            .query_row(
                "SELECT id FROM playlists WHERE public_id = ?1",
                [public],
                |r| r.get(0),
            )
            .unwrap();
        s.playlist_entries(pl)
            .unwrap()
            .into_iter()
            .map(|e| e.entry_uid.unwrap())
            .collect()
    }

    fn add_op(list: &str, n: u32, anchor: Value) -> Value {
        json!({"kind":"entries_add","playlist_id":list,
               "items":[{"entry_uid":uid(n),"track":optrack(n)}],"anchor":anchor})
    }

    #[test]
    #[allow(non_snake_case)]
    fn T12_offline_create_add_move_rename_uid_conflict_and_legacy_null_uid_restore() {
        let s = store_with_device(true);
        let list = uid(500);
        // The whole offline chain in one batch: create, adds at every anchor, move, rename.
        let r = run(
            &s,
            Some(CLIENT),
            0,
            &[
                raw(
                    1,
                    json!({"kind":"playlist_create","client_uid":list,"name":"  Yol  "}),
                ),
                raw(2, add_op(&list, 1, json!({"pos":"end"}))),
                raw(3, add_op(&list, 2, json!({"pos":"end"}))),
                raw(4, add_op(&list, 3, json!({"pos":"end"}))),
                raw(5, add_op(&list, 4, json!({"pos":"start"}))),
                raw(
                    6,
                    add_op(&list, 5, json!({"pos":"after","entry_uid":uid(1)})),
                ),
                raw(
                    7,
                    json!({"kind":"entry_move","playlist_id":list,"entry_uid":uid(3),"anchor":{"pos":"start"}}),
                ),
                raw(
                    8,
                    json!({"kind":"entry_move","playlist_id":list,"entry_uid":uid(4),"anchor":{"pos":"after","entry_uid":uid(2)}}),
                ),
                raw(
                    9,
                    json!({"kind":"playlist_rename","playlist_id":list,"name":"Yol 2"}),
                ),
            ],
        );
        assert!(
            r.results.iter().all(|x| x.status == OpStatus::Applied),
            "{:?}",
            r.results
        );
        assert_eq!(
            r.results[0].mapped_playlist_id.as_deref(),
            Some(list.as_str())
        );
        // [4,1,5,2,3] -> move 3 to start -> [3,4,1,5,2] -> move 4 after 2 -> [3,1,5,2,4]
        assert_eq!(order(&s, &list), [uid(3), uid(1), uid(5), uid(2), uid(4)]);
        let name: String = s
            .conn()
            .query_row(
                "SELECT name FROM playlists WHERE public_id = ?1",
                [&list],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(name, "Yol 2");

        // Same ops again (a retry): nothing moves, nothing doubles.
        let again = run(
            &s,
            Some(CLIENT),
            0,
            &[
                raw(
                    1,
                    json!({"kind":"playlist_create","client_uid":list,"name":"Yol"}),
                ),
                raw(
                    7,
                    json!({"kind":"entry_move","playlist_id":list,"entry_uid":uid(3),"anchor":{"pos":"start"}}),
                ),
            ],
        );
        assert!(
            again
                .results
                .iter()
                .all(|x| x.status == OpStatus::AlreadyApplied)
        );
        assert_eq!(order(&s, &list).len(), 5);

        // A create that names a list somebody else already owns is refused.
        let other = s.create_playlist("Başkasının", None).unwrap();
        let theirs = public_of(&s, other);
        let c = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(
                20,
                json!({"kind":"playlist_create","client_uid":theirs,"name":"x"}),
            )],
        );
        assert_eq!(c.results[0].status, OpStatus::Rejected);
        assert_eq!(c.results[0].code.as_deref(), Some("uid_conflict"));

        // A deleted anchor means the end; a move of a gone entry is dropped.
        let del = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(
                21,
                json!({"kind":"entry_remove","playlist_id":list,"entry_uid":uid(2)}),
            )],
        );
        assert_eq!(del.results[0].status, OpStatus::Applied);
        let at = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(
                22,
                add_op(&list, 6, json!({"pos":"after","entry_uid":uid(2)})),
            )],
        );
        assert_eq!(at.results[0].status, OpStatus::Applied);
        assert_eq!(order(&s, &list).last().unwrap(), &uid(6));
        let mv = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(
                23,
                json!({"kind":"entry_move","playlist_id":list,"entry_uid":uid(2),"anchor":{"pos":"end"}}),
            )],
        );
        assert_eq!(mv.results[0].status, OpStatus::Dropped);
        assert_eq!(mv.results[0].reason.as_deref(), Some("entry_deleted"));

        // An old snapshot without entry uids brings every entry back under a new id: an op
        // naming a pre-restore entry is dropped (`entry_replaced`) when its song is back, and
        // `Already` when it is not.
        let pl: i64 = s
            .conn()
            .query_row(
                "SELECT id FROM playlists WHERE public_id = ?1",
                [&list],
                |r| r.get(0),
            )
            .unwrap();
        let before = order(&s, &list);
        assert!(s.snapshot_playlist(pl, SnapshotReason::Daily).unwrap());
        let snap = s.playlist_snapshots(pl).unwrap()[0].id;
        s.conn()
            .execute(
                "UPDATE playlist_snapshots SET entry_uids_json = NULL WHERE id = ?1",
                [snap],
            )
            .unwrap();
        s.restore_playlist_snapshot(pl, snap).unwrap();
        let after = order(&s, &list);
        assert_eq!(after.len(), before.len());
        assert!(
            after.iter().all(|u| !before.contains(u)),
            "restore gave new entry ids"
        );
        let rm = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(
                24,
                json!({"kind":"entry_remove","playlist_id":list,"entry_uid":before[0],
                              "track_hint":{"kind":"ytmusic","id":"abcdefg0003"}}),
            )],
        );
        assert_eq!(rm.results[0].reason.as_deref(), Some("entry_replaced"));
        assert_eq!(order(&s, &list).len(), before.len(), "nothing was removed");
    }

    #[test]
    #[allow(non_snake_case)]
    fn T13_playlist_delete_undo_preserves_ids_reservation_and_backup_quota_pause() {
        use std::sync::atomic::Ordering;
        let (s, now) = clocked_store();
        let list = uid(600);
        let mk = |n: u32, name: &str, items: u32| {
            let mut ops = vec![raw(
                n,
                json!({"kind":"playlist_create","client_uid":list_id(n),"name":name}),
            )];
            for i in 0..items {
                ops.push(raw(
                    n * 10 + i + 100,
                    add_op(&list_id(n), n * 10 + i, json!({"pos":"end"})),
                ));
            }
            ops
        };
        fn list_id(n: u32) -> String {
            uid(600 + n)
        }
        let _ = list;
        let r = run(&s, Some(CLIENT), 0, &mk(1, "Silinecek", 4));
        assert!(r.results.iter().all(|x| x.status == OpStatus::Applied));
        let public = list_id(1);
        let before = order(&s, &public);
        now.fetch_add(120, Ordering::SeqCst);

        // Delete: a backup, a destructive-count audit row, the list is gone.
        let d = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(
                50,
                json!({"kind":"playlist_delete","playlist_id":public}),
            )],
        );
        assert_eq!(d.results[0].status, OpStatus::Applied);
        assert_eq!(d.summary.lists_deleted.len(), 1);
        assert!(order_missing(&s, &public));
        // The same id cannot be made again by anyone while the backup lives.
        let squat = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(
                51,
                json!({"kind":"playlist_create","client_uid":public,"name":"Yeni"}),
            )],
        );
        assert_eq!(squat.results[0].code.as_deref(), Some("uid_conflict"));

        // Undo: same public id, same entry ids, same order.
        let backup = d.summary.lists_deleted[0].backup_id;
        s.lan_restore_deleted_playlist(backup).unwrap();
        assert_eq!(order(&s, &public), before);
        assert!(
            s.lan_deleted_backups().unwrap().is_empty(),
            "a restored backup is spent"
        );

        // After 14 days an unrestored backup expires and the id is free again.
        let d2 = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(
                52,
                json!({"kind":"playlist_delete","playlist_id":public}),
            )],
        );
        assert_eq!(d2.results[0].status, OpStatus::Applied);
        now.fetch_add(DELETED_BACKUP_SECS + 5, Ordering::SeqCst);
        let again = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(
                53,
                json!({"kind":"playlist_create","client_uid":public,"name":"Yeni"}),
            )],
        );
        assert_eq!(again.results[0].status, OpStatus::Applied);
    }

    fn order_missing(s: &Store, public: &str) -> bool {
        s.conn()
            .query_row(
                "SELECT COUNT(*) FROM playlists WHERE public_id = ?1",
                [public],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            == 0
    }

    #[test]
    #[allow(non_snake_case)]
    fn T13b_backup_quota_full_never_evicts_and_mass_delete_warns() {
        use std::sync::atomic::Ordering;
        let (s, now) = clocked_store();
        // A client may hold at most BACKUPS_PER_CLIENT backups; the next delete is held back,
        // the list stays, and no older backup is thrown out to make room.
        let mut ids = Vec::new();
        for n in 0..=(BACKUPS_PER_CLIENT as u32) {
            let id = uid(700 + n);
            let r = run(
                &s,
                Some(CLIENT),
                0,
                &[
                    raw(
                        10 + n * 3,
                        json!({"kind":"playlist_create","client_uid":id,"name":format!("L{n}")}),
                    ),
                    raw(11 + n * 3, add_op(&id, 2000 + n * 3, json!({"pos":"end"}))),
                    raw(12 + n * 3, add_op(&id, 2001 + n * 3, json!({"pos":"end"}))),
                ],
            );
            assert!(r.results.iter().all(|x| x.status == OpStatus::Applied));
            // Three entries make it more than a scratch list.
            let r = run(
                &s,
                Some(CLIENT),
                0,
                &[raw(400 + n, add_op(&id, 3000 + n, json!({"pos":"end"})))],
            );
            assert_eq!(r.results[0].status, OpStatus::Applied);
            ids.push(id);
        }
        now.fetch_add(120, Ordering::SeqCst);
        let mut last = None;
        for (n, id) in ids.iter().enumerate() {
            let r = run(
                &s,
                Some(CLIENT),
                0,
                &[raw(
                    900 + n as u32,
                    json!({"kind":"playlist_delete","playlist_id":id}),
                )],
            );
            last = Some(r);
            if n < BACKUPS_PER_CLIENT as usize {
                assert_eq!(
                    last.as_ref().unwrap().results[0].status,
                    OpStatus::Applied,
                    "delete {n}"
                );
            }
            if n == 8 {
                // More than DESTRUCTIVE_DELETED_LISTS_LIMIT lists inside ten minutes.
                assert!(
                    last.as_ref().unwrap().summary.mass_deleted_lists.unwrap()
                        > DESTRUCTIVE_DELETED_LISTS_LIMIT
                );
            }
        }
        let last = last.unwrap();
        assert_eq!(last.results[0].status, OpStatus::NotProcessed);
        assert_eq!(last.results[0].code.as_deref(), Some("backup_quota_full"));
        assert!(last.summary.backup_quota_full);
        assert!(
            !order_missing(&s, ids.last().unwrap()),
            "the list was not deleted"
        );
        assert_eq!(
            s.lan_deleted_backups().unwrap().len() as i64,
            BACKUPS_PER_CLIENT
        );
        assert!(
            s.lan_audit_recent(5)
                .unwrap()
                .iter()
                .any(|a| a.code == "playlist_delete")
        );
        // Freeing space lets the held-back delete through.
        s.lan_discard_deleted_backups(None).unwrap();
        let r = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(
                999,
                json!({"kind":"playlist_delete","playlist_id":ids.last().unwrap()}),
            )],
        );
        assert_eq!(r.results[0].status, OpStatus::Applied);
    }

    #[test]
    fn a_pairing_replaces_an_identity_holder_only_when_the_shown_device_is_still_the_holder() {
        let s = store_with_device(true);
        assert_eq!(
            s.lan_bind_client(DEV, CLIENT).unwrap(),
            Ok(CLIENT.to_string())
        );
        let new = "99999999-9999-4999-8999-999999999999";
        let digest = [9u8; 32];
        // No approval for a replacement (or the wrong device shown): nothing is written.
        assert_eq!(
            s.lan_pair_device(new, "Yeni", &digest, true, false, Some(CLIENT), None)
                .unwrap(),
            Err(PairConflict)
        );
        assert_eq!(
            s.lan_pair_device(new, "Yeni", &digest, true, false, Some(CLIENT), Some(new))
                .unwrap(),
            Err(PairConflict)
        );
        assert_eq!(s.lan_devices().unwrap().len(), 1);
        assert!(s.lan_client_id_in_use(CLIENT).unwrap());
        // The shown device is the holder: revoked and replaced in one write.
        assert_eq!(
            s.lan_pair_device(new, "Yeni", &digest, true, false, Some(CLIENT), Some(DEV))
                .unwrap(),
            Ok(vec![DEV.to_string()])
        );
        let devices = s.lan_devices().unwrap();
        assert_eq!(devices.iter().filter(|d| d.state == "active").count(), 1);
        assert_eq!(s.lan_client_holder(CLIENT).unwrap().unwrap().0, new);
    }

    #[test]
    fn a_revoked_device_can_never_complete_a_bind() {
        let s = store_with_device(true);
        s.lan_revoke_device(DEV).unwrap();
        assert_eq!(
            s.lan_bind_client(DEV, CLIENT).unwrap(),
            Err(OpsError::Unauthorized)
        );
        assert!(!s.lan_client_id_in_use(CLIENT).unwrap());
        let r = run(
            &s,
            Some(CLIENT),
            0,
            &[raw(1, json!({"kind":"like_set","track":optrack(1)}))],
        );
        assert_eq!(r.error, Some(OpsError::Unauthorized));
    }

    #[test]
    fn a_full_backup_space_holds_back_only_the_deleted_list_not_the_batch() {
        use std::sync::atomic::Ordering;
        let (s, now) = clocked_store();
        let mut ids = Vec::new();
        for n in 0..=(BACKUPS_PER_CLIENT as u32) {
            let id = uid(700 + n);
            let r = run(
                &s,
                Some(CLIENT),
                0,
                &[
                    raw(
                        10 + n * 4,
                        json!({"kind":"playlist_create","client_uid":id,"name":format!("L{n}")}),
                    ),
                    raw(11 + n * 4, add_op(&id, 2000 + n * 3, json!({"pos":"end"}))),
                    raw(12 + n * 4, add_op(&id, 2001 + n * 3, json!({"pos":"end"}))),
                    raw(13 + n * 4, add_op(&id, 2002 + n * 3, json!({"pos":"end"}))),
                ],
            );
            assert!(r.results.iter().all(|x| x.status == OpStatus::Applied));
            ids.push(id);
        }
        now.fetch_add(120, Ordering::SeqCst);
        for (n, id) in ids.iter().take(BACKUPS_PER_CLIENT as usize).enumerate() {
            let r = run(
                &s,
                Some(CLIENT),
                0,
                &[raw(
                    900 + n as u32,
                    json!({"kind":"playlist_delete","playlist_id":id}),
                )],
            );
            assert_eq!(r.results[0].status, OpStatus::Applied, "delete {n}");
        }
        let held = ids.last().unwrap().clone();
        let other = uid(850);
        let r = run(
            &s,
            Some(CLIENT),
            0,
            &[
                raw(
                    5000,
                    json!({"kind":"playlist_create","client_uid":other,"name":"Başka"}),
                ),
                raw(5001, json!({"kind":"playlist_delete","playlist_id":held})),
                raw(5002, json!({"kind":"like_set","track":optrack(77)})),
                raw(5003, add_op(&other, 4000, json!({"pos":"end"}))),
                raw(5004, add_op(&held, 4001, json!({"pos":"end"}))),
            ],
        );
        let st: Vec<OpStatus> = r.results.iter().map(|x| x.status).collect();
        assert_eq!(
            st,
            [
                OpStatus::Applied,
                OpStatus::NotProcessed,
                OpStatus::Applied,
                OpStatus::Applied,
                OpStatus::NotProcessed
            ],
            "{:?}",
            r.results
        );
        assert_eq!(r.results[4].code.as_deref(), Some("backup_quota_full"));
        assert!(r.summary.backup_quota_full);
        assert!(!order_missing(&s, &held), "the list was not deleted");
    }
}
