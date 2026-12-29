//! The account scope of the catalog (`GET /v1/catalog?scope=account`): the host's whole library
//! as a paired, edit-enabled phone sees it (every playlist, every like, entries with their
//! stable ids), paged with tolerant keyset cursors.
//!
//! A cursor names a position, never an offset, and never goes stale: a write between two pages
//! can at worst show a row twice or miss one that was added behind the cursor (the next refresh,
//! driven by the account revision, picks it up). The page function never answers
//! `stale_cursor`.

use flowy_store::{Store, is_uuid_like};

use crate::wire::{CatalogPage, CatalogRow};

/// Largest JSON a catalog page may reach (the receiver refuses more than 256 KiB).
pub(crate) const PAGE_BUDGET: usize = 240 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pos {
    /// Tracks of published folders after this id.
    Tracks(Option<String>),
    /// Playlists: `pid` is the last header sent (0 = none), `after` the last entry position sent
    /// of that list (-1 = none yet).
    Playlists { pid: i64, after: i64 },
    /// Likes below this sequence (0 = from the newest).
    Likes(i64),
}

pub(crate) fn encode(start_rev: i64, pos: &Pos) -> String {
    match pos {
        Pos::Tracks(after) => format!("v2.a.{start_rev}.t.{}", after.as_deref().unwrap_or("")),
        Pos::Playlists { pid, after } => format!("v2.a.{start_rev}.p.{pid}.{after}"),
        Pos::Likes(seq) => format!("v2.a.{start_rev}.l.{seq}"),
    }
}

pub(crate) fn parse(c: &str) -> Option<(i64, Pos)> {
    let mut it = c.split('.');
    (it.next()? == "v2").then_some(())?;
    (it.next()? == "a").then_some(())?;
    let rev: i64 = it.next()?.parse().ok()?;
    let kind = it.next()?;
    let pos = match kind {
        "t" => {
            let v = it.next().unwrap_or("");
            (v.is_empty() || is_uuid_like(v))
                .then(|| Pos::Tracks(Some(v.to_string()).filter(|v| !v.is_empty())))?
        }
        "p" => {
            let pid: i64 = it.next()?.parse().ok()?;
            let after: i64 = it.next()?.parse().ok()?;
            (pid >= 0 && after >= -1).then_some(Pos::Playlists { pid, after })?
        }
        "l" => {
            let seq: i64 = it.next()?.parse().ok()?;
            (seq >= 0).then_some(Pos::Likes(seq))?
        }
        _ => return None,
    };
    it.next().is_none().then_some((rev, pos))
}

#[derive(Debug, Clone, Default)]
pub(crate) struct AccountQuery {
    pub since: Option<i64>,
    pub gen_known: Option<String>,
    pub cursor: Option<String>,
    pub limit: usize,
    /// Incremental refresh: the `scan` token of the previous refresh.
    pub inc: Option<String>,
    /// The phone gets the likes by record sync: none are sent.
    pub no_likes: bool,
    /// The host's publish revision now (part of the `scan` token).
    pub pub_rev: i64,
    /// The host's clock, in seconds.
    pub now: i64,
}

