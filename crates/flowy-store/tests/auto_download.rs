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
    assert_eq!(
        ids(st.auto_download_candidates("ytmusic", 10).unwrap()),
        ["yes"]
    );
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
    let first = ids(st.auto_download_candidates("ytmusic", 10).unwrap());
    assert_eq!(first, ["five", "three", "liked-a", "liked-b"]);
    assert_eq!(
        first,
        ids(st.auto_download_candidates("ytmusic", 10).unwrap())
    );
    // The limit keeps the scan small; a downloaded song drops out.
    assert_eq!(
        ids(st.auto_download_candidates("ytmusic", 1).unwrap()),
        ["five"]
    );
    finish(&st, "five", true, 10);
    assert_eq!(
        ids(st.auto_download_candidates("ytmusic", 1).unwrap()),
        ["three"]
    );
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
    assert!(
        st.auto_download_candidates("ytmusic", 10)
            .unwrap()
            .is_empty()
    );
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
    assert!(st.auto_download_candidates("ytmusic", 10).unwrap().len() == 1); // also-played only
    st.auto_download_reset_skips(AutoSource::Liked).unwrap();
    assert_eq!(
        ids(st.auto_download_candidates("ytmusic", 10).unwrap()),
        ["also-played", "liked"]
    );
    st.auto_download_reset_skips(AutoSource::Frequent).unwrap();
    // "rare" belongs to neither source and stays suppressed.
    assert_eq!(
        ids(st.auto_download_candidates("ytmusic", 10).unwrap()),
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
    assert_eq!(
        st.auto_download_candidates("ytmusic", 100).unwrap().len(),
        50
    );
    st.auto_download_suppress_eligible().unwrap();
    assert!(
        st.auto_download_candidates("ytmusic", 100)
            .unwrap()
            .is_empty()
    );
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
fn pause_and_resume_all_take_automatic_rows_along() {
    let st = store();
    st.auto_download_enqueue(&track("auto")).unwrap();
    st.download_enqueue(&track("manual")).unwrap();
    assert_eq!(st.download_pause_all().unwrap().len(), 2);
    // Nothing else is queued by itself meanwhile, also when another song was found before.
    st.set(AUTO_LIKED_KEY, &true).unwrap();
    st.like(&track("new")).unwrap();
    assert!(
        st.auto_download_candidates("ytmusic", 9)
            .unwrap()
            .is_empty()
    );
    assert!(!st.auto_download_enqueue(&track("new")).unwrap());
    st.download_resume_lists().unwrap();
    let moved = st
        .download_move_all(DownloadState::Paused, DownloadState::Queued)
        .unwrap();
    assert_eq!(moved.len(), 2);
    assert_eq!(st.auto_download_candidates("ytmusic", 9).unwrap().len(), 1);
}

#[test]
fn candidates_and_enqueue_are_idempotent() {
    let st = store();
    st.set(AUTO_LIKED_KEY, &true).unwrap();
    st.like(&track("liked")).unwrap();
    st.like(&track("new")).unwrap();
    let candidates = st.auto_download_candidates("ytmusic", 10).unwrap();
    assert_eq!(candidates.len(), 2);
    for c in &candidates {
        assert!(st.auto_download_enqueue(&c.track).unwrap());
        assert!(!st.auto_download_enqueue(&c.track).unwrap());
    }
    // Queued songs are not candidates any more.
    assert!(
        st.auto_download_candidates("ytmusic", 10)
            .unwrap()
            .is_empty()
    );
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
            false,
        )
        .unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, "r2");
    // A list that was never downloaded is left alone.
    assert!(
        st.download_collection_sync(CollectionKind::Playlist, "PLother", &[track("z")], true)
            .unwrap()
            .is_empty()
    );
}

// ---- second review round ------------------------------------------------------------------

fn empty_playlist(st: &Store, n: i64) {
    let positions: Vec<i64> = st
        .playlist_entries(n)
        .unwrap()
        .iter()
        .map(|e| e.position)
        .collect();
    st.remove_playlist_entries(n, &positions, None).unwrap();
}

