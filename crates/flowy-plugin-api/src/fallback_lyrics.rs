use std::sync::Arc;

use async_trait::async_trait;

use crate::{Lyrics, LyricsProvider, ProviderResult, Track};

pub struct FallbackLyrics(pub Arc<dyn LyricsProvider>, pub Arc<dyn LyricsProvider>);

#[async_trait]
impl LyricsProvider for FallbackLyrics {
    fn id(&self) -> &str {
        "fallback"
    }

    async fn lyrics(&self, track: &Track) -> ProviderResult<Option<Lyrics>> {
        Ok(self.lyrics_checked(track).await?.0)
    }

    async fn lyrics_checked(&self, track: &Track) -> ProviderResult<(Option<Lyrics>, bool)> {
        let mut last_error = None;
        let mut got_none = false;
        let mut failed = false;
        for provider in [&self.0, &self.1] {
            match provider.lyrics(track).await {
                Ok(Some(lyrics)) => return Ok((Some(lyrics), true)),
                Ok(None) => got_none = true,
                Err(error) => {
                    failed = true;
                    last_error = Some(error);
                }
            }
        }
        if got_none {
            // One source said "none" but the other could not be asked: not conclusive.
            return Ok((None, !failed));
        }
        match last_error {
            Some(error) => Err(error),
            None => Ok((None, true)),
        }
    }

    async fn word_timed(&self, track: &Track, first: &Lyrics) -> ProviderResult<Option<Lyrics>> {
        let mut last_error = None;
        for provider in [&self.0, &self.1] {
            match provider.word_timed(track, first).await {
                Ok(Some(lyrics)) => return Ok(Some(lyrics)),
                Ok(None) => {}
                Err(error) => last_error = Some(error),
            }
        }
        match last_error {
            Some(error) => Err(error),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;

    use super::*;
    use crate::{ErrorKind, ProviderError};

    struct MockProvider {
        id: &'static str,
        result: ProviderResult<Option<Lyrics>>,
        calls: Arc<Mutex<Vec<&'static str>>>,
    }

    #[async_trait]
    impl LyricsProvider for MockProvider {
        fn id(&self) -> &str {
            self.id
        }

        async fn lyrics(&self, _: &Track) -> ProviderResult<Option<Lyrics>> {
            self.calls.lock().unwrap().push(self.id);
            self.result.clone()
        }
    }

    fn provider(
        id: &'static str,
        result: ProviderResult<Option<Lyrics>>,
        calls: &Arc<Mutex<Vec<&'static str>>>,
    ) -> Arc<dyn LyricsProvider> {
        Arc::new(MockProvider {
            id,
            result,
            calls: calls.clone(),
        })
    }

    fn track() -> Track {
        Track {
            provider: "test".into(),
            id: "track".into(),
            title: "title".into(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        }
    }

    #[tokio::test]
    async fn returns_first_result_in_provider_order() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fallback = FallbackLyrics(
            provider(
                "first",
                Ok(Some(Lyrics::Plain("first lyrics".into()))),
                &calls,
            ),
            provider(
                "second",
                Ok(Some(Lyrics::Plain("second lyrics".into()))),
                &calls,
            ),
        );

        assert_eq!(
            fallback.lyrics(&track()).await.unwrap(),
            Some(Lyrics::Plain("first lyrics".into()))
        );
        assert_eq!(*calls.lock().unwrap(), ["first"]);
    }

    #[tokio::test]
    async fn continues_after_error() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fallback = FallbackLyrics(
            provider(
                "first",
                Err(ProviderError::new(ErrorKind::Network, "offline")),
                &calls,
            ),
            provider("second", Ok(Some(Lyrics::Plain("lyrics".into()))), &calls),
        );

        assert_eq!(
            fallback.lyrics(&track()).await.unwrap(),
            Some(Lyrics::Plain("lyrics".into()))
        );
        assert_eq!(*calls.lock().unwrap(), ["first", "second"]);
    }

    #[tokio::test]
    async fn returns_none_when_both_providers_have_no_lyrics() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fallback = FallbackLyrics(
            provider("first", Ok(None), &calls),
            provider("second", Ok(None), &calls),
        );

        assert_eq!(fallback.lyrics(&track()).await.unwrap(), None);
        assert_eq!(*calls.lock().unwrap(), ["first", "second"]);
    }

    #[tokio::test]
    async fn returns_none_when_first_errors_and_second_has_no_lyrics() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fallback = FallbackLyrics(
            provider(
                "first",
                Err(ProviderError::new(ErrorKind::Network, "offline")),
                &calls,
            ),
            provider("second", Ok(None), &calls),
        );

