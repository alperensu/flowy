//! Sleep timer state. Minutes count played time: pausing or buffering stops the countdown.

use tokio::time::{Duration, Instant};

/// Default fade-out before the sleep timer stops playback.
pub const SLEEP_FADE_DEFAULT_SECS: u32 = 20;
pub const SLEEP_FADE_MIN_SECS: u32 = 10;
pub const SLEEP_FADE_MAX_SECS: u32 = 30;
/// If the engine never reports the end of a minutes fade, stop this long after the deadline.
pub(crate) const FADE_GRACE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepTimer {
    Minutes(u32),
    EndOfTrack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SleepState {
    Off,
    /// `left` is the played time still to go, as of `since` (set while playing) or now.
    At {
        left: Duration,
        since: Option<Instant>,
        fading: bool,
    },
    /// `fade_total_ms` is set while the engine is fading (the fade's full length).
    EndOfTrack {
        fade_total_ms: Option<u64>,
    },
}

impl SleepState {
    pub(crate) fn from_timer(t: Option<SleepTimer>) -> SleepState {
        match t {
            Some(SleepTimer::Minutes(m)) if m > 0 => SleepState::At {
                left: Duration::from_secs(m as u64 * 60),
                since: None,
                fading: false,
            },
            Some(SleepTimer::EndOfTrack) => SleepState::EndOfTrack {
                fade_total_ms: None,
            },
            _ => SleepState::Off,
        }
    }

    /// Played time still to go.
    pub(crate) fn remaining(&self, now: Instant) -> Option<Duration> {
        match *self {
            SleepState::At { left, since, .. } => Some(match since {
                Some(s) => left.saturating_sub(now.saturating_duration_since(s)),
                None => left,
            }),
            _ => None,
        }
    }

    pub(crate) fn remaining_ms(&self) -> Option<u64> {
        self.remaining(Instant::now()).map(|d| d.as_millis() as u64)
    }

    /// Starts or stops the countdown; returns true when that changed.
    pub(crate) fn set_running(&mut self, running: bool, now: Instant) -> bool {
        let rem = self.remaining(now);
        if let SleepState::At { left, since, .. } = self {
            if since.is_some() == running {
                return false;
            }
            *left = rem.unwrap_or(*left);
            *since = running.then_some(now);
            return true;
        }
        false
    }

    /// When the run loop must wake: the fade start, then (as a safety net) shortly after the
    /// deadline. `None` while the countdown is stopped.
    pub(crate) fn wake(&self, fade: Duration) -> Option<Instant> {
        match *self {
            SleepState::At {
                left,
                since: Some(s),
                fading,
            } => Some(if fading {
                s + left + FADE_GRACE
            } else {
                s + left.saturating_sub(fade)
            }),
            _ => None,
        }
    }

    pub(crate) fn is_minutes(&self) -> bool {
        matches!(self, SleepState::At { .. })
    }

    pub(crate) fn is_fading(&self) -> bool {
        matches!(
            self,
            SleepState::At { fading: true, .. }
                | SleepState::EndOfTrack {
                    fade_total_ms: Some(_)
                }
        )
    }

    pub(crate) fn is_end_of_track(&self) -> bool {
        matches!(self, SleepState::EndOfTrack { .. })
    }
}

pub(crate) fn clamp_fade_secs(secs: u32) -> u32 {
    secs.clamp(SLEEP_FADE_MIN_SECS, SLEEP_FADE_MAX_SECS)
}
