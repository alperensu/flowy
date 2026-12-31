//! Sürükleyip araya bırakma: yeni satırlar istenen satırın önüne girer, tek adımda geri alınır.

mod common;
use common::track;
use flowy_store::Store;

fn ids(s: &Store, id: i64) -> Vec<String> {
    s.playlist_tracks(id)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect()
}

#[test]
fn inserted_rows_land_before_the_named_row_and_undo_in_one_step() {
    let s = Store::open_in_memory().unwrap();
    let id = s
        .create_playlist_with_tracks("Liste", None, &[track("a"), track("b"), track("c")])
        .unwrap();
    let before = s.playlist_entries(id).unwrap()[1].entry_ref().unwrap();
    let added = s
        .insert_into_playlist(id, &[track("x"), track("y")], Some(&before))
        .unwrap();
    assert_eq!(ids(&s, id), ["a", "x", "y", "b", "c"]);
    s.remove_added_entries(id, &added).unwrap();
    assert_eq!(ids(&s, id), ["a", "b", "c"]);

    // Satır silinmişse (ya da verilmemişse) şarkılar kaybolmaz: sona eklenir.
    // (Yer değişti: satır referansı yeniden okunur.)
    let gone = s.playlist_entries(id).unwrap()[1].entry_ref().unwrap();
    s.remove_playlist_rows(id, std::slice::from_ref(&gone))
        .unwrap();
    s.insert_into_playlist(id, &[track("z")], Some(&gone))
        .unwrap();
    assert_eq!(ids(&s, id), ["a", "c", "z"]);
}
