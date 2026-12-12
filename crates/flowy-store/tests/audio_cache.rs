use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use flowy_plugin_api::{ArtistRef, Track};
use flowy_store::{CollectionKind, DownloadState, Store};

fn clocked() -> (Store, Arc<AtomicI64>) {
    let now = Arc::new(AtomicI64::new(1_000_000));
    let n = now.clone();
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(move || n.load(Ordering::SeqCst)));
    (s, now)
}

fn track(id: &str) -> Track {
    Track {
        provider: "ytmusic".into(),
        id: id.into(),
        title: format!("Şarkı {id}"),
        artists: vec![ArtistRef {
            id: None,
            name: "Sanatçı".into(),
        }],
        album: None,
        duration_ms: Some(180_000),
        thumbnails: vec![],
        explicit: false,
        view_count: None,
    }
}

fn add(s: &Store, stem: &str, id: &str, bytes: u64) {
    s.audio_cache_register(stem, "ytmusic", id, "140", bytes, Some(-7.5))
        .unwrap();
    assert!(s.audio_cache_complete(stem, bytes).unwrap());
}

#[test]
fn index_register_complete_find_and_usage() {
    let (s, _) = clocked();
    s.audio_cache_register("p1", "ytmusic", "a", "140", 100, None)
        .unwrap();
    assert!(
        s.audio_cache_find("ytmusic", "a").is_none(),
        "partial is not playable"
    );
    assert!(s.audio_cache_complete("p1", 100).unwrap());
    assert!(!s.audio_cache_complete("missing", 1).unwrap());
    let r = s.audio_cache_find("ytmusic", "a").unwrap();
    assert_eq!((r.stem.as_str(), r.bytes, r.complete), ("p1", 100, true));
    // Re-registering keeps state; a pinned second format wins the lookup.
    s.audio_cache_register("p1", "ytmusic", "a", "140", 100, Some(-3.0))
        .unwrap();
    assert!(s.audio_cache_get("p1").unwrap().complete);
    assert_eq!(s.audio_cache_get("p1").unwrap().loudness_db, Some(-3.0));
    add(&s, "p2", "a", 50);
    s.audio_cache_set_pinned("p2", true).unwrap();
    assert_eq!(s.audio_cache_find("ytmusic", "a").unwrap().stem, "p2");
    let u = s.audio_cache_usage();
    assert_eq!((u.cached_bytes, u.pinned_bytes, u.entries), (100, 50, 2));
}

#[test]
fn eviction_is_lru_weighted_by_plays_and_spares_pinned_and_active() {
    let (s, now) = clocked();
    add(&s, "old", "a", 100);
    now.fetch_add(10, Ordering::SeqCst);
    add(&s, "fav", "b", 100);
    now.fetch_add(10, Ordering::SeqCst);
    add(&s, "new", "c", 100);
    add(&s, "dl", "d", 100);
    s.audio_cache_set_pinned("dl", true).unwrap();
    // "fav" was played a lot two days ago: its plays outweigh the recency of "new".
    now.fetch_add(1000, Ordering::SeqCst);
    for _ in 0..5 {
        s.audio_cache_touch("fav").unwrap();
    }
    now.fetch_add(2 * 86400, Ordering::SeqCst);
    s.audio_cache_touch("new").unwrap();
    // Unpinned total 300, cap 150: two go, least valuable first; pinned never counted.
    assert_eq!(s.audio_cache_evict_plan(150, &[]), vec!["old", "new"]);
    assert_eq!(s.audio_cache_evict_plan(300, &[]), Vec::<String>::new());
    // A file in use is skipped; the next candidate goes instead.
    assert_eq!(s.audio_cache_evict_plan(200, &["old".into()]), vec!["new"]);
    // Entries of a pending download are never evicted.
    s.download_enqueue(&track("a")).unwrap();
    assert_eq!(s.audio_cache_evict_plan(0, &[]), vec!["new", "fav"]);
    assert!(!s.audio_cache_evict_plan(0, &[]).contains(&"dl".to_string()));
}

