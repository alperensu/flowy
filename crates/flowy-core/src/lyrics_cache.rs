//! Disk cache for fetched lyrics, kept in the `response_cache` table.
//!
//! Keyed by provider + track id. A found result lives 30 days, a "not found" answer 3 days
//! (so a lyric published later is picked up soon). A failed fetch (timeout, network) is never
//! cached. The cache is read before any network call and is the only source while offline.

use flowy_plugin_api::{Lyrics, Track};
use flowy_store::Store;

/// How long found lyrics stay cached.
pub const FOUND_TTL_SECS: i64 = 30 * 24 * 3600;
/// How long a "no lyrics" answer stays cached.
pub const NOT_FOUND_TTL_SECS: i64 = 3 * 24 * 3600;
/// How long a conclusive "no word timings" answer stays cached.
pub const NO_WORDS_TTL_SECS: i64 = 7 * 24 * 3600;

const NOT_FOUND_MARK: &str = "none";

/// `response_cache` key of a track's lyrics.
pub fn key(track: &Track) -> String {
    format!("lyrics:v1:{}:{}", track.provider, track.id)
}

/// `response_cache` key marking a conclusive "no word timings" answer for a track.
pub fn words_key(track: &Track) -> String {
    format!("lyrics-words:v1:{}:{}", track.provider, track.id)
}

/// Whether a conclusive "no word timings" answer is still fresh in the cache.
pub fn words_checked(store: &Store, track: &Track) -> bool {
    store.cache_get(&words_key(track)).as_deref() == Some(NOT_FOUND_MARK)
}

/// Remembers a conclusive "no word timings" answer for a week.
pub fn mark_no_words(store: &Store, track: &Track) {
    let _ = store.cache_put(&words_key(track), NOT_FOUND_MARK, NO_WORDS_TTL_SECS);
}

/// `Some(None)`: cached "not found". `Some(Some(_))`: cached lyrics. `None`: nothing usable
/// cached (missing, expired or unreadable).
pub fn load(store: &Store, track: &Track) -> Option<Option<Lyrics>> {
    let raw = store.cache_get(&key(track))?;
    if raw == NOT_FOUND_MARK {
        return Some(None);
    }
    serde_json::from_str::<Lyrics>(&raw).ok().map(Some)
}

