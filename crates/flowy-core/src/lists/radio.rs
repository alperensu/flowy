//! The adjustable radio: a pure function over the candidate pool the lists are made from.
//!
//! The only mood data there is are the user's own tags, so a mood word is one of them
//! (see [`super::ListEngine::mood_words`]); nothing is guessed about a song.

use flowy_plugin_api::Track;

use super::build::{Rng, interleave, song_key};

/// Songs the radio may draw from.
#[derive(Debug, Clone, Default)]
pub struct RadioPool {
    /// Liked or played often.
    pub familiar: Vec<Track>,
    /// Never heard, from the network lists.
    pub fresh: Vec<Track>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RadioSettings {
    /// 0: only new songs, 100: only familiar ones.
    pub familiar_percent: u8,
    pub limit: usize,
    /// Same seed and pool, same radio.
    pub seed: u64,
}

/// Mixes the pool at the asked ratio; when one side runs out the other fills up. No song twice,
/// under any of its versions.
pub fn tune_radio(pool: &RadioPool, settings: RadioSettings) -> Vec<Track> {
    let mut rng = Rng::new("radio", settings.seed as i64, 0);
    let mut seen = std::collections::HashSet::new();
    let mut side = |tracks: &[Track], rng: &mut Rng| {
        let mut out: Vec<Track> = tracks
            .iter()
            .filter(|t| seen.insert(song_key(t)))
            .cloned()
            .collect();
        rng.shuffle(&mut out);
        out
    };
    let mut familiar = side(&pool.familiar, &mut rng);
    let mut fresh = side(&pool.fresh, &mut rng);
    let percent = usize::from(settings.familiar_percent.min(100));
    let limit = settings.limit.min(familiar.len() + fresh.len());
    let mut wanted = (limit * percent + 50) / 100;
    wanted = wanted
        .min(familiar.len())
        .max(limit.saturating_sub(fresh.len()));
    familiar.truncate(wanted);
    fresh.truncate(limit - wanted);
    interleave(familiar, fresh)
}
