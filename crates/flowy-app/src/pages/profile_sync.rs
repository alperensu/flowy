//! YouTube profile transfer: reading liked tracks and playlists from the account and
//! merging them into Flowy's own library. The network side is behind [`ProfileSource`]
//! so tests run with a fake; the store side is [`apply`]. Nothing here logs or stores
//! cookies, tokens or account ids; only YouTube playlist ids and tracks are kept.
//!
//! Playlists are saved one by one as they arrive, so a transfer that stops half way (sign-in
//! lost, cancelled, rate limit) keeps what it finished; [`Store::yt_import_done`] lets the
//! next run skip those and continue with the rest.

use std::future::Future;
use std::time::Duration;

use flowy_core::track_key;
use flowy_plugin_api::{ErrorKind, ProviderError, ProviderResult, Track};
use flowy_store::{PlaylistMerge, Store};
use flowy_ytmusic::{FullPlaylist, YtMusic};

use super::DISPLAY_MAX_CHARS;
use crate::i18n::{mark, t, tf, tn};

/// Rate-limit retries of one request; the wait doubles from the base each time (never
/// shorter than the server's `Retry-After`).
const RATE_RETRIES: u32 = 4;
/// How long the progress of an unfinished transfer is honoured by the next run.
pub(super) const RESUME_MAX_AGE_SECS: i64 = 24 * 3600;
/// Shown when only liked videos (not music) could be read on a TV session.
pub(super) const LIKED_VIDEOS_ONLY: &str = mark(
    "Bu oturumda yalnız beğenilen videolar okunabildi; müzik olmayanlar Beğenilenler'e karışmasın diye aktarılmadı.",
);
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
                let own = (base * 2u32.pow(limited - 1)).min(RATE_RETRY_CAP);
                let wait = own.max(e.retry_after.unwrap_or_default().min(RATE_RETRY_CAP * 2));
                tokio::time::sleep(wait).await;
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

/// Reads the liked music. A TV session that can only give the liked *videos* (`LL`) yields
/// `Unavailable` with [`LIKED_VIDEOS_ONLY`]: videos are not music and must not end up in
/// the local likes.
pub(super) async fn fetch_liked<S: ProfileSource>(
    source: &S,
    base: Duration,
    progress: impl Fn(usize) + Clone + Send + 'static,
) -> ProviderResult<Fetched> {
    let full = with_backoff(base, || source.liked(Box::new(progress.clone()))).await?;
    if full.liked_videos_fallback {
        return Err(ProviderError::new(
            ErrorKind::Unavailable,
            LIKED_VIDEOS_ONLY,
        ));
    }
    Ok(Fetched {
        tracks: dedupe(full.playlist.tracks),
        complete: full.complete,
    })
}

/// What a transfer changed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Summary {
    pub likes_added: usize,
    pub likes_existing: usize,
    /// Likes the user removed locally after an earlier transfer; not added again.
    pub likes_removed_locally: usize,
    pub lists_created: usize,
    pub lists_updated: usize,
    /// Lists that were already complete locally.
    pub lists_current: usize,
    /// Lists an earlier, unfinished transfer had already completed; skipped this time.
    pub lists_resumed: usize,
    /// Lists that could not be read or saved.
    pub lists_failed: usize,
    /// At least one list or the likes were only partly read.
    pub partial: bool,
}

impl Summary {
    /// Something reached the library (the UI has to refresh).
    pub(super) fn changed(&self) -> bool {
        self.likes_added + self.lists_created + self.lists_updated > 0
    }

    /// The transfer finished everything it was asked to: nothing to resume.
    pub(super) fn clean(&self) -> bool {
        self.lists_failed == 0 && !self.partial
    }

