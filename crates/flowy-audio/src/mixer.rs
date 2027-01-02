//! Two-source mixer: gapless hand-over or equal-power crossfade between the playing and the next track.

use std::f32::consts::FRAC_PI_2;

use crate::transition::{BLOCK_MS, natural_fade_start, shortened_crossfade};

/// Equal-power crossfade gains `(outgoing, incoming)` for `elapsed_ms` into a `total_ms` fade.
pub fn crossfade_gains(elapsed_ms: u32, total_ms: u32) -> (f32, f32) {
    if total_ms == 0 {
        return (0.0, 1.0);
    }
    gains_at(elapsed_ms as f32 / total_ms as f32)
}

fn gains_at(t: f32) -> (f32, f32) {
    let (s, c) = (t.clamp(0.0, 1.0) * FRAC_PI_2).sin_cos();
    (c, s)
}

/// Why a source stopped before its natural end.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceFailure {
    /// The stream URL is no longer valid (HTTP 403/410); re-resolve and reload.
    Expired {
        at_ms: u64,
    },
    Other(String),
}

/// Interleaved f32 frames at the output rate/channel layout.
pub trait FrameSource {
    /// Copies up to `out.len()` ready samples (whole frames) without blocking. Fewer than requested
    /// means either the source is `finished` or it is starved (data not decoded yet).
    fn read(&mut self, out: &mut [f32]) -> usize;
    /// Samples that `read` can return right now.
    fn available(&self) -> usize;
    /// End reached (or failed) and everything has been read.
    fn finished(&self) -> bool;
    /// Output frames left until the natural end, if the duration is known.
    fn remaining_frames(&self) -> Option<u64>;
    /// Set when the source ended because of an error rather than reaching its end.
    fn take_failure(&mut self) -> Option<SourceFailure>;
    /// The source has decoded PCM ready. An unprimed next source never starts a crossfade and
    /// never takes over: the mixer will not trade a playing track for silence.
    fn primed(&self) -> bool {
        self.available() > 0
    }
    /// Level envelope (RMS per block) of the last `tail_frames` frames, written to `out`, when the
    /// whole remaining track is already decoded; `false` when it is not (or unknown). Used by
    /// smart transitions to find a natural fade-out.
    fn tail_envelope(
        &self,
        _tail_frames: usize,
        _block_frames: usize,
        _out: &mut Vec<f32>,
    ) -> bool {
        false
    }
}

/// What happened during one `Mixer::mix` call.
#[derive(Debug, Default, PartialEq)]
pub struct MixResult {
    /// Samples written to the output (less than requested only when idle).
    pub samples: usize,
    /// Tracks that finished normally (the next one, if any, took over).
    pub ended: u32,
    /// A source that stopped because of an error (not counted in `ended`).
    pub failure: Option<SourceFailure>,
    /// The current source had no data ready: the caller should treat this as buffering.
    pub starved: bool,
    /// The current track ended while the next source had no PCM yet: the next source was dropped
    /// instead of taking over, so the caller must treat the preload as failed.
    pub next_unprimed: bool,
}

struct Fade {
    elapsed: u64,
    total: u64,
}

pub struct Mixer<S: FrameSource> {
    cur: Option<S>,
    next: Option<S>,
    fade: Option<Fade>,
    /// Set when a crossfade begins; read (and cleared) by [`Mixer::take_crossfade_started`].
    fade_started: bool,
    crossfade_ms: u32,
    rate: u32,
    channels: usize,
    scratch_a: Vec<f32>,
    scratch_b: Vec<f32>,
    /// Smart transitions: shorten the crossfade to a natural fade-out of the outgoing track.
    smart: bool,
    /// The next track follows the current one on the same album: hand over gaplessly.
    next_gapless: bool,
    /// Crossfade length (frames) that puts the next track's beat on the current one's; it
    /// replaces the set length (and smart shortening) for this hand-over.
    beat: Option<u64>,
    /// The moment for `beat` had passed: the set length is used.
    beat_missed: bool,
    /// Crossfade length (frames) planned for the current track's end, once decided.
    plan: Option<u64>,
    plan_decided: bool,
    env: Vec<f32>,
}

impl<S: FrameSource> Mixer<S> {
    pub fn new(rate: u32, channels: usize) -> Self {
        Mixer {
            cur: None,
            next: None,
            fade: None,
            fade_started: false,
            crossfade_ms: 0,
            rate,
            channels: channels.max(1),
            scratch_a: Vec::new(),
            scratch_b: Vec::new(),
            smart: false,
            next_gapless: false,
            beat: None,
            beat_missed: false,
            plan: None,
            plan_decided: false,
            env: Vec::new(),
        }
    }

