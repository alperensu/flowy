//! Çekirdek olay akışından "çalıyor" ve "dinleme tamamlandı" kararları. Scrobble kuralı
//! sağlayıcıların resmi kuralıdır ([`scrobble_complete`]); yerel geçmiş kuralından
//! (`flowy_core::listen_complete`) AYRIDIR.
//! Dinlenen süre çekirdekteki gibi sayılır: yalnızca çalma sırasında, küçük konum
//! adımlarının toplamı (atlamalar/aramalar saymaz).

use flowy_audio::PlaybackState;
use flowy_core::{NowPlaying, track_key};

use crate::model::{Scrobble, ScrobbleTrack};

/// Bu kadardan büyük konum sıçraması arama sayılır, dinleme eklemez.
const MAX_STEP_MS: u64 = 3000;

/// Last.fm/ListenBrainz kuralı: parça 30 sn'den uzun olmalı VE yarısı ya da 4 dakika
/// (hangisi önce) dinlenmeli. Süre bilinmiyorsa 4 dakika.
pub fn scrobble_complete(listened_ms: u64, duration_ms: Option<u64>) -> bool {
    scrobble_complete_for(listened_ms, duration_ms, duration_ms)
}

/// The same rule for a trimmed song: the song itself must be long enough, "half" is half of
/// the `length_ms` that plays.
fn scrobble_complete_for(
    listened_ms: u64,
    duration_ms: Option<u64>,
    length_ms: Option<u64>,
) -> bool {
    const MIN_TRACK_MS: u64 = 30_000;
    const FOUR_MIN_MS: u64 = 240_000;
    match duration_ms.filter(|d| *d > 0) {
        Some(d) => d > MIN_TRACK_MS && listened_ms >= (length_ms.unwrap_or(d) / 2).min(FOUR_MIN_MS),
        None => listened_ms >= FOUR_MIN_MS,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Parça çalmaya başladı veya duraklatmadan döndü.
    PlayingNow(ScrobbleTrack),
    /// Dinleme tamamlandı.
    Listened(Scrobble),
}

struct Cur {
    key: String,
    track: Option<ScrobbleTrack>,
    duration_ms: Option<u64>,
    state: PlaybackState,
    private: bool,
    listened_ms: u64,
    last_pos: u64,
    started_at: i64,
    submitted: bool,
}

#[derive(Default)]
pub struct ListenTracker {
    cur: Option<Cur>,
    /// Start and end of the current song's trim, as the core last told it.
    trim: Option<(u64, Option<u64>)>,
}

impl ListenTracker {
    pub fn on_trim(&mut self, trim: Option<(u64, Option<u64>)>) {
        self.trim = trim;
    }

    pub fn on_now_playing(&mut self, np: &NowPlaying, now_unix: i64) -> Vec<Action> {
        let Some(t) = &np.track else {
            self.cur = None;
            return vec![];
        };
        let key = track_key(t);
        let mut out = vec![];
        let same = self.cur.as_ref().is_some_and(|c| c.key == key);
        if !same {
            self.cur = Some(Cur {
                key,
                track: ScrobbleTrack::from_track(t),
                duration_ms: t.duration_ms.filter(|d| *d > 0),
                state: PlaybackState::Stopped,
                private: false,
                listened_ms: 0,
                last_pos: 0,
                started_at: now_unix,
                submitted: false,
            });
        }
        let c = self.cur.as_mut().expect("set above");
        c.private |= np.private_session;
        let was_playing = c.state == PlaybackState::Playing;
        c.state = np.state;
        if np.state == PlaybackState::Playing && !was_playing {
            if c.listened_ms == 0 {
                c.started_at = now_unix;
            }
            if !c.private
                && let Some(t) = &c.track
            {
                out.push(Action::PlayingNow(t.clone()));
            }
        }
        out
    }

    pub fn on_position(&mut self, ms: u64, duration_ms: Option<u64>, now_unix: i64) -> Vec<Action> {
        let Some(c) = &mut self.cur else {
            return vec![];
        };
        if let Some(d) = duration_ms.filter(|d| *d > 0) {
            c.duration_ms = Some(d);
        }
        let mut out = vec![];
        let start = self.trim.map_or(0, |t| t.0);
        let length = self
            .trim
            .and_then(|(start, end)| end.or(c.duration_ms)?.checked_sub(start))
            .or(c.duration_ms);
        // Aynı parça başa sardı (tek parça tekrarı): yeni bir dinleme örneği.
        if c.submitted
            && ms <= start.saturating_add(5000)
            && c.last_pos > ms + MAX_STEP_MS
            && length.is_some_and(|d| c.last_pos.saturating_sub(start) * 10 >= d * 8)
        {
            c.listened_ms = 0;
            c.submitted = false;
            c.started_at = now_unix - (ms.saturating_sub(start) / 1000) as i64;
            if c.state == PlaybackState::Playing
                && !c.private
                && let Some(t) = &c.track
            {
                out.push(Action::PlayingNow(t.clone()));
            }
        }
        if c.state == PlaybackState::Playing && ms > c.last_pos && ms - c.last_pos <= MAX_STEP_MS {
            c.listened_ms += ms - c.last_pos;
        }
        c.last_pos = ms;
        if !c.submitted
            && !c.private
            && scrobble_complete_for(c.listened_ms, c.duration_ms, length)
            && let Some(t) = &c.track
        {
            c.submitted = true;
            out.push(Action::Listened(Scrobble {
                track: t.clone(),
                listened_at: c.started_at,
            }));
        }
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use flowy_core::RepeatMode;
    use flowy_plugin_api::{ArtistRef, Track};

    pub(crate) fn track(id: &str, dur: Option<u64>) -> Track {
        Track {
            provider: "yt".into(),
            id: id.into(),
            title: format!("Şarkı {id}"),
            artists: vec![ArtistRef {
                id: None,
                name: "Sanatçı".into(),
            }],
            album: None,
            duration_ms: dur,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    pub(crate) fn np(t: Option<Track>, state: PlaybackState, private: bool) -> NowPlaying {
        NowPlaying {
            track: t,
            state,
            repeat: RepeatMode::Off,
            shuffle: false,
            volume: 1.0,
            liked: false,
            private_session: private,
            source: None,
            recommended: false,
            smart: false,
            smart_status: flowy_core::SmartStatus::Idle,
        }
    }

    fn play(tr: &mut ListenTracker, upto_ms: u64) -> Vec<Action> {
        let mut out = vec![];
        let mut p = 0;
        while p < upto_ms {
            p = (p + 1000).min(upto_ms);
            out.extend(tr.on_position(p, None, 1000));
        }
        out
    }

    #[test]
    fn announces_then_scrobbles_at_half() {
        let mut tr = ListenTracker::default();
        let a = tr.on_now_playing(
            &np(
                Some(track("a", Some(200_000))),
                PlaybackState::Playing,
                false,
            ),
            1000,
        );
        assert!(matches!(a[..], [Action::PlayingNow(_)]));
        assert!(play(&mut tr, 99_000).is_empty());
        let a = play(&mut tr, 100_000);
        assert!(matches!(&a[..], [Action::Listened(s)] if s.listened_at == 1000));
        // Only once per instance.
        assert!(play(&mut tr, 101_000).is_empty());
    }

    #[test]
    fn official_rule_half_or_four_minutes_and_over_30s() {
        // 31 s skip of a 5 min track does not count (needs 150 s).
        assert!(!scrobble_complete(31_000, Some(300_000)));
        assert!(scrobble_complete(150_000, Some(300_000)));
        // Long track: 4 minutes suffice.
        assert!(!scrobble_complete(239_000, Some(1_200_000)));
        assert!(scrobble_complete(240_000, Some(1_200_000)));
        // Tracks of 30 s or less never count.
        assert!(!scrobble_complete(20_000, Some(20_000)));
        assert!(!scrobble_complete(30_000, Some(30_000)));
        assert!(scrobble_complete(15_001, Some(30_001)));
        // Unknown duration: 4 minutes.
        assert!(!scrobble_complete(200_000, None));
        assert!(scrobble_complete(240_000, None));
    }

    #[test]
    fn tracks_of_30s_or_less_never_scrobble() {
        let mut tr = ListenTracker::default();
        tr.on_now_playing(
            &np(
                Some(track("a", Some(20_000))),
                PlaybackState::Playing,
                false,
            ),
            0,
        );
        assert!(play(&mut tr, 20_000).is_empty());
    }

    #[test]
    fn seeking_and_pause_do_not_count() {
        let mut tr = ListenTracker::default();
        tr.on_now_playing(
            &np(
                Some(track("a", Some(300_000))),
                PlaybackState::Playing,
                false,
            ),
            0,
        );
        assert!(tr.on_position(1000, None, 0).is_empty());
        // Seek far ahead: no listening added.
        assert!(tr.on_position(200_000, None, 0).is_empty());
        tr.on_now_playing(
            &np(
                Some(track("a", Some(300_000))),
                PlaybackState::Paused,
                false,
            ),
            0,
        );
        assert!(tr.on_position(201_000, None, 0).is_empty());
        assert!(tr.on_position(202_000, None, 0).is_empty());
    }

    #[test]
    fn private_session_never_scrobbles() {
        let mut tr = ListenTracker::default();
        let a = tr.on_now_playing(
            &np(
                Some(track("a", Some(100_000))),
                PlaybackState::Playing,
                true,
            ),
            0,
        );
        assert!(a.is_empty());
        assert!(play(&mut tr, 60_000).is_empty());
    }

    #[test]
    fn repeat_one_rewind_scrobbles_again() {
        let mut tr = ListenTracker::default();
        tr.on_now_playing(
            &np(
                Some(track("a", Some(40_000))),
                PlaybackState::Playing,
                false,
            ),
            0,
        );
        assert_eq!(play(&mut tr, 40_000).len(), 1);
        // Loops back to the start.
        let a = tr.on_position(500, None, 100);
        assert!(matches!(a[..], [Action::PlayingNow(_)]));
        assert_eq!(play(&mut tr, 25_000).len(), 1);
    }

    #[test]
    fn a_trimmed_song_counts_against_what_plays_also_on_repeat() {
        let mut tr = ListenTracker::default();
        tr.on_now_playing(
            &np(
                Some(track("a", Some(180_000))),
                PlaybackState::Playing,
                false,
            ),
            0,
        );
        tr.on_trim(Some((20_000, Some(45_000))));
        let pass = |tr: &mut ListenTracker| {
            (20..=45)
                .flat_map(|s| tr.on_position(s * 1000, None, 100))
                .collect::<Vec<_>>()
        };
        assert!(matches!(pass(&mut tr)[..], [Action::Listened(_)]));
        assert!(matches!(
            pass(&mut tr)[..],
            [Action::PlayingNow(_), Action::Listened(_)]
        ));
    }

    #[test]
    fn untagged_tracks_are_ignored() {
        let mut tr = ListenTracker::default();
        let mut t = track("a", Some(100_000));
        t.artists.clear();
        assert!(
            tr.on_now_playing(&np(Some(t), PlaybackState::Playing, false), 0)
                .is_empty()
        );
        assert!(play(&mut tr, 60_000).is_empty());
    }
}
