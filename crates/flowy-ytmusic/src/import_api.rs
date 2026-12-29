//! Additive helpers for playlist import: complete playlist paging and single-filter
//! searches. Kept apart from `metadata.rs` so the provider trait code stays untouched.

use std::future::Future;
use std::time::{Duration, Instant};

use flowy_plugin_api::{ErrorKind, Playlist, ProviderError, ProviderResult, Track, with_timeout};
use rustypipe::client::RustyPipeQuery;

use crate::auth::{library_err, no_library};
use crate::client::Session;
use crate::mapping::{map_error, map_music_playlist, map_track};
use crate::{YtMusic, normalize_query};

const PAGE_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound for paging one playlist.
pub const PLAYLIST_DEADLINE: Duration = Duration::from_secs(120);
/// Rate-limit (429) retries of one continuation page before paging gives up.
pub(crate) const PAGE_RATE_RETRIES: u32 = 4;
/// First wait after a 429 on a continuation page; it doubles with every retry.
const PAGE_RATE_BASE: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_secs(2)
};
/// Longest wait between two retries of a rate-limited page.
const PAGE_RATE_CAP: Duration = Duration::from_secs(30);

/// Wait before retry number `retry` (1-based) of a rate-limited page: doubling from
/// [`PAGE_RATE_BASE`], never shorter than the server's `Retry-After`, capped.
pub(crate) fn rate_wait(retry: u32, after: Option<Duration>) -> Duration {
    let own = PAGE_RATE_BASE
        .saturating_mul(2u32.saturating_pow(retry.saturating_sub(1)))
        .min(PAGE_RATE_CAP);
    own.max(after.unwrap_or_default()).min(PAGE_RATE_CAP * 2)
}

/// A playlist fetched with continuation; `complete` is false when paging stopped early
/// (item limit reached or a continuation page failed).
#[derive(Debug, Clone)]
pub struct FullPlaylist {
    pub playlist: Playlist,
    pub complete: bool,
    /// `LM` could not be read on a TV session and `LL` (all liked videos, not only music)
    /// was read instead: the tracks are not necessarily music.
    pub liked_videos_fallback: bool,
}

impl YtMusic {
    async fn run_page<T>(
        &self,
        f: impl Future<Output = Result<T, rustypipe::error::Error>>,
    ) -> ProviderResult<T> {
        self.run_mapped_page(None, f, map_error).await
    }

    /// `session`: hesaba bağlı bir sayfa; oturum arada bittiyse sayfa kabul edilmez.
    async fn run_mapped_page<T>(
        &self,
        session: Option<&Session>,
        f: impl Future<Output = Result<T, rustypipe::error::Error>>,
        map: fn(&rustypipe::error::Error) -> ProviderError,
    ) -> ProviderResult<T> {
        let page = with_timeout(PAGE_TIMEOUT, async {
            let r = self.guard(async { f.await.map_err(|e| map(&e)) }).await;
            self.remember_visitor().await;
            r
        })
        .await;
        if let Some(session) = session {
            session.check()?;
        }
        page
    }

    /// Fetches a playlist following continuations until it is exhausted or `max_items`
    /// tracks are loaded. Each page has its own timeout; paging also stops (result marked
    /// incomplete) after `max_items / 100 + 5` pages, on a page that adds no items or
    /// repeats its continuation token, on a failing page, or after [`PLAYLIST_DEADLINE`].
    /// Earlier pages are always kept.
    pub async fn playlist_full(&self, id: &str, max_items: usize) -> ProviderResult<FullPlaylist> {
        self.playlist_pages(self.query(), id, max_items, None, |_| {})
            .await
    }

