//! Sleep timer state.

use tokio::time::{Duration, Instant};

/// Default fade-out before the sleep timer stops playback.
pub const SLEEP_FADE_DEFAULT_SECS: u32 = 20;
pub const SLEEP_FADE_MIN_SECS: u32 = 10;
pub const SLEEP_FADE_MAX_SECS: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepTimer {
    Minutes(u32),
    EndOfTrack,
}

/// `fading` is set once the engine was told to fade out (so a cancel must restore it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SleepState {
    Off,
    At { deadline: Instant, fading: bool },
    EndOfTrack { fading: bool },
}

impl SleepState {
    pub(crate) fn from_timer(t: Option<SleepTimer>) -> SleepState {
        match t {
            Some(SleepTimer::Minutes(m)) if m > 0 => SleepState::At {
                deadline: Instant::now() + Duration::from_secs(m as u64 * 60),
                fading: false,
            },
            Some(SleepTimer::EndOfTrack) => SleepState::EndOfTrack { fading: false },
            _ => SleepState::Off,
        }
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        match self {
            SleepState::At { deadline, .. } => Some(*deadline),
            _ => None,
        }
    }

    /// When the run loop must wake: the fade start, then the deadline.
    pub(crate) fn wake(&self, fade: Duration) -> Option<Instant> {
        match *self {
            SleepState::At {
                deadline,
                fading: false,
            } => Some(deadline.checked_sub(fade).unwrap_or(deadline)),
            SleepState::At { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    pub(crate) fn is_fading(&self) -> bool {
        matches!(
            self,
            SleepState::At { fading: true, .. } | SleepState::EndOfTrack { fading: true }
        )
    }

    pub(crate) fn is_end_of_track(&self) -> bool {
        matches!(self, SleepState::EndOfTrack { .. })
    }

    pub(crate) fn remaining_ms(&self) -> Option<u64> {
        self.deadline()
            .map(|d| d.saturating_duration_since(Instant::now()).as_millis() as u64)
    }
}

pub(crate) fn clamp_fade_secs(secs: u32) -> u32 {
    secs.clamp(SLEEP_FADE_MIN_SECS, SLEEP_FADE_MAX_SECS)
}
