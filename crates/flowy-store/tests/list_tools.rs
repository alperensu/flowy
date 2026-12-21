mod common;
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

use common::track;
use flowy_plugin_api::{ArtistRef, Track};
use flowy_store::{
    EndedReason, HistoryRange, ListenArtist, ListenEvent, PlaylistEntry, RESUME_MIN_TRACKS,
    SNAPSHOTS_PER_PLAYLIST, SNAPSHOTS_TOTAL, SetOp, SnapshotReason, Store, find_duplicate_groups,
    set_operation,
};

const DAY: i64 = 86_400;

/// A store whose clock (unix seconds) can be moved.
fn store_at(now: i64) -> (Store, Arc<AtomicI64>) {
    let clock = Arc::new(AtomicI64::new(now));
    let c = clock.clone();
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(move || c.load(Ordering::SeqCst)));
    (s, clock)
}

fn song(id: &str, title: &str, artist: &str, duration_ms: Option<u64>) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: id.into(),
        title: title.into(),
        // "A, B": several credits; the first one is the main artist.
        artists: artist
            .split(", ")
            .map(|name| ArtistRef {
                id: None,
                name: name.into(),
            })
            .collect(),
        album: None,
        duration_ms,
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

fn entries(tracks: Vec<Track>) -> Vec<PlaylistEntry> {
    tracks
        .into_iter()
        .enumerate()
        .map(|(i, track)| PlaylistEntry {
            position: i as i64 * 10,
            track,
            added_at: None,
            entry_uid: None,
        })
        .collect()
}

fn ids(tracks: Vec<Track>) -> Vec<String> {
    tracks.into_iter().map(|t| t.id).collect()
}

fn group_ids(g: &flowy_store::DuplicateGroup) -> Vec<String> {
    g.entries.iter().map(|e| e.track.id.clone()).collect()
}

fn playlist_with(s: &Store, name: &str, prefix: &str, n: usize) -> i64 {
    let id = s.create_playlist(name, None).unwrap();
    let tracks: Vec<_> = (0..n).map(|i| track(&format!("{prefix}{i}"))).collect();
    s.add_to_playlist(id, &tracks).unwrap();
    id
}

// ---- duplicates ---------------------------------------------------------------------------

#[test]
fn same_video_id_is_a_duplicate_whatever_the_title() {
    let found = find_duplicate_groups(&entries(vec![
        song("a", "Birinci", "X", Some(200_000)),
        song("b", "Başka", "Y", Some(100_000)),
        song("a", "Farklı başlık", "Z", Some(50_000)),
    ]));
    assert_eq!(found.len(), 1);
    assert_eq!(group_ids(&found[0]), ["a", "a"]);
    assert_eq!(found[0].entries[0].position, 0);
    assert_eq!(found[0].entries[1].position, 20);
}

#[test]
fn title_and_main_artist_match_needs_a_duration_within_three_seconds() {
    let found = find_duplicate_groups(&entries(vec![
        song("a", "Gece  Yarısı", "Ezhel, Gazapizm", Some(200_000)),
        song("b", "gece yarısı!", "EZHEL", Some(202_900)),
        song("c", "Gece Yarısı", "Ezhel", Some(203_100)),
        song("d", "Gece Yarısı (Remix)", "Ezhel", Some(200_000)),
        song("e", "Gece Yarısı", "Başka Sanatçı", Some(200_000)),
    ]));
    // "c" is 3.1 s away from "a" but 0.2 s from "b": a direct match with a member counts.
    assert_eq!(found.len(), 1);
    assert_eq!(group_ids(&found[0]), ["a", "b", "c"]);
}

#[test]
fn a_missing_duration_does_not_tell_songs_apart_but_far_durations_do() {
    let found = find_duplicate_groups(&entries(vec![
        song("a", "Yol", "X", None),
        song("b", "Yol", "X", Some(180_000)),
        song("c", "Canlı", "X", Some(100_000)),
        song("d", "Canlı", "X", Some(160_000)),
    ]));
    assert_eq!(found.len(), 1);
    assert_eq!(group_ids(&found[0]), ["a", "b"]);
}

#[test]
fn turkish_case_marks_and_spacing_do_not_hide_duplicates() {
    let found = find_duplicate_groups(&entries(vec![
        song("a", " IŞIK   ŞEHİR ", "İPEK", Some(200_000)),
        song("b", "ışık s\u{327}ehir", "ipek", Some(200_000)),
        song("c", "ışık şehir", "Farklı sanatçı", Some(200_000)),
    ]));
    assert_eq!(found.len(), 1);
    assert_eq!(group_ids(&found[0]), ["a", "b"]);
}

