//! YouTube profile transfer: reading liked tracks and playlists from the account and
//! merging them into Flowy's own library. The network side is behind [`ProfileSource`]
//! so tests run with a fake; the store side is [`apply`]. Nothing here logs or stores
//! cookies, tokens or account ids; only YouTube playlist ids and tracks are kept.

use std::future::Future;
use std::time::Duration;

use flowy_core::track_key;
use flowy_plugin_api::{ErrorKind, ProviderError, ProviderResult, Track};
use flowy_store::Store;
use flowy_ytmusic::{FullPlaylist, YtMusic};

use super::DISPLAY_MAX_CHARS;

/// Rate-limit retries of one request; the wait doubles from the base each time.
const RATE_RETRIES: u32 = 4;
/// Longest wait between two rate-limit retries.
const RATE_RETRY_CAP: Duration = Duration::from_secs(30);
/// Waits between two playlist fetches so a long transfer does not trip YouTube's limit.
pub(super) const LIST_PACE: Duration = Duration::from_millis(400);
/// First rate-limit wait.
pub(super) const RATE_BACKOFF: Duration = Duration::from_secs(2);

/// Progress callback: number of tracks fetched so far in the current list.
pub(super) type Progress = Box<dyn FnMut(usize) + Send>;

/// Where profile data comes from (YouTube in production, a fake in tests).
pub(super) trait ProfileSource: Send + Sync {
    /// Liked music, newest like first.
    fn liked(
        &self,
        progress: Progress,
    ) -> impl Future<Output = ProviderResult<FullPlaylist>> + Send;
    /// One library playlist by its YouTube id.
    fn list(
        &self,
        id: &str,
        progress: Progress,
    ) -> impl Future<Output = ProviderResult<FullPlaylist>> + Send;
}

impl ProfileSource for YtMusic {
    async fn liked(&self, progress: Progress) -> ProviderResult<FullPlaylist> {
        self.account_playlist_full("LM", flowy_import::YOUTUBE_MAX_ITEMS, progress)
            .await
    }

    async fn list(&self, id: &str, progress: Progress) -> ProviderResult<FullPlaylist> {
        self.account_playlist_full(id, flowy_import::YOUTUBE_MAX_ITEMS, progress)
            .await
    }
}

/// Runs `f`, waiting out rate limits (429) with doubling waits instead of failing.
pub(super) async fn with_backoff<T, F, Fut>(base: Duration, f: F) -> ProviderResult<T>
where
    F: Fn() -> Fut,
    Fut: Future<Output = ProviderResult<T>>,
{
    let mut limited = 0u32;
    loop {
        match f().await {
            Err(e) if e.kind == ErrorKind::RateLimited && limited < RATE_RETRIES => {
                limited += 1;
                tokio::time::sleep((base * 2u32.pow(limited - 1)).min(RATE_RETRY_CAP)).await;
            }
            r => return r,
        }
    }
}

/// A fetched list of tracks; `complete` is false when paging stopped early.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Fetched {
    pub tracks: Vec<Track>,
    pub complete: bool,
}

/// One playlist chosen for the transfer.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ListData {
    pub id: String,
    pub title: String,
    pub tracks: Vec<Track>,
    pub complete: bool,
}

/// Same track once, first occurrence wins, source order kept.
pub(super) fn dedupe(mut tracks: Vec<Track>) -> Vec<Track> {
    let mut seen = std::collections::HashSet::new();
    tracks.retain(|t| seen.insert(track_key(t)));
    tracks
}

pub(super) async fn fetch_liked<S: ProfileSource>(
    source: &S,
    base: Duration,
    progress: impl Fn(usize) + Clone + Send + 'static,
) -> ProviderResult<Fetched> {
    let full = with_backoff(base, || source.liked(Box::new(progress.clone()))).await?;
    Ok(Fetched {
        tracks: dedupe(full.playlist.tracks),
        complete: full.complete,
    })
}

/// Result of [`fetch_lists`].
#[derive(Debug, Default)]
pub(super) struct ListsFetch {
    pub lists: Vec<ListData>,
    /// Lists that could not be read (everything but a sign-in problem skips the list).
    pub failed: usize,
}

/// Fetches the chosen playlists one after another. `selected` holds `(youtube id, local
/// title)`. A sign-in error stops everything; any other error skips that list. `step`
/// reports `(index, total, tracks so far)`.
pub(super) async fn fetch_lists<S: ProfileSource>(
    source: &S,
    selected: &[(String, String)],
    pace: Duration,
    base: Duration,
    step: impl Fn(usize, usize, usize) + Clone + Send + 'static,
) -> Result<ListsFetch, ProviderError> {
    let mut out = ListsFetch::default();
    for (index, (id, title)) in selected.iter().enumerate() {
        if index > 0 {
            tokio::time::sleep(pace).await;
        }
        let total = selected.len();
        step(index, total, 0);
        let report = step.clone();
        let result = with_backoff(base, || {
            let report = report.clone();
            source.list(id, Box::new(move |n| report(index, total, n)))
        })
        .await;
        match result {
            Ok(full) => out.lists.push(ListData {
                id: id.clone(),
                title: title.clone(),
                tracks: dedupe(full.playlist.tracks),
                complete: full.complete,
            }),
            Err(e) if e.kind == ErrorKind::Auth => return Err(e),
            Err(_) => out.failed += 1,
        }
    }
    Ok(out)
}

