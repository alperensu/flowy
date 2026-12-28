//! Shape-tolerant parsing for TV browse. Renderer keys and endpoint fields are allowlisted.

use std::collections::HashSet;

use flowy_plugin_api::{ArtistRef, PlaylistSummary, Thumbnail, Track};
use serde_json::Value;

use crate::{PROVIDER_ID, is_valid_video_id};

fn walk<'a>(value: &'a Value, visit: &mut impl FnMut(&str, &'a Value) -> bool) {
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if visit(key, value) {
                    walk(value, visit);
                }
            }
        }
        Value::Array(items) => {
            for value in items {
                walk(value, visit);
            }
        }
        _ => {}
    }
}

fn text(value: &Value) -> Option<String> {
    let text = value
        .as_str()
        .or_else(|| value["simpleText"].as_str())
        .or_else(|| value["content"].as_str())
        .map(str::to_owned)
        .or_else(|| {
            Some(
                value["runs"]
                    .as_array()?
                    .iter()
                    .filter_map(|run| run["text"].as_str())
                    .collect(),
            )
        })?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn text_field(value: &Value, fields: &[&str]) -> Option<String> {
    fields.iter().find_map(|field| text(&value[*field]))
}

fn tile_metadata(item: &Value) -> &Value {
    item.pointer("/metadata/tileMetadataRenderer")
        .or_else(|| item.get("tileMetadataRenderer"))
        .unwrap_or(&item["metadata"])
}

fn tile_lines(item: &Value) -> impl Iterator<Item = String> {
    tile_metadata(item)["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|line| {
            line["lineRenderer"]["items"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .filter_map(|item| text(&item["lineItemRenderer"]["text"]))
}

fn unsigned(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn valid_id(id: &str, max: usize) -> bool {
    !id.is_empty()
        && id.len() <= max
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(super) fn valid_playlist_id(id: &str) -> bool {
    valid_id(id, 128)
}

fn endpoint_field<'a>(item: &'a Value, pointers: &[&str]) -> Option<&'a str> {
    pointers.iter().find_map(|p| item.pointer(p)?.as_str())
}

fn playlist_id<'a>(kind: &str, item: &'a Value) -> Option<&'a str> {
    let browse_id = endpoint_field(
        item,
        &[
            "/onSelectCommand/browseEndpoint/browseId",
            "/navigationEndpoint/browseEndpoint/browseId",
            "/rendererContext/commandContext/onTap/innertubeCommand/browseEndpoint/browseId",
        ],
    )
    .or_else(|| {
        item.pointer("/onSelectCommand/commandExecutorCommand/commands")?
            .as_array()?
            .iter()
            .find_map(|command| command.pointer("/browseEndpoint/browseId")?.as_str())
    })
    .and_then(|id| id.strip_prefix("VL"));
    if matches!(kind, "tileRenderer" | "lockupViewModel") {
        let content_type = item["contentType"].as_str();
        let playlist_type = matches!(
            content_type,
            Some("TILE_CONTENT_TYPE_PLAYLIST" | "LOCKUP_CONTENT_TYPE_PLAYLIST")
        );
        // Another content type still names a playlist when it opens a `VL…` page (albums and
        // podcasts do); videos and channels never do.
        let other_kind = content_type.is_some_and(|kind| {
            ["VIDEO", "SHORT", "CHANNEL"]
                .iter()
                .any(|word| kind.contains(word))
        });
        if !playlist_type && (other_kind || browse_id.is_none()) {
            return None;
        }
    }
    browse_id
        .or_else(|| item["playlistId"].as_str())
        .or_else(|| {
            endpoint_field(
                item,
                &[
                    "/onSelectCommand/watchEndpoint/playlistId",
                    "/onSelectCommand/watchPlaylistEndpoint/playlistId",
                    "/navigationEndpoint/watchEndpoint/playlistId",
                    "/navigationEndpoint/watchPlaylistEndpoint/playlistId",
                ],
            )
        })
        .or_else(|| {
            let id = item["contentId"].as_str()?;
            Some(id.strip_prefix("VL").unwrap_or(id))
        })
        .filter(|id| valid_playlist_id(id))
}

fn count_text(text: &str) -> Option<u32> {
    let text = text.trim();
    // Accept plain numbers and localized groups of three. Decimal abbreviations
    // such as "1.2K" do not express an exact count.
    let end = text
        .find(|c: char| {
            !c.is_ascii_digit() && !matches!(c, '.' | ',' | ' ' | '\u{a0}' | '\u{202f}')
        })
        .unwrap_or(text.len());
    let number = text[..end].trim_end();
    if text[end..].starts_with(|c: char| c.is_alphabetic())
        && !text[..end].ends_with(char::is_whitespace)
    {
        return None;
    }
    let mut groups = number.split(['.', ',', ' ', '\u{a0}', '\u{202f}']);
    let mut value: u32 = groups.next()?.parse().ok()?;
    for group in groups {
        if group.len() != 3 {
            return None;
        }
        value = value.checked_mul(1000)?.checked_add(group.parse().ok()?)?;
    }
    Some(value)
}

fn track_count(item: &Value) -> Option<u32> {
    ["videoCount", "trackCount"]
        .iter()
        .find_map(|key| u32::try_from(unsigned(&item[*key])?).ok())
        .or_else(|| {
            let label = text_field(item, &["videoCountText", "numVideosText", "trackCountText"])?;
            count_text(&label)
        })
        .or_else(|| {
            tile_lines(item).find_map(|line| {
                let unit = line.split_whitespace().last()?.to_lowercase();
                matches!(
                    unit.as_str(),
                    "video"
                        | "videos"
                        | "vidéo"
                        | "vidéos"
                        | "song"
                        | "songs"
                        | "şarkı"
                        | "öğe"
                        | "item"
                        | "items"
                        | "titel"
                        | "canciones"
                        | "canción"
                        | "brani"
                        | "brano"
                )
                .then(|| count_text(&line))
                .flatten()
            })
        })
}

fn thumbnails(item: &Value) -> Vec<Thumbnail> {
    [
        "/thumbnail/thumbnails",
        "/thumbnail/thumbnailRenderer/thumbnail/thumbnails",
        "/header/tileHeaderRenderer/thumbnail/thumbnails",
        "/header/tileHeaderRenderer/thumbnail/thumbnailRenderer/thumbnail/thumbnails",
        "/playlistHeaderBanner/heroPlaylistThumbnailRenderer/thumbnail/thumbnails",
    ]
    .iter()
    .filter_map(|path| item.pointer(path)?.as_array())
    .flatten()
    .filter_map(|thumbnail| {
        let raw = thumbnail["url"].as_str()?;
        let url = url::Url::parse(raw).ok()?;
        let host = url.host_str()?;
        if url.scheme() != "https"
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || !(host.ends_with(".ytimg.com")
                || matches!(
                    host,
                    "www.youtube.com" | "yt3.ggpht.com" | "yt3.googleusercontent.com"
                ))
        {
            return None;
        }
        Some(Thumbnail {
            url: raw.to_owned(),
            width: unsigned(&thumbnail["width"])
                .and_then(|n| n.try_into().ok())
                .unwrap_or(0),
            height: unsigned(&thumbnail["height"])
                .and_then(|n| n.try_into().ok())
                .unwrap_or(0),
        })
    })
    .collect()
}

fn title(item: &Value) -> Option<String> {
    text(&item["title"])
        .or_else(|| text(&tile_metadata(item)["title"]))
        .or_else(|| text(item.pointer("/metadata/lockupMetadataViewModel/title")?))
}

fn owner(item: &Value) -> Option<String> {
    text_field(
        item,
        &[
            "shortBylineText",
            "longBylineText",
            "ownerText",
            "authorText",
            "byline",
        ],
    )
}

fn summary(item: &Value, id: &str) -> Option<PlaylistSummary> {
    Some(PlaylistSummary {
        provider: PROVIDER_ID.to_string(),
        id: id.to_owned(),
        title: title(item)?,
        owner: owner(item),
        thumbnails: thumbnails(item),
        track_count: track_count(item),
    })
}

pub(super) fn playlists(root: &Value) -> Vec<PlaylistSummary> {
    let mut lists = Vec::new();
    let mut seen = HashSet::new();
    walk(root, &mut |key, item| match key {
        "tileRenderer"
        | "gridPlaylistRenderer"
        | "playlistRenderer"
        | "compactPlaylistRenderer"
        | "lockupViewModel" => {
            if let Some(id) = playlist_id(key, item)
                && let Some(list) = summary(item, id)
                && seen.insert(id)
            {
                lists.push(list);
            }
            false
        }
        "videoRenderer" | "playlistVideoRenderer" | "playlistPanelVideoRenderer" => false,
        _ => true,
    });
    lists
}

pub(super) fn playlist_header(root: &Value, id: &str) -> Option<PlaylistSummary> {
    let mut header = None;
    walk(root, &mut |key, item| {
        if header.is_none() && matches!(key, "playlistHeaderRenderer" | "playlistMetadataRenderer")
        {
            header = summary(item, id);
        }
        header.is_none()
    });
    header
}

fn clock_ms(text: &str) -> Option<u64> {
    let mut parts = text.split(':');
    let first: u64 = parts.next()?.parse().ok()?;
    let mut seconds = first;
    let mut n = 1;
    for part in parts.by_ref() {
        if part.len() != 2 || n == 3 {
            return None;
        }
        let part = part.parse::<u64>().ok().filter(|p| *p < 60)?;
        seconds = seconds.checked_mul(60)?.checked_add(part)?;
        n += 1;
    }
    if n < 2 {
        return None;
    }
    seconds.checked_mul(1_000)
}

fn duration(item: &Value) -> Option<u64> {
    unsigned(&item["lengthSeconds"])
        .and_then(|s| s.checked_mul(1_000))
        .or_else(|| clock_ms(&text(&item["lengthText"])?))
        .or_else(|| {
            item["thumbnailOverlays"]
                .as_array()?
                .iter()
                .find_map(|overlay| {
                    clock_ms(&text(
                        overlay.pointer("/thumbnailOverlayTimeStatusRenderer/text")?,
                    )?)
                })
        })
        .or_else(|| tile_lines(item).find_map(|line| clock_ms(&line)))
}

fn track(kind: &str, item: &Value) -> Option<Track> {
    if item["isPlayable"].as_bool() == Some(false)
        || (kind == "tileRenderer"
            && item["contentType"]
                .as_str()
                .is_some_and(|content| content != "TILE_CONTENT_TYPE_VIDEO"))
    {
        return None;
    }
    let id = item["videoId"]
        .as_str()
        .or_else(|| {
            endpoint_field(
                item,
                &[
                    "/onSelectCommand/watchEndpoint/videoId",
                    "/navigationEndpoint/watchEndpoint/videoId",
                ],
            )
        })
        .or_else(|| item["contentId"].as_str())
        .filter(|id| is_valid_video_id(id))?;
    let artist = owner(item).or_else(|| {
        let subtitle =
            text(&tile_metadata(item)["subtitle"]).or_else(|| tile_lines(item).next())?;
        clock_ms(&subtitle).is_none().then_some(subtitle)
    });
    let title = ui_text(&title(item)?);
    if title.is_empty() {
        return None;
    }
    Some(Track {
        provider: PROVIDER_ID.to_string(),
        id: id.to_owned(),
        title,
        artists: artist
            .into_iter()
            .map(|name| ui_text(&name))
            .filter(|name| !name.is_empty())
            .map(|name| ArtistRef { id: None, name })
            .collect(),
        album: None,
        duration_ms: duration(item),
        thumbnails: thumbnails(item),
        explicit: false,
        view_count: None,
    })
}

fn ui_text(value: &str) -> String {
    value
        .chars()
        .filter(|c| {
            !(c.is_control() && *c != '\t')
                && !('\u{202A}'..='\u{202E}').contains(c)
                && !('\u{2066}'..='\u{2069}').contains(c)
                // Invisible marks; ZWJ/ZWNJ stay for emoji and scripts.
                && !matches!(
                    c,
                    '\u{00AD}'
                        | '\u{061C}'
                        | '\u{180E}'
                        | '\u{200B}'
                        | '\u{200E}'
                        | '\u{200F}'
                        | '\u{2060}'..='\u{2064}'
                        | '\u{FEFF}'
                )
        })
        .take(300)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(super) struct TrackPage {
    pub(super) items: Vec<Track>,
    /// Positive evidence of an empty list: a playlist-specific container with an
    /// empty `contents` array, no continuation and no alert/error anywhere.
    pub(super) empty_confirmed: bool,
    pub(super) continuation: Option<String>,
    pub(super) recognized: bool,
    pub(super) truncated: bool,
}

fn continuation(value: &Value, pointers: &[&str]) -> Option<String> {
    endpoint_field(value, pointers)
        .filter(|token| !token.is_empty() && token.len() <= 16 * 1024)
        .map(str::to_owned)
}

pub(super) struct LibraryPage {
    pub(super) playlists: Vec<PlaylistSummary>,
    pub(super) continuation: Option<String>,
}

pub(super) fn library_page(root: &Value) -> LibraryPage {
    let mut page = LibraryPage {
        playlists: playlists(root),
        continuation: None,
    };
    walk(root, &mut |key, item| match key {
        // Shelves without any playlist (history, watch later) must not
        // contribute their continuation to the library paging.
        "shelfRenderer" | "gridRenderer" | "horizontalListRenderer" | "reelShelfRenderer" => {
            !playlists(item).is_empty()
        }
        "continuationItemRenderer" => {
            if page.continuation.is_none() {
                page.continuation = continuation(
                    item,
                    &[
                        "/continuationEndpoint/continuationCommand/token",
                        "/button/buttonRenderer/command/continuationCommand/token",
                    ],
                );
            }
            false
        }
        "nextContinuationData" => {
            if page.continuation.is_none() {
                page.continuation = continuation(item, &["/continuation"]);
            }
            false
        }
        _ => true,
    });
    page
}

/// Whether a playlists-only page was fully understood: no alert, no item that is not a
/// playlist we can read, and either a playlist or an explicitly empty container. Only such
/// a page is evidence that the account has no playlists.
pub(super) fn playlists_page_understood(root: &Value) -> bool {
    if has_alert(root) {
        return false;
    }
    let (mut known, mut unknown, mut empty) = (false, false, false);
    walk(root, &mut |key, item| match key {
        "header" | "metadata" | "microformat" | "responseContext" | "frameworkUpdates" => false,
        "messageRenderer" => false,
        "tileRenderer"
        | "gridPlaylistRenderer"
        | "playlistRenderer"
        | "compactPlaylistRenderer"
        | "lockupViewModel" => {
            if playlist_id(key, item).is_some_and(|id| summary(item, id).is_some()) {
                known = true;
            } else {
                unknown = true;
            }
            false
        }
        "sectionListRenderer"
        | "itemSectionRenderer"
        | "gridRenderer"
        | "horizontalListRenderer"
        | "richGridRenderer" => {
            empty |= ["contents", "items"]
                .iter()
                .filter_map(|field| item[*field].as_array())
                .any(|entries| {
                    entries
                        .iter()
                        .all(|entry| entry.get("messageRenderer").is_some())
                });
            true
        }
        "richItemRenderer" => true,
        // Boş bir bölüm, yanındaki tanınmayan öğenin de boş olduğunu göstermez.
        "contents" | "items" => {
            unknown |= item
                .as_array()
                .into_iter()
                .flatten()
                .any(|entry| !known_renderer(entry));
            true
        }
        "content" => {
            unknown |= !item.is_string() && !known_renderer(item);
            true
        }
        // A page that promises more is not a complete answer.
        "continuationItemRenderer" | "nextContinuationData" => {
            unknown = true;
            false
        }
        _ => {
            unknown |= key.ends_with("VideoRenderer")
                || key.ends_with("ItemRenderer")
                || key.ends_with("ViewModel");
            true
        }
    });
    !unknown && (known || empty)
}

fn known_renderer(entry: &Value) -> bool {
    entry.as_object().is_some_and(|fields| {
        !fields.is_empty()
            && fields.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "tvBrowseRenderer"
                        | "tvSurfaceContentRenderer"
                        | "messageRenderer"
                        | "tileRenderer"
                        | "gridPlaylistRenderer"
                        | "playlistRenderer"
                        | "compactPlaylistRenderer"
                        | "lockupViewModel"
                        | "sectionListRenderer"
                        | "itemSectionRenderer"
                        | "gridRenderer"
                        | "horizontalListRenderer"
                        | "richGridRenderer"
                        | "richItemRenderer"
                        | "shelfRenderer"
                        | "richSectionRenderer"
                        | "twoColumnRenderer"
                        | "tvSecondaryNavRenderer"
                        | "tvSecondaryNavSectionRenderer"
                        | "header"
                        | "metadata"
                )
            })
    })
}

