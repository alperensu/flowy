mod common;

use std::collections::HashSet;

use common::track;
use flowy_core::{Queue, QueueSource, RepeatMode};

fn ids(ts: &[flowy_plugin_api::Track]) -> Vec<String> {
    ts.iter().map(|t| t.id.clone()).collect()
}

fn ctx(q: &mut Queue, n: usize, start: usize) {
    let tracks = (0..n).map(|i| track(&format!("t{i}"))).collect();
    q.set_context(tracks, start, QueueSource::Search);
}

#[test]
fn context_plays_in_order_and_manual_tracks_come_first() {
    let mut q = Queue::new();
    ctx(&mut q, 4, 1);
    assert_eq!(q.current().unwrap().id, "t1");
    q.add_last(track("m2"));
    q.add_next(track("m1"));
    assert_eq!(ids(&q.upcoming()), ["m1", "m2", "t2", "t3"]);
    let order: Vec<String> = std::iter::from_fn(|| q.next()).map(|t| t.id).collect();
    assert_eq!(order, ["m1", "m2", "t2", "t3"]);
    assert_eq!(q.next(), None);
    assert_eq!(q.current().unwrap().id, "t3");
}

#[test]
fn group_move_keeps_selection_order_across_the_manual_boundary() {
    let mut q = Queue::new();
    ctx(&mut q, 5, 0);
    for id in ["m1", "m2", "m3"] {
        q.add_last(track(id));
    }
    q.move_upcoming_group(&[2, 4], 2, 1);
    assert_eq!(q.manual_len(), 4);
    assert_eq!(
        ids(&q.upcoming()),
        ["m1", "m3", "t2", "m2", "t1", "t3", "t4"]
    );
    q.move_upcoming_group(&[1, 2], 2, 6);
    assert_eq!(q.manual_len(), 2);
    assert_eq!(
        ids(&q.upcoming()),
        ["m1", "m2", "t1", "t3", "t4", "m3", "t2"]
    );
    q.remove_upcoming_group(&[0, 3, 3, usize::MAX]);
    assert_eq!(ids(&q.upcoming()), ["m2", "t1", "t4", "m3", "t2"]);
    assert_eq!(q.current().unwrap().id, "t0");
}

#[test]
fn repeat_one_returns_the_same_track() {
    let mut q = Queue::new();
    ctx(&mut q, 3, 0);
    q.set_repeat(RepeatMode::One);
    assert_eq!(q.next().unwrap().id, "t0");
    assert_eq!(q.next().unwrap().id, "t0");
    assert_eq!(q.peek_next().unwrap().id, "t0");
}

#[test]
fn repeat_all_wraps_and_off_ends() {
    let mut q = Queue::new();
    ctx(&mut q, 2, 0);
    assert_eq!(q.next().unwrap().id, "t1");
    assert_eq!(q.next(), None);
    q.set_repeat(RepeatMode::All);
    assert_eq!(q.next().unwrap().id, "t0");
    assert_eq!(q.next().unwrap().id, "t1");
}

#[test]
fn prev_goes_back_and_next_returns_forward() {
    let mut q = Queue::new();
    ctx(&mut q, 3, 0);
    q.next();
    q.next();
    assert_eq!(q.prev().unwrap().id, "t1");
    assert_eq!(q.next().unwrap().id, "t2");
    assert_eq!(q.prev().unwrap().id, "t1");
    assert_eq!(q.prev().unwrap().id, "t0");
    assert_eq!(q.prev(), None);
    assert_eq!(q.current().unwrap().id, "t0");
}

#[test]
fn prev_over_a_manual_track_keeps_it_queued() {
    let mut q = Queue::new();
    ctx(&mut q, 3, 0);
    q.add_next(track("m"));
    assert_eq!(q.next().unwrap().id, "m");
    assert_eq!(q.next().unwrap().id, "t1");
    assert_eq!(q.prev().unwrap().id, "m");
    assert_eq!(q.next().unwrap().id, "t1");
    assert_eq!(q.prev().unwrap().id, "m");
    assert_eq!(q.prev().unwrap().id, "t0");
    assert_eq!(q.next().unwrap().id, "m");
}

