use std::collections::HashSet;

use flowy_core::{shuffle_less_repetition, shuffle_spread};
use rand::SeedableRng;
use rand::rngs::StdRng;

fn ids(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("p:{i}")).collect()
}

#[test]
fn result_is_a_permutation() {
    let mut rng = StdRng::seed_from_u64(42);
    let mut p = shuffle_less_repetition(&ids(20), &HashSet::new(), &mut rng);
    p.sort();
    assert_eq!(p, (0..20).collect::<Vec<_>>());
}

#[test]
fn recently_played_go_last() {
    let recent: HashSet<String> = (0..5).map(|i| format!("p:{i}")).collect();
    for seed in 0..20 {
        let mut rng = StdRng::seed_from_u64(seed);
        let p = shuffle_less_repetition(&ids(12), &recent, &mut rng);
        assert!(p[..7].iter().all(|&i| i >= 5), "seed {seed}: {p:?}");
        assert!(p[7..].iter().all(|&i| i < 5), "seed {seed}: {p:?}");
    }
}

#[test]
fn same_artist_is_not_adjacent_when_avoidable() {
    let artists: Vec<Option<String>> = (0..6)
        .map(|i| Some(if i % 2 == 0 { "A" } else { "B" }.to_string()))
        .collect();
    for seed in 0..50 {
        let mut rng = StdRng::seed_from_u64(seed);
        let p = shuffle_spread(&ids(6), &artists, &HashSet::new(), &mut rng);
        for w in p.windows(2) {
            assert_ne!(artists[w[0]], artists[w[1]], "seed {seed}: {p:?}");
        }
    }
}

fn ranks(n: usize) -> Vec<Option<f32>> {
    (0..n).map(|i| Some(i as f32 / (n - 1) as f32)).collect()
}

#[test]
fn recency_shuffle_leans_to_new_tracks_but_only_mildly() {
    use flowy_core::shuffle_weighted;
    let n = 10;
    let recency = ranks(n); // index 9 newest, index 0 oldest
    let runs = 2000;
    let (mut newest_pos, mut oldest_pos, mut newest_first) = (0usize, 0usize, 0usize);
    let mut rng = StdRng::seed_from_u64(7);
    for _ in 0..runs {
        let p = shuffle_weighted(&ids(n), &[], &recency, &HashSet::new(), &mut rng);
        let mut sorted = p.clone();
        sorted.sort();
        assert_eq!(sorted, (0..n).collect::<Vec<_>>());
        newest_pos += p.iter().position(|&i| i == n - 1).unwrap();
        oldest_pos += p.iter().position(|&i| i == 0).unwrap();
        newest_first += usize::from(p[0] == n - 1);
    }
    let (newest, oldest) = (
        newest_pos as f64 / runs as f64,
        oldest_pos as f64 / runs as f64,
    );
    assert!(newest + 1.0 < oldest, "newest {newest} vs oldest {oldest}");
    let first = newest_first as f64 / runs as f64;
    assert!(
        first > 0.10 && first < 0.35,
        "newest first in {first} of runs"
    );
}

#[test]
fn recency_keeps_recent_group_last_and_spreads_artists() {
    use flowy_core::shuffle_weighted;
    let recent: HashSet<String> = (0..5).map(|i| format!("p:{i}")).collect();
    let artists: Vec<Option<String>> = (0..12)
        .map(|i| Some(["A", "B", "C"][i % 3].to_string()))
        .collect();
    let mut same_pairs = 0;
    let runs = 50;
    for seed in 0..runs {
        let mut rng = StdRng::seed_from_u64(seed);
        let p = shuffle_weighted(&ids(12), &artists, &ranks(12), &recent, &mut rng);
        assert!(p[..7].iter().all(|&i| i >= 5), "seed {seed}: {p:?}");
        assert!(p[7..].iter().all(|&i| i < 5), "seed {seed}: {p:?}");
        same_pairs += p[..7]
            .windows(2)
            .filter(|w| artists[w[0]] == artists[w[1]])
            .count();
    }
    // The spread is best effort; a random order of 7 tracks over 3 artists averages ~2 same-artist
    // neighbours, the spread brings that well under 1.
    assert!(
        (same_pairs as f64) / (runs as f64) < 1.0,
        "{same_pairs} same-artist pairs in {runs} runs"
    );
}

#[test]
fn unknown_recency_is_the_old_shuffle() {
    use flowy_core::shuffle_weighted;
    for recency in [vec![], vec![None; 20]] {
        let mut a = StdRng::seed_from_u64(3);
        let mut b = StdRng::seed_from_u64(3);
        assert_eq!(
            shuffle_weighted(&ids(20), &[], &recency, &HashSet::new(), &mut a),
            shuffle_spread(&ids(20), &[], &HashSet::new(), &mut b)
        );
    }
}

#[test]
fn recency_ranks_run_from_oldest_zero_to_newest_one() {
    use flowy_core::recency_ranks;
    let r = recency_ranks(["a", "b", "c"].map(String::from));
    assert_eq!((r["a"], r["b"], r["c"]), (0.0, 0.5, 1.0));
    assert_eq!(recency_ranks(["x".to_string()])["x"], 0.5);
}
