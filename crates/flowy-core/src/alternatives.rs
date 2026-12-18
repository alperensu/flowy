//! "Başka kayıt seç": the user can play another upload of a track instead of the default one.
//!
//! The choice is stored per original track id ([`flowy_store::Alternative`]) and applied where
//! every stream is resolved: [`OverrideAudio`] wraps the audio provider, so playback, prefetch,
//! preloading and downloads all follow it without further special cases.

use std::sync::Arc;

use async_trait::async_trait;
use flowy_plugin_api::{AudioProvider, AudioStream, ProviderResult, Track};
use flowy_store::{Store, normalize_name};

/// Most candidates shown in the picker.
pub const MAX_CANDIDATES: usize = 10;

/// Resolves the user's chosen recording instead of the track itself when there is one. If the
/// chosen recording cannot be resolved any more (removed upload), the default one plays.
pub struct OverrideAudio {
    inner: Arc<dyn AudioProvider>,
    store: Store,
}

impl OverrideAudio {
    pub fn new(inner: Arc<dyn AudioProvider>, store: Store) -> Self {
        OverrideAudio { inner, store }
    }
}

#[async_trait]
impl AudioProvider for OverrideAudio {
    fn id(&self) -> &str {
        self.inner.id()
    }

    async fn resolve_streams(&self, track: &Track) -> ProviderResult<Vec<AudioStream>> {
        if let Some(alt) = self.store.alternative(&track.provider, &track.id) {
            let mut chosen = track.clone();
            chosen.provider = alt.provider;
            chosen.id = alt.id;
            if let Ok(streams) = self.inner.resolve_streams(&chosen).await
                && !streams.is_empty()
            {
                return Ok(streams);
            }
        }
        self.inner.resolve_streams(track).await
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
    let mut seen: Vec<(&str, &str)> = Vec::new();
    let mut out = Vec::new();
    for t in results {
        let key = (t.provider.as_str(), t.id.as_str());
        if seen.contains(&key) {
            continue;
        }
        let title = normalize_name(&t.title);
        let related = wanted.is_empty() || wanted.iter().any(|w| title.split(' ').any(|x| x == w));
        let is_default = t.provider == original.provider && t.id == original.id;
        if !related && !is_default {
            continue;
        }
        seen.push(key);
        out.push(Candidate {
            kind: classify(t),
            duration_diff_ms: match (t.duration_ms, original.duration_ms) {
                (Some(a), Some(b)) => Some(a as i64 - b as i64),
                _ => None,
            },
            is_default,
            track: t.clone(),
        });
        if out.len() == MAX_CANDIDATES {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use flowy_plugin_api::{AlbumRef, ArtistRef, AudioCodec, ErrorKind, ProviderError};

    use super::*;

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
