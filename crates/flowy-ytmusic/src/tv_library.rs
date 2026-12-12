//! Read-only InnerTube browse with the existing YouTube TV OAuth session.

mod parser;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::Duration;

use flowy_plugin_api::{
    ErrorKind, Playlist, PlaylistSummary, ProviderError, ProviderResult, with_timeout,
};
use reqwest::{Client, StatusCode, header, redirect};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};

use crate::auth::login_err;
use crate::import_api::{PAGE_RATE_RETRIES, rate_wait};
use crate::{FullPlaylist, PLAYLIST_DEADLINE, PROVIDER_ID, YtMusic};

const BROWSE_URL: &str = "https://www.youtube.com/youtubei/v1/browse?prettyPrint=false";
// TVHTML5 version used by yt-dlp. Override with FLOWY_YT_TV_CLIENT_VERSION as needed.
const TV_CLIENT_VERSION: &str = "7.20260707.07.00";
const TV_USER_AGENT: &str = "Mozilla/5.0 (SMART-TV; Linux; Tizen 5.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/5.0 NativeTVAds Safari/538.1";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ITEMS: usize = 5_000;
const MAX_PAGES: usize = 250;
const MAX_LIBRARY_PAGES: usize = 50;
const LIBRARY_DEADLINE: Duration = Duration::from_secs(60);
const MAX_EMPTY_LIBRARY_PAGES: usize = 3;
/// Turkish reasons for a partial library, shown to the user as is.
const LIBRARY_LIMIT_MESSAGE: &str =
    "YouTube kitaplığı sınıra ulaştığı için yalnızca bir kısmı gösteriliyor.";
const LIBRARY_ERROR_MESSAGE: &str =
    "YouTube kitaplığı okunurken bir hata oluştu; yalnızca alınabilen kısmı gösteriliyor.";

enum Page {
    Browse(String),
    Continuation(String),
}

struct TvBrowse<'a> {
    yt: &'a YtMusic,
    http: Client,
    context: Value,
    auth_gen: u64,
    #[cfg(debug_assertions)]
    shapes: Option<std::sync::Mutex<std::collections::BTreeSet<&'static str>>>,
}