    pub(super) fn message(&self, likes: bool, lists: bool) -> String {
        let mut parts = Vec::new();
        if likes {
            let mut text = tf(
                "{added} beğeni eklendi, {existing} zaten vardı",
                &[
                    ("added", &self.likes_added),
                    ("existing", &self.likes_existing),
                ],
            );
            if self.likes_removed_locally > 0 {
                text.push_str(&tn(
                    ", {n} beğeni daha önce kaldırıldığı için atlandı",
                    self.likes_removed_locally,
                ));
            }
            parts.push(text);
        }
        if lists {
            let mut text = tf(
                "{created} liste oluşturuldu, {updated} liste güncellendi",
                &[
                    ("created", &self.lists_created),
                    ("updated", &self.lists_updated),
                ],
            );
            if self.lists_current > 0 {
                text.push_str(&tn(", {n} liste zaten günceldi", self.lists_current));
            }
            if self.lists_resumed > 0 {
                text.push_str(&tn(
                    ", {n} liste önceki aktarımdan tamamdı",
                    self.lists_resumed,
                ));
            }
            parts.push(text);
        }
        let mut message = parts.join("; ");
        if self.lists_failed > 0 {
            message.push_str(&tn(". {n} liste aktarılamadı", self.lists_failed));
        }
        if self.partial {
            message.push_str(t(". Bazı listelerin yalnız alınabilen kısmı aktarıldı"));
        }
        message.push('.');
        if !self.clean() {
            message.push_str(t(" Aktar'a tekrar basınca kalan kısımdan devam eder."));
        }
        message
    }
}

/// Merges the liked music into the store.
pub(super) fn merge_liked(st: &Store, liked: &Fetched, s: &mut Summary) -> anyhow::Result<()> {
    let merged = st.merge_likes(&liked.tracks)?;
    s.likes_added += merged.added;
    s.likes_existing += merged.existing;
    s.likes_removed_locally += merged.removed_locally;
    s.partial |= !liked.complete;
    Ok(())
}

/// Fetches the chosen playlists one after another and hands each to `save` as soon as it
/// has arrived, so finished lists survive a later failure or cancel. `selected` holds
/// `(youtube id, local title)`; ids in `skip` were completed by an earlier unfinished
/// transfer. A sign-in error stops everything (the error is returned); any other error
/// skips that list. `step` reports `(index, total, tracks so far)`. Counts go into `s`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn import_lists<S, Save, Fut>(
    source: &S,
    selected: &[(String, String)],
    skip: &std::collections::HashSet<String>,
    pace: Duration,
    base: Duration,
    step: impl Fn(usize, usize, usize) + Clone + Send + 'static,
    mut save: Save,
    s: &mut Summary,
) -> Result<(), ProviderError>
where
    S: ProfileSource,
    Save: FnMut(ListData) -> Fut,
    Fut: Future<Output = anyhow::Result<PlaylistMerge>>,
{
    let total = selected.len();
    let mut fetched_any = false;
    for (index, (id, title)) in selected.iter().enumerate() {
        if skip.contains(id) {
            s.lists_resumed += 1;
            continue;
        }
        if fetched_any {
            tokio::time::sleep(pace).await;
        }
        fetched_any = true;
        step(index, total, 0);
        let report = step.clone();
        let result = with_backoff(base, || {
            let report = report.clone();
            source.list(id, Box::new(move |n| report(index, total, n)))
        })
        .await;
        match result {
            Ok(full) => {
                let data = ListData {
                    id: id.clone(),
                    title: title.clone(),
                    tracks: dedupe(full.playlist.tracks),
                    complete: full.complete,
                };
                s.partial |= !data.complete;
                match save(data).await {
                    Ok(m) if m.created => s.lists_created += 1,
                    Ok(m) if m.added > 0 => s.lists_updated += 1,
                    Ok(_) => s.lists_current += 1,
                    Err(_) => s.lists_failed += 1,
                }
            }
            Err(e) if e.kind == ErrorKind::Auth => return Err(e),
            Err(_) => s.lists_failed += 1,
        }
    }
    Ok(())
}

