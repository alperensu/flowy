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
}
