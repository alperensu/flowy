//! Hand-written synthetic fixtures based on the documented renderer and continuation
//! shapes. No authenticated YouTube response or personal data is used.

use super::*;
use std::cell::Cell;

fn library_fixture() -> Value {
    json!({
        "contents": {"tvBrowseRenderer": {"content": {"sectionListRenderer": {"contents": [
            {"shelfRenderer": {"content": {"gridRenderer": {"items": [
                {"tileRenderer": {
                    "contentType": "TILE_CONTENT_TYPE_PLAYLIST",
                    "contentId": "PLsynthetic",
                    "header": {"tileHeaderRenderer": {"thumbnail": {"thumbnails": [
                        {"url":"https://i.ytimg.com/synthetic.jpg", "width":120, "height":90},
                        {"url":"https://127.0.0.1/skip.jpg", "width":120, "height":90}
                    ]}}},
                    "metadata": {"tileMetadataRenderer": {
                        "title": {"runs":[{"text":"Örnek "},{"text":"liste"}]},
                        "lines": [{"lineRenderer": {"items": [
                            {"lineItemRenderer": {"text": {"simpleText": "1.234 video"}}}
                        ]}}]
                    }}
                }},
                {"gridPlaylistRenderer": {"playlistId":"PLsynthetic", "title":{"simpleText":"Duplicate"}}},
                {"tileRenderer": {"onSelectCommand":{"browseEndpoint":{"browseId":"VLPLsecond"}},
                    "title":{"simpleText":"İkinci"}, "videoCount":"0"}},
                {"tileRenderer": {"contentType":"TILE_CONTENT_TYPE_VIDEO", "title":"Video",
                    "onSelectCommand":{"watchEndpoint":{"playlistId":"PLinVideo"}}}},
                {"tileRenderer": {"contentType":"TILE_CONTENT_TYPE_PLAYLIST", "contentId":"invalid?id", "title":"Skip"}},
                {"unknownRenderer": ["ignore", 123, null]}
            ]}}}}
        ]}}}}
    })
}

fn first_page() -> Value {
    json!({
        "metadata": {"playlistMetadataRenderer": {"title":"Örnek liste"}},
        "contents": {"playlistVideoListRenderer": {"contents":[
            {"playlistVideoRenderer": {
                "videoId":"abcdefghij1", "title":{"runs":[{"text":"İlk"}]},
                "shortBylineText":{"runs":[{"text":"Sanatçı"}]},
                "lengthSeconds":"97"
            }},
            {"playlistVideoRenderer": {"videoId":"abcdefghij2", "title":"Atla", "isPlayable":false}},
            {"tileRenderer": {"contentType":"TILE_CONTENT_TYPE_PLAYLIST", "contentId":"PLother", "title":"Atla"}},
            {"continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":"synthetic-one"}}}}
        ]}}
    })
}

fn last_page() -> Value {
    json!({
        "onResponseReceivedActions":[{"appendContinuationItemsAction":{"continuationItems":[
            {"tileRenderer": {
                "contentType":"TILE_CONTENT_TYPE_VIDEO",
                "onSelectCommand":{"watchEndpoint":{"videoId":"abcdefghij3"}},
                "metadata":{"tileMetadataRenderer":{
                    "title":{"simpleText":"İkinci"},
                    "lines":[{"lineRenderer":{"items":[
                        {"lineItemRenderer":{"text":{"simpleText":"Başka Sanatçı"}}},
                        {"lineItemRenderer":{"text":{"simpleText":"1:02:03"}}}
                    ]}}]
                }}
            }},
            {"playlistPanelVideoRenderer": {
                "videoId":"abcdefghij4", "title":{"simpleText":"Üçüncü"},
                "lengthText":{"simpleText":"Geçersiz"}
            }},
            {"playlistVideoRenderer": {"videoId":"bad-id", "title":"Atla"}}
        ]}}]
    })
}

fn page_with_side_shelf() -> Value {
    json!({
        "contents": {
            "playlistVideoListRenderer": {"contents": [
                {"playlistVideoRenderer": {
                    "videoId":"abcdefghij5", "title":"Ana içerik"
                }}
            ]},
            "related": {"shelfRenderer": {"content": {
                "videoRenderer": {"videoId":"abcdefghij6", "title":"Yan raf"}
            }}}
        }
    })
}

fn deadline() -> Instant {
    Instant::now() + PLAYLIST_DEADLINE
}

#[test]
fn extracts_playlists_without_count_guessing_or_video_tile_false_positives() {
    let result = parser::playlists(&library_fixture());
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].id, "PLsynthetic");
    assert_eq!(result[0].title, "Örnek liste");
    assert_eq!(result[0].track_count, Some(1234));
    assert_eq!(result[0].thumbnails.len(), 1);
    assert_eq!(result[0].thumbnails[0].width, 120);
    assert_eq!(result[1].id, "PLsecond");
    assert_eq!(result[1].track_count, Some(0));
    assert!(parser::playlists(&json!({"error": "unknown"})).is_empty());
}

#[test]
fn track_parser_ignores_side_shelf_items() {
    let page = parser::tracks(&page_with_side_shelf(), 10);
    assert_eq!(
        page.items
            .iter()
            .map(|track| track.id.as_str())
            .collect::<Vec<_>>(),
        ["abcdefghij5"]
    );
}