fn has_key(root: &Value, keys: &[&str]) -> bool {
    let mut found = false;
    walk(root, &mut |key, _| {
        found |= keys.contains(&key);
        !found
    });
    found
}

/// Alerts and error objects. A `messageRenderer` is informational (for example
/// "this playlist has no videos") and is not an error.
fn has_alert(root: &Value) -> bool {
    has_key(
        root,
        &[
            "alertRenderer",
            "alertWithButtonRenderer",
            "alerts",
            "error",
            "errors",
        ],
    )
}

/// An alert that carries a sign-in endpoint or a Google sign-in URL. Decided by
/// structure only, never by the localized alert text.
pub(super) fn sign_in_alert(root: &Value) -> bool {
    fn sign_in(value: &Value) -> bool {
        let mut found = false;
        walk(value, &mut |key, item| {
            found |= matches!(key, "signInEndpoint" | "signInCommand")
                || (key == "url"
                    && item
                        .as_str()
                        .and_then(|u| url::Url::parse(u).ok())
                        .is_some_and(|u| u.host_str() == Some("accounts.google.com")));
            !found
        });
        found
    }
    let mut found = false;
    walk(root, &mut |key, item| {
        if matches!(key, "alertRenderer" | "alertWithButtonRenderer" | "alerts") {
            found |= sign_in(item);
            return false;
        }
        !found
    });
    found
}