/// `(scan_at, pub_rev)` of a `scan` token.
fn parse_scan(t: &str) -> Option<(i64, i64)> {
    let (a, b) = t.split_once('-')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

#[derive(Debug)]
pub(crate) enum AccountErr {
    BadCursor,
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for AccountErr {
    fn from(e: anyhow::Error) -> Self {
        AccountErr::Internal(e)
    }
}

fn cap(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn pos_u32(v: i64) -> u32 {
    u32::try_from(v.max(0)).unwrap_or(u32::MAX)
}

/// One page of the account catalog for the phone whose op sequence lives under `client_key`.
pub(crate) fn account_page(
    store: &Store,
    host_id: &str,
    client_key: &str,
    q: &AccountQuery,
    max_playlists: usize,
) -> Result<CatalogPage, AccountErr> {
    let first = q.cursor.is_none();
    // `applied_seq` is read before any row: a row can only be newer than the sequence it is
    // reported with, never older (the phone then keeps an op in its overlay one round longer,
    // never drops one early).
    let (seq, generation, applied) = store.lan_account_head(client_key)?;
    let (start_rev, pos) = match &q.cursor {
        None => (seq, Pos::Tracks(None)),
        Some(c) => parse(c).ok_or(AccountErr::BadCursor)?,
    };
    let (_, truncated) = store.lan_account_playlists_after(i64::MAX, 0, max_playlists)?;
    let mut page = CatalogPage {
        host_id: host_id.to_string(),
        revision: start_rev,
        unchanged: false,
        rows: Vec::new(),
        next: None,
        library_gen: Some(generation.clone()),
        device_applied_seq: Some(applied),
        truncated,
        scan: Some(format!("{}-{}", q.now.max(0), q.pub_rev.max(0))),
    };
    // Incremental: playlists untouched since the previous refresh (same generation, same
    // publish revision, so what is exported of them cannot have moved either) come as headers
    // only. Anything else is a full scan.
    let skip_before: Option<i64> = q
        .inc
        .as_deref()
        .and_then(parse_scan)
        .filter(|(_, rev)| *rev == q.pub_rev.max(0))
        .filter(|_| q.gen_known.as_deref() == Some(generation.as_str()))
        .map(|(at, _)| at);
    if first && q.since == Some(seq) && q.gen_known.as_deref() == Some(generation.as_str()) {
        page.unchanged = true;
        return Ok(page);
    }
    let limit = q.limit.max(1);
    let mut rows: Vec<(CatalogRow, String)> = Vec::new();
    // One row more than the limit is collected: that extra row says "there is more".
    let full = |rows: &Vec<(CatalogRow, String)>| rows.len() > limit;
    let room = |rows: &Vec<(CatalogRow, String)>| (limit + 1).saturating_sub(rows.len());

    let mut stage = Some(pos);
    while let Some(st) = stage.take() {
        if full(&rows) {
            break;
        }
        stage = match st {
            // Tracks of the published folders (the local files phones may stream).
            Pos::Tracks(after) => {
                for t in store.lan_published_tracks_page(after.as_deref(), room(&rows))? {
                    rows.push((
                        crate::server::track_row(&t),
                        encode(start_rev, &Pos::Tracks(Some(t.id.clone()))),
                    ));
                }
                (!full(&rows)).then_some(Pos::Playlists { pid: 0, after: -1 })
            }
            // Playlists, each header followed by its entries.
            Pos::Playlists { pid, after } => {
                let mut cur = pid;
                if pid > 0
                    && let Some(public) = store.lan_account_playlist_public(pid)?
                {
                    for e in store.lan_account_entries_after(pid, after, room(&rows))? {
                        rows.push((
                            CatalogRow::PlaylistEntry {
                                playlist: public.clone(),
                                pos: pos_u32(e.position),
                                entry: e.entry,
                                uid: Some(e.uid),
                            },
                            encode(
                                start_rev,
                                &Pos::Playlists {
                                    pid,
                                    after: e.position,
                                },
                            ),
                        ));
                    }
                }
                'lists: while !full(&rows) {
                    let (headers, _) = store.lan_account_playlists_after(
                        cur,
                        room(&rows).min(200),
                        max_playlists,
                    )?;
                    if headers.is_empty() {
                        break;
                    }
                    for h in headers {
                        if full(&rows) {
                            break 'lists;
                        }
                        cur = h.row_id;
                        rows.push((
                            CatalogRow::Playlist {
                                id: h.public_id.clone(),
                                name: cap(&h.name, 256),
                                count: h.count,
                                updated_at: Some(h.updated_at),
                            },
                            encode(
                                start_rev,
                                &Pos::Playlists {
                                    pid: h.row_id,
                                    after: -1,
                                },
                            ),
                        ));
                        let untouched = skip_before.is_some_and(|at| h.updated_at < at);
                        let entries = if untouched {
                            Vec::new()
                        } else {
                            store.lan_account_entries_after(h.row_id, -1, room(&rows))?
                        };
                        for e in entries {
                            rows.push((
                                CatalogRow::PlaylistEntry {
                                    playlist: h.public_id.clone(),
                                    pos: pos_u32(e.position),
                                    entry: e.entry,
                                    uid: Some(e.uid),
                                },
                                encode(
                                    start_rev,
                                    &Pos::Playlists {
                                        pid: h.row_id,
                                        after: e.position,
                                    },
                                ),
                            ));
                        }
                    }
                }
                (!full(&rows) && !q.no_likes).then_some(Pos::Likes(0))
            }
            // Likes, newest first.
            Pos::Likes(before) => {
                for l in store.lan_account_likes_before(before, room(&rows))? {
                    rows.push((
                        CatalogRow::Like {
                            pos: pos_u32(l.seq),
                            entry: l.entry,
                        },
                        encode(start_rev, &Pos::Likes(l.seq)),
                    ));
                }
                None
            }
        };
    }

    // A page never exceeds the byte budget; cut it and point the cursor at the last row kept.
    let more = full(&rows);
    if more {
        rows.truncate(limit);
    }
    let mut used = 512usize;
    let mut keep = rows.len();
    for (i, (r, _)) in rows.iter().enumerate() {
        used += serde_json::to_vec(r).map(|v| v.len() + 1).unwrap_or(0);
        if used > PAGE_BUDGET && i > 0 {
            keep = i;
            break;
        }
    }
    let trimmed = keep < rows.len();
    rows.truncate(keep);
    page.next = (more || trimmed)
        .then(|| rows.last().map(|(_, c)| c.clone()))
        .flatten();
    page.rows = rows.into_iter().map(|(r, _)| r).collect();
    Ok(page)
}

/// The unit tests of the cursor codec live here; the page behaviour is covered by `T7`.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_round_trip_and_reject_junk() {
        for (rev, pos) in [
            (3, Pos::Tracks(None)),
            (
                3,
                Pos::Tracks(Some("11111111-1111-4111-8111-111111111111".into())),
            ),
            (9, Pos::Playlists { pid: 4, after: -1 }),
            (9, Pos::Playlists { pid: 4, after: 17 }),
            (1, Pos::Likes(0)),
            (1, Pos::Likes(55)),
        ] {
            assert_eq!(parse(&encode(rev, &pos)), Some((rev, pos)));
        }
        for bad in [
            "",
            "v1.1.t.",
            "v2.b.1.t.",
            "v2.a.x.t.",
            "v2.a.1.p.1",
            "v2.a.1.l.-3",
            "v2.a.1.t.zz",
            "v2.a.1.l.1.2",
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }
}
