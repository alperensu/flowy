//! Sleep timer state.

use tokio::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepTimer {
    Minutes(u32),
    EndOfTrack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SleepState {
    Off,
    At(Instant),
    EndOfTrack,
}

impl SleepState {
    pub(crate) fn from_timer(t: Option<SleepTimer>) -> SleepState {
        match t {
            Some(SleepTimer::Minutes(m)) if m > 0 => {
                SleepState::At(Instant::now() + Duration::from_secs(m as u64 * 60))
            }
            Some(SleepTimer::EndOfTrack) => SleepState::EndOfTrack,
            _ => SleepState::Off,
        }
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        match self {
            SleepState::At(i) => Some(*i),
            _ => None,
        }
    }

    pub(crate) fn remaining_ms(&self) -> Option<u64> {
        self.deadline()
            .map(|d| d.saturating_duration_since(Instant::now()).as_millis() as u64)
    }
}
