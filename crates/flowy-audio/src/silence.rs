//! Leading silence trimming for decoded tracks (off by default): "Şarkı başındaki sessizliği
//! atla".
//!
//! Runs on the decode worker. Audio is classified in 20 ms windows: a window is silent only
//! when its peak is at or below −70 dBFS *and* its RMS at or below −80 dBFS, so quiet music
//! (a −55 dBFS classical intro, a fade-out tail) always plays.
//!
//! - Leading: only when decoding starts at 0 ms. The opening silent run is cut only if it
//!   lasts at least [`MIN_TRIM_SECS`]; at most [`MAX_LEADING_TRIM_SECS`] is cut.
//! - Everything after the first audible window plays unchanged: silence inside a track or
//!   at its end is never removed, so the track's end and duration stay as reported.

/// Window peak at or below −70 dBFS…
pub const SILENCE_PEAK: f32 = 3.162_277_7e-4;
/// …and window RMS at or below −80 dBFS.
pub const SILENCE_RMS: f32 = 1.0e-4;
/// Classification window.
pub const WINDOW_MS: u32 = 20;
/// Shorter silent runs are never trimmed.
pub const MIN_TRIM_SECS: f32 = 1.5;
/// At most this much is cut from the start of a track.
pub const MAX_LEADING_TRIM_SECS: usize = 10;

/// True when the interleaved window is silent (peak and RMS below the thresholds).
pub fn is_silent(window: &[f32]) -> bool {
    if window.is_empty() {
        return true;
    }
    let mut peak = 0.0f32;
    let mut sum = 0.0f64;
    for s in window {
        let a = s.abs();
        if a.is_nan() || a > SILENCE_PEAK {
            return false;
        }
        peak = peak.max(a);
        sum += (*s as f64) * (*s as f64);
    }
    let rms = (sum / window.len() as f64).sqrt() as f32;
    peak <= SILENCE_PEAK && rms <= SILENCE_RMS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    /// Collecting the opening silent run.
    #[default]
    Leading,
    Body,
}

/// Per-source trimming state, owned by the decode worker.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SilenceTrim {
    phase: Phase,
    /// Samples not yet classified (less than one window).
    pending: Vec<f32>,
    /// The opening silent run while it is still shorter than [`MIN_TRIM_SECS`] (it may yet
    /// play). Once that long it is certain to be cut: it is dropped and only counted, so at
    /// most 1.5 s of audio is ever held back.
    lead: Vec<f32>,
    /// Leading frames already cut.
    cut: u64,
}

/// Sizes in samples for one format.
#[derive(Debug, Clone, Copy)]
pub struct TrimFormat {
    pub rate: u32,
    pub channels: usize,
}

impl TrimFormat {
    fn ch(&self) -> usize {
        self.channels.max(1)
    }
    fn window(&self) -> usize {
        ((self.rate as usize * WINDOW_MS as usize / 1000).max(1)) * self.ch()
    }
    fn secs(&self, s: f32) -> usize {
        (self.rate as f32 * s) as usize * self.ch()
    }
}

impl SilenceTrim {
    /// Decoding (re)starts at `ms`: leading silence is trimmed only from the very beginning.
    pub fn restart(&mut self, ms: u64) {
        self.phase = if ms == 0 { Phase::Leading } else { Phase::Body };
        self.pending.clear();
        self.lead.clear();
        self.cut = 0;
    }

    /// Turns a freshly decoded chunk into what may be queued now (written back into
    /// `chunk`). Returns the leading frames dropped.
    pub fn process(&mut self, chunk: &mut Vec<f32>, fmt: TrimFormat) -> u64 {
        if self.phase == Phase::Body && self.pending.is_empty() {
            // Past the start: the chunk plays as is.
            return 0;
        }
        let w = fmt.window();
        let mut pending = std::mem::take(&mut self.pending);
        pending.append(chunk);
        let mut dropped = 0;
        let mut start = 0;
        while pending.len() - start >= w {
            dropped += self.route(&pending[start..start + w], fmt, chunk);
            start += w;
        }
        pending.drain(..start);
        if self.phase == Phase::Body {
            // The leading run is over: the unclassified remainder plays too.
            chunk.append(&mut pending);
        }
        self.pending = pending;
        dropped
    }

