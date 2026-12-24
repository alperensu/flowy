//! "Başka kayıt seç": the user can play another upload of a track instead of the default one.
//!
//! The choice is stored per original track id ([`flowy_store::Alternative`]) and applied where
//! every stream is resolved: [`OverrideAudio`] wraps the audio provider, so playback, prefetch,
//! preloading and downloads all follow it without further special cases.

use std::sync::Arc;

use std::time::Duration;

use async_trait::async_trait;
use flowy_plugin_api::{AudioProvider, AudioStream, ProviderResult, Track};
use flowy_store::{Alternative, Store, normalize_name};

/// Most candidates shown in the picker.
pub const MAX_CANDIDATES: usize = 10;

/// How long the chosen recording may take before the default one is tried instead. It is
/// shorter than the caller's overall resolve timeout so the fallback still has time left.
pub const ALTERNATIVE_TIMEOUT: Duration = Duration::from_secs(7);

/// Resolves the user's chosen recording instead of the track itself when there is one. If the
/// chosen recording cannot be resolved any more (removed upload) or takes too long, the default
/// one plays.
pub struct OverrideAudio {
    inner: Arc<dyn AudioProvider>,
    store: Store,
    alt_timeout: Duration,
}

impl OverrideAudio {
    pub fn new(inner: Arc<dyn AudioProvider>, store: Store) -> Self {
        OverrideAudio {
            inner,
            store,
            alt_timeout: ALTERNATIVE_TIMEOUT,
        }
    }

    /// Same, with another time limit for the chosen recording (tests).
    pub fn with_alternative_timeout(mut self, timeout: Duration) -> Self {
        self.alt_timeout = timeout;
        self
    }

    /// The stored choice, read off the async worker (the store is a blocking mutex).
    async fn choice(&self, track: &Track) -> Option<Alternative> {
        let store = self.store.clone();
        let (provider, id) = (track.provider.clone(), track.id.clone());
        tokio::task::spawn_blocking(move || store.alternative(&provider, &id))
            .await
            .ok()
            .flatten()
    }
}

#[async_trait]
impl AudioProvider for OverrideAudio {
    fn id(&self) -> &str {
        self.inner.id()
    }

    async fn resolve_streams(&self, track: &Track) -> ProviderResult<Vec<AudioStream>> {
        // The choice may change while a (slow) resolve is running; a result for an outdated
        // choice would end up in the cache, so look again afterwards.
        for _ in 0..3 {
            let before = self.choice(track).await;
            let streams = match &before {
                Some(alt) => {
                    let mut chosen = track.clone();
                    chosen.provider = alt.provider.clone();
                    chosen.id = alt.id.clone();
                    match tokio::time::timeout(
                        self.alt_timeout,
                        self.inner.resolve_streams(&chosen),
                    )
                    .await
                    {
                        Ok(Ok(streams)) if !streams.is_empty() => Some(streams),
                        _ => None,
                    }
                }
                None => None,
            };
            let streams = match streams {
                Some(streams) => streams,
                None => self.inner.resolve_streams(track).await?,
            };
            if self.choice(track).await == before {
                return Ok(streams);
            }
        }
        self.inner.resolve_streams(track).await
    }

    fn stream_usable(&self, stream: &AudioStream) -> bool {
        self.inner.stream_usable(stream)
    }
}

/// What kind of upload a candidate is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    Song,
    Video,
    Live,
}

impl CandidateKind {
    /// Stored form (`track_alternatives.alt_kind`).
    pub fn as_str(self) -> &'static str {
        match self {
            CandidateKind::Song => "song",
            CandidateKind::Video => "video",
            CandidateKind::Live => "live",
        }
    }
}

/// One row of the picker.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub track: Track,
    pub kind: CandidateKind,
    /// Candidate duration minus the original's (ms); `None` if either is unknown.
    pub duration_diff_ms: Option<i64>,
    /// The track's own (default) recording.
    pub is_default: bool,
}

/// The search text for the same title + main artist.
pub fn search_query(track: &Track) -> String {
    let artist = track.artists.first().map(|a| a.name.as_str()).unwrap_or("");
    format!("{} {}", track.title.trim(), artist.trim())
        .trim()
        .to_string()
}

fn classify(t: &Track) -> CandidateKind {
    let title = normalize_name(&t.title);
    let live = title
        .split(' ')
        .any(|w| matches!(w, "live" | "canli" | "konser" | "concert" | "unplugged"));
    if live {
        CandidateKind::Live
    } else if t.album.is_some() {
        // YouTube Music "Songs" carry their album; plain uploads do not.
        CandidateKind::Song
    } else {
        CandidateKind::Video
    }
}

