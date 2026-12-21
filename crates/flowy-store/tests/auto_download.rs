mod common;

use common::track;
use flowy_store::{
    AUTO_FREQUENT_KEY, AUTO_LIKED_KEY, AutoSource, CollectionKind, DownloadState, Store,
};
use std::sync::Arc;

const NOW: i64 = 2_000_000_000;

fn store() -> Store {
    Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(|| NOW))
}

fn finish(st: &Store, id: &str, automatic: bool, size: u64) {
    let t = track(id);
    if automatic {
        assert!(st.auto_download_enqueue(&t).unwrap());
    } else {
        assert!(st.download_enqueue(&t).unwrap());
    }
    st.audio_cache_register(id, &t.provider, id, "m4a", size, None)
        .unwrap();
    st.audio_cache_complete(id, size).unwrap();
    st.download_finish(&t.provider, id, id, size).unwrap();
}

fn plays(st: &Store, id: &str, n: usize) {
    for i in 0..n {
        st.record_play(&track(id), NOW - i as i64).unwrap();
    }
}

fn ids(c: Vec<flowy_store::AutoCandidate>) -> Vec<String> {
    c.into_iter().map(|c| c.track.id).collect()
}

#[test]
fn frequent_threshold_and_window() {
    let st = store();
    st.set(AUTO_FREQUENT_KEY, &true).unwrap();
    for when in [NOW, NOW - 10, NOW - 30 * 86400] {
        st.record_play(&track("yes"), when).unwrap();
    }
    for when in [NOW, NOW - 1, NOW - 30 * 86400 - 1] {
        st.record_play(&track("old"), when).unwrap();
    }
    for when in [NOW, NOW - 1, NOW + 1] {
        st.record_play(&track("future"), when).unwrap();
    }
    assert_eq!(ids(st.auto_download_candidates(10).unwrap()), ["yes"]);
}

#[test]
fn candidates_are_ranked_stably_and_skip_downloaded_songs() {
    let st = store();
    st.set(AUTO_FREQUENT_KEY, &true).unwrap();
    st.set(AUTO_LIKED_KEY, &true).unwrap();
    plays(&st, "five", 5);
    plays(&st, "three", 3);
    st.like(&track("liked-b")).unwrap();
    st.like(&track("liked-a")).unwrap();
    st.like(&track("three")).unwrap();
    // Most played first, then the liked-only songs in a fixed (id) order.
    let first = ids(st.auto_download_candidates(10).unwrap());
    assert_eq!(first, ["five", "three", "liked-a", "liked-b"]);
    assert_eq!(first, ids(st.auto_download_candidates(10).unwrap()));
    // The limit keeps the scan small; a downloaded song drops out.
    assert_eq!(ids(st.auto_download_candidates(1).unwrap()), ["five"]);
    finish(&st, "five", true, 10);
    assert_eq!(ids(st.auto_download_candidates(1).unwrap()), ["three"]);
}

#[test]
fn automatic_eviction_is_least_played_and_never_manual() {
    let st = store();
    finish(&st, "manual", false, 10);
    finish(&st, "many", true, 20);
    finish(&st, "few", true, 30);
    plays(&st, "many", 2);
    plays(&st, "few", 1);
    let order = st.auto_download_ranked().unwrap();
    assert_eq!(
        order
            .iter()
            .map(|r| r.row.track.id.as_str())
            .collect::<Vec<_>>(),
        ["few", "many"]
    );
    assert_eq!((order[0].plays, order[1].plays), (1, 2));
    assert!(
        st.auto_download_remove(&track("manual"), false)
            .unwrap()
            .is_none()
    );
    let removed = st.auto_download_remove(&track("few"), false).unwrap();
    assert_eq!(removed.unwrap().stem.as_deref(), Some("few"));
    assert_eq!(st.auto_download_usage(), 20);
    assert!(st.download_get("ytmusic", "manual").is_some());
    assert!(st.audio_cache_get("manual").unwrap().pinned);
    // A plain eviction leaves no suppression: the song may come back when it ranks again.
    assert!(st.auto_download_enqueue(&track("few")).unwrap());
}