    /// Smart transitions on or off (see [`crate::transition`]).
    pub fn set_smart(&mut self, on: bool) {
        self.smart = on;
        if !on {
            self.plan = None;
            self.plan_decided = false;
        }
    }

    /// Whether the transition to the queued next track must be gapless (same album).
    pub fn set_next_gapless(&mut self, gapless: bool) {
        self.next_gapless = gapless;
    }

    /// The crossfade length planned for the current track (frames), if a natural fade was found.
    pub fn planned_crossfade_frames(&self) -> Option<u64> {
        self.plan
    }

    /// Beat-matched crossfade length for the coming hand-over (`None`: the set one).
    pub fn set_beat_fade(&mut self, frames: Option<u64>) {
        self.beat = frames;
    }

    /// True once when the beat-matched start could not be kept.
    pub fn take_beat_missed(&mut self) -> bool {
        std::mem::take(&mut self.beat_missed)
    }

    fn reset_plan(&mut self) {
        self.beat = None;
        self.plan = None;
        self.plan_decided = false;
    }

    pub fn set_crossfade_ms(&mut self, ms: u32) {
        self.crossfade_ms = ms;
    }

    pub fn set_format(&mut self, rate: u32, channels: usize) {
        self.rate = rate;
        self.channels = channels.max(1);
        // A plan counted in old-format frames no longer holds.
        self.reset_plan();
    }

    /// Replaces the playing source; any running crossfade is abandoned.
    pub fn set_current(&mut self, s: Option<S>) {
        self.cur = s;
        self.fade = None;
        self.reset_plan();
    }

    pub fn set_next(&mut self, s: Option<S>) {
        self.next = s;
        self.fade = None;
        self.beat = None;
    }

    pub fn current(&self) -> Option<&S> {
        self.cur.as_ref()
    }

    pub fn current_mut(&mut self) -> Option<&mut S> {
        self.cur.as_mut()
    }

    /// Removes the current source.
    pub fn take_current(&mut self) -> Option<S> {
        self.fade = None;
        self.cur.take()
    }

    pub fn next_mut(&mut self) -> Option<&mut S> {
        self.next.as_mut()
    }

    pub fn has_next(&self) -> bool {
        self.next.is_some()
    }

    /// Aborts a running crossfade by dropping the incoming track (used on seek). Returns
    /// whether an incoming track was dropped.
    pub fn cancel_crossfade(&mut self) -> bool {
        if self.fade.take().is_some() {
            self.next = None;
            return true;
        }
        false
    }

    /// True once after a crossfade into the next track began (also if it already finished).
    pub fn take_crossfade_started(&mut self) -> bool {
        std::mem::take(&mut self.fade_started)
    }

    pub fn is_fading(&self) -> bool {
        self.fade.is_some()
    }

    /// Frames of the running crossfade already mixed (the fade clock), if one is running.
    pub fn fade_elapsed_frames(&self) -> Option<u64> {
        self.fade.as_ref().map(|f| f.elapsed)
    }

