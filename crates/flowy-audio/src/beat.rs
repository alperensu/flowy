//! Tempo and beat positions, measured from audio that is already on disk, and the plan of a
//! transition that starts the next song on a beat.
//!
//! The onset envelope (rise of the level in a low and a high band, every 5 ms, above its local
//! mean) is autocorrelated for the tempo; a beat grid is then fitted to it. A grid is only
//! given when the pulse is clear over the whole measured window, still there in the part the
//! transition uses, and goes a whole number of times into the period the music repeats at (a
//! syncopated figure can be as regular as the beat): otherwise the normal crossfade is the
//! better choice.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::decoder::DecodeError;
use crate::pcm::decode_mono;

/// A change of the incoming song's speed beyond this is not made.
pub const MAX_SPEED_CHANGE: f64 = 0.04;

/// Onset frames per second.
const FRAMES_PER_SEC: u32 = 200;
/// Level is read over this many onset frames, so a low note is not taken for many onsets.
const LEVEL_FRAMES: usize = 4;
/// Half width (frames) of the local mean an onset has to rise above.
const LOCAL_MEAN: usize = 100;
/// Measured at the start and at the end of a song.
const WINDOW_MS: f64 = 60_000.0;
const MIN_WINDOW_MS: f64 = 8_000.0;
/// The part next to the transition that must carry the pulse itself.
const EDGE_MS: f64 = 12_000.0;
/// Longer files (mixes, audiobooks) are not measured.
const MAX_FRAMES: usize = 30 * 60 * FRAMES_PER_SEC as usize;
/// A bigger file is not opened for measuring: half an hour of the best stream fits, and what
/// the decoder can be made to allocate stays bounded by the file.
const MAX_FILE_BYTES: u64 = 64 << 20;
const MIN_BPM: f64 = 60.0;
const MAX_BPM: f64 = 200.0;
/// Autocorrelation of the envelope at one beat, relative to its variance.
const MIN_PERIODICITY: f64 = 0.25;
/// Mean onset strength on the fitted beats, relative to the mean of the envelope.
const MIN_CONTRAST: f64 = 4.0;
/// The strongest tempos tried.
const CANDIDATES: usize = 4;
/// Where the period of a bar or a few beats is looked for.
const REPEAT_MIN_MS: f64 = 1_200.0;
const REPEAT_MAX_MS: f64 = 7_500.0;
/// The shortest repetition this close to the strongest one is the bar's.
const REPEAT_SHARE: f64 = 0.9;
/// Beats the repetition period may hold, and how exactly.
const REPEAT_BEATS: [f64; 6] = [1.0, 2.0, 3.0, 4.0, 8.0, 16.0];
const REPEAT_TOLERANCE: f64 = 0.06;

/// A steady pulse: beats at `anchor_ms + k * period_ms` (song time).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeatGrid {
    pub period_ms: f64,
    pub anchor_ms: f64,
}

impl BeatGrid {
    pub fn bpm(&self) -> f64 {
        60_000.0 / self.period_ms
    }

    /// A grid read back from storage that could have been measured here.
    pub fn is_plausible(&self) -> bool {
        (60_000.0 / MAX_BPM - 10.0..=60_000.0 / MIN_BPM + 10.0).contains(&self.period_ms)
            && self.anchor_ms.is_finite()
            && self.anchor_ms >= 0.0
    }
}

/// The pulse at the start and at the end of a song; `None` where none is clear.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SongBeats {
    pub head: Option<BeatGrid>,
    pub tail: Option<BeatGrid>,
}

/// How the next song is brought in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeatTransition {
    /// Length of the crossfade: it starts so that the two songs' beats meet.
    pub fade_ms: u64,
    /// Speed of the incoming song during the crossfade (pitch kept).
    pub speed: f64,
}

/// Collects the onset envelope of a song.
#[derive(Default)]
pub struct OnsetBuilder {
    rate: u32,
    hop: usize,
    filled: usize,
    low: f32,
    energy: [f64; 2],
    recent: [[f64; LEVEL_FRAMES]; 2],
    level: [f32; 2],
    env: Vec<f32>,
}