/// Stores a fetch result. Failures to write are ignored: the cache is only an optimisation.
pub fn save(store: &Store, track: &Track, lyrics: Option<&Lyrics>) {
    let (value, ttl) = match lyrics {
        Some(l) => match serde_json::to_string(l) {
            Ok(json) => (json, FOUND_TTL_SECS),
            Err(_) => return,
        },
        None => (NOT_FOUND_MARK.to_string(), NOT_FOUND_TTL_SECS),
    };
    let incoming_has_words = lyrics.is_some_and(Lyrics::has_words);
    let _ = store.cache_put_if(&key(track), &value, ttl, |current| {
        incoming_has_words
            || current
                .and_then(|raw| serde_json::from_str::<Lyrics>(raw).ok())
                .is_none_or(|existing| !existing.has_words())
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use flowy_plugin_api::{ArtistRef, LyricsLine};

    use super::*;

    fn track(id: &str) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: "t".into(),
            artists: vec![ArtistRef {
                id: None,
                name: "a".into(),
            }],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    fn store_at(now: Arc<AtomicI64>) -> Store {
        Store::open_in_memory()
            .unwrap()
            .with_clock(Arc::new(move || now.load(Ordering::SeqCst)))
    }

    #[test]
    fn found_lyrics_round_trip_and_expire_after_30_days() {
        let now = Arc::new(AtomicI64::new(1_000));
        let store = store_at(now.clone());
        let lyrics = Lyrics::Synced(vec![LyricsLine {
            start_ms: 500,
            text: "la".into(),
            words: Vec::new(),
        }]);
        assert_eq!(load(&store, &track("a")), None);
        save(&store, &track("a"), Some(&lyrics));
        assert_eq!(load(&store, &track("a")), Some(Some(lyrics)));
        now.store(1_000 + FOUND_TTL_SECS - 1, Ordering::SeqCst);
        assert!(load(&store, &track("a")).is_some());
        now.store(1_000 + FOUND_TTL_SECS, Ordering::SeqCst);
        assert_eq!(load(&store, &track("a")), None);
    }

    #[test]
    fn legacy_lines_remain_available_until_their_original_expiry() {
        let now = Arc::new(AtomicI64::new(100));
        let store = store_at(now.clone());
        let track = track("old");
        store
            .cache_put(
                &key(&track),
                r#"{"Synced":[{"start_ms":200,"text":"İz"}]}"#,
                60,
            )
            .unwrap();
        now.store(159, Ordering::SeqCst);
        let Some(Some(Lyrics::Synced(lines))) = load(&store, &track) else {
            panic!()
        };
        assert!(lines[0].words.is_empty());
        now.store(160, Ordering::SeqCst);
        assert_eq!(load(&store, &track), None);
        let enriched = Lyrics::Synced(vec![LyricsLine {
            start_ms: 200,
            text: "İz".into(),
            words: vec![flowy_plugin_api::LyricWord {
                start_char: 0,
                end_char: 2,
                start_ms: 200,
                end_ms: 500,
            }],
        }]);
        save(&store, &track, Some(&enriched));
        assert_eq!(load(&store, &track), Some(Some(enriched)));
    }

    #[test]
    fn not_found_is_cached_for_3_days_only() {
        let now = Arc::new(AtomicI64::new(50));
        let store = store_at(now.clone());
        save(&store, &track("b"), None);
        assert_eq!(load(&store, &track("b")), Some(None));
        now.store(50 + NOT_FOUND_TTL_SECS, Ordering::SeqCst);
        assert_eq!(load(&store, &track("b")), None);
    }

    #[test]
    fn key_is_per_provider_and_id() {
        let now = Arc::new(AtomicI64::new(0));
        let store = store_at(now);
        save(&store, &track("c"), Some(&Lyrics::Plain("x".into())));
        let mut other = track("c");
        other.provider = "other".into();
        assert_eq!(load(&store, &other), None);
        assert_ne!(key(&track("c")), key(&other));
    }

    #[test]
    fn corrupt_entries_are_a_miss() {
        let now = Arc::new(AtomicI64::new(0));
        let store = store_at(now);
        store
            .cache_put(&key(&track("d")), "{not json", 100)
            .unwrap();
        assert_eq!(load(&store, &track("d")), None);
    }

    #[test]
    fn no_words_mark_uses_separate_key_and_expires_after_7_days() {
        let now = Arc::new(AtomicI64::new(1_000));
        let store = store_at(now.clone());
        let t = track("e");
        assert_eq!(words_key(&t), "lyrics-words:v1:ytmusic:e");
        assert_ne!(words_key(&t), key(&t));
        assert!(!words_checked(&store, &t));

        save(&store, &t, Some(&Lyrics::Plain("line".into())));
        mark_no_words(&store, &t);
        assert!(words_checked(&store, &t));
        assert_eq!(load(&store, &t), Some(Some(Lyrics::Plain("line".into()))));

        now.store(1_000 + NO_WORDS_TTL_SECS - 1, Ordering::SeqCst);
        assert!(words_checked(&store, &t));

        now.store(1_000 + NO_WORDS_TTL_SECS, Ordering::SeqCst);
        assert!(!words_checked(&store, &t));
        // The main lyrics entry still lives for its 30-day TTL.
        assert_eq!(load(&store, &t), Some(Some(Lyrics::Plain("line".into()))));
    }

    #[test]
    fn late_line_only_result_does_not_replace_word_timed_lyrics() {
        let store = Store::open_in_memory().unwrap();
        let t = track("late");
        let enriched = Lyrics::Synced(vec![LyricsLine {
            start_ms: 100,
            text: "timed".into(),
            words: vec![flowy_plugin_api::LyricWord {
                start_char: 0,
                end_char: 5,
                start_ms: 100,
                end_ms: 500,
            }],
        }]);

        save(&store, &t, Some(&enriched));
        save(&store, &t, Some(&Lyrics::Plain("late first result".into())));

        assert_eq!(load(&store, &t), Some(Some(enriched)));
    }
}
