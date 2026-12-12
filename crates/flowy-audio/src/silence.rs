//! Leading/trailing silence trimming for decoded tracks (off by default).
//!
//! Runs on the decode worker: leading silence is dropped before it reaches the PCM queue
//! (only when decoding starts at the beginning of the track). A silent run is held back
//! from the queue until music follows (released unchanged) or the stream ends (dropped).
//! Silence inside a track is therefore never removed.

/// −50 dBFS.
pub const SILENCE_THRESHOLD: f32 = 0.003_162_277_6;
/// While trimming, the decoder runs this many seconds ahead, and a silent run up to this
/// long is held back. Longer than the 12 s crossfade maximum, so a crossfade sees the
/// trimmed end in time.
pub const TRIM_LOOKAHEAD_SECS: usize = 15;

fn audible(frame: &[f32]) -> bool {
    frame.iter().any(|s| s.abs() > SILENCE_THRESHOLD)
}

/// Number of whole frames at the start of `buf` that are silent.
pub fn leading_silent_frames(buf: &[f32], ch: usize) -> usize {
    let ch = ch.max(1);
    buf.chunks_exact(ch).take_while(|f| !audible(f)).count()
}

/// Number of whole frames at the end of `buf` that are silent.
pub fn trailing_silent_frames(buf: &[f32], ch: usize) -> usize {
    let ch = ch.max(1);
    buf.chunks_exact(ch)
        .rev()
        .take_while(|f| !audible(f))
        .count()
}

/// Per-source trimming state, owned by the decode worker.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SilenceTrim {
    /// Still looking for the first audible frame.
    leading: bool,
    /// The current silent run, held back from the queue until music follows (then it is
    /// released) or the stream ends (then it is dropped).
    held: Vec<f32>,
}

impl SilenceTrim {
    /// Decoding (re)starts at `ms`: leading silence is trimmed only from the very beginning.
    pub fn restart(&mut self, ms: u64) {
        self.leading = ms == 0;
        self.held.clear();
    }

    /// Turns a freshly decoded chunk into what may be queued now: leading silence is dropped,
    /// a trailing silent run is held back. A held run longer than `max_hold` samples is
    /// released (it cannot be trailing silence we are able to cut). Returns the leading
    /// frames dropped.
    pub fn process(&mut self, chunk: &mut Vec<f32>, ch: usize, max_hold: usize) -> u64 {
        let ch = ch.max(1);
        chunk.truncate(chunk.len() - chunk.len() % ch);
        let mut dropped = 0;
        if self.leading {
            let n = leading_silent_frames(chunk, ch);
            chunk.drain(..n * ch);
            dropped = n as u64;
            if chunk.is_empty() {
                return dropped;
            }
            self.leading = false;
        }
        let silent = trailing_silent_frames(chunk, ch) * ch;
        if silent == chunk.len() {
            self.held.append(chunk);
            if self.held.len() > max_hold {
                std::mem::swap(chunk, &mut self.held);
            }
        } else {
            let tail = chunk.split_off(chunk.len() - silent);
            let mut out = std::mem::replace(&mut self.held, tail);
            out.append(chunk);
            *chunk = out;
        }
        dropped
    }

    /// End of stream: the held silent run is trailing silence; returns how many samples
    /// were dropped.
    pub fn finish(&mut self) -> usize {
        let n = self.held.len();
        self.held = Vec::new();
        n
    }

    /// Trimming was switched off: stop trimming and move any held samples into `out`
    /// (they go to the queue before it).
    pub fn disable(&mut self, out: &mut Vec<f32>) {
        self.leading = false;
        if !self.held.is_empty() {
            let mut held = std::mem::take(&mut self.held);
            held.append(out);
            *out = held;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOUD: f32 = 0.01; // −40 dBFS
    const QUIET: f32 = 0.001; // −60 dBFS

    #[test]
    fn detects_leading_and_trailing_silence_per_frame() {
        let buf = [0.0, 0.0, QUIET, -QUIET, 0.0, LOUD, 0.5, 0.5, QUIET, 0.0];
        assert_eq!(leading_silent_frames(&buf, 2), 2);
        assert_eq!(trailing_silent_frames(&buf, 2), 1);
        assert_eq!(leading_silent_frames(&[0.0; 6], 2), 3);
        assert_eq!(trailing_silent_frames(&[LOUD; 6], 2), 0);
        // The −50 dBFS threshold itself counts as silence.
        assert_eq!(leading_silent_frames(&[SILENCE_THRESHOLD, 0.004], 1), 1);
    }

    const HOLD: usize = 1000;

    #[test]
    fn leading_trim_stops_at_the_first_audible_frame() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let mut a = vec![0.0; 8];
        assert_eq!(t.process(&mut a, 2, HOLD), 4);
        assert!(a.is_empty());
        let mut b = vec![0.0, 0.0, LOUD, 0.0, LOUD, LOUD];
        assert_eq!(t.process(&mut b, 2, HOLD), 1);
        assert_eq!(b, vec![LOUD, 0.0, LOUD, LOUD]);
    }

    #[test]
    fn silence_inside_the_track_is_released_when_music_follows() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let mut a = vec![LOUD, LOUD, 0.0, 0.0];
        t.process(&mut a, 2, HOLD);
        assert_eq!(a, vec![LOUD, LOUD]); // trailing silent frame held back
        let mut b = vec![0.0; 6];
        t.process(&mut b, 2, HOLD);
        assert!(b.is_empty());
        let mut c = vec![LOUD, LOUD];
        assert_eq!(t.process(&mut c, 2, HOLD), 0);
        // Everything held comes back, in order, before the music.
        assert_eq!(c.len(), 2 + 6 + 2);
        assert_eq!(&c[8..], &[LOUD, LOUD]);
        assert_eq!(t.finish(), 0);
    }

    #[test]
    fn trailing_silence_is_dropped_at_the_end() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let mut a = vec![LOUD, LOUD, QUIET, 0.0];
        t.process(&mut a, 2, HOLD);
        let mut b = vec![0.0; 6];
        t.process(&mut b, 2, HOLD);
        assert_eq!(t.finish(), 8);
    }

    #[test]
    fn a_silent_run_longer_than_the_hold_limit_is_released() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let mut a = vec![LOUD, LOUD];
        t.process(&mut a, 2, 4);
        let mut b = vec![0.0; 4];
        t.process(&mut b, 2, 4);
        assert!(b.is_empty());
        let mut c = vec![0.0; 2];
        t.process(&mut c, 2, 4);
        assert_eq!(c.len(), 6);
    }

    #[test]
    fn no_leading_trim_after_a_seek_into_the_track() {
        let mut t = SilenceTrim::default();
        t.restart(30_000);
        let mut a = vec![0.0, 0.0, LOUD, LOUD];
        assert_eq!(t.process(&mut a, 2, HOLD), 0);
        assert_eq!(a.len(), 4);
    }

    #[test]
    fn disabling_releases_what_was_held() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let mut a = vec![LOUD, LOUD, 0.0, 0.0];
        t.process(&mut a, 2, HOLD);
        let mut next = vec![0.5, 0.5];
        t.disable(&mut next);
        assert_eq!(next, vec![0.0, 0.0, 0.5, 0.5]);
        assert_eq!(t.finish(), 0);
    }
}