#[test]
fn a_removed_song_stays_out_until_played_again_or_quota_changes() {
    let st = store();
    finish(&st, "song", true, 10);
    st.auto_download_remove(&track("song"), true).unwrap();
    assert!(!st.auto_download_enqueue(&track("song")).unwrap());
    st.record_play(&track("song"), NOW).unwrap();
    assert!(st.auto_download_enqueue(&track("song")).unwrap());
}

#[test]
fn disabled_sources_keep_complete_files_and_manual_promotion_protects_them() {
    let st = store();
    st.set(AUTO_FREQUENT_KEY, &true).unwrap();
    plays(&st, "song", 3);
    finish(&st, "song", true, 20);
    st.set(AUTO_FREQUENT_KEY, &false).unwrap();
    assert!(st.auto_download_candidates(10).unwrap().is_empty());
    assert_eq!(st.auto_download_usage(), 20);
    assert!(st.audio_cache_get("song").unwrap().pinned);
    st.download_enqueue(&track("song")).unwrap();
    assert!(!st.download_get("ytmusic", "song").unwrap().automatic);
    assert!(
        st.auto_download_remove(&track("song"), true)
            .unwrap()
            .is_none()
    );
}

#[test]
fn switching_a_source_on_forgets_only_its_own_suppressions() {
    let st = store();
    st.set(AUTO_FREQUENT_KEY, &true).unwrap();
    st.set(AUTO_LIKED_KEY, &true).unwrap();
    plays(&st, "played", 3);
    st.like(&track("liked")).unwrap();
    st.like(&track("also-played")).unwrap();
    plays(&st, "also-played", 3);
    plays(&st, "rare", 1);
    for id in ["played", "liked", "rare"] {
        finish(&st, id, true, 10);
        st.auto_download_remove(&track(id), true).unwrap();
    }
    assert!(st.auto_download_candidates(10).unwrap().len() == 1); // also-played only
    st.auto_download_reset_skips(AutoSource::Liked).unwrap();
    assert_eq!(
        ids(st.auto_download_candidates(10).unwrap()),
        ["also-played", "liked"]
    );
    st.auto_download_reset_skips(AutoSource::Frequent).unwrap();
    // "rare" belongs to neither source and stays suppressed.
    assert_eq!(
        ids(st.auto_download_candidates(10).unwrap()),
        ["also-played", "played", "liked"]
    );
    assert!(!st.auto_download_enqueue(&track("rare")).unwrap());
}

#[test]
fn suppressing_eligible_songs_is_one_statement_and_keeps_them_out() {
    let st = store();
    st.set(AUTO_LIKED_KEY, &true).unwrap();
    for i in 0..50 {
        st.like(&track(&format!("l{i}"))).unwrap();
    }
    assert_eq!(st.auto_download_candidates(100).unwrap().len(), 50);
    st.auto_download_suppress_eligible().unwrap();
    assert!(st.auto_download_candidates(100).unwrap().is_empty());
}

#[test]
fn quota_math_counts_running_bytes_and_survives_huge_values() {
    let st = store();
    finish(&st, "done", true, 100);
    let t = track("running");
    st.auto_download_enqueue(&t).unwrap();
    st.download_claim_network(true).unwrap();
    st.download_progress("ytmusic", "running", 40, Some(90))
        .unwrap();
    assert_eq!(st.auto_download_usage(), 100);
    assert_eq!(st.auto_download_committed(), 140);
    // A byte count above i64::MAX is clamped, never wrapped into a negative number.
    st.download_progress("ytmusic", "running", u64::MAX, Some(u64::MAX))
        .unwrap();
    assert!(st.auto_download_committed() >= 100);
    let row = st.download_get("ytmusic", "running").unwrap();
    assert_eq!(row.bytes_done, i64::MAX as u64);
}

