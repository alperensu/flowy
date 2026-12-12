//! Playlist import without any account: Spotify public playlists/albums (via the public
//! embed page) and YouTube / YouTube Music playlists (via `flowy-ytmusic`). Spotify
//! tracks are matched to YouTube Music by search and scoring.
//!
//! No network access happens until [`Importer::inspect`] or [`Importer::import`] is
//! called. Spotify requests go only to `https://open.spotify.com`.

mod error;
pub mod http;
pub mod link;
pub mod matching;
pub mod spotify;
pub mod spotify_export;
mod types;

use std::collections::HashMap;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use flowy_plugin_api::{ErrorKind, ProviderError, ProviderResult, Track};
use flowy_ytmusic::YtMusic;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

pub use error::ImportError;
pub use link::{
    ImportLink, MAX_TRACK_LINKS, SHORT_LINK_MESSAGE, TrackLinks, parse_input, parse_link,
    parse_track_links,
};
pub use types::{
    ImportItem, ImportProgress, ImportResult, ImportSource, MAX_ARTISTS, MAX_TEXT_CHARS,
    MatchOutcome, SourceKind, SourceTrack, cap_text, is_unsafe_text_char,
};

use matching::{is_confident, is_plausible, query_for, score};
use spotify::SpotifyKind;

/// Parallel track matches.
pub const MATCH_CONCURRENCY: usize = 4;
/// Upper bound for one track (two searches, each with one retry).
pub const TRACK_TIMEOUT: Duration = Duration::from_secs(45);
/// Pause before retrying a failed search (doubled after a rate limit).
pub const RETRY_BACKOFF: Duration = Duration::from_secs(1);
/// Upper bound for a whole import.
pub const IMPORT_DEADLINE: Duration = Duration::from_secs(10 * 60);
/// Upper bound for [`Importer::inspect`].
pub const INSPECT_DEADLINE: Duration = Duration::from_secs(30);
/// Most tracks [`Importer::match_tracks`] accepts; the rest are ignored.
pub const MAX_MATCH_TRACKS: usize = 50_000;
/// Safety cap for YouTube playlists.
pub const YOUTUBE_MAX_ITEMS: usize = 5000;
/// The import stops when this many first searches all failed.
pub const FIRST_FAILURES_ABORT: usize = 8;
const MAX_ALTERNATIVES: usize = 3;
/// Parallel Spotify track page reads (pasted track links).
pub const READ_CONCURRENCY: usize = 4;
/// Tries per track page (with doubling backoff between them).
pub const READ_ATTEMPTS: u32 = 3;
/// Extra import time per pasted track link (reading + matching).
pub const PER_TRACK_TIME: Duration = Duration::from_millis(900);
/// Title of an import made from pasted track links.
pub const PASTED_TITLE: &str = "Spotify’dan yapıştırılanlar";
/// Source label of a pasted track that Spotify did not return.
pub const UNREADABLE_REASON: &str = "Spotify’dan okunamadı";

/// Most tries for one track page (transient errors and rate limits together).
pub const READ_MAX_TRIES: u32 = 6;
/// Rate limits (429) in one job, across all readers, after which reading stops.
pub const READ_RATE_LIMIT_STOP: usize = 10;
/// Wait after a 429 without a usable `Retry-After`.
pub const RATE_LIMIT_WAIT: Duration = Duration::from_secs(5);
const RATE_LIMIT_PREFIX: &str = "Spotify şimdilik çok fazla istek aldığını söylüyor";

/// Turkish message for a rate-limit stop; with the server's wait, in whole minutes.
pub fn rate_limit_message(wait: Option<Duration>) -> String {
    match wait {
        Some(d) => {
            let mins = d.as_secs().div_ceil(60).max(1);
            format!("{RATE_LIMIT_PREFIX}; yaklaşık {mins} dakika sonra tekrar dene.")
        }
        None => format!("{RATE_LIMIT_PREFIX}; birkaç dakika sonra tekrar dene."),
    }
}

/// Is this a [`rate_limit_message`] (shown to the user as is).
pub fn is_rate_limit_message(m: &str) -> bool {
    m.starts_with(RATE_LIMIT_PREFIX)
}

/// Shared, time-based pause for all readers: after a 429 nobody sends until the
/// server-given instant, whatever other in-flight requests return. Also counts every
/// 429 of the job.
#[derive(Default)]
struct RateGate {
    state: std::sync::Mutex<RateState>,
}

#[derive(Default)]
struct RateState {
    block: Option<RateBlock>,
    count: usize,
}

#[derive(Clone, Copy)]
enum RateBlock {
    Paused(tokio::time::Instant),
    Stopped(Option<Duration>),
}

impl RateGate {
    async fn fetch(
        &self,
        request: impl Future<Output = spotify::TrackRead>,
    ) -> Result<spotify::TrackRead, Option<Duration>> {
        let mut request = pin!(request);
        let mut started = false;
        loop {
            let result = poll_fn(|cx| {
                if started {
                    return request.as_mut().poll(cx).map(Ok);
                }
                // Start under the same lock used to record a 429. Release it
                // after the first poll so requests can be in flight together.
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match state.block {
                    Some(block @ RateBlock::Stopped(_)) => return Poll::Ready(Err(block)),
                    Some(block @ RateBlock::Paused(t)) if t > tokio::time::Instant::now() => {
                        return Poll::Ready(Err(block));
                    }
                    _ => {}
                }
                started = true;
                request.as_mut().poll(cx).map(Ok)
            })
            .await;
            match result {
                Ok(read) => return Ok(read),
                Err(RateBlock::Paused(t)) => tokio::time::sleep_until(t).await,
                Err(RateBlock::Stopped(wait)) => return Err(wait),
            }
        }
    }

    /// Records a 429 and returns the job's stop reason if its limit was reached.
    fn limited(&self, wait: Duration) -> Result<(), Option<Duration>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(RateBlock::Stopped(reason)) = state.block {
            return Err(reason);
        }
        state.count += 1;
        if wait > http::MAX_RETRY_AFTER || state.count >= READ_RATE_LIMIT_STOP {
            let reason = (wait > http::MAX_RETRY_AFTER).then_some(wait);
            state.block = Some(RateBlock::Stopped(reason));
            return Err(reason);
        }
        let t = tokio::time::Instant::now() + wait;
        if !matches!(state.block, Some(RateBlock::Paused(old)) if old >= t) {
            state.block = Some(RateBlock::Paused(t));
        }
        Ok(())
    }
}

