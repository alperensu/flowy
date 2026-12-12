//! Sleep-timer volume fade. The engine multiplies the output volume by [`VolumeFade::gain`];
//! the audio callback ramps towards it, so the fade is heard immediately (not after the ring
//! buffer) and a Pause at the end cuts at silence. The user's volume is never changed.

/// After a cancel (or the next Play) the gain comes back over this long.
pub const RESTORE_MS: f64 = 400.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Idle,
    Out {
        from: f32,
        total_ms: f64,
        elapsed_ms: f64,
    },
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VolumeFade {
    gain: f32,
    mode: Mode,
}

impl Default for VolumeFade {
    fn default() -> Self {
        VolumeFade::new()
    }
}

impl VolumeFade {
    pub fn new() -> VolumeFade {
        VolumeFade {
            gain: 1.0,
            mode: Mode::Idle,
        }
    }

    /// Fades from the current gain to silence over `ms` of playback.
    pub fn start_out(&mut self, ms: u32) {
        if ms == 0 {
            self.gain = 0.0;
        }
        self.mode = Mode::Out {
            from: self.gain,
            total_ms: ms as f64,
            elapsed_ms: 0.0,
        };
    }

    /// Stops a fade and brings the gain back to 1 over [`RESTORE_MS`].
    pub fn cancel(&mut self) {
        self.mode = if self.gain < 1.0 {
            Mode::Restore
        } else {
            Mode::Idle
        };
    }

    pub fn gain(&self) -> f32 {
        self.gain
    }

    pub fn is_idle(&self) -> bool {
        self.mode == Mode::Idle
    }

    /// The fade-out has reached silence.
    pub fn is_finished(&self) -> bool {
        matches!(self.mode, Mode::Out { total_ms, elapsed_ms, .. } if elapsed_ms >= total_ms)
    }

    /// Advances by `dt_ms` of playback; returns the new gain.
    pub fn advance(&mut self, dt_ms: f64) -> f32 {
        let dt = dt_ms.max(0.0);
        match &mut self.mode {
            Mode::Idle => {}
            Mode::Out {
                from,
                total_ms,
                elapsed_ms,
            } => {
                *elapsed_ms = (*elapsed_ms + dt).min(*total_ms);
                let left = if *total_ms > 0.0 {
                    1.0 - *elapsed_ms / *total_ms
                } else {
                    0.0
                };
                // Squared like the volume slider: sounds even in loudness.
                self.gain = *from * (left * left) as f32;
            }
            Mode::Restore => {
                self.gain = (self.gain + (dt / RESTORE_MS) as f32).min(1.0);
                if self.gain >= 1.0 {
                    self.mode = Mode::Idle;
                }
            }
        }
        self.gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_out_is_monotonic_and_reaches_silence_on_time() {
        let mut f = VolumeFade::new();
        f.start_out(20_000);
        let mut last = 1.0;
        for _ in 0..199 {
            let g = f.advance(100.0);
            assert!(g <= last && g > 0.0);
            last = g;
        }
        assert!(!f.is_finished());
        assert_eq!(f.advance(100.0), 0.0);
        assert!(f.is_finished());
        assert_eq!(f.advance(1000.0), 0.0);
    }

    #[test]
    fn halfway_is_quiet_but_audible() {
        let mut f = VolumeFade::new();
        f.start_out(10_000);
        let g = f.advance(5_000.0);
        assert!((g - 0.25).abs() < 1e-6, "{g}");
    }

    #[test]
    fn cancel_restores_smoothly() {
        let mut f = VolumeFade::new();
        f.start_out(10_000);
        f.advance(9_000.0);
        f.cancel();
        let g1 = f.advance(100.0);
        assert!(g1 < 0.5);
        f.advance(RESTORE_MS);
        assert_eq!(f.gain(), 1.0);
        assert!(f.is_idle());
    }

    #[test]
    fn cancel_without_fade_is_a_noop() {
        let mut f = VolumeFade::new();
        f.cancel();
        assert!(f.is_idle());
        assert_eq!(f.advance(10.0), 1.0);
    }
}