impl OnsetBuilder {
    pub fn push(&mut self, mono: &[f32], rate: u32) {
        if self.rate == 0 {
            self.rate = rate.max(FRAMES_PER_SEC);
            self.hop = (self.rate / FRAMES_PER_SEC) as usize;
        }
        // One-pole split near 200 Hz: the kick on one side, everything else on the other.
        let a = (std::f32::consts::TAU * 200.0 / self.rate as f32).min(1.0);
        for &s in mono {
            if self.is_full() {
                return;
            }
            // Clamped so that no sum of squares can overflow into a NaN envelope.
            let s = if s.is_finite() {
                s.clamp(-4.0, 4.0)
            } else {
                0.0
            };
            self.low += a * (s - self.low);
            self.energy[0] += f64::from(self.low * self.low);
            self.energy[1] += f64::from((s - self.low) * (s - self.low));
            self.filled += 1;
            if self.filled == self.hop {
                let mut onset = 0.0;
                for (band, before) in self.level.iter_mut().enumerate() {
                    self.recent[band][self.env.len() % LEVEL_FRAMES] = self.energy[band];
                    let sum: f64 = self.recent[band].iter().sum();
                    let rms = (sum / (LEVEL_FRAMES * self.hop) as f64).sqrt() as f32;
                    let level = (1.0 + 100.0 * rms).ln();
                    onset += (level - *before).max(0.0);
                    *before = level;
                }
                self.env.push(onset);
                self.energy = [0.0; 2];
                self.filled = 0;
            }
        }
    }

    /// Longer than what is measured: nothing more is taken in.
    pub fn is_full(&self) -> bool {
        self.env.len() > MAX_FRAMES
    }

    pub fn finish(self) -> SongBeats {
        self.finish_unless(&AtomicBool::new(false))
            .unwrap_or_default()
    }

    /// [`Self::finish`], given up (`None`) once `cancel` is set.
    pub fn finish_unless(self, cancel: &AtomicBool) -> Option<SongBeats> {
        if self.hop == 0 || self.is_full() {
            return Some(SongBeats::default());
        }
        let frame_ms = self.hop as f64 * 1000.0 / f64::from(self.rate);
        let env = above_local_mean(&self.env);
        let window = (WINDOW_MS / frame_ms) as usize;
        let edge = (EDGE_MS / frame_ms) as usize;
        let from = env.len().saturating_sub(window);
        let head = &env[..env.len().min(window)];
        let tail = &env[from..];
        let beats = SongBeats {
            head: grid(head, frame_ms, 0, 0..head.len().min(edge), cancel),
            tail: grid(
                tail,
                frame_ms,
                from,
                tail.len().saturating_sub(edge)..tail.len(),
                cancel,
            ),
        };
        (!cancel.load(Ordering::Relaxed)).then_some(beats)
    }
}

/// Measures a complete audio file; `Ok(None)` when cancelled. A file too big or too long to
/// be measured has no beat.
pub fn beats_of_file(path: &Path, cancel: &AtomicBool) -> Result<Option<SongBeats>, DecodeError> {
    if std::fs::metadata(path)?.len() > MAX_FILE_BYTES {
        return Ok(Some(SongBeats::default()));
    }
    let mut b = OnsetBuilder::default();
    let finished = decode_mono(path, cancel, |mono, rate, _progress| {
        b.push(mono, rate);
        !b.is_full()
    })?;
    if b.is_full() {
        return Ok(Some(SongBeats::default()));
    }
    Ok(if finished {
        b.finish_unless(cancel)
    } else {
        None
    })
}

fn above_local_mean(env: &[f32]) -> Vec<f32> {
    let n = env.len();
    let mut sum = Vec::with_capacity(n + 1);
    sum.push(0.0f64);
    for &v in env {
        sum.push(sum[sum.len() - 1] + f64::from(v));
    }
    (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(LOCAL_MEAN), (i + LOCAL_MEAN + 1).min(n));
            (env[i] - ((sum[b] - sum[a]) / (b - a) as f64) as f32).max(0.0)
        })
        .collect()
}