/// What a transfer changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Summary {
    pub likes_added: usize,
    pub likes_existing: usize,
    pub lists_created: usize,
    pub lists_updated: usize,
    /// Lists that were already complete locally.
    pub lists_current: usize,
    /// Lists that could not be read or saved.
    pub lists_failed: usize,
    /// At least one list or the likes were only partly read.
    pub partial: bool,
}

impl Summary {
    pub(super) fn message(&self, likes: bool, lists: bool) -> String {
        let mut parts = Vec::new();
        if likes {
            parts.push(format!(
                "{} beğeni eklendi, {} zaten vardı",
                self.likes_added, self.likes_existing
            ));
        }
        if lists {
            let mut text = format!(
                "{} liste oluşturuldu, {} liste güncellendi",
                self.lists_created, self.lists_updated
            );
            if self.lists_current > 0 {
                text.push_str(&format!(", {} liste zaten günceldi", self.lists_current));
            }
            parts.push(text);
        }
        let mut message = parts.join("; ");
        if self.lists_failed > 0 {
            message.push_str(&format!(". {} liste aktarılamadı", self.lists_failed));
        }
        if self.partial {
            message.push_str(". Bazı listelerin yalnız alınabilen kısmı aktarıldı");
        }
        message.push('.');
        message
    }
}