    /// Routes one classified window; appends releasable samples to `out`.
    fn route(&mut self, win: &[f32], fmt: TrimFormat, out: &mut Vec<f32>) -> u64 {
        let silent = is_silent(win);
        let ch = fmt.ch();
        match self.phase {
            Phase::Leading => {
                if silent {
                    self.lead.extend_from_slice(win);
                    if self.cut == 0 && self.lead.len() < fmt.secs(MIN_TRIM_SECS) {
                        return 0;
                    }
                    // Long enough to be cut: drop it now.
                    let n = (self.lead.len() / ch) as u64;
                    self.lead.clear();
                    self.cut += n;
                    if self.cut >= (fmt.secs(MAX_LEADING_TRIM_SECS as f32) / ch) as u64 {
                        // Cap reached: the rest plays.
                        self.phase = Phase::Body;
                    }
                    n
                } else {
                    // Music starts; a short opening silence (never cut yet) plays.
                    self.phase = Phase::Body;
                    out.append(&mut self.lead);
                    out.extend_from_slice(win);
                    0
                }
            }
            Phase::Body => {
                out.extend_from_slice(win);
                0
            }
        }
    }

    /// End of stream: appends what still has to play to `out`; returns the leading frames
    /// dropped (a track that is silent from the start).
    pub fn finish(&mut self, out: &mut Vec<f32>, fmt: TrimFormat) -> u64 {
        let pending = std::mem::take(&mut self.pending);
        let mut lead_dropped = 0;
        if self.phase == Phase::Leading {
            let mut lead = std::mem::take(&mut self.lead);
            let silent_rest = is_silent(&pending);
            if silent_rest {
                lead.extend_from_slice(&pending);
            }
            if self.cut > 0 || lead.len() >= fmt.secs(MIN_TRIM_SECS) {
                lead_dropped = (lead.len() / fmt.ch()) as u64;
            } else {
                out.extend_from_slice(&lead);
            }
            if !silent_rest {
                out.extend_from_slice(&pending);
            }
        } else {
            out.extend_from_slice(&pending);
        }
        self.phase = Phase::Body;
        lead_dropped
    }

    /// Trimming was switched off: stop trimming and move everything held into `out`
    /// (before it).
    pub fn disable(&mut self, out: &mut Vec<f32>) {
        self.phase = Phase::Body;
        if self.lead.is_empty() && self.pending.is_empty() {
            return;
        }
        let mut all = std::mem::take(&mut self.lead);
        all.append(&mut self.pending);
        all.append(out);
        *out = all;
    }

    /// Samples currently held back (under 1.5 s of audio plus one window).
    pub fn held_len(&self) -> usize {
        self.lead.len() + self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 kHz rate, mono: a 20 ms window is 20 samples, 1.5 s is 1500.
    const F: TrimFormat = TrimFormat {
        rate: 1000,
        channels: 1,
    };
    const LOUD: f32 = 0.1;
    /// −55 dBFS: quiet music, never trimmed.
    const QUIET_MUSIC: f32 = 1.78e-3;

    fn tone(amp: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| if i % 2 == 0 { amp } else { -amp })
            .collect()
    }

    fn run(t: &mut SilenceTrim, parts: &[Vec<f32>]) -> (Vec<f32>, u64) {
        let mut out = Vec::new();
        let mut lead = 0;
        for p in parts {
            let mut c = p.clone();
            lead += t.process(&mut c, F);
            out.extend_from_slice(&c);
        }
        let l = t.finish(&mut out, F);
        (out, lead + l)
    }