/// Fits a grid to `raw` (which starts `offset` frames into the song); `edge` is the part of it
/// the transition uses.
fn grid(
    raw: &[f32],
    frame_ms: f64,
    offset: usize,
    edge: std::ops::Range<usize>,
    cancel: &AtomicBool,
) -> Option<BeatGrid> {
    let n = raw.len();
    if (n as f64) * frame_ms < MIN_WINDOW_MS {
        return None;
    }
    let env: Vec<f64> = (0..n)
        .map(|i| {
            let at = |j: usize| f64::from(raw[j.min(n - 1)]);
            0.25 * at(i.saturating_sub(1)) + 0.5 * at(i) + 0.25 * at(i + 1)
        })
        .collect();
    let mean = env.iter().sum::<f64>() / n as f64;
    let var = env.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / n as f64;
    if mean <= 1e-6 || var <= 1e-9 {
        return None;
    }
    let min_lag = (60_000.0 / MAX_BPM / frame_ms) as usize;
    let max_lag = (60_000.0 / MIN_BPM / frame_ms).ceil() as usize;
    // A cancelled job finds no tempo, quickly.
    let corr = |lag: usize| {
        if cancel.load(Ordering::Relaxed) {
            return 0.0;
        }
        (0..n - lag)
            .map(|i| (env[i] - mean) * (env[i + lag] - mean))
            .sum::<f64>()
            / (n - lag) as f64
            / var
    };
    let at = |x: f64| {
        let i = x as usize;
        let t = x - i as f64;
        env[i] * (1.0 - t) + env[(i + 1).min(n - 1)] * t
    };
    // Mean strength on the beats inside `span`.
    let score = |period: f64, phase: f64, span: &std::ops::Range<usize>| {
        let first = ((span.start as f64 - phase) / period).ceil().max(0.0);
        let (mut sum, mut beats, mut x) = (0.0, 0u32, phase + first * period);
        while x < span.end as f64 && x <= (n - 1) as f64 {
            sum += at(x);
            beats += 1;
            x += period;
        }
        sum / f64::from(beats.max(1))
    };
    let repeat = repeat_period(
        &corr,
        (REPEAT_MIN_MS / frame_ms) as usize,
        ((REPEAT_MAX_MS / frame_ms) as usize).min(n / 2),
    )?;
    // Of two tempos an octave apart the one nearer 120 BPM is the likelier.
    let weight = |lag: usize| {
        let octaves = (60_000.0 / (lag as f64 * frame_ms) / 120.0).log2();
        (-0.5 * octaves * octaves).exp()
    };
    let near: Vec<f64> = (min_lag - 1..=max_lag + 1).map(corr).collect();
    let mut tempos: Vec<(usize, f64)> = (min_lag..=max_lag)
        .zip(near.windows(3))
        .filter(|(_, c)| c[1] >= MIN_PERIODICITY && c[1] >= c[0] && c[1] >= c[2])
        .map(|(lag, c)| (lag, c[1] * weight(lag)))
        .collect();
    tempos.sort_by(|a, b| b.1.total_cmp(&a.1));
    let all = 0..n;
    let fit = |lag: usize| {
        let mut best = (0.0, lag as f64, 0.0);
        for step in -150..=150 {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let period = lag as f64 + f64::from(step) * 0.01;
            let mut phase = 0.0;
            while phase < period {
                let s = score(period, phase, &all);
                if s > best.0 {
                    best = (s, period, phase);
                }
                phase += 0.5;
            }
        }
        let (s, period, phase) = best;
        (s / mean >= MIN_CONTRAST && score(period, phase, &edge) / mean >= MIN_CONTRAST)
            .then_some((period, phase))
    };
    let (period, phase) = tempos
        .iter()
        .take(CANDIDATES)
        .filter_map(|&(lag, _)| fit(lag))
        .find(|&(period, _)| {
            let beats = repeat / period;
            REPEAT_BEATS.contains(&beats.round())
                && (beats - beats.round()).abs() < REPEAT_TOLERANCE
        })?;
    Some(BeatGrid {
        period_ms: period * frame_ms,
        // An onset is heard somewhere inside its frame.
        anchor_ms: (offset as f64 + phase + 0.5) * frame_ms,
    })
}