/// Renderer keys whose items can be tracks.
fn video_items(grid: &Value) -> impl Iterator<Item = (&str, &Value)> {
    grid["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .flatten()
        .map(|(key, item)| (key.as_str(), item))
        .filter(|(key, item)| match *key {
            "playlistVideoRenderer"
            | "playlistPanelVideoRenderer"
            | "gridVideoRenderer"
            | "videoRenderer" => true,
            "tileRenderer" => item["contentType"].as_str() == Some("TILE_CONTENT_TYPE_VIDEO"),
            _ => false,
        })
}

/// Whether an endpoint's playlist id names the requested list. The `VL` browse
/// prefix is ignored, and the liked-music list may answer with the liked-videos id.
fn same_playlist(endpoint_id: &str, id: &str) -> bool {
    let endpoint_id = endpoint_id.strip_prefix("VL").unwrap_or(endpoint_id);
    let id = id.strip_prefix("VL").unwrap_or(id);
    endpoint_id == id || (id == "LM" && endpoint_id == "LL")
}

/// A playlist entry carries a playlist set id, or a position in the requested
/// list; recommended videos and mixes (other playlist ids) do not.
fn playlist_video_item(key: &str, item: &Value, id: &str) -> bool {
    matches!(key, "playlistVideoRenderer" | "playlistPanelVideoRenderer")
        || ["setVideoId", "playlistSetVideoId", "playlistItemData"]
            .iter()
            .any(|field| item.get(*field).is_some())
        || [
            "/onSelectCommand/watchEndpoint",
            "/navigationEndpoint/watchEndpoint",
        ]
        .iter()
        .filter_map(|pointer| item.pointer(pointer))
        .any(|endpoint| {
            endpoint.get("playlistSetVideoId").is_some()
                || (endpoint.get("index").is_some()
                    && endpoint["playlistId"]
                        .as_str()
                        .is_some_and(|list| same_playlist(list, id)))
        })
}

/// A grid is the main section only when it holds playlist entries. Titles are
/// never consulted: they are localized and user playlists may use any name.
fn main_grid(grid: &Value, id: &str) -> bool {
    video_items(grid).any(|(key, item)| playlist_video_item(key, item, id))
}

fn main_playlist_containers<'a>(root: &'a Value, id: &str) -> Vec<&'a Value> {
    fn find<'a>(value: &'a Value, id: &str, containers: &mut Vec<&'a Value>) {
        let Value::Object(fields) = value else {
            if let Value::Array(items) = value {
                for item in items {
                    find(item, id, containers);
                }
            }
            return;
        };
        for (key, value) in fields {
            if matches!(
                key.as_str(),
                "playlistVideoListRenderer"
                    | "playlistVideoListContinuation"
                    | "playlistPanelRenderer"
                    | "playlistPanelContinuation"
                    | "gridContinuation"
                    | "continuationItems"
            ) || (key == "gridRenderer" && main_grid(value, id))
            {
                containers.push(value);
            } else if !matches!(key.as_str(), "horizontalListRenderer" | "reelShelfRenderer") {
                find(value, id, containers);
            }
        }
    }

    let mut containers = Vec::new();
    find(root, id, &mut containers);
    containers
}

