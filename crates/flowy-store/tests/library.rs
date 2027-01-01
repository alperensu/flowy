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
fn like_new_returns_only_what_this_call_added() {
    let s = Store::open_in_memory().unwrap();
    s.like(&track("a")).unwrap();
    // "a" was liked before and "b" is repeated in the batch: only "b" and "c" are new, once each.
    let added = s
        .like_new(&[track("a"), track("b"), track("b"), track("c")])
        .unwrap();
    let ids: Vec<_> = added.into_iter().map(|t| t.id).collect();
    assert_eq!(ids, ["b", "c"]);
    // A second identical call adds nothing, so an undo built from it removes nothing.
    assert!(s.like_new(&[track("b"), track("c")]).unwrap().is_empty());
    let liked: Vec<_> = s.liked().unwrap().into_iter().map(|t| t.id).collect();
    assert_eq!(liked, ["c", "b", "a"]);
    // Undo removes exactly what was added, in one go.
    s.unlike_many(&[track("b"), track("c")]).unwrap();
    let liked: Vec<_> = s.liked().unwrap().into_iter().map(|t| t.id).collect();
    assert_eq!(liked, ["a"]);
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

fn ids(s: &Store, id: i64) -> Vec<String> {
    s.playlist_tracks(id)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect()
}

#[test]
fn append_returns_entry_ids_that_undo_the_addition() {
    let s = Store::open_in_memory().unwrap();
    let id = s.create_playlist("Yol", None).unwrap();
    s.add_to_playlist(id, &[track("a")]).unwrap();
    let added = s.append_to_playlist(id, &[track("b"), track("c")]).unwrap();
    assert_eq!(added.len(), 2);
    assert_eq!(ids(&s, id), ["a", "b", "c"]);
    s.remove_added_entries(id, &added).unwrap();
    assert_eq!(ids(&s, id), ["a"]);
    assert!(s.append_to_playlist(id + 99, &[track("x")]).is_err());
}

#[test]
fn reorder_permutes_positions_and_keeps_the_key_set() {
    let s = Store::open_in_memory().unwrap();
    let id = s.create_playlist("Yol", None).unwrap();
    s.add_to_playlist(id, &[track("a"), track("b"), track("c"), track("d")])
        .unwrap();
    let before: Vec<i64> = s
        .playlist_entries(id)
        .unwrap()
        .iter()
        .map(|e| e.position)
        .collect();
    // d, a, b, c
    let order = [before[3], before[0], before[1], before[2]];
    s.reorder_playlist(id, &order).unwrap();
    assert_eq!(ids(&s, id), ["d", "a", "b", "c"]);
    let after: Vec<i64> = s
        .playlist_entries(id)
        .unwrap()
        .iter()
        .map(|e| e.position)
        .collect();
    assert_eq!(after, before);
    // A stale order (missing or unknown positions) changes nothing.
    assert!(s.reorder_playlist(id, &before[..3]).is_err());
    assert!(s.reorder_playlist(id, &[99, 98, 97, 96]).is_err());
    assert_eq!(ids(&s, id), ["d", "a", "b", "c"]);
    // New rows still go to the end after a reorder.
    s.add_to_playlist(id, &[track("e")]).unwrap();
    assert_eq!(ids(&s, id), ["d", "a", "b", "c", "e"]);
}

#[test]
fn sidebar_order_is_saved_and_new_playlists_show_first() {
    let t = Arc::new(AtomicI64::new(100));
    let clock = t.clone();
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    let a = s.create_playlist("A", None).unwrap();
    t.store(200, Ordering::SeqCst);
    let b = s.create_playlist("B", None).unwrap();
    t.store(300, Ordering::SeqCst);
    let c = s.create_playlist("C", None).unwrap();
    let names = || -> Vec<String> {
        s.sidebar_playlists()
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect()
    };
    // No saved order: recent first.
    assert_eq!(names(), ["C", "B", "A"]);
    s.set_sidebar_order(&[a, c, b]).unwrap();
    assert_eq!(names(), ["A", "C", "B"]);
    // Editing a playlist no longer moves it.
    t.store(400, Ordering::SeqCst);
    s.add_to_playlist(b, &[track("x")]).unwrap();
    assert_eq!(names(), ["A", "C", "B"]);
    t.store(500, Ordering::SeqCst);
    s.create_playlist("D", None).unwrap();
    assert_eq!(names(), ["D", "A", "C", "B"]);
    // The library sort is unaffected.
    assert_eq!(
        s.playlists_sorted(LibrarySort::Recent).unwrap()[1].name,
        "B"
    );
}

#[test]
fn sidebar_section_reorder_keeps_pinned_playlists_in_their_slots() {
    let t = Arc::new(AtomicI64::new(100));
    let clock = t.clone();
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    let id = |name: &str, at: i64| {
        t.store(at, Ordering::SeqCst);
        s.create_playlist(name, None).unwrap()
    };
    let (a, b, c, d) = (id("A", 100), id("B", 200), id("C", 300), id("D", 400));
    let names = |s: &Store| -> Vec<String> {
        s.sidebar_playlists()
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect()
    };
    assert_eq!(names(&s), ["D", "C", "B", "A"]);
    // C is pinned; the unpinned section (D, B, A) is dragged: A to the top.
    let before = s.reorder_sidebar_section(&[a, d, b]).unwrap();
    assert_eq!(before, [d, c, b, a]);
    // C kept its second slot, the others took the new order.
    assert_eq!(names(&s), ["A", "C", "D", "B"]);
    // Unpinning C later returns it to where it was, not to the top.
    s.set_sidebar_order(&before).unwrap();
    assert_eq!(names(&s), ["D", "C", "B", "A"]);
    // Unknown ids are ignored and a playlist created later still shows first.
    s.reorder_sidebar_section(&[999, b, d]).unwrap();
    assert_eq!(names(&s), ["B", "C", "D", "A"]);
    t.store(500, Ordering::SeqCst);
    s.create_playlist("E", None).unwrap();
    assert_eq!(names(&s), ["E", "B", "C", "D", "A"]);
}

#[test]
fn pin_order_is_saved_and_new_pins_come_last() {
    let s = Store::open_in_memory().unwrap();
    s.set_pinned(PinKind::Album, "al", true).unwrap();
    s.set_pinned(PinKind::Artist, "ar", true).unwrap();
    s.set_pinned(PinKind::Playlist, "7", true).unwrap();
    let keys =
        |s: &Store| -> Vec<String> { s.pinned().unwrap().into_iter().map(|(_, k)| k).collect() };
    // No saved order: pin order.
    assert_eq!(keys(&s), ["al", "ar", "7"]);
    s.set_pin_order(&[
        (PinKind::Playlist, "7".into()),
        (PinKind::Artist, "ar".into()),
        (PinKind::Album, "al".into()),
    ])
    .unwrap();
    assert_eq!(keys(&s), ["7", "ar", "al"]);
    // A pin added later goes after the ordered ones; unknown entries are ignored.
    s.set_pinned(PinKind::Album, "new", true).unwrap();
    assert_eq!(keys(&s), ["7", "ar", "al", "new"]);
    s.set_pin_order(&[
        (PinKind::Album, "gone".into()),
        (PinKind::Album, "new".into()),
        (PinKind::Album, "al".into()),
    ])
    .unwrap();
    assert_eq!(keys(&s), ["new", "al", "ar", "7"]);
    // Unpinning drops it; the rest keep their order.
    s.set_pinned(PinKind::Album, "new", false).unwrap();
    assert_eq!(keys(&s), ["al", "ar", "7"]);
}

#[test]
fn played_sources_are_ordered_by_last_play_and_pruned() {
    let t = Arc::new(AtomicI64::new(100));
    let clock = t.clone();
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    let keys = |s: &Store| -> Vec<String> {
        s.played_sources()
            .unwrap()
            .into_iter()
            .map(|p| format!("{}:{}", p.kind, p.key))
            .collect()
    };
    assert!(keys(&s).is_empty());
    s.touch_played_source("album", "a1", "Albüm", "Albüm • X", "http://art/1")
        .unwrap();
    t.store(200, Ordering::SeqCst);
    s.touch_played_source("local", "3", "", "", "").unwrap();
    // Same clock tick: the later play is still on top.
    s.touch_played_source("playlist", "PL1", "Liste", "Çalma listesi", "")
        .unwrap();
    assert_eq!(keys(&s), ["playlist:PL1", "local:3", "album:a1"]);
    // Playing an old one again moves it to the top and keeps its stored title and art.
    s.touch_played_source("album", "a1", "", "", "").unwrap();
    assert_eq!(keys(&s), ["album:a1", "playlist:PL1", "local:3"]);
    let top = &s.played_sources().unwrap()[0];
    assert_eq!(
        (
            top.title.as_str(),
            top.subtitle.as_str(),
            top.art_url.as_str()
        ),
        ("Albüm", "Albüm • X", "http://art/1")
    );
    // The row on top stays put on repeat, without the clock running ahead.
    let at = top.played_at;
    s.touch_played_source("album", "a1", "", "", "").unwrap();
    assert_eq!(s.played_sources().unwrap()[0].played_at, at);
    // Pruned to the newest 200.
    for i in 0..(flowy_store::MAX_PLAYED_SOURCES + 20) {
        t.store(1000 + i, Ordering::SeqCst);
        s.touch_played_source("album", &format!("m{i}"), "t", "", "")
            .unwrap();
    }
    let all = s.played_sources().unwrap();
    assert_eq!(all.len() as i64, flowy_store::MAX_PLAYED_SOURCES);
    assert_eq!(
        all[0].key,
        format!("m{}", flowy_store::MAX_PLAYED_SOURCES + 19)
    );
    assert!(all.iter().all(|p| p.key != "a1" && p.key != "PL1"));
}

#[test]
fn listens_are_counted_only_for_recorded_sources() {
    let s = Store::open_in_memory().unwrap();
    s.count_source_play("album", "a").unwrap();
    assert!(s.played_sources().unwrap().is_empty());
    s.touch_played_source("album", "a", "Albüm", "", "")
        .unwrap();
    assert_eq!(s.played_sources().unwrap()[0].plays, 0);
    s.count_source_play("album", "a").unwrap();
    s.count_source_play("album", "a").unwrap();
    // Yeniden çalmak sayıyı sıfırlamaz.
    s.touch_played_source("album", "a", "", "", "").unwrap();
    assert_eq!(s.played_sources().unwrap()[0].plays, 2);
}

#[test]
fn the_order_keeps_its_counts_until_refreshed() {
    let s = Store::open_in_memory().unwrap();
    s.touch_played_source("album", "a", "Albüm", "", "")
        .unwrap();
    let key = ("album".to_string(), "a".to_string());
    assert_eq!(s.source_stats().unwrap()[&key].0, 0);
    s.count_source_play("album", "a").unwrap();
    assert_eq!(s.source_stats().unwrap()[&key].0, 0);
    assert!(s.refresh_source_stats().unwrap());
    assert_eq!(s.source_stats().unwrap()[&key].0, 1);
    assert!(!s.refresh_source_stats().unwrap());
}

#[test]
fn clearing_statistics_zeroes_the_listen_counts_and_keeps_the_play_times() {
    let s = Store::open_in_memory().unwrap();
    s.touch_played_source("album", "a", "Albüm", "", "")
        .unwrap();
    s.count_source_play("album", "a").unwrap();
    let at = s.played_sources().unwrap()[0].played_at;
    s.clear_listen_events().unwrap();
    let all = s.played_sources().unwrap();
    assert_eq!((all[0].plays, all[0].played_at), (0, at));
}

#[test]
fn clearing_the_history_removes_the_played_sources_and_nothing_else() {
    let s = Store::open_in_memory().unwrap();
    let list = s.create_playlist("Kalan", None).unwrap();
    s.set_pinned(PinKind::Album, "al", true).unwrap();
    s.touch_played_source("artist", "UC1", "Sanatçı", "", "http://art")
        .unwrap();
    s.count_source_play("artist", "UC1").unwrap();
    assert_eq!(s.source_stats().unwrap().len(), 1);
    s.clear_history().unwrap();
    assert!(s.played_sources().unwrap().is_empty());
    assert!(s.source_stats().unwrap().is_empty());
    assert_eq!(s.playlists().unwrap()[0].id, list);
    assert_eq!(s.pinned().unwrap().len(), 1);
}

#[test]
fn a_new_count_waits_until_it_is_adopted() {
    let s = Store::open_in_memory().unwrap();
    s.touch_played_source("album", "a", "Albüm", "", "")
        .unwrap();
    let key = ("album".to_string(), "a".to_string());
    assert_eq!(s.source_stats().unwrap()[&key].0, 0);
    s.count_source_play("album", "a").unwrap();
    let pending = s.pending_source_stats().unwrap().expect("değişti");
    assert_eq!(s.source_stats().unwrap()[&key].0, 0);
    s.adopt_source_stats(pending);
    assert_eq!(s.source_stats().unwrap()[&key].0, 1);
    assert!(s.pending_source_stats().unwrap().is_none());
}

#[test]
fn an_oversized_source_is_not_kept_and_counts_saturate() {
    let s = Store::open_in_memory().unwrap();
    s.touch_played_source("album", &"k".repeat(257), "Ad", "", "")
        .unwrap();
    assert!(s.played_sources().unwrap().is_empty());
    s.touch_played_source("album", "a", &"t".repeat(1025), "alt", &"u".repeat(4097))
        .unwrap();
    let row = &s.played_sources().unwrap()[0];
    assert_eq!(
        (
            row.title.as_str(),
            row.subtitle.as_str(),
            row.art_url.as_str()
        ),
        ("", "alt", "")
    );
}

#[test]
fn pruning_keeps_the_most_listened_sources() {
    let t = Arc::new(AtomicI64::new(100));
    let clock = t.clone();
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    s.touch_played_source("local", "7", "", "", "").unwrap();
    s.count_source_play("local", "7").unwrap();
    s.touch_played_source("album", "silent", "t", "", "")
        .unwrap();
    for i in 0..(flowy_store::MAX_PLAYED_SOURCES + 5) {
        t.store(1000 + i, Ordering::SeqCst);
        s.touch_played_source("album", &format!("m{i}"), "t", "", "")
            .unwrap();
    }
    let all = s.played_sources().unwrap();
    assert_eq!(all.len() as i64, flowy_store::MAX_PLAYED_SOURCES + 1);
    assert!(all.iter().any(|p| p.key == "7" && p.plays == 1));
    assert!(all.iter().all(|p| p.key != "silent"));
}

#[test]
fn playlist_entries_record_when_they_were_added_and_undo_keeps_it() {
    let t = Arc::new(AtomicI64::new(100));
    let clock = t.clone();
    let s = Store::open_in_memory()
        .unwrap()
        .with_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    let id = s.create_playlist("L", None).unwrap();
    s.add_to_playlist(id, &[track("a"), track("b")]).unwrap();
    t.store(250, Ordering::SeqCst);
    s.add_to_playlist(id, &[track("c")]).unwrap();
    let times = |s: &Store| -> Vec<Option<i64>> {
        s.playlist_entries(id)
            .unwrap()
            .iter()
            .map(|e| e.added_at)
            .collect()
    };
    assert_eq!(times(&s), [Some(100), Some(100), Some(250)]);
    // Remove and undo: the original time returns, not the undo time.
    let entries = s.playlist_entries(id).unwrap();
    t.store(900, Ordering::SeqCst);
    let removed = s
        .remove_playlist_entries(id, &[entries[0].position], None)
        .unwrap();
    s.restore_playlist_entries(id, &removed).unwrap();
    assert_eq!(times(&s), [Some(100), Some(100), Some(250)]);
}

#[test]
fn folders_nest_up_to_three_levels() {
    use flowy_store::{MAX_FOLDER_DEPTH, folder_depth, folder_path};
    let s = Store::open_in_memory().unwrap();
    let a = s.create_folder("A", None).unwrap();
    let b = s.create_folder("B", Some(a)).unwrap();
    let c = s.create_folder("C", Some(b)).unwrap();
    assert_eq!(MAX_FOLDER_DEPTH, 3);
    let all = s.folders().unwrap();
    assert_eq!(folder_depth(&all, a), 1);
    assert_eq!(folder_depth(&all, c), 3);
    assert_eq!(folder_depth(&all, 999), 0);
    assert_eq!(folder_path(&all, c), ["A", "B", "C"]);
    assert_eq!(all.iter().find(|f| f.id == c).unwrap().parent, Some(b));
    // A fourth level and a missing parent are refused; nothing is created.
    assert!(s.create_folder("D", Some(c)).is_err());
    assert!(s.create_folder("X", Some(999)).is_err());
    assert_eq!(s.folders().unwrap().len(), 3);
    // Siblings are fine.
    s.create_folder("B2", Some(a)).unwrap();
}

#[test]
fn undoing_a_list_edit_keeps_the_shared_account_row_ids() {
    let s = Store::open_in_memory().unwrap();
    let id = s.create_playlist("Liste", None).unwrap();
    s.add_to_playlist(id, &[track("a"), track("b"), track("c")])
        .unwrap();
    let before = s.playlist_entries(id).unwrap();
    assert!(before.iter().all(|e| e.entry_uid.is_some()));
    // Remove "b" through the checked replace, then put the old list back (undo).
    let without_b: Vec<_> = before
        .iter()
        .filter(|e| e.track.id != "b")
        .cloned()
        .collect();
    s.replace_playlist_entries_checked(id, &before, &without_b)
        .unwrap();
    let middle = s.playlist_entries(id).unwrap();
    s.replace_playlist_entries_checked(id, &middle, &before)
        .unwrap();
    let after = s.playlist_entries(id).unwrap();
    let uids = |v: &[flowy_store::PlaylistEntry]| {
        v.iter().map(|e| e.entry_uid.clone()).collect::<Vec<_>>()
    };
    assert_eq!(uids(&after), uids(&before));
}

#[test]
fn opened_searches_full_of_escapes_stay_readable() {
    let s = Store::open_in_memory().unwrap();
    for i in 0..8 {
        s.add_opened_search(flowy_store::OpenedSearch {
            kind: "album".into(),
            id: format!("id{i}"),
            title: "\u{1}".repeat(1024),
            subtitle: "\u{1}".repeat(1024),
            art_url: "\u{1}".repeat(4096),
        })
        .unwrap();
    }
    let all = s.opened_searches();
    assert!(!all.is_empty());
    assert_eq!(all[0].id, "id7");
}