#[test]
fn pause_and_resume_all_leave_automatic_rows_alone() {
    let st = store();
    st.auto_download_enqueue(&track("auto")).unwrap();
    st.download_enqueue(&track("manual")).unwrap();
    let moved = st
        .download_move_all(DownloadState::Queued, DownloadState::Paused)
        .unwrap();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].id, "manual");
    assert_eq!(
        st.download_get("ytmusic", "auto").unwrap().state,
        DownloadState::Queued
    );
}

#[test]
fn candidates_and_enqueue_are_idempotent() {
    let st = store();
    st.set(AUTO_LIKED_KEY, &true).unwrap();
    st.like(&track("liked")).unwrap();
    st.like(&track("new")).unwrap();
    let candidates = st.auto_download_candidates(10).unwrap();
    assert_eq!(candidates.len(), 2);
    for c in &candidates {
        assert!(st.auto_download_enqueue(&c.track).unwrap());
        assert!(!st.auto_download_enqueue(&c.track).unwrap());
    }
    // Queued songs are not candidates any more.
    assert!(st.auto_download_candidates(10).unwrap().is_empty());
    assert!(st.download_claim_network(false).is_none());
    assert!(st.download_claim_network(true).is_some());
    assert_eq!(st.downloads_list().unwrap().len(), 2);
}

#[test]
fn offline_ready_excludes_partial_and_duplicate_entries() {
    let st = store();
    finish(&st, "manual", false, 10);
    finish(&st, "auto", true, 10);
    for (stem, id, complete) in [
        ("cache1", "cached", true),
        ("cache2", "cached", true),
        ("partial", "partial", false),
    ] {
        st.remember_cache_track(&track(id)).unwrap();
        st.audio_cache_register(stem, "ytmusic", id, "m4a", 10, None)
            .unwrap();
        if complete {
            st.audio_cache_complete(stem, 10).unwrap();
        }
    }
    let mut ids: Vec<_> = st
        .offline_ready_tracks()
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    ids.sort();
    assert_eq!(ids, ["auto", "cached", "manual"]);
}

#[test]
fn remembered_cache_metadata_goes_with_the_last_cached_file() {
    let st = store();
    st.remember_cache_track(&track("a")).unwrap();
    st.audio_cache_register("a1", "ytmusic", "a", "m4a", 10, None)
        .unwrap();
    st.audio_cache_register("a2", "ytmusic", "a", "webm", 10, None)
        .unwrap();
    let count = |st: &Store| st.audio_cache_tracks_count();
    assert_eq!(count(&st), 1);
    st.audio_cache_remove("a1").unwrap();
    assert_eq!(count(&st), 1);
    st.audio_cache_remove("a2").unwrap();
    assert_eq!(count(&st), 0);
}

// ---- lists that follow themselves ---------------------------------------------------------

fn list(st: &Store, name: &str, ids: &[&str]) -> i64 {
    let id = st.create_playlist(name, None).unwrap();
    let tracks: Vec<_> = ids.iter().map(|i| track(i)).collect();
    st.add_to_playlist(id, &tracks).unwrap();
    id
}

fn collection_id(n: i64) -> String {
    format!("local:{n}")
}

#[test]
fn downloading_a_playlist_switches_its_follow_up_on_and_new_songs_are_queued() {
    let st = store();
    let n = list(&st, "Liste", &["a", "b"]);
    assert!(!st.playlist_auto_download(n));
    let tracks = st.playlist_tracks(n).unwrap();
    st.download_collection_add(
        CollectionKind::Playlist,
        &collection_id(n),
        "Liste",
        &tracks,
    )
    .unwrap();
    assert!(st.playlist_auto_download(n));
    assert!(st.download_collection_auto(CollectionKind::Playlist, &collection_id(n)));
    // Nothing new yet.
    assert!(st.auto_collections_pending("ytmusic").unwrap().is_empty());
    // A song added later (here, or by another device through the account sync).
    st.add_to_playlist(n, &[track("c")]).unwrap();
    let pending = st.auto_collections_pending("ytmusic").unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, collection_id(n));
    let queued = st
        .download_collection_extend(
            pending[0].kind,
            &pending[0].id,
            &pending[0].title,
            &pending[0].tracks,
        )
        .unwrap();
    assert_eq!(
        queued.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        ["c"]
    );
    let row = st.download_get("ytmusic", "c").unwrap();
    // An ordinary download: not part of the automatic quota, never evicted.
    assert!(!row.automatic);
    assert_eq!(row.state, DownloadState::Queued);
    assert!(st.auto_download_ranked().unwrap().is_empty());
    // Idempotent: the song is a member now.
    assert!(st.auto_collections_pending("ytmusic").unwrap().is_empty());
    let detail = st
        .download_collection_detail(CollectionKind::Playlist, &collection_id(n))
        .unwrap();
    assert_eq!(detail.1.len(), 3);
}