#[test]
fn track_parser_sanitizes_tv_titles_and_artists() {
    let title = format!("A\u{202e}B\u{0007}{}", "x".repeat(305));
    let page = parser::tracks(
        &json!({"playlistVideoListRenderer":{"contents":[
            {"playlistVideoRenderer":{
                "videoId":"abcdefghij7",
                "title":title,
                "shortBylineText":"San\u{202e}atçı\u{0085}"
            }}
        ]}}),
        10,
    );
    assert_eq!(page.items[0].title, format!("AB{}", "x".repeat(298)));
    assert_eq!(page.items[0].artist_line(), "Sanatçı");
}

#[test]
fn library_parser_reads_continuation_token() {
    let page = parser::library_page(&json!({
        "contents":{"gridPlaylistRenderer":{"playlistId":"PLsynthetic","title":"Liste"}},
        "continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":"next"}}}
    }));
    assert_eq!(page.playlists.len(), 1);
    assert_eq!(page.continuation.as_deref(), Some("next"));
}

#[tokio::test]
async fn continuation_appends_tracks_in_order_and_reports_progress() {
    let mut progress = Vec::new();
    let result = collect_playlist(
        &first_page(),
        "PLsynthetic",
        12,
        deadline(),
        |token| async move {
            assert_eq!(token, "synthetic-one");
            Ok(last_page())
        },
        &mut |n| progress.push(n),
    )
    .await
    .unwrap();
    assert!(result.complete);
    assert_eq!(progress, [1, 3]);
    assert_eq!(result.playlist.summary.title, "Örnek liste");
    let tracks = result.playlist.tracks;
    assert_eq!(
        tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        ["abcdefghij1", "abcdefghij3", "abcdefghij4"]
    );
    assert_eq!(tracks[0].artist_line(), "Sanatçı");
    assert_eq!(tracks[0].duration_ms, Some(97_000));
    assert_eq!(tracks[1].artist_line(), "Başka Sanatçı");
    assert_eq!(tracks[1].duration_ms, Some(3_723_000));
    assert_eq!(tracks[2].duration_ms, None);
}

#[tokio::test]
async fn legacy_token_and_cycle_keep_partial_result() {
    let calls = Cell::new(0);
    let result = collect_playlist(
        &first_page(),
        "PLsynthetic",
        12,
        deadline(),
        |token| {
            calls.set(calls.get() + 1);
            std::future::ready(match token.as_str() {
                "synthetic-one" => Ok(json!({
                    "continuationContents": {"gridContinuation": {"items":[],
                        "continuations":[{"nextContinuationData":{"continuation":"synthetic-two"}}]
                    }}
                })),
                "synthetic-two" => Ok(json!({
                    "continuationContents": {"playlistVideoListContinuation": {"contents":[],
                        "continuations":[{"nextContinuationData":{"continuation":"synthetic-one"}}]
                    }}
                })),
                _ => unreachable!(),
            })
        },
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(calls.get(), 2);
    assert!(!result.complete);
    assert_eq!(result.playlist.tracks.len(), 1);
}

#[tokio::test]
async fn cap_is_enforced_even_for_an_oversized_single_page() {
    let rows: Vec<_> = (0..MAX_ITEMS + 2)
        .map(|i| json!({"playlistVideoRenderer":{"videoId": format!("s{i:010}"), "title":"Örnek"}}))
        .collect();
    let result = collect_playlist(
        &json!({"playlistVideoListRenderer":{"contents":rows}}),
        "PLsynthetic",
        MAX_ITEMS + 5,
        deadline(),
        |_| async { panic!("No continuation expected") },
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(result.playlist.tracks.len(), MAX_ITEMS);
    assert!(!result.complete);
}

#[tokio::test]
async fn missing_items_are_typed_and_later_network_errors_keep_items() {
    let error = collect_playlist(
        &json!({"unknownRenderer":{}}),
        "LM",
        20,
        deadline(),
        |_| async { panic!("No continuation expected") },
        &mut |_| {},
    )
    .await
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::NotFound);

    let partial = collect_playlist(
        &first_page(),
        "LL",
        20,
        deadline(),
        |_| async { Err(ProviderError::new(ErrorKind::Network, "synthetic")) },
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(partial.playlist.tracks.len(), 1);
    assert!(!partial.complete);

    let denied = collect_playlist(
        &first_page(),
        "LL",
        20,
        deadline(),
        |_| async { Err(auth_error()) },
        &mut |_| {},
    )
    .await
    .unwrap_err();
    assert_eq!(denied.kind, ErrorKind::Auth);
}

#[test]
fn liked_video_fallback_only_accepts_missing_or_unsupported_errors() {
    assert!(liked_fallback_error(&ProviderError::new(
        ErrorKind::NotFound,
        "synthetic"
    )));
    assert!(liked_fallback_error(&ProviderError::new(
        ErrorKind::Unavailable,
        "synthetic"
    )));
    for kind in [
        ErrorKind::Network,
        ErrorKind::Timeout,
        ErrorKind::RateLimited,
    ] {
        assert!(!liked_fallback_error(&ProviderError::new(
            kind,
            "synthetic"
        )));
    }
}

#[cfg(debug_assertions)]
#[test]
fn diagnostic_only_collects_allowlisted_shape_names() {
    let mut seen = Default::default();
    parser::collect_shapes(
        &json!({"tileRenderer":{"title":"synthetic"}, "sensitiveValue":"ignore", "arbitraryRenderer":{}}),
        &mut seen,
    );
    assert_eq!(seen.into_iter().collect::<Vec<_>>(), ["tileRenderer"]);
}
