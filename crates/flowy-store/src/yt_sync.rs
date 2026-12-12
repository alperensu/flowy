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

/// Suffix for a new playlist whose name is already taken by an unrelated local playlist.
const CONFLICT_SUFFIX: &str = "YouTube";

/// Outcome of [`Store::merge_likes`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LikeMerge {
    pub added: usize,
    pub existing: usize,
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
    /// counts once.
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
                if liked.is_some() {
                    result.existing += 1;
                } else {
                    fresh.push(t);
                }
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

    /// Puts a YouTube playlist into the local library.
    ///
    /// * Mapped before (same `yt_id`): the local playlist is reused and only tracks it
    ///   does not hold yet are appended.
    /// * Otherwise a new playlist is created with `name`; when an unrelated playlist
    ///   already has that name (case-insensitive) it is called `name (YouTube)`,
    ///   then `name (YouTube 2)` and so on. `max_chars` bounds the final name.
    pub fn merge_yt_playlist(
        &self,
        yt_id: &str,
        name: &str,
        max_chars: usize,
        tracks: &[Track],
    ) -> anyhow::Result<PlaylistMerge> {
        let mut seen = HashSet::new();
        let tracks: Vec<Track> = tracks
            .iter()
            .filter(|t| seen.insert((t.provider.clone(), t.id.clone())))
            .cloned()
            .collect();
        if let Some(id) = self.yt_playlist_link(yt_id)? {
            let have = self.playlist_keys(id)?;
            let fresh: Vec<Track> = tracks
                .iter()
                .filter(|t| !have.contains(&(t.provider.clone(), t.id.clone())))
                .cloned()
                .collect();
            if !fresh.is_empty() {
                self.add_to_playlist(id, &fresh)?;
            }
            let name = self
                .playlists()?
                .into_iter()
                .find(|p| p.id == id)
                .map(|p| p.name)
                .unwrap_or_default();
            return Ok(PlaylistMerge {
                playlist_id: id,
                name,
                created: false,
                added: fresh.len(),
                existing: tracks.len() - fresh.len(),
            });
        }
        let taken: HashSet<String> = self
            .playlists()?
            .into_iter()
            .map(|p| p.name.to_lowercase())
            .collect();
        let name = free_name(name, &taken, max_chars);
        let id = self.create_playlist(&name, None)?;
        let filled = if tracks.is_empty() {
            Ok(())
        } else {
            self.add_to_playlist(id, &tracks)
        };
        let linked = filled.and_then(|()| {
            self.conn()
                .execute(
                    "INSERT INTO yt_playlist_map (yt_id, playlist_id) VALUES (?1, ?2)
                     ON CONFLICT(yt_id) DO UPDATE SET playlist_id = excluded.playlist_id",
                    params![yt_id, id],
                )
                .map(|_| ())
                .map_err(Into::into)
        });
        if let Err(e) = linked {
            let _ = self.delete_playlist(id);
            return Err(e);
        }
        Ok(PlaylistMerge {
            playlist_id: id,
            name,
            created: true,
            added: tracks.len(),
            existing: 0,
        })
    }

    fn playlist_keys(&self, id: i64) -> anyhow::Result<HashSet<(String, String)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT provider, id FROM playlist_tracks WHERE playlist_id = ?1")?;
        let rows = stmt.query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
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
                existing: 1
            }
        );
        // Newest first: YouTube's a, c stay in that order above the older local like b.
        assert_eq!(ids(st.liked().unwrap()), ["a", "c", "b"]);
        let again = st.merge_likes(&[track("a"), track("c")]).unwrap();
        assert_eq!(
            again,
            LikeMerge {
                added: 0,
                existing: 2
            }
        );
        assert_eq!(st.liked().unwrap().len(), 3);
    }

    #[test]
    fn playlist_name_conflict_gets_youtube_suffix() {
        let st = Store::open_in_memory().unwrap();
        st.create_playlist("Yol", None).unwrap();
        let a = st
            .merge_yt_playlist("PL1", "yol", 300, &[track("1")])
            .unwrap();
        assert!(a.created);
        assert_eq!(a.name, "yol (YouTube)");
        let b = st.merge_yt_playlist("PL2", "Yol", 300, &[]).unwrap();
        assert_eq!(b.name, "Yol (YouTube 2)");
        let c = st.merge_yt_playlist("PL3", "Yeni", 300, &[]).unwrap();
        assert_eq!(c.name, "Yeni");
    }

    #[test]
    fn same_youtube_id_reuses_playlist_and_adds_only_new_tracks() {
        let st = Store::open_in_memory().unwrap();
        let first = st
            .merge_yt_playlist("PL1", "Konser", 300, &[track("1"), track("2")])
            .unwrap();
        assert!(first.created);
        assert_eq!((first.added, first.existing), (2, 0));
        // The user renamed it locally: the mapping still finds it.
        st.rename_playlist(first.playlist_id, "Benim adım").unwrap();
        let second = st
            .merge_yt_playlist("PL1", "Konser", 300, &[track("2"), track("3")])
            .unwrap();
        assert!(!second.created);
        assert_eq!(second.playlist_id, first.playlist_id);
        assert_eq!(second.name, "Benim adım");
        assert_eq!((second.added, second.existing), (1, 1));
        let third = st
            .merge_yt_playlist("PL1", "Konser", 300, &[track("1"), track("3")])
            .unwrap();
        assert_eq!((third.added, third.existing), (0, 2));
        assert_eq!(
            ids(st.playlist_tracks(first.playlist_id).unwrap()),
            ["1", "2", "3"]
        );
        assert_eq!(st.playlists().unwrap().len(), 1);
    }

    #[test]
    fn deleted_local_playlist_loses_its_mapping() {
        let st = Store::open_in_memory().unwrap();
        let first = st
            .merge_yt_playlist("PL1", "Konser", 300, &[track("1")])
            .unwrap();
        st.delete_playlist(first.playlist_id).unwrap();
        assert_eq!(st.yt_playlist_link("PL1").unwrap(), None);
        let again = st
            .merge_yt_playlist("PL1", "Konser", 300, &[track("1")])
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
}
