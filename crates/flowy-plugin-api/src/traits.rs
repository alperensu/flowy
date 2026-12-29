use async_trait::async_trait;

use crate::error::ProviderResult;
use crate::models::{
    Album, Artist, AudioStream, HomeShelf, Lyrics, Playlist, ReleasePage, SearchResults, Track,
};

#[async_trait]
pub trait MetadataProvider: Send + Sync {
    fn id(&self) -> &str;
    async fn search(&self, q: &str) -> ProviderResult<SearchResults>;
    async fn search_suggestions(&self, q: &str) -> ProviderResult<Vec<String>>;
    async fn album(&self, id: &str) -> ProviderResult<Album>;
    async fn artist(&self, id: &str) -> ProviderResult<Artist>;
    /// One page of everything the artist released. `page` is the `next` value of the page
    /// before it, `None` asks for the first one. Providers without a discography listing need
    /// not override it: the releases on the artist page are returned as a single unordered page.
    async fn artist_releases(&self, id: &str, page: Option<&str>) -> ProviderResult<ReleasePage> {
        if page.is_some() {
            return Ok(ReleasePage::default());
        }
        let artist = self.artist(id).await?;
        let mut releases = artist.albums;
        releases.extend(artist.singles);
        Ok(ReleasePage {
            releases,
            next: None,
            ordered: false,
        })
    }
    async fn playlist(&self, id: &str) -> ProviderResult<Playlist>;
    async fn home(&self) -> ProviderResult<Vec<HomeShelf>>;
    async fn radio(&self, seed_track_id: &str) -> ProviderResult<Vec<Track>>;
    /// The same radio asked without the signed-in account (no personalization by the account's
    /// general taste). Smart shuffle uses this so its picks follow the playlist; providers
    /// without accounts need not override it.
    async fn radio_anonymous(&self, seed_track_id: &str) -> ProviderResult<Vec<Track>> {
        self.radio(seed_track_id).await
    }
}

#[async_trait]
pub trait AudioProvider: Send + Sync {
    fn id(&self) -> &str;
    async fn resolve_streams(&self, track: &Track) -> ProviderResult<Vec<AudioStream>>;
    /// Whether a stream resolved earlier is still worth playing. `false` when the provider has
    /// learned since that such an address is cut short; the caller then resolves again.
    fn stream_usable(&self, _stream: &AudioStream) -> bool {
        true
    }
}

#[async_trait]
pub trait LyricsProvider: Send + Sync {
    fn id(&self) -> &str;
    async fn lyrics(&self, track: &Track) -> ProviderResult<Option<Lyrics>>;

    /// Like [`lyrics`](Self::lyrics), plus whether a missing result is conclusive: `false` when a
    /// source failed, so "no lyrics" may only mean "not reachable". Callers must not remember
    /// an inconclusive "none".
    async fn lyrics_checked(&self, track: &Track) -> ProviderResult<(Option<Lyrics>, bool)> {
        Ok((self.lyrics(track).await?, true))
    }

    /// Looks for a word-timed version of `first` (line-synced or plain lyrics already fetched for
    /// `track`). Providers without word timings need not override it.
    async fn word_timed(&self, _track: &Track, _first: &Lyrics) -> ProviderResult<Option<Lyrics>> {
        Ok(None)
    }
}
