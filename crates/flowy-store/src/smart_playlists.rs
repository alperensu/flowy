//! Read-only playlists derived from local listening history.

use flowy_plugin_api::{AlbumRef, ArtistRef, Track};
use rusqlite::{Row, params};

use crate::Store;
use crate::library::track_from_json;
use crate::listening::artists_from_json;

const DAY_MS: i64 = 86_400_000;

fn track_from_history_row(row: &Row<'_>) -> rusqlite::Result<Track> {
    let track_json: Option<String> = row.get(7)?;
    if let Some(json) = track_json
        && let Ok(track) = track_from_json(json)
    {
        return Ok(track);
    }

    let album_id: Option<String> = row.get(4)?;
    let album_name: Option<String> = row.get(5)?;
    Ok(Track {
        provider: row.get(0)?,
        id: row.get(1)?,
        title: row.get(2)?,
        artists: artists_from_json(&row.get::<_, String>(3)?)
            .into_iter()
            .map(|artist| ArtistRef {
                id: artist.id,
                name: artist.name,
            })
            .collect(),
        album: (album_id.is_some() || album_name.is_some()).then(|| AlbumRef {
            id: album_id.unwrap_or_default(),
            name: album_name.unwrap_or_default(),
        }),
        duration_ms: row
            .get::<_, Option<i64>>(6)?
            .map(|duration| duration.max(0) as u64),
        thumbnails: Vec::new(),
        explicit: false,
        view_count: None,
    })
}