#[test]
fn the_same_id_of_another_provider_is_not_a_duplicate() {
    let mut other = song("same", "Farklı", "Kişi", Some(1000));
    other.provider = "local".into();
    let found = find_duplicate_groups(&entries(vec![
        song("same", "Bir", "X", Some(100_000)),
        other,
    ]));
    assert!(found.is_empty());
}

#[test]
fn songs_without_artist_or_title_are_never_matched_by_metadata() {
    let found = find_duplicate_groups(&entries(vec![
        song("a", "Yol", "", Some(1000)),
        song("b", "Yol", "", Some(1000)),
        song("c", "", "X", Some(1000)),
        song("d", "", "X", Some(1000)),
    ]));
    assert!(found.is_empty());
}

#[test]
fn duplicate_groups_come_in_list_order() {
    let found = find_duplicate_groups(&entries(vec![
        song("a", "Bir", "X", Some(1000)),
        song("b", "İki", "X", Some(1000)),
        song("b", "İki", "X", Some(1000)),
        song("a", "Bir", "X", Some(1000)),
        song("b", "İki", "X", Some(1000)),
    ]));
    assert_eq!(found.len(), 2);
    assert_eq!(group_ids(&found[0]), ["a", "a"]);
    assert_eq!(group_ids(&found[1]), ["b", "b", "b"]);
}

#[test]
fn removing_duplicates_is_one_undoable_step_with_a_snapshot() {
    let (s, _) = store_at(1_000_000);
    let id = s.create_playlist("p", None).unwrap();
    s.add_to_playlist(id, &[track("a")]).unwrap();
    s.add_to_playlist(id, &[track("a"), track("b")]).unwrap();
    let scan = s.duplicate_scan(id).unwrap();
    assert_eq!(scan.groups.len(), 1);
    let drop: Vec<i64> = scan.groups[0].entries[1..]
        .iter()
        .map(|e| e.position)
        .collect();
    let removed = s
        .remove_duplicate_entries(id, &drop, &scan.positions)
        .unwrap();
    assert_eq!(ids(s.playlist_tracks(id).unwrap()), ["a", "b"]);
    assert!(
        s.playlist_snapshots(id)
            .unwrap()
            .iter()
            .any(|i| i.reason == SnapshotReason::Duplicates && i.track_count == 3)
    );
    // Undo: one call puts the rows back where they were.
    s.restore_playlist_entries(id, &removed).unwrap();
    assert_eq!(ids(s.playlist_tracks(id).unwrap()), ["a", "a", "b"]);
}

#[test]
fn removing_duplicates_from_a_list_that_changed_is_refused() {
    let (s, _) = store_at(1_000_000);
    let id = playlist_with(&s, "p", "t", 3);
    let scan = s.duplicate_scan(id).unwrap();
    s.add_to_playlist(id, &[track("yeni")]).unwrap();
    let err = s.remove_duplicate_entries(id, &scan.positions[..1], &scan.positions);
    assert!(err.is_err());
    assert_eq!(s.playlist_tracks(id).unwrap().len(), 4);
}

// ---- snapshots ----------------------------------------------------------------------------

#[test]
fn bulk_changes_snapshot_first_and_single_edits_only_once_a_day() {
    let (s, clock) = store_at(1_000_000);
    let id = s.create_playlist("p", None).unwrap();
    // A new, empty playlist has nothing to save.
    s.add_to_playlist(id, &[track("a"), track("b"), track("c")])
        .unwrap();
    assert!(s.playlist_snapshots(id).unwrap().is_empty());
    // Bulk add: snapshot of the three tracks.
    s.add_to_playlist(id, &[track("d"), track("e")]).unwrap();
    let snaps = s.playlist_snapshots(id).unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].reason, SnapshotReason::BulkAdd);
    assert_eq!(snaps[0].track_count, 3);
    // Same day, single edits: no new snapshot.
    s.add_to_playlist(id, &[track("f")]).unwrap();
    s.remove_from_playlist(id, 0).unwrap();
    assert_eq!(s.playlist_snapshots(id).unwrap().len(), 1);
    // A day later the next single edit saves one (before the edit).
    clock.fetch_add(DAY + 1, Ordering::SeqCst);
    s.add_to_playlist(id, &[track("g")]).unwrap();
    let snaps = s.playlist_snapshots(id).unwrap();
    assert_eq!(snaps.len(), 2);
    assert_eq!(snaps[0].reason, SnapshotReason::Daily);
    assert_eq!(snaps[0].track_count, 5);
    // Removing several tracks is a bulk change again, even on the same day.
    let positions: Vec<i64> = s
        .playlist_entries(id)
        .unwrap()
        .iter()
        .take(2)
        .map(|e| e.position)
        .collect();
    s.remove_playlist_entries(id, &positions, None).unwrap();
    let snaps = s.playlist_snapshots(id).unwrap();
    assert_eq!(snaps[0].reason, SnapshotReason::MultiRemove);
    assert_eq!(snaps[0].track_count, 6);
}

