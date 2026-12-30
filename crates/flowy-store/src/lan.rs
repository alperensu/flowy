//! LAN device sync tables (`flowy-lan` crate). Host side: what is published, the paired
//! devices (only the SHA-256 of their token) and the catalog revision. Receiver side: paired
//! hosts, the staged/active mirror of a host's published library and explicit offline copies.
//!
//! Everything is off and empty by default. The tables are created outside the numbered
//! migrations (see `schema.rs`), so `user_version` never moves.

use anyhow::{Context, bail};
use flowy_plugin_api::{AlbumRef, ArtistRef, Thumbnail, Track};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::LocalTrackRecord;
use crate::Store;
use crate::local_library::{LOCAL_COVER_MAX_PX, LOCAL_PROVIDER, TRACK_COLUMNS, track_from_row};

/// `Track::provider` of a track mirrored from another device.
pub const LAN_PROVIDER: &str = "lan";
/// Prefix of `Thumbnail::url` for a mirrored cover; the rest is `<host_id>_<track_id>`. It is not
/// a fetchable URL: the app resolves it through the receiver client.
pub const LAN_COVER_URL_PREFIX: &str = "lan-cover:";

/// Header name that marks an `AudioStream` as a LAN stream (the playback layer then accepts
/// any container, like a local file). Set by `flowy-lan`, read by `flowy-core`.
pub const LAN_STREAM_HEADER: &str = "X-Flowy-Lan";

/// `lan_devices.state`.
pub const DEVICE_ACTIVE: &str = "active";
pub const DEVICE_REVOKED: &str = "revoked";

/// `lan_offline.state`.
pub const OFFLINE_PARTIAL: &str = "partial";
pub const OFFLINE_COMPLETE: &str = "complete";

/// `Track::id` of a mirrored track: `<host_id>_<track_id>` (both UUIDs).
pub fn lan_track_id(host_id: &str, track_id: &str) -> String {
    format!("{host_id}_{track_id}")
}

/// Splits a `lan` track id; both halves must be UUID-shaped.
pub fn split_lan_track_id(id: &str) -> Option<(&str, &str)> {
    let (host, track) = id.split_once('_')?;
    (is_uuid_like(host) && is_uuid_like(track)).then_some((host, track))
}

/// 36 characters, hex digits and dashes at the canonical places. Nothing else is an id.
pub fn is_uuid_like(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// A list id of a computer's mirror as every surface (receiver, phone routes, Android Auto)
/// accepts it: 1 to 64 bytes of letters, digits, `_` and `-`. Nothing else is stored, routed or
/// offered an action.
pub fn is_lan_list_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Host settings. The host starts disabled, with nothing published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanHostState {
    pub host_id: String,
    pub label: String,
    pub enabled: bool,
    pub bind_addr: Option<String>,
    /// 0 until the first bind; then the port the OS picked.
    pub port: u16,
    pub publish_likes: bool,
    pub catalog_revision: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanDevice {
    pub device_id: String,
    pub label: String,
    pub state: String,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub revoked_at: Option<i64>,
    /// The device may see what plays here and drive playback (S1 presence and remote control).
    pub allow_control: bool,
    /// The device may edit the shared account (likes and the entries of local playlists).
    pub allow_edit: bool,
    /// The device may sync the records that need more than `allow_edit` (`sync`).
    pub allow_sync: bool,
    /// The owner answered whether this device shares the listening history too.
    pub sync_asked: bool,
    /// The phone identity once the device has proved one (`None` until then).
    pub client_id: Option<String>,
}

/// Everything the host checks about a token holder in one read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanDevicePerms {
    pub active: bool,
    pub allow_control: bool,
    pub allow_edit: bool,
    pub allow_sync: bool,
    pub client_id: Option<String>,
    pub label: String,
}

/// A published playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanHostPlaylist {
    pub playlist_id: i64,
    pub public_id: String,
    pub name: String,
}

/// One member of a published playlist or of the published likes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LanEntry {
    /// A track of a published local folder (the receiver streams it from the host).
    Local { track_id: String },
    /// A track the receiver resolves with its own account (YouTube Music).
    Ref {
        provider: String,
        id: String,
        title: String,
        artists: Vec<String>,
        album: Option<String>,
        duration_ms: Option<u64>,
    },
}

/// Version of a file's content as the host agrees to serve it (the ETag).
pub fn media_rev(rec: &LocalTrackRecord) -> String {
    let mut h = Sha256::new();
    h.update(rec.size_bytes.to_le_bytes());
    h.update(rec.mtime_ms.to_le_bytes());
    h.update(rec.tag_sig.as_bytes());
    h.update(rec.native_file_key.as_deref().unwrap_or("").as_bytes());
    h.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A paired host, as the receiver stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanHostRecord {
    pub host_id: String,
    pub label: String,
    pub address: String,
    pub port: u16,
    /// SHA-256 of the host certificate, base64url without padding.
    pub fingerprint: String,
    pub device_id: String,
    pub paired_at: i64,
    pub active_snapshot: Option<i64>,
    pub catalog_revision: i64,
    pub refreshed_at: Option<i64>,
    /// The last refresh failed or was interrupted; the previous snapshot is still shown.
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorTrack {
    pub track_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub container: String,
    pub size_bytes: u64,
    pub media_rev: String,
    pub has_cover: bool,
}

impl MirrorTrack {
    /// The shared track shape, `provider = "lan"`.
    pub fn to_track(&self, host_id: &str) -> Track {
        let id = lan_track_id(host_id, &self.track_id);
        Track {
            provider: LAN_PROVIDER.to_string(),
            title: self.title.clone(),
            artists: self
                .artists
                .iter()
                .map(|name| ArtistRef {
                    id: None,
                    name: name.clone(),
                })
                .collect(),
            album: self.album.as_ref().map(|name| AlbumRef {
                id: String::new(),
                name: name.clone(),
            }),
            duration_ms: self.duration_ms,
            thumbnails: if self.has_cover {
                vec![Thumbnail {
                    url: format!("{LAN_COVER_URL_PREFIX}{id}"),
                    width: LOCAL_COVER_MAX_PX,
                    height: LOCAL_COVER_MAX_PX,
                }]
            } else {
                Vec::new()
            },
            explicit: false,
            view_count: None,
            id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorPlaylist {
    pub playlist_id: String,
    pub name: String,
    pub track_count: u32,
}

/// An explicit offline copy on the receiver.
/// Outcome of [`Store::lan_offline_reserve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanReserve {
    Reserved,
    QuotaFull,
    HostGone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanOfflineRow {
    pub host_id: String,
    pub track_id: String,
    pub media_rev: String,
    pub expected_len: u64,
    /// File name inside the app-owned cache directory (generated, never from the host).
    pub file_name: String,
    /// `partial` or `complete`.
    pub state: String,
    pub bytes_done: u64,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub container: String,
    pub updated_at: i64,
}

fn host_from_row(r: &rusqlite::Row) -> rusqlite::Result<LanHostRecord> {
    Ok(LanHostRecord {
        host_id: r.get(0)?,
        label: r.get(1)?,
        address: r.get(2)?,
        port: r.get::<_, i64>(3)?.clamp(0, 65535) as u16,
        fingerprint: r.get(4)?,
        device_id: r.get(5)?,
        paired_at: r.get(6)?,
        active_snapshot: r.get(7)?,
        catalog_revision: r.get(8)?,
        refreshed_at: r.get(9)?,
        stale: r.get::<_, i64>(10)? != 0,
    })
}

const HOST_COLUMNS: &str = "host_id, label, address, port, fingerprint, device_id, paired_at, \
     active_snapshot, catalog_revision, refreshed_at, stale";

/// One mirrored track of the host's active snapshot.
pub(crate) fn mirror_track_in(
    conn: &rusqlite::Connection,
    host_id: &str,
    track_id: &str,
) -> anyhow::Result<Option<MirrorTrack>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {MIRROR_TRACK_COLUMNS} FROM lan_mirror_tracks
                 WHERE host_id = ?1 AND track_id = ?2
                   AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1)"
            ),
            params![host_id, track_id],
            mirror_track_from_row,
        )
        .optional()?)
}

fn mirror_track_from_row(r: &rusqlite::Row) -> rusqlite::Result<MirrorTrack> {
    Ok(MirrorTrack {
        track_id: r.get(0)?,
        title: r.get(1)?,
        artists: serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default(),
        album: r.get(3)?,
        duration_ms: r.get::<_, Option<i64>>(4)?.map(|v| v.max(0) as u64),
        container: r.get(5)?,
        size_bytes: r.get::<_, i64>(6)?.max(0) as u64,
        media_rev: r.get(7)?,
        has_cover: r.get::<_, i64>(8)? != 0,
    })
}

const MIRROR_TRACK_COLUMNS: &str = "track_id, title, artists_json, album, duration_ms, container, size_bytes, media_rev, has_cover";

