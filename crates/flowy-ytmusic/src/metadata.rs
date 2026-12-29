use std::future::Future;
use std::time::Duration;

use async_trait::async_trait;
use flowy_plugin_api::{
    Album, Artist, ArtistSummary, ErrorKind, HomeShelf, Lyrics, LyricsProvider, MediaItem,
    MetadataProvider, Playlist, ProviderError, ProviderResult, ReleasePage, SearchResults, Track,
    with_timeout,
};

use rustypipe::model::{MusicSearchResult, TrackItem};

use crate::mapping::*;
use crate::{PROVIDER_ID, YtMusic, normalize_query};

const TIMEOUT: Duration = Duration::from_secs(10);
const PLAYLIST_TRACK_LIMIT: usize = 200;
/// Upper bound for `extra_pages` in [`YtMusic::search_tracks_more`].
pub const MAX_EXTRA_PAGES: usize = 3;

fn empty_id(what: &str) -> ProviderError {
    ProviderError::new(ErrorKind::NotFound, format!("{what} kimliği boş"))
}

impl YtMusic {
    /// The artist's monthly audience as YouTube Music shows it under the artist name
    /// ("2,3 Mn aylık dinleyici"); `Ok(None)` when the page carries no such figure. The
    /// library's typed artist page has no field for it, so the raw page is read.
    pub async fn artist_monthly_audience(&self, id: &str) -> ProviderResult<Option<u64>> {
        if id.trim().is_empty() {
            return Err(empty_id("sanatçı"));
        }
        let body = serde_json::json!({ "browseId": id });
        let raw = self
            .run(self.query().lang(rustypipe::param::Language::En).raw(
                rustypipe::client::ClientType::DesktopMusic,
                "browse",
                &body,
            ))
            .await?;
        Ok(parse_monthly_audience(&raw))
    }

