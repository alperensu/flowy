//! Hesabın kendi YouTube Music ana sayfası (`FEmusic_home`): "yeniden dinle", hızlı seçimler,
//! karışımlar. Yalnız çerez oturumuyla okunur; rustypipe bu sayfayı ayrıştırmaz.
//!
//! Tanınmayan raf ve öğeler atlanır; sayfa hiçbir şeyi değiştirmez, hesaba bir şey yazılmaz.

use std::collections::HashSet;
use std::time::Duration;

use flowy_plugin_api::{
    AlbumRef, AlbumSummary, ArtistRef, ArtistSummary, HomeShelf, MediaItem, PlaylistSummary,
    ProviderResult, Thumbnail, Track, with_timeout,
};
use rustypipe::client::ClientType;
use serde_json::{Value, json};

use crate::auth::library_err;
use crate::{PROVIDER_ID, YtMusic};

const HOME_TIMEOUT: Duration = Duration::from_secs(12);
/// İlk sayfa ve en çok iki devamı (her sayfa birkaç raftır).
const MAX_PAGES: usize = 3;
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOKEN_BYTES: usize = 16 * 1024;
const MAX_TEXT_BYTES: usize = 4096;
const MAX_SHELVES: usize = 10;
const MAX_ITEMS: usize = 20;

impl YtMusic {
    /// Hesabın ana sayfa rafları. Devam sayfası alınamazsa eldekiler döner; oturum artık
    /// geçerli değilse (YouTube herkese açık sayfayı verir) boş.
    pub(crate) async fn account_home(&self) -> ProviderResult<Vec<HomeShelf>> {
        let session = self.session_generation();
        let q = self.query().authenticated();
        let mut shelves: Vec<HomeShelf> = Vec::new();
        let mut body = json!({ "browseId": "FEmusic_home" });
        for page in 0..MAX_PAGES {
            self.check_session(session)?;
            let fetched = with_timeout(
                HOME_TIMEOUT,
                self.guard(async {
                    q.raw(ClientType::DesktopMusic, "browse", &body)
                        .await
                        .map_err(|e| library_err(&e))
                }),
            )
            .await;
            let text = match fetched {
                Ok(text) => text,
                Err(e) if page == 0 => return Err(e),
                Err(_) => break,
            };
            let Some((more, next)) = parse_response(&text, MAX_SHELVES - shelves.len()) else {
                break;
            };
            shelves.extend(more);
            match next {
                Some(token) if shelves.len() < MAX_SHELVES => {
                    body = json!({ "continuation": token });
                }
                _ => break,
            }
        }
        self.check_session(session)?;
        Ok(shelves)
    }
}

/// Yanıt oturumsuz mu üretildi: o zaman raflar hesaba ait değildir.
fn signed_out(root: &Value) -> bool {
    root.pointer("/responseContext/mainAppWebResponseContext/loggedOut")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// HTTP sınırına ek olarak bu sayfa için daha küçük bir sınır uygula.
fn parse_response(text: &str, remaining: usize) -> Option<(Vec<HomeShelf>, Option<String>)> {
    if text.len() > MAX_RESPONSE_BYTES {
        return None;
    }
    let root = serde_json::from_str::<Value>(text).ok()?;
    if signed_out(&root) {
        return None;
    }
    Some(parse_page(&root, remaining))
}

/// Bir sayfanın rafları ve sonraki sayfanın belirteci.
fn parse_page(root: &Value, remaining: usize) -> (Vec<HomeShelf>, Option<String>) {
    let Some(list) = root
        .pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer")
        .or_else(|| root.pointer("/continuationContents/sectionListContinuation"))
    else {
        return (Vec::new(), None);
    };
    let shelves = array(list, "/contents")
        .iter()
        .filter_map(|row| shelf(row.get("musicCarouselShelfRenderer")?))
        .take(remaining)
        .collect();
    let next = list
        .pointer("/continuations/0/nextContinuationData/continuation")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty() && token.len() <= MAX_TOKEN_BYTES)
        .map(str::to_string);
    (shelves, next)
}