/// Whether a grid with video items exists outside the main section. Such a grid
/// failed the playlist-entry check and is never read as the list.
fn has_unmarked_grid(root: &Value) -> bool {
    let mut found = false;
    walk(root, &mut |key, item| match key {
        "gridRenderer" => {
            found |= video_items(item).next().is_some();
            false
        }
        "horizontalListRenderer" | "reelShelfRenderer" => false,
        _ => !found,
    });
    found
}

/// Any item renderer, parsed or not, outside header, metadata and messages.
fn has_item_renderer(root: &Value) -> bool {
    let mut found = false;
    walk(root, &mut |key, _| {
        if matches!(
            key,
            "header"
                | "metadata"
                | "microformat"
                | "responseContext"
                | "frameworkUpdates"
                | "playlistHeaderRenderer"
                | "playlistMetadataRenderer"
                | "messageRenderer"
                | "alerts"
        ) {
            return false;
        }
        found |= matches!(
            key,
            "tileRenderer"
                | "playlistRenderer"
                | "gridPlaylistRenderer"
                | "compactPlaylistRenderer"
                | "nextContinuationData"
        ) || key.ends_with("VideoRenderer")
            || key.ends_with("ItemRenderer")
            || key.ends_with("ViewModel");
        !found
    });
    found
}

