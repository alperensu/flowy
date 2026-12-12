//! Two-source mixer: gapless hand-over or equal-power crossfade between the playing and the next track.

use std::f32::consts::FRAC_PI_2;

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
        }
    }

    pub fn set_crossfade_ms(&mut self, ms: u32) {
        self.crossfade_ms = ms;
    }

    pub fn set_format(&mut self, rate: u32, channels: usize) {
        self.rate = rate;
        self.channels = channels.max(1);
    }

    /// Replaces the playing source; any running crossfade is abandoned.
    pub fn set_current(&mut self, s: Option<S>) {
        self.cur = s;
        self.fade = None;
    }

    pub fn set_next(&mut self, s: Option<S>) {
        self.next = s;
        self.fade = None;
    }

    pub fn current(&self) -> Option<&S> {
        self.cur.as_ref()
    }

    pub fn current_mut(&mut self) -> Option<&mut S> {
        self.cur.as_mut()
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

            if self.fade.is_none()
                && cf_frames > 0
                && self.next.as_ref().is_some_and(|n| n.primed())
                && let Some(rem) = cur.remaining_frames()
                && rem <= cf_frames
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
                }
                continue;
            }

            // Read only up to the point where a crossfade has to begin.
            let mut req = out.len() - filled;
            if cf_frames > 0
                && self.next.is_some()
                && let Some(rem) = cur.remaining_frames()
                && rem > cf_frames
            {
                req = req.min(((rem - cf_frames) as usize * ch).max(ch));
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
                if res.failure.is_some() {
                    break;
                }
            }
        }
        res.samples = filled;
        res
    }
}
