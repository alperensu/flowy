//! Playlist import without any account: Spotify public playlists/albums (via the public
//! embed page) and YouTube / YouTube Music playlists (via `flowy-ytmusic`). Spotify
//! tracks are matched to YouTube Music by search and scoring.
//!
//! No network access happens until [`Importer::inspect`] or [`Importer::import`] is
//! called. Spotify requests go only to `https://open.spotify.com`.

pub mod artist_stats;
pub mod counter;
pub mod draft;
mod error;
pub mod formats;
pub mod http;
pub mod link;
pub mod matching;
mod read;
pub mod share_file;
pub mod spotify;
pub mod spotify_export;
mod types;

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
    FailKind, ImportItem, ImportProgress, ImportResult, ImportSource, MAX_ARTISTS, MAX_TEXT_CHARS,
    MatchOutcome, SourceKind, SourceTrack, cap_text, is_unsafe_text_char,
};

use matching::{is_confident, is_plausible, query_for, score};
use spotify::SpotifyKind;

/// Parallel track matches.
pub const MATCH_CONCURRENCY: usize = 4;
/// Upper bound for one track (a few searches, each with retries and rate-limit waits).
pub const TRACK_TIMEOUT: Duration = Duration::from_secs(150);
/// Pause before retrying a failed search (doubled after a rate limit).
pub const RETRY_BACKOFF: Duration = Duration::from_secs(1);
/// Upper bound for a whole import (pasted track links add [`PER_TRACK_TIME`] each).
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
/// Extra import time per pasted track link (reading + matching).
pub const PER_TRACK_TIME: Duration = Duration::from_secs(3);
/// Part of the pasted import's budget that reading may use: the base plus
/// [`READ_TIME_PER_TRACK`] per link; matching gets the rest.
pub const READ_TIME_BASE: Duration = Duration::from_secs(8 * 60);
pub const READ_TIME_PER_TRACK: Duration = Duration::from_secs(2);
/// Title of an import made from pasted track links.
pub const PASTED_TITLE: &str = "Spotify’dan yapıştırılanlar";
pub use read::{READ_ATTEMPTS, READ_CONCURRENCY, READ_PACE, UNREADABLE_TITLE};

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

/// Rate-limit retries of one search (waits double from the backoff, capped).
const RATE_RETRIES: u32 = 6;
/// Longest wait between two rate-limit retries.
const RATE_RETRY_CAP: Duration = Duration::from_secs(30);

/// Runs a search; retries once after a backoff on transient errors. A rate limit is
/// waited out with doubling waits (up to [`RATE_RETRIES`] times), so it is never
/// mistaken for "no result". A `NotFound` error counts as "no results".
async fn search_with_retry<F, Fut>(
    f: F,
    backoff: Duration,
    rate_limited: &AtomicBool,
) -> ProviderResult<Vec<Track>>
where
    F: Fn() -> Fut,
    Fut: Future<Output = ProviderResult<Vec<Track>>>,
{
    rate_limited.store(false, Ordering::Relaxed);
    let mut limited = 0u32;
    let mut other_retried = false;
    loop {
        let result = f().await;
        rate_limited.store(
            matches!(&result, Err(e) if e.kind == ErrorKind::RateLimited),
            Ordering::Relaxed,
        );
        match result {
            Err(e) if e.kind == ErrorKind::NotFound => return Ok(vec![]),
            Err(e) if e.kind == ErrorKind::RateLimited && limited < RATE_RETRIES => {
                limited += 1;
                tokio::time::sleep((backoff * 2u32.pow(limited)).min(RATE_RETRY_CAP)).await;
            }
            Err(e) if e.kind != ErrorKind::RateLimited && retryable(&e) && !other_retried => {
                other_retried = true;
                tokio::time::sleep(backoff).await;
            }
            r => return r,
        }
    }
}

const RATE_LIMITED_REASON: &str = "YouTube Music çok fazla istek bildirdi";

