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
mod types;

use std::sync::Arc;
use std::time::Duration;

use flowy_plugin_api::{ProviderResult, Track};
use flowy_ytmusic::YtMusic;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};

pub use error::ImportError;
pub use link::{ImportLink, parse_link};
pub use types::{
    ImportItem, ImportProgress, ImportResult, ImportSource, MatchOutcome, SourceKind, SourceTrack,
};

use matching::{UNCERTAIN_MIN, is_confident, query_for, score};
use spotify::SpotifyKind;

/// Parallel searches while matching.
pub const MATCH_CONCURRENCY: usize = 4;
/// Upper bound for one track (two searches with their own 10 s timeouts).
pub const TRACK_TIMEOUT: Duration = Duration::from_secs(25);
/// Safety cap for YouTube playlists.
pub const YOUTUBE_MAX_ITEMS: usize = 5000;
const MAX_ALTERNATIVES: usize = 3;

/// Search backend used for matching (YouTube Music in production, a fake in tests).
pub(crate) trait TrackSearch {
    async fn songs(&self, q: &str) -> ProviderResult<Vec<Track>>;
    async fn videos(&self, q: &str) -> ProviderResult<Vec<Track>>;
}

impl TrackSearch for YtMusic {
    async fn songs(&self, q: &str) -> ProviderResult<Vec<Track>> {
        self.search_songs(q).await
    }
    async fn videos(&self, q: &str) -> ProviderResult<Vec<Track>> {
        self.search_videos(q).await
    }
}