/// The shortest lag in `from..to` that the envelope nearly repeats best at, between frames.
fn repeat_period(corr: &impl Fn(usize) -> f64, from: usize, to: usize) -> Option<f64> {
    if to < from + 3 {
        return None;
    }
    let c: Vec<f64> = (from..to).map(corr).collect();
    let top = c.iter().copied().fold(0.0, f64::max);
    let i = (1..c.len() - 1).find(|&i| {
        c[i] > 0.0 && c[i] >= REPEAT_SHARE * top && c[i] >= c[i - 1] && c[i] >= c[i + 1]
    })?;
    let bend = c[i - 1] - 2.0 * c[i] + c[i + 1];
    let shift = if bend < 0.0 {
        0.5 * (c[i - 1] - c[i + 1]) / bend
    } else {
        0.0
    };
    Some((from + i) as f64 + shift)
}

/// Plans a crossfade of about `fade_ms` from a song that ends at `out_end_ms` (pulse `out`)
/// into one that starts at `in_start_ms` (pulse `inc`), so that their beats meet. `None` when
/// the tempos are too far apart.
pub fn plan_transition(
    out: BeatGrid,
    out_end_ms: u64,
    inc: BeatGrid,
    in_start_ms: u64,
    fade_ms: u64,
) -> Option<BeatTransition> {
    let same_tempo = inc.period_ms / out.period_ms;
    // Twice or half the tempo lines up as well.
    let speed = [same_tempo, same_tempo * 2.0, same_tempo / 2.0]
        .into_iter()
        .min_by(|a, b| (a - 1.0).abs().total_cmp(&(b - 1.0).abs()))?;
    // The limit itself is allowed: 520 over 500 is not quite 1.04 in floating point.
    let allowed = 1.0 - MAX_SPEED_CHANGE - 1e-9..=1.0 + MAX_SPEED_CHANGE + 1e-9;
    if !allowed.contains(&speed) || fade_ms == 0 {
        return None;
    }
    // Output time from the start of the incoming song to its first beat.
    let lead = (inc.anchor_ms - in_start_ms as f64).rem_euclid(inc.period_ms) / speed;
    let end = out_end_ms as f64;
    let nominal = end - fade_ms as f64;
    // The outgoing beat whose start is nearest to the set one.
    let k = ((nominal + lead - out.anchor_ms) / out.period_ms).round();
    let mut start = out.anchor_ms + k * out.period_ms - lead;
    // The first shared beat lies well inside the fade, not where the outgoing song is all but
    // gone: otherwise one beat earlier.
    while end - start <= 0.0 || lead > 0.75 * (end - start) {
        start -= out.period_ms;
    }
    // A short fade is not stretched into a long one for it.
    (start >= 0.0 && end - start <= 2.0 * fade_ms as f64).then(|| BeatTransition {
        fade_ms: (end - start).round() as u64,
        speed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 44_100;

    /// Adds a decaying burst every beat of `bpm`, the first at `first_ms`.
    fn drum(out: &mut [f32], bpm: f64, first_ms: f64, amp: f32, hz: f32, decay: f32) {
        let mut t = first_ms / 1000.0;
        while (t * f64::from(RATE)) < out.len() as f64 {
            let at = (t * f64::from(RATE)) as usize;
            for (i, s) in out[at..].iter_mut().take(RATE as usize / 8).enumerate() {
                let p = i as f32 / RATE as f32;
                *s += amp * (std::f32::consts::TAU * hz * p).sin() * (-p * decay).exp();
            }
            t += 60.0 / bpm;
        }
    }

    fn silence(secs: f64) -> Vec<f32> {
        vec![0.0; (secs * f64::from(RATE)) as usize]
    }

    fn clicks(bpm: f64, first_ms: f64, secs: f64) -> Vec<f32> {
        let mut out = silence(secs);
        drum(&mut out, bpm, first_ms, 0.8, 1_000.0, 400.0);
        out
    }

    fn noise(secs: f64, amp: f32) -> Vec<f32> {
        let mut seed = 1u32;
        silence(secs)
            .iter()
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                ((seed as f32 / u32::MAX as f32) - 0.5) * 2.0 * amp
            })
            .collect()
    }

    fn pad(secs: f64) -> Vec<f32> {
        noise(secs, 0.03)
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let p = i as f32 / RATE as f32;
                n + 0.12 * (std::f32::consts::TAU * 220.0 * p).sin()
                    + 0.06 * (std::f32::consts::TAU * 330.0 * p).sin()
            })
            .collect()
    }

    fn measure(pcm: &[f32]) -> SongBeats {
        let mut b = OnsetBuilder::default();
        for chunk in pcm.chunks(4096) {
            b.push(chunk, RATE);
        }
        b.finish()
    }

    /// Distance of `t` from the nearest beat of a track with a beat at `first_ms`.
    fn off_beat(t: f64, bpm: f64, first_ms: f64) -> f64 {
        let period = 60_000.0 / bpm;
        let d = (t - first_ms).rem_euclid(period);
        d.min(period - d)
    }

    fn assert_grid(grid: Option<BeatGrid>, bpm: f64, first_ms: f64) {
        let g = grid.unwrap_or_else(|| panic!("{bpm}: no grid"));
        assert!((g.bpm() - bpm).abs() < bpm * 0.002, "{bpm}: {}", g.bpm());
        for k in [0.0, 100.0] {
            let off = off_beat(g.anchor_ms + k * g.period_ms, bpm, first_ms);
            assert!(off < 30.0, "{bpm}, beat {k}: {off} ms");
        }
    }

    #[test]
    fn click_tracks_give_their_tempo_and_beats_at_both_ends() {
        for bpm in [90.0, 120.0, 128.0] {
            let beats = measure(&clicks(bpm, 250.0, 90.0));
            assert_grid(beats.head, bpm, 250.0);
            assert_grid(beats.tail, bpm, 250.0);
        }
    }

    #[test]
    fn a_beat_is_found_under_other_sounds() {
        let mut song = pad(60.0);
        drum(&mut song, 104.0, 400.0, 0.6, 55.0, 30.0);
        drum(
            &mut song,
            104.0,
            400.0 + 30_000.0 / 104.0,
            0.2,
            5_000.0,
            150.0,
        );
        assert_grid(measure(&song).head, 104.0, 400.0);
    }

    #[test]
    fn silence_noise_a_pad_and_short_audio_have_no_confident_beat() {
        assert_eq!(measure(&silence(30.0)), SongBeats::default());
        assert_eq!(measure(&noise(60.0, 0.5)), SongBeats::default());
        assert_eq!(measure(&pad(60.0)), SongBeats::default());
        assert_eq!(measure(&clicks(120.0, 0.0, 5.0)), SongBeats::default());
    }

    #[test]
    fn a_syncopated_figure_is_not_taken_for_the_beat() {
        // 100 BPM: kick and bass on "2 and" and "3 and" of the bar, snare on 2 and 4, quiet
        // hats in eighths. The dotted quarter is as regular as the beat, and alone it gave
        // 66.7 BPM.
        let mut song = silence(60.0);
        let mut at_each_bar = |at: f64, amp: f32, hz: f32, decay: f32| {
            drum(&mut song, 25.0, 300.0 + at, amp, hz, decay);
        };
        for at in [0.0, 900.0, 1_500.0] {
            at_each_bar(at, 0.6, 55.0, 30.0);
        }
        for at in [600.0, 1_800.0] {
            at_each_bar(at, 0.15, 2_000.0, 30.0);
        }
        for at in [0.0, 900.0] {
            at_each_bar(at, 0.25, 110.0, 3.0);
        }
        drum(&mut song, 200.0, 300.0, 0.03, 5_000.0, 150.0);
        let beats = measure(&song);
        // Only the tempo: with the syncopation this loud the grid may sit on the off beats.
        for grid in [beats.head, beats.tail] {
            let bpm = grid.expect("a grid").bpm();
            assert!((bpm - 100.0).abs() < 0.2, "{bpm}");
        }
    }

    #[test]
    fn a_pulse_that_stops_before_the_end_gives_no_tail_grid() {
        let mut song = clicks(120.0, 250.0, 70.0);
        song.extend(pad(20.0));
        let beats = measure(&song);
        assert!(beats.head.is_some());
        assert_eq!(beats.tail, None);
    }

    fn grid_of(bpm: f64, anchor_ms: f64) -> BeatGrid {
        BeatGrid {
            period_ms: 60_000.0 / bpm,
            anchor_ms,
        }
    }

    #[test]
    fn the_transition_puts_the_first_beat_of_the_next_song_on_a_beat() {
        let (out, inc) = (grid_of(124.0, 130.0), grid_of(128.0, 300.0));
        let t = plan_transition(out, 200_000, inc, 0, 6_000).unwrap();
        assert!((t.speed - 124.0 / 128.0).abs() < 1e-6);
        assert!(t.fade_ms.abs_diff(6_000) <= 500, "{}", t.fade_ms);
        let first_beat = (200_000 - t.fade_ms) as f64 + 300.0 / t.speed;
        assert!(off_beat(first_beat, 124.0, 130.0) < 2.0);
        // A trimmed start counts from where the song begins.
        let t = plan_transition(out, 200_000, inc, 10_000, 6_000).unwrap();
        let beat_in_song = 300.0 + (10_000.0f64 - 300.0).div_euclid(468.75) * 468.75 + 468.75;
        let first_beat = (200_000 - t.fade_ms) as f64 + (beat_in_song - 10_000.0) / t.speed;
        assert!(off_beat(first_beat, 124.0, 130.0) < 2.0);
    }

    #[test]
    fn a_short_fade_still_holds_a_shared_beat() {
        let t =
            plan_transition(grid_of(60.0, 0.0), 100_000, grid_of(60.0, 900.0), 0, 1_000).unwrap();
        assert_eq!(t.fade_ms, 1_900);
        // No room for it within twice the set length: the normal transition.
        assert!(
            plan_transition(grid_of(60.0, 0.0), 100_000, grid_of(60.0, 900.0), 0, 500).is_none()
        );
        // Exactly four percent is still allowed.
        let period = |period_ms| BeatGrid {
            period_ms,
            anchor_ms: 0.0,
        };
        assert!(plan_transition(period(500.0), 100_000, period(520.0), 0, 4_000).is_some());
        assert!(plan_transition(period(500.0), 100_000, period(480.0), 0, 4_000).is_some());
    }

    #[test]
    fn cancelled_too_long_or_too_big_is_not_measured_and_huge_samples_do_no_harm() {
        let mut song = clicks(120.0, 250.0, 30.0);
        song[1_000] = f32::MAX;
        song[2_000] = f32::NAN;
        let mut b = OnsetBuilder::default();
        b.push(&song, RATE);
        assert_grid(b.finish().head, 120.0, 250.0);

        let mut b = OnsetBuilder::default();
        b.push(&song, RATE);
        assert_eq!(b.finish_unless(&AtomicBool::new(true)), None);

        // One sample per onset frame.
        let mut b = OnsetBuilder::default();
        b.push(&vec![0.1; MAX_FRAMES + 2], FRAMES_PER_SEC);
        assert!(b.is_full());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        assert_eq!(
            beats_of_file(&path, &AtomicBool::new(false)).unwrap(),
            Some(SongBeats::default())
        );
    }

    #[test]
    fn the_speed_never_changes_by_more_than_four_percent() {
        let out = grid_of(120.0, 0.0);
        let plan = |bpm| plan_transition(out, 100_000, grid_of(bpm, 0.0), 0, 4_000);
        assert!(plan(128.0).is_none());
        assert!(plan(90.0).is_none());
        // Half and double tempo line up without any change.
        assert!((plan(60.0).unwrap().speed - 1.0).abs() < 1e-6);
        assert!((plan(122.0).unwrap().speed - 120.0 / 122.0).abs() < 1e-6);
    }
}