#[test]
fn an_unchanged_playlist_does_not_pile_up_identical_snapshots() {
    let (s, _) = store_at(1_000_000);
    let id = playlist_with(&s, "p", "t", 3);
    assert!(s.snapshot_playlist(id, SnapshotReason::Daily).unwrap());
    assert!(!s.snapshot_playlist(id, SnapshotReason::Daily).unwrap());
    assert_eq!(s.playlist_snapshots(id).unwrap().len(), 1);
}

#[test]
fn snapshots_are_capped_per_playlist_and_in_total() {
    let (s, _) = store_at(1_000_000);
    let id = playlist_with(&s, "p", "t", 2);
    for i in 0..(SNAPSHOTS_PER_PLAYLIST + 7) {
        s.add_to_playlist(id, &[track(&format!("x{i}a")), track(&format!("x{i}b"))])
            .unwrap();
    }
    let snaps = s.playlist_snapshots(id).unwrap();
    assert_eq!(snaps.len(), SNAPSHOTS_PER_PLAYLIST);
    // Newest first: the newest one holds everything before the last add.
    assert_eq!(snaps[0].track_count, 2 + 2 * (SNAPSHOTS_PER_PLAYLIST + 6));

    // Total cap across playlists: the oldest rows go first.
    let many = SNAPSHOTS_TOTAL / SNAPSHOTS_PER_PLAYLIST + 3;
    let lists: Vec<i64> = (0..many)
        .map(|k| {
            let l = playlist_with(&s, &format!("l{k}"), &format!("l{k}-"), 2);
            for i in 0..SNAPSHOTS_PER_PLAYLIST {
                s.add_to_playlist(
                    l,
                    &[track(&format!("l{k}-n{i}a")), track(&format!("l{k}-n{i}b"))],
                )
                .unwrap();
            }
            l
        })
        .collect();
    let total: usize = std::iter::once(id)
        .chain(lists.iter().copied())
        .map(|l| s.playlist_snapshots(l).unwrap().len())
        .sum();
    assert_eq!(total, SNAPSHOTS_TOTAL);
    // The newest playlist is intact; the first one lost its oldest rows.
    assert_eq!(
        s.playlist_snapshots(*lists.last().unwrap()).unwrap().len(),
        SNAPSHOTS_PER_PLAYLIST
    );
    assert!(s.playlist_snapshots(id).unwrap().len() < SNAPSHOTS_PER_PLAYLIST);
}

#[test]
fn restore_brings_the_old_content_back_and_can_itself_be_undone() {
    let (s, clock) = store_at(1_000_000);
    let id = playlist_with(&s, "p", "t", 3); // t0 t1 t2
    s.add_to_playlist(id, &[track("u0"), track("u1")]).unwrap(); // snapshot of t0..t2
    let snap = s.playlist_snapshots(id).unwrap()[0].clone();
    assert_eq!((snap.added, snap.removed), (0, 2));
    clock.fetch_add(10, Ordering::SeqCst);
    let (n, undo) = s.restore_playlist_snapshot(id, snap.id).unwrap();
    assert_eq!(n, 3);
    assert_eq!(ids(s.playlist_tracks(id).unwrap()), ["t0", "t1", "t2"]);
    // The restore saved the state it replaced.
    let snaps = s.playlist_snapshots(id).unwrap();
    assert_eq!(snaps[0].reason, SnapshotReason::Restore);
    assert_eq!(snaps[0].track_count, 5);
    assert_eq!((snaps[0].added, snaps[0].removed), (2, 0));
    // Restoring that one undoes the restore (it is the state the restore returned).
    assert_eq!(undo, Some(snaps[0].id));
    s.restore_playlist_snapshot(id, snaps[0].id).unwrap();
    assert_eq!(
        ids(s.playlist_tracks(id).unwrap()),
        ["t0", "t1", "t2", "u0", "u1"]
    );
    // New rows still get fresh positions: adding after a restore works.
    s.add_to_playlist(id, &[track("z")]).unwrap();
    assert_eq!(s.playlist_tracks(id).unwrap().len(), 6);
}