/// Matches one source track: songs first, videos only if no confident song match.
/// Search failures count as "not found" for that track.
pub(crate) async fn match_track<S: TrackSearch>(search: &S, src: &SourceTrack) -> MatchOutcome {
    let q = query_for(src);
    let mut scored: Vec<(f32, bool, Track)> = vec![];
    let push = |scored: &mut Vec<(f32, bool, Track)>, tracks: Vec<Track>| {
        for t in tracks {
            if t.id.is_empty() || scored.iter().any(|(_, _, x)| x.id == t.id) {
                continue;
            }
            let s = score(src, &t);
            scored.push((s.total, is_confident(&s), t));
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    };
    push(&mut scored, search.songs(&q).await.unwrap_or_default());
    if !scored.first().is_some_and(|(_, ok, _)| *ok) {
        push(&mut scored, search.videos(&q).await.unwrap_or_default());
        // Prefer a confident candidate even if a non-confident one scored higher.
        if let Some(i) = scored.iter().position(|(_, ok, _)| *ok) {
            let c = scored.remove(i);
            scored.insert(0, c);
        }
    }
    let mut it = scored.into_iter();
    match it.next() {
        Some((total, true, track)) => MatchOutcome::Matched {
            track,
            confidence: total,
        },
        Some((total, false, best)) if total >= UNCERTAIN_MIN => MatchOutcome::Uncertain {
            best,
            confidence: total,
            alternatives: it
                .filter(|(s, _, _)| *s >= UNCERTAIN_MIN * 0.7)
                .take(MAX_ALTERNATIVES)
                .map(|(_, _, t)| t)
                .collect(),
        },
        _ => MatchOutcome::NotFound,
    }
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

fn source_from_track(t: &Track) -> SourceTrack {
    SourceTrack {
        title: t.title.clone(),
        artists: t.artists.iter().map(|a| a.name.clone()).collect(),
        album: t.album.as_ref().map(|a| a.name.clone()),
        duration_ms: t.duration_ms,
        isrc: None,
    }
}

/// Imports playlists from pasted links. Cheap to clone.
#[derive(Clone)]
pub struct Importer {
    yt: Arc<YtMusic>,
    http: reqwest::Client,
}

impl Importer {
    /// `http` should come from [`http::default_client`] (or be equally restricted:
    /// no cookie store, redirects limited to the allowlist). Each request additionally
    /// enforces https, the host allowlist, a 10 s timeout and a 5 MiB body cap.
    pub fn new(yt: Arc<YtMusic>, http: reqwest::Client) -> Self {
        Self { yt, http }
    }

    async fn fetch(&self, link: &ImportLink, youtube_limit: usize) -> Result<Fetched, ImportError> {
        match link {
            ImportLink::SpotifyPlaylist(id) | ImportLink::SpotifyAlbum(id) => {
                let (kind, skind) = match link {
                    ImportLink::SpotifyAlbum(_) => (SourceKind::SpotifyAlbum, SpotifyKind::Album),
                    _ => (SourceKind::SpotifyPlaylist, SpotifyKind::Playlist),
                };
                let list = spotify::fetch_list(&self.http, skind, id).await?;
                let n = list.tracks.len();
                let page_total =
                    if skind == SpotifyKind::Playlist && n >= spotify::EMBED_TRACK_LIMIT {
                        spotify::fetch_playlist_total(&self.http, id).await
                    } else {
                        None
                    };
                let (total, truncated) = if n < spotify::EMBED_TRACK_LIMIT {
                    (u32::try_from(n).ok(), false)
                } else {
                    spotify::truncation(n, page_total)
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
                Ok(Fetched {
                    kind: SourceKind::YouTubePlaylist,
                    title: p.summary.title,
                    owner: p.summary.owner,
                    total: p.summary.track_count.or(if full.complete {
                        u32::try_from(n).ok()
                    } else {
                        None
                    }),
                    truncated: !full.complete,
                    items: FetchedItems::Direct(p.tracks),
                })
            }
        }
    }

    /// Reads title, owner and track count without matching anything.
    pub async fn inspect(&self, url: &str) -> Result<ImportSource, ImportError> {
        let link = parse_link(url)?;
        // One page is enough for YouTube metadata.
        let f = self.fetch(&link, 1).await?;
        Ok(ImportSource {
            kind: f.kind,
            title: f.title,
            owner: f.owner,
            track_count: f.total,
        })
    }

    /// Starts an import on the current Tokio runtime. Progress arrives on the receiver;
    /// the handle yields the result. Cancel with `JoinHandle::abort()` or by dropping the
    /// receiver (in-flight searches are aborted with it). Must be called inside a Tokio
    /// runtime.
    pub fn import(
        &self,
        url: &str,
    ) -> (
        mpsc::UnboundedReceiver<ImportProgress>,
        JoinHandle<Result<ImportResult, ImportError>>,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = self.clone();
        let link = parse_link(url);
        let handle = tokio::spawn(async move { this.run_import(link?, tx).await });
        (rx, handle)
    }

    async fn run_import(
        &self,
        link: ImportLink,
        tx: mpsc::UnboundedSender<ImportProgress>,
    ) -> Result<ImportResult, ImportError> {
        let send = |p: ImportProgress| tx.send(p).map_err(|_| ImportError::Cancelled);
        send(ImportProgress::Fetching)?;
        let f = self.fetch(&link, YOUTUBE_MAX_ITEMS).await?;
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
                self.match_all(sources, &send).await?
            }
        };
        Ok(ImportResult {
            title: f.title,
            kind: f.kind,
            items,
            truncated: f.truncated,
            source_total: f.total,
        })
    }

    async fn match_all(
        &self,
        sources: Vec<SourceTrack>,
        send: &impl Fn(ImportProgress) -> Result<(), ImportError>,
    ) -> Result<Vec<ImportItem>, ImportError> {
        let total = sources.len();
        let mut outcomes: Vec<Option<MatchOutcome>> = vec![None; total];
        // Dropping the set (on cancel/abort/error) aborts in-flight searches.
        let mut set = JoinSet::new();
        let mut next = 0;
        let mut done = 0;
        let spawn = |set: &mut JoinSet<(usize, MatchOutcome)>, i: usize| {
            let yt = self.yt.clone();
            let src = sources[i].clone();
            set.spawn(async move {
                let out = tokio::time::timeout(TRACK_TIMEOUT, match_track(&*yt, &src))
                    .await
                    .unwrap_or(MatchOutcome::NotFound);
                (i, out)
            });
        };
        while next < total.min(MATCH_CONCURRENCY) {
            spawn(&mut set, next);
            next += 1;
        }
        while let Some(joined) = set.join_next().await {
            let (i, out) = joined.map_err(|_| ImportError::Cancelled)?;
            outcomes[i] = Some(out);
            done += 1;
            send(ImportProgress::Track {
                index: i,
                done,
                total,
            })?;
            if next < total {
                spawn(&mut set, next);
                next += 1;
            }
        }
        Ok(sources
            .into_iter()
            .zip(outcomes)
            .map(|(source, o)| ImportItem {
                source,
                outcome: o.unwrap_or(MatchOutcome::NotFound),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::{ArtistRef, ErrorKind, ProviderError};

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
        }
    }

    struct Fake {
        songs: Vec<Track>,
        videos: ProviderResult<Vec<Track>>,
        video_calls: std::cell::Cell<u32>,
    }

    impl TrackSearch for Fake {
        async fn songs(&self, _q: &str) -> ProviderResult<Vec<Track>> {
            Ok(self.songs.clone())
        }
        async fn videos(&self, _q: &str) -> ProviderResult<Vec<Track>> {
            self.video_calls.set(self.video_calls.get() + 1);
            self.videos.clone()
        }
    }

    fn fake(songs: Vec<Track>, videos: ProviderResult<Vec<Track>>) -> Fake {
        Fake {
            songs,
            videos,
            video_calls: 0.into(),
        }
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
    }

    #[test]
    fn confident_song_skips_video_search() {
        let f = fake(
            vec![
                t("a", "Şımarık (Remix)", "Tarkan", 236),
                t("b", "Şımarık", "Tarkan", 236),
            ],
            Ok(vec![]),
        );
        let out = rt().block_on(match_track(&f, &src("Şımarık", "Tarkan", 237)));
        match out {
            MatchOutcome::Matched { track, confidence } => {
                assert_eq!(track.id, "b");
                assert!(confidence > 0.9);
            }
            o => panic!("{o:?}"),
        }
        assert_eq!(f.video_calls.get(), 0);
    }

    #[test]
    fn falls_back_to_videos() {
        let f = fake(
            vec![t("s", "Başka Şarkı", "Başkası", 100)],
            Ok(vec![t(
                "v",
                "Barış Manço - Gülpembe (Official Audio)",
                "Barış Manço",
                268,
            )]),
        );
        let out = rt().block_on(match_track(&f, &src("Gülpembe", "Barış Manço", 268)));
        assert!(
            matches!(&out, MatchOutcome::Matched { track, .. } if track.id == "v"),
            "{out:?}"
        );
        assert_eq!(f.video_calls.get(), 1);
    }

    #[test]
    fn uncertain_with_alternatives() {
        let f = fake(
            vec![
                t("a", "Dudu (Remix)", "Tarkan", 274),
                t("b", "Dudu - Live", "Tarkan", 290),
            ],
            Ok(vec![]),
        );
        let out = rt().block_on(match_track(&f, &src("Dudu", "Tarkan", 274)));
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
    fn nothing_found_or_errors() {
        let f = fake(vec![], Err(ProviderError::new(ErrorKind::Network, "x")));
        let out = rt().block_on(match_track(&f, &src("Gülpembe", "Barış Manço", 268)));
        assert_eq!(out, MatchOutcome::NotFound);
        let f = fake(
            vec![t("x", "Completely Different", "Nobody", 30)],
            Ok(vec![]),
        );
        let out = rt().block_on(match_track(&f, &src("Gülpembe", "Barış Manço", 268)));
        assert_eq!(out, MatchOutcome::NotFound);
    }

    #[test]
    fn summary_reports_truncation() {
        let r = ImportResult {
            title: "x".into(),
            kind: SourceKind::SpotifyPlaylist,
            items: vec![
                ImportItem {
                    source: src("a", "b", 1),
                    outcome: MatchOutcome::NotFound,
                };
                100
            ],
            truncated: true,
            source_total: Some(150),
        };
        assert_eq!(
            r.summary(),
            "ilk 100 şarkı aktarıldı (toplam 150); 0 eşleşti, 0 belirsiz, 100 bulunamadı"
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
