mod common;
use common::track;
use flowy_store::Store;

#[test]
fn plays_recent_and_since() {
    let s = Store::open_in_memory().unwrap();
    s.record_play(&track("a"), 100).unwrap();
    s.record_play(&track("b"), 200).unwrap();
    let r = s.recent_plays(10).unwrap();
    assert_eq!(r[0].0.id, "b");
    assert_eq!(r[0].1, 200);
    assert_eq!(s.recent_plays(1).unwrap().len(), 1);
    let since = s.played_since(150).unwrap();
    assert!(since.contains("ytmusic:b") && !since.contains("ytmusic:a"));
}

#[test]
fn searches_dedupe_and_cap() {
    let s = Store::open_in_memory().unwrap();
    s.add_search("a").unwrap();
    s.add_search("b").unwrap();
    s.add_search("a").unwrap();
    assert_eq!(s.recent_searches().unwrap(), ["a", "b"]);
    for i in 0..25 {
        s.add_search(&format!("q{i}")).unwrap();
    }
    let r = s.recent_searches().unwrap();
    assert_eq!(r.len(), 20);
    assert_eq!(r[0], "q24");
    assert_eq!(r[19], "q5");
    s.clear_searches().unwrap();
    assert!(s.recent_searches().unwrap().is_empty());
}