#[test]
fn restoring_a_snapshot_of_another_playlist_or_a_missing_one_fails() {
    let (s, _) = store_at(1_000_000);
    let a = playlist_with(&s, "a", "a", 3);
    let b = playlist_with(&s, "b", "b", 3);
    s.add_to_playlist(a, &[track("a8"), track("a9")]).unwrap();
    let snap = s.playlist_snapshots(a).unwrap()[0].id;
    assert!(s.restore_playlist_snapshot(b, snap).is_err());
    assert!(s.restore_playlist_snapshot(a, snap + 100).is_err());
    assert_eq!(s.playlist_tracks(b).unwrap().len(), 3);
}

#[test]
fn deleting_a_playlist_deletes_its_snapshots() {
    let (s, _) = store_at(1_000_000);
    let id = playlist_with(&s, "p", "t", 3);
    s.add_to_playlist(id, &[track("u0"), track("u1")]).unwrap();
    assert_eq!(s.playlist_snapshots(id).unwrap().len(), 1);
    s.delete_playlist(id).unwrap();
    assert!(s.playlist_snapshots(id).unwrap().is_empty());
}

#[test]
fn a_database_from_before_list_history_gets_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("flowy.db");
    {
        let s = Store::open(&path).unwrap();
        let id = playlist_with(&s, "p", "t", 2);
        s.add_to_playlist(id, &[track("u0"), track("u1")]).unwrap();
    }
    // Drop the table as an older build would not have had it, then reopen twice.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("DROP TABLE playlist_snapshots;")
            .unwrap();
    }
    let s = Store::open(&path).unwrap();
    drop(s);
    let s = Store::open(&path).unwrap();
    let id = s.playlists().unwrap()[0].id;
    assert!(s.playlist_snapshots(id).unwrap().is_empty());
    s.add_to_playlist(id, &[track("v0"), track("v1")]).unwrap();
    assert_eq!(s.playlist_snapshots(id).unwrap().len(), 1);
}

// ---- set operations -----------------------------------------------------------------------

fn lists() -> (Vec<Track>, Vec<Track>) {
    let a = vec![
        song("1", "Bir", "X", Some(100_000)),
        song("2", "İki", "X", Some(100_000)),
        song("2", "İki", "X", Some(100_000)),
        song("3", "Üç", "X", Some(100_000)),
    ];
    let b = vec![
        song("9", "ÜÇ", "x", Some(101_000)), // same song as "3" under another id
        song("4", "Dört", "Y", Some(100_000)),
        song("1", "Bir", "X", Some(100_000)),
        song("4", "Dört", "Y", Some(100_000)),
    ];
    (a, b)
}

#[test]
fn union_keeps_every_song_once_in_a_then_b_order() {
    let (a, b) = lists();
    assert_eq!(
        ids(set_operation(&a, &b, SetOp::Union)),
        ["1", "2", "3", "4"]
    );
}

#[test]
fn intersection_and_difference_use_the_duplicate_rules() {
    let (a, b) = lists();
    assert_eq!(ids(set_operation(&a, &b, SetOp::Intersection)), ["1", "3"]);
    assert_eq!(ids(set_operation(&a, &b, SetOp::Difference)), ["2"]);
    assert_eq!(ids(set_operation(&b, &a, SetOp::Difference)), ["4"]);
    assert!(set_operation(&a, &a, SetOp::Difference).is_empty());
}