/// The store side of one list: the atomic merge.
pub(super) fn save_list(st: &Store, list: &ListData) -> anyhow::Result<PlaylistMerge> {
    st.merge_yt_playlist(
        &list.id,
        &list.title,
        DISPLAY_MAX_CHARS,
        &list.tracks,
        list.complete,
    )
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
            view_count: None,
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
            liked_videos_fallback: false,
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
        videos_only: std::sync::atomic::AtomicBool,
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
            let mut f = full(&ids, true);
            f.liked_videos_fallback = self.videos_only.load(Ordering::SeqCst);
            Ok(f)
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

    async fn lists_into(
        st: &Store,
        fake: &Fake,
        selected: &[(String, String)],
        skip: &std::collections::HashSet<String>,
        s: &mut Summary,
    ) -> Result<(), ProviderError> {
        import_lists(
            fake,
            selected,
            skip,
            Duration::ZERO,
            Duration::ZERO,
            |_, _, _| {},
            |l| {
                let saved = save_list(st, &l);
                async move { saved }
            },
            s,
        )
        .await
    }

    async fn run(st: &Store, fake: &Fake, selected: &[(String, String)]) -> Summary {
        let mut s = Summary::default();
        let liked = fetch_liked(fake, Duration::ZERO, |_| {}).await.unwrap();
        merge_liked(st, &liked, &mut s).unwrap();
        lists_into(st, fake, selected, &Default::default(), &mut s)
            .await
            .unwrap();
        s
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
    async fn broken_list_is_skipped_but_sign_in_error_stops_and_keeps_finished_lists() {
        let st = Store::open_in_memory().unwrap();
        let fake = Fake::default();
        fake.lists.lock().unwrap().insert("PL1", vec!["1"]);
        fake.broken
            .lock()
            .unwrap()
            .insert("PL2", ErrorKind::Network);
        let mut got = Summary::default();
        lists_into(
            &st,
            &fake,
            &pick(&[("PL1", "Bir"), ("PL2", "İki")]),
            &Default::default(),
            &mut got,
        )
        .await
        .unwrap();
        assert_eq!((got.lists_created, got.lists_failed), (1, 1));
        // Sign-in lost on the second list: the first one is already saved.
        let st = Store::open_in_memory().unwrap();
        fake.broken.lock().unwrap().insert("PL2", ErrorKind::Auth);
        let mut got = Summary::default();
        let e = lists_into(
            &st,
            &fake,
            &pick(&[("PL1", "Bir"), ("PL2", "İki"), ("PL1", "Üç")]),
            &Default::default(),
            &mut got,
        )
        .await
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Auth);
        assert_eq!(got.lists_created, 1);
        assert_eq!(st.playlists().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn unfinished_transfer_continues_with_the_rest() {
        let st = Store::open_in_memory().unwrap();
        let fake = Fake::default();
        fake.lists.lock().unwrap().insert("PL1", vec!["1"]);
        fake.lists.lock().unwrap().insert("PL2", vec!["2"]);
        fake.broken
            .lock()
            .unwrap()
            .insert("PL2", ErrorKind::Network);
        let selected = pick(&[("PL1", "Bir"), ("PL2", "İki")]);
        let mut first = Summary::default();
        lists_into(&st, &fake, &selected, &Default::default(), &mut first)
            .await
            .unwrap();
        assert!(!first.clean());
        assert!(first.message(false, true).contains("kalan kısımdan devam"));
        let done = st.yt_import_done(RESUME_MAX_AGE_SECS).unwrap();
        assert_eq!(done, ["PL1".to_owned()].into_iter().collect());

        fake.broken.lock().unwrap().clear();
        let calls_before = fake.calls.load(Ordering::SeqCst);
        let mut second = Summary::default();
        lists_into(&st, &fake, &selected, &done, &mut second)
            .await
            .unwrap();
        // PL1 was not fetched again; PL2 arrived.
        assert_eq!(fake.calls.load(Ordering::SeqCst), calls_before + 1);
        assert_eq!((second.lists_resumed, second.lists_created), (1, 1));
        assert!(second.clean());
        assert_eq!(st.playlists().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn liked_videos_fallback_is_not_imported_as_music() {
        let fake = Fake::default();
        *fake.liked.lock().unwrap() = vec!["vlog"];
        fake.videos_only.store(true, Ordering::SeqCst);
        let e = fetch_liked(&fake, Duration::ZERO, |_| {})
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unavailable);
        assert_eq!(e.message, LIKED_VIDEOS_ONLY);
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
            ..Summary::default()
        };
        assert_eq!(
            s.message(true, true),
            "3 beğeni eklendi, 4 zaten vardı; 1 liste oluşturuldu, 2 liste güncellendi, 1 liste \
             zaten günceldi. 1 liste aktarılamadı. Bazı listelerin yalnız alınabilen kısmı aktarıldı. \
             Aktar'a tekrar basınca kalan kısımdan devam eder."
        );
        assert_eq!(
            Summary::default().message(false, true),
            "0 liste oluşturuldu, 0 liste güncellendi."
        );
    }
}
