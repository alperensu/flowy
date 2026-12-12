//! Reading the metadata of pasted Spotify track links, one embed page per track.
//!
//! open.spotify.com rate limits bursts (HTTP 429, usually with `Retry-After: 0` and a
//! block of about a minute). The reader therefore paces its requests and, when it is
//! limited anyway, pauses *every* reader with growing waits and resumes by itself: a
//! 429 never drops a track. Each id ends as found, missing on Spotify, or failed with a
//! [`FailKind`] so the caller can list it and offer a retry.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::FIRST_FAILURES_ABORT;
use crate::error::ImportError;
use crate::spotify::TrackRead;
use crate::types::{FailKind, ImportProgress, SourceTrack};

/// Parallel Spotify track page reads.
pub const READ_CONCURRENCY: usize = 3;
/// Minimum gap between two request starts (all readers together).
pub const READ_PACE: Duration = Duration::from_millis(350);
/// Tries per track page for network errors (with doubling backoff between them).
pub const READ_ATTEMPTS: u32 = 3;
/// First wait after a 429 (doubles with every further 429 in a row).
pub const RATE_WAIT_START: Duration = Duration::from_secs(20);
/// Longest single wait after a 429, whatever `Retry-After` says.
pub const RATE_WAIT_MAX: Duration = Duration::from_secs(120);
/// Rate limits one track may see before it is given up as [`FailKind::SpotifyLimit`].
pub const READ_MAX_LIMITED: u32 = 12;
/// Title of an unreadable track (the id keeps it recognisable).
pub const UNREADABLE_TITLE: &str = "Spotify şarkısı";

/// How one pasted id ended.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ReadState {
    Found(SourceTrack),
    /// Spotify has no such track.
    Missing,
    Failed(FailKind),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ReadConfig {
    pub concurrency: usize,
    pub pace: Duration,
    /// Base of the doubling wait between network retries.
    pub backoff: Duration,
    pub rate_start: Duration,
    pub rate_max: Duration,
    pub max_limited: u32,
}

impl Default for ReadConfig {
    fn default() -> Self {
        Self {
            concurrency: READ_CONCURRENCY,
            pace: READ_PACE,
            backoff: Duration::from_secs(1),
            rate_start: RATE_WAIT_START,
            rate_max: RATE_WAIT_MAX,
            max_limited: READ_MAX_LIMITED,
        }
    }
}

/// Shared pause and pacing for all readers.
pub(crate) struct RateGate {
    st: std::sync::Mutex<GateState>,
}

struct GateState {
    pause_until: Option<Instant>,
    next_start: Instant,
    /// 429 events in a row (reset by a success of a request started after the last event).
    streak: u32,
    /// When the last 429 event was registered (what the streak counts).
    event_at: Option<Instant>,
    /// 429 responses seen in the job.
    limited: usize,
}