    #[test]
    fn window_classification_uses_peak_and_rms() {
        assert!(is_silent(&[0.0; 40]));
        assert!(is_silent(&tone(5e-5, 40))); // −86 dBFS
        assert!(!is_silent(&tone(QUIET_MUSIC, 40)));
        // A single click above −70 dBFS makes the window audible.
        let mut w = vec![0.0; 40];
        w[7] = 1e-3;
        assert!(!is_silent(&w));
        // Peak just under −70 dBFS but RMS above −80 dBFS: audible.
        assert!(!is_silent(&tone(3.0e-4, 40)));
    }

    #[test]
    fn quiet_intro_at_minus_55_dbfs_is_kept() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let (out, lead) = run(&mut t, &[tone(QUIET_MUSIC, 3000), tone(LOUD, 1000)]);
        assert_eq!(lead, 0);
        assert_eq!(out.len(), 4000);
    }

    #[test]
    fn long_leading_silence_is_cut_short_silence_kept() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let (out, lead) = run(&mut t, &[vec![0.0; 2000], tone(LOUD, 500)]);
        assert_eq!(lead, 2000);
        assert_eq!(out, tone(LOUD, 500));

        let mut t = SilenceTrim::default();
        t.restart(0);
        let (out, lead) = run(&mut t, &[vec![0.0; 1000], tone(LOUD, 500)]);
        assert_eq!(lead, 0, "1 s of silence is shorter than the 1.5 s minimum");
        assert_eq!(out.len(), 1500);
    }

    #[test]
    fn leading_trim_is_capped_at_ten_seconds() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let (out, lead) = run(&mut t, &[vec![0.0; 12_000], tone(LOUD, 500)]);
        assert_eq!(lead, 10_000);
        // The rest of the silence plays (it is not trailing).
        assert_eq!(out.len(), 2000 + 500);
    }

    #[test]
    fn silence_inside_and_at_the_end_of_the_track_always_plays() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let parts = [
            tone(LOUD, 500),
            vec![0.0; 3000],
            tone(LOUD, 500),
            vec![0.0; 12_000],
        ];
        let want: Vec<f32> = parts.concat();
        let (out, lead) = run(&mut t, &parts);
        assert_eq!(lead, 0);
        assert_eq!(
            out, want,
            "nothing after the first audible window is touched"
        );
    }

    #[test]
    fn nothing_is_held_back_once_the_music_started() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let mut a = tone(LOUD, 510);
        t.process(&mut a, F);
        assert_eq!(
            a.len(),
            510,
            "the partial window after the start is not held"
        );
        let mut b = vec![0.0; 12_000];
        t.process(&mut b, F);
        assert_eq!(b.len(), 12_000);
        assert_eq!(t.held_len(), 0);
    }

    #[test]
    fn at_most_the_minimum_run_is_held_back() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let mut dropped = 0;
        for _ in 0..8 {
            let mut c = vec![0.0; 1000];
            dropped += t.process(&mut c, F);
            assert!(c.is_empty());
            assert!(t.held_len() < 1500 + 20, "{}", t.held_len());
        }
        assert_eq!(dropped + t.held_len() as u64, 8000);
        let mut c = tone(LOUD, 500);
        dropped += t.process(&mut c, F);
        assert_eq!(dropped, 8000);
        assert_eq!(c, tone(LOUD, 500));
    }

    #[test]
    fn no_leading_trim_after_a_seek_into_the_track() {
        let mut t = SilenceTrim::default();
        t.restart(30_000);
        let (out, lead) = run(&mut t, &[vec![0.0; 3000], tone(LOUD, 500)]);
        assert_eq!(lead, 0);
        assert_eq!(out.len(), 3500);
    }

    #[test]
    fn disabling_releases_what_was_held_in_order() {
        let mut t = SilenceTrim::default();
        t.restart(0);
        let mut a = vec![0.0; 900];
        t.process(&mut a, F);
        assert!(a.is_empty());
        let mut next = tone(LOUD, 10);
        t.disable(&mut next);
        assert_eq!(next.len(), 910);
        assert_eq!(&next[900..], &tone(LOUD, 10)[..]);
        assert_eq!(t.held_len(), 0);
    }
}
