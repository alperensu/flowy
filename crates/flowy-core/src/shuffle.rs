//! Shuffle that pushes recently played tracks to the end and spreads artists apart.

use std::collections::HashSet;

use rand::Rng;
use rand::seq::SliceRandom;

/// Returns a permutation of `0..ids.len()`: tracks not in `recent` first, recent ones last,
/// each group shuffled on its own.
pub fn shuffle_less_repetition(
    ids: &[String],
    recent: &HashSet<String>,
    rng: &mut impl Rng,
) -> Vec<usize> {
    shuffle_spread(ids, &[], recent, rng)
}

/// Like [`shuffle_less_repetition`], and additionally avoids placing the same artist twice in a
/// row inside a group when possible. `artists[i]` is the artist key of `ids[i]` (may be shorter
/// than `ids`; missing entries count as unknown).
pub fn shuffle_spread<R: Rng + ?Sized>(
    ids: &[String],
    artists: &[Option<String>],
    recent: &HashSet<String>,
    rng: &mut R,
) -> Vec<usize> {
    let (mut stale, mut fresh): (Vec<usize>, Vec<usize>) =
        (0..ids.len()).partition(|&i| recent.contains(&ids[i]));
    fresh.shuffle(rng);
    stale.shuffle(rng);
    spread(&mut fresh, artists);
    spread(&mut stale, artists);
    fresh.extend(stale);
    fresh
}

fn spread(group: &mut [usize], artists: &[Option<String>]) {
    let same = |a: usize, b: usize| matches!((artists.get(a), artists.get(b)), (Some(Some(x)), Some(Some(y))) if x == y);
    for i in 1..group.len() {
        if same(group[i - 1], group[i])
            && let Some(j) = (i + 1..group.len()).find(|&j| !same(group[i - 1], group[j]))
        {
            group.swap(i, j);
        }
    }
}
