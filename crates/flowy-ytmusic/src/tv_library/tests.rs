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
    let page = parser::tracks(&page_with_side_shelf(), "PLsynthetic", 10);
    assert_eq!(
        page.items
            .iter()
            .map(|track| track.id.as_str())
            .collect::<Vec<_>>(),
        ["abcdefghij5"]
    );
}

fn video_tile(id: &str, title: &str) -> Value {
    json!({"tileRenderer": {
        "contentType":"TILE_CONTENT_TYPE_VIDEO",
        "onSelectCommand":{"watchEndpoint":{"videoId":id}},
        "metadata":{"tileMetadataRenderer":{"title":{"simpleText":title}}}
    }})
}

fn ids(page: &parser::TrackPage) -> Vec<&str> {
    page.items.iter().map(|t| t.id.as_str()).collect()
}

#[test]
fn fallback_reads_only_loose_items_and_rejects_unmarked_grids() {
    // No main section and no grid: loose items outside shelves are read.
    let page = parser::tracks(
        &json!({"contents":{"tvBrowseRenderer":{"content":{"sectionListRenderer":{"contents":[
            {"itemSectionRenderer":{"contents":[
                video_tile("abcdefghij1", "Bir"),
                video_tile("abcdefghij2", "İki"),
                {"continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":"next"}}}}
            ]}},
            {"shelfRenderer":{"content":{"horizontalListRenderer":{"items":[
                video_tile("abcdefghij3", "Yan")
            ]}}}},
            {"shelfRenderer":{"content":{"videoRenderer":{"videoId":"abcdefghij4","title":"Yan"}}}},
            {"reelShelfRenderer":{"items":[video_tile("abcdefghij5", "Yan")]}}
        ]}}}}}),
        "PLsynthetic",
        10,
    );
    assert_eq!(ids(&page), ["abcdefghij1", "abcdefghij2"]);
    assert_eq!(page.continuation.as_deref(), Some("next"));
    assert!(page.recognized);
    // Nothing recognizable in the fallback walk stays unrecognized.
    assert!(
        !parser::tracks(
            &json!({"shelfRenderer":{"content":{"horizontalListRenderer":{"items":[
        video_tile("abcdefghij3", "Yan")]}}}}),
            "PLsynthetic",
            10
        )
        .recognized
    );
}

#[test]
fn track_parser_reads_shelf_and_grid_inside_main_container() {
    let page = parser::tracks(
        &json!({"contents":{"playlistVideoListRenderer":{"contents":[
            {"shelfRenderer":{"content":{"gridRenderer":{"items":[video_tile("abcdefghij1", "Bir")]}}}},
            {"gridRenderer":{"items":[video_tile("abcdefghij2", "İki")]}},
            {"shelfRenderer":{"content":{"horizontalListRenderer":{"items":[video_tile("abcdefghij3", "Yan")]}}}}
        ]}}}),
        "PLsynthetic",
        10,
    );
    assert_eq!(ids(&page), ["abcdefghij1", "abcdefghij2"]);
}

#[test]
fn library_continuation_ignores_shelves_without_playlists() {
    let page = parser::library_page(&json!({"sectionListRenderer":{"contents":[
        {"shelfRenderer":{"content":{"gridRenderer":{"items":[
            video_tile("abcdefghij1", "Geçmiş"),
            {"continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":"history"}}}}
        ]}}}},
        {"shelfRenderer":{"content":{"gridRenderer":{"items":[
            {"tileRenderer":{"contentType":"TILE_CONTENT_TYPE_PLAYLIST","contentId":"PLone","title":"Bir"}},
            {"continuationItemRenderer":{"continuationEndpoint":{"continuationCommand":{"token":"lists"}}}}
        ]}}}}
    ]}}));
    assert_eq!(page.continuation.as_deref(), Some("lists"));
    assert_eq!(page.playlists.len(), 1);
}

fn library_page_with(id: &str, token: Option<&str>) -> Value {
    let mut items = vec![json!({"tileRenderer": {
        "contentType":"TILE_CONTENT_TYPE_PLAYLIST", "contentId": id, "title": id
    }})];
    if let Some(token) = token {
        items.push(json!({"continuationItemRenderer":{"continuationEndpoint":{
            "continuationCommand":{"token":token}}}}));
    }
    json!({"shelfRenderer":{"content":{"gridRenderer":{"items":items}}}})
}

