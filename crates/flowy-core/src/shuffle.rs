//! Shuffle that pushes recently played tracks to the end and spreads artists apart.

use std::collections::{HashMap, HashSet};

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
    shuffle_weighted(ids, artists, &[], recent, rng)
}

/// Extra weight of the newest track over the oldest: weights run from `1` (oldest) to
/// `1 + NEWEST_BONUS` (newest), so with 1.5 the newest is drawn 2.5 times as readily as the
/// oldest. Kept small on purpose: new tracks lean forward, they never take over.
pub const NEWEST_BONUS: f64 = 1.5;

/// Recency of a track whose add time is unknown: the middle of the range.
const UNKNOWN_RECENCY: f64 = 0.5;

/// Like [`shuffle_spread`], and inside each group a track with a higher `recency[i]` tends to
/// come earlier. `recency[i]` is the add-recency rank of `ids[i]` in `0.0..=1.0` (newest 1,
/// oldest 0; by rank, not by time); `None` or a missing entry counts as 0.5. When no entry is
/// known the order is the plain uniform shuffle. Every track appears exactly once either way.
pub fn shuffle_weighted<R: Rng + ?Sized>(
    ids: &[String],
    artists: &[Option<String>],
    recency: &[Option<f32>],
    recent: &HashSet<String>,
    rng: &mut R,
) -> Vec<usize> {
    let (mut stale, mut fresh): (Vec<usize>, Vec<usize>) =
        (0..ids.len()).partition(|&i| recent.contains(&ids[i]));
    if recency.iter().any(Option::is_some) {
        weighted_order(&mut fresh, recency, rng);
        weighted_order(&mut stale, recency, rng);
    } else {
        fresh.shuffle(rng);
        stale.shuffle(rng);
    }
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

/// Efraimidis-Spirakis weighted shuffle: key = u^(1/w), highest key first (compared as
/// ln(u)/w, the same order without underflow).
fn weighted_order<R: Rng + ?Sized>(group: &mut Vec<usize>, recency: &[Option<f32>], rng: &mut R) {
    let mut keyed: Vec<(f64, usize)> = group
        .iter()
        .map(|&i| {
            let r = recency
                .get(i)
                .copied()
                .flatten()
                .map_or(UNKNOWN_RECENCY, |r| f64::from(r).clamp(0.0, 1.0));
            let u = 1.0 - rng.random::<f64>(); // (0, 1]
            (u.ln() / (1.0 + NEWEST_BONUS * r), i)
        })
        .collect();
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
    *group = keyed.into_iter().map(|(_, i)| i).collect();
}

/// Recency ranks from keys listed oldest first: the oldest gets 0, the newest 1, evenly by
/// rank. A single key, or an empty list, gets nothing meaningful to rank and yields 0.5. A key
/// listed twice keeps its newest rank.
pub fn recency_ranks<I>(keys_oldest_first: I) -> HashMap<String, f32>
where
    I: IntoIterator<Item = String>,
    I::IntoIter: ExactSizeIterator,
{
    let keys = keys_oldest_first.into_iter();
    let n = keys.len();
    keys.enumerate()
        .map(|(i, k)| {
            let r = if n < 2 {
                UNKNOWN_RECENCY as f32
            } else {
                i as f32 / (n - 1) as f32
            };
            (k, r)
        })
        .collect()
}
