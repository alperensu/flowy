mod common;

use common::track;
use flowy_store::{AUTO_FREQUENT_KEY, AUTO_LIKED_KEY, Store};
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
    let ids: Vec<_> = st
        .auto_download_candidates()
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["yes"]);
}

#[test]
fn automatic_eviction_is_least_played_and_never_manual() {
    let st = store();
    finish(&st, "manual", false, 10);
    finish(&st, "many", true, 20);
    finish(&st, "few", true, 30);
    st.record_play(&track("many"), NOW).unwrap();
    st.record_play(&track("many"), NOW - 1).unwrap();
    st.record_play(&track("few"), NOW).unwrap();
    let order = st.auto_download_eviction_order().unwrap();
    assert_eq!(
        order
            .iter()
            .map(|r| r.track.id.as_str())
            .collect::<Vec<_>>(),
        ["few", "many"]
    );
    assert!(st.auto_download_remove(&track("manual")).unwrap().is_none());
    assert!(st.auto_download_remove(&track("few")).unwrap().is_some());
    assert_eq!(st.auto_download_usage(), 20);
    assert!(st.download_get("ytmusic", "manual").is_some());
    assert!(st.audio_cache_get("manual").unwrap().pinned);
    assert!(!st.auto_download_enqueue(&track("few")).unwrap());
}

#[test]
fn disabled_sources_keep_complete_files_and_manual_promotion_protects_them() {
    let st = store();
    st.set(AUTO_FREQUENT_KEY, &true).unwrap();
    for _ in 0..3 {
        st.record_play(&track("song"), NOW).unwrap();
    }
    finish(&st, "song", true, 20);
    st.set(AUTO_FREQUENT_KEY, &false).unwrap();
    assert!(st.auto_download_candidates().unwrap().is_empty());
    assert_eq!(st.auto_download_usage(), 20);
    assert!(st.audio_cache_get("song").unwrap().pinned);
    st.download_enqueue(&track("song")).unwrap();
    assert!(!st.download_get("ytmusic", "song").unwrap().automatic);
    assert!(st.auto_download_remove(&track("song")).unwrap().is_none());
}

#[test]
fn reconcile_candidates_and_enqueue_are_idempotent() {
    let st = store();
    st.set(AUTO_LIKED_KEY, &true).unwrap();
    let t = track("liked");
    st.like(&t).unwrap();
    let list = st.create_playlist("auto", None).unwrap();
    st.set_playlist_auto_download(list, true).unwrap();
    st.add_to_playlist(list, &[t.clone(), track("new")])
        .unwrap();
    let candidates = st.auto_download_candidates().unwrap();
    assert_eq!(candidates.len(), 2);
    for t in &candidates {
        assert!(st.auto_download_enqueue(t).unwrap());
        assert!(!st.auto_download_enqueue(t).unwrap());
    }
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