    /// Doğrulanmış video kimliğini, arama sonuçlarına bağlı kalmadan oynatılabilir parçaya çevirir.
    pub async fn track_by_video_id(&self, id: &str) -> ProviderResult<Track> {
        if id.len() != 11
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(ProviderError::new(
                ErrorKind::NotFound,
                "geçersiz şarkı kimliği",
            ));
        }
        let info = self.run(self.query().video_details(id)).await?;
        if info.id != id {
            return Err(ProviderError::new(
                ErrorKind::NotFound,
                "şarkı kimliği değişti",
            ));
        }
        Ok(Track {
            provider: PROVIDER_ID.into(),
            id: info.id,
            title: info.name,
            artists: vec![flowy_plugin_api::ArtistRef {
                id: Some(info.channel.id),
                name: info.channel.name,
            }],
            album: None,
            duration_ms: None,
            thumbnails: video_thumbnails(id),
            explicit: false,
            view_count: Some(info.view_count),
        })
    }

    /// Kütüphane çerezi varsa kişisel raflar: beğenilenler, kütüphane listeleri ve hesabın
    /// kendi YouTube Music rafları (alınamazsa sessizce atlanır). Oturum
    /// hatasını (çerez süresi doldu) `Err(Auth)` olarak döndürür; `capabilities().library`
    /// de buna göre düşer. Başka hatalarda diğer raf yine döner.
    pub async fn personal_home(&self) -> ProviderResult<Vec<HomeShelf>> {
        let session = self.session();
        if !session.caps().library {
            return Err(ProviderError::new(
                ErrorKind::Auth,
                "kütüphane için YouTube çerezi içe aktarılmalı",
            ));
        }
        let (liked, lists, home) = tokio::join!(
            Box::pin(self.liked_tracks_in(&session)),
            Box::pin(self.library_playlists_in(&session)),
            Box::pin(self.account_home(&session))
        );
        // Biri bitince diğerleri sürerken oturum bitmiş olabilir.
        session.check()?;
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
        shelves.extend(home.unwrap_or_default());
        match first_err {
            Some(e) if e.kind == ErrorKind::Auth => Err(e),
            Some(e) if shelves.is_empty() => Err(e),
            _ => Ok(shelves),
        }
    }

    /// Genel (kişisel olmayan) ana sayfa rafları: yeni çıkan albümler ve bölge listeleri.
    /// İki istek paralel; biri başarısız olursa diğerinin rafları döner.
    pub async fn generic_home(&self) -> ProviderResult<Vec<HomeShelf>> {
        let g = self.generic_home_parts().await?;
        let mut shelves = vec![];
        if !g.popular.is_empty() {
            shelves.push(HomeShelf {
                title: g.popular_title,
                items: g.popular.into_iter().map(MediaItem::Track).collect(),
            });
        }
        shelves.extend(shelf_from_albums(g.new_albums));
        shelves.extend(g.charts);
        Ok(shelves)
    }

    /// Ülkede popüler şarkılar (ilk açılış seçicisinin altında): ülke listeleri, yoksa yedek
    /// arama. Bir istek; yalnız listeler alınamazsa iki istek daha.
    pub async fn popular_tracks(&self) -> ProviderResult<Vec<Track>> {
        let charts = self
            .run(self.query().music_charts(Some(self.country())))
            .await;
        let primary = charts.map(|c| c.top_tracks.iter().map(map_track).collect());
        with_fallback(primary, || Box::pin(self.popular_by_search())).await
    }

    /// Yedek: "<Ülke> top 50" aramasında ilk YouTube Music editör listesinin ilk sayfası.
    async fn popular_by_search(&self) -> ProviderResult<Vec<Track>> {
        let q = crate::region::fallback_query(self.region_code());
        let r = self
            .run(self.query().music_search_playlists(&q, false))
            .await?;
        let Some(p) = r
            .items
            .items
            .iter()
            .find(|p| !p.is_podcast && is_editorial_playlist(p.from_ytm, p.channel.is_some()))
        else {
            return Err(ProviderError::new(
                ErrorKind::NotFound,
                "YouTube Music ülke listesi bulunamadı",
            ));
        };
        let pl = self.run(self.query().music_playlist(&p.id)).await?;
        if !is_editorial_playlist(pl.from_ytm, pl.channel.is_some()) {
            return Err(ProviderError::new(
                ErrorKind::NotFound,
                "YouTube Music ülke listesinin kaynağı doğrulanamadı",
            ));
        }
        Ok(pl
            .tracks
            .items
            .iter()
            .take(POPULAR_LIMIT)
            .map(map_track)
            .collect())
    }

    /// [`YtMusic::generic_home`]'un parçaları ayrı ayrı: yeni çıkanlar (kişisel sıralama
    /// için albüm olarak) ve ülke listeleri rafları. İki istek paralel; yalnız ikisi de
    /// başarısızsa hata döner.
    pub async fn generic_home_parts(&self) -> ProviderResult<GenericHome> {
        let q = self.query();
        let (new, charts) = tokio::join!(
            self.run(q.music_new_albums()),
            self.run(q.music_charts(Some(self.country())))
        );
        let region = self.region_code();
        let place = crate::region::place(region);
        let mut out = GenericHome {
            popular_title: crate::region::popular_title(region),
            ..GenericHome::default()
        };
        let mut first_err = None;
        match new {
            Ok(a) => out.new_albums = a.iter().map(map_album_item).collect(),
            Err(e) => first_err = Some(e),
        }
        let primary = match charts {
            Ok(c) => {
                out.charts = chart_extra_shelves(&c, place);
                Ok(c.top_tracks.iter().map(map_track).collect())
            }
            Err(e) => Err(e),
        };
        match with_fallback(primary, || Box::pin(self.popular_by_search())).await {
            Ok(p) => out.popular = p,
            Err(e) => first_err = first_err.or(Some(e)),
        }
        match first_err {
            Some(e)
                if out.new_albums.is_empty() && out.charts.is_empty() && out.popular.is_empty() =>
            {
                Err(e)
            }
            _ => Ok(out),
        }
    }

    /// Yalnız sanatçı araması (tek istek): ilk açılış seçicisi ve tür tohumları için.
    pub async fn search_artists(&self, q: &str) -> ProviderResult<Vec<ArtistSummary>> {
        let Some(q) = normalize_query(q) else {
            return Ok(vec![]);
        };
        let r = self.run(self.query().music_search_artists(&q)).await?;
        Ok(r.items.items.iter().map(map_artist_item).collect())
    }

    /// Song and video results with extra pages: the first page plus up to `extra_pages`
    /// more of each category (capped at [`MAX_EXTRA_PAGES`]), deduplicated and ranked by relevance with [`merge_ranked`].
    /// Pages are fetched one by one; on a timeout or error the pages already fetched are
    /// kept. A failed category does not fail the other; `Auth` errors take priority.
    pub async fn search_tracks_more(
        &self,
        q: &str,
        extra_pages: usize,
    ) -> ProviderResult<Vec<Track>> {
        let Some(q) = normalize_query(q) else {
            return Ok(vec![]);
        };
        let extra = extra_pages.min(MAX_EXTRA_PAGES);
        let qr = self.query();
        let (songs, videos) = tokio::join!(
            self.paged(&qr, qr.music_search_tracks(&q), extra),
            self.paged(&qr, qr.music_search_videos(&q), extra),
        );
        combine_track_results(&q, songs, videos)
    }

    /// Runs the first page (an error fails) then up to `extra` further pages, one at a time.
    /// A later page error or timeout ends paging and keeps what was fetched.
    async fn paged(
        &self,
        qr: &rustypipe::client::RustyPipeQuery,
        first: impl Future<Output = Result<MusicSearchResult<TrackItem>, rustypipe::error::Error>>,
        extra: usize,
    ) -> ProviderResult<Vec<Track>> {
        let mut r = self.run(first).await?;
        for _ in 0..extra {
            let more = with_timeout(
                TIMEOUT,
                self.guard(async { r.items.extend(qr).await.map_err(|e| map_error(&e)) }),
            )
            .await;
            if !matches!(more, Ok(true)) {
                break;
            }
        }
        Ok(r.items.items.iter().map(map_track).collect())
    }

    async fn run<T>(
        &self,
        f: impl Future<Output = Result<T, rustypipe::error::Error>>,
    ) -> ProviderResult<T> {
        with_timeout(TIMEOUT, async {
            let r = self
                .guard(async { f.await.map_err(|e| map_error(&e)) })
                .await;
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
        // Official "Songs" results come first; entries found only in "Videos" (covers,
        // live, remixes, artist uploads) follow.
        let mut songs = vec![];
        let mut vids = vec![];
        match tracks {
            Ok(r) => {
                any_ok = true;
                songs = r.items.items.iter().map(map_track).collect();
            }
            Err(e) => first_err = Some(pick_error(first_err.take(), e)),
        }
        match videos {
            Ok(r) => {
                any_ok = true;
                vids = r.items.items.iter().map(map_track).collect();
            }
            Err(e) => first_err = Some(pick_error(first_err.take(), e)),
        }
        out.tracks = merge_ranked(&q, songs, vids);
        match albums {
            Ok(r) => {
                any_ok = true;
                out.albums = r.items.items.iter().map(map_album_item).collect();
            }
            Err(e) => first_err = Some(pick_error(first_err.take(), e)),
        }
        match artists {
            Ok(r) => {
                any_ok = true;
                out.artists = r.items.items.iter().map(map_artist_item).collect();
            }
            Err(e) => first_err = Some(pick_error(first_err.take(), e)),
        }
        match playlists {
            Ok(r) => {
                any_ok = true;
                out.playlists = r.items.items.iter().map(map_playlist_item).collect();
            }
            Err(e) => first_err = Some(pick_error(first_err.take(), e)),
        }
        match (any_ok, first_err) {
            (_, Some(e)) if e.kind == ErrorKind::Auth => Err(e),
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

    async fn artist_releases(&self, id: &str, page: Option<&str>) -> ProviderResult<ReleasePage> {
        if id.trim().is_empty() {
            return Err(empty_id("sanatçı"));
        }
        // Tek sayfa ister: kitaplığın hazır yöntemi yüzlerce yayını tek seferde topladığı için
        // zaman sınırını aşıyor. Sonraki sayfalar ilk yanıtın ziyaretçi kimliğini ister.
        let q = self.query().lang(rustypipe::param::Language::En);
        let (visitor, body, name) = match page {
            None => (
                self.run(q.get_visitor_data(false)).await?,
                serde_json::json!({
                    "browseId": format!("MPAD{id}"),
                    "params": RELEASES_NEWEST_FIRST,
                }),
                None,
            ),
            Some(token) => {
                let t = ReleaseToken::parse(token).ok_or_else(|| {
                    ProviderError::new(ErrorKind::Other, "diskografi sayfa anahtarı geçersiz")
                })?;
                (
                    t.visitor,
                    serde_json::json!({ "continuation": t.continuation }),
                    Some(t.artist),
                )
            }
        };
        let raw = self
            .run(q.visitor_data(visitor.clone()).raw(
                rustypipe::client::ClientType::DesktopMusic,
                "browse",
                &body,
            ))
            .await?;
        parse_release_page(&raw, id, &visitor, name.as_deref())
    }

    async fn playlist(&self, id: &str) -> ProviderResult<Playlist> {
        if id.trim().is_empty() {
            return Err(empty_id("çalma listesi"));
        }
        let session = self.session();
        let mut account = false;
        let mut q = session.rp.query();
        let mut first = self.run(q.music_playlist(id)).await;
        // Hesabın gizli listeleri ve kişisel karışımları oturumsuz açılmaz.
        if matches!(&first, Err(e) if !matches!(e.kind, ErrorKind::Network | ErrorKind::Timeout | ErrorKind::RateLimited))
            && session.caps().library
        {
            account = true;
            q = session.rp.query().authenticated();
            first = self.run(q.music_playlist(id)).await;
        }
        let mut p = first?;
        // Sonraki sayfalar en iyi çabayla; hata ilk sayfayı bozmaz.
        let _ = with_timeout(
            TIMEOUT,
            self.guard(async {
                p.tracks
                    .extend_limit(&q, PLAYLIST_TRACK_LIMIT)
                    .await
                    .map_err(|e| map_error(&e))
            }),
        )
        .await;
        if account {
            session.check()?;
        }
        Ok(map_music_playlist(&p, &p.tracks.items))
    }

    async fn home(&self) -> ProviderResult<Vec<HomeShelf>> {
        let mut shelves = Box::pin(self.generic_home()).await?;
        // Oturum hatası `capabilities().library` ile arayüze yansır; ana sayfa yine de
        // anonim raflarla döner.
        if let Ok(p) = self.personal_home().await {
            shelves.splice(0..0, p);
        }
        Ok(shelves)
    }

    async fn radio(&self, seed_track_id: &str) -> ProviderResult<Vec<Track>> {
        self.radio_with(seed_track_id, false).await
    }

    async fn radio_anonymous(&self, seed_track_id: &str) -> ProviderResult<Vec<Track>> {
        self.radio_with(seed_track_id, true).await
    }
}

impl YtMusic {
    /// `anonymous`: without the account, so YouTube does not personalize the radio by the
    /// account's general taste (smart shuffle follows the playlist instead).
    async fn radio_with(&self, seed_track_id: &str, anonymous: bool) -> ProviderResult<Vec<Track>> {
        if seed_track_id.trim().is_empty() {
            return Err(empty_id("şarkı"));
        }
        // A peer-supplied or otherwise odd id never reaches the radio request.
        if !crate::stream::is_valid_video_id(seed_track_id) {
            return Err(ProviderError::new(
                ErrorKind::NotFound,
                "geçersiz YouTube video kimliği",
            ));
        }
        let query = if anonymous {
            self.query().unauthenticated()
        } else {
            self.query()
        };
        let r = self.run(query.music_radio_track(seed_track_id)).await?;
        Ok(r.items.iter().map(map_track).collect())
    }
}

#[async_trait]
impl LyricsProvider for YtMusic {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    async fn lyrics(&self, track: &Track) -> ProviderResult<Option<Lyrics>> {
        if track.provider != PROVIDER_ID {
            return Ok(None);
        }
        if track.id.trim().is_empty() {
            return Ok(None);
        }

        let details = match self.run(self.query().music_details(&track.id)).await {
            Ok(details) => details,
            Err(error) if error.kind == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some(lyrics_id) = details.lyrics_id.as_deref() else {
            return Ok(None);
        };
        if lyrics_id.trim().is_empty() {
            return Ok(None);
        }
        let lyrics = match self.run(self.query().music_lyrics(lyrics_id)).await {
            Ok(lyrics) => lyrics,
            Err(error) if error.kind == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let body = lyrics.body.trim();
        if body.is_empty() {
            return Ok(None);
        }
        let footer = lyrics.footer.trim();
        let text = if footer.is_empty() {
            body.to_owned()
        } else {
            format!("{body}\n\n{footer}")
        };
        Ok(Some(Lyrics::Plain(text)))
    }
}

/// Ülke rafındaki en çok şarkı.
const POPULAR_LIMIT: usize = 50;

fn is_editorial_playlist(from_ytm: bool, has_channel: bool) -> bool {
    from_ytm && !has_channel
}

/// Birincil sonuç boş ya da hatalıysa yedeği dener. Yedek de başarısızsa birincil hata
/// (ya da boş sonuç) döner; yedek yalnız gerektiğinde çağrılır.
pub(crate) async fn with_fallback<T, F, Fut>(
    primary: ProviderResult<Vec<T>>,
    fallback: F,
) -> ProviderResult<Vec<T>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ProviderResult<Vec<T>>>,
{
    match primary {
        Ok(v) if !v.is_empty() => Ok(v),
        Ok(v) => Ok(fallback().await.unwrap_or(v)),
        Err(e) => fallback().await.map_err(|_| e),
    }
}

#[cfg(test)]
mod fallback_tests {
    use super::*;

    fn err() -> ProviderError {
        ProviderError::new(ErrorKind::Network, "liste yok")
    }

    #[test]
    fn editorial_fallback_rejects_user_channels_and_missing_provider_marker() {
        assert!(is_editorial_playlist(true, false));
        assert!(!is_editorial_playlist(true, true));
        assert!(!is_editorial_playlist(false, true));
        assert!(!is_editorial_playlist(false, false));
    }

    #[tokio::test]
    async fn charts_first_then_search_fallback() {
        let called = std::cell::Cell::new(0);
        let fb = |v: ProviderResult<Vec<u8>>| {
            let called = &called;
            move || {
                called.set(called.get() + 1);
                async move { v }
            }
        };
        // Listeler var: yedek çağrılmaz.
        assert_eq!(
            with_fallback(Ok(vec![1]), fb(Ok(vec![9]))).await.unwrap(),
            [1]
        );
        assert_eq!(called.get(), 0);
        // Listeler boş ya da hatalı: yedek.
        assert_eq!(
            with_fallback(Ok(vec![]), fb(Ok(vec![9]))).await.unwrap(),
            [9]
        );
        assert_eq!(
            with_fallback(Err(err()), fb(Ok(vec![9]))).await.unwrap(),
            [9]
        );
        // İkisi de yok: boş sonuç ya da asıl hata.
        assert!(
            with_fallback(Ok(vec![]), fb(Err(err())))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(with_fallback(Err(err()), fb(Err(err()))).await.is_err());
        assert_eq!(called.get(), 4);
    }
}

/// Reads the `monthlyListenerCount` text of a raw YouTube Music artist response.
pub fn parse_monthly_audience(raw: &str) -> Option<u64> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let mut found = None;
    find_monthly(&value, &mut found, 0);
    found.and_then(|text| parse_audience_text(&text))
}

fn find_monthly(v: &serde_json::Value, out: &mut Option<String>, depth: usize) {
    if out.is_some() || depth > 24 {
        return;
    }
    match v {
        serde_json::Value::Object(m) => {
            if let Some(node) = m.get("monthlyListenerCount") {
                let text = node
                    .get("runs")
                    .and_then(|r| r.as_array())
                    .map(|runs| {
                        runs.iter()
                            .filter_map(|r| r.get("text").and_then(|t| t.as_str()))
                            .collect::<String>()
                    })
                    .or_else(|| {
                        node.get("simpleText")
                            .and_then(|t| t.as_str())
                            .map(String::from)
                    });
                if text.is_some() {
                    *out = text;
                    return;
                }
            }
            for child in m.values() {
                find_monthly(child, out, depth + 1);
            }
        }
        serde_json::Value::Array(a) => {
            for child in a {
                find_monthly(child, out, depth + 1);
            }
        }
        _ => {}
    }
}

/// English count text such as "Monthly audience: 27.2M", "951K" or "1,234,567" → count.
/// The request is made in English so that the magnitude letters (K, M, B) and the decimal
/// point are unambiguous. Anything unclear gives `None`; nothing is guessed.
pub fn parse_audience_text(text: &str) -> Option<u64> {
    let text = text.replace(['\u{a0}', '\u{202f}'], " ");
    let lower = text.to_lowercase();
    // Only the "monthly audience/listeners" figure; a label-free number is not trusted.
    if !(lower.contains("monthly") || lower.contains("listener") || lower.contains("audience")) {
        return None;
    }
    let token = text
        .split_whitespace()
        .find(|t| t.starts_with(|c: char| c.is_ascii_digit()))?;
    let split = token
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == ','))
        .unwrap_or(token.len());
    let (num, glued) = token.split_at(split);
    let unit = if glued.is_empty() {
        // "27.2 M": the letter may be the next word.
        let rest = text.split_once(token)?.1.trim_start();
        rest.split_whitespace().next().unwrap_or("")
    } else {
        glued
    };
    let scale: f64 = match unit.to_lowercase().as_str() {
        "k" => 1e3,
        "m" => 1e6,
        "b" => 1e9,
        // "100M+", "250K.": bilinmeyen bitişik ek; sayı tek başına okunursa çok yanlış olur.
        _ if !glued.is_empty() => return None,
        _ => {
            // Plain integer, optionally grouped with commas ("1,234,567").
            let groups: Vec<&str> = num.split(',').collect();
            let valid = !num.contains('.')
                && groups[0].len() <= 3
                && !groups[0].is_empty()
                && groups[1..].iter().all(|g| g.len() == 3);
            return valid.then(|| num.replace(',', "").parse().ok()).flatten();
        }
    };
    if num.contains(',') {
        return None;
    }
    let n: f64 = num.parse().ok()?;
    (n.is_finite() && n >= 0.0).then(|| (n * scale).round() as u64)
}

#[cfg(test)]
mod audience_tests {
    use super::*;

    #[test]
    fn reads_the_english_monthly_audience_text() {
        for (text, want) in [
            ("Monthly audience: 27.2M", Some(27_200_000)),
            ("Monthly audience: 951K", Some(951_000)),
            ("Monthly audience: 5.74M", Some(5_740_000)),
            ("Monthly audience: 1.2B", Some(1_200_000_000)),
            ("1,234,567 monthly listeners", Some(1_234_567)),
            ("Monthly audience: 845", Some(845)),
            ("Monthly audience: 27.2 M", Some(27_200_000)),
            ("27.2M", None),
            ("Monthly audience: 100M+", None),
            ("Monthly audience: 250K.", None),
            ("Aylık kitle: 27,2 Mn", None),
            ("Monthly audience: 12,34", None),
            ("Monthly audience: lots", None),
            ("", None),
        ] {
            assert_eq!(parse_audience_text(text), want, "{text}");
        }
    }

    #[test]
    fn finds_the_count_inside_a_raw_artist_page() {
        let page = r#"{"header":{"musicImmersiveHeaderRenderer":{"title":{"runs":[{"text":"A"}]},
            "monthlyListenerCount":{"runs":[{"text":"Monthly audience: 2.3M"}]}}}}"#;
        assert_eq!(parse_monthly_audience(page), Some(2_300_000));
        assert_eq!(parse_monthly_audience(r#"{"header":{}}"#), None);
        assert_eq!(parse_monthly_audience("not json"), None);
    }
}

/// Bir videonun kapağı kimliğinden türetilir (ağ çağrısı yok). Kimlik geçerli bir YouTube
/// video kimliği değilse (11 karakter `[A-Za-z0-9_-]`) boş döner; adres hiç doğrulanmamış
/// kimlikten kurulmaz.
pub fn video_thumbnails(id: &str) -> Vec<flowy_plugin_api::Thumbnail> {
    if !crate::stream::is_valid_video_id(id) {
        return Vec::new();
    }
    vec![flowy_plugin_api::Thumbnail {
        url: format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
        width: 480,
        height: 360,
    }]
}

#[cfg(test)]
mod thumbnail_tests {
    use super::video_thumbnails;

    #[test]
    fn valid_id_gets_hqdefault() {
        let t = video_thumbnails("dQw4w9WgXcQ");
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].url, "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg");
        assert_eq!((t[0].width, t[0].height), (480, 360));
        assert_eq!(video_thumbnails("a_b-C1d2E3f").len(), 1);
    }

    #[test]
    fn invalid_ids_get_nothing() {
        for bad in [
            "",
            "short",
            "dQw4w9WgXcQ1",
            "../../etc/pa",
            "dQw4w9Wg/cQ",
            "dQw4w9WgXc?",
            "dQw4w9WgXc ",
            "https://evil.example/x.jpg",
            "dQw4w9WgXcQ/../x",
            "dQw4w9WgXcé",
            "dQw4w9Wg\nXc",
        ] {
            assert!(video_thumbnails(bad).is_empty(), "{bad:?}");
        }
    }
}