impl Store {
    /// Most-played tracks in the last 30 days, ordered by counted listens.
    pub fn recent_favorites(&self) -> anyhow::Result<Vec<Track>> {
        let now_ms = self.now().saturating_add(1).saturating_mul(1000) - 1;
        let since = now_ms.saturating_sub(30 * DAY_MS);
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "WITH ranked AS (
                 SELECT provider, track_id, COUNT(*) AS play_count, MAX(started_at) AS latest
                 FROM listen_events
                 WHERE counted = 1 AND started_at >= ?1 AND started_at <= ?2
                 GROUP BY provider, track_id
                 ORDER BY play_count DESC, latest DESC, provider, track_id
                 LIMIT 50
             )
             SELECT e.provider, e.track_id, e.title, e.artists_json, e.album_id,
                    e.album_name, e.duration_ms,
                    (SELECT json FROM plays p
                     WHERE p.provider = e.provider AND p.id = e.track_id
                     ORDER BY p.at DESC, p.seq DESC LIMIT 1)
             FROM ranked r
             JOIN listen_events e ON e.id = (
                 SELECT x.id FROM listen_events x
                 WHERE x.provider = r.provider AND x.track_id = r.track_id
                 ORDER BY x.started_at DESC, x.id DESC LIMIT 1
             )
             ORDER BY r.play_count DESC, r.latest DESC, r.provider, r.track_id
             ",
        )?;
        let rows = stmt.query_map(params![since, now_ms], track_from_history_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Liked tracks not listened to in the last 90 days, newest likes first.
    pub fn forgotten_likes(&self) -> anyhow::Result<Vec<Track>> {
        let now_ms = self.now().saturating_add(1).saturating_mul(1000) - 1;
        let since = now_ms.saturating_sub(90 * DAY_MS);
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT json FROM liked l
             WHERE NOT EXISTS (
                 SELECT 1 FROM listen_events e
                 WHERE e.provider = l.provider AND e.track_id = l.id
                   AND e.started_at >= ?1 AND e.started_at <= ?2
             )
             ORDER BY l.liked_at DESC, l.seq DESC
             LIMIT 100",
        )?;
        let rows = stmt.query_map(params![since, now_ms], |row| track_from_json(row.get(0)?))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Tracks whose first recorded listen was in the last 14 days, newest discoveries first.
    pub fn new_discoveries(&self) -> anyhow::Result<Vec<Track>> {
        let now_ms = self.now().saturating_add(1).saturating_mul(1000) - 1;
        let since = now_ms.saturating_sub(14 * DAY_MS);
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "WITH first_plays AS (
                 SELECT provider, track_id, MIN(started_at) AS first_played
                 FROM listen_events
                 GROUP BY provider, track_id
                 HAVING MIN(started_at) >= ?1 AND MIN(started_at) <= ?2
                 ORDER BY first_played DESC, provider, track_id
                 LIMIT 50
             )
             SELECT e.provider, e.track_id, e.title, e.artists_json, e.album_id,
                    e.album_name, e.duration_ms,
                    (SELECT json FROM plays p
                     WHERE p.provider = e.provider AND p.id = e.track_id
                     ORDER BY p.at DESC, p.seq DESC LIMIT 1)
             FROM first_plays f
             JOIN listen_events e ON e.id = (
                 SELECT x.id FROM listen_events x
                 WHERE x.provider = f.provider AND x.track_id = f.track_id
                 ORDER BY x.started_at DESC, x.id DESC LIMIT 1
             )
             ORDER BY f.first_played DESC, f.provider, f.track_id
             ",
        )?;
        let rows = stmt.query_map(params![since, now_ms], track_from_history_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use flowy_plugin_api::Track;

    use super::*;
    use crate::{EndedReason, ListenEvent};

    const NOW: i64 = 2_000_000_000;

    fn store() -> Store {
        Store::open_in_memory()
            .unwrap()
            .with_clock(Arc::new(|| NOW))
    }

    fn track(id: &str) -> Track {
        Track {
            provider: "test".into(),
            id: id.into(),
            title: format!("Track {id}"),
            artists: Vec::new(),
            album: None,
            duration_ms: Some(180_000),
            thumbnails: Vec::new(),
            explicit: false,
            view_count: None,
        }
    }

    fn listen(store: &Store, id: &str, days_ago: i64, listened_ms: u64) {
        let event = ListenEvent::from_track(
            &track(id),
            listened_ms,
            (NOW - days_ago * 86_400) * 1000,
            EndedReason::Stopped,
            0,
        );
        assert!(store.record_listen(event).unwrap());
    }

    fn ids(tracks: Vec<Track>) -> Vec<String> {
        tracks.into_iter().map(|track| track.id).collect()
    }

    #[test]
    fn recent_favorites_count_recent_counted_listens_and_exclude_old_ones() {
        let store = store();
        listen(&store, "top", 2, 30_000);
        listen(&store, "top", 1, 30_000);
        listen(&store, "next", 3, 30_000);
        listen(&store, "old", 31, 30_000);
        listen(&store, "short", 1, 5_000);

        assert_eq!(ids(store.recent_favorites().unwrap()), ["top", "next"]);
    }

    #[test]
    fn forgotten_likes_include_never_played_and_stale_likes_in_like_order() {
        let store = store();
        store.like(&track("old-like")).unwrap();
        listen(&store, "old-like", 100, 30_000);
        store.like(&track("never-played")).unwrap();
        store.like(&track("recent-like")).unwrap();
        listen(&store, "recent-like", 20, 30_000);

        assert_eq!(
            ids(store.forgotten_likes().unwrap()),
            ["never-played", "old-like"]
        );
    }

    #[test]
    fn new_discoveries_use_first_play_date_and_return_newest_first() {
        let store = store();
        listen(&store, "older-new", 8, 5_000);
        listen(&store, "newer-new", 2, 5_000);
        listen(&store, "older-new", 1, 5_000);
        listen(&store, "old-first", 15, 30_000);
        listen(&store, "old-first", 1, 30_000);

        assert_eq!(
            ids(store.new_discoveries().unwrap()),
            ["newer-new", "older-new"]
        );
    }

    #[test]
    fn malformed_play_json_falls_back_to_listen_event_metadata() {
        let store = store();
        listen(&store, "bad-json", 1, 30_000);
        store
            .conn()
            .execute(
                "INSERT INTO plays (provider, id, json, at) VALUES ('test', 'bad-json', '{', ?1)",
                [NOW * 1000],
            )
            .unwrap();

        let tracks = store.recent_favorites().unwrap();
        assert_eq!(ids(tracks.clone()), ["bad-json"]);
        assert_eq!(tracks[0].title, "Track bad-json");
    }

    #[test]
    fn listens_in_the_current_second_are_included_in_smart_playlists() {
        let store = store();
        let event = ListenEvent::from_track(
            &track("current-second"),
            30_000,
            NOW * 1000 + 500,
            EndedReason::Stopped,
            0,
        );
        assert!(store.record_listen(event).unwrap());
        store.like(&track("current-second")).unwrap();

        assert_eq!(ids(store.recent_favorites().unwrap()), ["current-second"]);
        assert_eq!(ids(store.new_discoveries().unwrap()), ["current-second"]);
        assert!(store.forgotten_likes().unwrap().is_empty());
    }
}