fn queued(st: &Store, id: &str) -> bool {
    st.download_get("ytmusic", id).is_some()
}

#[test]
fn a_removed_or_unfollowed_collection_is_never_recorded_again_by_a_late_scan() {
    // N4: the scan read the list, then the user removed the download (or switched the
    // follow-up off); the scan's write must not bring the collection back.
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
    st.add_to_playlist(n, &[track("b")]).unwrap();
    let pending = st.auto_collections_pending("ytmusic").unwrap();
    assert_eq!(pending.len(), 1);
    st.download_collection_remove(CollectionKind::Playlist, &collection_id(n))
        .unwrap();
    let added = st
        .download_collection_extend(
            pending[0].kind,
            &pending[0].id,
            &pending[0].title,
            &pending[0].tracks,
        )
        .unwrap();
    assert!(added.is_empty());
    assert!(!st.download_collection_exists(CollectionKind::Playlist, &collection_id(n)));
    assert!(!queued(&st, "b"));
    // Same for a remote list whose follow-up was switched off.
    st.download_collection_add(CollectionKind::Playlist, "PLr", "Uzak", &[track("r1")])
        .unwrap();
    st.set_download_collection_auto(CollectionKind::Playlist, "PLr", false)
        .unwrap();
    assert!(
        st.download_collection_sync(CollectionKind::Playlist, "PLr", &[track("r2")], false)
            .unwrap()
            .is_empty()
    );
    // And a song that left the local playlist before the write.
    let m = list(&st, "İkinci", &["x"]);
    st.set_playlist_auto_download(m, true).unwrap();
    let pending = st.auto_collections_pending("ytmusic").unwrap();
    empty_playlist(&st, m);
    let p = pending.iter().find(|p| p.id == collection_id(m)).unwrap();
    assert!(
        st.download_collection_extend(p.kind, &p.id, &p.title, &p.tracks)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_song_the_user_removed_never_comes_back_from_any_automatic_source() {
    // N6: removed on purpose → not a frequent/liked candidate, not queued by a followed list;
    // an explicit download clears the mark.
    let st = store();
    st.set(AUTO_FREQUENT_KEY, &true).unwrap();
    st.set(AUTO_LIKED_KEY, &true).unwrap();
    let n = list(&st, "Liste", &["s"]);
    let tracks = st.playlist_tracks(n).unwrap();
    st.download_collection_add(
        CollectionKind::Playlist,
        &collection_id(n),
        "Liste",
        &tracks,
    )
    .unwrap();
    plays(&st, "s", 9);
    st.like(&track("s")).unwrap();
    st.download_remove("ytmusic", "s").unwrap();
    assert!(st.download_removed_by_user("ytmusic", "s"));
    assert!(ids(st.auto_download_candidates("ytmusic", 10).unwrap()).is_empty());
    assert!(!st.auto_download_enqueue(&track("s")).unwrap());
    assert!(!st.auto_download_eligible(&track("s")));
    // Another followed list that gains it does not queue it either.
    let other = list(&st, "Diğer", &[]);
    st.set_playlist_auto_download(other, true).unwrap();
    st.add_to_playlist(other, &[track("s")]).unwrap();
    for p in st.auto_collections_pending("ytmusic").unwrap() {
        st.download_collection_extend(p.kind, &p.id, &p.title, &p.tracks)
            .unwrap();
    }
    st.download_collection_add(CollectionKind::Playlist, "PLr", "Uzak", &[track("r")])
        .unwrap();
    st.download_collection_sync(CollectionKind::Playlist, "PLr", &[track("s")], false)
        .unwrap();
    assert!(!queued(&st, "s"));
    // Played again many times: still out (only an explicit download brings it back).
    plays(&st, "s", 5);
    assert!(ids(st.auto_download_candidates("ytmusic", 10).unwrap()).is_empty());
    st.download_enqueue(&track("s")).unwrap();
    assert!(!st.download_removed_by_user("ytmusic", "s"));
    assert!(!st.download_get("ytmusic", "s").unwrap().automatic);
}

#[test]
fn members_that_left_the_list_do_not_use_up_the_collection_room() {
    // N9: a local playlist that dropped its old songs gets new ones even at the member cap.
    let st = store();
    let old: Vec<String> = (0..Store::MAX_COLLECTION_TRACKS)
        .map(|i| format!("o{i}"))
        .collect();
    let ids_ref: Vec<&str> = old.iter().map(String::as_str).collect();
    let n = list(&st, "Büyük", &ids_ref);
    let tracks = st.playlist_tracks(n).unwrap();
    st.download_collection_add(
        CollectionKind::Playlist,
        &collection_id(n),
        "Büyük",
        &tracks,
    )
    .unwrap();
    empty_playlist(&st, n);
    st.add_to_playlist(n, &[track("new")]).unwrap();
    for p in st.auto_collections_pending("ytmusic").unwrap() {
        st.download_collection_extend(p.kind, &p.id, &p.title, &p.tracks)
            .unwrap();
    }
    assert!(queued(&st, "new"));
    let members = st
        .download_memberships()
        .unwrap()
        .into_iter()
        .filter(|m| m.1 == collection_id(n))
        .count();
    assert_eq!(members, 1, "old members left with the songs");
    // The old downloads themselves stay (only the membership went).
    assert!(queued(&st, "o0"));
    // A complete read of a remote list drops members it no longer holds; an incomplete one
    // (first page only) never does.
    st.download_collection_add(
        CollectionKind::Playlist,
        "PLr",
        "Uzak",
        &[track("r1"), track("r2")],
    )
    .unwrap();
    st.download_collection_sync(CollectionKind::Playlist, "PLr", &[track("r3")], false)
        .unwrap();
    let count = |st: &Store| {
        st.download_memberships()
            .unwrap()
            .into_iter()
            .filter(|m| m.1 == "PLr")
            .count()
    };
    assert_eq!(count(&st), 3);
    st.download_collection_sync(CollectionKind::Playlist, "PLr", &[track("r3")], true)
        .unwrap();
    assert_eq!(count(&st), 1);
}

#[test]
fn candidates_of_other_providers_never_fill_the_batch() {
    // N10: 30 local/foreign songs rank above the one valid candidate.
    let st = store();
    st.set(AUTO_FREQUENT_KEY, &true).unwrap();
    for i in 0..30 {
        let mut t = track(&format!("f{i:02}"));
        t.provider = "local".into();
        for k in 0..9 {
            st.record_play(&t, NOW - k).unwrap();
        }
    }
    plays(&st, "valid", 3);
    assert_eq!(
        ids(st.auto_download_candidates("ytmusic", 25).unwrap()),
        ["valid"]
    );
}

#[test]
fn a_queued_automatic_song_goes_when_its_source_is_switched_off() {
    // N11: two sources on, one switched off: its queued request is dropped.
    let st = store();
    st.set(AUTO_FREQUENT_KEY, &true).unwrap();
    st.set(AUTO_LIKED_KEY, &true).unwrap();
    st.like(&track("liked")).unwrap();
    plays(&st, "hot", 3);
    assert!(st.auto_download_enqueue(&track("liked")).unwrap());
    st.set(AUTO_LIKED_KEY, &false).unwrap();
    assert!(!st.auto_download_eligible(&track("liked")));
    assert!(st.auto_download_eligible(&track("hot")));
    assert_eq!(st.auto_download_drop_ineligible().unwrap(), 1);
    assert!(!queued(&st, "liked"));
    // A finished one stays (only requests that have not started are dropped).
    finish(&st, "keep", true, 10);
    assert_eq!(st.auto_download_drop_ineligible().unwrap(), 0);
    assert!(queued(&st, "keep"));
}

#[test]
fn claims_are_ordered_gated_and_owned_by_their_run() {
    // N2 + N8: followed songs can be held back (disk full) apart from the user's own; a
    // stale run's writes change nothing.
    let st = store();
    st.set(AUTO_LIKED_KEY, &true).unwrap();
    let n = list(&st, "Liste", &[]);
    st.set_playlist_auto_download(n, true).unwrap();
    st.add_to_playlist(n, &[track("fol")]).unwrap();
    for p in st.auto_collections_pending("ytmusic").unwrap() {
        st.download_collection_extend(p.kind, &p.id, &p.title, &p.tracks)
            .unwrap();
    }
    let row = st.download_get("ytmusic", "fol").unwrap();
    assert!(row.followed && !row.automatic);
    st.like(&track("au")).unwrap();
    st.auto_download_enqueue(&track("au")).unwrap();
    st.download_enqueue(&track("mine")).unwrap();
    // Background downloads held back: only the user's own is claimed.
    let c = st.download_claim(false, false).unwrap();
    assert_eq!(c.track.id, "mine");
    assert!(st.download_claim(false, false).is_none());
    let f = st.download_claim(false, true).unwrap();
    assert_eq!((f.track.id.as_str(), f.followed), ("fol", true));
    let a = st.download_claim(true, true).unwrap();
    assert!(a.automatic);
    // "mine" is removed and queued again: the old run reports nothing any more.
    st.download_remove("ytmusic", "mine").unwrap();
    st.download_enqueue(&track("mine")).unwrap();
    let again = st.download_claim(false, false).unwrap();
    assert_ne!(again.run, c.run);
    st.download_progress_run("ytmusic", "mine", c.run, 50, Some(100))
        .unwrap();
    assert!(
        !st.download_set_state_run("ytmusic", "mine", c.run, DownloadState::Failed, Some("x"))
            .unwrap()
    );
    st.audio_cache_register("mine", "ytmusic", "mine", "m4a", 9, None)
        .unwrap();
    st.audio_cache_complete("mine", 9).unwrap();
    assert!(
        !st.download_finish_run("ytmusic", "mine", c.run, "mine", 9)
            .unwrap()
    );
    let row = st.download_get("ytmusic", "mine").unwrap();
    assert_eq!((row.state, row.bytes_done), (DownloadState::Downloading, 0));
    assert!(
        st.download_finish_run("ytmusic", "mine", again.run, "mine", 9)
            .unwrap()
    );
    // An automatic song the user then downloads himself becomes an ordinary download.
    st.download_enqueue(&track("au")).unwrap();
    let row = st.download_get("ytmusic", "au").unwrap();
    assert!(!row.automatic && !row.followed);
}

#[test]
fn removing_a_collection_returns_its_own_songs_in_one_query() {
    // N12: orphans are found by one statement; songs shared with another collection stay.
    let st = store();
    st.download_collection_add(
        CollectionKind::Playlist,
        "A",
        "A",
        &[track("a1"), track("shared"), track("a2")],
    )
    .unwrap();
    st.download_collection_add(CollectionKind::Album, "B", "B", &[track("shared")])
        .unwrap();
    let orphans = st
        .download_collection_remove(CollectionKind::Playlist, "A")
        .unwrap();
    let ids: Vec<&str> = orphans.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(ids, ["a1", "a2"]);
    let removed = st
        .downloads_remove(&[track("a1"), track("a2")], true)
        .unwrap();
    assert_eq!(removed.len(), 2);
    assert!(st.download_removed_by_user("ytmusic", "a1"));
}

#[test]
fn learned_sizes_are_kept_per_quality() {
    let st = store();
    assert_eq!(st.auto_size(&track("a"), "best"), None);
    st.auto_size_learn(&track("a"), "best", 5_000_000).unwrap();
    st.auto_size_learn(&track("a"), "saver", 2_000_000).unwrap();
    assert_eq!(st.auto_size(&track("a"), "best"), Some(5_000_000));
    assert_eq!(st.auto_size(&track("a"), "saver"), Some(2_000_000));
}

#[test]
fn cache_metadata_without_a_complete_file_is_pruned() {
    // N5: an interrupted prefetch left metadata but no complete file.
    let st = store();
    st.remember_cache_track(&track("orphan")).unwrap();
    st.audio_cache_register("half", "ytmusic", "half", "m4a", 10, None)
        .unwrap();
    st.remember_cache_track(&track("half")).unwrap();
    st.audio_cache_register("full", "ytmusic", "full", "m4a", 10, None)
        .unwrap();
    st.audio_cache_complete("full", 10).unwrap();
    st.remember_cache_track(&track("full")).unwrap();
    st.clear_history().unwrap();
    assert_eq!(st.audio_cache_tracks_count(), 1);
    st.remember_cache_track(&track("orphan")).unwrap();
    st.audio_cache_tracks_prune().unwrap();
    assert_eq!(st.audio_cache_tracks_count(), 1);
}

// ---- third review round -------------------------------------------------------------------

#[test]
fn a_removed_collection_marks_none_of_its_songs_and_the_marks_are_capped() {
    // Y2: removing many at once for a collection marks nothing; the user's own removals are
    // marked, and only the newest MAX_REMOVED_MARKS are kept.
    let st = store();
    st.download_collection_add(CollectionKind::Album, "B", "B", &[track("c1")])
        .unwrap();
    st.downloads_remove(&[track("c1")], false).unwrap();
    assert!(!st.download_removed_by_user("ytmusic", "c1"));
    st.download_enqueue(&track("u1")).unwrap();
    st.download_remove("ytmusic", "u1").unwrap();
    assert!(st.download_removed_by_user("ytmusic", "u1"));
    let many: Vec<_> = (0..Store::MAX_REMOVED_MARKS + 5)
        .map(|i| track(&format!("m{i:05}")))
        .collect();
    st.downloads_remove(&many, true).unwrap();
    let kept = many
        .iter()
        .chain(std::iter::once(&track("u1")))
        .filter(|t| st.download_removed_by_user("ytmusic", &t.id))
        .count();
    assert_eq!(kept, Store::MAX_REMOVED_MARKS);
}

#[test]
fn an_empty_complete_read_keeps_the_members() {
    // Y4: a "whole list" that came back empty drops nobody.
    let st = store();
    st.download_collection_add(
        CollectionKind::Playlist,
        "PLr",
        "Uzak",
        &[track("r1"), track("r2")],
    )
    .unwrap();
    st.download_collection_sync(CollectionKind::Playlist, "PLr", &[], true)
        .unwrap();
    assert_eq!(st.download_memberships().unwrap().len(), 2);
}

#[test]
fn a_followed_list_never_resumes_what_the_user_paused_or_retries_a_failure() {
    // Y9: a song the user paused (or that failed for him) joins a followed list: it stays as
    // the user left it; only his own request queues it again.
    let st = store();
    st.download_enqueue(&track("p")).unwrap();
    st.download_set_state("ytmusic", "p", DownloadState::Paused, None)
        .unwrap();
    st.download_enqueue(&track("f")).unwrap();
    st.download_set_state("ytmusic", "f", DownloadState::Failed, Some("x"))
        .unwrap();
    st.download_collection_add(CollectionKind::Playlist, "PLr", "Uzak", &[track("r")])
        .unwrap();
    st.download_collection_sync(
        CollectionKind::Playlist,
        "PLr",
        &[track("r"), track("p"), track("f")],
        false,
    )
    .unwrap();
    assert_eq!(
        st.download_get("ytmusic", "p").unwrap().state,
        DownloadState::Paused
    );
    assert_eq!(
        st.download_get("ytmusic", "f").unwrap().state,
        DownloadState::Failed
    );
    st.download_enqueue(&track("p")).unwrap();
    assert_eq!(
        st.download_get("ytmusic", "p").unwrap().state,
        DownloadState::Queued
    );
}
