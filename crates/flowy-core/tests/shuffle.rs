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