#[test]
fn a_song_the_user_removed_from_the_downloads_is_not_queued_again() {
    let st = store();
    let n = list(&st, "Liste", &["a", "b"]);
    let tracks = st.playlist_tracks(n).unwrap();
    st.download_collection_add(
        CollectionKind::Playlist,
        &collection_id(n),
        "Liste",
        &tracks,
    )
    .unwrap();
    st.download_remove("ytmusic", "a").unwrap();
    assert!(st.auto_collections_pending("ytmusic").unwrap().is_empty());
}

#[test]
fn removing_the_playlist_download_clears_the_follow_up() {
    let st = store();
    let n = list(&st, "Liste", &["a"]);
    let tracks = st.playlist_tracks(n).unwrap();
    st.download_collection_add(
        CollectionKind::Playlist,
        &collection_id(n),
        "Liste",
        &tracks,
    )
    .unwrap();
    assert!(st.playlist_auto_download(n));
    st.download_collection_remove(CollectionKind::Playlist, &collection_id(n))
        .unwrap();
    assert!(!st.playlist_auto_download(n));
    st.add_to_playlist(n, &[track("late")]).unwrap();
    assert!(st.auto_collections_pending("ytmusic").unwrap().is_empty());
}

#[test]
fn a_flagged_playlist_without_a_recorded_download_is_downloaded_whole() {
    // The card menu's "Otomatik indir" switch: same follow-up, started from the flag.
    let st = store();
    let n = list(&st, "Liste", &["a", "b"]);
    st.set_playlist_auto_download(n, true).unwrap();
    let pending = st.auto_collections_pending("ytmusic").unwrap();
    assert_eq!(pending[0].tracks.len(), 2);
    st.download_collection_extend(
        pending[0].kind,
        &pending[0].id,
        &pending[0].title,
        &pending[0].tracks,
    )
    .unwrap();
    assert!(st.download_collection_exists(CollectionKind::Playlist, &collection_id(n)));
    assert!(st.auto_collections_pending("ytmusic").unwrap().is_empty());
    // Foreign providers are not offered.
    let other = list(&st, "Diğer", &[]);
    st.set_playlist_auto_download(other, true).unwrap();
    let mut local = track("x");
    local.provider = "local".into();
    st.add_to_playlist(other, &[local]).unwrap();
    assert!(st.auto_collections_pending("ytmusic").unwrap().is_empty());
}

#[test]
fn liked_and_remote_collections_follow_their_list_too() {
    let st = store();
    st.like(&track("l1")).unwrap();
    st.download_collection_add(
        CollectionKind::Liked,
        "liked",
        "Beğenilenler",
        &[track("l1")],
    )
    .unwrap();
    st.like(&track("l2")).unwrap();
    let pending = st.auto_collections_pending("ytmusic").unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, CollectionKind::Liked);
    assert_eq!(pending[0].tracks.len(), 1);
    // A remote list is synced when its page is opened with the list's current songs.
    st.download_collection_add(CollectionKind::Playlist, "PLremote", "Uzak", &[track("r1")])
        .unwrap();
    let queued = st
        .download_collection_sync(
            CollectionKind::Playlist,
            "PLremote",
            &[track("r1"), track("r2")],
        )
        .unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, "r2");
    // A list that was never downloaded is left alone.
    assert!(
        st.download_collection_sync(CollectionKind::Playlist, "PLother", &[track("z")])
            .unwrap()
            .is_empty()
    );
}