#[test]
fn a_set_operation_makes_a_new_list_and_leaves_the_sources_alone() {
    let (s, _) = store_at(1_000_000);
    let (a, b) = lists();
    let pa = s.create_playlist("A", None).unwrap();
    let pb = s.create_playlist("B", None).unwrap();
    s.add_to_playlist(pa, &a).unwrap();
    s.add_to_playlist(pb, &b).unwrap();
    let before = (
        s.playlist_entries(pa).unwrap(),
        s.playlist_entries(pb).unwrap(),
    );
    let snaps = (
        s.playlist_snapshots(pa).unwrap().len(),
        s.playlist_snapshots(pb).unwrap().len(),
    );
    let (id, n) = s
        .create_playlist_from_sets(pa, pb, SetOp::Intersection, "A ∩ B")
        .unwrap()
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(ids(s.playlist_tracks(id).unwrap()), ["1", "3"]);
    assert_eq!(
        (
            s.playlist_entries(pa).unwrap(),
            s.playlist_entries(pb).unwrap()
        ),
        before
    );
    assert_eq!(
        (
            s.playlist_snapshots(pa).unwrap().len(),
            s.playlist_snapshots(pb).unwrap().len()
        ),
        snaps
    );
    // An empty result creates nothing.
    let count = s.playlists().unwrap().len();
    assert!(
        s.create_playlist_from_sets(pa, pa, SetOp::Difference, "boş")
            .unwrap()
            .is_none()
    );
    assert_eq!(s.playlists().unwrap().len(), count);
}

// ---- history range ------------------------------------------------------------------------

const UTC_OFFSET: i32 = 180;

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Unix ms of a local (UTC+3) wall-clock time.
fn local_ms(y: i64, m: i64, d: i64, h: i64, min: i64) -> i64 {
    (days_from_civil(y, m, d) * 86_400 + h * 3600 + min * 60) * 1000
        - i64::from(UTC_OFFSET) * 60_000
}

fn listen(s: &Store, id: &str, at: i64) {
    s.record_listen(ListenEvent {
        provider: "ytmusic".into(),
        track_id: id.into(),
        title: format!("Şarkı {id}"),
        artists: vec![ListenArtist {
            id: None,
            name: "Sanatçı".into(),
        }],
        album_id: None,
        album_name: None,
        duration_ms: Some(200_000),
        listened_ms: 200_000,
        started_at_ms: at,
        ended_reason: EndedReason::Completed,
        utc_offset_min: UTC_OFFSET,
    })
    .unwrap();
}

fn history_store() -> (Store, i64) {
    // Sunday 2026-12-13 12:00 local.
    let now = local_ms(2026, 12, 13, 12, 0);
    let (s, _) = store_at(now / 1000);
    (s, now)
}

#[test]
fn history_ranges_follow_the_local_calendar() {
    let now = local_ms(2026, 12, 13, 12, 0); // a Sunday
    let (start, end) = HistoryRange::Today.bounds(now, UTC_OFFSET);
    assert_eq!(start, local_ms(2026, 12, 13, 0, 0));
    assert_eq!(end, now + 1);
    assert_eq!(
        HistoryRange::ThisWeek.bounds(now, UTC_OFFSET).0,
        local_ms(2026, 12, 7, 0, 0)
    );
    assert_eq!(
        HistoryRange::ThisMonth.bounds(now, UTC_OFFSET).0,
        local_ms(2026, 12, 1, 0, 0)
    );
    assert_eq!(
        HistoryRange::Last30Days.bounds(now, UTC_OFFSET).0,
        local_ms(2026, 11, 14, 0, 0)
    );
    // Just after local midnight "today" has barely started.
    let late = local_ms(2026, 12, 13, 0, 5);
    assert_eq!(
        HistoryRange::Today.bounds(late, UTC_OFFSET).0,
        local_ms(2026, 12, 13, 0, 0)
    );
}

#[test]
fn a_history_list_holds_each_counted_song_once_in_first_listen_order() {
    let (s, now) = history_store();
    listen(&s, "yeni", local_ms(2026, 12, 13, 9, 0));
    listen(&s, "eski", local_ms(2026, 12, 13, 8, 0));
    listen(&s, "yeni", local_ms(2026, 12, 13, 10, 0)); // again: stays at its first place
    listen(&s, "dün", local_ms(2026, 12, 12, 23, 0));
    // Skipped after a few seconds: not counted, so not part of the list.
    s.record_listen(ListenEvent {
        provider: "ytmusic".into(),
        track_id: "atla".into(),
        title: "Atlanan".into(),
        artists: vec![],
        album_id: None,
        album_name: None,
        duration_ms: Some(200_000),
        listened_ms: 4_000,
        started_at_ms: local_ms(2026, 12, 13, 8, 30),
        ended_reason: EndedReason::Skipped,
        utc_offset_min: UTC_OFFSET,
    })
    .unwrap();
    let (id, n) = s
        .create_playlist_from_history("Bugün", HistoryRange::Today, now, UTC_OFFSET)
        .unwrap()
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(ids(s.playlist_tracks(id).unwrap()), ["eski", "yeni"]);
    let (id, _) = s
        .create_playlist_from_history("Hafta", HistoryRange::ThisWeek, now, UTC_OFFSET)
        .unwrap()
        .unwrap();
    assert_eq!(ids(s.playlist_tracks(id).unwrap()), ["dün", "eski", "yeni"]);
}

