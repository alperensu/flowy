mod common;

use std::collections::HashSet;

use common::{track, track_by};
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
fn group_move_gathers_the_block_even_when_the_grabbed_row_keeps_its_index() {
    // a b c d e with b and d selected: grabbing d and dropping it right after itself gathers
    // the block around d (a c b d e); d stays at index 3, so `from == to`.
    let mut q = Queue::new();
    ctx(&mut q, 6, 0);
    assert_eq!(ids(&q.upcoming()), ["t1", "t2", "t3", "t4", "t5"]);
    q.move_upcoming_group(&[1, 3], 3, 3);
    assert_eq!(ids(&q.upcoming()), ["t1", "t3", "t2", "t4", "t5"]);
    // A single row dropped on itself is still a no-op.
    let before = ids(&q.upcoming());
    q.move_upcoming_group(&[2], 2, 2);
    assert_eq!(ids(&q.upcoming()), before);
}

#[test]
fn batch_adds_keep_order_and_bump_the_revision_once() {
    let mut q = Queue::new();
    ctx(&mut q, 3, 0);
    q.add_last(track("m0"));
    let rev = q.revision();
    q.add_last_many(vec![track("l1"), track("l2")]);
    assert_eq!(q.revision(), rev + 1);
    let rev = q.revision();
    q.add_next_many(vec![track("n1"), track("n2")]);
    assert_eq!(q.revision(), rev + 1);
    assert_eq!(
        ids(&q.upcoming()),
        ["n1", "n2", "m0", "l1", "l2", "t1", "t2"]
    );
    let rev = q.revision();
    q.add_last_many(vec![]);
    q.add_next_many(vec![]);
    assert_eq!(q.revision(), rev);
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
fn clear_manual_preserves_context() {
    let mut q = Queue::new();
    ctx(&mut q, 4, 0);
    q.add_last(track("m"));
    q.clear_manual();
    assert_eq!(ids(&q.upcoming()), ["t1", "t2", "t3"]);
    assert_eq!(q.current().unwrap().id, "t0");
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
    assert!(q.undo_removal(&items, q.revision()));
    assert_eq!(ids(&q.upcoming()), ids(&before));
    assert_eq!(q.manual_len(), 3);
    // Undoing never duplicates: nothing to restore twice from a fresh description.
    assert_eq!(q.upcoming().len(), before.len());
}

/// Removes `indices`, returns the undo rows and the revision right after the removal.
fn remove(q: &mut Queue, indices: &[usize]) -> (Vec<flowy_core::RemovedUpcoming>, u64) {
    let items = q.describe_removal(indices);
    q.remove_upcoming_group(indices);
    (items, q.revision())
}

/// The undo rule used by the controller: apply only if nothing changed since the removal.
fn undo(q: &mut Queue, items: &[flowy_core::RemovedUpcoming], rev: u64) -> bool {
    q.undo_removal(items, rev)
}

#[test]
fn undo_with_duplicate_tracks_restores_the_exact_order() {
    let mut q = Queue::with_seed(1);
    for id in ["A", "B", "A", "X", "C"] {
        q.add_last(track(id));
    }
    let (items, rev) = remove(&mut q, &[3]);
    assert_eq!(ids(&q.upcoming()), ["A", "B", "A", "C"]);
    assert!(undo(&mut q, &items, rev));
    assert_eq!(ids(&q.upcoming()), ["A", "B", "A", "X", "C"]);
}

#[test]
fn undo_after_any_other_change_does_nothing() {
    type Change = fn(&mut Queue);
    let changes: [(&str, Change); 8] = [
        ("insert", |q| q.add_next(track("new"))),
        ("append", |q| q.add_last(track("new"))),
        ("next", |q| {
            q.next();
        }),
        ("prev", |q| {
            q.next();
            q.prev();
        }),
        ("set_context", |q| ctx(q, 3, 0)),
        ("move", |q| q.move_upcoming(0, 1)),
        ("remove", |q| q.remove_upcoming(0)),
        ("shuffle", |q| q.set_shuffle(true, &Default::default())),
    ];
    for (name, change) in changes {
        let mut q = queue_with_manual();
        let (items, rev) = remove(&mut q, &[1, 4]);
        change(&mut q);
        let after = ids(&q.upcoming());
        assert!(!undo(&mut q, &items, rev), "{name}");
        assert_eq!(ids(&q.upcoming()), after, "{name}: no duplicate or change");
    }
}

#[test]
fn undo_of_a_row_played_before_it_was_deleted_works_when_nothing_changed_since() {
    let mut q = Queue::with_seed(1);
    ctx(&mut q, 3, 0);
    q.next();
    q.prev();
    let (items, rev) = remove(&mut q, &[0]);
    assert_eq!(ids(&q.upcoming()), ["t2"]);
    assert!(undo(&mut q, &items, rev));
    assert_eq!(ids(&q.upcoming()), ["t1", "t2"]);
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
fn no_op_mutations_do_not_change_the_revision() {
    let mut q = Queue::with_seed(1);
    assert_eq!(q.prev(), None); // empty history
    assert_eq!(q.next(), None); // empty queue
    q.remove_upcoming(3);
    q.remove_upcoming_group(&[5]);
    q.move_upcoming(0, 1);
    q.move_upcoming_group(&[0, 1], 0, 1);
    q.clear_upcoming();
    q.set_repeat(RepeatMode::All);
    q.set_shuffle(false, &Default::default());
    assert_eq!(q.revision(), 0);
    ctx(&mut q, 3, 0);
    let rev = q.revision();
    assert_eq!(q.prev(), None); // restart case: no history yet
    q.set_repeat(RepeatMode::One);
    q.next(); // repeat one keeps the track
    assert_eq!(q.revision(), rev);
    q.set_repeat(RepeatMode::Off);
    q.next();
    assert_ne!(q.revision(), rev);
}

#[test]
fn undo_cannot_be_replayed_or_applied_while_the_row_plays() {
    let mut q = Queue::with_seed(1);
    q.add_last(track("x"));
    q.add_last(track("y"));
    let (items, rev) = remove(&mut q, &[0]);
    assert!(q.undo_removal(&items, rev));
    assert!(!q.undo_removal(&items, rev), "single use");
    let (items, rev) = remove(&mut q, &[0]);
    assert!(q.undo_removal(&items, rev));
    let rev_now = q.revision();
    q.next(); // x plays
    assert!(!q.undo_removal(&items, rev_now));
    assert_eq!(ids(&q.upcoming()), ["y"]);
}

// ---- smart shuffle ---------------------------------------------------------------------

use std::collections::VecDeque;

fn pool(n: usize) -> VecDeque<flowy_plugin_api::Track> {
    (0..n)
        .map(|i| track_by(&format!("rec{i}"), &format!("Artist {i}")))
        .collect()
}

fn smart_queue(n: usize) -> Queue {
    let mut q = Queue::with_seed(7);
    ctx(&mut q, n, 0);
    q.set_shuffle(true, &HashSet::new());
    q.set_smart(true);
    q
}

#[test]
fn smart_shuffle_inserts_one_recommendation_after_every_three_playlist_tracks() {
    let mut q = smart_queue(9);
    let mut p = pool(6);
    // The playing track counts as the first of three: P(cur) P P R P P P R P P P R.
    let placed = q.place_recommendations(&mut p);
    assert_eq!(placed, 3);
    let flags = q.upcoming_recommended();
    assert_eq!(flags.len(), 8 + 3);
    let at: Vec<usize> = flags
        .iter()
        .enumerate()
        .filter(|(_, r)| **r)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(at, [2, 6, 10]);
    let up = q.upcoming();
    assert_eq!(up[2].id, "rec0");
    assert_eq!(up[6].id, "rec1");
    assert_eq!(p.len(), 3);
    // Placing again changes nothing: the slots are taken.
    assert_eq!(q.place_recommendations(&mut p), 0);
}

#[test]
fn pooled_tracks_of_one_artist_count_once_and_unplaceable_ones_can_be_dropped() {
    let mut q = smart_queue(25);
    // A queued suggestion by B blocks B for the spacing; the pool holds B and C.
    let mut queued = VecDeque::from([track_by("b0", "B")]);
    assert_eq!(q.place_recommendations(&mut queued), 1);
    let mut pool = VecDeque::from([
        track_by("b1", "B"),
        track_by("b2", "B"),
        track_by("c1", "C"),
        track_by("c2", "C"),
    ]);
    // One C supply counts, not both: one artist is placed once per spacing window.
    assert_eq!(q.placeable_count(&pool), 1);
    q.retain_placeable(&mut pool);
    let left: Vec<&str> = pool.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(left, ["c1"]);
    assert_eq!(q.placeable_count(&pool), 1);
}

#[test]
fn same_artist_suggestions_stay_ten_tracks_apart_across_batches() {
    let mut q = smart_queue(25);
    let mut first = VecDeque::from([track_by("a1", "A")]);
    assert_eq!(q.place_recommendations(&mut first), 1);
    for _ in 0..3 {
        q.next();
    }
    assert_eq!(q.current().unwrap().id, "a1");
    let mut later = VecDeque::from([track_by("a2", "a"), track_by("b1", "B")]);
    let mut played = vec![q.current().unwrap().id.clone()];
    for _ in 0..15 {
        q.place_recommendations(&mut later);
        played.push(q.next().unwrap().id);
    }
    let a2 = played.iter().position(|id| id == "a2").unwrap();
    assert!(a2 >= 10, "{played:?}");
    assert_eq!(played[4], "b1");
}

#[test]
fn recommendations_come_only_with_smart_and_shuffle_both_on() {
    let mut q = Queue::with_seed(1);
    ctx(&mut q, 9, 0);
    assert_eq!(q.place_recommendations(&mut pool(3)), 0);
    q.set_shuffle(true, &HashSet::new());
    assert_eq!(q.place_recommendations(&mut pool(3)), 0);
    q.set_smart(true);
    assert_eq!(q.place_recommendations(&mut pool(3)), 3);
    // Shuffle off: the placed ones leave the play order.
    q.set_shuffle(false, &HashSet::new());
    assert_eq!(q.pending_recommendations(), 0);
    assert_eq!(q.upcoming().len(), 8);
}

#[test]
fn smart_shuffle_continues_the_rhythm_while_playing() {
    let mut q = smart_queue(12);
    let mut p = pool(10);
    q.place_recommendations(&mut p);
    // P P R: after two skips the third is the recommendation, then three more playlist tracks.
    q.next();
    q.next();
    assert!(!q.current_recommended());
    q.next();
    assert!(q.current_recommended());
    assert_eq!(q.current().unwrap().id, "rec0");
    q.place_recommendations(&mut p);
    let flags = q.upcoming_recommended();
    assert!(!flags[0] && !flags[1] && !flags[2] && flags[3], "{flags:?}");
    // Going back to a playlist track clears the mark.
    q.prev();
    assert!(!q.current_recommended());
}

#[test]
fn turning_smart_off_removes_pending_recommendations_but_not_the_playing_one() {
    let mut q = smart_queue(9);
    let mut p = pool(6);
    q.place_recommendations(&mut p);
    q.next();
    q.next();
    q.next();
    assert!(q.current_recommended());
    q.place_recommendations(&mut p);
    let pending = q.pending_recommendations();
    assert!(pending >= 1);
    let before = q.upcoming().len();
    assert_eq!(q.set_smart(false), pending);
    assert_eq!(q.upcoming().len(), before - pending);
    assert_eq!(q.pending_recommendations(), 0);
    assert_eq!(q.current().unwrap().id, "rec0");
    assert!(q.current_recommended());
    assert_eq!(q.place_recommendations(&mut pool(3)), 0);
}

#[test]
fn turning_smart_off_invalidates_an_undo_even_with_no_pending_recommendations() {
    let mut q = smart_queue(3);
    assert_eq!(q.place_recommendations(&mut pool(1)), 1);
    let items = q.describe_removal(&[2]);
    q.remove_upcoming_group(&[2]);
    let revision = q.revision();
    assert_eq!(q.set_smart(false), 0);
    assert!(!q.undo_removal(&items, revision));
    assert_eq!(q.upcoming().len(), 2);
}

#[test]
fn moved_recommendations_are_removed_from_the_manual_section() {
    let mut q = smart_queue(9);
    q.add_last(track("manual"));
    q.add_last(track("extra"));
    assert_eq!(q.place_recommendations(&mut pool(3)), 3);
    // The first recommendation comes right after the two manual tracks; drag it to the front.
    assert_eq!(q.upcoming()[2].id, "rec0");
    q.move_upcoming(2, 0);
    assert_eq!(&q.upcoming_recommended()[..3], &[true, false, false]);

    let mut rejected = q.clone();
    assert_eq!(rejected.remove_recommended_key("fake:rec0"), 1);
    assert_eq!(rejected.upcoming()[0].id, "manual");
    assert_eq!(rejected.manual_len(), 2);

    let mut disabled = q.clone();
    assert_eq!(disabled.set_smart(false), 3);
    assert_eq!(disabled.manual_len(), 2);
    assert_eq!(disabled.upcoming().len(), 10);

    let mut reshuffled = q.clone();
    reshuffled.set_shuffle(true, &HashSet::new());
    assert_eq!(reshuffled.manual_len(), 2);
    assert_eq!(reshuffled.upcoming().len(), 10);

    ctx(&mut q, 2, 0);
    assert_eq!(q.manual_len(), 2);
    assert_eq!(q.upcoming()[0].id, "manual");
}

#[test]
fn accepting_or_rejecting_a_recommendation_updates_the_queue() {
    let mut q = smart_queue(9);
    let mut p = pool(6);
    q.place_recommendations(&mut p);
    assert!(q.adopt_recommended("fake:rec0"));
    assert!(!q.upcoming_recommended()[2]);
    assert_eq!(q.remove_recommended_key("fake:rec1"), 1);
    assert_eq!(q.pending_recommendations(), 1);
    assert_eq!(q.remove_recommended_key("fake:rec1"), 0);
}

#[test]
fn rejecting_an_already_removed_recommendation_invalidates_undo() {
    let mut q = smart_queue(9);
    q.place_recommendations(&mut pool(3));
    let rec_at = q
        .upcoming()
        .iter()
        .position(|t| t.id == "rec0")
        .expect("öneri kuyrukta");
    let items = q.describe_removal(&[rec_at]);
    q.remove_upcoming_group(&[rec_at]);
    let after_removal = q.revision();
    // Reddetme, öneri zaten silinmişken gelir: hiçbir şey çıkmaz ama revizyon değişmeli.
    assert_eq!(q.remove_recommended_key("fake:rec0"), 0);
    assert!(!q.undo_removal(&items, after_removal));
    assert!(q.upcoming().iter().all(|t| t.id != "rec0"));
}

#[test]
fn context_keys_and_seeds_ignore_recommendations() {
    let mut q = smart_queue(9);
    q.place_recommendations(&mut pool(3));
    let keys = q.context_keys();
    assert_eq!(keys.len(), 9);
    assert!(!keys.contains("fake:rec0"));
    q.next();
    q.next();
    q.next();
    let seeds: Vec<String> = q.recent_seeds(3).into_iter().map(|t| t.id).collect();
    assert_eq!(seeds.len(), 3);
    assert!(!seeds.contains(&"rec0".to_string()));
}

#[test]
fn recommendations_count_manual_tracks_as_part_of_the_playing_order() {
    // One track opened, a long queue built by hand: the recommendations still arrive.
    let mut q = Queue::with_seed(3);
    q.set_context(vec![track("solo")], 0, QueueSource::Single);
    q.set_shuffle(true, &HashSet::new());
    q.set_smart(true);
    for i in 0..9 {
        q.add_last(track(&format!("m{i}")));
    }
    let mut p = pool(6);
    let placed = q.place_recommendations(&mut p);
    assert_eq!(placed, 3);
    let flags = q.upcoming_recommended();
    let at: Vec<usize> = flags
        .iter()
        .enumerate()
        .filter(|(_, r)| **r)
        .map(|(i, _)| i)
        .collect();
    // solo(cur) m0 m1 R m2 m3 m4 R m5 m6 m7 R m8
    assert_eq!(at, [2, 6, 10], "{flags:?}");
    // The manual tracks keep their order; recommendations play in place.
    let up = ids(&q.upcoming());
    assert_eq!(&up[..3], ["m0", "m1", "rec0"]);
    let mut seen = vec![];
    while let Some(t) = q.next() {
        seen.push(t.id.clone());
    }
    assert_eq!(seen.len(), 12);
    assert!(seen.contains(&"rec2".to_string()));
}

#[test]
fn a_manually_queued_track_is_never_recommended_again() {
    let mut q = smart_queue(9);
    q.add_next(track("rec1"));
    let mut p = pool(4);
    assert!(q.context_keys().contains("fake:rec1"));
    q.place_recommendations(&mut p);
    let up = ids(&q.upcoming());
    assert_eq!(up.iter().filter(|i| *i == "rec1").count(), 1, "{up:?}");
}

#[test]
fn smart_off_while_a_recommendation_plays_continues_the_original_order() {
    let mut q = Queue::with_seed(5);
    ctx(&mut q, 9, 0);
    q.set_shuffle(true, &HashSet::new());
    q.set_smart(true);
    let mut p = pool(6);
    q.place_recommendations(&mut p);
    q.next();
    q.next();
    q.next();
    assert!(q.current_recommended());
    // The playlist track played right before the recommendation.
    let last_played = q.clone().prev().expect("history").id;
    let n: usize = last_played[1..].parse().unwrap();
    q.set_smart(false);
    q.set_shuffle(false, &HashSet::new());
    // Plain order again: it continues after that track, not from the start of the list.
    let up = ids(&q.upcoming());
    let expected: Vec<String> = (n + 1..9).map(|i| format!("t{i}")).collect();
    assert_eq!(up, expected);
    assert_eq!(q.current().unwrap().id, "rec0");
}

#[test]
fn a_restored_shuffled_queue_keeps_its_saved_order() {
    let mut q = Queue::with_seed(9);
    q.set_shuffle(true, &HashSet::new());
    // Flag on, empty queue: nothing to shuffle yet.
    q.set_shuffle_flag(false);
    ctx(&mut q, 8, 0);
    q.set_shuffle_flag(true);
    assert_eq!(
        ids(&q.upcoming()),
        ["t1", "t2", "t3", "t4", "t5", "t6", "t7"]
    );
    assert!(q.shuffle());
}

fn by(id: &str, artist: &str) -> flowy_plugin_api::Track {
    common::track_by(id, artist)
}

#[test]
fn purge_drops_played_and_playing_entries_so_repeat_all_skips_them() {
    let mut q = Queue::new();
    q.set_context(
        vec![by("a", "Bad"), by("b", "Ok"), by("c", "Bad"), by("d", "Ok")],
        0,
        QueueSource::Album("x".into()),
    );
    q.set_repeat(RepeatMode::All);
    assert_eq!(q.next().unwrap().id, "b");
    assert_eq!(q.next().unwrap().id, "c");
    let gone = q.purge_where(|t| t.artists[0].name == "Bad");
    assert!(gone >= 2);
    // c is playing and may finish; then d, wrap to b, never a or c again.
    let seq: Vec<String> = (0..4).filter_map(|_| q.next()).map(|t| t.id).collect();
    assert_eq!(seq, ["d", "b", "d", "b"]);
}

#[test]
fn purge_stops_repeat_one_after_the_playing_track_finishes() {
    let mut q = Queue::new();
    q.set_context(
        vec![by("a", "Bad"), by("b", "Ok")],
        0,
        QueueSource::Album("x".into()),
    );
    q.set_repeat(RepeatMode::One);
    q.purge_where(|t| t.artists[0].name == "Bad");
    assert_eq!(q.current().unwrap().id, "a");
    assert_eq!(q.peek_next().unwrap().id, "b");
    assert_eq!(q.next().unwrap().id, "b");
    assert_eq!(q.next().unwrap().id, "b");
    // Going back does not return to the purged track.
    assert!(q.prev().is_none());
}

#[test]
fn dropped_tracks_land_at_the_gap_in_their_order() {
    let mut q = Queue::new();
    ctx(&mut q, 4, 0);
    q.add_last(track("m1"));
    q.add_last(track("m2"));
    // Elle eklenenlerin arasına ve sonuna: elle eklenen bölümüne katılır.
    q.add_at(1, vec![track("a"), track("b")]);
    assert_eq!(ids(&q.upcoming()), ["m1", "a", "b", "m2", "t1", "t2", "t3"]);
    assert_eq!(q.manual_len(), 4);
    // Sıradaki listenin içine: o satırların arasında çalar.
    q.add_at(5, vec![track("c"), track("d")]);
    assert_eq!(
        ids(&q.upcoming()),
        ["m1", "a", "b", "m2", "t1", "c", "d", "t2", "t3"]
    );
    q.add_at(99, vec![track("e")]);
    assert_eq!(q.upcoming().last().unwrap().id, "e");
    assert_eq!(q.upcoming_ids().len(), q.upcoming().len());
    let order: Vec<String> = std::iter::from_fn(|| q.next()).map(|t| t.id).collect();
    assert_eq!(
        order,
        ["m1", "a", "b", "m2", "t1", "c", "d", "t2", "t3", "e"]
    );
}

#[test]
fn a_dropped_track_keeps_its_place_when_shuffle_goes_off() {
    for seed in 0..40 {
        let mut q = Queue::with_seed(seed);
        ctx(&mut q, 10, 3);
        q.set_shuffle(true, &HashSet::new());
        let before = q.upcoming()[2].id.clone();
        q.add_at(2, vec![track("x")]);
        assert_eq!(ids(&q.upcoming())[2..4], ["x".to_string(), before.clone()]);
        // Calmadan kapatilirsa siradakilerde kalir, sonda degil ardindan calan sarki var.
        let mut waiting = q.clone();
        waiting.set_shuffle(false, &HashSet::new());
        let up = ids(&waiting.upcoming());
        let x = up.iter().position(|id| id == "x").expect("x siradakilerde");
        if before[1..].parse::<usize>().unwrap() > 3 {
            assert_eq!(up[x + 1], before, "seed {seed}");
        } else {
            assert_eq!(x, 0, "seed {seed}");
        }
        // Calarken kapatilirsa ardindan calma surer.
        for _ in 0..3 {
            q.next();
        }
        assert_eq!(q.current().unwrap().id, "x");
        q.set_shuffle(false, &HashSet::new());
        if before != "t9" || !q.upcoming().is_empty() {
            assert!(q.next().is_some(), "seed {seed}: {before}");
        }
    }
}

#[test]
fn only_the_sources_own_entries_count_for_it_however_they_are_moved() {
    let mut q = Queue::new();
    let tracks = (0..4).map(|i| track(&format!("t{i}"))).collect();
    q.set_context(tracks, 0, QueueSource::Album("al".into()));
    q.add_last(track("m1"));
    assert_eq!(q.from_source_flags(), (true, vec![false, true, true, true]));
    // Sıraya eklenen, albümün şarkılarının arasına taşınsa da albümün sayılmaz.
    q.move_upcoming(0, 2);
    assert_eq!(ids(&q.upcoming()), ["t1", "t2", "m1", "t3"]);
    assert_eq!(q.from_source_flags().1, [true, true, false, true]);
    q.add_at(3, vec![track("x")]);
    assert_eq!(q.from_source_flags().1, [true, true, false, false, true]);
    // Albümün şarkısı elle eklenen bölüme taşınsa da albümündür.
    q.add_last(track("m2"));
    q.move_upcoming(2, 0);
    assert_eq!(ids(&q.upcoming())[..3], ["t2", "m2", "t1"]);
    assert_eq!(q.from_source_flags().1[..3], [true, false, true]);
    while q.current().unwrap().id != "m1" {
        q.next().expect("sırada");
    }
    assert!(!q.current_from_source());
    // Geri dönünce işaretler korunur.
    q.prev().expect("geri");
    assert_eq!(q.current().unwrap().id, "t1");
    assert!(q.current_from_source());
    assert_eq!(q.upcoming()[0].id, "m1");
    assert!(!q.from_source_flags().1[0]);
    q.add_last(track("m3"));
    q.next().expect("elle eklenen");
    assert!(!q.current_from_source());
    q.prev().expect("geri");
    assert_eq!(q.upcoming()[0].id, "m3");
    assert!(!q.from_source_flags().1[0]);
}

#[test]
fn restored_source_marks_need_one_per_entry() {
    let mut q = Queue::new();
    let tracks = (0..3).map(|i| track(&format!("t{i}"))).collect();
    q.set_context(tracks, 0, QueueSource::Album("al".into()));
    q.restore_from_source(&[false, true, false]);
    assert_eq!(q.from_source_flags(), (false, vec![true, false]));
    // Eski kayıt: hangisinin elle eklendiği bilinmiyor, hiçbiri sayılmaz.
    q.restore_from_source(&[]);
    assert_eq!(q.from_source_flags(), (false, vec![false, false]));
}

#[test]
fn smart_and_device_lists_are_not_played_sources() {
    for id in [
        "smart:x",
        "automatic:y",
        "lan:z",
        "local:abc",
        "liked",
        "yerel-muzik",
        "",
    ] {
        assert_eq!(QueueSource::Playlist(id.into()).played_key(), None, "{id}");
    }
    assert_eq!(
        QueueSource::Playlist("local:7".into()).played_key(),
        Some(("local", "7".into()))
    );
}

#[test]
fn advancing_to_an_entry_takes_that_row_and_not_a_queued_copy() {
    let mut q = Queue::new();
    let tracks = (0..3).map(|i| track(&format!("t{i}"))).collect();
    q.set_context(tracks, 0, QueueSource::Album("al".into()));
    let entry = q.next_entry().expect("sıradaki");
    q.add_next(track("t1"));
    assert!(q.advance_to_entry(entry));
    assert!(q.current_from_source());
    assert_eq!(ids(&q.upcoming()), ["t1", "t2"]);
    assert_eq!(q.from_source_flags().1, [false, true]);
    // Artık sırada olmayan satır alınmaz.
    assert!(!q.advance_to_entry(entry));
}