    /// Fills `out` (whole frames) with the mix.
    pub fn mix(&mut self, out: &mut [f32]) -> MixResult {
        let ch = self.channels;
        let mut res = MixResult::default();
        let mut filled = 0;
        let cf_frames = self.crossfade_ms as u64 * self.rate as u64 / 1000;

        while out.len() - filled >= ch {
            if self.cur.is_none() {
                match self.next.take() {
                    Some(n) if n.primed() => {
                        self.cur = Some(n);
                        self.fade = None;
                        self.reset_plan();
                    }
                    Some(_) => {
                        // Not ready at the boundary: never hand over to silence.
                        res.next_unprimed = true;
                        self.fade = None;
                        break;
                    }
                    None => break,
                }
            }
            let cur = self.cur.as_mut().expect("current present");

            // Effective crossfade length for this hand-over: none for the same album, shortened
            // to the outgoing track's natural fade-out when smart transitions found one.
            let mut cf_eff = if self.next_gapless { 0 } else { cf_frames };
            if cf_eff > 0
                && self.fade.is_none()
                && let Some(beat) = self.beat
            {
                // Starting late would put the beats side by side: then no beat matching.
                let slack = u64::from(self.rate / 20);
                if self.next.as_ref().is_some_and(|n| n.primed())
                    && cur.remaining_frames().is_some_and(|rem| rem + slack < beat)
                {
                    self.beat = None;
                    self.beat_missed = true;
                } else {
                    cf_eff = beat;
                }
            }
            if self.smart
                && cf_eff > 0
                && self.beat.is_none()
                && self.fade.is_none()
                && self.next.is_some()
            {
                if !self.plan_decided
                    && let Some(rem) = cur.remaining_frames()
                    && rem <= cf_frames + self.rate as u64
                {
                    let block = (self.rate as usize * BLOCK_MS as usize / 1000).max(1);
                    let tail = (cf_frames + self.rate as u64) as usize;
                    if cur.tail_envelope(tail, block, &mut self.env) {
                        self.plan_decided = true;
                        if let Some(start) = natural_fade_start(&self.env, BLOCK_MS) {
                            self.plan = Some(shortened_crossfade(
                                cf_frames,
                                self.rate,
                                self.env.len(),
                                start,
                                block,
                            ));
                        }
                    } else if rem <= cf_frames {
                        // The tail is not decoded in time: keep the set length.
                        self.plan_decided = true;
                    }
                }
                if let Some(p) = self.plan {
                    cf_eff = cf_eff.min(p);
                }
            }

            if self.fade.is_none()
                && cf_eff > 0
                && self.next.as_ref().is_some_and(|n| n.primed())
                && let Some(rem) = cur.remaining_frames()
                && rem <= cf_eff
            {
                self.fade = Some(Fade {
                    elapsed: 0,
                    total: rem.max(1),
                });
                self.fade_started = true;
            }

            if let (Some(fade), Some(next)) = (self.fade.as_mut(), self.next.as_mut()) {
                if cur.finished() {
                    // Outgoing track ended early: the incoming one takes over.
                    if let Some(f) = cur.take_failure() {
                        res.failure = Some(f);
                    } else {
                        res.ended += 1;
                    }
                    self.cur = self.next.take();
                    self.fade = None;
                    self.reset_plan();
                    continue;
                }
                let want = ((out.len() - filled) / ch) as u64;
                let cur_frames = (cur.available() / ch) as u64;
                let avail_b = if next.finished() {
                    u64::MAX
                } else {
                    (next.available() / ch) as u64
                };
                if avail_b == 0 {
                    // The incoming track is buffering: freeze the fade. The outgoing track keeps
                    // playing at its held gain and the fade clock stands still until PCM arrives.
                    // Small steps so the fade resumes as soon as the decoder catches up.
                    let step = (self.rate as u64 / 100).max(1);
                    let n = want.min(cur_frames).min(step) as usize;
                    if n == 0 {
                        res.starved = true;
                        break;
                    }
                    let (go, _) = gains_at(fade.elapsed as f32 / fade.total as f32);
                    let len = n * ch;
                    let got = cur.read(&mut out[filled..filled + len]);
                    out[filled + got..filled + len].fill(0.0);
                    for s in &mut out[filled..filled + len] {
                        *s *= go;
                    }
                    filled += len;
                    continue;
                }
                let n = want
                    .min(fade.total - fade.elapsed)
                    .min(cur_frames)
                    .min(avail_b) as usize;
                if n == 0 {
                    res.starved = true;
                    break;
                }
                let len = n * ch;
                self.scratch_a.resize(len, 0.0);
                self.scratch_b.resize(len, 0.0);
                let got_a = cur.read(&mut self.scratch_a);
                let got_b = next.read(&mut self.scratch_b);
                self.scratch_a[got_a..].fill(0.0);
                self.scratch_b[got_b..].fill(0.0);
                for i in 0..n {
                    let (go, gi) = gains_at((fade.elapsed + i as u64) as f32 / fade.total as f32);
                    for c in 0..ch {
                        out[filled + i * ch + c] =
                            self.scratch_a[i * ch + c] * go + self.scratch_b[i * ch + c] * gi;
                    }
                }
                filled += len;
                fade.elapsed += n as u64;
                if fade.elapsed >= fade.total {
                    if let Some(f) = cur.take_failure() {
                        res.failure = Some(f);
                    } else {
                        res.ended += 1;
                    }
                    self.cur = self.next.take();
                    self.fade = None;
                    self.reset_plan();
                }
                continue;
            }

            // Read only up to the point where a crossfade has to begin.
            let mut req = out.len() - filled;
            if cf_eff > 0
                && self.next.is_some()
                && let Some(rem) = cur.remaining_frames()
                && rem > cf_eff
            {
                req = req.min(((rem - cf_eff) as usize * ch).max(ch));
            }
            let got = cur.read(&mut out[filled..filled + req]);
            filled += got;
            if got < req {
                if !cur.finished() {
                    res.starved = true;
                    break;
                }
                if let Some(f) = cur.take_failure() {
                    res.failure = Some(f);
                } else {
                    res.ended += 1;
                }
                self.cur = None;
                self.reset_plan();
                if res.failure.is_some() {
                    break;
                }
            }
        }
        res.samples = filled;
        res
    }
}