/// A playlist-specific container whose `contents` is empty or holds only
/// informational `messageRenderer` entries.
fn explicit_empty_container(root: &Value) -> bool {
    let mut empty = false;
    walk(root, &mut |key, item| {
        if matches!(
            key,
            "playlistVideoListRenderer" | "playlistPanelRenderer" | "playlistVideoListContinuation"
        ) && item["contents"].as_array().is_some_and(|contents| {
            contents
                .iter()
                .all(|entry| entry.get("messageRenderer").is_some())
        }) {
            empty = true;
        }
        !empty
    });
    empty
}

/// A playlist page (header present) that only shows an informational message and
/// holds no item renderer of any kind.
fn header_with_message(root: &Value) -> bool {
    !has_item_renderer(root)
        && has_key(root, &["messageRenderer"])
        && has_key(
            root,
            &["playlistHeaderRenderer", "playlistMetadataRenderer"],
        )
}

pub(super) fn tracks(root: &Value, id: &str, limit: usize) -> TrackPage {
    let mut page = TrackPage {
        items: Vec::new(),
        empty_confirmed: false,
        continuation: None,
        recognized: false,
        truncated: false,
    };
    let mut containers = main_playlist_containers(root, id);
    let fallback = containers.is_empty();
    // Unverified TV shapes: without a main section only loose items outside any
    // shelf or grid are read. A video grid without playlist entries is never the
    // list, so its presence makes the page unsupported (NotFound).
    let sections = !fallback;
    let no_grids = fallback && !has_unmarked_grid(root);
    if no_grids {
        containers.push(root);
    }
    for container in containers {
        page.recognized |= !fallback;
        walk(container, &mut |key, item| match key {
            "playlistVideoRenderer"
            | "playlistPanelVideoRenderer"
            | "videoRenderer"
            | "gridVideoRenderer"
            | "tileRenderer" => {
                if let Some(track) = track(key, item) {
                    if page.items.len() < limit {
                        page.items.push(track);
                    } else {
                        page.truncated = true;
                    }
                }
                false
            }
            "playlistRenderer"
            | "gridPlaylistRenderer"
            | "compactPlaylistRenderer"
            | "lockupViewModel"
            | "horizontalListRenderer"
            | "reelShelfRenderer" => false,
            // Inside the main section a shelf counts only when it wraps a grid.
            "shelfRenderer" => sections && item.pointer("/content/gridRenderer").is_some(),
            "gridRenderer" => sections,
            "continuationItemRenderer" => {
                if page.continuation.is_none() {
                    page.continuation = continuation(
                        item,
                        &[
                            "/continuationEndpoint/continuationCommand/token",
                            "/button/buttonRenderer/command/continuationCommand/token",
                        ],
                    );
                }
                false
            }
            "nextContinuationData" => {
                if page.continuation.is_none() {
                    page.continuation = continuation(item, &["/continuation"]);
                }
                false
            }
            _ => true,
        });
    }
    page.recognized |= page.continuation.is_some() || !page.items.is_empty();
    page.empty_confirmed = page.items.is_empty()
        && page.continuation.is_none()
        && !has_alert(root)
        && if fallback {
            no_grids && header_with_message(root)
        } else {
            explicit_empty_container(root)
        };
    page
}