fn shelf(carousel: &Value) -> Option<HomeShelf> {
    let header = carousel.pointer("/header/musicCarouselShelfBasicHeaderRenderer")?;
    let title = text(header.get("title")?)?;
    let mut seen = HashSet::new();
    let items: Vec<MediaItem> = array(carousel, "/contents")
        .iter()
        .filter_map(item)
        .filter(|item| seen.insert(item_id(item).to_string()))
        .take(MAX_ITEMS)
        .collect();
    (!items.is_empty()).then_some(HomeShelf { title, items })
}

fn item_id(item: &MediaItem) -> &str {
    match item {
        MediaItem::Track(t) => &t.id,
        MediaItem::Album(a) => &a.id,
        MediaItem::Artist(a) => &a.id,
        MediaItem::Playlist(p) => &p.id,
    }
}

fn item(entry: &Value) -> Option<MediaItem> {
    if let Some(card) = entry.get("musicTwoRowItemRenderer") {
        card_item(card)
    } else {
        row_track(entry.get("musicResponsiveListItemRenderer")?).map(MediaItem::Track)
    }
}

/// Kare kart: albüm, sanatçı, liste, karışım ya da şarkı.
fn card_item(card: &Value) -> Option<MediaItem> {
    let title = text(card.get("title")?)?;
    let thumbnails = thumbnails(card, "/thumbnailRenderer");
    let subtitle = array(card, "/subtitle/runs");
    let provider = PROVIDER_ID.to_string();
    let target = card
        .pointer("/title/runs/0/navigationEndpoint")
        .or_else(|| card.get("navigationEndpoint"))?;
    if let Some((id, page)) = browse_target(target) {
        return match page {
            "MUSIC_PAGE_TYPE_ALBUM" => Some(MediaItem::Album(AlbumSummary {
                provider,
                id: id.to_string(),
                title,
                artists: artists(subtitle),
                year: subtitle.iter().find_map(year),
                thumbnails,
                kind: None,
            })),
            "MUSIC_PAGE_TYPE_ARTIST" => Some(MediaItem::Artist(ArtistSummary {
                provider,
                id: id.to_string(),
                name: title,
                thumbnails,
            })),
            "MUSIC_PAGE_TYPE_PLAYLIST" => {
                playlist(id.strip_prefix("VL").unwrap_or(id), title, thumbnails)
            }
            _ => None,
        };
    }
    if let Some(id) = str_at(target, "/watchPlaylistEndpoint/playlistId") {
        return playlist(id, title, thumbnails);
    }
    let id = str_at(target, "/watchEndpoint/videoId")?;
    track(id, title, subtitle, thumbnails, card.get("subtitleBadges")).map(MediaItem::Track)
}

/// Liste görünümlü şarkı ("Hızlı seçimler").
fn row_track(row: &Value) -> Option<Track> {
    let columns = array(row, "/flexColumns");
    let runs = |i: usize| {
        columns
            .get(i)
            .map(|c| array(c, "/musicResponsiveListItemFlexColumnRenderer/text/runs"))
            .unwrap_or_default()
    };
    let name = runs(0).first()?;
    let id = str_at(name, "/navigationEndpoint/watchEndpoint/videoId").or_else(|| {
        str_at(
            row,
            "/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint/watchEndpoint/videoId",
        )
    })?;
    let credits: Vec<Value> = runs(1)
        .iter()
        .take(MAX_ITEMS * 2)
        .chain(runs(2).iter().take(MAX_ITEMS))
        .cloned()
        .collect();
    track(
        id,
        run_text(name)?,
        &credits,
        thumbnails(row, "/thumbnail"),
        row.get("badges"),
    )
}

