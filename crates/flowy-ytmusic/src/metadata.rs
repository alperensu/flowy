use std::future::Future;
use std::time::Duration;

use async_trait::async_trait;
use flowy_plugin_api::{
    Album, Artist, ErrorKind, HomeShelf, MediaItem, MetadataProvider, Playlist, ProviderError,
    ProviderResult, SearchResults, Track, with_timeout,
};

use crate::mapping::*;
use crate::{PROVIDER_ID, YtMusic, normalize_query};

const TIMEOUT: Duration = Duration::from_secs(10);
const PLAYLIST_TRACK_LIMIT: usize = 200;

fn empty_id(what: &str) -> ProviderError {
    ProviderError::new(ErrorKind::NotFound, format!("{what} kimliği boş"))
}

impl YtMusic {
    /// Kütüphane çerezi varsa kişisel raflar (beğenilenler, kütüphane listeleri). Oturum
    /// hatasını (çerez süresi doldu) `Err(Auth)` olarak döndürür; `capabilities().library`
    /// de buna göre düşer. Başka hatalarda diğer raf yine döner.
    pub async fn personal_home(&self) -> ProviderResult<Vec<HomeShelf>> {
        if !self.capabilities().library {
            return Err(ProviderError::new(
                ErrorKind::Auth,
                "kütüphane için YouTube çerezi içe aktarılmalı",
            ));
        }
        let (liked, lists) = tokio::join!(self.liked_tracks(), self.library_playlists());
        let mut shelves = vec![];
        let mut first_err = None;
        match liked {
            Ok(p) if !p.tracks.is_empty() => shelves.push(HomeShelf {
                title: "Beğendiğin şarkılar".into(),
                items: p
                    .tracks
                    .into_iter()
                    .take(20)
                    .map(MediaItem::Track)
                    .collect(),
            }),
            Ok(_) => {}
            Err(e) => first_err = Some(e),
        }
        match lists {
            Ok(l) if !l.is_empty() => shelves.push(HomeShelf {
                title: "Kütüphanendeki listeler".into(),
                items: l.into_iter().take(20).map(MediaItem::Playlist).collect(),
            }),
            Ok(_) => {}
            Err(e) => first_err = first_err.or(Some(e)),
        }
        match first_err {
            Some(e) if e.kind == ErrorKind::Auth => Err(e),
            Some(e) if shelves.is_empty() => Err(e),
            _ => Ok(shelves),
        }
    }

    /// Şarkı + video sonuçlarının ek sayfaları: ilk sayfaya ek olarak her kategoriden
    /// en fazla `extra_pages` sayfa daha çeker ve [`merge_tracks`] ile birleştirir.
    /// Bir kategori başarısız olursa diğeri yine döner; ikisi de başarısızsa hata.
    pub async fn search_tracks_more(
        &self,
        q: &str,
        extra_pages: usize,
    ) -> ProviderResult<Vec<Track>> {
        let Some(q) = normalize_query(q) else {
            return Ok(vec![]);
        };
        let qr = self.query();
        let songs = async {
            let mut r = qr.music_search_tracks(&q).await?;
            r.items.extend_pages(&qr, extra_pages).await?;
            Ok(r.items.items)
        };
        let videos = async {
            let mut r = qr.music_search_videos(&q).await?;
            r.items.extend_pages(&qr, extra_pages).await?;
            Ok(r.items.items)
        };
        let (songs, videos) = tokio::join!(self.run(songs), self.run(videos));
        match (songs, videos) {
            (Err(e), Err(_)) => Err(e),
            (s, v) => Ok(merge_tracks(
                s.map(|i| i.iter().map(map_track).collect())
                    .unwrap_or_default(),
                v.map(|i| i.iter().map(map_track).collect())
                    .unwrap_or_default(),
            )),
        }
    }

    async fn run<T>(
        &self,
        f: impl Future<Output = Result<T, rustypipe::error::Error>>,
    ) -> ProviderResult<T> {
        with_timeout(TIMEOUT, async {
            let r = f.await.map_err(|e| map_error(&e));
            self.remember_visitor().await;
            r
        })
        .await
    }
}