#[test]
fn remove_move_and_clear_upcoming() {
    let mut q = Queue::new();
    ctx(&mut q, 5, 0);
    q.add_last(track("m"));
    assert_eq!(ids(&q.upcoming()), ["m", "t1", "t2", "t3", "t4"]);
    q.remove_upcoming(2);
    assert_eq!(ids(&q.upcoming()), ["m", "t1", "t3", "t4"]);
    q.move_upcoming(3, 1);
    assert_eq!(ids(&q.upcoming()), ["m", "t4", "t1", "t3"]);
    // Context track moved into the manual section, manual one into the context section.
    q.move_upcoming(0, 3);
    assert_eq!(ids(&q.upcoming()), ["t4", "t1", "t3", "m"]);
    q.clear_upcoming();
    assert!(q.upcoming().is_empty());
    assert_eq!(q.next(), None);
}

#[test]
fn shuffle_keeps_current_first_and_is_reversible() {
    let mut q = Queue::with_seed(7);
    ctx(&mut q, 10, 3);
    q.set_shuffle(true, &HashSet::new());
    assert_eq!(q.current().unwrap().id, "t3");
    let mut seen: Vec<String> = ids(&q.upcoming());
    assert_eq!(seen.len(), 9);
    seen.sort();
    assert!(!seen.contains(&"t3".to_string()));
    q.set_shuffle(false, &HashSet::new());
    assert_eq!(ids(&q.upcoming()), ["t4", "t5", "t6", "t7", "t8", "t9"]);
}

