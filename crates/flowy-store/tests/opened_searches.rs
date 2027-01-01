//! Aramadan açılanlar: en yeni başta, tekrarsız, sınırlı; tek tek ve topluca silinir.

use flowy_store::{OpenedSearch, Store};

fn item(id: &str) -> OpenedSearch {
    OpenedSearch {
        kind: "album".into(),
        id: id.into(),
        title: format!("Albüm {id}"),
        subtitle: String::new(),
        art_url: String::new(),
    }
}

#[test]
fn opened_items_are_newest_first_bounded_and_cleared_with_the_searches() {
    let s = Store::open_in_memory().unwrap();
    let ids =
        |s: &Store| -> Vec<String> { s.opened_searches().into_iter().map(|o| o.id).collect() };
    for i in 0..12 {
        s.add_opened_search(item(&i.to_string())).unwrap();
    }
    assert_eq!(ids(&s).len(), 8);
    s.add_opened_search(item("7")).unwrap();
    assert_eq!(ids(&s)[..3], ["7", "11", "10"]);
    assert_eq!(ids(&s).len(), 8);
    s.remove_opened_search("album", "11").unwrap();
    assert_eq!(ids(&s)[..2], ["7", "10"]);
    s.clear_searches().unwrap();
    assert!(ids(&s).is_empty());
}