impl RateGate {
    pub(crate) fn new() -> Self {
        Self {
            st: std::sync::Mutex::new(GateState {
                pause_until: None,
                next_start: Instant::now(),
                streak: 0,
                event_at: None,
                limited: 0,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until a request may start (no pause, pace respected).
    pub(crate) async fn permit(&self, pace: Duration) {
        loop {
            let target = {
                let mut s = self.lock();
                let now = Instant::now();
                let target = s.pause_until.unwrap_or(now).max(s.next_start);
                if target <= now {
                    s.next_start = now + pace;
                    return;
                }
                target
            };
            tokio::time::sleep_until(target).await;
        }
    }

    /// Records a 429 and returns the pause now in force. The wait grows with each 429 in
    /// a row; responses to requests that started before the pause (same event) do not
    /// grow it again. `Retry-After` can lengthen the wait, a `0` or missing one does not
    /// shorten it.
    #[cfg(test)]
    pub(crate) fn limited(&self, after: Option<Duration>, cfg: &ReadConfig) -> Duration {
        self.limited_since(Instant::now(), after, cfg)
    }

    /// Like [`limited`](Self::limited) for a request that started at `started`: a response
    /// to a request that began before the last event is part of that event, even after its
    /// pause has run out.
    pub(crate) fn limited_since(
        &self,
        started: Instant,
        after: Option<Duration>,
        cfg: &ReadConfig,
    ) -> Duration {
        let mut s = self.lock();
        let now = Instant::now();
        s.limited += 1;
        let retry_after = after.unwrap_or_default().min(cfg.rate_max);
        let same_event = s.event_at.is_some_and(|at| started <= at);
        if let Some(p) = s.pause_until
            && (p > now || same_event)
        {
            let remaining = p.saturating_duration_since(now);
            if retry_after > remaining {
                s.pause_until = Some(now + retry_after);
                return retry_after;
            }
            return remaining;
        }
        s.event_at = Some(now);
        s.streak += 1;
        let grown = cfg
            .rate_start
            .saturating_mul(1u32 << (s.streak - 1).min(10))
            .min(cfg.rate_max);
        let wait = grown.max(retry_after);
        s.pause_until = Some(now + wait);
        wait
    }

    #[cfg(test)]
    pub(crate) fn succeeded(&self) {
        self.lock().streak = 0;
    }

    /// A success of a request started at `started` ends the streak only if it started after
    /// the last 429 event: a late answer to an older request says nothing about the limit now.
    pub(crate) fn succeeded_since(&self, started: Instant) {
        let mut s = self.lock();
        if s.event_at.is_none_or(|at| started > at) {
            s.streak = 0;
        }
    }

    /// Time left of the current pause.
    pub(crate) fn remaining(&self) -> Duration {
        let s = self.lock();
        s.pause_until.map_or(Duration::ZERO, |p| {
            p.saturating_duration_since(Instant::now())
        })
    }

    /// 429 responses seen so far.
    pub(crate) fn limited_count(&self) -> usize {
        self.lock().limited
    }
}

async fn read_one<F, Fut>(id: String, fetch: F, gate: Arc<RateGate>, cfg: ReadConfig) -> ReadState
where
    F: Fn(String) -> Fut + Sync,
    Fut: Future<Output = TrackRead>,
{
    let mut wait = cfg.backoff;
    let (mut tries, mut limited) = (0u32, 0u32);
    loop {
        gate.permit(cfg.pace).await;
        let started = Instant::now();
        match fetch(id.clone()).await {
            TrackRead::Found(t) => {
                gate.succeeded_since(started);
                return ReadState::Found(t);
            }
            TrackRead::Missing => {
                gate.succeeded_since(started);
                return ReadState::Missing;
            }
            // A page we cannot understand will not change on retry.
            TrackRead::Permanent(_) => return ReadState::Failed(FailKind::Network),
            TrackRead::Transient(_) => {
                tries += 1;
                if tries >= READ_ATTEMPTS {
                    return ReadState::Failed(FailKind::Network);
                }
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
            TrackRead::RateLimited(after) => {
                gate.limited_since(started, after, &cfg);
                limited += 1;
                if limited >= cfg.max_limited {
                    return ReadState::Failed(FailKind::SpotifyLimit);
                }
            }
        }
    }
}

/// Reads pasted Spotify track ids with at most `cfg.concurrency` requests in flight and
/// returns one [`ReadState`] per id, in order.
///
/// - Network errors are retried [`READ_ATTEMPTS`] times.
/// - A 429 pauses every reader (growing waits, see [`RateGate::limited`]) and reading
///   resumes by itself; `Waiting` progress counts the pause down.
/// - At `deadline` the unfinished ids are returned as failed (`SpotifyLimit` if Spotify
///   limited the job, else `Network`) instead of being lost.
/// - A panicking read is one failed track; the first reads all failing means offline.
pub(crate) async fn read_tracks<F, Fut>(
    ids: &[String],
    fetch: F,
    cfg: ReadConfig,
    deadline: Instant,
    send: &impl Fn(ImportProgress) -> Result<(), ImportError>,
) -> Result<Vec<ReadState>, ImportError>
where
    F: Fn(String) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = TrackRead> + Send + 'static,
{
    let total = ids.len();
    let mut out: Vec<Option<ReadState>> = vec![None; total];
    let gate = Arc::new(RateGate::new());
    let mut set: JoinSet<ReadState> = JoinSet::new();
    let mut index_of: HashMap<tokio::task::Id, usize> = HashMap::new();
    let spawn = |set: &mut JoinSet<ReadState>, map: &mut HashMap<_, _>, i: usize| {
        let h = set.spawn(read_one(ids[i].clone(), fetch.clone(), gate.clone(), cfg));
        map.insert(h.id(), i);
    };
    let mut next = 0;
    while next < total.min(cfg.concurrency.max(1)) {
        spawn(&mut set, &mut index_of, next);
        next += 1;
    }
    let (mut done, mut failures) = (0, 0);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    while !set.is_empty() {
        let j = tokio::select! {
            j = set.join_next_with_id() => j,
            _ = tick.tick() => {
                let left = gate.remaining();
                if !left.is_zero() {
                    send(ImportProgress::Waiting {
                        secs: left.as_secs_f64().ceil() as u64,
                        done,
                        total,
                    })?;
                }
                continue;
            }
            _ = tokio::time::sleep_until(deadline) => {
                set.abort_all();
                break;
            }
        };
        let Some(j) = j else { break };
        let (id, r) = match j {
            Ok((id, r)) => (id, r),
            // A panicking read is one failed track; the queue goes on.
            Err(e) if e.is_panic() => (e.id(), ReadState::Failed(FailKind::Network)),
            Err(_) => return Err(ImportError::Cancelled),
        };
        let Some(i) = index_of.remove(&id) else {
            continue;
        };
        done += 1;
        if matches!(r, ReadState::Failed(_)) {
            failures += 1;
        }
        out[i] = Some(r);
        if failures == done && done >= FIRST_FAILURES_ABORT.min(total).max(1) {
            // Only network failures count: rate-limited tracks wait instead of failing.
            if out
                .iter()
                .flatten()
                .all(|s| matches!(s, ReadState::Failed(FailKind::Network)))
            {
                return Err(ImportError::Network(
                    "Spotify’dan şarkı bilgileri okunamıyor; bağlantını kontrol edip yeniden dene"
                        .into(),
                ));
            }
        }
        send(ImportProgress::Reading { done, total })?;
        if next < total {
            spawn(&mut set, &mut index_of, next);
            next += 1;
        }
    }
    let unfinished = if gate.limited_count() > 0 {
        FailKind::SpotifyLimit
    } else {
        FailKind::Network
    };
    Ok(out
        .into_iter()
        .map(|s| s.unwrap_or(ReadState::Failed(unfinished)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn st(title: &str) -> SourceTrack {
        SourceTrack {
            title: title.into(),
            artists: vec!["A".into()],
            album: None,
            duration_ms: Some(1000),
            isrc: None,
            spotify_id: None,
        }
    }

    fn quick() -> ReadConfig {
        ReadConfig {
            concurrency: 4,
            pace: Duration::ZERO,
            backoff: Duration::from_millis(2),
            rate_start: Duration::from_millis(40),
            rate_max: Duration::from_millis(200),
            max_limited: READ_MAX_LIMITED,
        }
    }

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(60)
    }

    fn net() -> ImportError {
        ImportError::Network("x".into())
    }

    fn ids(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("id{i}")).collect()
    }

    fn found(r: &[ReadState]) -> usize {
        r.iter()
            .filter(|s| matches!(s, ReadState::Found(_)))
            .count()
    }

    #[tokio::test]
    async fn found_missing_and_failed_are_told_apart_with_retries() {
        let calls = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let c2 = calls.clone();
        let fetch = move |id: String| {
            let calls = c2.clone();
            async move {
                let n = {
                    let mut m = calls.lock().unwrap();
                    let e = m.entry(id.clone()).or_default();
                    *e += 1;
                    *e
                };
                match id.as_str() {
                    "id3" if n < 3 => TrackRead::Transient(net()),
                    "id5" => TrackRead::Missing,
                    "id7" => TrackRead::Transient(net()),
                    "id8" => TrackRead::Permanent(ImportError::Parse("x".into())),
                    _ => TrackRead::Found(st(&id)),
                }
            }
        };
        let progress = Mutex::new(vec![]);
        let send = |p: ImportProgress| {
            progress.lock().unwrap().push(p);
            Ok(())
        };
        let out = read_tracks(&ids(10), fetch, quick(), far(), &send)
            .await
            .unwrap();
        assert_eq!(out.len(), 10);
        assert!(matches!(&out[3], ReadState::Found(t) if t.title == "id3"));
        assert_eq!(out[5], ReadState::Missing);
        assert_eq!(out[7], ReadState::Failed(FailKind::Network));
        assert_eq!(out[8], ReadState::Failed(FailKind::Network));
        assert_eq!(found(&out), 7);
        let calls = calls.lock().unwrap();
        assert_eq!(calls["id3"], 3);
        assert_eq!(calls["id7"], READ_ATTEMPTS as usize);
        assert_eq!(calls["id8"], 1);
        assert_eq!(
            progress.lock().unwrap().last(),
            Some(&ImportProgress::Reading {
                done: 10,
                total: 10
            })
        );
    }

    #[tokio::test]
    async fn concurrency_is_bounded() {
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let (l2, p2) = (live.clone(), peak.clone());
        let fetch = move |id: String| {
            let (live, peak) = (l2.clone(), p2.clone());
            async move {
                let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                live.fetch_sub(1, Ordering::SeqCst);
                TrackRead::Found(st(&id))
            }
        };
        let out = read_tracks(&ids(20), fetch, quick(), far(), &|_| Ok(()))
            .await
            .unwrap();
        assert_eq!(found(&out), 20);
        assert!(peak.load(Ordering::SeqCst) <= 4);
    }

    #[tokio::test]
    async fn pacing_spaces_request_starts() {
        let starts = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let s2 = starts.clone();
        let fetch = move |id: String| {
            let starts = s2.clone();
            async move {
                starts.lock().unwrap().push(Instant::now());
                TrackRead::Found(st(&id))
            }
        };
        let cfg = ReadConfig {
            pace: Duration::from_millis(20),
            ..quick()
        };
        read_tracks(&ids(6), fetch, cfg, far(), &|_| Ok(()))
            .await
            .unwrap();
        let s = starts.lock().unwrap();
        for w in s.windows(2) {
            // Timers fire slightly early on some platforms: allow a small slack.
            assert!(
                w[1] - w[0] >= Duration::from_millis(15),
                "{:?}",
                w[1] - w[0]
            );
        }
    }

    #[tokio::test]
    async fn a_rate_limit_pauses_every_reader_and_reading_resumes() {
        let starts = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let limited_at = Arc::new(Mutex::new(None::<Instant>));
        let (s2, l2) = (starts.clone(), limited_at.clone());
        let fetch = move |id: String| {
            let (starts, limited_at) = (s2.clone(), l2.clone());
            async move {
                starts.lock().unwrap().push(Instant::now());
                tokio::time::sleep(Duration::from_millis(3)).await;
                let mut l = limited_at.lock().unwrap();
                if id == "id1" && l.is_none() {
                    *l = Some(Instant::now());
                    // Retry-After 0, as Spotify sends it: not a reason to hurry.
                    return TrackRead::RateLimited(Some(Duration::ZERO));
                }
                TrackRead::Found(st(&id))
            }
        };
        let out = read_tracks(&ids(16), fetch, quick(), far(), &|_| Ok(()))
            .await
            .unwrap();
        // The limited track was retried after the pause: nothing is lost.
        assert_eq!(found(&out), 16);
        let t429 = limited_at.lock().unwrap().unwrap();
        let early = starts
            .lock()
            .unwrap()
            .iter()
            .filter(|t| {
                **t > t429 + Duration::from_millis(5) && **t < t429 + Duration::from_millis(30)
            })
            .count();
        assert_eq!(early, 0, "requests started during the pause");
    }

    #[test]
    fn pause_grows_per_event_not_per_response() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            let cfg = ReadConfig {
                rate_start: Duration::from_secs(20),
                rate_max: Duration::from_secs(120),
                ..quick()
            };
            let g = RateGate::new();
            let w1 = g.limited(Some(Duration::ZERO), &cfg);
            assert_eq!(w1, Duration::from_secs(20));
            // A second response of the same event does not grow the pause.
            let w1b = g.limited(None, &cfg);
            assert!(w1b <= Duration::from_secs(20));
            assert_eq!(g.limited_count(), 2);
            // A longer Retry-After wins, but never beyond the cap.
            let g = RateGate::new();
            assert_eq!(
                g.limited(Some(Duration::from_secs(45)), &cfg),
                Duration::from_secs(45)
            );
            let g = RateGate::new();
            assert_eq!(
                g.limited(Some(Duration::from_secs(3600)), &cfg),
                Duration::from_secs(120)
            );
            // Success resets the streak.
            let g = RateGate::new();
            g.limited(None, &cfg);
            g.succeeded();
            assert_eq!(g.lock().streak, 0);
        });
    }

    #[tokio::test]
    async fn late_answers_of_older_requests_do_not_touch_the_streak() {
        let cfg = ReadConfig {
            rate_start: Duration::from_millis(20),
            rate_max: Duration::from_millis(120),
            ..quick()
        };
        let g = RateGate::new();
        let old = Instant::now();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let w = g.limited(None, &cfg);
        assert_eq!(g.lock().streak, 1);
        // A success of a request that began before the pause does not end the streak.
        g.succeeded_since(old);
        assert_eq!(g.lock().streak, 1);
        // Neither does a late 429 of that request, even after the pause ran out.
        tokio::time::sleep(w + Duration::from_millis(5)).await;
        g.limited_since(old, None, &cfg);
        assert_eq!(g.lock().streak, 1);
        // A request started after the event does.
        g.succeeded_since(Instant::now());
        assert_eq!(g.lock().streak, 0);
    }

    #[tokio::test]
    async fn late_retry_after_extends_the_pause_without_growing_the_streak() {
        let cfg = ReadConfig::default();
        let g = RateGate::new();
        let old = Instant::now();
        g.limited(None, &cfg);

        // Model the first pause having expired while the old request was in flight.
        g.lock().pause_until = Some(Instant::now());
        let wait = g.limited_since(old, Some(Duration::from_secs(3600)), &cfg);
        assert_eq!(wait, cfg.rate_max);
        let extended_until = g.lock().pause_until.unwrap();
        assert!(extended_until >= old + wait);
        g.limited_since(old, Some(Duration::from_secs(1)), &cfg);
        assert_eq!(g.lock().pause_until, Some(extended_until));
        assert_eq!(g.lock().streak, 1);
    }

    #[tokio::test]
    async fn waits_double_per_event_up_to_the_cap() {
        let cfg = ReadConfig {
            rate_start: Duration::from_millis(20),
            rate_max: Duration::from_millis(60),
            ..quick()
        };
        let g = RateGate::new();
        let mut waits = vec![];
        for _ in 0..4 {
            let w = g.limited(None, &cfg);
            waits.push(w.as_millis());
            // Let the pause run out: the next 429 is a new event.
            tokio::time::sleep(w + Duration::from_millis(5)).await;
        }
        assert_eq!(waits, vec![20, 40, 60, 60]);
    }

    #[tokio::test]
    async fn repeated_rate_limits_never_drop_tracks_that_can_still_be_read() {
        // Every third request is limited; all 30 tracks are read in the end.
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let fetch = move |id: String| {
            let n = n2.clone();
            async move {
                if n.fetch_add(1, Ordering::SeqCst).is_multiple_of(3) {
                    TrackRead::RateLimited(None)
                } else {
                    TrackRead::Found(st(&id))
                }
            }
        };
        let cfg = ReadConfig {
            rate_start: Duration::from_millis(2),
            rate_max: Duration::from_millis(10),
            ..quick()
        };
        let out = read_tracks(&ids(30), fetch, cfg, far(), &|_| Ok(()))
            .await
            .unwrap();
        assert_eq!(found(&out), 30);
    }

    #[tokio::test]
    async fn a_track_that_stays_limited_is_listed_as_spotify_limit() {
        let fetch = |id: String| async move {
            if id == "id2" {
                TrackRead::RateLimited(None)
            } else {
                TrackRead::Found(st(&id))
            }
        };
        let cfg = ReadConfig {
            rate_start: Duration::from_millis(1),
            rate_max: Duration::from_millis(2),
            max_limited: 3,
            ..quick()
        };
        let out = read_tracks(&ids(6), fetch, cfg, far(), &|_| Ok(()))
            .await
            .unwrap();
        assert_eq!(out[2], ReadState::Failed(FailKind::SpotifyLimit));
        assert_eq!(found(&out), 5);
    }

    #[tokio::test]
    async fn at_the_deadline_unfinished_ids_are_failed_not_lost() {
        let fetch = |id: String| async move {
            if id.as_str() >= "id3" && id != "id10" {
                TrackRead::RateLimited(None)
            } else {
                TrackRead::Found(st(&id))
            }
        };
        let cfg = ReadConfig {
            rate_start: Duration::from_secs(30),
            rate_max: Duration::from_secs(30),
            ..quick()
        };
        let deadline = Instant::now() + Duration::from_millis(150);
        let started = Instant::now();
        let out = read_tracks(&ids(12), fetch, cfg, deadline, &|_| Ok(()))
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(out.len(), 12);
        assert!(matches!(out[0], ReadState::Found(_)));
        assert!(
            out.iter().skip(3).all(|s| matches!(
                s,
                ReadState::Failed(FailKind::SpotifyLimit) | ReadState::Found(_)
            )),
            "{out:?}"
        );
        assert!(out.contains(&ReadState::Failed(FailKind::SpotifyLimit)));
    }

    #[tokio::test]
    async fn waiting_progress_counts_the_pause_down() {
        let first = Arc::new(AtomicUsize::new(0));
        let f2 = first.clone();
        let fetch = move |id: String| {
            let first = f2.clone();
            async move {
                if first.fetch_add(1, Ordering::SeqCst) == 0 {
                    TrackRead::RateLimited(None)
                } else {
                    TrackRead::Found(st(&id))
                }
            }
        };
        let cfg = ReadConfig {
            rate_start: Duration::from_millis(1300),
            rate_max: Duration::from_millis(1300),
            ..quick()
        };
        let waits = Mutex::new(vec![]);
        let send = |p: ImportProgress| {
            if let ImportProgress::Waiting { secs, .. } = p {
                waits.lock().unwrap().push(secs);
            }
            Ok(())
        };
        let out = read_tracks(&ids(3), fetch, cfg, far(), &send)
            .await
            .unwrap();
        assert_eq!(found(&out), 3);
        let w = waits.lock().unwrap();
        assert!(
            !w.is_empty() && w.iter().all(|s| (1..=2).contains(s)),
            "{w:?}"
        );
    }

    #[tokio::test]
    async fn offline_gives_up_early() {
        let fetch = |_id: String| async { TrackRead::Transient(net()) };
        let e = read_tracks(&ids(20), fetch, quick(), far(), &|_| Ok(()))
            .await
            .unwrap_err();
        assert!(matches!(e, ImportError::Network(_)));
    }

    #[tokio::test]
    async fn a_panicking_read_is_one_failed_track() {
        let fetch = |id: String| async move {
            if id == "id0" || id == "id1" {
                panic!("okuma paniği");
            }
            TrackRead::Found(st(&id))
        };
        let out = read_tracks(&ids(12), fetch, quick(), far(), &|_| Ok(()))
            .await
            .unwrap();
        assert_eq!(out[0], ReadState::Failed(FailKind::Network));
        assert_eq!(found(&out), 10);
    }
}