fn failed(e: &ProviderError) -> MatchOutcome {
    let reason = match e.kind {
        ErrorKind::RateLimited => RATE_LIMITED_REASON.to_string(),
        ErrorKind::Timeout => "arama zaman aşımına uğradı".to_string(),
        ErrorKind::Network => "YouTube Music'e ulaşılamadı".to_string(),
        // İstemci içinde yakalanan hata (çoğunlukla bağlantı yokken): ağ hatası gibi.
        ErrorKind::Internal => {
            "YouTube Music'e şu an ulaşılamıyor; birazdan tekrar dene.".to_string()
        }
        _ => cap_text(&format!("arama başarısız: {}", e.message)),
    };
    MatchOutcome::Failed {
        reason,
        kind: FailKind::Network,
    }
}

/// Matches one source track: songs first, videos only if no confident song match.
/// Search errors (after one retry) give [`MatchOutcome::Failed`], never `NotFound`.
#[cfg(test)]
pub(crate) async fn match_track<S: TrackSearch>(
    search: &S,
    src: &SourceTrack,
    backoff: Duration,
) -> MatchOutcome {
    match_track_with_rate_limit(search, src, backoff, &AtomicBool::new(false)).await
}

/// The source with title and artist swapped, when it has exactly one artist ("A - B"
/// lines where the order is not known).
fn swapped(src: &SourceTrack) -> Option<SourceTrack> {
    let [artist] = src.artists.as_slice() else {
        return None;
    };
    (!artist.trim().is_empty() && !src.title.trim().is_empty()).then(|| SourceTrack {
        title: artist.clone(),
        artists: vec![src.title.clone()],
        album: src.album.clone(),
        duration_ms: src.duration_ms,
        isrc: None,
        spotify_id: None,
    })
}

/// Rank of an outcome when two readings of a line are compared.
fn outcome_rank(o: &MatchOutcome) -> f32 {
    match o {
        MatchOutcome::Matched { confidence, .. } => 2.0 + confidence,
        MatchOutcome::Uncertain { confidence, .. } => 1.0 + confidence,
        MatchOutcome::NotFound => 0.0,
        MatchOutcome::Failed { .. } => -1.0,
    }
}

/// Like [`match_track_with_rate_limit`]; with `either_order` a line that did not match
/// surely is also tried with artist and title swapped, and the better reading wins. The
/// result is built from the swapped reading's tracks, so scoring stays unchanged.
async fn match_track_ordered<S: TrackSearch>(
    search: &S,
    src: &SourceTrack,
    backoff: Duration,
    rate_limited: &AtomicBool,
    either_order: bool,
) -> MatchOutcome {
    let first = match_track_with_rate_limit(search, src, backoff, rate_limited).await;
    if !either_order
        || matches!(
            first,
            MatchOutcome::Matched { .. } | MatchOutcome::Failed { .. }
        )
    {
        return first;
    }
    let Some(alt) = swapped(src) else {
        return first;
    };
    let second = match_track_with_rate_limit(search, &alt, backoff, rate_limited).await;
    if outcome_rank(&second) > outcome_rank(&first) {
        second
    } else {
        first
    }
}