/// Sanatçısı bilinmeyen şarkı alınmaz: gizlenen sanatçılar ada ve kimliğe göre süzülür.
fn track(
    id: &str,
    title: String,
    credits: &[Value],
    thumbnails: Vec<Thumbnail>,
    badges: Option<&Value>,
) -> Option<Track> {
    let artists = artists(credits);
    if artists.is_empty() || !crate::stream::is_valid_video_id(id) {
        return None;
    }
    let album = credits.iter().find_map(|run| {
        let (id, page) = browse_target(run.get("navigationEndpoint")?)?;
        (page == "MUSIC_PAGE_TYPE_ALBUM").then_some(())?;
        Some(AlbumRef {
            id: id.to_string(),
            name: run_text(run)?,
        })
    });
    let explicit = badges.and_then(Value::as_array).is_some_and(|badges| {
        badges.iter().any(|b| {
            str_at(b, "/musicInlineBadgeRenderer/icon/iconType") == Some("MUSIC_EXPLICIT_BADGE")
        })
    });
    Some(Track {
        provider: PROVIDER_ID.into(),
        id: id.to_string(),
        title,
        artists,
        album,
        duration_ms: None,
        thumbnails,
        explicit,
        view_count: None,
    })
}

fn playlist(id: &str, title: String, thumbnails: Vec<Thumbnail>) -> Option<MediaItem> {
    let known = !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    known.then(|| {
        MediaItem::Playlist(PlaylistSummary {
            provider: PROVIDER_ID.into(),
            id: id.to_string(),
            title,
            owner: None,
            thumbnails,
            track_count: None,
        })
    })
}

/// Künyede sanatçı sayfasına bağlanan adlar.
fn artists(runs: &[Value]) -> Vec<ArtistRef> {
    runs.iter()
        .filter_map(|run| {
            let (id, page) = browse_target(run.get("navigationEndpoint")?)?;
            matches!(
                page,
                "MUSIC_PAGE_TYPE_ARTIST" | "MUSIC_PAGE_TYPE_USER_CHANNEL"
            )
            .then_some(())?;
            Some(ArtistRef {
                id: Some(id.to_string()),
                name: run_text(run)?,
            })
        })
        .take(MAX_ITEMS)
        .collect()
}

/// Bağlantının açtığı sayfanın kimliği ve türü.
fn browse_target(endpoint: &Value) -> Option<(&str, &str)> {
    let browse = endpoint.get("browseEndpoint")?;
    Some((
        str_at(browse, "/browseId").filter(|id| !id.is_empty() && id.len() <= 128)?,
        str_at(
            browse,
            "/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType",
        )?,
    ))
}

fn year(run: &Value) -> Option<u16> {
    let text = run.get("text")?.as_str()?;
    (text.len() == 4).then(|| text.parse().ok()).flatten()
}

fn thumbnails(item: &Value, at: &str) -> Vec<Thumbnail> {
    let path = format!("{at}/musicThumbnailRenderer/thumbnail/thumbnails");
    let size = |t: &Value, key: &str| {
        t.get(key)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0)
    };
    array(item, &path)
        .iter()
        .filter_map(|t| {
            let url = str_at(t, "/url")
                .filter(|url| url.starts_with("https://") && url.len() <= MAX_TEXT_BYTES)?;
            Some(Thumbnail {
                url: url.to_string(),
                width: size(t, "width"),
                height: size(t, "height"),
            })
        })
        .take(MAX_ITEMS)
        .collect()
}

fn text(value: &Value) -> Option<String> {
    let mut joined = String::new();
    for part in array(value, "/runs")
        .iter()
        .filter_map(|run| run.get("text")?.as_str())
    {
        if part.len() > MAX_TEXT_BYTES - joined.len() {
            return None;
        }
        joined.push_str(part);
    }
    let joined = joined.trim();
    (!joined.is_empty()).then(|| joined.to_string())
}

fn run_text(run: &Value) -> Option<String> {
    let text = run.get("text")?.as_str()?.trim();
    (!text.is_empty() && text.len() <= MAX_TEXT_BYTES).then(|| text.to_string())
}

fn str_at<'a>(value: &'a Value, at: &str) -> Option<&'a str> {
    value.pointer(at).and_then(Value::as_str)
}