#[test]
fn download_state_machine() {
    let (s, _) = clocked();
    assert!(s.download_enqueue(&track("x")).unwrap());
    assert!(s.download_enqueue(&track("y")).unwrap());
    assert!(
        !s.download_enqueue(&track("x")).unwrap(),
        "queued stays queued"
    );
    // Claims are FIFO and exclusive.
    assert_eq!(s.download_claim_next().unwrap().id, "x");
    assert_eq!(s.download_claim_next().unwrap().id, "y");
    assert!(s.download_claim_next().is_none());
    s.download_progress("ytmusic", "x", 10, Some(100)).unwrap();
    let r = s.download_get("ytmusic", "x").unwrap();
    assert_eq!(
        (r.state, r.bytes_done, r.bytes_total),
        (DownloadState::Downloading, 10, Some(100))
    );
    s.download_set_state("ytmusic", "y", DownloadState::Failed, Some("Disk dolu"))
        .unwrap();
    assert_eq!(
        s.download_get("ytmusic", "y").unwrap().error.as_deref(),
        Some("Disk dolu")
    );
    // A failed download is queued again on request.
    assert!(s.download_enqueue(&track("y")).unwrap());
    assert_eq!(
        s.download_get("ytmusic", "y").unwrap().state,
        DownloadState::Queued
    );
    // Restart: running downloads go back to the queue.
    s.downloads_requeue_running().unwrap();
    assert_eq!(
        s.download_get("ytmusic", "x").unwrap().state,
        DownloadState::Queued
    );
    // Pause all / resume all.
    let paused = s
        .download_move_all(DownloadState::Queued, DownloadState::Paused)
        .unwrap();
    assert_eq!(paused.len(), 2);
    assert!(s.download_claim_next().is_none());
    s.download_move_all(DownloadState::Paused, DownloadState::Queued)
        .unwrap();
    // Finishing pins the cache entry atomically; done is not re-queued.
    add(&s, "sx", "x", 100);
    assert!(s.download_finish("ytmusic", "x", "sx", 100).unwrap());
    assert!(s.audio_cache_get("sx").unwrap().pinned);
    assert!(!s.download_enqueue(&track("x")).unwrap());
    let done = s.downloaded_tracks().unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].title, "Şarkı x");
    // Removing unpins (the file becomes ordinary, evictable cache).
    let removed = s.download_remove("ytmusic", "x").unwrap().unwrap();
    assert_eq!(removed.stem.as_deref(), Some("sx"));
    assert!(!s.audio_cache_get("sx").unwrap().pinned);
    assert!(s.downloaded_tracks().unwrap().is_empty());
}

#[test]
fn collections_queue_tracks_and_report_orphans() {
    let (s, _) = clocked();
    let a = [track("1"), track("2"), track("3")];
    s.download_collection_add(CollectionKind::Playlist, "PL1", "Liste", &a)
        .unwrap();
    s.download_collection_add(CollectionKind::Album, "AL1", "Albüm", &a[2..])
        .unwrap();
    assert!(s.download_collection_exists(CollectionKind::Playlist, "PL1"));
    assert_eq!(s.downloads_list().unwrap().len(), 3);
    let cols = s.download_collections().unwrap();
    assert_eq!(cols.len(), 2);
    let pl = cols.iter().find(|c| c.id == "PL1").unwrap();
    assert_eq!((pl.track_count, pl.done_count), (3, 0));
    let orphans = s
        .download_collection_remove(CollectionKind::Playlist, "PL1")
        .unwrap();
    // Track 3 is still part of the album.
    assert_eq!(
        orphans,
        vec![
            ("ytmusic".to_string(), "1".to_string()),
            ("ytmusic".to_string(), "2".to_string())
        ]
    );
    assert!(!s.download_collection_exists(CollectionKind::Playlist, "PL1"));
}

#[test]
fn downloaded_collection_detail_reads_title_and_tracks_in_order_from_the_store() {
    let (s, _) = clocked();
    let a = [track("3"), track("1"), track("2")];
    s.download_collection_add(CollectionKind::Album, "AL1", "Albüm", &a)
        .unwrap();
    let (title, tracks) = s
        .download_collection_detail(CollectionKind::Album, "AL1")
        .unwrap();
    assert_eq!(title, "Albüm");
    assert_eq!(tracks, a.to_vec());
    assert!(
        s.download_collection_detail(CollectionKind::Playlist, "AL1")
            .is_none()
    );
}