/// Merges fetched data into the store. Safe to repeat: tracks and playlists that are
/// already there are skipped, and a playlist made from the same YouTube id is reused.
pub(super) fn apply(
    st: &Store,
    liked: Option<&Fetched>,
    lists: &ListsFetch,
) -> anyhow::Result<Summary> {
    let mut s = Summary {
        lists_failed: lists.failed,
        ..Summary::default()
    };
    if let Some(liked) = liked {
        let merged = st.merge_likes(&liked.tracks)?;
        s.likes_added = merged.added;
        s.likes_existing = merged.existing;
        s.partial |= !liked.complete;
    }
    for list in &lists.lists {
        s.partial |= !list.complete;
        match st.merge_yt_playlist(&list.id, &list.title, DISPLAY_MAX_CHARS, &list.tracks) {
            Ok(m) if m.created => s.lists_created += 1,
            Ok(m) if m.added > 0 => s.lists_updated += 1,
            Ok(_) => s.lists_current += 1,
            Err(_) => s.lists_failed += 1,
        }
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use flowy_plugin_api::Playlist;

    use super::*;

    fn track(id: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: format!("Şarkı {id}"),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
        }
    }

    fn full(ids: &[&str], complete: bool) -> FullPlaylist {
        FullPlaylist {
            playlist: Playlist {
                summary: flowy_plugin_api::PlaylistSummary {
                    provider: "ytmusic".into(),
                    id: "x".into(),
                    title: "x".into(),
                    owner: None,
                    thumbnails: vec![],
                    track_count: None,
                },
                tracks: ids.iter().map(|i| track(i)).collect(),
            },
            complete,
        }
    }

    /// Scripted YouTube: lists by id, a number of 429s before the first success, and ids
    /// that fail with a given error kind.
    #[derive(Default)]
    struct Fake {
        liked: Mutex<Vec<&'static str>>,
        lists: Mutex<HashMap<&'static str, Vec<&'static str>>>,
        rate_limits: AtomicUsize,
        broken: Mutex<HashMap<&'static str, ErrorKind>>,
        calls: AtomicUsize,
    }

    impl ProfileSource for Fake {
        async fn liked(&self, mut progress: Progress) -> ProviderResult<FullPlaylist> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.rate_limits.load(Ordering::SeqCst) > 0 {
                self.rate_limits.fetch_sub(1, Ordering::SeqCst);
                return Err(ProviderError::new(ErrorKind::RateLimited, "429"));
            }
            let ids = self.liked.lock().unwrap().clone();
            progress(ids.len());
            Ok(full(&ids, true))
        }

        async fn list(&self, id: &str, mut progress: Progress) -> ProviderResult<FullPlaylist> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(kind) = self.broken.lock().unwrap().get(id) {
                return Err(ProviderError::new(*kind, "bozuk"));
            }
            let ids = self
                .lists
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .unwrap_or_default();
            progress(ids.len());
            Ok(full(&ids, true))
        }
    }

    fn pick(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(i, t)| ((*i).to_owned(), (*t).to_owned()))
            .collect()
    }

    async fn run(st: &Store, fake: &Fake, selected: &[(String, String)]) -> Summary {
        let liked = fetch_liked(fake, Duration::ZERO, |_| {}).await.unwrap();
        let lists = fetch_lists(fake, selected, Duration::ZERO, Duration::ZERO, |_, _, _| {})
            .await
            .unwrap();
        apply(st, Some(&liked), &lists).unwrap()
    }

    #[tokio::test]
    async fn rate_limit_is_waited_out_not_failed() {
        let fake = Fake::default();
        fake.rate_limits.store(2, Ordering::SeqCst);
        *fake.liked.lock().unwrap() = vec!["a"];
        let liked = fetch_liked(&fake, Duration::ZERO, |_| {}).await.unwrap();
        assert_eq!(liked.tracks.len(), 1);
        assert_eq!(fake.calls.load(Ordering::SeqCst), 3);
        fake.rate_limits.store(99, Ordering::SeqCst);
        let e = fetch_liked(&fake, Duration::ZERO, |_| {})
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::RateLimited);
    }

    #[tokio::test]
    async fn broken_list_is_skipped_but_sign_in_error_stops() {
        let fake = Fake::default();
        fake.lists.lock().unwrap().insert("PL1", vec!["1"]);
        fake.broken
            .lock()
            .unwrap()
            .insert("PL2", ErrorKind::Network);
        let got = fetch_lists(
            &fake,
            &pick(&[("PL1", "Bir"), ("PL2", "İki")]),
            Duration::ZERO,
            Duration::ZERO,
            |_, _, _| {},
        )
        .await
        .unwrap();
        assert_eq!((got.lists.len(), got.failed), (1, 1));
        fake.broken.lock().unwrap().insert("PL2", ErrorKind::Auth);
        let e = fetch_lists(
            &fake,
            &pick(&[("PL2", "İki"), ("PL1", "Bir")]),
            Duration::ZERO,
            Duration::ZERO,
            |_, _, _| {},
        )
        .await
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Auth);
    }

    #[tokio::test]
    async fn transfer_merges_likes_and_is_idempotent() {
        let st = Store::open_in_memory().unwrap();
        st.like(&track("b")).unwrap();
        st.create_playlist("Konser", None).unwrap();
        let fake = Fake::default();
        *fake.liked.lock().unwrap() = vec!["a", "b", "a"];
        fake.lists.lock().unwrap().insert("PL1", vec!["1", "2"]);
        fake.lists.lock().unwrap().insert("PL2", vec!["3"]);
        let selected = pick(&[("PL1", "Konser"), ("PL2", "Yol")]);

        let first = run(&st, &fake, &selected).await;
        assert_eq!(
            first,
            Summary {
                likes_added: 1,
                likes_existing: 1,
                lists_created: 2,
                ..Summary::default()
            }
        );
        let names: Vec<String> = st
            .playlists()
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert!(names.contains(&"Konser (YouTube)".to_owned()));
        assert!(names.contains(&"Yol".to_owned()));
        assert_eq!(
            first.message(true, true),
            "1 beğeni eklendi, 1 zaten vardı; 2 liste oluşturuldu, 0 liste güncellendi."
        );

        // Nothing changed upstream: a second run adds nothing.
        let second = run(&st, &fake, &selected).await;
        assert_eq!(
            second,
            Summary {
                likes_added: 0,
                likes_existing: 2,
                lists_current: 2,
                ..Summary::default()
            }
        );
        assert_eq!(st.playlists().unwrap().len(), 3);

        // New likes and one new track in PL1 only: only those arrive.
        *fake.liked.lock().unwrap() = vec!["n", "a", "b"];
        fake.lists
            .lock()
            .unwrap()
            .insert("PL1", vec!["1", "2", "4"]);
        let third = run(&st, &fake, &selected).await;
        assert_eq!(
            third,
            Summary {
                likes_added: 1,
                likes_existing: 2,
                lists_updated: 1,
                lists_current: 1,
                ..Summary::default()
            }
        );
        assert_eq!(st.playlists().unwrap().len(), 3);
        let liked: Vec<String> = st.liked().unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(liked, ["n", "a", "b"]);
    }

    #[test]
    fn summary_message_reports_failures_and_partial() {
        let s = Summary {
            likes_added: 3,
            likes_existing: 4,
            lists_created: 1,
            lists_updated: 2,
            lists_current: 1,
            lists_failed: 1,
            partial: true,
        };
        assert_eq!(
            s.message(true, true),
            "3 beğeni eklendi, 4 zaten vardı; 1 liste oluşturuldu, 2 liste güncellendi, 1 liste \
             zaten günceldi. 1 liste aktarılamadı. Bazı listelerin yalnız alınabilen kısmı aktarıldı."
        );
        assert_eq!(
            Summary::default().message(false, true),
            "0 liste oluşturuldu, 0 liste güncellendi."
        );
    }
}