#[tokio::test]
async fn likes_alone_do_not_mask_continuation_failures() {
    for id in LIKED_IDS {
        for kind in [
            ErrorKind::Network,
            ErrorKind::Timeout,
            ErrorKind::RateLimited,
        ] {
            let result = read_library(
                deadline(),
                |page| async move {
                    match page {
                        Page::Browse(name) if name == "FEplaylist_aggregation" => {
                            Ok(library_page_with(id, Some("t1")))
                        }
                        Page::Browse(_) => Err(synthetic_error(ErrorKind::NotFound)),
                        Page::Continuation(_) => Err(synthetic_error(kind)),
                    }
                },
                String::new,
            )
            .await;
            assert_eq!(result.unwrap_err().kind, kind);
        }
        let timeout = collect_library(&library_page_with(id, Some("t1")), Instant::now(), |_| {
            std::future::pending()
        })
        .await;
        assert_eq!(timeout.unwrap_err().kind, ErrorKind::Timeout);
    }
    let limited = read_pages([
        Ok(library_page_with("LL", None)),
        Err(synthetic_error(ErrorKind::RateLimited)),
        Ok(empty_page()),
    ])
    .await;
    assert_eq!(limited.unwrap_err().kind, ErrorKind::RateLimited);
}

#[tokio::test]
async fn library_keeps_lists_after_a_later_error_and_names_the_reason() {
    let (lists, reason) = collect_library(
        &library_page_with("PLone", Some("t1")),
        deadline(),
        |_| async { Err(ProviderError::new(ErrorKind::Network, "synthetic")) },
    )
    .await
    .unwrap();
    assert_eq!(lists.len(), 1);
    assert_eq!(reason, Some(LIBRARY_ERROR_MESSAGE));

    let (lists, reason) = collect_library(
        &library_page_with("PLone", Some("t1")),
        deadline(),
        |_| async { Ok(library_page_with("PLtwo", None)) },
    )
    .await
    .unwrap();
    assert_eq!(lists.len(), 2);
    assert_eq!(reason, None);

    let (_, reason) = collect_library(
        &library_page_with("PLone", Some("t1")),
        deadline(),
        |_| async { Ok(library_page_with("PLone", Some("t1"))) },
    )
    .await
    .unwrap();
    // The same lists again: the end of the library, not a limit.
    assert_eq!(reason, None);

    let denied = collect_library(
        &library_page_with("PLone", Some("t1")),
        deadline(),
        |_| async { Err(auth_error()) },
    )
    .await
    .unwrap_err();
    assert_eq!(denied.kind, ErrorKind::Auth);
}

#[tokio::test]
async fn only_an_explicitly_empty_container_is_an_empty_list() {
    async fn run(value: Value) -> ProviderResult<FullPlaylist> {
        collect_playlist(
            &value,
            "LM",
            20,
            deadline(),
            |_| async { panic!("No continuation expected") },
            &mut |_| {},
        )
        .await
    }
    let empty = run(json!({"contents":{"playlistVideoListRenderer":{"contents":[]}}}))
        .await
        .unwrap();
    assert!(empty.playlist.tracks.is_empty());
    assert!(empty.complete);

    let alert = run(json!({
        "alerts":[{"alertRenderer":{"type":"ERROR"}}],
        "contents":{"playlistVideoListRenderer":{"contents":[]}}
    }))
    .await
    .unwrap_err();
    assert_eq!(alert.kind, ErrorKind::NotFound);
    assert!(liked_fallback_error(&alert));

    let lockup = run(json!({"contents":{"playlistVideoListRenderer":{"contents":[
        {"lockupViewModel":{"contentId":"abcdefghij1"}}
    ]}}}))
    .await
    .unwrap_err();
    assert_eq!(lockup.kind, ErrorKind::NotFound);
}

fn playlist_tile(id: &str, title: &str, index: u32) -> Value {
    json!({"tileRenderer": {
        "contentType":"TILE_CONTENT_TYPE_VIDEO",
        "onSelectCommand":{"watchEndpoint":{"videoId":id, "playlistId":"PLmine", "index":index}},
        "metadata":{"tileMetadataRenderer":{"title":{"simpleText":title}}}
    }})
}

