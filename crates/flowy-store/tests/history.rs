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
    s.remove_search("q24").unwrap();
    assert_eq!(s.recent_searches().unwrap()[0], "q23");
    s.remove_search("olmayan").unwrap();
    assert_eq!(s.recent_searches().unwrap().len(), 19);
    s.add_search_with_limit("latest", 15).unwrap();
    assert_eq!(s.recent_searches().unwrap().len(), 15);
    assert_eq!(s.recent_searches().unwrap()[0], "latest");
    s.clear_searches().unwrap();
    assert!(s.recent_searches().unwrap().is_empty());
}

#[test]
fn history_retention_and_clear() {
    let s = Store::open_in_memory().unwrap();
    for i in 0..10_005 {
        s.record_play(&track(&format!("t{i}")), i).unwrap();
    }
    let all = s.recent_plays(usize::MAX).unwrap();
    assert_eq!(all.len(), 10_000);
    assert_eq!(all[0].0.id, "t10004");
    assert_eq!(all[9_999].0.id, "t5");
    s.clear_history().unwrap();
    assert!(s.recent_plays(10).unwrap().is_empty());
    s.record_play(&track("x"), 1).unwrap();
    assert_eq!(s.recent_plays(10).unwrap().len(), 1);
}

#[test]
fn history_cursor_and_removal_distinguish_plays_in_the_same_second() {
    let s = Store::open_in_memory().unwrap();
    s.record_play(&track("a"), 100).unwrap();
    s.record_play(&track("a"), 100).unwrap();
    let first = s.play_history(None, 1).unwrap().remove(0);
    let second = s
        .play_history(Some((first.2, first.0)), 1)
        .unwrap()
        .remove(0);
    assert!(first.0 > second.0);
    s.remove_play(first.0).unwrap();
    assert_eq!(s.play_history(None, 10).unwrap(), vec![second]);
}

#[test]
fn track_block_is_scoped_to_provider_and_id() {
    let s = Store::open_in_memory().unwrap();
    let a = track("a");
    let mut other = a.clone();
    other.provider = "other".into();
    s.block_track(&a).unwrap();
    s.block_track(&a).unwrap();
    s.block_track(&other).unwrap();
    s.unblock_track(&a.provider, &a.id).unwrap();
    assert_eq!(s.blocked_tracks().unwrap(), vec![other]);
}