fn array<'a>(value: &'a Value, at: &str) -> &'a [Value] {
    value
        .pointer(at)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    //! Buradaki yanıtlar uydurmadır; yalnız alan adları gerçek biçimi izler.
    use super::*;

    fn browse(id: &str, page: &str) -> Value {
        json!({"browseEndpoint": {"browseId": id, "browseEndpointContextSupportedConfigs": {
            "browseEndpointContextMusicConfig": {"pageType": page}}}})
    }

    fn artist_run() -> Value {
        json!({"text": "Örnek Sanatçı",
               "navigationEndpoint": browse("UC_ORNEK", "MUSIC_PAGE_TYPE_ARTIST")})
    }

    fn card(title: &str, target: Value, subtitle: Value) -> Value {
        json!({"musicTwoRowItemRenderer": {
            "title": {"runs": [{"text": title}]},
            "navigationEndpoint": target,
            "subtitle": {"runs": subtitle},
            "thumbnailRenderer": {"musicThumbnailRenderer": {"thumbnail": {"thumbnails": [
                {"url": "https://ornek.invalid/a.jpg", "width": 226, "height": 226},
                {"url": "http://ornek.invalid/b.jpg", "width": 1, "height": 1}]}}}
        }})
    }

    fn carousel(title: &str, contents: Vec<Value>) -> Value {
        json!({"musicCarouselShelfRenderer": {
            "header": {"musicCarouselShelfBasicHeaderRenderer": {"title": {"runs": [{"text": title}]}}},
            "contents": contents}})
    }

    fn row(id: &str) -> Value {
        let column = |runs: Value| json!({"musicResponsiveListItemFlexColumnRenderer": {"text": {"runs": runs}}});
        json!({"musicResponsiveListItemRenderer": {
            "flexColumns": [
                column(json!([{"text": "Örnek Şarkı",
                               "navigationEndpoint": {"watchEndpoint": {"videoId": id}}}])),
                column(json!([artist_run(), {"text": " • "}, {"text": "1 B çalma"}])),
                column(json!([{"text": "Örnek Albüm",
                               "navigationEndpoint": browse("MPREb_ORNEK", "MUSIC_PAGE_TYPE_ALBUM")}])),
            ],
            "badges": [{"musicInlineBadgeRenderer": {"icon": {"iconType": "MUSIC_EXPLICIT_BADGE"}}}]
        }})
    }

    #[test]
    fn many_artists_leave_room_for_the_album_column() {
        let mut entry = row("abcdefghij1");
        let row = &mut entry["musicResponsiveListItemRenderer"];
        let runs =
            &mut row["flexColumns"][1]["musicResponsiveListItemFlexColumnRenderer"]["text"]["runs"];
        *runs = Value::Array(vec![artist_run(); MAX_ITEMS * 3]);
        let track = row_track(row).unwrap();
        assert_eq!(track.album.unwrap().id, "MPREb_ORNEK");
    }

    #[test]
    fn home_page_yields_every_known_item_kind() {
        let watch = json!({"watchEndpoint": {"videoId": "abcdefghij1"}});
        let root = json!({"contents": {"singleColumnBrowseResultsRenderer": {"tabs": [{"tabRenderer": {
        "content": {"sectionListRenderer": {
            "contents": [
                carousel("Yeniden dinle", vec![
                    card("Albüm", browse("MPREb_1", "MUSIC_PAGE_TYPE_ALBUM"),
                         json!([{"text": "Albüm"}, {"text": " • "}, artist_run(), {"text": " • "}, {"text": "2024"}])),
                    card("Sanatçı", browse("UC_1", "MUSIC_PAGE_TYPE_ARTIST"), json!([])),
                    card("Liste", browse("VLPL_1", "MUSIC_PAGE_TYPE_PLAYLIST"), json!([])),
                    card("Karışım", json!({"watchPlaylistEndpoint": {"playlistId": "RDTMAK_1"}}), json!([])),
                    card("Şarkı", watch.clone(), json!([artist_run()])),
                    // Aynı şarkı ikinci kez, sanatçısız video, podcast: alınmaz.
                    card("Şarkı", watch, json!([artist_run()])),
                    card("Video", json!({"watchEndpoint": {"videoId": "abcdefghij2"}}), json!([{"text": "Kanal"}])),
                    card("Podcast", browse("MPSP_1", "MUSIC_PAGE_TYPE_PODCAST_SHOW_DETAIL_PAGE"), json!([])),
                ]),
                {"musicTastebuilderShelfRenderer": {}},
                carousel("Boş", vec![json!({"bilinmeyenRenderer": {}})]),
                carousel("Hızlı seçimler", vec![row("abcdefghij3")]),
            ],
            "continuations": [{"nextContinuationData": {"continuation": "ORNEK"}}]
        }}}}]}}});
        let (shelves, next) = parse_page(&root, MAX_SHELVES);
        assert_eq!(next.as_deref(), Some("ORNEK"));
        let titles: Vec<&str> = shelves.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Yeniden dinle", "Hızlı seçimler"]);
        let ids: Vec<&str> = shelves[0].items.iter().map(item_id).collect();
        assert_eq!(ids, ["MPREb_1", "UC_1", "PL_1", "RDTMAK_1", "abcdefghij1"]);
        let MediaItem::Album(album) = &shelves[0].items[0] else {
            panic!("albüm bekleniyordu");
        };
        assert_eq!((album.year, album.artists.len()), (Some(2024), 1));
        assert_eq!(album.thumbnails.len(), 1);
        let MediaItem::Track(track) = &shelves[1].items[0] else {
            panic!("şarkı bekleniyordu");
        };
        assert_eq!(track.artists[0].id.as_deref(), Some("UC_ORNEK"));
        assert_eq!(track.album.as_ref().unwrap().id, "MPREb_ORNEK");
        assert!(track.explicit);
    }

    #[test]
    fn continuation_pages_and_signed_out_answers() {
        let root = json!({"continuationContents": {"sectionListContinuation": {
            "contents": [carousel("Karışımların", vec![row("abcdefghij4")])]}}});
        let (shelves, next) = parse_page(&root, MAX_SHELVES);
        assert_eq!((shelves.len(), next), (1, None));
        assert!(!signed_out(&root));
        assert!(signed_out(&json!({"responseContext": {
            "mainAppWebResponseContext": {"loggedOut": true}}})));
        assert!(
            parse_page(&json!({"beklenmeyen": []}), MAX_SHELVES)
                .0
                .is_empty()
        );
    }

    #[test]
    fn signed_out_continuation_stops_before_public_shelves() {
        let mut root = json!({"continuationContents": {"sectionListContinuation": {
            "contents": [carousel("Öneriler", vec![row("abcdefghij4")])],
            "continuations": [{"nextContinuationData": {"continuation": "sonraki"}}]
        }}});
        assert_eq!(parse_response(&root.to_string(), 1).unwrap().0.len(), 1);
        root["responseContext"] = json!({"mainAppWebResponseContext": {"loggedOut": true}});
        assert!(parse_response(&root.to_string(), 1).is_none());
    }

    #[test]
    fn home_response_limits_apply_before_collecting() {
        let mut body = "{}".to_string();
        body.push_str(&" ".repeat(MAX_RESPONSE_BYTES - body.len()));
        assert!(parse_response(&body, MAX_SHELVES).is_some());
        body.push(' ');
        assert!(parse_response(&body, MAX_SHELVES).is_none());

        let items = (0..=MAX_ITEMS).map(|i| row(&format!("{i:011}"))).collect();
        let shelf = carousel("Örnek", items);
        let mut root = json!({"continuationContents": {"sectionListContinuation": {
            "contents": vec![shelf; MAX_SHELVES + 1],
            "continuations": [{"nextContinuationData": {"continuation": "x".repeat(MAX_TOKEN_BYTES)}}]
        }}});
        let (shelves, next) = parse_page(&root, MAX_SHELVES);
        assert_eq!(shelves.len(), MAX_SHELVES);
        assert_eq!(shelves[0].items.len(), MAX_ITEMS);
        assert_eq!(next.unwrap().len(), MAX_TOKEN_BYTES);
        root["continuationContents"]["sectionListContinuation"]["continuations"][0]["nextContinuationData"]
            ["continuation"] = json!("x".repeat(MAX_TOKEN_BYTES + 1));
        let (shelves, next) = parse_page(&root, 1);
        assert_eq!(shelves.len(), 1);
        assert!(next.is_none());
        assert!(
            text(&json!({"runs": [{"text": "a".repeat(MAX_TEXT_BYTES)}, {"text": "b"}]})).is_none()
        );
    }
}