fn shelf(title: &str, items: Vec<Value>) -> Value {
    json!({"shelfRenderer":{
        "headerRenderer":{"shelfHeaderRenderer":{"title":{"simpleText":title}}},
        "content":{"gridRenderer":{"items":items}}
    }})
}

#[test]
fn shelves_are_chosen_by_structure_not_by_title() {
    // A user playlist named "Önerilenler" next to a related-videos shelf: the
    // playlist entries carry a playlist position, the related videos do not.
    let page = parser::tracks(
        &json!({"contents":{"tvBrowseRenderer":{"content":{"sectionListRenderer":{"contents":[
            shelf("Önerilenler", vec![
                playlist_tile("abcdefghij1", "Bir", 0),
                playlist_tile("abcdefghij2", "İki", 1),
            ]),
            shelf("İlgili videolar", vec![video_tile("abcdefghij3", "Yan")]),
            {"shelfRenderer":{"content":{"gridRenderer":{"items":[
                {"tileRenderer":{"contentType":"TILE_CONTENT_TYPE_PLAYLIST","contentId":"PLx","title":"Liste"}}
            ]}}}}
        ]}}}}}),
        "PLmine",
        10,
    );
    assert_eq!(ids(&page), ["abcdefghij1", "abcdefghij2"]);
    assert!(page.recognized);

    // The same related shelf beside a playlist container stays out.
    let page = parser::tracks(
        &json!({"contents":[
            {"playlistVideoListRenderer":{"contents":[
                {"playlistVideoRenderer":{"videoId":"abcdefghij4","title":"Ana"}}
            ]}},
            shelf("Benzer", vec![video_tile("abcdefghij5", "Yan")])
        ]}),
        "PLmine",
        10,
    );
    assert_eq!(ids(&page), ["abcdefghij4"]);
}

#[test]
fn a_grid_without_playlist_entries_is_never_the_list() {
    // A single unmarked grid is not read, even as the only source.
    let single = parser::tracks(
        &json!({"sections":[shelf("Önerilenler", vec![video_tile("abcdefghij1", "Bir")])]}),
        "PLmine",
        10,
    );
    assert!(single.items.is_empty());
    assert!(!single.recognized);
    assert!(!single.empty_confirmed);
}

#[test]
fn playlist_position_counts_only_for_the_requested_list() {
    let mix_tile = |id: &str, list: &str| {
        json!({"tileRenderer": {
            "contentType":"TILE_CONTENT_TYPE_VIDEO",
            "onSelectCommand":{"watchEndpoint":{"videoId":id, "playlistId":list, "index":1}},
            "title":"Karışım"
        }})
    };
    // An "up next" mix shelf carries its own playlist id and a position.
    let mix = parser::tracks(
        &json!({"sections":[shelf("Sıradaki", vec![mix_tile("abcdefghij1", "RDabcdefghij1")])]}),
        "PLmine",
        10,
    );
    assert!(mix.items.is_empty());
    assert!(!mix.recognized);

    // The VL browse prefix is ignored and LM accepts LL entries.
    let vl = parser::tracks(
        &json!({"sections":[shelf("", vec![mix_tile("abcdefghij2", "VLPLmine")])]}),
        "PLmine",
        10,
    );
    assert_eq!(ids(&vl), ["abcdefghij2"]);
    let liked = parser::tracks(
        &json!({"sections":[shelf("", vec![mix_tile("abcdefghij3", "LL")])]}),
        "LM",
        10,
    );
    assert_eq!(ids(&liked), ["abcdefghij3"]);
    let other = parser::tracks(
        &json!({"sections":[shelf("", vec![mix_tile("abcdefghij4", "LM")])]}),
        "LL",
        10,
    );
    assert!(other.items.is_empty());
}