/// Picks up to [`MAX_CANDIDATES`] unique candidates from search results, keeping the search
/// order and dropping results whose title shares no word with the original's.
pub fn rank_candidates(original: &Track, results: &[Track]) -> Vec<Candidate> {
    let wanted: Vec<String> = normalize_name(&original.title)
        .split(' ')
        .filter(|w| w.chars().count() > 1)
        .map(str::to_string)
        .collect();
    let artist = normalize_name(original.artists.first().map_or("", |a| a.name.trim()));
    let mut seen: Vec<(&str, &str)> = Vec::new();
    let mut out = Vec::new();
    let mut other_artist = Vec::new();
    for t in results {
        let key = (t.provider.as_str(), t.id.as_str());
        if seen.contains(&key) {
            continue;
        }
        let title = normalize_name(&t.title);
        let is_default = t.provider == original.provider && t.id == original.id;
        let same_artist = is_default || names_artist(t, &artist);
        // Without usable title words only the artist can tie a result to the track.
        let related = if wanted.is_empty() {
            same_artist
        } else {
            wanted.iter().any(|w| title.split(' ').any(|x| x == w))
        };
        if !related && !is_default {
            continue;
        }
        seen.push(key);
        if !same_artist {
            // Same title by another artist (a cover): still offered, but after the matches.
            other_artist.push(Candidate {
                kind: classify(t),
                duration_diff_ms: duration_diff(t, original),
                is_default,
                track: t.clone(),
            });
            continue;
        }
        out.push(Candidate {
            kind: classify(t),
            duration_diff_ms: duration_diff(t, original),
            is_default,
            track: t.clone(),
        });
    }
    out.extend(other_artist);
    out.truncate(MAX_CANDIDATES);
    out
}

fn duration_diff(t: &Track, original: &Track) -> Option<i64> {
    match (t.duration_ms, original.duration_ms) {
        (Some(a), Some(b)) => Some(a as i64 - b as i64),
        _ => None,
    }
}

