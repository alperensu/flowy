//! YouTube profile transfer: merging liked tracks and playlists without duplicates.
//!
//! Re-running a transfer only adds what is new: liked tracks are skipped when already
//! liked, and a playlist that was created from a YouTube playlist id is reused (the
//! mapping lives in `yt_playlist_map`). Nothing here talks to the network or stores
//! credentials; only YouTube playlist ids and tracks are kept.

use std::collections::HashSet;

use flowy_plugin_api::Track;
use rusqlite::{OptionalExtension, params};

use crate::Store;
use crate::library::{add_to_playlist_in, create_playlist_in};

/// Suffix for a new playlist whose name is already taken by an unrelated local playlist.
const CONFLICT_SUFFIX: &str = "YouTube";

/// Outcome of [`Store::merge_likes`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LikeMerge {
    pub added: usize,
    pub existing: usize,
    /// Handled by an earlier transfer but unliked locally since: left out.
    pub removed_locally: usize,
}

/// Outcome of [`Store::merge_yt_playlist`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistMerge {
    pub playlist_id: i64,
    pub name: String,
    /// True when a new local playlist was made, false when the mapped one was reused.
    pub created: bool,
    pub added: usize,
    pub existing: usize,
}

impl Store {
    /// Merges tracks into the local likes. `tracks` is in YouTube order (newest like
    /// first); new ones are inserted oldest first so the local list keeps that order.
    /// Tracks that are already liked keep their place. A track repeated in `tracks`
    /// counts once. Every handled track is remembered in `yt_imported_likes`; a remembered
    /// track that is no longer liked was unliked by the user and is not added again.
    pub fn merge_likes(&self, tracks: &[Track]) -> anyhow::Result<LikeMerge> {
        let now = self.now();
        let mut result = LikeMerge::default();
        {
            let mut conn = self.conn();
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut seen = HashSet::new();
            let mut fresh = Vec::new();
            for t in tracks {
                if !seen.insert((t.provider.as_str(), t.id.as_str())) {
                    continue;
                }
                let liked: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM liked WHERE provider = ?1 AND id = ?2",
                        params![t.provider, t.id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let handled: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM yt_imported_likes WHERE provider = ?1 AND id = ?2",
                        params![t.provider, t.id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if liked.is_some() {
                    result.existing += 1;
                } else if handled.is_some() {
                    result.removed_locally += 1;
                    continue;
                } else {
                    fresh.push(t);
                }
                tx.execute(
                    "INSERT OR IGNORE INTO yt_imported_likes (provider, id) VALUES (?1, ?2)",
                    params![t.provider, t.id],
                )?;
            }
            for t in fresh.iter().rev() {
                tx.execute(
                    "INSERT INTO liked (provider, id, json, liked_at) VALUES (?1, ?2, ?3, ?4)",
                    params![t.provider, t.id, serde_json::to_string(t)?, now],
                )?;
                result.added += 1;
            }
            tx.commit()?;
        }
        if result.added > 0 {
            self.invalidate_taste();
        }
        Ok(result)
    }

    /// Local playlist that was created from this YouTube playlist id, if it still exists.
    pub fn yt_playlist_link(&self, yt_id: &str) -> anyhow::Result<Option<i64>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT playlist_id FROM yt_playlist_map WHERE yt_id = ?1",
                params![yt_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// YouTube playlist id a local playlist was created from (a profile transfer or a list
    /// import), if any.
    pub fn yt_id_of_playlist(&self, playlist_id: i64) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT yt_id FROM yt_playlist_map WHERE playlist_id = ?1 LIMIT 1",
                params![playlist_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// YouTube playlist ids that an unfinished transfer completed within the last
    /// `max_age_secs` and whose local playlist still exists; the next run skips them.
    pub fn yt_import_done(&self, max_age_secs: i64) -> anyhow::Result<HashSet<String>> {
        let since = self.now().saturating_sub(max_age_secs);
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT yt_id FROM yt_import_done WHERE done_at >= ?1
             AND yt_id IN (SELECT yt_id FROM yt_playlist_map)",
        )?;
        let rows = stmt.query_map(params![since], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Forgets the unfinished-transfer progress (the transfer ended cleanly).
    pub fn yt_import_clear_done(&self) -> anyhow::Result<()> {
        self.conn().execute("DELETE FROM yt_import_done", [])?;
        Ok(())
    }

    /// Puts a YouTube playlist into the local library in one transaction: a crash leaves
    /// either everything (playlist, tracks, mapping) or nothing.
    ///
    /// * Mapped before (same `yt_id`): the local playlist is reused and only tracks it
    ///   does not hold yet are appended.
    /// * An unmapped local playlist with the same name whose tracks all come from this
    ///   YouTube playlist (an earlier single-list import) is adopted the same way.
    /// * Otherwise a new playlist is created with `name`; when an unrelated playlist
    ///   already has that name (case-insensitive) it is called `name (YouTube)`,
    ///   then `name (YouTube 2)` and so on. `max_chars` bounds the final name.
    ///
    /// `complete` marks the playlist as fully read; it is then recorded as done for the
    /// current (possibly unfinished) transfer, in the same transaction.
    pub fn merge_yt_playlist(
        &self,
        yt_id: &str,
        name: &str,
        max_chars: usize,
        tracks: &[Track],
        complete: bool,
    ) -> anyhow::Result<PlaylistMerge> {
        let now = self.now();
        let mut seen = HashSet::new();
        let tracks: Vec<Track> = tracks
            .iter()
            .filter(|t| seen.insert((t.provider.clone(), t.id.clone())))
            .cloned()
            .collect();
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let linked: Option<i64> = tx
            .query_row(
                "SELECT playlist_id FROM yt_playlist_map WHERE yt_id = ?1",
                params![yt_id],
                |r| r.get(0),
            )
            .optional()?;
        let target = match linked {
            Some(id) => Some(id),
            None => adoptable_playlist(&tx, name, max_chars, &tracks)?,
        };
        let merge = if let Some(id) = target {
            let mut have = playlist_keys(&tx, id)?;
            // Tracks the user deleted from this local copy stay deleted.
            {
                let mut stmt = tx.prepare(
                    "SELECT provider, video_id FROM yt_playlist_removed WHERE playlist_id = ?1",
                )?;
                let rows = stmt.query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?;
                for row in rows {
                    have.insert(row?);
                }
            }
            let fresh: Vec<Track> = tracks
                .iter()
                .filter(|t| !have.contains(&(t.provider.clone(), t.id.clone())))
                .cloned()
                .collect();
            if !fresh.is_empty() {
                add_to_playlist_in(&tx, id, &fresh, now)?;
            }
            if linked.is_none() {
                map_playlist(&tx, yt_id, id)?;
            }
            let name: String = tx
                .query_row(
                    "SELECT name FROM playlists WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_default();
            PlaylistMerge {
                playlist_id: id,
                name,
                created: false,
                added: fresh.len(),
                existing: tracks.len() - fresh.len(),
            }
        } else {
            let taken: HashSet<String> = {
                let mut stmt = tx.prepare("SELECT name FROM playlists")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                rows.map(|n| n.map(|n| n.to_lowercase()))
                    .collect::<Result<_, _>>()?
            };
            let name = free_name(name, &taken, max_chars);
            let id = create_playlist_in(&tx, &name, None, now)?;
            if !tracks.is_empty() {
                add_to_playlist_in(&tx, id, &tracks, now)?;
            }
            map_playlist(&tx, yt_id, id)?;
            PlaylistMerge {
                playlist_id: id,
                name,
                created: true,
                added: tracks.len(),
                existing: 0,
            }
        };
        if complete {
            tx.execute(
                "INSERT INTO yt_import_done (yt_id, done_at) VALUES (?1, ?2)
                 ON CONFLICT(yt_id) DO UPDATE SET done_at = excluded.done_at",
                params![yt_id, now],
            )?;
        }
        // A playlist that lost its link keeps no memory of deleted tracks.
        tx.execute(
            "DELETE FROM yt_playlist_removed
             WHERE playlist_id NOT IN (SELECT playlist_id FROM yt_playlist_map)",
            [],
        )?;
        tx.commit()?;
        Ok(merge)
    }
}

fn map_playlist(tx: &rusqlite::Transaction<'_>, yt_id: &str, id: i64) -> anyhow::Result<()> {
    tx.execute(
        "INSERT INTO yt_playlist_map (yt_id, playlist_id) VALUES (?1, ?2)
         ON CONFLICT(yt_id) DO UPDATE SET playlist_id = excluded.playlist_id",
        params![yt_id, id],
    )?;
    Ok(())
}

/// An unmapped, non-empty local playlist called `name` whose every track is among
/// `tracks`: what an earlier single-list import left behind.
fn adoptable_playlist(
    tx: &rusqlite::Transaction<'_>,
    name: &str,
    max_chars: usize,
    tracks: &[Track],
) -> anyhow::Result<Option<i64>> {
    let wanted = free_name(name, &HashSet::new(), max_chars).to_lowercase();
    let candidates: Vec<i64> = {
        let mut stmt = tx.prepare(
            "SELECT id, name FROM playlists
             WHERE id NOT IN (SELECT playlist_id FROM yt_playlist_map) ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (id, n) = row?;
            if n.to_lowercase() == wanted {
                out.push(id);
            }
        }
        out
    };
    let incoming: HashSet<(&str, &str)> = tracks
        .iter()
        .map(|t| (t.provider.as_str(), t.id.as_str()))
        .collect();
    for id in candidates {
        let have = playlist_keys(tx, id)?;
        if !have.is_empty()
            && have
                .iter()
                .all(|(p, i)| incoming.contains(&(p.as_str(), i.as_str())))
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn playlist_keys(
    conn: &rusqlite::Connection,
    id: i64,
) -> anyhow::Result<HashSet<(String, String)>> {
    let mut stmt =
        conn.prepare("SELECT provider, id FROM playlist_tracks WHERE playlist_id = ?1")?;
    let rows = stmt.query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// `name` when free, else `name (YouTube)`, `name (YouTube 2)`, ... within `max_chars`.
fn free_name(name: &str, taken: &HashSet<String>, max_chars: usize) -> String {
    let fit = |suffix: &str| {
        let room = max_chars.saturating_sub(suffix.chars().count());
        let prefix: String = name.chars().take(room).collect();
        format!("{}{suffix}", prefix.trim_end())
    };
    let base = fit("");
    if !taken.contains(&base.to_lowercase()) {
        return base;
    }
    let mut n = 1u32;
    loop {
        let suffix = if n == 1 {
            format!(" ({CONFLICT_SUFFIX})")
        } else {
            format!(" ({CONFLICT_SUFFIX} {n})")
        };
        let candidate = fit(&suffix);
        if !taken.contains(&candidate.to_lowercase()) {
            return candidate;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("Şarkı {id}"),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn ids(tracks: Vec<Track>) -> Vec<String> {
        tracks.into_iter().map(|t| t.id).collect()
    }

    #[test]
    fn likes_merge_skips_liked_and_keeps_youtube_order() {
        let st = Store::open_in_memory().unwrap();
        st.like(&track("b")).unwrap();
        let r = st
            .merge_likes(&[track("a"), track("b"), track("c"), track("a")])
            .unwrap();
        assert_eq!(
            r,
            LikeMerge {
                added: 2,
                existing: 1,
                removed_locally: 0
            }
        );
        // Newest first: YouTube's a, c stay in that order above the older local like b.
        assert_eq!(ids(st.liked().unwrap()), ["a", "c", "b"]);
        let again = st.merge_likes(&[track("a"), track("c")]).unwrap();
        assert_eq!(
            again,
            LikeMerge {
                added: 0,
                existing: 2,
                removed_locally: 0
            }
        );
        assert_eq!(st.liked().unwrap().len(), 3);
    }

    #[test]
    fn playlist_name_conflict_gets_youtube_suffix() {
        let st = Store::open_in_memory().unwrap();
        st.create_playlist("Yol", None).unwrap();
        let a = st
            .merge_yt_playlist("PL1", "yol", 300, &[track("1")], true)
            .unwrap();
        assert!(a.created);
        assert_eq!(a.name, "yol (YouTube)");
        let b = st.merge_yt_playlist("PL2", "Yol", 300, &[], true).unwrap();
        assert_eq!(b.name, "Yol (YouTube 2)");
        let c = st.merge_yt_playlist("PL3", "Yeni", 300, &[], true).unwrap();
        assert_eq!(c.name, "Yeni");
    }

    #[test]
    fn same_youtube_id_reuses_playlist_and_adds_only_new_tracks() {
        let st = Store::open_in_memory().unwrap();
        let first = st
            .merge_yt_playlist("PL1", "Konser", 300, &[track("1"), track("2")], true)
            .unwrap();
        assert!(first.created);
        assert_eq!((first.added, first.existing), (2, 0));
        // The user renamed it locally: the mapping still finds it.
        st.rename_playlist(first.playlist_id, "Benim adım").unwrap();
        let second = st
            .merge_yt_playlist("PL1", "Konser", 300, &[track("2"), track("3")], true)
            .unwrap();
        assert!(!second.created);
        assert_eq!(second.playlist_id, first.playlist_id);
        assert_eq!(second.name, "Benim adım");
        assert_eq!((second.added, second.existing), (1, 1));
        let third = st
            .merge_yt_playlist("PL1", "Konser", 300, &[track("1"), track("3")], true)
            .unwrap();
        assert_eq!((third.added, third.existing), (0, 2));
        assert_eq!(
            ids(st.playlist_tracks(first.playlist_id).unwrap()),
            ["1", "2", "3"]
        );
        assert_eq!(st.playlists().unwrap().len(), 1);
    }

    #[test]
    fn playlist_knows_the_youtube_list_it_came_from() {
        let st = Store::open_in_memory().unwrap();
        let from_yt = st
            .merge_yt_playlist("PL1", "Konser", 300, &[track("1")], true)
            .unwrap();
        let own = st.create_playlist("Kendi listem", None).unwrap();
        assert_eq!(
            st.yt_id_of_playlist(from_yt.playlist_id)
                .unwrap()
                .as_deref(),
            Some("PL1")
        );
        assert_eq!(st.yt_id_of_playlist(own).unwrap(), None);
    }

    #[test]
    fn deleted_local_playlist_loses_its_mapping() {
        let st = Store::open_in_memory().unwrap();
        let first = st
            .merge_yt_playlist("PL1", "Konser", 300, &[track("1")], true)
            .unwrap();
        st.delete_playlist(first.playlist_id).unwrap();
        assert_eq!(st.yt_playlist_link("PL1").unwrap(), None);
        let again = st
            .merge_yt_playlist("PL1", "Konser", 300, &[track("1")], true)
            .unwrap();
        assert!(again.created);
        assert_eq!(again.name, "Konser");
    }

    #[test]
    fn long_names_keep_suffix_inside_limit() {
        let taken = HashSet::from(["ş".repeat(10)]);
        let name = free_name(&"ş".repeat(10), &taken, 10);
        assert_eq!(name.chars().count(), 10);
        assert!(name.ends_with(" (YouTube)"), "{name}");
    }

    #[test]
    fn unliked_imported_like_is_not_added_again() {
        let st = Store::open_in_memory().unwrap();
        st.merge_likes(&[track("a"), track("b")]).unwrap();
        st.unlike("ytmusic", "a").unwrap();
        let again = st
            .merge_likes(&[track("a"), track("b"), track("c")])
            .unwrap();
        assert_eq!(
            again,
            LikeMerge {
                added: 1,
                existing: 1,
                removed_locally: 1
            }
        );
        assert_eq!(ids(st.liked().unwrap()), ["c", "b"]);
    }

    #[test]
    fn reimport_does_not_restore_tracks_deleted_locally() {
        let st = Store::open_in_memory().unwrap();
        let yt = [track("1"), track("2"), track("3")];
        let m = st
            .merge_yt_playlist("PL1", "Konser", 300, &yt, true)
            .unwrap();
        let id = m.playlist_id;
        // Delete "2" through each removal path ("1" by index, "3" by stable position).
        st.remove_from_playlist(id, 1).unwrap();
        let entries = st.playlist_entries(id).unwrap();
        let gone = entries.iter().find(|e| e.track.id == "3").unwrap().position;
        st.remove_playlist_entries(id, &[gone], None).unwrap();
        let again = st
            .merge_yt_playlist("PL1", "Konser", 300, &yt, true)
            .unwrap();
        assert_eq!(again.added, 0);
        assert_eq!(ids(st.playlist_tracks(id).unwrap()), ["1"]);
        // A brand-new track still arrives.
        let more = [track("1"), track("4")];
        let third = st
            .merge_yt_playlist("PL1", "Konser", 300, &more, true)
            .unwrap();
        assert_eq!(third.added, 1);
        // Adding "2" back by hand clears the memory; a later removal is remembered afresh.
        st.add_to_playlist(id, &[track("2")]).unwrap();
        let n = |st: &Store| -> i64 {
            st.conn()
                .query_row("SELECT COUNT(*) FROM yt_playlist_removed", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(n(&st), 1, "only \"3\" stays remembered");
        // Undo of a removal also clears it.
        let e = st.remove_playlist_entries(id, &[0], None).unwrap();
        assert_eq!(n(&st), 2);
        st.restore_playlist_entries(id, &e).unwrap();
        assert_eq!(n(&st), 1);
        // Re-adding "3" by hand: the next transfer treats it as present.
        st.add_to_playlist(id, &[track("3")]).unwrap();
        assert_eq!(n(&st), 0);
    }

    #[test]
    fn unlinked_playlist_forgets_removed_tracks() {
        let st = Store::open_in_memory().unwrap();
        let a = st
            .merge_yt_playlist("PL1", "A", 300, &[track("1"), track("2")], true)
            .unwrap()
            .playlist_id;
        st.remove_from_playlist(a, 0).unwrap();
        let count = |st: &Store| -> i64 {
            st.conn()
                .query_row("SELECT COUNT(*) FROM yt_playlist_removed", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(count(&st), 1);
        // PL1 is re-linked to another local playlist: the old link is gone.
        let b = st.create_playlist("B", None).unwrap();
        let tx_conn = st.conn();
        tx_conn
            .execute("UPDATE yt_playlist_map SET playlist_id = ?1", [b])
            .unwrap();
        drop(tx_conn);
        st.merge_yt_playlist("PL1", "B", 300, &[track("3")], true)
            .unwrap();
        assert_eq!(count(&st), 0);
    }

    #[test]
    fn local_playlist_removals_are_not_recorded() {
        let st = Store::open_in_memory().unwrap();
        let id = st.create_playlist("Yerel", None).unwrap();
        st.add_to_playlist(id, &[track("1")]).unwrap();
        st.remove_from_playlist(id, 0).unwrap();
        let n: i64 = st
            .conn()
            .query_row("SELECT COUNT(*) FROM yt_playlist_removed", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn playlist_merge_is_atomic() {
        let st = Store::open_in_memory().unwrap();
        // The last statement of the merge fails: the playlist, its tracks and the mapping
        // made before it must all be rolled back.
        st.conn().execute("DROP TABLE yt_import_done", []).unwrap();
        assert!(
            st.merge_yt_playlist("PL1", "Konser", 300, &[track("1")], true)
                .is_err()
        );
        assert!(st.playlists().unwrap().is_empty());
        assert_eq!(st.yt_playlist_link("PL1").unwrap(), None);
    }

    #[test]
    fn earlier_single_list_import_is_adopted_not_duplicated() {
        let st = Store::open_in_memory().unwrap();
        let old = st.create_playlist("Konser", None).unwrap();
        st.add_to_playlist(old, &[track("1")]).unwrap();
        // An unrelated playlist with a track YouTube does not have is left alone.
        let other = st.create_playlist("Yol", None).unwrap();
        st.add_to_playlist(other, &[track("zzz")]).unwrap();
        let m = st
            .merge_yt_playlist("PL1", "konser", 300, &[track("1"), track("2")], true)
            .unwrap();
        assert!(!m.created);
        assert_eq!(m.playlist_id, old);
        assert_eq!((m.added, m.existing), (1, 1));
        let y = st
            .merge_yt_playlist("PL2", "Yol", 300, &[track("1")], true)
            .unwrap();
        assert!(y.created);
        assert_eq!(y.name, "Yol (YouTube)");
        assert_eq!(st.playlists().unwrap().len(), 3);
    }

    #[test]
    fn done_playlists_are_remembered_until_cleared_or_stale() {
        let st = Store::open_in_memory().unwrap();
        st.merge_yt_playlist("PL1", "A", 300, &[track("1")], true)
            .unwrap();
        st.merge_yt_playlist("PL2", "B", 300, &[track("2")], false)
            .unwrap();
        let done = st.yt_import_done(3600).unwrap();
        assert!(done.contains("PL1") && !done.contains("PL2"));
        st.yt_import_clear_done().unwrap();
        assert!(st.yt_import_done(3600).unwrap().is_empty());
    }
}