impl<'a> TvBrowse<'a> {
    fn new(yt: &'a YtMusic) -> ProviderResult<Self> {
        let client_version = if cfg!(debug_assertions) {
            std::env::var("FLOWY_YT_TV_CLIENT_VERSION").ok()
        } else {
            None
        };
        let client_version = client_version
            .as_deref()
            .filter(|s| {
                !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            })
            .unwrap_or(TV_CLIENT_VERSION);
        let http = Client::builder()
            .https_only(true)
            .redirect(redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .user_agent(TV_USER_AGENT)
            .build()
            .map_err(|_| ProviderError::new(ErrorKind::Internal, "YouTube TV başlatılamadı"))?;
        Ok(Self {
            yt,
            http,
            context: json!({"client": {
                "clientName": "TVHTML5",
                "clientVersion": client_version,
                "clientScreen": "WATCH",
                "platform": "TV",
                "deviceModel": "SmartTV",
                "hl": yt.language().to_string(),
                "gl": yt.country().to_string(),
            }}),
            auth_gen: yt.auth_gen.load(Ordering::SeqCst),
            #[cfg(debug_assertions)]
            shapes: None,
        })
    }

    fn check_session(&self) -> ProviderResult<()> {
        if self.yt.auth_gen.load(Ordering::SeqCst) == self.auth_gen {
            Ok(())
        } else {
            Err(auth_error())
        }
    }

    async fn request(&self, page: Page) -> ProviderResult<Value> {
        with_timeout(REQUEST_TIMEOUT, async {
            let access_token = {
                let _auth = self.yt.auth_lock.lock().await;
                self.check_session()?;
                self.yt
                    .rp_handle()
                    .user_auth_access_token()
                    .await
                    .map_err(|e| login_err(&e))?
            };
            self.check_session()?;
            let body = match page {
                Page::Browse(id) => json!({"context": self.context, "browseId": id}),
                Page::Continuation(token) => {
                    json!({"context": self.context, "continuation": token})
                }
            };
            let mut response = self
                .http
                .post(BROWSE_URL)
                .header(header::ORIGIN, "https://www.youtube.com")
                .header(header::REFERER, "https://www.youtube.com/tv")
                .bearer_auth(access_token)
                .json(&body)
                .send()
                .await
                .map_err(http_error)?;
            self.check_session()?;
            match response.status() {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(auth_error()),
                StatusCode::TOO_MANY_REQUESTS => {
                    let after = response
                        .headers()
                        .get(header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .map(Duration::from_secs);
                    return Err(
                        ProviderError::new(ErrorKind::RateLimited, "çok fazla istek")
                            .with_retry_after(after),
                    );
                }
                StatusCode::NOT_FOUND => return Err(empty_error()),
                status if !status.is_success() => {
                    return Err(ProviderError::new(
                        ErrorKind::Network,
                        "YouTube TV yanıt veremedi",
                    ));
                }
                _ => {}
            }
            if response
                .content_length()
                .is_some_and(|n| n > MAX_RESPONSE_BYTES as u64)
            {
                return Err(response_size_error());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(http_error)? {
                if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
                    return Err(response_size_error());
                }
                bytes.extend_from_slice(&chunk);
            }
            self.check_session()?;
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|_| ProviderError::new(ErrorKind::Other, "YouTube TV yanıtı okunamadı"))?;
            #[cfg(debug_assertions)]
            if let Some(shapes) = &self.shapes {
                parser::collect_shapes(
                    &value,
                    &mut shapes.lock().unwrap_or_else(|e| e.into_inner()),
                );
            }
            match value.pointer("/error/code").and_then(Value::as_u64) {
                Some(401 | 403) => Err(auth_error()),
                Some(429) => Err(ProviderError::new(
                    ErrorKind::RateLimited,
                    "çok fazla istek",
                )),
                Some(_) => Err(empty_error()),
                None => Ok(value),
            }
        })
        .await
    }

    async fn library(&self) -> ProviderResult<Vec<PlaylistSummary>> {
        self.library_with_status()
            .await
            .map(|(playlists, _)| playlists)
    }

    async fn library_with_status(
        &self,
    ) -> ProviderResult<(Vec<PlaylistSummary>, Option<&'static str>)> {
        let deadline = Instant::now() + LIBRARY_DEADLINE;
        let first = self.request(Page::Browse("FEmy_youtube".into())).await?;
        let result = collect_library(&first, deadline, |token| {
            self.request(Page::Continuation(token))
        })
        .await;
        self.check_session()?;
        result
    }

    async fn playlist(
        &self,
        id: &str,
        max_items: usize,
        progress: &mut impl FnMut(usize),
    ) -> ProviderResult<FullPlaylist> {
        if !parser::valid_playlist_id(id) {
            return Err(ProviderError::new(
                ErrorKind::NotFound,
                "geçersiz çalma listesi kimliği",
            ));
        }
        let deadline = Instant::now() + PLAYLIST_DEADLINE;
        let browse_id = format!("VL{id}");
        let first = self.request(Page::Browse(browse_id)).await?;
        let result = collect_playlist(
            &first,
            id,
            max_items,
            deadline,
            |token| self.request(Page::Continuation(token)),
            progress,
        )
        .await;
        self.check_session()?;
        result
    }
}

fn auth_error() -> ProviderError {
    ProviderError::new(ErrorKind::Auth, "YouTube TV oturumu doğrulanamadı")
}

fn empty_error() -> ProviderError {
    ProviderError::new(
        ErrorKind::NotFound,
        "YouTube TV aktarılabilecek içerik döndürmedi",
    )
}

/// A 200 response without usable content: a sign-in alert means the session was
/// not accepted, anything else is unsupported or missing.
fn unusable_response(value: &Value) -> ProviderError {
    if parser::sign_in_alert(value) {
        auth_error()
    } else {
        empty_error()
    }
}

fn response_size_error() -> ProviderError {
    ProviderError::new(ErrorKind::Other, "YouTube TV yanıtı çok büyük")
}

fn http_error(error: reqwest::Error) -> ProviderError {
    let kind = if error.is_timeout() {
        ErrorKind::Timeout
    } else {
        ErrorKind::Network
    };
    ProviderError::new(kind, "YouTube TV bağlantısı kurulamadı")
}

async fn collect_library<F>(
    first: &Value,
    deadline: Instant,
    mut fetch: impl FnMut(String) -> F,
) -> ProviderResult<(Vec<PlaylistSummary>, Option<&'static str>)>
where
    F: std::future::Future<Output = ProviderResult<Value>>,
{
    let mut playlists = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut seen_tokens = HashSet::new();
    let mut truncated = None;
    let mut empty_pages = 0;
    let mut current = first.clone();
    for page_number in 0..MAX_LIBRARY_PAGES {
        let mut page = parser::library_page(&current);
        let before = playlists.len();
        for playlist in page.playlists.drain(..) {
            if seen_ids.insert(playlist.id.clone()) {
                if playlists.len() == MAX_ITEMS {
                    truncated = Some(LIBRARY_LIMIT_MESSAGE);
                    break;
                }
                playlists.push(playlist);
            }
        }
        if truncated.is_some() {
            break;
        }
        let Some(token) = page.continuation else {
            break;
        };
        empty_pages = if playlists.len() == before {
            empty_pages + 1
        } else {
            0
        };
        if !seen_tokens.insert(token.clone())
            || empty_pages >= MAX_EMPTY_LIBRARY_PAGES
            || page_number + 1 == MAX_LIBRARY_PAGES
            || playlists.len() == MAX_ITEMS
        {
            truncated = Some(LIBRARY_LIMIT_MESSAGE);
            break;
        }
        current = match timeout_at(deadline, fetch(token)).await {
            Ok(Ok(value)) => value,
            Ok(Err(e)) if e.kind == ErrorKind::Auth => return Err(e),
            Ok(Err(e)) if playlists.is_empty() => return Err(e),
            Err(_) if playlists.is_empty() => {
                return Err(ProviderError::new(
                    ErrorKind::Timeout,
                    "YouTube TV zaman aşımına uğradı",
                ));
            }
            // The total time limit is a limit, not an error.
            Err(_) => {
                truncated = Some(LIBRARY_LIMIT_MESSAGE);
                break;
            }
            Ok(Err(_)) => {
                truncated = Some(LIBRARY_ERROR_MESSAGE);
                break;
            }
        };
    }
    if playlists.is_empty() {
        Err(unusable_response(first))
    } else {
        Ok((playlists, truncated))
    }
}

async fn collect_playlist<F>(
    first: &Value,
    id: &str,
    max_items: usize,
    deadline: Instant,
    mut fetch: impl FnMut(String) -> F,
    progress: &mut impl FnMut(usize),
) -> ProviderResult<FullPlaylist>
where
    F: std::future::Future<Output = ProviderResult<Value>>,
{
    let limit = max_items.min(MAX_ITEMS);
    let mut page = parser::tracks(first, id, limit);
    let mut tracks = std::mem::take(&mut page.items);
    let first_empty = page.empty_confirmed || (limit == 0 && page.recognized);
    let mut complete = !page.truncated;
    let mut seen = HashSet::new();
    if !tracks.is_empty() {
        progress(tracks.len());
    }
    while let Some(token) = page.continuation.take() {
        if tracks.len() >= limit || seen.len() >= MAX_PAGES - 1 || !seen.insert(token.clone()) {
            complete = false;
            break;
        }
        let mut limited = 0u32;
        let value = loop {
            match timeout_at(deadline, fetch(token.clone())).await {
                Ok(Ok(value)) => break Some(value),
                Ok(Err(e)) if e.kind == ErrorKind::Auth => return Err(e),
                Ok(Err(e)) if e.kind == ErrorKind::RateLimited && limited < PAGE_RATE_RETRIES => {
                    // 429 mid-list: wait it out (Retry-After when given) and retry the page.
                    limited += 1;
                    let wait = rate_wait(limited, e.retry_after);
                    if Instant::now() + wait >= deadline {
                        break None;
                    }
                    tokio::time::sleep(wait).await;
                }
                _ => break None,
            }
        };
        let Some(value) = value else {
            complete = false;
            break;
        };
        page = parser::tracks(&value, id, limit - tracks.len());
        if !page.recognized {
            complete = false;
            break;
        }
        complete &= !page.truncated;
        if !page.items.is_empty() {
            tracks.append(&mut page.items);
            progress(tracks.len());
        }
    }
    // Only an explicitly empty container is an empty list; anything unparsed is unsupported.
    if tracks.is_empty() && !first_empty {
        return Err(unusable_response(first));
    }
    let mut summary = parser::playlist_header(first, id).unwrap_or_else(|| PlaylistSummary {
        id: id.to_string(),
        provider: PROVIDER_ID.to_string(),
        title: match id {
            "LL" => "Beğenilen videolar",
            "LM" => "Beğenilen şarkılar",
            _ => "YouTube listesi",
        }
        .to_string(),
        owner: None,
        thumbnails: Vec::new(),
        track_count: None,
    });
    if complete && summary.track_count.is_none() {
        summary.track_count = u32::try_from(tracks.len()).ok();
    }
    Ok(FullPlaylist {
        playlist: Playlist { summary, tracks },
        complete,
        liked_videos_fallback: false,
    })
}

impl YtMusic {
    pub(crate) async fn tv_library_playlists(&self) -> ProviderResult<Vec<PlaylistSummary>> {
        self.guard(async { TvBrowse::new(self)?.library().await })
            .await
    }

    pub async fn tv_account_library_playlists(
        &self,
    ) -> ProviderResult<(Vec<PlaylistSummary>, Option<&'static str>)> {
        self.guard(async { TvBrowse::new(self)?.library_with_status().await })
            .await
    }

    pub(crate) async fn tv_account_playlist(
        &self,
        id: &str,
        max_items: usize,
        mut progress: impl FnMut(usize),
    ) -> ProviderResult<FullPlaylist> {
        self.guard(async {
            let tv = TvBrowse::new(self)?;
            let result = tv.playlist(id, max_items, &mut progress).await;
            if id == "LM" && result.as_ref().is_err_and(liked_fallback_error) {
                tv.check_session()?;
                let mut videos = tv.playlist("LL", max_items, &mut progress).await?;
                videos.liked_videos_fallback = true;
                Ok(videos)
            } else {
                result
            }
        })
        .await
    }

    /// Prints only counts, known JSON shape names and typed errors from TV browse.
    #[cfg(debug_assertions)]
    pub async fn probe_tv_library(&self) -> ProviderResult<()> {
        let mut tv = TvBrowse::new(self)?;
        tv.shapes = Some(Default::default());
        let lists = self.guard(tv.library()).await;
        tv.print_probe(
            "playlists",
            lists.as_ref().map(Vec::len).map_err(|e| e.kind),
        );
        if let Ok(lists) = &lists
            && let Some(first) = lists.first()
        {
            tv.probe_playlist("first_playlist_items", &first.id).await;
        } else {
            tv.print_probe("first_playlist_items", Err(ErrorKind::NotFound));
        }
        tv.probe_playlist("LL", "LL").await;
        tv.probe_playlist("LM", "LM").await;
        Ok(())
    }
}

fn liked_fallback_error(error: &ProviderError) -> bool {
    matches!(error.kind, ErrorKind::NotFound | ErrorKind::Unavailable)
}

#[cfg(debug_assertions)]
impl TvBrowse<'_> {
    async fn probe_playlist(&self, label: &str, id: &str) {
        let result = self
            .yt
            .guard(self.playlist(id, MAX_ITEMS, &mut |_| {}))
            .await;
        self.print_probe(
            label,
            result.map(|p| p.playlist.tracks.len()).map_err(|e| e.kind),
        );
    }

    fn print_probe(&self, label: &str, result: Result<usize, ErrorKind>) {
        let shapes = self
            .shapes
            .as_ref()
            .map(|shapes| {
                std::mem::take(&mut *shapes.lock().unwrap_or_else(|e| e.into_inner()))
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        match result {
            Ok(count) => eprintln!("{label} count={count} shapes=[{shapes}]"),
            Err(kind) => eprintln!("{label} error={kind:?} shapes=[{shapes}]"),
        }
    }
}