#[tokio::test]
async fn user_playlist_named_like_recommendations_is_imported() {
    let result = collect_playlist(
        &json!({
            "header":{"playlistHeaderRenderer":{"title":{"simpleText":"Önerilenler"}}},
            "contents":{"sectionListRenderer":{"contents":[
                shelf("Önerilenler", vec![playlist_tile("abcdefghij1", "Bir", 0)]),
                shelf("İlgili videolar", vec![video_tile("abcdefghij2", "Yan")])
            ]}}
        }),
        "PLmine",
        20,
        deadline(),
        |_| async { panic!("No continuation expected") },
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(result.playlist.summary.title, "Önerilenler");
    assert_eq!(
        result
            .playlist
            .tracks
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        ["abcdefghij1"]
    );
}

async fn run_single(value: Value) -> ProviderResult<FullPlaylist> {
    collect_playlist(
        &value,
        "LM",
        20,
        deadline(),
        |_| async { panic!("No continuation expected") },
        &mut |_| {},
    )
    .await
}

#[tokio::test]
async fn message_renderer_is_an_empty_list_not_an_error() {
    let message = json!({"messageRenderer":{"text":{"simpleText":"Bu listede video yok"}}});
    let inside = run_single(json!({"contents":{"playlistVideoListRenderer":{
        "contents":[message.clone()]
    }}}))
    .await
    .unwrap();
    assert!(inside.playlist.tracks.is_empty());
    assert!(inside.complete);

    let beside_header = run_single(json!({
        "header":{"playlistHeaderRenderer":{"title":"Boş liste"}},
        "contents":{"sectionListRenderer":{"contents":[
            {"itemSectionRenderer":{"contents":[message.clone()]}}
        ]}}
    }))
    .await
    .unwrap();
    assert!(beside_header.playlist.tracks.is_empty());
    assert_eq!(beside_header.playlist.summary.title, "Boş liste");

    // A message without a playlist page is no evidence of an empty list.
    let bare = run_single(json!({"contents":[message.clone()]}))
        .await
        .unwrap_err();
    assert_eq!(bare.kind, ErrorKind::NotFound);

    // Header and message beside any item renderer, even an unparsed one, is not
    // an empty list.
    for item in [
        json!({"lockupViewModel":{"contentId":"abcdefghij1"}}),
        json!({"compactVideoRenderer":{"videoId":"abcdefghij1"}}),
        json!({"continuationItemRenderer":{}}),
    ] {
        let with_item = run_single(json!({
            "header":{"playlistHeaderRenderer":{"title":"Liste"}},
            "contents":{"sectionListRenderer":{"contents":[
                {"itemSectionRenderer":{"contents":[message.clone(), item]}}
            ]}}
        }))
        .await
        .unwrap_err();
        assert_eq!(with_item.kind, ErrorKind::NotFound);
    }
}

#[tokio::test]
async fn sign_in_alert_is_an_auth_error_and_other_alerts_are_not_found() {
    let sign_in = run_single(json!({
        "alerts":[{"alertWithButtonRenderer":{
            "type":"ERROR",
            "button":{"buttonRenderer":{"command":{"signInEndpoint":{}}}}
        }}],
        "contents":{"playlistVideoListRenderer":{"contents":[]}}
    }))
    .await
    .unwrap_err();
    assert_eq!(sign_in.kind, ErrorKind::Auth);
    assert!(!liked_fallback_error(&sign_in));

    let login_url = run_single(json!({"alerts":[{"alertRenderer":{"type":"ERROR",
        "url":"https://accounts.google.com/ServiceLogin"}}]}))
    .await
    .unwrap_err();
    assert_eq!(login_url.kind, ErrorKind::Auth);

    let other = run_single(json!({"alerts":[{"alertRenderer":{"type":"ERROR",
        "url":"https://www.youtube.com/"}}]}))
    .await
    .unwrap_err();
    assert_eq!(other.kind, ErrorKind::NotFound);

    // A sign-in endpoint outside an alert (for example a menu) means nothing.
    let menu = run_single(json!({"menu":{"signInEndpoint":{}}}))
        .await
        .unwrap_err();
    assert_eq!(menu.kind, ErrorKind::NotFound);

    let library = collect_library(
        &json!({"alerts":[{"alertRenderer":{"button":{"signInEndpoint":{}}}}]}),
        deadline(),
        |_| async { panic!("No continuation expected") },
    )
    .await
    .unwrap_err();
    assert_eq!(library.kind, ErrorKind::Auth);
}

#[tokio::test]
async fn library_paging_stops_on_empty_pages_page_limit_and_deadline() {
    let calls = Cell::new(0);
    let (lists, reason) =
        collect_library(&library_page_with("PLone", Some("t0")), deadline(), |_| {
            calls.set(calls.get() + 1);
            let token = format!("t{}", calls.get());
            async move { Ok(library_page_with("PLone", Some(&token))) }
        })
        .await
        .unwrap();
    assert_eq!(lists.len(), 1);
    assert_eq!(reason, None);
    assert_eq!(calls.get(), 1, "a repeated page ends the paging");

    let calls = Cell::new(0);
    let (lists, reason) =
        collect_library(&library_page_with("PLone", Some("t0")), deadline(), |_| {
            calls.set(calls.get() + 1);
            let token = format!("t{}", calls.get());
            async move {
                Ok(json!({"continuationItemRenderer":{"continuationEndpoint":{
                    "continuationCommand":{"token":token}}}}))
            }
        })
        .await
        .unwrap();
    assert_eq!(lists.len(), 1);
    assert_eq!(reason, Some(LIBRARY_LIMIT_MESSAGE));
    assert_eq!(calls.get(), MAX_EMPTY_LIBRARY_PAGES);

    let calls = Cell::new(0);
    let (lists, reason) =
        collect_library(&library_page_with("PL0", Some("t0")), deadline(), |_| {
            calls.set(calls.get() + 1);
            let n = calls.get();
            async move { Ok(library_page_with(&format!("PL{n}"), Some(&format!("t{n}")))) }
        })
        .await
        .unwrap();
    assert_eq!(calls.get(), MAX_LIBRARY_PAGES - 1);
    assert_eq!(lists.len(), MAX_LIBRARY_PAGES);
    assert_eq!(reason, Some(LIBRARY_LIMIT_MESSAGE));

    let (lists, reason) = collect_library(
        &library_page_with("PLone", Some("t0")),
        Instant::now(),
        |_| std::future::pending(),
    )
    .await
    .unwrap();
    assert_eq!(lists.len(), 1);
    assert_eq!(reason, Some(LIBRARY_LIMIT_MESSAGE));

    let timeout = collect_library(
        &json!({"continuationItemRenderer":{"continuationEndpoint":{
            "continuationCommand":{"token":"t0"}}}}),
        Instant::now(),
        |_| std::future::pending(),
    )
    .await
    .unwrap_err();
    assert_eq!(timeout.kind, ErrorKind::Timeout);
}

#[test]
fn track_parser_sanitizes_tv_titles_and_artists() {
    let title = format!("A\u{202e}\u{200f}\u{feff}B\u{0007}{}", "x".repeat(305));
    let page = parser::tracks(
        &json!({"playlistVideoListRenderer":{"contents":[
            {"playlistVideoRenderer":{
                "videoId":"abcdefghij7",
                "title":title,
                "shortBylineText":"San\u{202e}atçı\u{0085}\u{00ad}\u{2063}"
            }}
        ]}}),
        "PLsynthetic",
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

#[test]
fn diagnostic_only_collects_allowlisted_shape_names() {
    let mut seen = Default::default();
    parser::collect_shapes(
        &json!({"tileRenderer":{"title":"synthetic", "contentType":"TILE_CONTENT_TYPE_SECRET",
            "onSelectCommand":{"browseEndpoint":{"browseId":"VLPLprivate"}}},
            "sensitiveValue":"ignore", "arbitraryRenderer":{"browseId":"UCprivate"},
            "endpoint":{"browseId":"FEhistory"}}),
        &mut seen,
    );
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        [
            ("FEhistory", 1),
            ("browseEndpoint", 1),
            ("browseId:VL", 1),
            ("browseId:other", 1),
            ("contentType:other", 1),
            ("onSelectCommand", 1),
            ("tileRenderer", 1),
        ]
    );
}

fn synthetic_error(kind: ErrorKind) -> ProviderError {
    ProviderError::new(kind, "synthetic")
}

/// Runs the candidate pages against invented answers, one per page in `LIBRARY_PAGES`.
async fn read_pages(answers: [ProviderResult<Value>; 3]) -> ProviderResult<TvLibrary> {
    let mut answers = answers.into_iter();
    read_library(
        deadline(),
        |page| {
            assert!(matches!(page, Page::Browse(_)), "no continuation expected");
            let answer = answers.next().expect("one request per page");
            async move { answer }
        },
        || "tileRenderer×1".into(),
    )
    .await
}

/// A landing page that only holds buttons to other pages.
fn landing_page() -> Value {
    json!({"contents":{"tvBrowseRenderer":{"content":{"sectionListRenderer":{"contents":[
        shelf("", vec![
            json!({"tileRenderer":{"contentId":"FEplaylist_aggregation",
                "onSelectCommand":{"browseEndpoint":{"browseId":"FEplaylist_aggregation"}}}})
        ])
    ]}}}}})
}

fn empty_page() -> Value {
    json!({"contents":{"tvBrowseRenderer":{"content":{"tvSurfaceContentRenderer":{"content":{
        "gridRenderer":{"items":[]}
    }}}}}})
}

#[tokio::test]
async fn playlists_behind_the_landing_page_are_found_and_merged_once() {
    let library = read_pages([
        Ok(landing_page()),
        Ok(library_page_with("PLone", None)),
        Ok(json!({"sections":[library_page_with("PLone", None), library_page_with("PLtwo", None)]})),
    ])
    .await
    .unwrap();
    assert_eq!(library.state, TvLibraryState::Found);
    assert_eq!(
        library
            .playlists
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        ["PLone", "PLtwo"]
    );
    assert_eq!(library.note, None);
    for (page, _) in LIBRARY_PAGES {
        assert!(library.diagnostics.contains(page));
    }
    assert!(!library.diagnostics.contains("PLone"));
}

#[test]
fn playlist_containers_accept_text_but_check_nested_renderers() {
    let page = |items: Value| {
        let shelf = json!({"shelfRenderer":{
            "title":{"content":"Playlists"}, "content":{"gridRenderer":{"items":items}}
        }});
        let grid =
            json!({"richGridRenderer":{"contents":[{"richSectionRenderer":{"content":shelf}}]}});
        let nav = json!({"tvSecondaryNavRenderer":{"contents":[
            {"tvSecondaryNavSectionRenderer":{"content":grid}}
        ]}});
        json!({"contents":{"tvBrowseRenderer":{"content":{"twoColumnRenderer":{"content":nav}}}}})
    };
    assert!(parser::playlists_page_understood(&page(json!([]))));
    assert!(!parser::playlists_page_understood(&page(
        json!([{"playlistCardRenderer":{}}])
    )));
}

#[tokio::test]
async fn no_playlists_needs_positive_evidence() {
    let none = read_pages([
        Ok(landing_page()),
        Ok(empty_page()),
        Err(synthetic_error(ErrorKind::NotFound)),
    ])
    .await
    .unwrap();
    assert_eq!(none.state, TvLibraryState::Empty);

    // Only the account's likes: still no playlist of the user's own.
    let likes = read_pages([
        Ok(landing_page()),
        Ok(library_page_with("LL", None)),
        Err(synthetic_error(ErrorKind::NotFound)),
    ])
    .await
    .unwrap();
    assert_eq!(likes.state, TvLibraryState::Empty);

    for unreadable in [
        landing_page(),
        json!({"contents":{"sectionListRenderer":{"contents":[
            {"itemSectionRenderer":{"contents":[]}},
            {"itemSectionRenderer":{"contents":[{"playlistCardRenderer":{}}]}}
        ]}}}),
        json!({"contents":{"sectionListRenderer":{"contents":[
            {"itemSectionRenderer":{"contents":[]}},
            {"richItemRenderer":{"content":{"playlistCardRenderer":{}}}}
        ]}}}),
        json!({"contents":{"gridRenderer":{"items":[
            {"messageRenderer":{}}, {"gridShowRenderer":{}}
        ]}}}),
        json!({"contents":{"brandNewRenderer":{}}}),
        json!({"contents":{"gridRenderer":{"items":[{"brandNewItemRenderer":{}}]}}}),
        json!({"alerts":[{"alertRenderer":{}}], "contents":{"gridRenderer":{"items":[]}}}),
    ] {
        let library = read_pages([
            Ok(landing_page()),
            Ok(unreadable),
            Err(synthetic_error(ErrorKind::NotFound)),
        ])
        .await
        .unwrap();
        assert_eq!(library.state, TvLibraryState::Unrecognized);
    }
}

#[tokio::test]
async fn auth_rate_and_network_errors_keep_their_meaning() {
    let auth = read_pages([Err(auth_error()), Ok(empty_page()), Ok(empty_page())])
        .await
        .unwrap_err();
    assert_eq!(auth.kind, ErrorKind::Auth);

    let limited = read_pages([
        Ok(landing_page()),
        Err(synthetic_error(ErrorKind::RateLimited)),
        Ok(empty_page()),
    ])
    .await
    .unwrap_err();
    assert_eq!(limited.kind, ErrorKind::RateLimited);

    let offline = read_pages([
        Ok(landing_page()),
        Err(synthetic_error(ErrorKind::Network)),
        Ok(empty_page()),
    ])
    .await
    .unwrap_err();
    assert_eq!(offline.kind, ErrorKind::Network, "not reported as empty");

    // The session was accepted before: one refused page does not end it.
    let refused = read_pages([
        Ok(library_page_with("PLone", None)),
        Ok(library_page_with("PLtwo", None)),
        Err(auth_error()),
    ])
    .await
    .unwrap();
    assert_eq!(refused.playlists.len(), 2);

    let partial = read_pages([
        Ok(library_page_with("PLone", None)),
        Err(synthetic_error(ErrorKind::RateLimited)),
        Ok(empty_page()),
    ])
    .await
    .unwrap();
    assert_eq!(partial.note, Some(LIBRARY_ERROR_MESSAGE));
}

#[test]
fn playlist_tiles_are_read_by_their_target_not_only_by_type() {
    let lists = parser::playlists(&json!([
        {"tileRenderer":{"contentType":"TILE_CONTENT_TYPE_NEW", "title":"Yeni tür",
            "onSelectCommand":{"browseEndpoint":{"browseId":"VLPLnew"}}}},
        {"tileRenderer":{"title":"Komut dizisi", "onSelectCommand":{"commandExecutorCommand":{
            "commands":[{"other":{}}, {"browseEndpoint":{"browseId":"VLPLexec"}}]}}}},
        {"lockupViewModel":{"contentType":"LOCKUP_CONTENT_TYPE_PLAYLIST", "contentId":"PLlockup",
            "metadata":{"lockupMetadataViewModel":{"title":{"content":"Kilitli"}}}}},
        {"tileRenderer":{"contentType":"TILE_CONTENT_TYPE_VIDEO", "title":"Video",
            "onSelectCommand":{"browseEndpoint":{"browseId":"VLPLvideo"}}}},
        {"tileRenderer":{"contentType":"TILE_CONTENT_TYPE_CHANNEL", "title":"Kanal",
            "onSelectCommand":{"browseEndpoint":{"browseId":"UCsynthetic"}}}}
    ]));
    assert_eq!(
        lists.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ["PLnew", "PLexec", "PLlockup"]
    );
}

#[tokio::test]
async fn rate_limited_continuation_page_is_retried_not_cut() {
    let calls = Cell::new(0u32);
    let full = collect_playlist(
        &first_page(),
        "LM",
        100,
        deadline(),
        |_| {
            calls.set(calls.get() + 1);
            let n = calls.get();
            async move {
                if n <= 2 {
                    Err(ProviderError::new(ErrorKind::RateLimited, "429"))
                } else {
                    Ok(last_page())
                }
            }
        },
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(calls.get(), 3);
    assert!(full.complete);
    assert_eq!(full.playlist.tracks.len(), 3);

    // Rate limits that never end: the partial list is kept and marked incomplete.
    let calls = Cell::new(0u32);
    let cut = collect_playlist(
        &first_page(),
        "LM",
        100,
        deadline(),
        |_| {
            calls.set(calls.get() + 1);
            async { Err(ProviderError::new(ErrorKind::RateLimited, "429")) }
        },
        &mut |_| {},
    )
    .await
    .unwrap();
    assert_eq!(calls.get(), PAGE_RATE_RETRIES + 1);
    assert!(!cut.complete);
    assert_eq!(cut.playlist.tracks.len(), 1);
}

#[test]
fn rate_wait_doubles_and_respects_retry_after() {
    assert!(rate_wait(1, None) <= rate_wait(3, None));
    assert_eq!(
        rate_wait(1, Some(Duration::from_secs(7))),
        Duration::from_secs(7)
    );
    assert!(rate_wait(1, Some(Duration::from_secs(3600))) <= Duration::from_secs(60));
}