#[test]
fn a_history_list_uses_the_full_track_from_the_play_history() {
    let (s, now) = history_store();
    listen(&s, "a", local_ms(2026, 12, 13, 9, 0));
    let mut full = song("a", "Tam Ad", "Tam Sanatçı", Some(200_000));
    full.thumbnails.push(flowy_plugin_api::Thumbnail {
        url: "https://example.org/a.jpg".into(),
        width: 100,
        height: 100,
    });
    s.record_play(&full, now / 1000 - 3600).unwrap();
    let tracks = s
        .listened_tracks(local_ms(2026, 12, 13, 0, 0), now, 10)
        .unwrap();
    assert_eq!(tracks, vec![full]);
}

#[test]
fn an_empty_range_creates_no_playlist() {
    let (s, now) = history_store();
    listen(&s, "eski", local_ms(2026, 10, 1, 9, 0));
    assert!(
        s.create_playlist_from_history("Bugün", HistoryRange::Today, now, UTC_OFFSET)
            .unwrap()
            .is_none()
    );
    assert!(s.playlists().unwrap().is_empty());
}

// ---- resume -------------------------------------------------------------------------------

#[test]
fn short_playlists_never_remember_a_place() {
    let (s, _) = store_at(1_000_000);
    let id = playlist_with(&s, "kısa", "t", RESUME_MIN_TRACKS - 1);
    assert!(!s.remember_resume(id, &track("t5")).unwrap());
    assert!(s.resume_point(id).unwrap().is_none());
}

#[test]
fn a_long_playlist_remembers_the_last_track_and_resumes_from_it() {
    let (s, _) = store_at(1_000_000);
    let id = playlist_with(&s, "uzun", "t", RESUME_MIN_TRACKS + 5);
    assert!(s.remember_resume(id, &track("t7")).unwrap());
    assert!(s.remember_resume(id, &track("t12")).unwrap());
    let p = s.resume_point(id).unwrap().unwrap();
    assert_eq!((p.index, p.track.id.as_str()), (12, "t12"));
    // A track from outside the list (recommendation) keeps the point.
    assert!(s.remember_resume(id, &track("öneri")).unwrap());
    assert_eq!(s.resume_point(id).unwrap().unwrap().index, 12);
}

#[test]
fn the_point_follows_the_track_when_the_list_is_edited() {
    let (s, _) = store_at(1_000_000);
    let id = playlist_with(&s, "uzun", "t", RESUME_MIN_TRACKS + 5);
    s.remember_resume(id, &track("t12")).unwrap();
    s.remove_from_playlist(id, 0).unwrap();
    let p = s.resume_point(id).unwrap().unwrap();
    assert_eq!((p.index, p.track.id.as_str()), (11, "t12"));
    // The track left the list: no point.
    s.remove_from_playlist(id, 11).unwrap();
    assert!(s.resume_point(id).unwrap().is_none());
}

#[test]
fn finishing_the_last_track_forgets_the_point() {
    let (s, _) = store_at(1_000_000);
    let n = RESUME_MIN_TRACKS + 2;
    let id = playlist_with(&s, "uzun", "t", n);
    s.remember_resume(id, &track("t3")).unwrap();
    assert!(
        !s.remember_resume(id, &track(&format!("t{}", n - 1)))
            .unwrap()
    );
    assert!(s.resume_point(id).unwrap().is_none());
}

#[test]
fn a_list_that_shrank_below_the_minimum_does_not_resume() {
    let (s, _) = store_at(1_000_000);
    let id = playlist_with(&s, "uzun", "t", RESUME_MIN_TRACKS);
    assert!(s.remember_resume(id, &track("t3")).unwrap());
    s.remove_from_playlist(id, 0).unwrap();
    assert!(s.resume_point(id).unwrap().is_none());
}

#[test]
fn deleting_a_playlist_forgets_its_point() {
    let (s, _) = store_at(1_000_000);
    let id = playlist_with(&s, "uzun", "t", RESUME_MIN_TRACKS + 1);
    s.remember_resume(id, &track("t4")).unwrap();
    s.delete_playlist(id).unwrap();
    assert!(
        s.get::<serde_json::Value>(&format!("playlist.resume.{id}"))
            .is_none()
    );
}