    /// Fetches a library playlist including private lists. `LM` can fall back to `LL` on TV.
    /// Reports the number of fetched tracks after each page.
    pub async fn account_playlist_full(
        &self,
        id: &str,
        max_items: usize,
        progress: impl FnMut(usize),
    ) -> ProviderResult<FullPlaylist> {
        let session = self.session();
        let caps = session.caps();
        if !caps.library {
            return if caps.authenticated_playback {
                self.tv_account_playlist(&session, id, max_items, progress)
                    .await
            } else {
                Err(no_library())
            };
        }
        let query = session.rp.query().authenticated();
        session.settle(
            self.playlist_pages(query, id, max_items, Some(&session), progress)
                .await,
        )
    }

    async fn playlist_pages(
        &self,
        query: RustyPipeQuery,
        id: &str,
        max_items: usize,
        session: Option<&Session>,
        mut progress: impl FnMut(usize),
    ) -> ProviderResult<FullPlaylist> {
        if id.trim().is_empty() {
            return Err(ProviderError::new(
                ErrorKind::NotFound,
                "çalma listesi kimliği boş",
            ));
        }
        let account = session.is_some();
        let started = Instant::now();
        let q = query;
        let map = if account { library_err } else { map_error };
        let mut p = if account && id == "LM" {
            self.run_mapped_page(session, q.music_liked_tracks(), map)
                .await?
        } else {
            self.run_mapped_page(session, q.music_playlist(id), map)
                .await?
        };
        progress(p.tracks.items.len().min(max_items));
        let max_pages = max_items.div_ceil(100) + 5;
        let mut pages = 1;
        let mut complete = p.tracks.items.len() <= max_items;
        let mut limited = 0u32;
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
            match self
                .run_mapped_page(session, p.tracks.extend(&q), map)
                .await
            {
                Ok(true) => limited = 0,
                Ok(false) => break,
                Err(e) if e.kind == ErrorKind::RateLimited && limited < PAGE_RATE_RETRIES => {
                    // 429 mid-list: wait it out and ask for the same page again.
                    limited += 1;
                    let wait = rate_wait(limited, e.retry_after);
                    if started.elapsed() + wait >= PLAYLIST_DEADLINE {
                        complete = false;
                        break;
                    }
                    tokio::time::sleep(wait).await;
                    continue;
                }
                Err(e) => {
                    if account && e.kind == ErrorKind::Auth {
                        return Err(e);
                    }
                    complete = false;
                    break;
                }
            }
            pages += 1;
            progress(p.tracks.items.len().min(max_items));
            if p.tracks.items.len() == before
                || (p.tracks.ctoken.is_some() && p.tracks.ctoken == token)
            {
                complete = p.tracks.is_exhausted();
                break;
            }
        }
        complete &= p.tracks.items.len() <= max_items;
        p.tracks.items.truncate(max_items);
        let playlist = map_music_playlist(&p, &p.tracks.items);
        Ok(FullPlaylist {
            playlist,
            complete,
            liked_videos_fallback: false,
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    /// İlk, ara ve son sayfa aynı yoldan geçer: oturum sayfa yoldayken bittiyse kabul edilmez.
    #[tokio::test]
    async fn an_account_page_that_arrives_after_sign_out_is_dropped() {
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        let dir = tempfile::tempdir().unwrap();
        let entry = keyring::Entry::new("Flowy", "ytmusic").unwrap();
        entry
            .set_password(r#"{"auth_cookie":{"cookie":"SAPISID=x"}}"#)
            .unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), entry).unwrap();
        // Ziyaretçi verisi istenmesin (ağ yok).
        yt.set_visitor(Some("vd".into()));
        let session = yt.session();
        let page = yt.run_mapped_page(Some(&session), async { Ok(1) }, library_err);
        assert_eq!(page.await.unwrap(), 1);
        let late = async {
            yt.logout().await.unwrap();
            yt.set_visitor(Some("vd".into()));
            Ok(2)
        };
        let page = yt.run_mapped_page(Some(&session), late, library_err).await;
        assert_eq!(page.unwrap_err().message, "oturum değişti");
        // Herkese açık sayfa oturumdan bağımsızdır.
        assert_eq!(yt.run_page(async { Ok(3) }).await.unwrap(), 3);
    }
}