fn offline_from_row(r: &rusqlite::Row) -> rusqlite::Result<LanOfflineRow> {
    Ok(LanOfflineRow {
        host_id: r.get(0)?,
        track_id: r.get(1)?,
        media_rev: r.get(2)?,
        expected_len: r.get::<_, i64>(3)?.max(0) as u64,
        file_name: r.get(4)?,
        state: r.get(5)?,
        bytes_done: r.get::<_, i64>(6)?.max(0) as u64,
        title: r.get(7)?,
        artists: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
        album: r.get(9)?,
        duration_ms: r.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u64),
        container: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

const OFFLINE_COLUMNS: &str = "host_id, track_id, media_rev, expected_len, file_name, state, \
     bytes_done, title, artists_json, album, duration_ms, container, updated_at";

pub(crate) const MIRROR_TABLES: [&str; 4] = [
    "lan_mirror_tracks",
    "lan_mirror_playlists",
    "lan_mirror_entries",
    "lan_mirror_likes",
];

fn lan_entry_for(track: &Track, published: &dyn Fn(&str) -> bool) -> Option<LanEntry> {
    match track.provider.as_str() {
        LOCAL_PROVIDER => published(&track.id).then(|| LanEntry::Local {
            track_id: track.id.clone(),
        }),
        // Tracks mirrored from another host are not re-exported.
        LAN_PROVIDER => None,
        _ => Some(LanEntry::Ref {
            provider: track.provider.clone(),
            id: track.id.clone(),
            title: track.title.clone(),
            artists: track.artists.iter().map(|a| a.name.clone()).collect(),
            album: track.album.as_ref().map(|a| a.name.clone()),
            duration_ms: track.duration_ms,
        }),
    }
}

/// [`Store::lan_published_track`] inside the caller's transaction (no `Store` call).
pub(crate) fn published_track_in(
    conn: &rusqlite::Connection,
    id: &str,
) -> anyhow::Result<Option<LocalTrackRecord>> {
    if !is_uuid_like(id) {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            &format!(
                "SELECT {TRACK_COLUMNS} FROM local_tracks
                 WHERE id = ?1 AND availability = 'available'
                   AND root_id IN (SELECT root_id FROM lan_published_roots)"
            ),
            [id],
            track_from_row,
        )
        .optional()?)
}

impl Store {
    /// Most liked entries a mirror may hold and any read returns, per host. The receiver drops
    /// rows past it while staging and every read here is bounded by it too, so a snapshot that
    /// was staged before the cap existed can never be read whole.
    pub const MAX_MIRROR_LIKES: usize = 50_000;
    /// Same ceiling for the entries of one mirrored playlist.
    pub const MAX_MIRROR_LIST_ENTRIES: usize = 50_000;

    // ----- host: settings -----

    /// The host settings, created disabled (with `new_id` as the host id) on first use.
    pub fn lan_host_state(&self, new_id: &str) -> anyhow::Result<LanHostState> {
        let conn = self.conn();
        conn.execute(
            "INSERT OR IGNORE INTO lan_host_state (id, host_id) VALUES (1, ?1)",
            [new_id],
        )?;
        // A fresh row gets its library generation now (the migration only fills old rows).
        conn.execute(
            "UPDATE lan_host_state SET library_gen = lower(hex(randomblob(4))) || '-' ||
                lower(hex(randomblob(2))) || '-4' || substr(lower(hex(randomblob(2))), 2) || '-' ||
                substr('89ab', 1 + (abs(random()) % 4), 1) || substr(lower(hex(randomblob(2))), 2) ||
                '-' || lower(hex(randomblob(6)))
             WHERE id = 1 AND library_gen = ''",
            [],
        )?;
        Ok(conn.query_row(
            "SELECT host_id, label, enabled, bind_addr, port, publish_likes, catalog_revision
             FROM lan_host_state WHERE id = 1",
            [],
            |r| {
                Ok(LanHostState {
                    host_id: r.get(0)?,
                    label: r.get(1)?,
                    enabled: r.get::<_, i64>(2)? != 0,
                    bind_addr: r.get(3)?,
                    port: r.get::<_, i64>(4)?.clamp(0, 65535) as u16,
                    publish_likes: r.get::<_, i64>(5)? != 0,
                    catalog_revision: r.get(6)?,
                })
            },
        )?)
    }

    fn lan_update_state(&self, column: &str, value: impl rusqlite::ToSql) -> anyhow::Result<()> {
        let n = self.conn().execute(
            &format!("UPDATE lan_host_state SET {column} = ?1 WHERE id = 1"),
            [value],
        )?;
        if n == 0 {
            bail!("LAN sunucu ayarı henüz oluşturulmadı");
        }
        Ok(())
    }

    pub fn lan_set_host_enabled(&self, enabled: bool) -> anyhow::Result<()> {
        self.lan_update_state("enabled", enabled)
    }

    pub fn lan_set_host_label(&self, label: &str) -> anyhow::Result<()> {
        self.lan_update_state("label", label.trim().chars().take(64).collect::<String>())
    }

    pub fn lan_set_publish_likes(&self, publish: bool) -> anyhow::Result<()> {
        self.lan_update_state("publish_likes", publish)
    }

    /// Remembers the selected address and the port the OS picked.
    pub fn lan_set_host_endpoint(&self, bind_addr: &str, port: u16) -> anyhow::Result<()> {
        let n = self.conn().execute(
            "UPDATE lan_host_state SET bind_addr = ?1, port = ?2 WHERE id = 1",
            params![bind_addr, port],
        )?;
        if n == 0 {
            bail!("LAN sunucu ayarı henüz oluşturulmadı");
        }
        Ok(())
    }

    // ----- host: what is published -----

    pub fn lan_set_root_published(&self, root_id: &str, published: bool) -> anyhow::Result<()> {
        {
            let conn = self.conn();
            if published {
                conn.execute(
                    "INSERT OR IGNORE INTO lan_published_roots (root_id) VALUES (?1)",
                    [root_id],
                )
                .context("klasör yayınlanamadı (kayıtlı değil)")?;
            } else {
                conn.execute(
                    "DELETE FROM lan_published_roots WHERE root_id = ?1",
                    [root_id],
                )?;
            }
        }
        if published {
            // The likes of its files were kept back until now.
            self.sync_release_private()?;
        }
        Ok(())
    }

    pub fn lan_published_roots(&self) -> anyhow::Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT root_id FROM lan_published_roots ORDER BY root_id")?;
        Ok(stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    }

    /// Publishes or hides a playlist. The id a receiver sees is the playlist's own
    /// `public_id` (one id for the published and the account scope).
    pub fn lan_set_playlist_published(
        &self,
        playlist_id: i64,
        published: bool,
    ) -> anyhow::Result<()> {
        let conn = self.conn();
        if published {
            conn.execute(
                "INSERT OR IGNORE INTO lan_published_playlists (playlist_id, public_id)
                 SELECT id, public_id FROM playlists WHERE id = ?1 AND public_id IS NOT NULL",
                params![playlist_id],
            )?;
            let there: bool = conn
                .query_row(
                    "SELECT 1 FROM lan_published_playlists WHERE playlist_id = ?1",
                    [playlist_id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !there {
                anyhow::bail!("liste yayınlanamadı (yok)");
            }
        } else {
            conn.execute(
                "DELETE FROM lan_published_playlists WHERE playlist_id = ?1",
                [playlist_id],
            )?;
        }
        Ok(())
    }

    pub fn lan_published_playlists(&self) -> anyhow::Result<Vec<LanHostPlaylist>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT p.playlist_id, p.public_id, l.name FROM lan_published_playlists p
             JOIN playlists l ON l.id = p.playlist_id ORDER BY p.public_id",
        )?;
        Ok(stmt
            .query_map([], |r| {
                Ok(LanHostPlaylist {
                    playlist_id: r.get(0)?,
                    public_id: r.get(1)?,
                    name: r.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    // ----- host: projection of the published scope -----

    /// Distinct songs in the configured published catalog: available files from shared
    /// folders plus references in shared playlists and likes. A local file referenced
    /// by a playlist is already counted through its folder; mirrors are never re-exported.
    pub fn lan_published_song_count(&self) -> anyhow::Result<u64> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM (
                SELECT ?1 AS provider, id FROM local_tracks
                WHERE availability = 'available'
                  AND root_id IN (SELECT root_id FROM lan_published_roots)
                UNION
                SELECT provider, id FROM playlist_tracks
                WHERE playlist_id IN (SELECT playlist_id FROM lan_published_playlists)
                  AND provider NOT IN (?1, ?2)
                UNION
                SELECT provider, id FROM liked
                WHERE (SELECT publish_likes FROM lan_host_state WHERE id = 1) = 1
                  AND provider NOT IN (?1, ?2)
             )",
            params![LOCAL_PROVIDER, LAN_PROVIDER],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u64)
    }

    /// Available tracks of published folders with id above `after`, ordered by id.
    pub fn lan_published_tracks_page(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<LocalTrackRecord>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {TRACK_COLUMNS} FROM local_tracks
             WHERE root_id IN (SELECT root_id FROM lan_published_roots)
               AND availability = 'available' AND id > ?1
             ORDER BY id LIMIT ?2"
        ))?;
        Ok(stmt
            .query_map(
                params![after.unwrap_or(""), i64::try_from(limit)?],
                track_from_row,
            )?
            .collect::<Result<_, _>>()?)
    }

    /// The track, only when it is available and inside a published folder.
    pub fn lan_published_track(&self, id: &str) -> anyhow::Result<Option<LocalTrackRecord>> {
        if !is_uuid_like(id) {
            return Ok(None);
        }
        Ok(self
            .conn()
            .query_row(
                &format!(
                    "SELECT {TRACK_COLUMNS} FROM local_tracks
                     WHERE id = ?1 AND availability = 'available'
                       AND root_id IN (SELECT root_id FROM lan_published_roots)"
                ),
                [id],
                track_from_row,
            )
            .optional()?)
    }

    fn lan_is_published_local(&self, id: &str) -> bool {
        self.conn()
            .query_row(
                "SELECT 1 FROM local_tracks WHERE id = ?1 AND availability = 'available'
                 AND root_id IN (SELECT root_id FROM lan_published_roots)",
                [id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// Members of a published playlist in order, skipping local tracks outside the published
    /// folders.
    pub fn lan_playlist_entries(&self, playlist_id: i64) -> anyhow::Result<Vec<LanEntry>> {
        let tracks = self.playlist_tracks(playlist_id)?;
        let published = |id: &str| self.lan_is_published_local(id);
        Ok(tracks
            .iter()
            .filter_map(|t| lan_entry_for(t, &published))
            .collect())
    }

    /// Likes, only when the toggle is on (newest first); otherwise empty.
    pub fn lan_likes_entries(&self) -> anyhow::Result<Vec<LanEntry>> {
        let on: i64 = self.conn().query_row(
            "SELECT COALESCE((SELECT publish_likes FROM lan_host_state WHERE id = 1), 0)",
            [],
            |r| r.get(0),
        )?;
        if on == 0 {
            return Ok(Vec::new());
        }
        let published = |id: &str| self.lan_is_published_local(id);
        Ok(self
            .liked()?
            .iter()
            .filter_map(|t| lan_entry_for(t, &published))
            .collect())
    }

    /// Number of rows this connection has changed so far (any table). The host watches it
    /// first: while it stands still, nothing was written and the stamp is not computed.
    pub fn lan_total_changes(&self) -> u64 {
        self.conn().total_changes()
    }

    /// A cheap fingerprint of every table a catalog is built from (likes, playlists and their
    /// entries, the local index, the publish scope). It changes on any write that can change
    /// the catalog, whichever code path made it (UI, MCP, import, sync), so the host can watch
    /// it without a hook in each writer. It never claims the catalog is unchanged: a changed
    /// stamp is only a reason to recompute the real revision.
    pub fn lan_library_stamp(&self) -> anyhow::Result<u64> {
        let conn = self.conn();
        let mut h = Sha256::new();
        let mut line = |parts: &[String]| {
            for p in parts {
                h.update((p.len() as u64).to_le_bytes());
                h.update(p.as_bytes());
            }
        };
        let row: Vec<String> = conn.query_row(
            "SELECT
               (SELECT COUNT(*) || ':' || COALESCE(MAX(seq), 0) || ':' || TOTAL(seq) || ':' ||
                       TOTAL(liked_at) FROM liked),
               (SELECT COUNT(*) || ':' || COALESCE(MAX(rowid), 0) || ':' || TOTAL(position) || ':' ||
                       TOTAL(position * rowid) || ':' || TOTAL(length(id)) || ':' ||
                       TOTAL(unicode(id) * (position + 1)) || ':' ||
                       TOTAL(unicode(substr(id, -1)) * (position + 3)) FROM playlist_tracks),
               (SELECT COUNT(*) || ':' || COALESCE(MAX(updated_at), 0) || ':' ||
                       TOTAL(updated_at) || ':' || TOTAL(availability = 'available') || ':' ||
                       TOTAL((availability = 'available') * rowid) FROM local_tracks),
               (SELECT COUNT(*) || ':' || TOTAL(playlist_id) FROM lan_published_playlists),
               (SELECT COUNT(*) || '' FROM lan_published_roots),
               (SELECT COALESCE(publish_likes, 0) || '' FROM lan_host_state WHERE id = 1)",
            [],
            |r| (0..6).map(|i| r.get::<_, String>(i)).collect(),
        )?;
        line(&row);
        // Names are compared as text: a rename that keeps the length still moves the stamp.
        let mut stmt = conn.prepare("SELECT id, name, folder FROM playlists ORDER BY id")?;
        let lists = stmt.query_map([], |r| {
            Ok(vec![
                r.get::<_, i64>(0)?.to_string(),
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?.unwrap_or(-1).to_string(),
            ])
        })?;
        for l in lists {
            line(&l?);
        }
        let d = h.finalize();
        Ok(u64::from_le_bytes(d[..8].try_into().expect("8 bytes")))
    }

    /// Recomputes the digest of everything a receiver can see and bumps the revision when it
    /// changed (a changed scope, track, playlist, like or the likes toggle). Returns the
    /// current revision.
    pub fn lan_sync_revision(&self) -> anyhow::Result<i64> {
        let mut h = Sha256::new();
        let mut feed = |tag: &str, parts: &[&str]| {
            h.update(tag.as_bytes());
            for p in parts {
                h.update((p.len() as u64).to_le_bytes());
                h.update(p.as_bytes());
            }
        };
        let mut after: Option<String> = None;
        loop {
            let page = self.lan_published_tracks_page(after.as_deref(), 500)?;
            let Some(last) = page.last() else { break };
            after = Some(last.id.clone());
            for t in &page {
                let artists = t.artists.join("\u{1f}");
                feed(
                    "t",
                    &[
                        &t.id,
                        &t.title,
                        &artists,
                        t.album.as_deref().unwrap_or(""),
                        &t.duration_ms.unwrap_or(0).to_string(),
                        &t.container,
                        &t.size_bytes.to_string(),
                        &media_rev(t),
                        &t.cover_key.is_some().to_string(),
                    ],
                );
            }
        }
        let entry_line = |e: &LanEntry| serde_json::to_string(e).unwrap_or_default();
        for p in self.lan_published_playlists()? {
            feed("p", &[&p.public_id, &p.name]);
            for e in self.lan_playlist_entries(p.playlist_id)? {
                feed("e", &[&entry_line(&e)]);
            }
        }
        for e in self.lan_likes_entries()? {
            feed("l", &[&entry_line(&e)]);
        }
        let digest: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let conn = self.conn();
        let (rev, old): (i64, String) = conn.query_row(
            "SELECT catalog_revision, catalog_digest FROM lan_host_state WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if old == digest {
            return Ok(rev);
        }
        conn.execute(
            "UPDATE lan_host_state SET catalog_revision = catalog_revision + 1,
             catalog_digest = ?1 WHERE id = 1",
            [&digest],
        )?;
        Ok(rev + 1)
    }

    // ----- host: devices -----

    /// Adds a paired device; only the digest of its token is stored.
    pub fn lan_add_device(
        &self,
        device_id: &str,
        label: &str,
        token_digest: &[u8; 32],
    ) -> anyhow::Result<()> {
        self.lan_add_device_with_control(device_id, label, token_digest, true)
    }

    /// Like [`Store::lan_add_device`], with the owner's choice for "may drive playback" written
    /// in the same statement.
    pub fn lan_add_device_with_control(
        &self,
        device_id: &str,
        label: &str,
        token_digest: &[u8; 32],
        allow_control: bool,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO lan_devices
                 (device_id, label, token_digest, state, created_at, allow_control)
             VALUES (?1, ?2, ?3, 'active', ?4, ?5)",
            params![
                device_id,
                label,
                &token_digest[..],
                self.now(),
                i64::from(allow_control)
            ],
        )?;
        Ok(())
    }

    /// Like [`Store::lan_add_device_with_control`], also with the edit permission and the phone
    /// identity (`client_id`) the pairing request carried.
    pub fn lan_add_device_with_perms(
        &self,
        device_id: &str,
        label: &str,
        token_digest: &[u8; 32],
        allow_control: bool,
        allow_edit: bool,
        client_id: Option<&str>,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO lan_devices
                 (device_id, label, token_digest, state, created_at, allow_control, allow_edit,
                  client_id)
             VALUES (?1, ?2, ?3, 'active', ?4, ?5, ?6, ?7)",
            params![
                device_id,
                label,
                &token_digest[..],
                self.now(),
                i64::from(allow_control),
                i64::from(allow_edit),
                client_id
            ],
        )?;
        Ok(())
    }

    /// True when an active device already owns this phone identity.
    pub fn lan_client_id_in_use(&self, client_id: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM lan_devices WHERE client_id = ?1 AND state = 'active'",
                [client_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Turns "may edit the shared account" on or off for an active device.
    pub fn lan_set_device_edit(&self, device_id: &str, allow: bool) -> anyhow::Result<bool> {
        Ok(self.conn().execute(
            "UPDATE lan_devices SET allow_edit = ?1 WHERE device_id = ?2 AND state = 'active'",
            params![i64::from(allow), device_id],
        )? > 0)
    }

    /// Turns "may sync history, notes and blocks" on or off for an active device.
    pub fn lan_set_device_sync(&self, device_id: &str, allow: bool) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let done = tx.execute(
            "UPDATE lan_devices SET allow_sync = ?1, sync_asked = 1
             WHERE device_id = ?2 AND state = 'active'",
            params![i64::from(allow), device_id],
        )? > 0;
        if done && !allow {
            crate::sync::drop_questions_in(&tx, device_id)?;
        }
        tx.commit()?;
        Ok(done)
    }

    /// Phone: whether this computer shares the listening history with this phone, and whether the
    /// user answered that question. Off until they said yes.
    pub fn lan_host_history(&self, host_id: &str) -> anyhow::Result<(bool, bool)> {
        Ok(self
            .conn()
            .query_row(
                "SELECT allow_sync != 0, sync_asked != 0 FROM lan_hosts WHERE host_id = ?1",
                [host_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or_default())
    }

    /// Phone: turns sharing the listening history with this computer on or off.
    pub fn lan_set_host_sync(&self, host_id: &str, allow: bool) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let done = tx.execute(
            "UPDATE lan_hosts SET allow_sync = ?1, sync_asked = 1 WHERE host_id = ?2",
            params![i64::from(allow), host_id],
        )? > 0;
        if done && !allow {
            crate::sync::drop_questions_in(&tx, host_id)?;
        }
        tx.commit()?;
        Ok(done)
    }

    /// Permissions and identity of a token holder; `None` when the device is unknown.
    pub fn lan_device_perms(&self, device_id: &str) -> anyhow::Result<Option<LanDevicePerms>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT (state = 'active' AND token_digest IS NOT NULL), allow_control,
                        allow_edit, client_id, label, allow_sync
                 FROM lan_devices WHERE device_id = ?1",
                [device_id],
                |r| {
                    Ok(LanDevicePerms {
                        active: r.get::<_, i64>(0)? != 0,
                        allow_control: r.get::<_, i64>(1)? != 0,
                        allow_edit: r.get::<_, i64>(2)? != 0,
                        client_id: r.get(3)?,
                        label: r.get(4)?,
                        allow_sync: r.get::<_, i64>(5)? != 0,
                    })
                },
            )
            .optional()?)
    }

    /// The host's account change counter and generation (see the shared-account spec).
    pub fn lan_library_seq_gen(&self) -> anyhow::Result<(i64, String)> {
        Ok(self.conn().query_row(
            "SELECT library_seq, library_gen FROM lan_host_state WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// Starts a new account generation (the host's account was restored from a backup or
    /// otherwise reset: phones that remember the old one resend what they had acknowledged).
    pub fn lan_regen_library_gen(&self) -> anyhow::Result<()> {
        self.conn().execute(
            &format!(
                "UPDATE lan_host_state SET library_gen = {}, library_seq = library_seq + 1
                 WHERE id = 1",
                crate::schema::SQL_UUID4
            ),
            [],
        )?;
        Ok(())
    }

    /// Counts one change of the account (`library_seq` + 1).
    pub fn lan_bump_library_seq(&self) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE lan_host_state SET library_seq = library_seq + 1 WHERE id = 1",
            [],
        )?;
        Ok(())
    }

    /// Digests of the active devices. The caller compares in constant time.
    pub fn lan_active_device_digests(&self) -> anyhow::Result<Vec<(String, [u8; 32])>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT device_id, token_digest FROM lan_devices
             WHERE state = 'active' AND token_digest IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, d) = row?;
            if let Ok(d) = <[u8; 32]>::try_from(d.as_slice()) {
                out.push((id, d));
            }
        }
        Ok(out)
    }

    pub fn lan_touch_device(&self, device_id: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE lan_devices SET last_seen_at = ?1 WHERE device_id = ?2",
            params![self.now(), device_id],
        )?;
        Ok(())
    }

    pub fn lan_devices(&self) -> anyhow::Result<Vec<LanDevice>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT device_id, label, state, created_at, last_seen_at, revoked_at, allow_control,
                    allow_edit, client_id, allow_sync, sync_asked
             FROM lan_devices ORDER BY created_at, device_id",
        )?;
        Ok(stmt
            .query_map([], |r| {
                Ok(LanDevice {
                    device_id: r.get(0)?,
                    label: r.get(1)?,
                    state: r.get(2)?,
                    created_at: r.get(3)?,
                    last_seen_at: r.get(4)?,
                    revoked_at: r.get(5)?,
                    allow_control: r.get::<_, i64>(6)? != 0,
                    allow_edit: r.get::<_, i64>(7)? != 0,
                    client_id: r.get(8)?,
                    allow_sync: r.get::<_, i64>(9)? != 0,
                    sync_asked: r.get::<_, i64>(10)? != 0,
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    /// True while the device may use its token (not revoked, digest present).
    pub fn lan_device_active(&self, device_id: &str) -> anyhow::Result<bool> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM lan_devices WHERE device_id = ?1 AND state = 'active'
                 AND token_digest IS NOT NULL",
                [device_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// `(active, allow_control)` of a device; `None` when it is unknown.
    pub fn lan_device_permissions(&self, device_id: &str) -> anyhow::Result<Option<(bool, bool)>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT (state = 'active' AND token_digest IS NOT NULL), allow_control
                 FROM lan_devices WHERE device_id = ?1",
                [device_id],
                |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?)
    }

    /// Turns "may drive playback" on or off for an active device. False when no active device
    /// has that id.
    pub fn lan_set_device_control(&self, device_id: &str, allow: bool) -> anyhow::Result<bool> {
        Ok(self.conn().execute(
            "UPDATE lan_devices SET allow_control = ?1 WHERE device_id = ?2 AND state = 'active'",
            params![i64::from(allow), device_id],
        )? > 0)
    }

    /// Revokes a device and clears its digest, so the token stops working at once. False when
    /// the device is unknown or already revoked.
    pub fn lan_revoke_device(&self, device_id: &str) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let done = tx.execute(
            "UPDATE lan_devices SET state = 'revoked', token_digest = NULL, revoked_at = ?1,
                    allow_edit = 0, allow_sync = 0
             WHERE device_id = ?2 AND state = 'active'",
            params![self.now(), device_id],
        )? > 0;
        if done {
            crate::sync::forget_peer_in(&tx, device_id)?;
        }
        tx.commit()?;
        Ok(done)
    }

    /// Removes a device row entirely (forgetting a revoked device).
    pub fn lan_delete_device(&self, device_id: &str) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let client: Option<String> = tx
            .query_row(
                "SELECT client_id FROM lan_devices WHERE device_id = ?1",
                [device_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let gone = tx.execute("DELETE FROM lan_devices WHERE device_id = ?1", [device_id])? > 0;
        crate::sync::forget_peer_in(&tx, device_id)?;
        // What the host remembers of a phone goes with its last device row (a revoked row stays
        // so a re-pair of the same phone resumes where it stopped).
        for key in client.iter().map(String::as_str).chain([device_id]) {
            let still: bool = tx
                .query_row(
                    "SELECT 1 FROM lan_devices WHERE client_id = ?1 OR device_id = ?1",
                    [key],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !still {
                tx.execute("DELETE FROM lan_op_log WHERE client_id = ?1", [key])?;
                tx.execute("DELETE FROM lan_client_state WHERE client_id = ?1", [key])?;
                tx.execute("DELETE FROM lan_client_uid_map WHERE client_id = ?1", [key])?;
            }
        }
        tx.commit()?;
        Ok(gone)
    }

    // ----- receiver: hosts -----

    /// Adds or re-pairs a host: connection fields are replaced, the mirror is kept. A new pairing
    /// (another device id) starts the record sync over with a first merge: what was removed on the
    /// computer meanwhile is asked, not deleted.
    pub fn lan_host_put(&self, h: &LanHostRecord) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let before: Option<String> = tx
            .query_row(
                "SELECT device_id FROM lan_hosts WHERE host_id = ?1",
                [&h.host_id],
                |r| r.get(0),
            )
            .optional()?;
        if before.is_some_and(|id| id != h.device_id) {
            crate::sync::leave_in(&tx, &h.host_id)?;
            // A new pairing: sharing the listening history is asked again.
            crate::sync::drop_questions_in(&tx, &h.host_id)?;
            tx.execute(
                "UPDATE lan_hosts SET allow_sync = 0, sync_asked = 0 WHERE host_id = ?1",
                [&h.host_id],
            )?;
        }
        tx.execute(
            "INSERT INTO lan_hosts (host_id, label, address, port, fingerprint, device_id, paired_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(host_id) DO UPDATE SET label = excluded.label, address = excluded.address,
               port = excluded.port, fingerprint = excluded.fingerprint,
               device_id = excluded.device_id, paired_at = excluded.paired_at",
            params![
                h.host_id,
                h.label,
                h.address,
                h.port,
                h.fingerprint,
                h.device_id,
                h.paired_at
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn lan_hosts(&self) -> anyhow::Result<Vec<LanHostRecord>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {HOST_COLUMNS} FROM lan_hosts ORDER BY label, host_id"
        ))?;
        Ok(stmt
            .query_map([], host_from_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn lan_host(&self, host_id: &str) -> anyhow::Result<Option<LanHostRecord>> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {HOST_COLUMNS} FROM lan_hosts WHERE host_id = ?1"),
                [host_id],
                host_from_row,
            )
            .optional()?)
    }

    /// Updates where a host is reached (same host id, same pinned certificate).
    pub fn lan_host_set_endpoint(
        &self,
        host_id: &str,
        address: &str,
        port: u16,
    ) -> anyhow::Result<bool> {
        Ok(self.conn().execute(
            "UPDATE lan_hosts SET address = ?1, port = ?2 WHERE host_id = ?3",
            params![address, port, host_id],
        )? > 0)
    }

    /// Like [`Store::lan_host_set_endpoint`], but only while the row is still the pairing the
    /// caller verified (same pinned certificate, device id and pairing time): a re-pairing that
    /// landed in between keeps its own address.
    pub fn lan_host_set_endpoint_if(
        &self,
        host: &LanHostRecord,
        address: &str,
        port: u16,
    ) -> anyhow::Result<bool> {
        Ok(self.conn().execute(
            "UPDATE lan_hosts SET address = ?1, port = ?2
              WHERE host_id = ?3 AND fingerprint = ?4 AND device_id = ?5 AND paired_at = ?6",
            params![
                address,
                port,
                host.host_id,
                host.fingerprint,
                host.device_id,
                host.paired_at
            ],
        )? > 0)
    }

    /// Forgets a host and its mirror. Offline rows are returned and removed so the caller can
    /// delete the files.
    pub fn lan_host_remove(&self, host_id: &str) -> anyhow::Result<Vec<LanOfflineRow>> {
        let offline = self.lan_offline_list(Some(host_id))?;
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        // Its outbox goes with it: likes it never confirmed stay as the phone's own.
        let kept = crate::lan_outbox::keep_likes_of_forgotten_host_in(&tx, host_id, now)?;
        crate::sync::forget_peer_in(&tx, host_id)?;
        tx.execute("DELETE FROM lan_offline WHERE host_id = ?1", [host_id])?;
        tx.execute("DELETE FROM lan_hosts WHERE host_id = ?1", [host_id])?;
        tx.commit()?;
        drop(conn);
        if kept > 0 {
            self.invalidate_taste();
        }
        Ok(offline)
    }

    pub fn lan_host_mark_stale(&self, host_id: &str, stale: bool) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE lan_hosts SET stale = ?1 WHERE host_id = ?2",
            params![stale, host_id],
        )?;
        Ok(())
    }

    // ----- receiver: mirror (staged, then activated) -----

    /// Starts a staged snapshot. Leftovers of an interrupted earlier refresh are dropped.
    pub fn lan_mirror_begin(&self, host_id: &str) -> anyhow::Result<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let (next, active): (i64, Option<i64>) = tx
            .query_row(
                "SELECT next_snapshot, active_snapshot FROM lan_hosts WHERE host_id = ?1",
                [host_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .context("eşleşmiş cihaz bulunamadı")?;
        for table in MIRROR_TABLES {
            tx.execute(
                &format!("DELETE FROM {table} WHERE host_id = ?1 AND snapshot_id IS NOT ?2"),
                params![host_id, active],
            )?;
        }
        tx.execute(
            "UPDATE lan_hosts SET next_snapshot = ?1 WHERE host_id = ?2",
            params![next + 1, host_id],
        )?;
        tx.commit()?;
        Ok(next)
    }

    pub fn lan_mirror_put_tracks(
        &self,
        host_id: &str,
        snapshot: i64,
        tracks: &[MirrorTrack],
    ) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO lan_mirror_tracks (host_id, snapshot_id, track_id, title,
                 artists_json, album, duration_ms, container, size_bytes, media_rev, has_cover)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for t in tracks {
                stmt.execute(params![
                    host_id,
                    snapshot,
                    t.track_id,
                    t.title,
                    serde_json::to_string(&t.artists)?,
                    t.album,
                    t.duration_ms.map(|v| v as i64),
                    t.container,
                    t.size_bytes as i64,
                    t.media_rev,
                    t.has_cover,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn lan_mirror_put_playlist(
        &self,
        host_id: &str,
        snapshot: i64,
        playlist: &MirrorPlaylist,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO lan_mirror_playlists
             (host_id, snapshot_id, playlist_id, name, track_count) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                host_id,
                snapshot,
                playlist.playlist_id,
                playlist.name,
                playlist.track_count
            ],
        )?;
        Ok(())
    }

    /// Entry JSON as the wire sends it; `position` is the index inside the playlist.
    pub fn lan_mirror_put_entry(
        &self,
        host_id: &str,
        snapshot: i64,
        playlist_id: &str,
        position: i64,
        entry_json: &str,
    ) -> anyhow::Result<()> {
        self.lan_mirror_put_entry_uid(host_id, snapshot, playlist_id, position, entry_json, None)
    }

    /// [`Store::lan_mirror_put_entry`] with the entry's stable id (account scope).
    pub fn lan_mirror_put_entry_uid(
        &self,
        host_id: &str,
        snapshot: i64,
        playlist_id: &str,
        position: i64,
        entry_json: &str,
        entry_uid: Option<&str>,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO lan_mirror_entries
             (host_id, snapshot_id, playlist_id, position, entry_json, entry_uid)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                host_id,
                snapshot,
                playlist_id,
                position,
                entry_json,
                entry_uid
            ],
        )?;
        Ok(())
    }

    pub fn lan_mirror_put_like(
        &self,
        host_id: &str,
        snapshot: i64,
        position: i64,
        entry_json: &str,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO lan_mirror_likes (host_id, snapshot_id, position, entry_json)
             VALUES (?1, ?2, ?3, ?4)",
            params![host_id, snapshot, position, entry_json],
        )?;
        Ok(())
    }

    /// Makes the staged snapshot the active one and drops every other snapshot, in one
    /// transaction: readers see the old mirror or the new one, never a mix.
    pub fn lan_mirror_activate(
        &self,
        host_id: &str,
        snapshot: i64,
        revision: i64,
        device_id: &str,
    ) -> anyhow::Result<()> {
        let now = self.now();
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        // Only the newest staged snapshot may become active: a refresh that was superseded by
        // a later `lan_mirror_begin` has lost its rows and must not activate what is left.
        let row: Option<(i64, String)> = tx
            .query_row(
                "SELECT next_snapshot, device_id FROM lan_hosts WHERE host_id = ?1",
                [host_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((next, current_device)) = row else {
            bail!("eşleşmiş cihaz bulunamadı");
        };
        if next != snapshot + 1 {
            bail!("yenileme başka bir yenilemeyle değiştirildi");
        }
        // The refresh began under a pairing that has since been replaced (re-pair): its data
        // came through the old identity and must not become the active mirror.
        if current_device != device_id {
            bail!("eşleşme değişti; yenileme geçersiz");
        }
        let n = tx.execute(
            "UPDATE lan_hosts SET active_snapshot = ?1, catalog_revision = ?2, refreshed_at = ?3,
             stale = 0 WHERE host_id = ?4",
            params![snapshot, revision, now, host_id],
        )?;
        if n == 0 {
            bail!("eşleşmiş cihaz bulunamadı");
        }
        for table in MIRROR_TABLES {
            tx.execute(
                &format!("DELETE FROM {table} WHERE host_id = ?1 AND snapshot_id != ?2"),
                params![host_id, snapshot],
            )?;
        }
        // Notes of a computer that is not the account home (`lan_outbox`): its list settles them
        // too, but one without any like may only mean that it does not share them.
        let shares_likes: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM lan_mirror_likes WHERE host_id = ?1 AND snapshot_id = ?2)",
            params![host_id, snapshot],
            |r| r.get(0),
        )?;
        crate::lan_outbox::forget_notes_in(&tx, host_id, shares_likes, now)?;
        crate::sync::drop_mirror_likes_in(&tx, host_id)?;
        tx.commit()?;
        Ok(())
    }

    /// Copies the entries of one playlist from the snapshot `old` into the staged `new` one
    /// (an incremental refresh: the host sent only the header). `None` when the old copy is
    /// not what the new header describes (missing, or another entry count): the caller then
    /// asks for everything.
    pub fn lan_mirror_copy_playlist(
        &self,
        host_id: &str,
        old: i64,
        new: i64,
        playlist_id: &str,
        expected_count: u32,
    ) -> anyhow::Result<Option<usize>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let stored: Option<i64> = tx
            .query_row(
                "SELECT track_count FROM lan_mirror_playlists
                 WHERE host_id = ?1 AND snapshot_id = ?2 AND playlist_id = ?3",
                params![host_id, old, playlist_id],
                |r| r.get(0),
            )
            .optional()?;
        if stored != Some(i64::from(expected_count)) {
            return Ok(None);
        }
        let n = tx.execute(
            "INSERT OR REPLACE INTO lan_mirror_entries
                 (host_id, snapshot_id, playlist_id, position, entry_json, entry_uid)
             SELECT host_id, ?3, playlist_id, position, entry_json, entry_uid
             FROM lan_mirror_entries WHERE host_id = ?1 AND snapshot_id = ?2 AND playlist_id = ?4",
            params![host_id, old, new, playlist_id],
        )?;
        tx.commit()?;
        Ok(Some(n))
    }

    /// The `scan` token of the host's last refresh, while it may still be used for an
    /// incremental one (a full refresh ran less than six hours ago).
    pub fn lan_scan_token(&self, host_id: &str, now: i64) -> Option<String> {
        const FULL_EVERY_SECS: i64 = 6 * 3600;
        let v: String = self.get(&format!("lan.scan.{host_id}"))?;
        let (token, full_at) = v.split_once('|')?;
        let full_at: i64 = full_at.parse().ok()?;
        (now.saturating_sub(full_at) < FULL_EVERY_SECS && now >= full_at).then(|| token.to_string())
    }

    /// Remembers the `scan` token of a refresh that was activated. `full`: it was a full one
    /// (the clock of the next forced full refresh starts again).
    pub fn lan_scan_token_put(&self, host_id: &str, token: &str, full: bool, now: i64) {
        let key = format!("lan.scan.{host_id}");
        let full_at = if full {
            now
        } else {
            self.get::<String>(&key)
                .and_then(|v| v.split_once('|').and_then(|(_, f)| f.parse().ok()))
                .unwrap_or(now)
        };
        let _ = self.set(&key, &format!("{token}|{full_at}"));
    }

    /// Drops a staged snapshot after a failed refresh and marks the active one stale.
    pub fn lan_mirror_abort(&self, host_id: &str, snapshot: i64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for table in MIRROR_TABLES {
            tx.execute(
                &format!("DELETE FROM {table} WHERE host_id = ?1 AND snapshot_id = ?2"),
                params![host_id, snapshot],
            )?;
        }
        tx.execute(
            "UPDATE lan_hosts SET stale = 1 WHERE host_id = ?1",
            [host_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ----- receiver: reading the active mirror -----

    /// A page of mirrored tracks ordered by id (active snapshot).
    pub fn lan_mirror_tracks(
        &self,
        host_id: &str,
        after: Option<&str>,
        limit: usize,
    ) -> anyhow::Result<Vec<MirrorTrack>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {MIRROR_TRACK_COLUMNS} FROM lan_mirror_tracks
             WHERE host_id = ?1 AND track_id > ?2
               AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1)
             ORDER BY track_id LIMIT ?3"
        ))?;
        Ok(stmt
            .query_map(
                params![host_id, after.unwrap_or(""), i64::try_from(limit)?],
                mirror_track_from_row,
            )?
            .collect::<Result<_, _>>()?)
    }

    pub fn lan_mirror_track(
        &self,
        host_id: &str,
        track_id: &str,
    ) -> anyhow::Result<Option<MirrorTrack>> {
        mirror_track_in(&self.conn(), host_id, track_id)
    }

    /// The mirrored playlists as the user sees them: for the account home the pending edits of
    /// this phone are folded in (see `lan_outbox`).
    pub fn lan_mirror_playlists(&self, host_id: &str) -> anyhow::Result<Vec<MirrorPlaylist>> {
        self.lan_effective_playlists(host_id)
    }

    /// The mirror as the host last reported it.
    pub(crate) fn lan_mirror_playlists_raw(
        &self,
        host_id: &str,
    ) -> anyhow::Result<Vec<MirrorPlaylist>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT playlist_id, name, track_count FROM lan_mirror_playlists
             WHERE host_id = ?1
               AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1)
             ORDER BY name, playlist_id",
        )?;
        Ok(stmt
            .query_map([host_id], |r| {
                Ok(MirrorPlaylist {
                    playlist_id: r.get(0)?,
                    name: r.get(1)?,
                    track_count: r.get::<_, i64>(2)?.max(0) as u32,
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    /// Entry JSON of a mirrored playlist in order (at most `MAX_MIRROR_LIST_ENTRIES`).
    pub fn lan_mirror_playlist_entries(
        &self,
        host_id: &str,
        playlist_id: &str,
    ) -> anyhow::Result<Vec<String>> {
        Ok(self
            .lan_effective_entries(host_id, playlist_id, Self::MAX_MIRROR_LIST_ENTRIES)?
            .into_iter()
            .map(|e| e.json)
            .collect())
    }

    /// Entries of a mirrored playlist as the user sees them, with the ids a removal names and
    /// whether the entry is still only on this phone.
    pub fn lan_mirror_playlist_entries_effective(
        &self,
        host_id: &str,
        playlist_id: &str,
    ) -> anyhow::Result<Vec<crate::lan_outbox::EffectiveEntry>> {
        self.lan_effective_entries(host_id, playlist_id, Self::MAX_MIRROR_LIST_ENTRIES)
    }

    /// The first `limit` mirrored entries of a list, the limit applied by SQL.
    pub(crate) fn lan_mirror_entries_limited(
        &self,
        host_id: &str,
        playlist_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<crate::lan_outbox::EffectiveEntry>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT entry_json, entry_uid FROM lan_mirror_entries
             WHERE host_id = ?1 AND playlist_id = ?2
               AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1)
             ORDER BY position LIMIT ?3",
        )?;
        Ok(stmt
            .query_map(
                params![
                    host_id,
                    playlist_id,
                    limit.min(Self::MAX_MIRROR_LIST_ENTRIES) as i64
                ],
                |r| {
                    Ok(crate::lan_outbox::EffectiveEntry {
                        json: r.get(0)?,
                        uid: r.get(1)?,
                        pending: false,
                    })
                },
            )?
            .collect::<Result<_, _>>()?)
    }

    /// Only the first `limit` entry JSONs of a mirrored playlist (cover generation): memory
    /// stays constant however large the mirrored list is.
    pub fn lan_mirror_playlist_entries_head(
        &self,
        host_id: &str,
        playlist_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<String>> {
        Ok(self
            .lan_effective_entries(host_id, playlist_id, limit)?
            .into_iter()
            .map(|e| e.json)
            .collect())
    }

    /// The first `limit` mirrored entries of each list in `playlist_ids`, in one query.
    pub(crate) fn lan_mirror_entries_batch(
        &self,
        host_id: &str,
        playlist_ids: &[String],
        limit: usize,
    ) -> anyhow::Result<std::collections::HashMap<String, Vec<crate::lan_outbox::EffectiveEntry>>>
    {
        let mut out: std::collections::HashMap<_, Vec<_>> = std::collections::HashMap::new();
        if playlist_ids.is_empty() || limit == 0 {
            return Ok(out);
        }
        let limit = limit.min(Self::MAX_MIRROR_LIST_ENTRIES);
        let conn = self.conn();
        for chunk in playlist_ids.chunks(400) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT playlist_id, entry_json, entry_uid FROM (
                   SELECT playlist_id, entry_json, entry_uid, position,
                          ROW_NUMBER() OVER (PARTITION BY playlist_id ORDER BY position) AS rn
                   FROM lan_mirror_entries
                   WHERE host_id = ? AND playlist_id IN ({marks})
                     AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?)
                 ) WHERE rn <= ? ORDER BY playlist_id, position"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut args: Vec<rusqlite::types::Value> = vec![host_id.to_string().into()];
            args.extend(chunk.iter().map(|c| c.clone().into()));
            args.push(host_id.to_string().into());
            args.push(i64::try_from(limit).unwrap_or(i64::MAX).into());
            let rows = stmt.query_map(rusqlite::params_from_iter(args), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    crate::lan_outbox::EffectiveEntry {
                        json: r.get(1)?,
                        uid: r.get(2)?,
                        pending: false,
                    },
                ))
            })?;
            for row in rows {
                let (pl, e) = row?;
                out.entry(pl).or_default().push(e);
            }
        }
        Ok(out)
    }

    /// [`Store::lan_mirror_playlist_entries_head`] for many lists at once: the device's pending
    /// operations are read once.
    pub fn lan_mirror_playlist_heads(
        &self,
        host_id: &str,
        playlist_ids: &[String],
        limit: usize,
    ) -> anyhow::Result<std::collections::HashMap<String, Vec<String>>> {
        self.lan_effective_heads(host_id, playlist_ids, limit)
    }

    /// Only the first `limit` mirrored like JSONs (never more than `MAX_MIRROR_LIKES`).
    pub fn lan_mirror_likes_head(
        &self,
        host_id: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<String>> {
        self.lan_effective_likes(host_id, limit)
    }

    /// The mirrored likes in order (at most `MAX_MIRROR_LIKES`).
    pub fn lan_mirror_likes(&self, host_id: &str) -> anyhow::Result<Vec<String>> {
        self.lan_mirror_likes_head(host_id, Self::MAX_MIRROR_LIKES)
    }

    /// Whether the active snapshot of `host_id` has the mirrored track `track_id`.
    pub fn lan_mirror_track_exists(&self, host_id: &str, track_id: &str) -> bool {
        self.conn()
            .query_row(
                "SELECT 1 FROM lan_mirror_tracks
                 WHERE host_id = ?1 AND track_id = ?2
                   AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1)",
                params![host_id, track_id],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    /// The mirrored tracks of the active snapshot of `host_id` among `ids`, in batched queries
    /// (a handful of statements, not one per id). Ids that are not UUID-shaped or not in the
    /// snapshot are simply absent from the map.
    pub fn lan_mirror_tracks_by_ids(
        &self,
        host_id: &str,
        ids: &[&str],
    ) -> anyhow::Result<std::collections::HashMap<String, MirrorTrack>> {
        /// Well below SQLite's variable limit on every platform.
        const CHUNK: usize = 400;
        let mut out = std::collections::HashMap::new();
        let conn = self.conn();
        for chunk in ids.chunks(CHUNK) {
            let marks = vec!["?"; chunk.len()].join(",");
            let mut stmt = conn.prepare(&format!(
                "SELECT {MIRROR_TRACK_COLUMNS} FROM lan_mirror_tracks
                 WHERE host_id = ?1
                   AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1)
                   AND track_id IN ({marks})"
            ))?;
            let args = std::iter::once(host_id).chain(chunk.iter().copied());
            let rows = stmt.query_map(rusqlite::params_from_iter(args), mirror_track_from_row)?;
            for row in rows {
                let t = row?;
                out.insert(t.track_id.clone(), t);
            }
        }
        Ok(out)
    }

    /// Number of mirrored likes without loading their JSON.
    pub fn lan_mirror_likes_count(&self, host_id: &str) -> anyhow::Result<usize> {
        self.lan_effective_likes_count(host_id)
    }

    pub(crate) fn lan_mirror_likes_count_raw(&self, host_id: &str) -> anyhow::Result<usize> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM lan_mirror_likes
             WHERE host_id = ?1
               AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1)",
            [host_id],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as usize)
    }

    pub fn lan_mirror_track_count(&self, host_id: &str) -> anyhow::Result<u64> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM lan_mirror_tracks WHERE host_id = ?1
             AND snapshot_id IS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1)",
            [host_id],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u64)
    }

    /// Counts distinct songs in the active mirror, including references in lists and
    /// likes. Only a scalar leaves SQLite, even for a large catalog. The file-only
    /// count remains available for callers that page the local-file catalog.
    pub fn lan_mirror_song_count(&self, host_id: &str) -> anyhow::Result<u64> {
        let conn = self.conn();
        // The computer's likes are this device's own then (`sync`).
        let shared_likes = crate::sync::like_records_in(&conn, host_id)?;
        let n: i64 = conn.query_row(
            "WITH active AS (SELECT active_snapshot FROM lan_hosts WHERE host_id = ?1),
             entries AS (
                SELECT entry_json FROM lan_mirror_entries
                WHERE host_id = ?1 AND snapshot_id IS (SELECT active_snapshot FROM active)
                UNION ALL
                SELECT entry_json FROM lan_mirror_likes
                WHERE host_id = ?1 AND snapshot_id IS (SELECT active_snapshot FROM active)
                UNION ALL
                SELECT json_object('kind', 'ref', 'provider', provider, 'id', id) FROM liked
                WHERE ?3
             ), refs AS (
                SELECT json_extract(entry, '$.provider') AS provider,
                       json_extract(entry, '$.id') AS id
                FROM (SELECT CASE WHEN json_valid(entry_json) THEN entry_json ELSE '{}' END AS entry
                      FROM entries)
                WHERE json_extract(entry, '$.kind') = 'ref' AND json_type(entry, '$.id') = 'text'
             )
             SELECT COUNT(*) FROM (
                SELECT ?2 AS provider, track_id AS id FROM lan_mirror_tracks
                WHERE host_id = ?1 AND snapshot_id IS (SELECT active_snapshot FROM active)
                UNION
                SELECT provider, id FROM refs
                WHERE provider = 'ytmusic' AND length(id) = 11
                  AND id NOT GLOB '*[^A-Za-z0-9_-]*'
             )",
            params![host_id, LOCAL_PROVIDER, shared_likes],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as u64)
    }

    // ----- receiver: offline copies -----

    pub fn lan_offline_put(&self, row: &LanOfflineRow) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO lan_offline (host_id, track_id, media_rev, expected_len,
             file_name, state, bytes_done, title, artists_json, album, duration_ms, container,
             updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                row.host_id,
                row.track_id,
                row.media_rev,
                row.expected_len as i64,
                row.file_name,
                row.state,
                row.bytes_done as i64,
                row.title,
                serde_json::to_string(&row.artists)?,
                row.album,
                row.duration_ms.map(|v| v as i64),
                row.container,
                self.now(),
            ],
        )?;
        Ok(())
    }

    /// Reserves room for an offline copy and records its row in one transaction: the sum of
    /// every other row's expected length plus this one must fit `quota`, and the host must
    /// still be paired. Two downloads cannot both pass the check.
    pub fn lan_offline_reserve(
        &self,
        row: &LanOfflineRow,
        quota: u64,
    ) -> anyhow::Result<LanReserve> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let host: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM lan_hosts WHERE host_id = ?1",
                [&row.host_id],
                |r| r.get(0),
            )
            .optional()?;
        if host.is_none() {
            return Ok(LanReserve::HostGone);
        }
        let used: i64 = tx.query_row(
            "SELECT COALESCE(SUM(expected_len), 0) FROM lan_offline
             WHERE NOT (host_id = ?1 AND track_id = ?2)",
            params![row.host_id, row.track_id],
            |r| r.get(0),
        )?;
        if (used.max(0) as u64).saturating_add(row.expected_len) > quota {
            return Ok(LanReserve::QuotaFull);
        }
        tx.execute(
            "INSERT OR REPLACE INTO lan_offline (host_id, track_id, media_rev, expected_len,
             file_name, state, bytes_done, title, artists_json, album, duration_ms, container,
             updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                row.host_id,
                row.track_id,
                row.media_rev,
                row.expected_len as i64,
                row.file_name,
                row.state,
                row.bytes_done as i64,
                row.title,
                serde_json::to_string(&row.artists)?,
                row.album,
                row.duration_ms.map(|v| v as i64),
                row.container,
                self.now(),
            ],
        )?;
        tx.commit()?;
        Ok(LanReserve::Reserved)
    }

    /// Marks the copy complete, only while the row still names this file. False when the row
    /// was removed (or the host forgotten) in the meantime: the caller deletes its file.
    pub fn lan_offline_complete(
        &self,
        host_id: &str,
        track_id: &str,
        file_name: &str,
    ) -> anyhow::Result<bool> {
        Ok(self.conn().execute(
            "UPDATE lan_offline SET state = ?1, bytes_done = expected_len, updated_at = ?2
             WHERE host_id = ?3 AND track_id = ?4 AND file_name = ?5",
            params![OFFLINE_COMPLETE, self.now(), host_id, track_id, file_name],
        )? > 0)
    }

    pub fn lan_offline_get(
        &self,
        host_id: &str,
        track_id: &str,
    ) -> anyhow::Result<Option<LanOfflineRow>> {
        Ok(self
            .conn()
            .query_row(
                &format!(
                    "SELECT {OFFLINE_COLUMNS} FROM lan_offline WHERE host_id = ?1 AND track_id = ?2"
                ),
                params![host_id, track_id],
                offline_from_row,
            )
            .optional()?)
    }

    pub fn lan_offline_list(&self, host_id: Option<&str>) -> anyhow::Result<Vec<LanOfflineRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {OFFLINE_COLUMNS} FROM lan_offline WHERE ?1 IS NULL OR host_id = ?1
             ORDER BY host_id, track_id"
        ))?;
        Ok(stmt
            .query_map([host_id], offline_from_row)?
            .collect::<Result<_, _>>()?)
    }

    pub fn lan_offline_set_progress(
        &self,
        host_id: &str,
        track_id: &str,
        bytes_done: u64,
        state: &str,
    ) -> anyhow::Result<()> {
        self.conn().execute(
            "UPDATE lan_offline SET bytes_done = ?1, state = ?2, updated_at = ?3
             WHERE host_id = ?4 AND track_id = ?5",
            params![bytes_done as i64, state, self.now(), host_id, track_id],
        )?;
        Ok(())
    }

    pub fn lan_offline_remove(&self, host_id: &str, track_id: &str) -> anyhow::Result<bool> {
        Ok(self.conn().execute(
            "DELETE FROM lan_offline WHERE host_id = ?1 AND track_id = ?2",
            params![host_id, track_id],
        )? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "11111111-1111-4111-8111-111111111111";
    const T1: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

    fn host_record() -> LanHostRecord {
        LanHostRecord {
            host_id: HOST.into(),
            label: "Masaüstü".into(),
            address: "192.168.1.5".into(),
            port: 4000,
            fingerprint: "fp".into(),
            device_id: "dev".into(),
            paired_at: 1,
            active_snapshot: None,
            catalog_revision: 0,
            refreshed_at: None,
            stale: false,
        }
    }

    fn mt(id: &str, title: &str) -> MirrorTrack {
        MirrorTrack {
            track_id: id.into(),
            title: title.into(),
            artists: vec!["Sanatçı".into()],
            album: None,
            duration_ms: Some(1000),
            container: "mp3".into(),
            size_bytes: 10,
            media_rev: "r".into(),
            has_cover: false,
        }
    }

    fn yt(id: &str) -> Track {
        Track {
            id: id.into(),
            provider: "ytmusic".into(),
            title: format!("T {id}"),
            artists: Vec::new(),
            album: None,
            duration_ms: None,
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        }
    }

    /// Every kind of library write moves the watcher stamp, also inside one clock second.
    #[test]
    fn the_library_stamp_follows_every_kind_of_write() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_state(HOST).unwrap();
        // The watcher compares each stamp with the one before it.
        let mut last = s.lan_library_stamp().unwrap();
        let mut step = |what: &str, s: &Store| {
            let now = s.lan_library_stamp().unwrap();
            assert_ne!(last, now, "stamp did not move: {what}");
            last = now;
        };
        s.like(&yt("aaaaaaaaaaa")).unwrap();
        step("like", &s);
        s.unlike("ytmusic", "aaaaaaaaaaa").unwrap();
        step("unlike", &s);
        let pl = s.create_playlist("Liste", None).unwrap();
        step("create", &s);
        s.rename_playlist(pl, "Listf").unwrap();
        step("rename", &s);
        s.add_to_playlist(pl, &[yt("bbbbbbbbbbb"), yt("ccccccccccc")])
            .unwrap();
        step("add", &s);
        let positions: Vec<i64> = {
            let c = s.conn();
            let mut st = c
                .prepare("SELECT position FROM playlist_tracks ORDER BY position")
                .unwrap();
            st.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        let rev: Vec<i64> = positions.iter().rev().copied().collect();
        s.reorder_playlist(pl, &rev).unwrap();
        step("reorder", &s);
        // Remove the last entry and add another one of the same shape in the same second.
        s.remove_from_playlist(pl, positions[1] as usize).unwrap();
        step("remove", &s);
        s.add_to_playlist(pl, &[yt("ddddddddddd")]).unwrap();
        step("remove-then-add", &s);
        s.delete_playlist(pl).unwrap();
        step("delete", &s);
        // Reading changes nothing.
        let before = s.lan_library_stamp().unwrap();
        let _ = s.liked();
        assert_eq!(before, s.lan_library_stamp().unwrap());
    }

    /// F6: a verified address is written only while the row is still the pairing it was
    /// verified against; a re-pairing that landed in between keeps its own address.
    #[test]
    fn an_endpoint_update_waits_for_the_same_pairing() {
        let s = Store::open_in_memory().unwrap();
        let verified = host_record();
        s.lan_host_put(&verified).unwrap();
        // Same pairing: the update lands.
        assert!(
            s.lan_host_set_endpoint_if(&verified, "192.168.1.9", 4001)
                .unwrap()
        );
        assert_eq!(s.lan_host(HOST).unwrap().unwrap().address, "192.168.1.9");
        // The user re-paired meanwhile (new certificate, new device id, new time).
        let mut repaired = verified.clone();
        repaired.address = "192.168.1.77".into();
        repaired.fingerprint = "fp2".into();
        repaired.device_id = "dev2".into();
        repaired.paired_at = 2;
        s.lan_host_put(&repaired).unwrap();
        assert!(
            !s.lan_host_set_endpoint_if(&verified, "192.168.1.9", 4001)
                .unwrap()
        );
        assert_eq!(s.lan_host(HOST).unwrap().unwrap().address, "192.168.1.77");
    }

    /// A scan that only flips a file's availability (deleted, or back unchanged) changes no
    /// `updated_at`, yet the watcher stamp must move so the catalog is recomputed.
    #[test]
    fn the_library_stamp_follows_a_files_availability() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_state(HOST).unwrap();
        s.conn()
            .execute_batch(
                "INSERT INTO local_roots (id, path, display_name, added_at) VALUES ('r', 'C:/M', 'M', 1);
                 INSERT INTO local_tracks (id, root_id, rel_path, size_bytes, mtime_ms, container,
                     title, artists_json, search_text, tag_sig, first_seen_at, updated_at)
                 VALUES ('t', 'r', 'a.mp3', 1, 1, 'mp3', 'Şarkı', '[]', 'sarki', 's', 1, 1);",
            )
            .unwrap();
        let available = s.lan_library_stamp().unwrap();
        s.local_commit_scan(
            "r",
            s.local_begin_scan("r").unwrap(),
            &[],
            &[],
            &["t".into()],
            &|| false,
        )
        .unwrap();
        let missing = s.lan_library_stamp().unwrap();
        assert_ne!(available, missing, "deleting a file did not move the stamp");
        let generation = s.local_begin_scan("r").unwrap();
        s.local_commit_scan("r", generation, &[], &["t".into()], &[], &|| false)
            .unwrap();
        let back = s.lan_library_stamp().unwrap();
        assert_ne!(missing, back, "a file coming back did not move the stamp");
    }

    #[test]
    fn device_control_defaults_and_toggles() {
        let s = Store::open_in_memory().unwrap();
        s.lan_add_device("d1", "Telefon", &[1u8; 32]).unwrap();
        assert!(s.lan_devices().unwrap()[0].allow_control);
        assert_eq!(s.lan_device_permissions("d1").unwrap(), Some((true, true)));
        assert!(s.lan_set_device_control("d1", false).unwrap());
        assert_eq!(s.lan_device_permissions("d1").unwrap(), Some((true, false)));
        // An older pairing (column added by the ensure step) starts closed.
        s.conn()
            .execute(
                "INSERT INTO lan_devices (device_id, label, token_digest, state, created_at)
                 VALUES ('old', 'Eski', x'00', 'active', 1)",
                [],
            )
            .unwrap();
        assert_eq!(
            s.lan_device_permissions("old").unwrap(),
            Some((true, false))
        );
        // The owner can refuse control at pairing time: the device starts without it.
        s.lan_add_device_with_control("d2", "Kapalı", &[2u8; 32], false)
            .unwrap();
        assert_eq!(s.lan_device_permissions("d2").unwrap(), Some((true, false)));
        s.lan_revoke_device("d1").unwrap();
        assert_eq!(
            s.lan_device_permissions("d1").unwrap(),
            Some((false, false))
        );
        assert!(!s.lan_set_device_control("d1", true).unwrap());
        assert_eq!(s.lan_device_permissions("nobody").unwrap(), None);
    }

    #[test]
    fn published_song_count_deduplicates_refs_and_respects_scope() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_state(HOST).unwrap();
        let root = "root";
        s.add_local_root(root, "C:/Music", "Music", None).unwrap();
        let file = LocalTrackRecord {
            id: T1.into(),
            root_id: root.into(),
            rel_path: "a.mp3".into(),
            size_bytes: 10,
            mtime_ms: 1,
            container: "mp3".into(),
            duration_ms: Some(1000),
            title: "A".into(),
            artists: vec![],
            album: None,
            album_artist: None,
            disc_no: None,
            track_no: None,
            year: None,
            tag_sig: "s".into(),
            cover_key: None,
            native_file_key: None,
            available: true,
        };
        s.local_upsert_tracks(std::slice::from_ref(&file)).unwrap();
        let local = file.to_track();
        let mirrored = mt(T1, "Mirror").to_track(HOST);
        let mut yt = mirrored.clone();
        yt.provider = "ytmusic".into();
        yt.id = "abcdefghijk".into();
        let mut liked = yt.clone();
        liked.id = "lmnopqrstuv".into();
        let playlist = s
            .create_playlist_with_tracks("Shared", None, &[local, mirrored, yt.clone()])
            .unwrap();
        let other = s
            .create_playlist_with_tracks("Also shared", None, std::slice::from_ref(&yt))
            .unwrap();
        s.like(&yt).unwrap();
        s.like(&liked).unwrap();
        assert_eq!(s.lan_published_song_count().unwrap(), 0);
        s.lan_set_playlist_published(playlist, true).unwrap();
        s.lan_set_playlist_published(other, true).unwrap();
        assert_eq!(s.lan_published_song_count().unwrap(), 1);
        s.lan_set_publish_likes(true).unwrap();
        assert_eq!(s.lan_published_song_count().unwrap(), 2);
        s.lan_set_root_published(root, true).unwrap();
        assert_eq!(s.lan_published_song_count().unwrap(), 3);
        s.lan_set_root_published(root, false).unwrap();
        assert_eq!(s.lan_published_song_count().unwrap(), 2);
    }

    #[test]
    fn mirror_song_count_includes_distinct_refs_only_in_active_snapshot() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_put(&host_record()).unwrap();
        let a = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_tracks(HOST, a, &[mt(T1, "Local")])
            .unwrap();
        let reference = |id: &str| {
            serde_json::to_string(&LanEntry::Ref {
                provider: "ytmusic".into(),
                id: id.into(),
                title: "Song".into(),
                artists: vec![],
                album: None,
                duration_ms: None,
            })
            .unwrap()
        };
        let first = reference("abcdefghijk");
        let second = reference("lmnopqrstuv");
        let local = serde_json::to_string(&LanEntry::Local {
            track_id: T1.into(),
        })
        .unwrap();
        s.lan_mirror_put_entry(HOST, a, "P1", 0, &first).unwrap();
        s.lan_mirror_put_entry(HOST, a, "P2", 0, &first).unwrap();
        s.lan_mirror_put_like(HOST, a, 0, &first).unwrap();
        s.lan_mirror_put_like(HOST, a, 1, &second).unwrap();
        s.lan_mirror_put_like(HOST, a, 2, &local).unwrap();
        s.lan_mirror_put_like(HOST, a, 3, "invalid json").unwrap();
        assert_eq!(s.lan_mirror_song_count(HOST).unwrap(), 0);
        s.lan_mirror_activate(HOST, a, 1, "dev").unwrap();
        assert_eq!(s.lan_mirror_track_count(HOST).unwrap(), 1);
        assert_eq!(s.lan_mirror_song_count(HOST).unwrap(), 3);
        assert_eq!(s.lan_mirror_song_count("other").unwrap(), 0);
        let b = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_like(HOST, b, 0, &second).unwrap();
        assert_eq!(s.lan_mirror_song_count(HOST).unwrap(), 3);
        s.lan_mirror_activate(HOST, b, 2, "dev").unwrap();
        assert_eq!(s.lan_mirror_song_count(HOST).unwrap(), 1);
    }

    #[test]
    fn host_starts_disabled_and_unpublished() {
        let s = Store::open_in_memory().unwrap();
        let st = s.lan_host_state(HOST).unwrap();
        assert!(!st.enabled && !st.publish_likes);
        assert_eq!(st.port, 0);
        assert_eq!(st.catalog_revision, 0);
        // The id is stable: a second call with another candidate keeps the first.
        let again = s
            .lan_host_state("22222222-2222-4222-8222-222222222222")
            .unwrap();
        assert_eq!(again.host_id, HOST);
        assert!(s.lan_published_roots().unwrap().is_empty());
        assert!(s.lan_published_playlists().unwrap().is_empty());
        assert!(s.lan_devices().unwrap().is_empty());
        assert!(s.lan_likes_entries().unwrap().is_empty());
    }

    #[test]
    fn revoke_clears_the_digest() {
        let s = Store::open_in_memory().unwrap();
        s.lan_add_device("d1", "Telefon", &[7u8; 32]).unwrap();
        assert_eq!(s.lan_active_device_digests().unwrap().len(), 1);
        assert!(s.lan_revoke_device("d1").unwrap());
        assert!(!s.lan_revoke_device("d1").unwrap());
        assert!(s.lan_active_device_digests().unwrap().is_empty());
        let d = &s.lan_devices().unwrap()[0];
        assert_eq!(d.state, DEVICE_REVOKED);
        let digest: Option<Vec<u8>> = s
            .conn()
            .query_row("SELECT token_digest FROM lan_devices", [], |r| r.get(0))
            .unwrap();
        assert!(digest.is_none());
    }

    #[test]
    fn cover_reads_are_bounded_on_a_large_mirror() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_put(&host_record()).unwrap();
        let a = s.lan_mirror_begin(HOST).unwrap();
        let n = 20_000i64;
        for i in 0..n {
            let j = format!(r#"{{"k":"ref","id":"{i}"}}"#);
            s.lan_mirror_put_entry(HOST, a, "P1", i, &j).unwrap();
            s.lan_mirror_put_like(HOST, a, i, &j).unwrap();
        }
        s.lan_mirror_activate(HOST, a, 1, "dev").unwrap();
        let head = s.lan_mirror_playlist_entries_head(HOST, "P1", 200).unwrap();
        assert_eq!(head.len(), 200);
        assert!(head[0].contains(r#""id":"0""#) && head[199].contains(r#""id":"199""#));
        let likes = s.lan_mirror_likes_head(HOST, 200).unwrap();
        assert_eq!(likes.len(), 200);
        assert_eq!(s.lan_mirror_likes_count(HOST).unwrap(), n as usize);
        // The unbounded readers still return everything (list pages).
        assert_eq!(
            s.lan_mirror_playlist_entries(HOST, "P1").unwrap().len(),
            n as usize
        );
        assert_eq!(
            s.lan_mirror_playlist_entries_head(HOST, "P1", 0)
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn snapshots_staged_before_the_cap_are_never_read_whole() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_put(&host_record()).unwrap();
        let a = s.lan_mirror_begin(HOST).unwrap();
        let n = (Store::MAX_MIRROR_LIKES + 25) as i64;
        {
            let conn = s.conn();
            conn.execute_batch("BEGIN").unwrap();
            for i in 0..n {
                let j = format!(r#"{{"k":"ref","id":"{i}"}}"#);
                conn.execute(
                    "INSERT INTO lan_mirror_likes (host_id, snapshot_id, position, entry_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![HOST, a, i, j],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO lan_mirror_entries
                         (host_id, snapshot_id, playlist_id, position, entry_json)
                     VALUES (?1, ?2, 'P1', ?3, ?4)",
                    params![HOST, a, i, j],
                )
                .unwrap();
            }
            conn.execute_batch("COMMIT").unwrap();
        }
        s.lan_mirror_activate(HOST, a, 1, "dev").unwrap();
        // The count still tells the truth; every read is bounded.
        assert_eq!(s.lan_mirror_likes_count(HOST).unwrap(), n as usize);
        assert_eq!(
            s.lan_mirror_likes(HOST).unwrap().len(),
            Store::MAX_MIRROR_LIKES
        );
        assert_eq!(
            s.lan_mirror_likes_head(HOST, usize::MAX).unwrap().len(),
            Store::MAX_MIRROR_LIKES
        );
        assert_eq!(
            s.lan_mirror_playlist_entries(HOST, "P1").unwrap().len(),
            Store::MAX_MIRROR_LIST_ENTRIES
        );
        assert_eq!(
            s.lan_mirror_playlist_entries_head(HOST, "P1", usize::MAX)
                .unwrap()
                .len(),
            Store::MAX_MIRROR_LIST_ENTRIES
        );
    }

    #[test]
    fn mirror_track_exists_follows_the_active_snapshot() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_put(&host_record()).unwrap();
        let a = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_tracks(HOST, a, &[mt(T1, "A")]).unwrap();
        assert!(!s.lan_mirror_track_exists(HOST, T1), "not active yet");
        s.lan_mirror_activate(HOST, a, 1, "dev").unwrap();
        assert!(s.lan_mirror_track_exists(HOST, T1));
        assert!(!s.lan_mirror_track_exists(HOST, "no-such-track"));
        assert!(!s.lan_mirror_track_exists("other-host", T1));
    }

    #[test]
    fn mirror_tracks_are_read_by_id_in_batches_from_the_active_snapshot_only() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_put(&host_record()).unwrap();
        let a = s.lan_mirror_begin(HOST).unwrap();
        // Parça sayısı bir toplu sorgu dilimini (400) aşar.
        let ids: Vec<String> = (0..1_000)
            .map(|i| format!("00000000-0000-0000-0000-{i:012}"))
            .collect();
        let tracks: Vec<MirrorTrack> = ids.iter().map(|id| mt(id, "X")).collect();
        s.lan_mirror_put_tracks(HOST, a, &tracks).unwrap();
        let wanted: Vec<&str> = ids.iter().map(String::as_str).collect();
        // Etkinleşmeden hiçbiri görünmez.
        assert!(
            s.lan_mirror_tracks_by_ids(HOST, &wanted)
                .unwrap()
                .is_empty()
        );
        s.lan_mirror_activate(HOST, a, 1, "dev").unwrap();
        let got = s.lan_mirror_tracks_by_ids(HOST, &wanted).unwrap();
        assert_eq!(got.len(), 1_000);
        assert_eq!(got[&ids[999]].track_id, ids[999]);
        // Yalnız istenenler ve yalnız bu bilgisayarınkiler gelir; boş istek boş döner.
        let some = s
            .lan_mirror_tracks_by_ids(HOST, &[&ids[3], "no-such-track"])
            .unwrap();
        assert_eq!(some.len(), 1);
        assert!(
            s.lan_mirror_tracks_by_ids("other-host", &wanted)
                .unwrap()
                .is_empty()
        );
        assert!(s.lan_mirror_tracks_by_ids(HOST, &[]).unwrap().is_empty());
    }

    #[test]
    fn mirror_is_staged_then_activated_atomically() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_put(&host_record()).unwrap();
        let a = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_tracks(HOST, a, &[mt(T1, "Eski")]).unwrap();
        // Not active yet: nothing is visible.
        assert!(s.lan_mirror_tracks(HOST, None, 10).unwrap().is_empty());
        s.lan_mirror_activate(HOST, a, 3, "dev").unwrap();
        assert_eq!(
            s.lan_mirror_tracks(HOST, None, 10).unwrap()[0].title,
            "Eski"
        );
        // A second refresh stays invisible until activation, and an abort keeps the old one.
        let b = s.lan_mirror_begin(HOST).unwrap();
        assert_ne!(a, b);
        s.lan_mirror_put_tracks(HOST, b, &[mt(T1, "Yeni")]).unwrap();
        assert_eq!(
            s.lan_mirror_tracks(HOST, None, 10).unwrap()[0].title,
            "Eski"
        );
        s.lan_mirror_abort(HOST, b).unwrap();
        assert!(s.lan_host(HOST).unwrap().unwrap().stale);
        assert_eq!(
            s.lan_mirror_tracks(HOST, None, 10).unwrap()[0].title,
            "Eski"
        );
        let c = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_tracks(HOST, c, &[mt(T1, "Yeni")]).unwrap();
        s.lan_mirror_activate(HOST, c, 4, "dev").unwrap();
        let host = s.lan_host(HOST).unwrap().unwrap();
        assert!(!host.stale);
        assert_eq!(host.catalog_revision, 4);
        assert_eq!(
            s.lan_mirror_tracks(HOST, None, 10).unwrap()[0].title,
            "Yeni"
        );
        assert_eq!(s.lan_mirror_track_count(HOST).unwrap(), 1);
    }

    #[test]
    fn a_refresh_from_before_a_re_pair_cannot_activate() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_put(&host_record()).unwrap();
        let a = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_tracks(HOST, a, &[mt(T1, "a")]).unwrap();
        // Re-pairing replaces the device identity while the refresh is in flight.
        let mut again = host_record();
        again.device_id = "dev2".into();
        s.lan_host_put(&again).unwrap();
        assert!(s.lan_mirror_activate(HOST, a, 1, "dev").is_err());
        assert!(s.lan_host(HOST).unwrap().unwrap().active_snapshot.is_none());
    }

    #[test]
    fn a_superseded_refresh_cannot_activate() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_put(&host_record()).unwrap();
        let a = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_tracks(HOST, a, &[mt(T1, "a")]).unwrap();
        let b = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_tracks(HOST, b, &[mt(T1, "b")]).unwrap();
        assert!(s.lan_mirror_activate(HOST, a, 1, "dev").is_err());
        assert!(s.lan_mirror_tracks(HOST, None, 10).unwrap().is_empty());
        s.lan_mirror_activate(HOST, b, 2, "dev").unwrap();
        assert_eq!(s.lan_mirror_tracks(HOST, None, 10).unwrap()[0].title, "b");
    }

    #[test]
    fn forgetting_a_host_returns_offline_rows_and_clears_the_mirror() {
        let s = Store::open_in_memory().unwrap();
        s.lan_host_put(&host_record()).unwrap();
        let a = s.lan_mirror_begin(HOST).unwrap();
        s.lan_mirror_put_tracks(HOST, a, &[mt(T1, "x")]).unwrap();
        s.lan_mirror_activate(HOST, a, 1, "dev").unwrap();
        s.lan_offline_put(&LanOfflineRow {
            host_id: HOST.into(),
            track_id: T1.into(),
            media_rev: "r".into(),
            expected_len: 10,
            file_name: "f.bin".into(),
            state: OFFLINE_COMPLETE.into(),
            bytes_done: 10,
            title: "x".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            container: "mp3".into(),
            updated_at: 0,
        })
        .unwrap();
        let gone = s.lan_host_remove(HOST).unwrap();
        assert_eq!(gone.len(), 1);
        assert!(s.lan_mirror_tracks(HOST, None, 10).unwrap().is_empty());
        assert!(s.lan_offline_list(None).unwrap().is_empty());
    }

    #[test]
    fn lan_ids_are_uuid_shaped() {
        assert!(is_uuid_like(T1));
        assert!(!is_uuid_like("../../etc/passwd"));
        assert!(!is_uuid_like("C:\\Users\\a\\x.mp3"));
        assert_eq!(
            split_lan_track_id(&lan_track_id(HOST, T1)),
            Some((HOST, T1))
        );
        assert_eq!(split_lan_track_id("a_b"), None);
    }
}