/// How often each known shape name occurs. Every key is one of our own constants.
pub(super) type Shapes = std::collections::BTreeMap<&'static str, u32>;

/// Counts known JSON shape names. The result can only hold the literals below: an unknown
/// key is dropped and no value (title, id, token, text) is ever copied, so the user may
/// share it from a release build.
pub(super) fn collect_shapes(root: &Value, seen: &mut Shapes) {
    const CONTENT_TYPES: &[&str] = &[
        "TILE_CONTENT_TYPE_PLAYLIST",
        "TILE_CONTENT_TYPE_VIDEO",
        "TILE_CONTENT_TYPE_CHANNEL",
        "TILE_CONTENT_TYPE_SHORTS",
        "LOCKUP_CONTENT_TYPE_PLAYLIST",
        "LOCKUP_CONTENT_TYPE_VIDEO",
        "LOCKUP_CONTENT_TYPE_SHORT",
        "LOCKUP_CONTENT_TYPE_CHANNEL",
        "LOCKUP_CONTENT_TYPE_PODCAST",
        "LOCKUP_CONTENT_TYPE_ALBUM",
    ];
    const PAGES: &[&str] = &[
        "FEmy_youtube",
        "FElibrary",
        "FEplaylist_aggregation",
        "FEmusic_liked_playlists",
        "FEhistory",
    ];
    const SHAPES: &[&str] = &[
        "tvBrowseRenderer",
        "tvSurfaceContentRenderer",
        "tvSurfaceContentContinuation",
        "tvSecondaryNavRenderer",
        "tvSecondaryNavSectionRenderer",
        "richGridRenderer",
        "richItemRenderer",
        "richSectionRenderer",
        "twoColumnRenderer",
        "entityMetadataRenderer",
        "onSelectCommand",
        "commandExecutorCommand",
        "browseEndpoint",
        "watchEndpoint",
        "watchPlaylistEndpoint",
        "gridRadioRenderer",
        "buttonRenderer",
        "reloadContinuationData",
        "lockupMetadataViewModel",
        "singleColumnBrowseResultsRenderer",
        "twoColumnBrowseResultsRenderer",
        "tabRenderer",
        "sectionListRenderer",
        "itemSectionRenderer",
        "gridRenderer",
        "shelfRenderer",
        "horizontalListRenderer",
        "tileRenderer",
        "tileMetadataRenderer",
        "gridPlaylistRenderer",
        "playlistRenderer",
        "compactPlaylistRenderer",
        "lockupViewModel",
        "playlistHeaderRenderer",
        "playlistMetadataRenderer",
        "playlistVideoListRenderer",
        "playlistVideoListContinuation",
        "playlistVideoRenderer",
        "playlistPanelRenderer",
        "playlistPanelContinuation",
        "playlistPanelVideoRenderer",
        "videoRenderer",
        "gridVideoRenderer",
        "gridContinuation",
        "continuationItemRenderer",
        "nextContinuationData",
        "continuationContents",
        "onResponseReceivedActions",
        "onResponseReceivedEndpoints",
        "appendContinuationItemsAction",
        "reloadContinuationItemsCommand",
        "alertRenderer",
        "alertWithButtonRenderer",
        "messageRenderer",
        "error",
    ];
    let mut count = |name: &'static str| {
        let n = seen.entry(name).or_insert(0);
        *n = n.saturating_add(1);
    };
    let known = |list: &'static [&'static str], value: &str| {
        list.iter().copied().find(|name| *name == value)
    };
    walk(root, &mut |key, item| {
        if let Some(name) = known(SHAPES, key) {
            count(name);
        }
        match (key, item.as_str()) {
            ("contentType", Some(value)) => {
                count(known(CONTENT_TYPES, value).unwrap_or("contentType:other"));
            }
            ("browseId", Some(value)) => count(if value.starts_with("VL") {
                "browseId:VL"
            } else {
                known(PAGES, value).unwrap_or("browseId:other")
            }),
            _ => {}
        }
        true
    });
}
