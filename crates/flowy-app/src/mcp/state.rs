//! Ajanın okuduğu çalma durumu. Çekirdek olayları (`CoreEvent`) olay pompasından buraya
//! kopyalanır; MCP sunucusu arayüz iş parçacığını beklemeden okur.

use std::collections::VecDeque;
use std::sync::Mutex;

use flowy_core::{CoreEvent, NowPlaying};
use flowy_plugin_api::Track;

/// Kuyrukta saklanan en çok şarkı (sınırlı bellek).
const QUEUE_KEEP: usize = 200;
/// Arama ve çalma sonuçlarından hatırlanan şarkı sayısı.
const TRACK_CACHE: usize = 400;

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub now: Option<NowPlaying>,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
    pub queue: Vec<Track>,
    pub manual: usize,
    /// Uyku zamanlayıcısının kalan süresi (ms); kurulu değilse `None`.
    pub sleep_remaining_ms: Option<u64>,
}

static SNAPSHOT: Mutex<Snapshot> = Mutex::new(Snapshot {
    now: None,
    position_ms: 0,
    duration_ms: None,
    queue: Vec::new(),
    manual: 0,
    sleep_remaining_ms: None,
});
static TRACKS: Mutex<VecDeque<Track>> = Mutex::new(VecDeque::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Olay pompasından çağrılır.
pub fn observe(ev: &CoreEvent) {
    match ev {
        CoreEvent::NowPlaying(np) => {
            if let Some(t) = &np.track {
                remember(t);
            }
            let mut s = lock(&SNAPSHOT);
            let old = s.now.as_ref().and_then(|n| n.track.as_ref()).map(|t| &t.id);
            let new = np.track.as_ref().map(|t| &t.id);
            if old != new {
                // Yeni şarkı: eski konum/süre yeni şarkıya sızmasın.
                s.position_ms = 0;
                s.duration_ms = np.track.as_ref().and_then(|t| t.duration_ms);
            }
            s.now = Some(np.clone());
        }
        CoreEvent::Position { ms, duration_ms } => {
            let mut s = lock(&SNAPSHOT);
            s.position_ms = *ms;
            s.duration_ms = duration_ms.or(s.duration_ms);
        }
        CoreEvent::QueueChanged { tracks, manual, .. } => {
            let mut s = lock(&SNAPSHOT);
            s.queue = tracks.iter().take(QUEUE_KEEP).cloned().collect();
            s.manual = *manual;
        }
        CoreEvent::SleepTimerChanged(rem) => lock(&SNAPSHOT).sleep_remaining_ms = *rem,
        _ => {}
    }
}

pub fn snapshot() -> Snapshot {
    lock(&SNAPSHOT).clone()
}

/// Bir şarkıyı, kimliğiyle sonradan çalınabilsin diye hatırlar.
pub fn remember(t: &Track) {
    let mut c = lock(&TRACKS);
    if let Some(i) = c.iter().position(|x| x.id == t.id) {
        c.remove(i);
    }
    if c.len() >= TRACK_CACHE {
        c.pop_front();
    }
    c.push_back(t.clone());
}

pub fn lookup(video_id: &str) -> Option<Track> {
    lock(&TRACKS).iter().find(|t| t.id == video_id).cloned()
}

/// Genel durumu kullanan testler sırayla çalışır.
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub fn reset_for_tests() {
    *lock(&SNAPSHOT) = Snapshot::default();
    lock(&TRACKS).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("T {id}"),
            artists: vec![],
            album: None,
            duration_ms: Some(1000),
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn new_track_resets_position_and_duration() {
        let _g = lock(&TEST_LOCK);
        reset_for_tests();
        let np = |id: &str| NowPlaying {
            track: Some(track(id)),
            state: flowy_audio::PlaybackState::Playing,
            repeat: flowy_core::RepeatMode::Off,
            shuffle: false,
            volume: 0.5,
            liked: false,
            private_session: false,
            source: None,
            recommended: false,
            smart: false,
            smart_status: flowy_core::SmartStatus::default(),
        };
        observe(&CoreEvent::NowPlaying(np("aaaaaaaaaaa")));
        observe(&CoreEvent::Position {
            ms: 5000,
            duration_ms: Some(9000),
        });
        observe(&CoreEvent::NowPlaying(np("aaaaaaaaaaa")));
        assert_eq!(snapshot().position_ms, 5000, "aynı şarkıda konum korunur");
        observe(&CoreEvent::NowPlaying(np("bbbbbbbbbbb")));
        let s = snapshot();
        assert_eq!((s.position_ms, s.duration_ms), (0, Some(1000)));
        observe(&CoreEvent::Position {
            ms: 10,
            duration_ms: None,
        });
        assert_eq!(snapshot().duration_ms, Some(1000), "bilinmeyen süre silmez");
        reset_for_tests();
    }

    #[test]
    fn track_cache_is_bounded_and_deduplicated() {
        let _g = lock(&TEST_LOCK);
        reset_for_tests();
        for i in 0..TRACK_CACHE + 50 {
            remember(&track(&format!("{i:011}")));
        }
        assert!(lookup(&format!("{:011}", 0)).is_none());
        assert!(lookup(&format!("{:011}", TRACK_CACHE + 49)).is_some());
        assert_eq!(lock(&TRACKS).len(), TRACK_CACHE);
        remember(&track(&format!("{:011}", TRACK_CACHE + 49)));
        assert_eq!(lock(&TRACKS).len(), TRACK_CACHE);

        observe(&CoreEvent::Position {
            ms: 5000,
            duration_ms: Some(9000),
        });
        let s = snapshot();
        assert_eq!((s.position_ms, s.duration_ms), (5000, Some(9000)));
        observe(&CoreEvent::QueueChanged {
            tracks: (0..300).map(|i| track(&format!("{i:011}"))).collect(),
            manual: 2,
            revision: 1,
            recommended: vec![],
            shared_context: None,
        });
        let s = snapshot();
        assert_eq!((s.queue.len(), s.manual), (QUEUE_KEEP, 2));
        observe(&CoreEvent::SleepTimerChanged(Some(60_000)));
        assert_eq!(snapshot().sleep_remaining_ms, Some(60_000));
        reset_for_tests();
    }
}