        assert_eq!(fallback.lyrics(&track()).await.unwrap(), None);
        assert_eq!(*calls.lock().unwrap(), ["first", "second"]);
    }

    #[tokio::test]
    async fn returns_none_when_first_has_no_lyrics_and_second_errors() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fallback = FallbackLyrics(
            provider("first", Ok(None), &calls),
            provider(
                "second",
                Err(ProviderError::new(ErrorKind::Network, "offline")),
                &calls,
            ),
        );

        assert_eq!(fallback.lyrics(&track()).await.unwrap(), None);
        assert_eq!(*calls.lock().unwrap(), ["first", "second"]);
    }

    #[tokio::test]
    async fn returns_error_when_both_providers_error() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fallback = FallbackLyrics(
            provider(
                "first",
                Err(ProviderError::new(ErrorKind::Network, "first failed")),
                &calls,
            ),
            provider(
                "second",
                Err(ProviderError::new(ErrorKind::Timeout, "second failed")),
                &calls,
            ),
        );

        assert_eq!(
            fallback.lyrics(&track()).await.unwrap_err().kind,
            ErrorKind::Timeout
        );
        assert_eq!(*calls.lock().unwrap(), ["first", "second"]);
    }

    #[tokio::test]
    async fn partial_failure_makes_a_missing_result_inconclusive() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let failed = FallbackLyrics(
            provider(
                "first",
                Err(ProviderError::new(ErrorKind::Network, "429")),
                &calls,
            ),
            provider("second", Ok(None), &calls),
        );
        assert_eq!(
            failed.lyrics_checked(&track()).await.unwrap(),
            (None, false)
        );
        let clean = FallbackLyrics(
            provider("first", Ok(None), &calls),
            provider("second", Ok(None), &calls),
        );
        assert_eq!(clean.lyrics_checked(&track()).await.unwrap(), (None, true));
    }

    struct WordMockProvider {
        id: &'static str,
        word_result: ProviderResult<Option<Lyrics>>,
        calls: Arc<Mutex<Vec<&'static str>>>,
    }

    #[async_trait]
    impl LyricsProvider for WordMockProvider {
        fn id(&self) -> &str {
            self.id
        }

        async fn lyrics(&self, _: &Track) -> ProviderResult<Option<Lyrics>> {
            Ok(None)
        }

        async fn word_timed(&self, _: &Track, _: &Lyrics) -> ProviderResult<Option<Lyrics>> {
            self.calls.lock().unwrap().push(self.id);
            self.word_result.clone()
        }
    }

    fn word_provider(
        id: &'static str,
        word_result: ProviderResult<Option<Lyrics>>,
        calls: &Arc<Mutex<Vec<&'static str>>>,
    ) -> Arc<dyn LyricsProvider> {
        Arc::new(WordMockProvider {
            id,
            word_result,
            calls: calls.clone(),
        })
    }

    #[tokio::test]
    async fn word_timed_returns_first_some_and_stops() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let first = Lyrics::Plain("line".into());
        let a = Lyrics::Plain("from-first".into());
        let b = Lyrics::Plain("from-second".into());
        let fallback = FallbackLyrics(
            word_provider("first", Ok(Some(a.clone())), &calls),
            word_provider("second", Ok(Some(b)), &calls),
        );

        assert_eq!(
            fallback.word_timed(&track(), &first).await.unwrap(),
            Some(a)
        );
        assert_eq!(*calls.lock().unwrap(), ["first"]);
    }

    #[tokio::test]
    async fn word_timed_continues_after_none_or_error() {
        let first = Lyrics::Plain("line".into());
        let found = Lyrics::Plain("found".into());

        let calls = Arc::new(Mutex::new(Vec::new()));
        let after_none = FallbackLyrics(
            word_provider("first", Ok(None), &calls),
            word_provider("second", Ok(Some(found.clone())), &calls),
        );
        assert_eq!(
            after_none.word_timed(&track(), &first).await.unwrap(),
            Some(found.clone())
        );
        assert_eq!(*calls.lock().unwrap(), ["first", "second"]);

        let calls = Arc::new(Mutex::new(Vec::new()));
        let after_err = FallbackLyrics(
            word_provider(
                "first",
                Err(ProviderError::new(ErrorKind::Timeout, "slow")),
                &calls,
            ),
            word_provider("second", Ok(Some(found.clone())), &calls),
        );
        assert_eq!(
            after_err.word_timed(&track(), &first).await.unwrap(),
            Some(found)
        );
        assert_eq!(*calls.lock().unwrap(), ["first", "second"]);
    }

    #[tokio::test]
    async fn word_timed_returns_none_only_when_all_return_none() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let first = Lyrics::Plain("line".into());
        let fallback = FallbackLyrics(
            word_provider("first", Ok(None), &calls),
            word_provider("second", Ok(None), &calls),
        );
        assert_eq!(fallback.word_timed(&track(), &first).await.unwrap(), None);
        assert_eq!(*calls.lock().unwrap(), ["first", "second"]);
    }

    #[tokio::test]
    async fn word_timed_returns_error_when_nothing_found_and_any_provider_failed() {
        let first = Lyrics::Plain("line".into());

        let calls = Arc::new(Mutex::new(Vec::new()));
        let first_err = FallbackLyrics(
            word_provider(
                "first",
                Err(ProviderError::new(ErrorKind::Network, "offline")),
                &calls,
            ),
            word_provider("second", Ok(None), &calls),
        );
        assert_eq!(
            first_err
                .word_timed(&track(), &first)
                .await
                .unwrap_err()
                .kind,
            ErrorKind::Network
        );
        assert_eq!(*calls.lock().unwrap(), ["first", "second"]);

        let calls = Arc::new(Mutex::new(Vec::new()));
        let second_err = FallbackLyrics(
            word_provider("first", Ok(None), &calls),
            word_provider(
                "second",
                Err(ProviderError::new(ErrorKind::RateLimited, "429")),
                &calls,
            ),
        );
        assert_eq!(
            second_err
                .word_timed(&track(), &first)
                .await
                .unwrap_err()
                .kind,
            ErrorKind::RateLimited
        );
        assert_eq!(*calls.lock().unwrap(), ["first", "second"]);
    }
}
