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

/// A YouTube video id: exactly 11 URL-safe base64 characters.
pub fn is_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What to report to the Flowy-wide listen counter for a listen that counted in the local
/// history: the artist's channel id and, when it is a video id, the song. `None` when nothing
/// may be sent: no consent, private session, offline, or no artist with a channel id.
pub fn counter_target(
    private: bool,
    offline: bool,
    enabled: bool,
    artists: &[flowy_plugin_api::ArtistRef],
    track_id: &str,
) -> Option<(String, Option<String>)> {
    if private || offline || !enabled {
        return None;
    }
    let artist = artists
        .iter()
        .find_map(|a| a.id.as_deref().filter(|id| is_channel_id(id)))?;
    Some((
        artist.to_owned(),
        is_video_id(track_id).then(|| track_id.to_owned()),
    ))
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
    /// Media time in thousandths of a millisecond: the speed changes often while a beat-matched
    /// song eases back, and rounding down each time would lose listened time.
    listened_micro: u64,
    running_since: Option<u64>,
    /// Playback speed in thousandths (0 = 1×): wall time is weighted into media time.
    speed_milli: u64,
}

impl ListenAccumulator {
    /// Records the current running state at `now_ms`; idempotent.
    pub(crate) fn set_running(&mut self, running: bool, now_ms: u64) {
        match (running, self.running_since) {
            (true, None) => self.running_since = Some(now_ms),
            (false, Some(since)) => {
                self.listened_micro += self.weigh(now_ms.saturating_sub(since));
                self.running_since = None;
            }
            _ => {}
        }
    }

    /// Wall time as media time, in thousandths of a millisecond.
    fn weigh(&self, wall_ms: u64) -> u64 {
        let speed_milli = if self.speed_milli == 0 {
            1000
        } else {
            self.speed_milli
        };
        wall_ms.saturating_mul(speed_milli)
    }

    /// The playback speed changed at `now_ms`: time so far keeps the old weight.
    pub(crate) fn set_speed(&mut self, speed: f32, now_ms: u64) {
        if let Some(since) = self.running_since {
            self.listened_micro += self.weigh(now_ms.saturating_sub(since));
            self.running_since = Some(now_ms);
        }
        self.speed_milli = (f64::from(speed.clamp(0.5, 2.0)) * 1000.0).round() as u64;
    }

    /// Total listened time (media time) up to `now_ms`.
    pub(crate) fn total(&self, now_ms: u64) -> u64 {
        (self.listened_micro
            + self
                .running_since
                .map(|s| self.weigh(now_ms.saturating_sub(s)))
                .unwrap_or(0))
            / 1000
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
    /// Started from a playlist the user keeps out of their taste: recorded, but flagged.
    pub taste_off: bool,
    /// How much of the track plays when it is trimmed; listening is measured against this.
    pub length_ms: Option<u64>,
    /// The album, artist or playlist this track is played from; `None` for tracks queued by
    /// hand and for recommendations that continue a finished queue.
    pub source: Option<(&'static str, String)>,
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
    fn frequent_speed_reports_lose_no_listened_time() {
        let mut acc = ListenAccumulator::default();
        acc.set_speed(1.019, 0);
        acc.set_running(true, 0);
        for step in 1..=100 {
            acc.set_speed(1.019, step * 100);
        }
        assert_eq!(acc.total(10_000), 10_190);
    }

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
    fn listened_time_counts_media_seconds_at_any_speed() {
        let mut a = ListenAccumulator::default();
        a.set_running(true, 0);
        a.set_speed(2.0, 0);
        // 50 s of wall time at 2x is 100 s of the track.
        assert_eq!(a.total(50_000), 100_000);
        // Back to 1x after 10 s wall (20 s media), then 10 s more.
        a.set_speed(1.0, 10_000);
        assert_eq!(a.total(20_000), 30_000);
        assert_eq!(a.total(20_000), 30_000);
        a.set_running(false, 20_000);
        assert_eq!(a.total(99_000), 30_000);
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
            source: None,
            track: Track {
                provider: "p".into(),
                id: "t".into(),
                title: "x".into(),
                artists: vec![],
                album: None,
                duration_ms: None,
                thumbnails: vec![],
                explicit: false,
                view_count: None,
            },
            started_at_ms: 0,
            utc_offset_min: 0,
            acc: ListenAccumulator::default(),
            private: false,
            audible: false,
            taste_off: false,
            length_ms: None,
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
    fn video_ids_are_strict() {
        assert!(is_video_id("dQw4w9WgXcQ"));
        assert!(is_video_id("a-_0123456789"[..11].as_ref()));
        for bad in [
            "",
            "dQw4w9WgXc",
            "dQw4w9WgXcQQ",
            "dQw4w9WgXc!",
            "dQw4w9 gXcQ",
        ] {
            assert!(!is_video_id(bad), "{bad}");
        }
    }

    #[test]
    fn counter_is_sent_only_when_every_gate_is_open() {
        let a = artists(Some(ID));
        let song = "dQw4w9WgXcQ";
        let want = Some((ID.to_owned(), Some(song.to_owned())));
        assert_eq!(counter_target(false, false, true, &a, song), want);
        assert_eq!(
            counter_target(true, false, true, &a, song),
            None,
            "gizli oturum"
        );
        assert_eq!(
            counter_target(false, true, true, &a, song),
            None,
            "çevrimdışı"
        );
        assert_eq!(
            counter_target(false, false, false, &a, song),
            None,
            "onay yok / ayar kapalı"
        );
        assert_eq!(
            counter_target(false, false, true, &artists(None), song),
            None,
            "kimlik yok"
        );
        assert_eq!(
            counter_target(false, false, true, &artists(Some("rastgele")), song),
            None
        );
        // A track id that is not a video id still counts for the artist only.
        assert_eq!(
            counter_target(false, false, true, &a, "kisa"),
            Some((ID.to_owned(), None))
        );
    }
}