#[test]
fn shuffle_pushes_recent_tracks_to_the_end() {
    let recent: HashSet<String> = ["fake:t1", "fake:t2"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut q = Queue::with_seed(1);
    ctx(&mut q, 6, 0);
    q.set_shuffle(true, &recent);
    let up = ids(&q.upcoming());
    let tail: HashSet<&str> = up[up.len() - 2..].iter().map(|s| s.as_str()).collect();
    assert_eq!(tail, ["t1", "t2"].into_iter().collect());
}

#[test]
fn skip_advances_even_under_repeat_one() {
    let mut q = Queue::new();
    ctx(&mut q, 3, 0);
    q.set_repeat(RepeatMode::One);
    assert_eq!(q.skip().unwrap().id, "t1");
    assert_eq!(q.repeat(), RepeatMode::One);
    assert_eq!(q.next().unwrap().id, "t1");
}

#[test]
fn removed_and_cleared_tracks_do_not_return_when_shuffle_toggles() {
    let mut q = Queue::with_seed(3);
    ctx(&mut q, 6, 0);
    q.remove_upcoming(0); // t1
    q.set_shuffle(true, &HashSet::new());
    assert!(!ids(&q.upcoming()).contains(&"t1".to_string()));
    q.set_shuffle(false, &HashSet::new());
    assert_eq!(ids(&q.upcoming()), ["t2", "t3", "t4", "t5"]);
    q.clear_upcoming();
    q.set_shuffle(true, &HashSet::new());
    assert!(q.upcoming().is_empty());
}

fn queue_with_manual() -> Queue {
    let mut q = Queue::with_seed(1);
    ctx(&mut q, 6, 0);
    q.add_last(track("m1"));
    q.add_last(track("m2"));
    q.add_last(track("m3"));
    q
}

#[test]
fn undo_restores_exact_positions_when_the_queue_is_unchanged() {
    let mut q = queue_with_manual();
    let before = q.upcoming();
    let indices = [1, 2, 4, 7];
    let items = q.describe_removal(&indices);
    q.remove_upcoming_group(&indices);
    assert_eq!(ids(&q.upcoming()), ["m1", "t1", "t3", "t4"]);
    q.restore_upcoming(&items, true);
    assert_eq!(ids(&q.upcoming()), ids(&before));
    assert_eq!(q.manual_len(), 3);
    // Undoing never duplicates: nothing to restore twice from a fresh description.
    assert_eq!(q.upcoming().len(), before.len());
}

#[test]
fn undo_after_the_queue_changed_uses_surviving_neighbours() {
    let mut q = queue_with_manual();
    let indices = [1, 4];
    let items = q.describe_removal(&indices);
    q.remove_upcoming_group(&indices); // m1 m3 t1 t3 t4 t5
    q.add_next(track("new")); // new m1 m3 t1 t3 t4 t5
    q.restore_upcoming(&items, false);
    assert_eq!(
        ids(&q.upcoming()),
        ["new", "m1", "m2", "m3", "t1", "t2", "t3", "t4", "t5"]
    );
    assert_eq!(q.manual_len(), 4);
}

#[test]
fn undo_falls_back_to_the_old_index_when_the_neighbour_is_gone() {
    let mut q = queue_with_manual();
    let indices = [3, 4];
    let items = q.describe_removal(&indices);
    q.remove_upcoming_group(&indices); // m1 m2 m3 t3 t4 t5
    q.remove_upcoming_group(&[2]); // anchor m3 gone
    q.restore_upcoming(&items, false);
    let after = ids(&q.upcoming());
    assert_eq!(after.len(), 7);
    assert_eq!(after.iter().filter(|i| *i == "t1").count(), 1);
    assert_eq!(after.iter().filter(|i| *i == "t2").count(), 1);
    assert!(after.iter().position(|i| i == "t1") < after.iter().position(|i| i == "t2"));
}

#[test]
fn undo_with_duplicate_tracks_anchors_on_the_exact_neighbour() {
    let mut q = Queue::with_seed(1);
    for id in ["A", "B", "A", "X", "C"] {
        q.add_last(track(id));
    }
    let items = q.describe_removal(&[3]);
    q.remove_upcoming_group(&[3]); // A B A C
    q.add_next(track("N")); // N A B A C
    q.restore_upcoming(&items, false);
    assert_eq!(ids(&q.upcoming()), ["N", "A", "B", "A", "X", "C"]);
    // A second replay of the same description is a no-op (no duplication).
    q.restore_upcoming(&items, false);
    assert_eq!(q.upcoming().len(), 6);
}

#[test]
fn restoring_a_snapshot_never_reuses_entry_ids() {
    let mut q = Queue::with_seed(1);
    q.add_last(track("a"));
    q.add_last(track("b"));
    let snapshot = q.clone();
    q.add_last(track("p")); // preview-time ids move the counter on
    q.add_last(track("x"));
    let floor = q.next_entry_id();
    q = snapshot;
    q.raise_entry_id_floor(floor);
    q.add_last(track("y"));
    q.add_last(track("z"));
    let all = q.upcoming_ids();
    let unique: std::collections::HashSet<_> = all.iter().collect();
    assert_eq!(unique.len(), all.len());
    assert!(all[2] >= floor && all[3] >= floor);
}

#[test]
fn undo_does_not_bring_back_a_row_that_is_now_playing() {
    let mut q = Queue::with_seed(1);
    q.add_last(track("x"));
    q.add_last(track("y"));
    let items = q.describe_removal(&[0]);
    q.remove_upcoming_group(&[0]);
    q.restore_upcoming(&items, true); // x is back and plays now
    assert_eq!(q.next().map(|t| t.id), Some("x".to_string()));
    q.restore_upcoming(&items, false); // replayed stale undo
    assert_eq!(ids(&q.upcoming()), ["y"]);
}

#[test]
fn undo_still_works_for_a_row_played_before_it_was_deleted() {
    let mut q = Queue::with_seed(1);
    ctx(&mut q, 3, 0); // t0 playing; upcoming t1 t2
    assert_eq!(q.next().map(|t| t.id), Some("t1".to_string()));
    assert_eq!(q.prev().map(|t| t.id), Some("t0".to_string()));
    assert_eq!(ids(&q.upcoming()), ["t1", "t2"]);
    let items = q.describe_removal(&[0]);
    q.remove_upcoming_group(&[0]);
    assert_eq!(ids(&q.upcoming()), ["t2"]);
    q.restore_upcoming(&items, true);
    assert_eq!(ids(&q.upcoming()), ["t1", "t2"]);
}
