//! Listened-time tracking for the detailed listening statistics.
//!
//! Time is wall-clock time while the track is actually audible: the engine
//! reports Playing, is not buffering, and has confirmed the current load.
//! Paused, buffering and stream-resolve time never counts; a seek is
//! instantaneous, so skipping ahead adds nothing.

use std::sync::Arc;
use std::time::Instant;

use flowy_plugin_api::Track;

/// Monotonic clock in milliseconds; injected in tests.
pub type ListenClock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub(crate) fn monotonic_clock() -> ListenClock {
    let start = Instant::now();
    Arc::new(move || start.elapsed().as_millis() as u64)
}

/// A play counts (history, scrobbles) after this much listening, or half of the track.
pub const LISTEN_COMPLETE_MS: u64 = 30_000;

/// The shared "listen complete" rule: at least 30 s, or at least half of a known duration.
pub fn listen_complete(listened_ms: u64, duration_ms: Option<u64>) -> bool {
    let half = duration_ms.is_some_and(|d| d > 0 && listened_ms.saturating_mul(2) >= d);
    listened_ms >= LISTEN_COMPLETE_MS || half
}

/// A YouTube channel id: `UC` plus 22 URL-safe base64 characters.
pub fn is_channel_id(id: &str) -> bool {
    id.len() == 24
        && id.starts_with("UC")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The artist to report to the Flowy-wide listen counter for a listen that counted in the
/// local history, or `None` when nothing may be sent: private session, offline, the setting
/// off, or no artist with a channel id.
pub fn counter_artist(
    private: bool,
    offline: bool,
    enabled: bool,
    artists: &[flowy_plugin_api::ArtistRef],
) -> Option<String> {
    if private || offline || !enabled {
        return None;
    }
    artists
        .iter()
        .find_map(|a| a.id.as_deref().filter(|id| is_channel_id(id)))
        .map(str::to_owned)
}

/// Upper bound for a single instance with an unknown duration.
const MAX_UNKNOWN_MS: u64 = 3 * 3_600_000;
/// Slack on top of twice the duration (seeking back and listening again is
/// real listening); guards against a stalled device or system sleep while
/// the engine still reports Playing.
const DURATION_SLACK_MS: u64 = 60_000;

/// Sums the intervals during which playback was running.
#[derive(Debug, Default, Clone)]
pub(crate) struct ListenAccumulator {
    listened_ms: u64,
    running_since: Option<u64>,
}

impl ListenAccumulator {
    /// Records the current running state at `now_ms`; idempotent.
    pub(crate) fn set_running(&mut self, running: bool, now_ms: u64) {
        match (running, self.running_since) {
            (true, None) => self.running_since = Some(now_ms),
            (false, Some(since)) => {
                self.listened_ms += now_ms.saturating_sub(since);
                self.running_since = None;
            }
            _ => {}
        }
    }

    /// Total listened time up to `now_ms`.
    pub(crate) fn total(&self, now_ms: u64) -> u64 {
        self.listened_ms
            + self
                .running_since
                .map(|s| now_ms.saturating_sub(s))
                .unwrap_or(0)
    }
}

/// One listened track instance, from becoming current until it ends.
pub(crate) struct ListenSession {
    pub track: Track,
    /// Re-stamped when the instance first becomes audible.
    pub started_at_ms: i64,
    pub utc_offset_min: i32,
    pub acc: ListenAccumulator,
    /// Private mode was on at some point during this instance.
    pub private: bool,
    /// Has been audible at least once (`started_at_ms` is final).
    pub audible: bool,
}

impl ListenSession {
    /// Listened time, clamped to a plausible maximum for the track.
    pub(crate) fn listened_ms(&self, now_ms: u64, duration_ms: Option<u64>) -> u64 {
        let cap = match duration_ms.filter(|d| *d > 0) {
            Some(d) => d.saturating_mul(2).saturating_add(DURATION_SLACK_MS),
            None => MAX_UNKNOWN_MS,
        };
        self.acc.total(now_ms).min(cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_running_intervals() {
        let mut a = ListenAccumulator::default();
        a.set_running(true, 1_000);
        a.set_running(true, 5_000); // no-op
        a.set_running(false, 11_000); // 10 s playing
        a.set_running(false, 50_000); // paused 39 s: nothing
        a.set_running(true, 50_000);
        assert_eq!(a.total(53_000), 13_000);
        a.set_running(false, 55_000);
        assert_eq!(a.total(1_000_000), 15_000);
    }

    #[test]
    fn paused_and_buffering_time_is_excluded() {
        // Simulated controller: running = playing && !buffering.
        let mut a = ListenAccumulator::default();
        let mut playing = false;
        let mut buffering = false;
        let mut t = 0u64;
        let mut step = |a: &mut ListenAccumulator, p: bool, b: bool, at: u64| {
            playing = p;
            buffering = b;
            t = at;
            a.set_running(playing && !buffering, t);
        };
        step(&mut a, true, true, 0); // loading
        step(&mut a, true, false, 2_000); // audible
        step(&mut a, false, false, 32_000); // paused (30 s heard)
        step(&mut a, true, false, 92_000); // resumed after 60 s pause
        step(&mut a, true, true, 102_000); // stall (10 s heard)
        step(&mut a, true, false, 110_000); // recovered
        assert_eq!(a.total(115_000), 45_000);
    }

    #[test]
    fn session_caps_listened_time() {
        let mut s = ListenSession {
            track: Track {
                provider: "p".into(),
                id: "t".into(),
                title: "x".into(),
                artists: vec![],
                album: None,
                duration_ms: None,
                thumbnails: vec![],
                explicit: false,
            },
            started_at_ms: 0,
            utc_offset_min: 0,
            acc: ListenAccumulator::default(),
            private: false,
            audible: false,
        };
        s.acc.set_running(true, 0);
        assert_eq!(s.listened_ms(1_000_000, Some(100_000)), 260_000);
        assert_eq!(s.listened_ms(100_000_000, None), MAX_UNKNOWN_MS);
        assert_eq!(s.listened_ms(50_000, Some(100_000)), 50_000);
    }
}

#[cfg(test)]
mod counter_tests {
    use super::*;
    use flowy_plugin_api::ArtistRef;

    const ID: &str = "UCabcdefghijklmnopqrstuv";

    fn artists(id: Option<&str>) -> Vec<ArtistRef> {
        vec![
            ArtistRef {
                id: None,
                name: "Kimliksiz".into(),
            },
            ArtistRef {
                id: id.map(str::to_owned),
                name: "Örnek".into(),
            },
        ]
    }

    #[test]
    fn channel_ids_are_strict() {
        assert!(is_channel_id(ID));
        assert!(is_channel_id("UC-_0123456789ABCDEFGHIJ"));
        for bad in [
            "",
            "UC",
            "ucabcdefghijklmnopqrstuv",
            "UCabcdefghijklmnopqrstu",
            "UCabcdefghijklmnopqrstuvw",
            "UCabcdefghijklmnopqrstu!",
            "MPREb_abcdefghijklmnopqr",
        ] {
            assert!(!is_channel_id(bad), "{bad}");
        }
    }

    #[test]
    fn counter_is_sent_only_when_every_gate_is_open() {
        let a = artists(Some(ID));
        assert_eq!(counter_artist(false, false, true, &a).as_deref(), Some(ID));
        assert_eq!(counter_artist(true, false, true, &a), None, "gizli oturum");
        assert_eq!(counter_artist(false, true, true, &a), None, "çevrimdışı");
        assert_eq!(counter_artist(false, false, false, &a), None, "ayar kapalı");
        assert_eq!(
            counter_artist(false, false, true, &artists(None)),
            None,
            "kimlik yok"
        );
        assert_eq!(
            counter_artist(false, false, true, &artists(Some("rastgele"))),
            None
        );
    }
}
