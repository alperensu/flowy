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

/// Longest list a smart playlist query returns.
const LIST_LIMIT: i64 = 50;

/// Latest known state of each ranked track (`ranked` gives `provider`, `track_id`, `pos`):
/// the newest listen event for the metadata and the newest stored play for the full track.
fn hydrate(ranked: &str) -> String {
    format!(
        "WITH ranked AS ({ranked})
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
         ORDER BY r.pos"
    )
}

impl Store {
    fn ranked_tracks(&self, ranked: &str, params: &[i64]) -> anyhow::Result<Vec<Track>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&hydrate(ranked))?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(params.iter()),
            track_from_history_row,
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn smart_now_ms(&self) -> i64 {
        self.now().saturating_add(1).saturating_mul(1000) - 1
    }

    /// The UTC offset of the newest listen (the user's current one); 0 without history.
    fn latest_utc_offset_min(&self) -> i32 {
        self.conn()
            .query_row(
                "SELECT utc_offset_min FROM listen_events
                 ORDER BY started_at DESC, id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0)
    }

    /// Tracks replayed at least twice in the last 14 days, most replayed first.
    pub fn replayed_lately(&self) -> anyhow::Result<Vec<Track>> {
        let now_ms = self.smart_now_ms();
        let since = now_ms.saturating_sub(14 * DAY_MS);
        self.ranked_tracks(
            &format!(
                "SELECT provider, track_id,
                        ROW_NUMBER() OVER (
                            ORDER BY COUNT(*) DESC, MAX(started_at) DESC, provider, track_id
                        ) AS pos
                 FROM listen_events
                 WHERE counted = 1 AND started_at >= ?1 AND started_at <= ?2
                 GROUP BY provider, track_id
                 HAVING COUNT(*) >= 2
                 ORDER BY pos
                 LIMIT {LIST_LIMIT}"
            ),
            &[since, now_ms],
        )
    }

    /// Most played between 22:00 and 04:00 local time (each listen's own UTC offset) in the
    /// last 60 days.
    pub fn night_listens(&self) -> anyhow::Result<Vec<Track>> {
        let now_ms = self.smart_now_ms();
        let since = now_ms.saturating_sub(60 * DAY_MS);
        self.ranked_tracks(
            &format!(
                "SELECT provider, track_id,
                        ROW_NUMBER() OVER (
                            ORDER BY COUNT(*) DESC, MAX(started_at) DESC, provider, track_id
                        ) AS pos
                 FROM listen_events
                 WHERE counted = 1 AND started_at >= ?1 AND started_at <= ?2
                   AND (((started_at + utc_offset_min * 60000) / 1000 % 86400 + 86400) % 86400
                        NOT BETWEEN 14400 AND 79199)
                 GROUP BY provider, track_id
                 ORDER BY pos
                 LIMIT {LIST_LIMIT}"
            ),
            &[since, now_ms],
        )
    }

    /// Tracks played at least three times 6 to 12 months ago and not at all in the last 60
    /// days, most played first.
    pub fn old_flames(&self) -> anyhow::Result<Vec<Track>> {
        let now_ms = self.smart_now_ms();
        let recent = now_ms.saturating_sub(60 * DAY_MS);
        let from = now_ms.saturating_sub(365 * DAY_MS);
        let to = now_ms.saturating_sub(180 * DAY_MS);
        self.ranked_tracks(
            &format!(
                "SELECT l.provider, l.track_id,
                        ROW_NUMBER() OVER (
                            ORDER BY COUNT(*) DESC, MAX(l.started_at) DESC, l.provider, l.track_id
                        ) AS pos
                 FROM listen_events l
                 WHERE l.counted = 1 AND l.started_at >= ?1 AND l.started_at <= ?2
                   AND NOT EXISTS (
                       SELECT 1 FROM listen_events r
                       WHERE r.provider = l.provider AND r.track_id = l.track_id
                         AND r.started_at >= ?3 AND r.started_at <= ?4
                   )
                 GROUP BY l.provider, l.track_id
                 HAVING COUNT(*) >= 3
                 ORDER BY pos
                 LIMIT {LIST_LIMIT}"
            ),
            &[from, to, recent, now_ms],
        )
    }

    /// Tracks heard to the end (90% or more of their length, or a natural end when the length
    /// is unknown) in at least 90% of at least three plays.
    pub fn never_skipped(&self) -> anyhow::Result<Vec<Track>> {
        let now_ms = self.smart_now_ms();
        self.ranked_tracks(
            &format!(
                "SELECT provider, track_id,
                        ROW_NUMBER() OVER (
                            ORDER BY SUM(finished) DESC, MAX(started_at) DESC, provider, track_id
                        ) AS pos
                 FROM (
                     SELECT provider, track_id, started_at,
                            CASE WHEN ended_reason = 'error' THEN 0
                                 WHEN duration_ms > 0 THEN listened_ms * 100 >= duration_ms * 90
                                 ELSE ended_reason = 'completed' END AS finished
                     FROM listen_events
                     WHERE started_at <= ?1
                 )
                 GROUP BY provider, track_id
                 HAVING COUNT(*) >= 3 AND SUM(finished) * 10 >= COUNT(*) * 9
                 ORDER BY pos
                 LIMIT {LIST_LIMIT}"
            ),
            &[now_ms],
        )
    }

    /// Tracks first heard this calendar month (local time) and counted at least twice, newest
    /// discoveries first.
    pub fn month_discoveries(&self) -> anyhow::Result<Vec<Track>> {
        let now_ms = self.smart_now_ms();
        let month_start =
            crate::StatsRange::this_month(now_ms, self.latest_utc_offset_min()).start_ms;
        self.ranked_tracks(
            &format!(
                "SELECT provider, track_id,
                        ROW_NUMBER() OVER (
                            ORDER BY MIN(started_at) DESC, provider, track_id
                        ) AS pos
                 FROM listen_events
                 GROUP BY provider, track_id
                 HAVING MIN(started_at) >= ?1 AND MIN(started_at) <= ?2
                    AND SUM(counted) >= 2
                 ORDER BY pos
                 LIMIT {LIST_LIMIT}"
            ),
            &[month_start, now_ms],
        )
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

    fn listen_at(
        store: &Store,
        id: &str,
        days_ago: i64,
        listened_ms: u64,
        reason: EndedReason,
        utc_offset_min: i32,
    ) {
        let event = ListenEvent::from_track(
            &track(id),
            listened_ms,
            (NOW - days_ago * 86_400) * 1000,
            reason,
            utc_offset_min,
        );
        assert!(store.record_listen(event).unwrap());
    }

    fn played(store: &Store, id: &str, days_ago: &[i64]) {
        for &days in days_ago {
            listen_at(store, id, days, 30_000, EndedReason::Stopped, 0);
        }
    }

    #[test]
    fn replayed_lately_needs_two_counted_listens_in_14_days() {
        let store = store();
        played(&store, "top", &[1, 2, 3]);
        played(&store, "next", &[1, 5]);
        played(&store, "once", &[1]);
        played(&store, "stale", &[20, 21]);
        played(&store, "half-stale", &[2, 15]);
        listen_at(&store, "short", 1, 5_000, EndedReason::Stopped, 0);
        listen_at(&store, "short", 2, 5_000, EndedReason::Stopped, 0);

        assert_eq!(ids(store.replayed_lately().unwrap()), ["top", "next"]);
    }

    #[test]
    fn night_listens_use_each_events_local_hour() {
        let store = store();
        // NOW is 03:33 UTC: offset 0 is night, +180 is 06:33 (day), -300 is 22:33 (night).
        played(&store, "night-a", &[1, 2, 3]);
        for days in [4, 5] {
            listen_at(&store, "west", days, 30_000, EndedReason::Stopped, -300);
        }
        for days in [1, 2, 3, 4] {
            listen_at(&store, "morning", days, 30_000, EndedReason::Stopped, 180);
        }
        played(&store, "night-b", &[6]);
        played(&store, "too-old", &[61, 62, 63]);
        listen_at(&store, "short", 1, 5_000, EndedReason::Stopped, 0);

        assert_eq!(
            ids(store.night_listens().unwrap()),
            ["night-a", "west", "night-b"]
        );
    }

    #[test]
    fn night_window_edges_are_22_to_04_local_time() {
        let store = store();
        let at = |id: &str, hh: i64, mm: i64| {
            // The same calendar day as NOW, local time = UTC (offset 0).
            let day_start = NOW - NOW % 86_400;
            let event = ListenEvent::from_track(
                &track(id),
                30_000,
                (day_start - 86_400 + hh * 3600 + mm * 60) * 1000,
                EndedReason::Stopped,
                0,
            );
            assert!(store.record_listen(event).unwrap());
        };
        at("a-21-59", 21, 59);
        at("b-22-00", 22, 0);
        at("c-23-59", 23, 59);
        at("d-00-00", 0, 0);
        at("e-03-59", 3, 59);
        at("f-04-00", 4, 0);

        let mut got = ids(store.night_listens().unwrap());
        got.sort();
        assert_eq!(got, ["b-22-00", "c-23-59", "d-00-00", "e-03-59"]);
    }

    #[test]
    fn old_flames_are_loved_six_to_twelve_months_ago_and_quiet_since() {
        let store = store();
        played(&store, "o1", &[200, 201, 202]);
        played(&store, "o2", &[300, 301, 302, 303]);
        played(&store, "few", &[200, 201]);
        played(&store, "back", &[200, 201, 202, 30]);
        played(&store, "ancient", &[400, 401, 402]);
        played(&store, "recent", &[100, 101, 102]);

        assert_eq!(ids(store.old_flames().unwrap()), ["o2", "o1"]);
    }

    #[test]
    fn never_skipped_needs_three_plays_almost_all_heard_to_the_end() {
        let store = store();
        let end =
            |id: &str, days: i64| listen_at(&store, id, days, 175_000, EndedReason::Completed, 0);
        let skip =
            |id: &str, days: i64| listen_at(&store, id, days, 20_000, EndedReason::Skipped, 0);
        for days in [1, 2, 3] {
            end("steady", days);
        }
        for days in 1..=9 {
            end("loved", days);
        }
        skip("loved", 10);
        for days in [1, 2] {
            end("two-plays", days);
        }
        end("mixed", 1);
        end("mixed", 2);
        skip("mixed", 3);
        for days in [1, 2, 3] {
            listen_at(&store, "broken", days, 180_000, EndedReason::Error, 0);
        }
        // Stopped at 95% still counts as heard to the end.
        for days in [1, 2, 3] {
            listen_at(
                &store,
                "stopped-late",
                days,
                171_000,
                EndedReason::Stopped,
                0,
            );
        }

        assert_eq!(
            ids(store.never_skipped().unwrap()),
            ["loved", "steady", "stopped-late"]
        );
    }

    #[test]
    fn month_discoveries_start_this_calendar_month_and_repeat() {
        let store = store();
        // NOW is the 18th of the month: 17 days back is still this month, 18 is not.
        played(&store, "m1", &[3, 1]);
        played(&store, "m4", &[2, 1]);
        played(&store, "once", &[2]);
        played(&store, "last-month", &[20, 1]);
        listen_at(&store, "short", 5, 5_000, EndedReason::Stopped, 0);
        listen_at(&store, "short", 4, 5_000, EndedReason::Stopped, 0);
        played(&store, "edge", &[17, 16]);
        played(&store, "before-edge", &[18, 16]);

        assert_eq!(
            ids(store.month_discoveries().unwrap()),
            ["m4", "m1", "edge"]
        );
    }

    #[test]
    fn new_lists_return_at_most_fifty_tracks() {
        let store = store();
        for n in 0..60 {
            played(&store, &format!("t{n:02}"), &[1, 2]);
        }
        assert_eq!(store.replayed_lately().unwrap().len(), 50);
        assert_eq!(store.night_listens().unwrap().len(), 50);
        assert_eq!(store.month_discoveries().unwrap().len(), 50);
    }

    #[test]
    fn new_lists_fall_back_to_listen_event_metadata() {
        let store = store();
        played(&store, "bad-json", &[1, 2]);
        store
            .conn()
            .execute(
                "INSERT INTO plays (provider, id, json, at) VALUES ('test', 'bad-json', '{', ?1)",
                [NOW * 1000],
            )
            .unwrap();

        let tracks = store.replayed_lately().unwrap();
        assert_eq!(ids(tracks.clone()), ["bad-json"]);
        assert_eq!(tracks[0].title, "Track bad-json");
    }
}
