//! Shared account ("ortak hesap"), host side: the reads behind `GET /v1/catalog?scope=account`.
//!
//! Everything here is keyset-paged and tolerant: a cursor names a position (a track id, a
//! playlist row id and entry position, a like sequence), never an offset, so a write between two
//! pages cannot make the next page fail or repeat rows that are still there.

use rusqlite::{OptionalExtension, params};

use crate::Store;
use crate::lan::{LanEntry, is_uuid_like};
use crate::library::track_from_json;
use crate::local_library::LOCAL_PROVIDER;

/// A playlist header of the account catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountPlaylist {
    /// Local row id (the keyset position).
    pub row_id: i64,
    pub public_id: String,
    pub name: String,
    /// Entries the account catalog exports for this list.
    pub count: u32,
    pub updated_at: i64,
}

/// An entry of a playlist as the account catalog exports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountEntry {
    pub position: i64,
    pub uid: String,
    pub entry: LanEntry,
}

/// A like as the account catalog exports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountLike {
    pub seq: i64,
    pub entry: LanEntry,
}

const PUBLISHED_LOCAL: &str = "id IN (SELECT id FROM local_tracks WHERE availability = 'available'
         AND root_id IN (SELECT root_id FROM lan_published_roots))";

impl Store {
    /// `(library_seq, library_gen)` and the client's applied sequence. The applied sequence is
    /// read first, in a separate statement: it can only be older than the rows read afterwards
    /// (a batch that lands in between makes the rows newer, never the sequence), which is the
    /// safe direction.
    pub fn lan_account_head(&self, client_key: &str) -> anyhow::Result<(i64, String, i64)> {
        let conn = self.conn();
        let applied: i64 = conn
            .query_row(
                "SELECT applied_seq FROM lan_client_state WHERE client_id = ?1",
                [client_key],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let (seq, generation) = conn.query_row(
            "SELECT library_seq, library_gen FROM lan_host_state WHERE id = 1",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )?;
        Ok((seq, generation, applied))
    }

    /// The `public_id` of a playlist row (None when it is gone).
    pub fn lan_account_playlist_public(&self, row_id: i64) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT public_id FROM playlists WHERE id = ?1",
                [row_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Up to `limit` playlists with a row id above `after` (and no more than `max_playlists`
    /// playlists from the start), plus whether the list was cut at the maximum.
    pub fn lan_account_playlists_after(
        &self,
        after: i64,
        limit: usize,
        max_playlists: usize,
    ) -> anyhow::Result<(Vec<AccountPlaylist>, bool)> {
        let conn = self.conn();
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM playlists", [], |r| r.get(0))?;
        let truncated = total > max_playlists as i64;
        let ceiling: i64 = if truncated {
            conn.query_row(
                "SELECT id FROM playlists ORDER BY id LIMIT 1 OFFSET ?1",
                [max_playlists as i64 - 1],
                |r| r.get(0),
            )?
        } else {
            i64::MAX
        };
        let mut stmt = conn.prepare(&format!(
            "SELECT p.id, p.public_id, p.name, p.updated_at,
                    (SELECT COUNT(*) FROM playlist_tracks t WHERE t.playlist_id = p.id
                       AND t.provider != 'lan'
                       AND (t.provider != '{LOCAL_PROVIDER}' OR t.{PUBLISHED_LOCAL}))
             FROM playlists p
             WHERE p.id > ?1 AND p.id <= ?2 AND p.public_id IS NOT NULL
             ORDER BY p.id LIMIT ?3"
        ))?;
        let rows = stmt
            .query_map(
                params![after, ceiling, i64::try_from(limit).unwrap_or(i64::MAX)],
                |r| {
                    Ok(AccountPlaylist {
                        row_id: r.get(0)?,
                        public_id: r.get(1)?,
                        name: r.get(2)?,
                        updated_at: r.get(3)?,
                        count: u32::try_from(r.get::<_, i64>(4)?).unwrap_or(u32::MAX),
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((rows, truncated))
    }

    /// Up to `limit` exported entries of a playlist with a position above `after`.
    pub fn lan_account_entries_after(
        &self,
        playlist_id: i64,
        after: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<AccountEntry>> {
        let mut out = Vec::new();
        let mut cursor = after;
        let chunk = limit.max(1).saturating_mul(2).min(1_000);
        loop {
            let rows: Vec<(i64, Option<String>, String)> = {
                let conn = self.conn();
                let mut stmt = conn.prepare(
                    "SELECT position, entry_uid, json FROM playlist_tracks
                     WHERE playlist_id = ?1 AND position > ?2 ORDER BY position LIMIT ?3",
                )?;
                stmt.query_map(params![playlist_id, cursor, chunk as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<Result<_, _>>()?
            };
            let scanned = rows.len();
            for (position, uid, json) in rows {
                cursor = position;
                let (Some(uid), Ok(track)) = (uid, track_from_json(json)) else {
                    continue;
                };
                if let Some(entry) = self.account_entry_for(&track) {
                    out.push(AccountEntry {
                        position,
                        uid,
                        entry,
                    });
                    if out.len() >= limit {
                        return Ok(out);
                    }
                }
            }
            if scanned < chunk {
                return Ok(out);
            }
        }
    }

    /// Up to `limit` likes, newest first, with a sequence below `before` (`0` = from the start).
    pub fn lan_account_likes_before(
        &self,
        before: i64,
        limit: usize,
    ) -> anyhow::Result<Vec<AccountLike>> {
        let mut out = Vec::new();
        let mut cursor = if before <= 0 { i64::MAX } else { before };
        let chunk = limit.max(1).saturating_mul(2).min(1_000);
        loop {
            let rows: Vec<(i64, String)> = {
                let conn = self.conn();
                let mut stmt = conn.prepare(
                    "SELECT seq, json FROM liked WHERE seq < ?1 ORDER BY seq DESC LIMIT ?2",
                )?;
                stmt.query_map(params![cursor, chunk as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<Result<_, _>>()?
            };
            let scanned = rows.len();
            for (seq, json) in rows {
                cursor = seq;
                let Ok(track) = track_from_json(json) else {
                    continue;
                };
                if let Some(entry) = self.account_entry_for(&track) {
                    out.push(AccountLike { seq, entry });
                    if out.len() >= limit {
                        return Ok(out);
                    }
                }
            }
            if scanned < chunk {
                return Ok(out);
            }
        }
    }

    fn account_entry_for(&self, track: &flowy_plugin_api::Track) -> Option<LanEntry> {
        match track.provider.as_str() {
            LOCAL_PROVIDER => {
                if !is_uuid_like(&track.id) {
                    return None;
                }
                self.lan_published_track(&track.id)
                    .ok()
                    .flatten()
                    .map(|_| LanEntry::Local {
                        track_id: track.id.clone(),
                    })
            }
            crate::lan::LAN_PROVIDER => None,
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
}