#[async_trait]
impl MetadataProvider for YtMusic {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    async fn search(&self, q: &str) -> ProviderResult<SearchResults> {
        let Some(q) = normalize_query(q) else {
            return Ok(map_search(&[]));
        };
        // Karışık arama sonuçları şarkı/albüm/sanatçı dengesiz geldiği için türe göre
        // ayrı filtreli aramalar paralel yapılır; biri başarısız olursa diğerleri korunur.
        let qr = self.query();
        let (tracks, videos, albums, artists, playlists) = tokio::join!(
            self.run(qr.music_search_tracks(&q)),
            self.run(qr.music_search_videos(&q)),
            self.run(qr.music_search_albums(&q)),
            self.run(qr.music_search_artists(&q)),
            self.run(qr.music_search_playlists(&q, false)),
        );
        let mut out = map_search(&[]);
        let mut first_err = None;
        let mut any_ok = false;
        // Resmî "Şarkılar" kategorisi önce; yalnızca "Videolar"da bulunan kayıtlar
        // (cover, canlı, remiks, sanatçı yüklemesi) ardından eklenir.
        let mut songs = vec![];
        let mut vids = vec![];
        match tracks {
            Ok(r) => {
                any_ok = true;
                songs = r.items.items.iter().map(map_track).collect();
            }
            Err(e) => first_err = Some(e),
        }
        match videos {
            Ok(r) => {
                any_ok = true;
                vids = r.items.items.iter().map(map_track).collect();
            }
            Err(e) => first_err = first_err.or(Some(e)),
        }
        out.tracks = merge_tracks(songs, vids);
        match albums {
            Ok(r) => {
                any_ok = true;
                out.albums = r.items.items.iter().map(map_album_item).collect();
            }
            Err(e) => first_err = first_err.or(Some(e)),
        }
        match artists {
            Ok(r) => {
                any_ok = true;
                out.artists = r.items.items.iter().map(map_artist_item).collect();
            }
            Err(e) => first_err = first_err.or(Some(e)),
        }
        match playlists {
            Ok(r) => {
                any_ok = true;
                out.playlists = r.items.items.iter().map(map_playlist_item).collect();
            }
            Err(e) => first_err = first_err.or(Some(e)),
        }
        match (any_ok, first_err) {
            (false, Some(e)) => Err(e),
            _ => Ok(out),
        }
    }

    async fn search_suggestions(&self, q: &str) -> ProviderResult<Vec<String>> {
        let Some(q) = normalize_query(q) else {
            return Ok(vec![]);
        };
        let r = self.run(self.query().music_search_suggestion(&q)).await?;
        Ok(suggestion_terms(&r))
    }

    async fn album(&self, id: &str) -> ProviderResult<Album> {
        if id.trim().is_empty() {
            return Err(empty_id("albüm"));
        }
        let a = self.run(self.query().music_album(id)).await?;
        Ok(map_music_album(&a))
    }

    async fn artist(&self, id: &str) -> ProviderResult<Artist> {
        if id.trim().is_empty() {
            return Err(empty_id("sanatçı"));
        }
        let a = self.run(self.query().music_artist(id, false)).await?;
        Ok(map_music_artist(&a))
    }

    async fn playlist(&self, id: &str) -> ProviderResult<Playlist> {
        if id.trim().is_empty() {
            return Err(empty_id("çalma listesi"));
        }
        let q = self.query();
        let mut p = self.run(q.music_playlist(id)).await?;
        // Sonraki sayfalar en iyi çabayla; hata ilk sayfayı bozmaz.
        let _ = with_timeout(TIMEOUT, async {
            p.tracks
                .extend_limit(&q, PLAYLIST_TRACK_LIMIT)
                .await
                .map_err(|e| map_error(&e))
        })
        .await;
        Ok(map_music_playlist(&p, &p.tracks.items))
    }

    async fn home(&self) -> ProviderResult<Vec<HomeShelf>> {
        let q = self.query();
        let (new, charts) = tokio::join!(
            self.run(q.music_new_albums()),
            self.run(q.music_charts(Some(self.country())))
        );
        let mut shelves = vec![];
        let mut first_err = None;
        match new {
            Ok(a) => shelves.extend(shelf_new_albums(&a)),
            Err(e) => first_err = Some(e),
        }
        match charts {
            Ok(c) => shelves.extend(shelves_from_charts(&c)),
            Err(e) => first_err = first_err.or(Some(e)),
        }
        match (shelves.is_empty(), first_err) {
            (true, Some(e)) => Err(e),
            _ => {
                // Oturum hatası `capabilities().library` ile arayüze yansır; ana sayfa
                // yine de anonim raflarla döner.
                if let Ok(p) = self.personal_home().await {
                    shelves.splice(0..0, p);
                }
                Ok(shelves)
            }
        }
    }

    async fn radio(&self, seed_track_id: &str) -> ProviderResult<Vec<Track>> {
        if seed_track_id.trim().is_empty() {
            return Err(empty_id("şarkı"));
        }
        let r = self
            .run(self.query().music_radio_track(seed_track_id))
            .await?;
        Ok(r.items.iter().map(map_track).collect())
    }
}
