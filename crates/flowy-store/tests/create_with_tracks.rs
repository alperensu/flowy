mod common;
use common::track;
use flowy_store::Store;

#[test]
fn playlist_and_tracks_are_written_together() {
    let s = Store::open_in_memory().unwrap();
    let id = s
        .create_playlist_with_tracks("Liste", None, &[track("a"), track("b"), track("a")])
        .unwrap();
    let ids: Vec<_> = s
        .playlist_tracks(id)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["a", "b", "a"]);
}

#[test]
fn failed_insert_leaves_no_empty_playlist_behind() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let s = Store::open(&path).unwrap();
    // Başka bağlantıdan: şarkı eklemeyi her zaman düşüren bir tetikleyici.
    let other = rusqlite::Connection::open(&path).unwrap();
    other
        .execute_batch(
            "CREATE TRIGGER fail_insert BEFORE INSERT ON playlist_tracks
             BEGIN SELECT RAISE(ABORT, 'test'); END;",
        )
        .unwrap();
    assert!(
        s.create_playlist_with_tracks("Liste", None, &[track("a")])
            .is_err()
    );
    // Tek işlem geri alındı: liste satırı da yok.
    assert!(s.playlists().unwrap().is_empty());
}