/// Tracks whether the current search is retrying a rate limit for the track timeout.
async fn match_track_with_rate_limit<S: TrackSearch>(
    search: &S,
    src: &SourceTrack,
    backoff: Duration,
    rate_limited: &AtomicBool,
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
    match search_with_retry(|| search.songs(&q), backoff, rate_limited).await {
        Ok(tracks) => push(&mut scored, tracks),
        Err(e) => return failed(&e),
    }
    if !scored.iter().any(|(_, ok, _, _)| *ok) {
        match search_with_retry(|| search.videos(&q), backoff, rate_limited).await {
            Ok(tracks) => push(&mut scored, tracks),
            Err(e) if scored.is_empty() => return failed(&e),
            Err(_) => {}
        }
    }
    // Still nothing confident: simpler queries (title alone, all artists). The scoring
    // stays the same, so a looser search cannot make a wrong song pass.
    if !scored.iter().any(|(_, ok, _, _)| *ok) {
        for fq in matching::fallback_queries(src, &q) {
            match search_with_retry(|| search.songs(&fq), backoff, rate_limited).await {
                // The looser query must still share an artist with the source: a title-only
                // hit by someone else is not a candidate (it would reach "uncertain").
                Ok(mut tracks) => {
                    tracks.retain(|t| score(src, t).artist > 0.0);
                    push(&mut scored, tracks)
                }
                Err(e) if scored.is_empty() => return failed(&e),
                Err(_) => {}
            }
            if scored.iter().any(|(_, ok, _, _)| *ok) {
                break;
            }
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
    /// A burst of search failures ends matching early with what is done (the rest is
    /// listed as failed and can be retried) instead of failing the whole import.
    pub keep_partial: bool,
    /// Also try title and artist swapped for lines that did not match surely.
    pub either_order: bool,
}

impl Default for MatchConfig {
    fn default() -> Self {
        Self {
            concurrency: MATCH_CONCURRENCY,
            track_timeout: TRACK_TIMEOUT,
            backoff: RETRY_BACKOFF,
            keep_partial: false,
            either_order: false,
        }
    }
}

const SEARCHES_FAILING: &str =
    "YouTube Music aramaları başarısız oluyor; bağlantını kontrol edip yeniden dene";

fn searches_failing() -> ImportError {
    ImportError::Network(SEARCHES_FAILING.into())
}

fn searches_failing_reason() -> String {
    "YouTube Music aramaları başarısız oluyor; kalan şarkılar için Tekrar dene".into()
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
    match_all_sink(search, sources, cfg, deadline, send, None).await
}

/// Called with the source index and outcome of every track as soon as it finishes
/// (also on a time-limit or failure stop), so a caller can save partial results.
pub type OutcomeSink = Arc<dyn Fn(usize, &MatchOutcome) + Send + Sync>;

pub(crate) async fn match_all_sink<S: TrackSearch>(
    search: Arc<S>,
    sources: Vec<SourceTrack>,
    cfg: MatchConfig,
    deadline: tokio::time::Instant,
    send: &impl Fn(ImportProgress) -> Result<(), ImportError>,
    sink: Option<&OutcomeSink>,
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
            let rate_limited = AtomicBool::new(false);
            tokio::time::timeout(
                cfg.track_timeout,
                match_track_ordered(&*search, &src, cfg.backoff, &rate_limited, cfg.either_order),
            )
            .await
            .unwrap_or_else(|_| MatchOutcome::Failed {
                // A timeout while the search was waiting out rate limits is a rate limit:
                // it backs off and is retryable, and does not count towards "searches fail".
                reason: if rate_limited.load(Ordering::Relaxed) {
                    RATE_LIMITED_REASON.into()
                } else {
                    "arama zaman aşımına uğradı".into()
                },
                kind: FailKind::Network,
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
                    kind: FailKind::Network,
                },
            ),
            Err(_) => return Err(ImportError::Cancelled),
        };
        let Some(i) = index_of.remove(&id) else {
            continue;
        };
        // Rate-limited searches wait and retry; a burst of them is not "searches fail".
        if matches!(&out, MatchOutcome::Failed { reason, .. } if reason != RATE_LIMITED_REASON) {
            failures += 1;
        }
        if let Some(sink) = sink {
            sink(i, &out);
        }
        outcomes[i] = Some(out);
        done += 1;
        if should_abort(failures, done, total) {
            if !cfg.keep_partial {
                return Err(searches_failing());
            }
            set.abort_all();
            stopped = Some(searches_failing_reason());
            break;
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
    let missing_reason = match stopped.as_deref() {
        Some(DEADLINE_REASON) => "süre sınırı doldu",
        Some(_) => "YouTube Music aramaları başarısız oluyor",
        None => "iç hata",
    };
    let items = sources
        .into_iter()
        .zip(outcomes)
        .map(|(source, o)| ImportItem {
            source,
            outcome: o.unwrap_or_else(|| MatchOutcome::Failed {
                reason: missing_reason.into(),
                kind: FailKind::Network,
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

/// Options of [`Importer::match_tracks_with`].
#[derive(Clone, Default)]
pub struct MatchOptions {
    /// Lines of free text: also try artist and title swapped (see
    /// [`SourceKind::either_order`]).
    pub either_order: bool,
    /// Sees every finished outcome with its source index.
    pub sink: Option<OutcomeSink>,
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
        self.match_tracks_with(sources, time_limit, MatchOptions::default())
    }

    /// [`Importer::match_tracks`] with options: swapped-order retry for free-text lines
    /// and a sink that sees every finished outcome (used to save an unfinished import).
    pub fn match_tracks_with(
        &self,
        sources: Vec<SourceTrack>,
        time_limit: Duration,
        opts: MatchOptions,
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
            let cfg = MatchConfig {
                either_order: opts.either_order,
                ..MatchConfig::default()
            };
            let m = match_all_sink(yt, sources, cfg, deadline, &send, opts.sink.as_ref()).await?;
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
        // Reading may use only part of the budget so matching keeps some time.
        let n = ids.len() as u32;
        let slack = (IMPORT_DEADLINE + PER_TRACK_TIME * n)
            .saturating_sub(READ_TIME_BASE + READ_TIME_PER_TRACK * n);
        let read_deadline = deadline.checked_sub(slack).unwrap_or(deadline);
        let read =
            read::read_tracks(ids, fetch, read::ReadConfig::default(), read_deadline, send).await?;
        merge_pasted(ids, read, |sources| async move {
            send(ImportProgress::Listed {
                title: PASTED_TITLE.into(),
                total: sources.len(),
            })?;
            let cfg = MatchConfig {
                keep_partial: true,
                ..MatchConfig::default()
            };
            match_all(self.yt.clone(), sources, cfg, deadline, send).await
        })
        .await
    }
}

/// Item for a pasted id that could not be read from Spotify: it stays in its place and
/// carries the reason and category.
fn unread_item(id: &str, kind: FailKind) -> ImportItem {
    let reason = match kind {
        FailKind::NotFound => "Spotify’da bulunamadı (kaldırılmış olabilir)",
        FailKind::SpotifyLimit => "Spotify sınırı yüzünden okunamadı; sonra tekrar dene",
        FailKind::Network => "Spotify’a ulaşılamadı; tekrar dene",
    };
    ImportItem {
        source: SourceTrack {
            title: format!("{UNREADABLE_TITLE} {id}"),
            artists: vec![],
            album: None,
            duration_ms: None,
            isrc: None,
            spotify_id: Some(id.to_owned()),
        },
        outcome: MatchOutcome::Failed {
            reason: reason.into(),
            kind,
        },
    }
}

/// Matches the readable pasted tracks and puts the unreadable ones back in place: the
/// result has exactly one item per pasted id, in paste order.
async fn merge_pasted<M, Fut>(
    ids: &[String],
    read: Vec<read::ReadState>,
    match_fn: M,
) -> Result<ImportResult, ImportError>
where
    M: FnOnce(Vec<SourceTrack>) -> Fut,
    Fut: Future<Output = Result<MatchedAll, ImportError>>,
{
    use read::ReadState;
    let total = read.len();
    let sources: Vec<SourceTrack> = read
        .iter()
        .filter_map(|r| match r {
            ReadState::Found(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    let m = match_fn(sources).await?;
    let mut matched = m.items.into_iter();
    let items = read
        .into_iter()
        .zip(ids)
        .map(|(r, id)| match r {
            ReadState::Found(_) => matched.next().ok_or(ImportError::Parse("iç hata".into())),
            ReadState::Missing => Ok(unread_item(id, FailKind::NotFound)),
            ReadState::Failed(k) => Ok(unread_item(id, k)),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ImportResult {
        title: PASTED_TITLE.into(),
        kind: SourceKind::SpotifyTracks,
        items,
        truncated: false,
        source_total: u32::try_from(total).ok(),
        stopped: m.stopped,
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

    #[tokio::test]
    async fn pasted_merge_keeps_order_and_lists_every_unread_id_with_its_category() {
        use read::ReadState;
        let ids: Vec<String> = ["a1", "b2", "c3", "d4", "e5"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let read = vec![
            ReadState::Found(st("a")),
            ReadState::Missing,
            ReadState::Failed(FailKind::SpotifyLimit),
            ReadState::Found(st("b")),
            ReadState::Failed(FailKind::Network),
        ];
        let r = merge_pasted(&ids, read, |sources| async move {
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
        // One item per pasted id: nothing is dropped silently.
        assert_eq!(r.items.len(), ids.len());
        let titles: Vec<_> = r.items.iter().map(|i| i.source.title.as_str()).collect();
        assert_eq!(
            titles,
            vec![
                "a",
                "Spotify şarkısı b2",
                "Spotify şarkısı c3",
                "b",
                "Spotify şarkısı e5"
            ]
        );
        let kinds: Vec<_> = r
            .items
            .iter()
            .map(|i| match &i.outcome {
                MatchOutcome::Failed { kind, .. } => Some(*kind),
                _ => None,
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                None,
                Some(FailKind::NotFound),
                Some(FailKind::SpotifyLimit),
                None,
                Some(FailKind::Network)
            ]
        );
        assert_eq!(
            (r.kind, r.source_total, r.truncated),
            (SourceKind::SpotifyTracks, Some(5), false)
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
            view_count: None,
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
                reason: "YouTube Music'e şu an ulaşılamıyor; birazdan tekrar dene.".into(),
                kind: FailKind::Network,
            }
        );
        assert_eq!(f.song_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn title_only_fallback_ignores_a_track_by_someone_else() {
        // The first query finds nothing; the title-only query returns a same-titled song
        // by another artist with a fitting duration: not a candidate at all.
        let f = fake(
            vec![Ok(vec![]), Ok(vec![t("x", "Dudu", "Başka Biri", 274)])],
            vec![Ok(vec![])],
        );
        let out = rt().block_on(match_track(&f, &src("Dudu", "Tarkan", 274), NO_WAIT));
        assert_eq!(out, MatchOutcome::NotFound, "{out:?}");
        // The same song by the right artist still comes through the fallback.
        let f = fake(
            vec![Ok(vec![]), Ok(vec![t("y", "Dudu", "Tarkan", 274)])],
            vec![Ok(vec![])],
        );
        let out = rt().block_on(match_track(&f, &src("Dudu", "Tarkan", 274), NO_WAIT));
        assert!(matches!(out, MatchOutcome::Matched { .. }), "{out:?}");
    }

    #[test]
    fn track_timeout_during_rate_limit_does_not_count_as_failure() {
        // Every search is limited for good; each track times out while backing off. That
        // must not trip the failure rule: all 12 are reported, none as a plain timeout.
        let f = Arc::new(fake(
            vec![Err(ProviderError::new(ErrorKind::RateLimited, "429"))],
            vec![Ok(vec![])],
        ));
        let send = |_p: ImportProgress| Ok(());
        let m = mt_rt()
            .block_on(match_all(
                f,
                sources(12),
                cfg(Duration::from_millis(30)),
                far(),
                &send,
            ))
            .expect("rate limits never abort the import");
        assert!(m.stopped.is_none());
        assert_eq!(m.items.len(), 12);
        assert!(m.items.iter().all(|i| matches!(
            &i.outcome,
            MatchOutcome::Failed { reason, .. } if reason == RATE_LIMITED_REASON
        )));
    }

    #[test]
    fn track_timeout_after_rate_limit_recovery_counts_as_failure() {
        struct StalledVideos(Fake);

        impl TrackSearch for StalledVideos {
            async fn songs(&self, q: &str) -> ProviderResult<Vec<Track>> {
                self.0.songs(q).await
            }

            async fn videos(&self, _q: &str) -> ProviderResult<Vec<Track>> {
                self.0.video_calls.fetch_add(1, Ordering::SeqCst);
                std::future::pending().await
            }
        }

        let search = Arc::new(StalledVideos(fake(
            vec![
                Err(ProviderError::new(ErrorKind::RateLimited, "429")),
                Ok(vec![]),
            ],
            vec![Ok(vec![])],
        )));
        let result = rt()
            .block_on(match_all(
                search.clone(),
                sources(1),
                MatchConfig {
                    keep_partial: true,
                    ..cfg(Duration::from_millis(150))
                },
                far(),
                &|_| Ok(()),
            ))
            .unwrap();
        assert_eq!(search.0.song_calls.load(Ordering::SeqCst), 2);
        assert_eq!(search.0.video_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            result.items[0].outcome,
            MatchOutcome::Failed {
                reason: "arama zaman aşımına uğradı".into(),
                kind: FailKind::Network,
            }
        );
        assert_eq!(result.stopped, Some(searches_failing_reason()));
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

    /// Fake provider for the large-import test: every 5th search is rate limited, songs
    /// whose number is a multiple of 50 have no match on the provider.
    struct Big {
        calls: AtomicUsize,
        limited: AtomicUsize,
    }

    impl TrackSearch for Big {
        async fn songs(&self, q: &str) -> ProviderResult<Vec<Track>> {
            if self.calls.fetch_add(1, Ordering::SeqCst) % 5 == 4 {
                self.limited.fetch_add(1, Ordering::SeqCst);
                return Err(ProviderError::new(ErrorKind::RateLimited, "429"));
            }
            tokio::task::yield_now().await;
            let title = q.split(' ').next().unwrap_or_default();
            let n: usize = title.trim_start_matches("song").parse().unwrap_or(1);
            if n.is_multiple_of(50) {
                return Ok(vec![t("zz", "Başka Şarkı", "Başkası", 100)]);
            }
            Ok(vec![t(&format!("yt{n}"), title, "A", 1)])
        }
        async fn videos(&self, _q: &str) -> ProviderResult<Vec<Track>> {
            Ok(vec![])
        }
    }

    #[tokio::test]
    async fn four_thousand_pasted_tracks_are_all_accounted_for_despite_rate_limits() {
        use read::{ReadConfig, ReadState};
        let n = 4000;
        let ids: Vec<String> = (0..n).map(|i| format!("song{i}")).collect();
        // Spotify side: every 7th request is a 429 (Retry-After: 0), every 97th track is
        // gone from Spotify.
        let reqs = Arc::new(AtomicUsize::new(0));
        let r2 = reqs.clone();
        let fetch = move |id: String| {
            let reqs = r2.clone();
            async move {
                if reqs.fetch_add(1, Ordering::SeqCst) % 7 == 6 {
                    return spotify::TrackRead::RateLimited(Some(Duration::ZERO));
                }
                let k: usize = id.trim_start_matches("song").parse().unwrap();
                if k != 0 && k.is_multiple_of(97) {
                    spotify::TrackRead::Missing
                } else {
                    spotify::TrackRead::Found(SourceTrack {
                        title: id,
                        artists: vec!["A".into()],
                        album: None,
                        duration_ms: Some(1000),
                        isrc: None,
                        spotify_id: None,
                    })
                }
            }
        };
        let rcfg = ReadConfig {
            concurrency: 4,
            pace: Duration::ZERO,
            backoff: Duration::from_millis(1),
            rate_start: Duration::from_millis(1),
            rate_max: Duration::from_millis(3),
            max_limited: 12,
        };
        let last_read = Mutex::new(None);
        let read_send = |p: ImportProgress| {
            *last_read.lock().unwrap() = Some(p);
            Ok(())
        };
        let far = tokio::time::Instant::now() + Duration::from_secs(120);
        let read = read::read_tracks(&ids, fetch, rcfg, far, &read_send)
            .await
            .unwrap();
        assert_eq!(read.len(), n);
        assert_eq!(
            *last_read.lock().unwrap(),
            Some(ImportProgress::Reading { done: n, total: n })
        );
        let missing = read.iter().filter(|r| **r == ReadState::Missing).count();
        let search = Arc::new(Big {
            calls: 0.into(),
            limited: 0.into(),
        });
        let last_match = Mutex::new(None);
        let search2 = search.clone();
        let r = merge_pasted(&ids, read, |sources| {
            let last_match = &last_match;
            async move {
                let send = |p: ImportProgress| {
                    *last_match.lock().unwrap() = Some(p);
                    Ok(())
                };
                let cfg = MatchConfig {
                    concurrency: 4,
                    track_timeout: Duration::from_secs(60),
                    backoff: Duration::from_millis(1),
                    keep_partial: true,
                    either_order: false,
                };
                match_all(
                    search2,
                    sources,
                    cfg,
                    tokio::time::Instant::now() + Duration::from_secs(120),
                    &send,
                )
                .await
            }
        })
        .await
        .unwrap();
        assert!(search.limited.load(Ordering::SeqCst) > 500);
        // Every pasted track is in the result, in order, and the categories add up.
        assert_eq!(r.items.len(), n);
        assert_eq!(r.stopped, None);
        let (mut m, mut u, mut nf, mut gone, mut net) = (0, 0, 0, 0, 0);
        for it in &r.items {
            match &it.outcome {
                MatchOutcome::Matched { .. } => m += 1,
                MatchOutcome::Uncertain { .. } => u += 1,
                MatchOutcome::NotFound => nf += 1,
                MatchOutcome::Failed {
                    kind: FailKind::NotFound,
                    ..
                } => gone += 1,
                MatchOutcome::Failed { .. } => net += 1,
            }
        }
        assert_eq!(m + u + nf + gone + net, n);
        // Rate limits never become "not found" or failures.
        assert_eq!(net, 0, "rate-limited tracks must be retried");
        assert_eq!(gone, missing);
        let readable_multiples_of_50 = (0..n)
            .filter(|k| k.is_multiple_of(50) && !(*k != 0 && k.is_multiple_of(97)))
            .count();
        assert_eq!(nf, readable_multiples_of_50);
        assert_eq!(m, n - gone - nf);
        assert_eq!(u, 0);
        for (i, it) in r.items.iter().enumerate() {
            if let MatchOutcome::Matched { track, .. } = &it.outcome {
                assert_eq!(track.id, format!("yt{i}"));
            }
        }
        // Progress ends at the full count of matched-stage tracks ("3900 / 3900").
        let total = n - gone;
        assert!(matches!(
            *last_match.lock().unwrap(),
            Some(ImportProgress::Track { done, total: t, .. }) if done == total && t == total
        ));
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
            keep_partial: false,
            either_order: false,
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
        items[0].outcome = MatchOutcome::Failed {
            reason: "x".into(),
            kind: FailKind::Network,
        };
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

    // --- file lists: swapped order and resume ---

    /// Search by keywords like a real engine: a catalog song is returned when its title
    /// appears in the query, in any word order. Counts searches per title.
    struct Catalog {
        songs: Vec<Track>,
        calls: Mutex<std::collections::HashMap<String, usize>>,
        fail_once: Mutex<Vec<String>>,
    }

    impl Catalog {
        fn new(n: usize) -> Arc<Catalog> {
            Arc::new(Catalog {
                songs: (0..n)
                    .map(|i| {
                        t(
                            &format!("id{i}"),
                            &format!("Titel{i}z"),
                            &format!("Kunst{i}z"),
                            200,
                        )
                    })
                    .collect(),
                calls: Mutex::new(Default::default()),
                fail_once: Mutex::new(vec![]),
            })
        }
        fn count(&self, title: &str) -> usize {
            self.calls.lock().unwrap().get(title).copied().unwrap_or(0)
        }
    }

    impl TrackSearch for Catalog {
        async fn songs(&self, q: &str) -> ProviderResult<Vec<Track>> {
            let hits: Vec<Track> = self
                .songs
                .iter()
                .filter(|s| q.to_lowercase().contains(&s.title.to_lowercase()))
                .cloned()
                .collect();
            for h in &hits {
                *self
                    .calls
                    .lock()
                    .unwrap()
                    .entry(h.title.clone())
                    .or_default() += 1;
                let mut f = self.fail_once.lock().unwrap();
                if let Some(p) = f.iter().position(|x| *x == h.title) {
                    f.remove(p);
                    return Err(ProviderError::new(ErrorKind::Network, "x"));
                }
            }
            Ok(hits)
        }
        async fn videos(&self, _q: &str) -> ProviderResult<Vec<Track>> {
            Ok(vec![])
        }
    }

    fn catalog_source(i: usize) -> SourceTrack {
        SourceTrack {
            title: format!("Titel{i}z"),
            artists: vec![format!("Kunst{i}z")],
            album: None,
            duration_ms: Some(200_000),
            isrc: None,
            spotify_id: None,
        }
    }

    fn swapped_source(i: usize) -> SourceTrack {
        SourceTrack {
            title: format!("Kunst{i}z"),
            artists: vec![format!("Titel{i}z")],
            ..catalog_source(i)
        }
    }

    #[test]
    fn free_text_lines_in_the_wrong_order_match_only_with_either_order() {
        let rt = mt_rt();
        for either in [false, true] {
            let cat = Catalog::new(3);
            let cfg = MatchConfig {
                either_order: either,
                ..cfg(Duration::from_secs(5))
            };
            let sources = vec![catalog_source(0), swapped_source(1), swapped_source(2)];
            let send = |_p: ImportProgress| Ok(());
            let m = rt
                .block_on(match_all(cat.clone(), sources, cfg, far(), &send))
                .unwrap();
            let matched: Vec<bool> = m
                .items
                .iter()
                .map(|i| matches!(i.outcome, MatchOutcome::Matched { .. }))
                .collect();
            if either {
                assert_eq!(matched, [true, true, true]);
            } else {
                assert_eq!(matched, [true, false, false]);
            }
            // The right order is never searched twice (no swapped retry after a match).
            assert_eq!(cat.count("Titel0z"), 1);
        }
    }

    #[test]
    fn interrupted_import_resumes_without_searching_finished_songs_again() {
        use crate::draft::Draft;
        let rt = mt_rt();
        let cat = Catalog::new(12);
        // Titel3z fails (network, also on its retry); the run is cut after eight songs.
        // Failing twice defeats the one retry inside the run.
        cat.fail_once
            .lock()
            .unwrap()
            .extend(["Titel3z".into(), "Titel3z".into()]);
        let all: Vec<SourceTrack> = (0..12).map(catalog_source).collect();
        let mut draft = Draft::new(SourceKind::M3u, "Liste".into(), all);
        let key = draft.key();
        let draft = Arc::new(Mutex::new(std::mem::replace(
            &mut draft,
            Draft::new(SourceKind::M3u, String::new(), vec![]),
        )));
        let sink: OutcomeSink = {
            let d = draft.clone();
            Arc::new(move |i, o| d.lock().unwrap().record(i, o.clone()))
        };
        let first: Vec<SourceTrack> = draft.lock().unwrap().sources[..8].to_vec();
        let send = |_p: ImportProgress| Ok(());
        rt.block_on(match_all_sink(
            cat.clone(),
            first,
            cfg(Duration::from_secs(5)),
            far(),
            &send,
            Some(&sink),
        ))
        .unwrap();
        // "Restart": only the saved JSON survives.
        let json = draft.lock().unwrap().encode().unwrap();
        let mut resumed = Draft::decode(&json).unwrap();
        assert_eq!(resumed.key(), key);
        assert_eq!(
            resumed.pending(),
            [3, 8, 9, 10, 11],
            "failed + never started"
        );
        let pending = resumed.pending();
        let sources = resumed.pending_sources();
        let m = rt
            .block_on(match_all(
                cat.clone(),
                sources,
                cfg(Duration::from_secs(5)),
                far(),
                &send,
            ))
            .unwrap();
        let items = m.items;
        resumed.apply_batch(&pending, items.clone());
        let after = resumed.clone();
        resumed.apply_batch(&pending, items);
        assert_eq!(resumed, after, "applying a batch twice changes nothing");
        assert!(resumed.pending().is_empty());
        let result = resumed.to_result(None);
        assert_eq!(result.items.len(), 12);
        assert!(
            result
                .items
                .iter()
                .all(|i| matches!(i.outcome, MatchOutcome::Matched { .. }))
        );
        // Every finished song was searched once; the failed one twice in the first run
        // (search + retry) and once more on resume.
        for i in 0..12 {
            let n = cat.count(&format!("Titel{i}z"));
            assert_eq!(n, if i == 3 { 3 } else { 1 }, "Titel{i}z");
        }
    }
}
