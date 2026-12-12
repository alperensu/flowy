mod common;
use common::track;
use flowy_store::{LibrarySort, PinKind, Store};
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

#[test]
fn like_unlike_and_order() {
    let s = Store::open_in_memory().unwrap();
    s.like(&track("a")).unwrap();
    s.like(&track("b")).unwrap();
    s.like(&track("a")).unwrap(); // liking again keeps the position
    assert!(s.is_liked("ytmusic", "a").unwrap());
    let ids: Vec<_> = s.liked().unwrap().into_iter().map(|t| t.id).collect();
    assert_eq!(ids, ["b", "a"]);
    s.unlike("ytmusic", "a").unwrap();
    assert!(!s.is_liked("ytmusic", "a").unwrap());
    assert_eq!(s.liked().unwrap().len(), 1);
}

#[test]
fn playlist_lifecycle() {
    let s = Store::open_in_memory().unwrap();
    let id = s.create_playlist("Yol", None).unwrap();
    s.add_to_playlist(id, &[track("a"), track("b"), track("c")])
        .unwrap();
    s.remove_from_playlist(id, 1).unwrap();
    let ids: Vec<_> = s
        .playlist_tracks(id)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["a", "c"]);
    s.add_to_playlist(id, &[track("d")]).unwrap();
    let ids: Vec<_> = s
        .playlist_tracks(id)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["a", "c", "d"]);
    assert!(s.remove_from_playlist(id, 9).is_err());
    s.rename_playlist(id, "Gece").unwrap();
    let pl = s.playlists().unwrap();
    assert_eq!(pl[0].name, "Gece");
    assert_eq!(pl[0].track_count, 3);
    s.delete_playlist(id).unwrap();
    assert!(s.playlists().unwrap().is_empty());
    assert!(s.playlist_tracks(id).unwrap().is_empty());
}

#[test]
fn playlist_batch_edits_are_atomic_and_undo_preserves_insertion_order() {
    let s = Store::open_in_memory().unwrap();
    let id = s.create_playlist("Yol", None).unwrap();
    s.add_to_playlist(id, &[track("a"), track("a"), track("b")])
        .unwrap();
    let original = s.playlist_entries(id).unwrap();
    let snapshot: Vec<_> = original.iter().map(|e| e.position).collect();
    assert!(
        s.remove_playlist_entries(id, &[snapshot[1], 99], None)
            .is_err()
    );
    assert_eq!(s.playlist_entries(id).unwrap(), original);

    let removed = s
        .remove_playlist_entries(id, &snapshot[1..], Some(&snapshot))
        .unwrap();
    assert!(
        s.remove_playlist_entries(id, &snapshot[..1], Some(&snapshot))
            .is_err()
    );
    s.add_to_playlist(id, &[track("c")]).unwrap();
    s.restore_playlist_entries(id, &removed).unwrap();
    let restored = s.playlist_entries(id).unwrap();
    assert_eq!(restored[..3], original);
    assert_eq!(restored[3].track.id, "c");
    assert!(restored[3].position > original[2].position);
}

#[test]
fn folders_and_sorting() {
    let t = Arc::new(AtomicI64::new(100));
    let clock = t.clone();
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    let f = s.create_folder("Klasör", None).unwrap();
    assert_eq!(s.folders().unwrap()[0].id, f);
    let b = s.create_playlist("b", None).unwrap();
    t.store(200, Ordering::SeqCst);
    let a = s.create_playlist("A", Some(f)).unwrap();
    t.store(300, Ordering::SeqCst);
    s.rename_playlist(b, "b2").unwrap();
    let names = |sort| -> Vec<String> {
        s.playlists_sorted(sort)
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect()
    };
    assert_eq!(names(LibrarySort::Recent), ["b2", "A"]);
    assert_eq!(names(LibrarySort::Alphabetical), ["A", "b2"]);
    assert_eq!(names(LibrarySort::Created), ["A", "b2"]);
    assert_eq!(
        s.playlists()
            .unwrap()
            .iter()
            .find(|p| p.id == a)
            .unwrap()
            .folder,
        Some(f)
    );
    s.move_playlist(a, None).unwrap();
    assert_eq!(
        s.playlists()
            .unwrap()
            .iter()
            .find(|p| p.id == a)
            .unwrap()
            .folder,
        None
    );
}

#[test]
fn pin_limit_is_four() {
    let s = Store::open_in_memory().unwrap();
    let p = s.create_playlist("x", None).unwrap();
    s.set_pinned(PinKind::Playlist, &p.to_string(), true)
        .unwrap();
    s.set_pinned(PinKind::Liked, "liked", true).unwrap();
    s.set_pinned(PinKind::Album, "al", true).unwrap();
    s.set_pinned(PinKind::Artist, "ar", true).unwrap();
    s.set_pinned(PinKind::Artist, "ar", true).unwrap(); // duplicate does not count
    assert!(s.set_pinned(PinKind::Artist, "ar2", true).is_err());
    assert_eq!(s.pinned().unwrap().len(), 4);
    assert!(s.playlists().unwrap()[0].pinned);
    s.set_pinned(PinKind::Artist, "ar", false).unwrap();
    s.set_pinned(PinKind::Artist, "ar2", true).unwrap();
    assert_eq!(s.pinned().unwrap().len(), 4);
}

#[test]
fn remove_first_of_many_keeps_order() {
    let s = Store::open_in_memory().unwrap();
    let id = s.create_playlist("p", None).unwrap();
    let tracks: Vec<_> = ["a", "b", "c", "d", "e"].iter().map(|i| track(i)).collect();
    s.add_to_playlist(id, &tracks).unwrap();
    s.remove_from_playlist(id, 0).unwrap();
    let ids: Vec<_> = s
        .playlist_tracks(id)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["b", "c", "d", "e"]);
    s.remove_from_playlist(id, 3).unwrap();
    s.remove_from_playlist(id, 0).unwrap();
    let ids: Vec<_> = s
        .playlist_tracks(id)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["c", "d"]);
}

#[test]
fn playlist_head_and_liked_count() {
    let s = Store::open_in_memory().unwrap();
    let id = s.create_playlist("Yol", None).unwrap();
    s.add_to_playlist(id, &[track("a"), track("b"), track("c")])
        .unwrap();
    let head: Vec<_> = s
        .playlist_head(id, 2)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(head, ["a", "b"]);
    assert!(s.playlist_head(id, 0).unwrap().is_empty());
    assert_eq!(s.liked_count().unwrap(), 0);
    s.like(&track("a")).unwrap();
    s.like(&track("b")).unwrap();
    assert_eq!(s.liked_count().unwrap(), 2);
}