/// The result's artists or title name the original's main artist (a video upload often only
/// has the channel as artist, with the real one in the title).
fn names_artist(t: &Track, artist: &str) -> bool {
    if artist.is_empty() {
        return true;
    }
    let others = normalize_name(&t.artist_line());
    let title = normalize_name(&t.title);
    others.contains(artist) || title.contains(artist)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use flowy_plugin_api::{AlbumRef, ArtistRef, AudioCodec, ErrorKind, ProviderError};

    use super::*;

    fn by(mut t: Track, artist: &str) -> Track {
        t.artists = vec![ArtistRef {
            id: None,
            name: artist.into(),
        }];
        t
    }

    fn track(id: &str, title: &str, album: bool, dur: Option<u64>) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: title.into(),
            artists: vec![ArtistRef {
                id: None,
                name: "Sanatçı".into(),
            }],
            album: album.then(|| AlbumRef {
                id: "al".into(),
                name: "Albüm".into(),
            }),
            duration_ms: dur,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[test]
    fn query_is_title_and_main_artist() {
        let t = track("a", "  Gül Pembe ", true, None);
        assert_eq!(search_query(&t), "Gül Pembe Sanatçı");
    }

    #[test]
    fn candidates_are_classified_deduped_and_capped() {
        let orig = track("o", "Gül Pembe", true, Some(200_000));
        let mut results = vec![
            track("o", "Gül Pembe", true, Some(200_000)),
            track("v1", "Gül Pembe (Official Video)", false, Some(204_000)),
            track("l1", "Gül Pembe CANLI Konser", false, Some(230_000)),
            track("v1", "Gül Pembe (Official Video)", false, Some(204_000)),
            track("x", "Tamamen başka şarkı", true, Some(100_000)),
        ];
        for i in 0..15 {
            results.push(track(&format!("m{i}"), "Gül Pembe remix", true, None));
        }
        let c = rank_candidates(&orig, &results);
        assert_eq!(c.len(), MAX_CANDIDATES);
        assert!(c[0].is_default);
        assert_eq!(c[0].kind, CandidateKind::Song);
        assert_eq!(c[0].duration_diff_ms, Some(0));
        assert_eq!(c[1].track.id, "v1");
        assert_eq!(c[1].kind, CandidateKind::Video);
        assert_eq!(c[1].duration_diff_ms, Some(4_000));
        assert_eq!(c[2].kind, CandidateKind::Live);
        assert!(c.iter().all(|c| c.track.id != "x"), "unrelated title");
        assert_eq!(c.iter().filter(|c| c.track.id == "v1").count(), 1);
        assert_eq!(c[3].duration_diff_ms, None);
    }

    #[test]
    fn other_artists_come_last_and_title_words_alone_do_not_decide() {
        let orig = track("o", "Gül Pembe", true, Some(200_000));
        let results = vec![
            by(track("c1", "Gül Pembe", true, Some(190_000)), "Başka Kişi"),
            by(
                track("v1", "Sanatçı - Gül Pembe (Video)", false, None),
                "Kanal",
            ),
            track("o", "Gül Pembe", true, Some(200_000)),
        ];
        let c = rank_candidates(&orig, &results);
        let ids: Vec<&str> = c.iter().map(|c| c.track.id.as_str()).collect();
        assert_eq!(ids, ["v1", "o", "c1"]);
        // A one-letter title leaves no title words: only the artist ties a result to it.
        let orig = track("o", "X", true, None);
        let results = vec![
            by(track("c1", "Y", true, None), "Başka Kişi"),
            track("a1", "Z", true, None),
        ];
        let c = rank_candidates(&orig, &results);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].track.id, "a1");
    }

    struct Recording(Mutex<Vec<String>>, Vec<&'static str>);

    #[async_trait]
    impl AudioProvider for Recording {
        fn id(&self) -> &str {
            "rec"
        }
        async fn resolve_streams(&self, t: &Track) -> ProviderResult<Vec<AudioStream>> {
            self.0.lock().unwrap().push(t.id.clone());
            if self.1.contains(&t.id.as_str()) {
                return Err(ProviderError::new(ErrorKind::Other, "yok"));
            }
            Ok(vec![AudioStream {
                url: format!("https://x/{}", t.id),
                codec: AudioCodec::Aac,
                bitrate: 128,
                content_length: None,
                expires_at: None,
                loudness_db: None,
                headers: vec![],
            }])
        }
    }

    fn alt(id: &str) -> flowy_store::Alternative {
        flowy_store::Alternative {
            provider: "ytmusic".into(),
            id: id.into(),
            title: String::new(),
            kind: "video".into(),
            duration_ms: None,
        }
    }

    #[tokio::test]
    async fn choice_is_resolved_instead_of_the_track_and_clearing_restores_it() {
        let store = Store::open_in_memory().unwrap();
        let inner = Arc::new(Recording(Mutex::new(vec![]), vec![]));
        let src = OverrideAudio::new(inner.clone(), store.clone());
        let t = track("orig", "T", true, None);
        let url = |s: Vec<AudioStream>| s[0].url.clone();
        assert_eq!(
            url(src.resolve_streams(&t).await.unwrap()),
            "https://x/orig"
        );
        store
            .set_alternative("ytmusic", "orig", &alt("alt1"))
            .unwrap();
        assert_eq!(
            url(src.resolve_streams(&t).await.unwrap()),
            "https://x/alt1"
        );
        store.clear_alternative("ytmusic", "orig").unwrap();
        assert_eq!(
            url(src.resolve_streams(&t).await.unwrap()),
            "https://x/orig"
        );
    }

    struct Slow;

    #[async_trait]
    impl AudioProvider for Slow {
        fn id(&self) -> &str {
            "slow"
        }
        async fn resolve_streams(&self, t: &Track) -> ProviderResult<Vec<AudioStream>> {
            if t.id == "alt" {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            Recording(Mutex::new(vec![]), vec![])
                .resolve_streams(t)
                .await
        }
    }

    #[tokio::test]
    async fn a_hanging_choice_leaves_time_for_the_default_recording() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_alternative("ytmusic", "orig", &alt("alt"))
            .unwrap();
        let src = OverrideAudio::new(Arc::new(Slow), store)
            .with_alternative_timeout(Duration::from_millis(50));
        let t = track("orig", "T", true, None);
        let s = src.resolve_streams(&t).await.unwrap();
        assert_eq!(s[0].url, "https://x/orig");
    }

    /// Changes the stored choice while its first resolve is "running".
    struct SwitchesMidResolve(Store, Mutex<bool>);

    #[async_trait]
    impl AudioProvider for SwitchesMidResolve {
        fn id(&self) -> &str {
            "switch"
        }
        async fn resolve_streams(&self, t: &Track) -> ProviderResult<Vec<AudioStream>> {
            if !std::mem::replace(&mut *self.1.lock().unwrap(), true) {
                self.0
                    .set_alternative("ytmusic", "orig", &alt("new"))
                    .unwrap();
            }
            Recording(Mutex::new(vec![]), vec![])
                .resolve_streams(t)
                .await
        }
    }

    #[tokio::test]
    async fn a_choice_changed_during_a_resolve_is_not_served_stale() {
        let store = Store::open_in_memory().unwrap();
        let src = OverrideAudio::new(
            Arc::new(SwitchesMidResolve(store.clone(), Mutex::new(false))),
            store,
        );
        let s = src
            .resolve_streams(&track("orig", "T", true, None))
            .await
            .unwrap();
        assert_eq!(s[0].url, "https://x/new");
    }

    #[tokio::test]
    async fn broken_choice_falls_back_to_the_default_recording() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_alternative("ytmusic", "orig", &alt("gone"))
            .unwrap();
        let inner = Arc::new(Recording(Mutex::new(vec![]), vec!["gone"]));
        let src = OverrideAudio::new(inner.clone(), store);
        let t = track("orig", "T", true, None);
        let s = src.resolve_streams(&t).await.unwrap();
        assert_eq!(s[0].url, "https://x/orig");
        assert_eq!(*inner.0.lock().unwrap(), ["gone", "orig"]);
    }
}
