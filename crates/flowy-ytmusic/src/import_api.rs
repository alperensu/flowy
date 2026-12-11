//! Additive helpers for playlist import: complete playlist paging and single-filter
//! searches. Kept apart from `metadata.rs` so the provider trait code stays untouched.

use std::future::Future;
use std::time::{Duration, Instant};

use flowy_plugin_api::{ErrorKind, Playlist, ProviderError, ProviderResult, Track, with_timeout};

use crate::mapping::{map_error, map_music_playlist, map_track};
use crate::{YtMusic, normalize_query};

const PAGE_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound for paging one playlist.
pub const PLAYLIST_DEADLINE: Duration = Duration::from_secs(120);

/// A playlist fetched with continuation; `complete` is false when paging stopped early
/// (item limit reached or a continuation page failed).
#[derive(Debug, Clone)]
pub struct FullPlaylist {
    pub playlist: Playlist,
    pub complete: bool,
}

impl YtMusic {
    async fn run_page<T>(
        &self,
        f: impl Future<Output = Result<T, rustypipe::error::Error>>,
    ) -> ProviderResult<T> {
        with_timeout(PAGE_TIMEOUT, async {
            let r = self
                .guard(async { f.await.map_err(|e| map_error(&e)) })
                .await;
            self.remember_visitor().await;
            r
        })
        .await
    }

    /// Fetches a playlist following continuations until it is exhausted or `max_items`
    /// tracks are loaded. Each page has its own timeout; paging also stops (result marked
    /// incomplete) after `max_items / 100 + 5` pages, on a page that adds no items or
    /// repeats its continuation token, on a failing page, or after [`PLAYLIST_DEADLINE`].
    /// Earlier pages are always kept.
    pub async fn playlist_full(&self, id: &str, max_items: usize) -> ProviderResult<FullPlaylist> {
        if id.trim().is_empty() {
            return Err(ProviderError::new(
                ErrorKind::NotFound,
                "çalma listesi kimliği boş",
            ));
        }
        let started = Instant::now();
        let q = self.query();
        let mut p = self.run_page(q.music_playlist(id)).await?;
        let max_pages = max_items.div_ceil(100) + 5;
        let mut pages = 1;
        let mut complete = true;
        while !p.tracks.is_exhausted() {
            if p.tracks.items.len() >= max_items
                || pages >= max_pages
                || started.elapsed() >= PLAYLIST_DEADLINE
            {
                complete = false;
                break;
            }
            let before = p.tracks.items.len();
            let token = p.tracks.ctoken.clone();
            match self.run_page(p.tracks.extend(&q)).await {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => {
                    complete = false;
                    break;
                }
            }
            pages += 1;
            if p.tracks.items.len() == before
                || (p.tracks.ctoken.is_some() && p.tracks.ctoken == token)
            {
                complete = p.tracks.is_exhausted();
                break;
            }
        }
        p.tracks.items.truncate(max_items);
        let playlist = map_music_playlist(&p, &p.tracks.items);
        Ok(FullPlaylist { playlist, complete })
    }

    /// One "songs" filtered search request (first page only).
    pub async fn search_songs(&self, q: &str) -> ProviderResult<Vec<Track>> {
        let Some(q) = normalize_query(q) else {
            return Ok(vec![]);
        };
        let r = self.run_page(self.query().music_search_tracks(&q)).await?;
        Ok(r.items.items.iter().map(map_track).collect())
    }

    /// One "videos" filtered search request (first page only).
    pub async fn search_videos(&self, q: &str) -> ProviderResult<Vec<Track>> {
        let Some(q) = normalize_query(q) else {
            return Ok(vec![]);
        };
        let r = self.run_page(self.query().music_search_videos(&q)).await?;
        Ok(r.items.items.iter().map(map_track).collect())
    }
}