/// How one pasted track ended.
enum ReadOut {
    Read(Option<SourceTrack>),
    Failed,
    /// Spotify rate limits for too long or too often: stop reading (with the server's
    /// wait, if it gave one).
    Stop(Option<Duration>),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ReadConfig {
    pub concurrency: usize,
    pub backoff: Duration,
    pub rate_wait: Duration,
}

impl Default for ReadConfig {
    fn default() -> Self {
        Self {
            concurrency: READ_CONCURRENCY,
            backoff: RETRY_BACKOFF,
            rate_wait: RATE_LIMIT_WAIT,
        }
    }
}

async fn read_one<F, Fut>(id: String, fetch: F, gate: Arc<RateGate>, cfg: ReadConfig) -> ReadOut
where
    F: Fn(String) -> Fut + Sync,
    Fut: Future<Output = spotify::TrackRead>,
{
    use spotify::TrackRead;
    let mut wait = cfg.backoff;
    let mut tries = 0;
    loop {
        let result = match gate.fetch(async { fetch(id.clone()).await }).await {
            Ok(result) => result,
            Err(reason) => return ReadOut::Stop(reason),
        };
        tries += 1;
        match result {
            TrackRead::Found(t) => return ReadOut::Read(Some(t)),
            TrackRead::Missing => return ReadOut::Read(None),
            // A page we cannot understand will not change on retry.
            TrackRead::Permanent(_) => return ReadOut::Failed,
            TrackRead::Transient(_) if tries < READ_ATTEMPTS => {
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
            TrackRead::Transient(_) => return ReadOut::Failed,
            TrackRead::RateLimited(after) => {
                let wait = after.unwrap_or(cfg.rate_wait);
                if let Err(reason) = gate.limited(wait) {
                    return ReadOut::Stop(reason);
                }
                if tries >= READ_MAX_TRIES {
                    return ReadOut::Failed;
                }
            }
        }
    }
}

/// Pasted track reads: one entry per id (`None` = missing or unread) and, if reading
/// stopped early, the Turkish reason.
#[derive(Debug)]
pub(crate) struct ReadAll {
    pub tracks: Vec<Option<SourceTrack>>,
    pub stopped: Option<String>,
}

/// Reads pasted Spotify track ids with at most `concurrency` requests in flight.
/// Transient errors are retried up to [`READ_ATTEMPTS`] times; a 429 pauses every
/// reader until the server's `Retry-After`. A wait over 60 s or too many 429s stop
/// reading: what was read is kept (`stopped` says why); with nothing read it is an
/// error. Missing or unreadable tracks are `None`; a panicking read counts as
/// unreadable. Stops with a network error when the first reads all fail (offline).
pub(crate) async fn read_tracks<F, Fut>(
    ids: &[String],
    fetch: F,
    cfg: ReadConfig,
    send: &impl Fn(ImportProgress) -> Result<(), ImportError>,
) -> Result<ReadAll, ImportError>
where
    F: Fn(String) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = spotify::TrackRead> + Send + 'static,
{
    let total = ids.len();
    let mut out: Vec<Option<SourceTrack>> = vec![None; total];
    let gate = Arc::new(RateGate::default());
    let mut set: JoinSet<ReadOut> = JoinSet::new();
    let mut index_of: HashMap<tokio::task::Id, usize> = HashMap::new();
    let spawn = |set: &mut JoinSet<ReadOut>, map: &mut HashMap<_, _>, i: usize| {
        let h = set.spawn(read_one(ids[i].clone(), fetch.clone(), gate.clone(), cfg));
        map.insert(h.id(), i);
    };
    let mut next = 0;
    while next < total.min(cfg.concurrency.max(1)) {
        spawn(&mut set, &mut index_of, next);
        next += 1;
    }
    let (mut done, mut failures) = (0, 0);
    while let Some(j) = set.join_next_with_id().await {
        let (id, r) = match j {
            Ok((id, r)) => (id, r),
            // A panicking read is one unreadable track; the queue goes on.
            Err(e) if e.is_panic() => (e.id(), ReadOut::Failed),
            Err(_) => return Err(ImportError::Cancelled),
        };
        let Some(i) = index_of.remove(&id) else {
            continue;
        };
        done += 1;
        match r {
            ReadOut::Read(t) => out[i] = t,
            ReadOut::Failed => failures += 1,
            ReadOut::Stop(wait) => {
                // Dropping the set aborts the other readers.
                set.abort_all();
                let msg = rate_limit_message(wait);
                if out.iter().all(Option::is_none) {
                    return Err(ImportError::Network(msg));
                }
                return Ok(ReadAll {
                    tracks: out,
                    stopped: Some(msg),
                });
            }
        }
        if failures == done && done >= FIRST_FAILURES_ABORT.min(total).max(1) {
            return Err(ImportError::Network(
                "Spotify’dan şarkı bilgileri okunamıyor; bağlantını kontrol edip yeniden dene"
                    .into(),
            ));
        }
        send(ImportProgress::Reading { done, total })?;
        if next < total {
            spawn(&mut set, &mut index_of, next);
            next += 1;
        }
    }
    Ok(ReadAll {
        tracks: out,
        stopped: None,
    })
}

/// Search backend used for matching (YouTube Music in production, a fake in tests).
pub(crate) trait TrackSearch: Send + Sync + 'static {
    fn songs(&self, q: &str) -> impl Future<Output = ProviderResult<Vec<Track>>> + Send;
    fn videos(&self, q: &str) -> impl Future<Output = ProviderResult<Vec<Track>>> + Send;
}

impl TrackSearch for YtMusic {
    fn songs(&self, q: &str) -> impl Future<Output = ProviderResult<Vec<Track>>> + Send {
        self.search_songs(q)
    }
    fn videos(&self, q: &str) -> impl Future<Output = ProviderResult<Vec<Track>>> + Send {
        self.search_videos(q)
    }
}

fn retryable(e: &ProviderError) -> bool {
    matches!(
        e.kind,
        ErrorKind::Network
            | ErrorKind::RateLimited
            | ErrorKind::Timeout
            | ErrorKind::Unavailable
            | ErrorKind::Other
            | ErrorKind::Internal
    )
}

/// Runs a search; retries once after a backoff on transient errors. A `NotFound`
/// error counts as "no results".
async fn search_with_retry<F, Fut>(f: F, backoff: Duration) -> ProviderResult<Vec<Track>>
where
    F: Fn() -> Fut,
    Fut: Future<Output = ProviderResult<Vec<Track>>>,
{
    let first = match f().await {
        Err(e) if e.kind == ErrorKind::NotFound => return Ok(vec![]),
        r => r,
    };
    match first {
        Err(e) if retryable(&e) => {
            let wait = if e.kind == ErrorKind::RateLimited {
                backoff * 2
            } else {
                backoff
            };
            tokio::time::sleep(wait).await;
            match f().await {
                Err(e) if e.kind == ErrorKind::NotFound => Ok(vec![]),
                r => r,
            }
        }
        r => r,
    }
}

fn failed(e: &ProviderError) -> MatchOutcome {
    let reason = match e.kind {
        ErrorKind::RateLimited => "YouTube Music çok fazla istek bildirdi".to_string(),
        ErrorKind::Timeout => "arama zaman aşımına uğradı".to_string(),
        ErrorKind::Network => "YouTube Music'e ulaşılamadı".to_string(),
        // İstemci içinde yakalanan hata (çoğunlukla bağlantı yokken): ağ hatası gibi.
        ErrorKind::Internal => {
            "YouTube Music'e şu an ulaşılamıyor; birazdan tekrar dene.".to_string()
        }
        _ => cap_text(&format!("arama başarısız: {}", e.message)),
    };
    MatchOutcome::Failed { reason }
}

/// Matches one source track: songs first, videos only if no confident song match.
/// Search errors (after one retry) give [`MatchOutcome::Failed`], never `NotFound`.
pub(crate) async fn match_track<S: TrackSearch>(
    search: &S,
    src: &SourceTrack,
    backoff: Duration,
) -> MatchOutcome {
    let q = query_for(src);
    let mut scored: Vec<(f32, bool, bool, Track)> = vec![];
    let push = |scored: &mut Vec<(f32, bool, bool, Track)>, tracks: Vec<Track>| {
        for t in tracks {
            if t.id.is_empty() || scored.iter().any(|(_, _, _, x)| x.id == t.id) {
                continue;
            }
            let s = score(src, &t);
            scored.push((s.total, is_confident(&s), is_plausible(&s), t));
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    };
    match search_with_retry(|| search.songs(&q), backoff).await {
        Ok(tracks) => push(&mut scored, tracks),
        Err(e) => return failed(&e),
    }
    if !scored.iter().any(|(_, ok, _, _)| *ok) {
        match search_with_retry(|| search.videos(&q), backoff).await {
            Ok(tracks) => push(&mut scored, tracks),
            Err(e) if scored.is_empty() => return failed(&e),
            Err(_) => {}
        }
    }
    // A confident candidate wins even if a non-confident one scored higher.
    if let Some(i) = scored.iter().position(|(_, ok, _, _)| *ok) {
        let (total, _, _, track) = scored.remove(i);
        return MatchOutcome::Matched {
            track,
            confidence: total,
        };
    }
    let mut plausible = scored.into_iter().filter(|(_, _, p, _)| *p);
    match plausible.next() {
        Some((total, _, _, best)) => MatchOutcome::Uncertain {
            best,
            confidence: total,
            alternatives: plausible
                .take(MAX_ALTERNATIVES)
                .map(|(_, _, _, t)| t)
                .collect(),
        },
        None => MatchOutcome::NotFound,
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MatchConfig {
    pub concurrency: usize,
    pub track_timeout: Duration,
    pub backoff: Duration,
}

impl Default for MatchConfig {
    fn default() -> Self {
        Self {
            concurrency: MATCH_CONCURRENCY,
            track_timeout: TRACK_TIMEOUT,
            backoff: RETRY_BACKOFF,
        }
    }
}

fn searches_failing() -> ImportError {
    ImportError::Network(
        "YouTube Music aramaları başarısız oluyor; bağlantını kontrol edip yeniden dene".into(),
    )
}

/// Too many failures: the first [`FIRST_FAILURES_ABORT`] (or all, for short lists)
/// failed, or at least 80% of 10+ finished tracks failed.
fn should_abort(failed: usize, done: usize, total: usize) -> bool {
    (failed == done && done >= FIRST_FAILURES_ABORT.min(total).max(1))
        || (done >= 10 && failed * 5 >= done * 4)
}

/// Shown when the import time limit stops matching.
pub const DEADLINE_REASON: &str = "süre sınırı doldu, kalan şarkılar aranamadı";

/// Matched items plus why matching stopped early, if it did.
#[derive(Debug)]
pub(crate) struct MatchedAll {
    pub items: Vec<ImportItem>,
    pub stopped: Option<String>,
}

/// Matches all tracks with at most `cfg.concurrency` in flight, in source order.
/// At `deadline` it stops and returns what is done; unfinished tracks are `Failed`.
/// Dropping the returned future (abort/cancel) aborts in-flight searches.
pub(crate) async fn match_all<S: TrackSearch>(
    search: Arc<S>,
    sources: Vec<SourceTrack>,
    cfg: MatchConfig,
    deadline: tokio::time::Instant,
    send: &impl Fn(ImportProgress) -> Result<(), ImportError>,
) -> Result<MatchedAll, ImportError> {
    let mut stopped = None;
    let total = sources.len();
    let mut outcomes: Vec<Option<MatchOutcome>> = vec![None; total];
    let mut set: JoinSet<MatchOutcome> = JoinSet::new();
    let mut index_of: HashMap<tokio::task::Id, usize> = HashMap::new();
    let (mut next, mut done, mut failures) = (0, 0, 0);
    let spawn = |set: &mut JoinSet<MatchOutcome>, map: &mut HashMap<_, _>, i: usize| {
        let search = search.clone();
        let src = sources[i].clone();
        let h = set.spawn(async move {
            tokio::time::timeout(cfg.track_timeout, match_track(&*search, &src, cfg.backoff))
                .await
                .unwrap_or_else(|_| MatchOutcome::Failed {
                    reason: "arama zaman aşımına uğradı".into(),
                })
        });
        map.insert(h.id(), i);
    };
    while next < total.min(cfg.concurrency.max(1)) {
        spawn(&mut set, &mut index_of, next);
        next += 1;
    }
    loop {
        let joined = match tokio::time::timeout_at(deadline, set.join_next_with_id()).await {
            Ok(Some(j)) => j,
            Ok(None) => break,
            Err(_) => {
                // Dropping the set below aborts the in-flight searches.
                set.abort_all();
                stopped = Some(DEADLINE_REASON.to_string());
                break;
            }
        };
        let (id, out) = match joined {
            Ok((id, out)) => (id, out),
            Err(e) if e.is_panic() => (
                e.id(),
                MatchOutcome::Failed {
                    reason: "iç hata".into(),
                },
            ),
            Err(_) => return Err(ImportError::Cancelled),
        };
        let Some(i) = index_of.remove(&id) else {
            continue;
        };
        if matches!(out, MatchOutcome::Failed { .. }) {
            failures += 1;
        }
        outcomes[i] = Some(out);
        done += 1;
        if should_abort(failures, done, total) {
            return Err(searches_failing());
        }
        send(ImportProgress::Track {
            index: i,
            done,
            total,
        })?;
        if next < total {
            spawn(&mut set, &mut index_of, next);
            next += 1;
        }
    }
    let missing_reason = if stopped.is_some() {
        "süre sınırı doldu"
    } else {
        "iç hata"
    };
    let items = sources
        .into_iter()
        .zip(outcomes)
        .map(|(source, o)| ImportItem {
            source,
            outcome: o.unwrap_or_else(|| MatchOutcome::Failed {
                reason: missing_reason.into(),
            }),
        })
        .collect();
    Ok(MatchedAll { items, stopped })
}

/// Source list as read, before matching.
struct Fetched {
    kind: SourceKind,
    title: String,
    owner: Option<String>,
    total: Option<u32>,
    truncated: bool,
    items: FetchedItems,
}

enum FetchedItems {
    /// Spotify metadata that still needs matching.
    ToMatch(Vec<SourceTrack>),
    /// YouTube tracks that map directly.
    Direct(Vec<Track>),
}

/// Caps every external string of a YouTube track.
fn cap_track(mut t: Track) -> Track {
    t.title = cap_text(&t.title);
    t.artists.truncate(MAX_ARTISTS);
    for a in &mut t.artists {
        a.name = cap_text(&a.name);
    }
    if let Some(a) = &mut t.album {
        a.name = cap_text(&a.name);
    }
    t
}

fn source_from_track(t: &Track) -> SourceTrack {
    SourceTrack {
        title: t.title.clone(),
        artists: t.artists.iter().map(|a| a.name.clone()).collect(),
        album: t.album.as_ref().map(|a| a.name.clone()),
        duration_ms: t.duration_ms,
        isrc: None,
        spotify_id: None,
    }
}

/// Result of [`Importer::match_tracks`]: one item per matched source track, in source
/// order. Sources beyond [`MAX_MATCH_TRACKS`] produce no items (see `stopped`).
#[derive(Debug, Clone, PartialEq)]
pub struct MatchBatch {
    pub items: Vec<ImportItem>,
    /// Set when matching stopped early (time limit); unfinished items are `Failed`.
    pub stopped: Option<String>,
}

/// Imports playlists from pasted links. Cheap to clone.
#[derive(Clone)]
pub struct Importer {
    yt: Arc<YtMusic>,
    http: reqwest::Client,
}

impl Importer {
    /// Builds its own restricted HTTP client ([`http::default_client`]: https only, no
    /// cookie store, redirects only inside the allowlist). Each request additionally
    /// enforces the host allowlist, a 10 s timeout and a 5 MiB body cap.
    pub fn new(yt: Arc<YtMusic>) -> Result<Self, ImportError> {
        let http = http::default_client()
            .map_err(|_| ImportError::Network("HTTPS istemcisi kurulamadı".into()))?;
        Ok(Self { yt, http })
    }

    async fn fetch(&self, link: &ImportLink, youtube_limit: usize) -> Result<Fetched, ImportError> {
        match link {
            // Read in `run_import` (needs progress); never reaches here.
            ImportLink::SpotifyTracks(_) => Err(ImportError::Parse("iç hata".into())),
            ImportLink::SpotifyPlaylist(id) | ImportLink::SpotifyAlbum(id) => {
                let (kind, skind) = match link {
                    ImportLink::SpotifyAlbum(_) => (SourceKind::SpotifyAlbum, SpotifyKind::Album),
                    _ => (SourceKind::SpotifyPlaylist, SpotifyKind::Playlist),
                };
                let list = spotify::fetch_list(&self.http, skind, id).await?;
                // The cap check uses the raw entry count, before filtering.
                let raw = list.raw_count;
                let (total, truncated) = if raw < spotify::EMBED_TRACK_LIMIT {
                    (u32::try_from(raw).ok(), false)
                } else {
                    let page_total = if skind == SpotifyKind::Playlist {
                        spotify::fetch_playlist_total(&self.http, id).await
                    } else {
                        None
                    };
                    spotify::truncation(raw, page_total)
                };
                Ok(Fetched {
                    kind,
                    title: list.title,
                    owner: list.owner,
                    total,
                    truncated,
                    items: FetchedItems::ToMatch(list.tracks),
                })
            }
            ImportLink::YouTubePlaylist(id) => {
                let full = self.yt.playlist_full(id, youtube_limit).await?;
                let p = full.playlist;
                let n = p.tracks.len();
                let tracks: Vec<Track> = p
                    .tracks
                    .into_iter()
                    .filter(|t| !t.id.trim().is_empty())
                    .map(cap_track)
                    .collect();
                Ok(Fetched {
                    kind: SourceKind::YouTubePlaylist,
                    title: cap_text(&p.summary.title),
                    owner: p.summary.owner.map(|o| cap_text(&o)),
                    total: p.summary.track_count.or(if full.complete {
                        u32::try_from(n).ok()
                    } else {
                        None
                    }),
                    truncated: !full.complete,
                    items: FetchedItems::Direct(tracks),
                })
            }
        }
    }

    /// Reads title, owner and track count without matching anything (at most 30 s).
    pub async fn inspect(&self, url: &str) -> Result<ImportSource, ImportError> {
        let link = parse_input(url)?;
        if let ImportLink::SpotifyTracks(ids) = &link {
            // Pasted links: nothing to fetch yet.
            return Ok(ImportSource {
                kind: SourceKind::SpotifyTracks,
                title: PASTED_TITLE.into(),
                owner: None,
                track_count: u32::try_from(ids.len()).ok(),
            });
        }
        // One page is enough for YouTube metadata.
        let f = tokio::time::timeout(INSPECT_DEADLINE, self.fetch(&link, 1))
            .await
            .map_err(|_| ImportError::Network("liste bilgisi zaman aşımına uğradı".into()))??;
        Ok(ImportSource {
            kind: f.kind,
            title: f.title,
            owner: f.owner,
            track_count: f.total,
        })
    }

    /// Starts an import on the current Tokio runtime (at most 10 minutes). Progress
    /// arrives on the receiver; the handle yields the result. Cancel with
    /// `JoinHandle::abort()` or by dropping the receiver; in-flight searches are aborted
    /// with it. Must be called inside a Tokio runtime.
    pub fn import(
        &self,
        url: &str,
    ) -> (
        mpsc::UnboundedReceiver<ImportProgress>,
        JoinHandle<Result<ImportResult, ImportError>>,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = self.clone();
        let link = parse_input(url);
        let handle = tokio::spawn(async move {
            let link = link?;
            // Pasted track lists can be long: every track adds reading and matching time.
            let extra = match &link {
                ImportLink::SpotifyTracks(ids) => PER_TRACK_TIME * ids.len() as u32,
                _ => Duration::ZERO,
            };
            let deadline = tokio::time::Instant::now() + IMPORT_DEADLINE + extra;
            // Matching returns partial results at `deadline`; this outer bound (with a
            // short grace period) only guards the list fetch and anything unexpected.
            tokio::time::timeout_at(
                deadline + Duration::from_secs(15),
                this.run_import(link, tx, deadline),
            )
            .await
            .map_err(|_| ImportError::Network("aktarma zaman aşımına uğradı".into()))?
        });
        (rx, handle)
    }

    /// Matches already-known source tracks (e.g. from a Spotify data export) to
    /// YouTube Music, with the same concurrency, retries, progress and cancel
    /// semantics as [`Importer::import`]: progress arrives on the receiver
    /// (`Listed` first, then one `Track` per finished track), `JoinHandle::abort()` or
    /// dropping the receiver cancels. At `time_limit` it returns what is done and
    /// `stopped` explains why unfinished tracks are `Failed`. Must be called inside a
    /// Tokio runtime.
    pub fn match_tracks(
        &self,
        sources: Vec<SourceTrack>,
        time_limit: Duration,
    ) -> (
        mpsc::UnboundedReceiver<ImportProgress>,
        JoinHandle<Result<MatchBatch, ImportError>>,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();
        let yt = self.yt.clone();
        let handle = tokio::spawn(async move {
            let send = |p: ImportProgress| tx.send(p).map_err(|_| ImportError::Cancelled);
            let mut sources = sources;
            let capped = sources.len() > MAX_MATCH_TRACKS;
            sources.truncate(MAX_MATCH_TRACKS);
            send(ImportProgress::Listed {
                title: String::new(),
                total: sources.len(),
            })?;
            let deadline = tokio::time::Instant::now() + time_limit;
            let m = match_all(yt, sources, MatchConfig::default(), deadline, &send).await?;
            let cap_msg = "En fazla 50 000 şarkı eşleştirilebilir".to_owned();
            let stopped = match (m.stopped, capped) {
                (Some(r), true) => Some(format!("{r}; {cap_msg}")),
                (None, true) => Some(cap_msg),
                (r, false) => r,
            };
            Ok(MatchBatch {
                items: m.items,
                stopped,
            })
        });
        (rx, handle)
    }

    async fn run_import(
        &self,
        link: ImportLink,
        tx: mpsc::UnboundedSender<ImportProgress>,
        deadline: tokio::time::Instant,
    ) -> Result<ImportResult, ImportError> {
        let send = |p: ImportProgress| tx.send(p).map_err(|_| ImportError::Cancelled);
        send(ImportProgress::Fetching)?;
        if let ImportLink::SpotifyTracks(ids) = &link {
            return self.run_pasted(ids, &send, deadline).await;
        }
        let f = self.fetch(&link, YOUTUBE_MAX_ITEMS).await?;
        let mut stopped = None;
        let items = match f.items {
            FetchedItems::Direct(tracks) => {
                let total = tracks.len();
                send(ImportProgress::Listed {
                    title: f.title.clone(),
                    total,
                })?;
                tracks
                    .into_iter()
                    .enumerate()
                    .map(|(i, t)| {
                        send(ImportProgress::Track {
                            index: i,
                            done: i + 1,
                            total,
                        })?;
                        Ok(ImportItem {
                            source: source_from_track(&t),
                            outcome: MatchOutcome::Matched {
                                track: t,
                                confidence: 1.0,
                            },
                        })
                    })
                    .collect::<Result<Vec<_>, ImportError>>()?
            }
            FetchedItems::ToMatch(sources) => {
                send(ImportProgress::Listed {
                    title: f.title.clone(),
                    total: sources.len(),
                })?;
                let m = match_all(
                    self.yt.clone(),
                    sources,
                    MatchConfig::default(),
                    deadline,
                    &send,
                )
                .await?;
                stopped = m.stopped;
                m.items
            }
        };
        Ok(ImportResult {
            title: f.title,
            kind: f.kind,
            items,
            truncated: f.truncated,
            source_total: f.total,
            stopped,
        })
    }

    /// Pasted track links: read each track page, match the readable ones, keep the
    /// unreadable ones as `Failed` in their place.
    async fn run_pasted(
        &self,
        ids: &[String],
        send: &impl Fn(ImportProgress) -> Result<(), ImportError>,
        deadline: tokio::time::Instant,
    ) -> Result<ImportResult, ImportError> {
        let client = self.http.clone();
        let fetch = move |id: String| {
            let client = client.clone();
            async move { spotify::fetch_track(&client, &id).await }
        };
        let read = tokio::time::timeout_at(
            deadline,
            read_tracks(ids, fetch, ReadConfig::default(), send),
        )
        .await
        .map_err(|_| ImportError::Network("Spotify’dan okuma zaman aşımına uğradı".into()))??;
        merge_pasted(read, |sources| async move {
            send(ImportProgress::Listed {
                title: PASTED_TITLE.into(),
                total: sources.len(),
            })?;
            match_all(
                self.yt.clone(),
                sources,
                MatchConfig::default(),
                deadline,
                send,
            )
            .await
        })
        .await
    }
}

/// Matches the readable pasted tracks and puts the unreadable ones back in place.
async fn merge_pasted<M, Fut>(read: ReadAll, match_fn: M) -> Result<ImportResult, ImportError>
where
    M: FnOnce(Vec<SourceTrack>) -> Fut,
    Fut: Future<Output = Result<MatchedAll, ImportError>>,
{
    let ReadAll {
        tracks: read,
        stopped: read_stopped,
    } = read;
    let total = read.len();
    let sources: Vec<SourceTrack> = read.iter().flatten().cloned().collect();
    let m = match_fn(sources).await?;
    let stopped = match (read_stopped, m.stopped) {
        (Some(a), Some(b)) => Some(format!("{a} {b}")),
        (a, b) => a.or(b),
    };
    let mut matched = m.items.into_iter();
    let items = read
        .into_iter()
        .map(|r| match r {
            Some(_) => matched.next().ok_or(ImportError::Parse("iç hata".into())),
            None => Ok(ImportItem {
                source: SourceTrack {
                    title: "Bilinmeyen Spotify şarkısı".into(),
                    artists: vec![],
                    album: None,
                    duration_ms: None,
                    isrc: None,
                    spotify_id: None,
                },
                outcome: MatchOutcome::Failed {
                    reason: UNREADABLE_REASON.into(),
                },
            }),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ImportResult {
        title: PASTED_TITLE.into(),
        kind: SourceKind::SpotifyTracks,
        items,
        truncated: false,
        source_total: u32::try_from(total).ok(),
        stopped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
            backoff: Duration::from_millis(2),
            rate_wait: Duration::from_millis(5),
        }
    }

    fn spot_net() -> ImportError {
        ImportError::Network("x".into())
    }

    #[tokio::test]
    async fn pasted_tracks_are_read_with_retries_and_bounded_concurrency() {
        use spotify::TrackRead;
        let ids: Vec<String> = (0..10).map(|i| format!("id{i}")).collect();
        let calls = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let live = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let (c2, l2, p2) = (calls.clone(), live.clone(), peak.clone());
        let fetch = move |id: String| {
            let (calls, live, peak) = (c2.clone(), l2.clone(), p2.clone());
            async move {
                let n = {
                    let mut m = calls.lock().unwrap();
                    let e = m.entry(id.clone()).or_default();
                    *e += 1;
                    *e
                };
                let now = live.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                live.fetch_sub(1, Ordering::SeqCst);
                match id.as_str() {
                    // Fails twice, then works.
                    "id3" if n < 3 => TrackRead::Transient(spot_net()),
                    "id5" => TrackRead::Missing,
                    "id7" => TrackRead::Transient(spot_net()),
                    // Not retried.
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
        let out = read_tracks(&ids, fetch, quick(), &send)
            .await
            .unwrap()
            .tracks;
        assert_eq!(out.len(), 10);
        assert_eq!(out[3].as_ref().unwrap().title, "id3");
        assert!(out[5].is_none() && out[7].is_none() && out[8].is_none());
        assert_eq!(out.iter().flatten().count(), 7);
        assert!(peak.load(Ordering::SeqCst) <= 4);
        let calls = calls.lock().unwrap();
        assert_eq!(calls["id3"], 3);
        assert_eq!(calls["id5"], 1);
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
    async fn pasted_reading_gives_up_when_offline() {
        let ids: Vec<String> = (0..20).map(|i| format!("id{i}")).collect();
        let fetch = |_id: String| async { spotify::TrackRead::Transient(spot_net()) };
        let e = read_tracks(&ids, fetch, quick(), &|_| Ok(()))
            .await
            .unwrap_err();
        assert!(matches!(e, ImportError::Network(m) if !is_rate_limit_message(&m)));
    }

    #[tokio::test]
    async fn a_panicking_read_counts_as_unreadable_and_the_queue_goes_on() {
        let ids: Vec<String> = (0..12).map(|i| format!("id{i}")).collect();
        let fetch = |id: String| async move {
            if id == "id0" || id == "id1" {
                panic!("okuma paniği");
            }
            spotify::TrackRead::Found(st(&id))
        };
        let last = Mutex::new(None);
        let send = |p: ImportProgress| {
            *last.lock().unwrap() = Some(p);
            Ok(())
        };
        let out = read_tracks(&ids, fetch, quick(), &send)
            .await
            .unwrap()
            .tracks;
        assert!(out[0].is_none() && out[1].is_none());
        assert_eq!(out.iter().flatten().count(), 10);
        assert_eq!(
            *last.lock().unwrap(),
            Some(ImportProgress::Reading {
                done: 12,
                total: 12
            })
        );
    }

    #[tokio::test]
    async fn a_rate_limit_pauses_every_reader() {
        let ids: Vec<String> = (0..16).map(|i| format!("id{i}")).collect();
        let starts = Arc::new(Mutex::new(Vec::<(String, tokio::time::Instant)>::new()));
        let limited_at = Arc::new(Mutex::new(None::<tokio::time::Instant>));
        let (s2, l2) = (starts.clone(), limited_at.clone());
        let fetch = move |id: String| {
            let (starts, limited_at) = (s2.clone(), l2.clone());
            async move {
                starts
                    .lock()
                    .unwrap()
                    .push((id.clone(), tokio::time::Instant::now()));
                tokio::time::sleep(Duration::from_millis(5)).await;
                let mut l = limited_at.lock().unwrap();
                if id == "id1" && l.is_none() {
                    *l = Some(tokio::time::Instant::now());
                    return spotify::TrackRead::RateLimited(Some(Duration::from_millis(150)));
                }
                spotify::TrackRead::Found(st(&id))
            }
        };
        let out = read_tracks(&ids, fetch, quick(), &|_| Ok(()))
            .await
            .unwrap()
            .tracks;
        assert_eq!(out.iter().flatten().count(), 16);
        let t429 = limited_at.lock().unwrap().unwrap();
        // Readers already in flight may finish; nobody starts a new request in the pause.
        let early: Vec<_> = starts
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, t)| *t > t429 + Duration::from_millis(10))
            .filter(|(_, t)| *t < t429 + Duration::from_millis(140))
            .cloned()
            .collect();
        assert!(early.is_empty(), "{early:?}");
    }

    #[tokio::test]
    async fn repeated_rate_limits_stop_the_job() {
        let ids: Vec<String> = (0..50).map(|i| format!("id{i}")).collect();
        let calls = Arc::new(AtomicUsize::new(0));
        let c2 = calls.clone();
        let fetch = move |_id: String| {
            let calls = c2.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                spotify::TrackRead::RateLimited(Some(Duration::from_millis(1)))
            }
        };
        let e = read_tracks(&ids, fetch, quick(), &|_| Ok(()))
            .await
            .unwrap_err();
        assert!(
            matches!(&e, ImportError::Network(m) if is_rate_limit_message(m)),
            "{e}"
        );
        // Bounded: about the stop count plus the readers in flight.
        assert!(calls.load(Ordering::SeqCst) <= READ_RATE_LIMIT_STOP + 4);
    }

    #[tokio::test]
    async fn rate_limits_are_counted_even_between_successes() {
        // 429 and 200 alternate: a streak reset would never stop; the job count does.
        let ids: Vec<String> = (0..200).map(|i| format!("id{i}")).collect();
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let fetch = move |id: String| {
            let n = n2.clone();
            async move {
                if n.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
                    spotify::TrackRead::RateLimited(Some(Duration::from_millis(1)))
                } else {
                    spotify::TrackRead::Found(st(&id))
                }
            }
        };
        let r = read_tracks(&ids, fetch, quick(), &|_| Ok(()))
            .await
            .unwrap();
        // Results so far are kept; the rest is unread.
        let read = r.tracks.iter().flatten().count();
        assert!(read > 0 && read < 200, "{read}");
        assert!(is_rate_limit_message(r.stopped.as_deref().unwrap()));
        assert!(n.load(Ordering::SeqCst) < 60);
    }

    #[tokio::test]
    async fn a_long_retry_after_stops_at_once_and_keeps_what_was_read() {
        let ids: Vec<String> = (0..20).map(|i| format!("id{i}")).collect();
        let fetch = |id: String| async move {
            if id == "id6" {
                spotify::TrackRead::RateLimited(Some(Duration::from_secs(150)))
            } else {
                spotify::TrackRead::Found(st(&id))
            }
        };
        let cfg = ReadConfig {
            concurrency: 1,
            ..quick()
        };
        let r = read_tracks(&ids, fetch, cfg, &|_| Ok(())).await.unwrap();
        assert_eq!(r.tracks.iter().flatten().count(), 6);
        assert_eq!(
            r.stopped.as_deref(),
            Some(
                "Spotify şimdilik çok fazla istek aldığını söylüyor; yaklaşık 3 dakika sonra tekrar dene."
            )
        );
        // Nothing read yet: a plain error with the same message.
        let fetch =
            |_id: String| async { spotify::TrackRead::RateLimited(Some(Duration::from_secs(600))) };
        let e = read_tracks(&ids, fetch, quick(), &|_| Ok(()))
            .await
            .unwrap_err();
        assert!(
            matches!(&e, ImportError::Network(m) if m.contains("10 dakika")),
            "{e}"
        );
    }

    #[tokio::test]
    async fn a_long_retry_after_blocks_other_requests_before_queue_cancellation() {
        let gate = Arc::new(RateGate::default());
        let first_request = tokio::sync::Notify::new();
        let limit_recorded = tokio::sync::Notify::new();
        let calls = AtomicUsize::new(0);
        let wait = Duration::from_secs(61);

        let retrying = read_one(
            "retrying".into(),
            |_| async {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    first_request.notify_one();
                    limit_recorded.notified().await;
                    spotify::TrackRead::Transient(spot_net())
                } else {
                    spotify::TrackRead::Missing
                }
            },
            gate.clone(),
            quick(),
        );
        let limiting = async {
            first_request.notified().await;
            let result = read_one(
                "limited".into(),
                |_| async { spotify::TrackRead::RateLimited(http::retry_after(Some("61"))) },
                gate,
                quick(),
            )
            .await;
            limit_recorded.notify_one();
            result
        };

        // Let the first worker try to retry without a queue to cancel it.
        let (retrying, limiting) = tokio::join!(retrying, limiting);
        assert!(matches!(limiting, ReadOut::Stop(Some(after)) if after == wait));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(matches!(retrying, ReadOut::Stop(Some(after)) if after == wait));
    }

    #[tokio::test]
    async fn pasted_merge_keeps_order_and_unreadable_tracks() {
        let read = ReadAll {
            tracks: vec![Some(st("a")), None, Some(st("b"))],
            stopped: Some("okuma durdu".into()),
        };
        let r = merge_pasted(read, |sources| async move {
            assert_eq!(sources.len(), 2);
            Ok(MatchedAll {
                items: sources
                    .into_iter()
                    .map(|s| ImportItem {
                        source: s,
                        outcome: MatchOutcome::NotFound,
                    })
                    .collect(),
                stopped: None,
            })
        })
        .await
        .unwrap();
        let titles: Vec<_> = r.items.iter().map(|i| i.source.title.as_str()).collect();
        assert_eq!(titles, vec!["a", "Bilinmeyen Spotify şarkısı", "b"]);
        assert!(
            matches!(&r.items[1].outcome, MatchOutcome::Failed { reason } if reason == UNREADABLE_REASON)
        );
        assert_eq!(r.stopped.as_deref(), Some("okuma durdu"));
        assert_eq!(
            (r.kind, r.source_total, r.truncated),
            (SourceKind::SpotifyTracks, Some(3), false)
        );
    }
    use flowy_plugin_api::ArtistRef;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn t(id: &str, title: &str, artist: &str, secs: u64) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: title.into(),
            artists: vec![ArtistRef {
                id: None,
                name: artist.into(),
            }],
            album: None,
            duration_ms: Some(secs * 1000),
            thumbnails: vec![],
            explicit: false,
        }
    }

    fn src(title: &str, artist: &str, secs: u64) -> SourceTrack {
        SourceTrack {
            title: title.into(),
            artists: vec![artist.into()],
            album: None,
            duration_ms: Some(secs * 1000),
            isrc: None,
            spotify_id: None,
        }
    }

    /// Scripted fake: per call returns the next scripted result (last one repeats).
    struct Fake {
        songs: Mutex<Vec<ProviderResult<Vec<Track>>>>,
        videos: Mutex<Vec<ProviderResult<Vec<Track>>>>,
        song_calls: AtomicUsize,
        video_calls: AtomicUsize,
    }

    fn pop(v: &Mutex<Vec<ProviderResult<Vec<Track>>>>) -> ProviderResult<Vec<Track>> {
        let mut v = v.lock().unwrap();
        if v.len() > 1 {
            v.remove(0)
        } else {
            v[0].clone()
        }
    }

    impl TrackSearch for Fake {
        async fn songs(&self, _q: &str) -> ProviderResult<Vec<Track>> {
            self.song_calls.fetch_add(1, Ordering::SeqCst);
            pop(&self.songs)
        }
        async fn videos(&self, _q: &str) -> ProviderResult<Vec<Track>> {
            self.video_calls.fetch_add(1, Ordering::SeqCst);
            pop(&self.videos)
        }
    }

    fn fake(
        songs: Vec<ProviderResult<Vec<Track>>>,
        videos: Vec<ProviderResult<Vec<Track>>>,
    ) -> Fake {
        Fake {
            songs: Mutex::new(songs),
            videos: Mutex::new(videos),
            song_calls: 0.into(),
            video_calls: 0.into(),
        }
    }

    fn net() -> ProviderError {
        ProviderError::new(ErrorKind::Network, "x")
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
    }

    const NO_WAIT: Duration = Duration::from_millis(1);

    #[test]
    fn confident_song_skips_video_search() {
        let f = fake(
            vec![Ok(vec![
                t("a", "Şımarık (Remix)", "Tarkan", 236),
                t("b", "Şımarık", "Tarkan", 236),
            ])],
            vec![Ok(vec![])],
        );
        let out = rt().block_on(match_track(&f, &src("Şımarık", "Tarkan", 237), NO_WAIT));
        assert!(
            matches!(&out, MatchOutcome::Matched { track, confidence } if track.id == "b" && *confidence > 0.9),
            "{out:?}"
        );
        assert_eq!(f.video_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn falls_back_to_videos() {
        let f = fake(
            vec![Ok(vec![t("s", "Başka Şarkı", "Başkası", 100)])],
            vec![Ok(vec![t(
                "v",
                "Barış Manço - Gülpembe (Official Audio)",
                "Barış Manço",
                268,
            )])],
        );
        let out = rt().block_on(match_track(
            &f,
            &src("Gülpembe", "Barış Manço", 268),
            NO_WAIT,
        ));
        assert!(
            matches!(&out, MatchOutcome::Matched { track, .. } if track.id == "v"),
            "{out:?}"
        );
        assert_eq!(f.video_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn uncertain_with_alternatives() {
        let f = fake(
            vec![Ok(vec![
                t("a", "Dudu (Remix)", "Tarkan", 274),
                t("b", "Dudu - Live", "Tarkan", 280),
            ])],
            vec![Ok(vec![])],
        );
        let out = rt().block_on(match_track(&f, &src("Dudu", "Tarkan", 274), NO_WAIT));
        match out {
            MatchOutcome::Uncertain {
                best, alternatives, ..
            } => {
                assert_eq!(best.id, "a");
                assert_eq!(alternatives.len(), 1);
            }
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn errors_are_failed_not_not_found() {
        // Songs fail twice (with retry): Failed.
        let f = fake(vec![Err(net())], vec![Ok(vec![])]);
        let out = rt().block_on(match_track(
            &f,
            &src("Gülpembe", "Barış Manço", 268),
            NO_WAIT,
        ));
        assert!(matches!(out, MatchOutcome::Failed { .. }), "{out:?}");
        assert_eq!(f.song_calls.load(Ordering::SeqCst), 2);
        // Songs empty, videos fail: Failed.
        let f = fake(vec![Ok(vec![])], vec![Err(net())]);
        let out = rt().block_on(match_track(
            &f,
            &src("Gülpembe", "Barış Manço", 268),
            NO_WAIT,
        ));
        assert!(matches!(out, MatchOutcome::Failed { .. }), "{out:?}");
        // A real miss stays NotFound.
        let f = fake(
            vec![Ok(vec![t("x", "Completely Different", "Nobody", 30)])],
            vec![Ok(vec![])],
        );
        let out = rt().block_on(match_track(
            &f,
            &src("Gülpembe", "Barış Manço", 268),
            NO_WAIT,
        ));
        assert_eq!(out, MatchOutcome::NotFound);
    }

    #[test]
    fn internal_error_is_retried_and_reported_like_network() {
        let internal = || ProviderError::new(ErrorKind::Internal, "panik");
        // Bir kez yeniden denenir, ikinci deneme tutarsa eşleşir.
        let f = fake(
            vec![Err(internal()), Ok(vec![t("b", "Şımarık", "Tarkan", 236)])],
            vec![Ok(vec![])],
        );
        let out = rt().block_on(match_track(&f, &src("Şımarık", "Tarkan", 236), NO_WAIT));
        assert!(matches!(out, MatchOutcome::Matched { .. }), "{out:?}");
        assert_eq!(f.song_calls.load(Ordering::SeqCst), 2);
        // İki kez başarısızsa Failed, anlaşılır gerekçeyle (iç mesaj gösterilmez).
        let f = fake(vec![Err(internal()), Err(internal())], vec![Ok(vec![])]);
        let out = rt().block_on(match_track(&f, &src("Şımarık", "Tarkan", 236), NO_WAIT));
        assert_eq!(
            out,
            MatchOutcome::Failed {
                reason: "YouTube Music'e şu an ulaşılamıyor; birazdan tekrar dene.".into()
            }
        );
        assert_eq!(f.song_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn retry_recovers_from_one_error() {
        let f = fake(
            vec![Err(net()), Ok(vec![t("b", "Şımarık", "Tarkan", 236)])],
            vec![Ok(vec![])],
        );
        let out = rt().block_on(match_track(&f, &src("Şımarık", "Tarkan", 236), NO_WAIT));
        assert!(matches!(out, MatchOutcome::Matched { .. }), "{out:?}");
        assert_eq!(f.song_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn abort_rule() {
        assert!(should_abort(8, 8, 100));
        assert!(!should_abort(7, 8, 100));
        assert!(should_abort(3, 3, 3));
        assert!(!should_abort(2, 2, 3));
        assert!(should_abort(8, 10, 100));
        assert!(!should_abort(7, 10, 100));
    }

    /// Fake for match_all: sleeps, counts in-flight calls and finished calls.
    struct Slow {
        delay: Duration,
        fail: bool,
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
        started: AtomicUsize,
        finished: AtomicUsize,
    }

    impl Slow {
        fn new(delay: Duration, fail: bool) -> Arc<Self> {
            Arc::new(Self {
                delay,
                fail,
                in_flight: 0.into(),
                max_in_flight: 0.into(),
                started: 0.into(),
                finished: 0.into(),
            })
        }
        async fn run(&self) -> ProviderResult<Vec<Track>> {
            self.started.fetch_add(1, Ordering::SeqCst);
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            self.finished.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                Err(ProviderError::new(ErrorKind::Auth, "x"))
            } else {
                Ok(vec![t("id", "Song", "Artist", 200)])
            }
        }
    }

    impl TrackSearch for Slow {
        async fn songs(&self, _q: &str) -> ProviderResult<Vec<Track>> {
            self.run().await
        }
        async fn videos(&self, _q: &str) -> ProviderResult<Vec<Track>> {
            self.run().await
        }
    }

    fn sources(n: usize) -> Vec<SourceTrack> {
        (0..n).map(|_| src("Song", "Artist", 200)).collect()
    }

    fn mt_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_time()
            .build()
            .unwrap()
    }

    fn far() -> tokio::time::Instant {
        tokio::time::Instant::now() + Duration::from_secs(60)
    }

    fn cfg(timeout: Duration) -> MatchConfig {
        MatchConfig {
            concurrency: MATCH_CONCURRENCY,
            track_timeout: timeout,
            backoff: NO_WAIT,
        }
    }

    #[test]
    fn match_all_respects_cap_and_reports_progress() {
        let s = Slow::new(Duration::from_millis(15), false);
        let events = Mutex::new(vec![]);
        let send = |p: ImportProgress| {
            events.lock().unwrap().push(p);
            Ok(())
        };
        let items = mt_rt()
            .block_on(match_all(
                s.clone(),
                sources(20),
                cfg(Duration::from_secs(5)),
                far(),
                &send,
            ))
            .unwrap()
            .items;
        assert_eq!(items.len(), 20);
        assert!(
            items
                .iter()
                .all(|i| matches!(i.outcome, MatchOutcome::Matched { .. }))
        );
        assert!(s.max_in_flight.load(Ordering::SeqCst) <= MATCH_CONCURRENCY);
        assert!(s.max_in_flight.load(Ordering::SeqCst) >= 2);
        let ev = events.lock().unwrap();
        assert_eq!(ev.len(), 20);
        let dones: Vec<usize> = ev
            .iter()
            .map(|e| match e {
                ImportProgress::Track { done, total, .. } => {
                    assert_eq!(*total, 20);
                    *done
                }
                o => panic!("{o:?}"),
            })
            .collect();
        assert_eq!(dones, (1..=20).collect::<Vec<_>>());
        let mut idx: Vec<usize> = ev
            .iter()
            .map(|e| match e {
                ImportProgress::Track { index, .. } => *index,
                _ => unreachable!(),
            })
            .collect();
        idx.sort_unstable();
        assert_eq!(idx, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn match_all_per_track_timeout_fails_track() {
        let s = Slow::new(Duration::from_millis(500), false);
        let send = |_p: ImportProgress| Ok(());
        // 3 tracks, all time out: below the abort threshold would need >= 3 failures,
        // so expect the import to abort with a clear error.
        let r = mt_rt().block_on(match_all(
            s.clone(),
            sources(3),
            cfg(Duration::from_millis(20)),
            far(),
            &send,
        ));
        assert!(matches!(r, Err(ImportError::Network(_))), "{r:?}");
    }

    #[test]
    fn match_all_returns_partial_results_at_deadline() {
        let rt = mt_rt();
        let s = Slow::new(Duration::from_millis(40), false);
        let send = |_p: ImportProgress| Ok(());
        let m = rt
            .block_on(async {
                let deadline = tokio::time::Instant::now() + Duration::from_millis(150);
                match_all(
                    s.clone(),
                    sources(100),
                    cfg(Duration::from_secs(5)),
                    deadline,
                    &send,
                )
                .await
            })
            .unwrap();
        assert_eq!(m.items.len(), 100);
        assert_eq!(m.stopped.as_deref(), Some(DEADLINE_REASON));
        let matched = m
            .items
            .iter()
            .filter(|i| matches!(i.outcome, MatchOutcome::Matched { .. }))
            .count();
        let failed = m
            .items
            .iter()
            .filter(|i| matches!(i.outcome, MatchOutcome::Failed { .. }))
            .count();
        assert!((4..100).contains(&matched), "{matched}");
        assert_eq!(matched + failed, 100);
    }

    #[test]
    fn match_all_aborts_when_searches_fail() {
        let s = Slow::new(Duration::from_millis(1), true);
        let send = |_p: ImportProgress| Ok(());
        let r = mt_rt().block_on(match_all(
            s.clone(),
            sources(50),
            cfg(Duration::from_secs(5)),
            far(),
            &send,
        ));
        assert!(matches!(r, Err(ImportError::Network(_))), "{r:?}");
        // Stopped early: far fewer than 50 tracks were searched.
        assert!(s.started.load(Ordering::SeqCst) < 20);
    }

    #[test]
    fn match_all_cancel_stops_searches() {
        let rt = mt_rt();
        let s = Slow::new(Duration::from_millis(50), false);
        let s2 = s.clone();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let h = rt.spawn(async move {
            let send = |p: ImportProgress| tx.send(p).map_err(|_| ImportError::Cancelled);
            match_all(s2, sources(100), cfg(Duration::from_secs(5)), far(), &send).await
        });
        rt.block_on(async {
            // Wait for a few tracks, then cancel by dropping the receiver.
            for _ in 0..3 {
                rx.recv().await.unwrap();
            }
            drop(rx);
            let r = h.await.unwrap();
            assert_eq!(r.unwrap_err(), ImportError::Cancelled);
            let started = s.started.load(Ordering::SeqCst);
            let finished = s.finished.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(s.started.load(Ordering::SeqCst), started, "no new searches");
            // In-flight searches (50 ms) would have finished by now unless aborted.
            assert_eq!(
                s.finished.load(Ordering::SeqCst),
                finished,
                "in-flight aborted"
            );
            assert!(started < 20);
        });
    }

    #[test]
    fn match_all_abort_handle_stops_searches() {
        let rt = mt_rt();
        let s = Slow::new(Duration::from_millis(50), false);
        let s2 = s.clone();
        let h = rt.spawn(async move {
            let send = |_p: ImportProgress| Ok(());
            match_all(s2, sources(100), cfg(Duration::from_secs(5)), far(), &send).await
        });
        rt.block_on(async {
            tokio::time::sleep(Duration::from_millis(120)).await;
            h.abort();
            assert!(h.await.unwrap_err().is_cancelled());
            let started = s.started.load(Ordering::SeqCst);
            let finished = s.finished.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(s.started.load(Ordering::SeqCst), started);
            assert_eq!(s.finished.load(Ordering::SeqCst), finished);
        });
    }

    #[test]
    fn summary_reports_truncation_and_failures() {
        let mut items = vec![
            ImportItem {
                source: src("a", "b", 1),
                outcome: MatchOutcome::NotFound,
            };
            100
        ];
        items[0].outcome = MatchOutcome::Failed { reason: "x".into() };
        let r = ImportResult {
            title: "x".into(),
            kind: SourceKind::SpotifyPlaylist,
            items,
            truncated: true,
            source_total: Some(150),
            stopped: None,
        };
        assert_eq!(
            r.summary(),
            "ilk 100 şarkı aktarıldı (toplam 150); 0 eşleşti, 0 belirsiz, 99 bulunamadı, 1 aranamadı"
        );
    }

    #[test]
    fn result_round_trips_through_json() {
        let r = ImportItem {
            source: src("Şımarık", "Tarkan", 236),
            outcome: MatchOutcome::Matched {
                track: t("id", "Şımarık", "Tarkan", 236),
                confidence: 0.9,
            },
        };
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<ImportItem>(&s).unwrap(), r);
    }
}
