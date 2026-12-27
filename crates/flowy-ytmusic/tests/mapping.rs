use flowy_plugin_api::{AlbumKind, ErrorKind, ProviderError};
use flowy_ytmusic::mapping::*;
use flowy_ytmusic::{PROVIDER_ID, normalize_query};
use rustypipe::model::{AlbumItem, ArtistItem, MusicItem, TrackItem};
use serde_json::json;

fn thumb(n: u32) -> serde_json::Value {
    json!({"url": format!("https://img/{n}"), "width": n, "height": n})
}

fn track_json() -> serde_json::Value {
    json!({
        "id": "vid123", "name": "Gidiyorum", "duration": 245,
        "cover": [thumb(60), thumb(226)],
        "artists": [{"id": "UCa", "name": "Sezen Aksu"}, {"id": null, "name": "Konuk"}],
        "artist_id": "UCa",
        "album": {"id": "MPREb_x", "name": "Gülümse"},
        "view_count": null, "track_type": "track", "track_nr": null, "by_va": false
    })
}

#[test]
fn map_track_basic() {
    let t: TrackItem = serde_json::from_value(track_json()).unwrap();
    let m = map_track(&t);
    assert_eq!(m.provider, "ytmusic");
    assert_eq!(PROVIDER_ID, "ytmusic");
    assert_eq!(m.id, "vid123");
    assert_eq!(m.title, "Gidiyorum");
    assert_eq!(m.duration_ms, Some(245_000));
    assert_eq!(m.artists.len(), 2);
    assert_eq!(m.artists[0].name, "Sezen Aksu");
    assert_eq!(m.artists[0].id.as_deref(), Some("UCa"));
    assert_eq!(m.artists[1].name, "Konuk");
    assert_eq!(m.artists[1].id, None);
    assert_eq!(m.album.as_ref().unwrap().id, "MPREb_x");
    assert_eq!(m.thumbnails.len(), 2);
    assert_eq!(m.thumbnails[1].url, "https://img/226");
    assert_eq!(m.thumbnails[1].width, 226);
    assert!(!m.explicit);
}

#[test]
fn map_track_carries_the_view_count_only_when_the_provider_gave_one() {
    let mut j = track_json();
    let t: TrackItem = serde_json::from_value(j.clone()).unwrap();
    assert_eq!(
        map_track(&t).view_count,
        None,
        "bilinmeyen sayı tahmin edilmez"
    );
    j["view_count"] = json!(1_234_567);
    let t: TrackItem = serde_json::from_value(j).unwrap();
    assert_eq!(map_track(&t).view_count, Some(1_234_567));
}

#[test]
fn map_track_without_duration() {
    let mut j = track_json();
    j["duration"] = json!(null);
    let t: TrackItem = serde_json::from_value(j).unwrap();
    assert_eq!(map_track(&t).duration_ms, None);
}

#[test]
fn map_album_and_artist_items() {
    let a: AlbumItem = serde_json::from_value(json!({
        "id": "MPREb_1", "name": "Albüm", "cover": [thumb(120)],
        "artists": [{"id": "UCa", "name": "Sanatçı"}], "artist_id": "UCa",
        "album_type": "album", "year": 1999, "by_va": false
    }))
    .unwrap();
    let m = map_album_item(&a);
    assert_eq!(m.provider, "ytmusic");
    assert_eq!(m.year, Some(1999));
    assert_eq!(m.artists[0].name, "Sanatçı");

    let ar: ArtistItem = serde_json::from_value(json!({
        "id": "UCa", "name": "Sanatçı", "avatar": [thumb(88)], "subscriber_count": 5
    }))
    .unwrap();
    let m = map_artist_item(&ar);
    assert_eq!(m.id, "UCa");
    assert_eq!(m.thumbnails.len(), 1);
}

#[test]
fn map_search_splits_by_type_and_skips_users() {
    let t: TrackItem = serde_json::from_value(track_json()).unwrap();
    let items = vec![
        MusicItem::Track(t),
        MusicItem::User(
            serde_json::from_value(json!({"id":"u","name":"u","handle":null,"avatar":[]})).unwrap(),
        ),
    ];
    let r = map_search(&items);
    assert_eq!(r.tracks.len(), 1);
    assert!(r.albums.is_empty() && r.artists.is_empty() && r.playlists.is_empty());
}

#[test]
fn normalize_query_rules() {
    assert_eq!(normalize_query("  "), None);
    assert_eq!(normalize_query(""), None);
    assert_eq!(normalize_query("  abc "), Some("abc".into()));
    assert_eq!(normalize_query("şarkı ığüöç"), Some("şarkı ığüöç".into()));
    let long = "ğ".repeat(500);
    assert_eq!(normalize_query(&long).unwrap().chars().count(), 200);
}

#[test]
fn error_mapping() {
    use rustypipe::error::{Error, ExtractionError};
    let nf = Error::Extraction(ExtractionError::NotFound {
        id: "x".into(),
        msg: "yok".into(),
    });
    assert_eq!(map_error(&nf).kind, ErrorKind::NotFound);
    assert_eq!(
        map_error(&Error::Http("conn".into())).kind,
        ErrorKind::Network
    );
    assert_eq!(
        map_error(&Error::HttpStatus(429, "x".into())).kind,
        ErrorKind::RateLimited
    );
    assert_eq!(
        map_error(&Error::HttpStatus(404, "x".into())).kind,
        ErrorKind::NotFound
    );
    assert_eq!(map_error(&Error::Other("?".into())).kind, ErrorKind::Other);
}

#[test]
fn suggestion_terms_fallback_to_item_names() {
    use rustypipe::model::MusicSearchSuggestion;
    let t: TrackItem = serde_json::from_value(track_json()).unwrap();
    let s: MusicSearchSuggestion = serde_json::from_value(json!({
        "terms": [], "items": [serde_json::to_value(MusicItem::Track(t)).unwrap()]
    }))
    .unwrap();
    assert_eq!(suggestion_terms(&s), vec!["Gidiyorum".to_string()]);
    let s2: MusicSearchSuggestion =
        serde_json::from_value(json!({"terms": ["a", "b"], "items": []})).unwrap();
    assert_eq!(
        suggestion_terms(&s2),
        vec!["a".to_string(), "b".to_string()]
    );
}

fn mk(id: &str, title: &str, artist: &str) -> flowy_plugin_api::Track {
    let t: TrackItem = serde_json::from_value(json!({
        "id": id, "name": title, "duration": 100, "cover": [],
        "artists": [{"id": null, "name": artist}], "artist_id": null,
        "album": null, "view_count": null, "track_type": "track",
        "track_nr": null, "by_va": false
    }))
    .unwrap();
    map_track(&t)
}

#[test]
fn merge_tracks_songs_first_dedup_by_id_and_title_artist() {
    let songs = vec![
        mk("s1", "Gidiyorum", "Sezen Aksu"),
        mk("s2", "Sorma", "Sezen Aksu"),
    ];
    let videos = vec![
        mk("s1", "other", "x"),                  // same id
        mk("v1", "GİDİYORUM!", "sezen aksu"),    // same title+artist as a song
        mk("v2", "Gidiyorum (Cover)", "Birisi"), // different: kept
        mk("v3", "Gidiyorum (Cover)", "Birisi"), // repeated among videos
        mk("v4", "Canlı", "Sezen Aksu"),
    ];
    let ids: Vec<_> = merge_tracks(songs, videos)
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["s1", "s2", "v2", "v4"]);
}

#[test]
fn merge_tracks_turkish_folding_feat_and_topic() {
    let songs = vec![mk("s1", "Işıklar Söndü", "Ezhel - Topic")];
    let videos = vec![
        mk("v1", "ISIKLAR SONDU", "EZHEL"),              // I/ı, ö, Topic
        mk("v2", "Işıklar Söndü (feat. Biri)", "Ezhel"), // feat. in brackets
        mk("v3", "Işıklar Söndü ft. Biri", "Ezhel"),     // trailing ft.
        mk("v4", "Işıklar Söndü (Akustik)", "Ezhel"),    // other version: kept
        mk("v5", "Şeker Çay Ğ", "Ümit"),
        mk("v6", "seker cay g", "umit"), // folded duplicate
    ];
    let ids: Vec<_> = merge_tracks(songs, videos)
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["s1", "v4", "v5"]);
}

#[test]
fn merge_tracks_empty_sides() {
    assert!(merge_tracks(vec![], vec![]).is_empty());
    let only_videos = merge_tracks(vec![], vec![mk("v1", "A", "B"), mk("v2", "A", "B")]);
    assert_eq!(only_videos.len(), 1);
    let mut no_artist = mk("v3", "A", "B");
    no_artist.artists.clear();
    let mut other = no_artist.clone();
    other.id = "v4".into();
    // Videos without an artist are only deduplicated by id.
    assert_eq!(merge_tracks(vec![], vec![no_artist, other]).len(), 2);
}

fn err(kind: ErrorKind) -> ProviderError {
    ProviderError::new(kind, "x")
}

#[test]
fn combine_partial_failure_keeps_other_category() {
    let songs = vec![mk("s1", "A", "B")];
    let videos = vec![mk("v1", "C", "D")];
    let r = combine_track_results("q", Ok(songs.clone()), Err(err(ErrorKind::Network))).unwrap();
    assert_eq!(r.len(), 1);
    let r = combine_track_results("q", Err(err(ErrorKind::Timeout)), Ok(videos)).unwrap();
    assert_eq!(r[0].id, "v1");
    let e = combine_track_results(
        "q",
        Err(err(ErrorKind::Network)),
        Err(err(ErrorKind::Timeout)),
    )
    .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Network);
}

#[test]
fn combine_auth_error_takes_priority() {
    let ok = vec![mk("s1", "A", "B")];
    let e = combine_track_results("q", Ok(ok.clone()), Err(err(ErrorKind::Auth))).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Auth);
    let e = combine_track_results("q", Err(err(ErrorKind::Auth)), Ok(ok)).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Auth);
    let e = combine_track_results("q", Err(err(ErrorKind::Network)), Err(err(ErrorKind::Auth)))
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Auth);
    assert_eq!(
        pick_error(Some(err(ErrorKind::Network)), err(ErrorKind::Auth)).kind,
        ErrorKind::Auth
    );
    assert_eq!(
        pick_error(Some(err(ErrorKind::Auth)), err(ErrorKind::Network)).kind,
        ErrorKind::Auth
    );
    assert_eq!(
        pick_error(Some(err(ErrorKind::Timeout)), err(ErrorKind::Network)).kind,
        ErrorKind::Timeout
    );
    assert_eq!(
        pick_error(None, err(ErrorKind::Network)).kind,
        ErrorKind::Network
    );
}

fn weak_songs(n: usize) -> Vec<flowy_plugin_api::Track> {
    (0..n)
        .map(|i| {
            mk(
                &format!("w{i}"),
                &format!("Alakasiz Sarki {i}"),
                "Baska Biri",
            )
        })
        .collect()
}

fn pos(r: &[flowy_plugin_api::Track], id: &str) -> usize {
    r.iter().position(|t| t.id == id).unwrap()
}

#[test]
fn ranking_lifts_matching_videos_above_weak_songs() {
    let videos = vec![
        mk("zz", "Rastgele Video", "Kanal"),
        mk(
            "GSM8WGYuxpA",
            "Motive - Negatif Enerji (Official Audio)",
            "Furkan Karaca",
        ),
    ];
    let r = merge_ranked("Motive Negatif Enerji", weak_songs(20), videos);
    assert_eq!(pos(&r, "GSM8WGYuxpA"), 0);

    let videos = vec![mk(
        "4EMnqhiFdQI",
        "motive - die wanna savana (AI - prodby.wyro)",
        "uhhh",
    )];
    let r = merge_ranked("motive die wanna savana", weak_songs(20), videos);
    assert_eq!(pos(&r, "4EMnqhiFdQI"), 0);
}

#[test]
fn ranking_official_song_beats_official_audio_video() {
    let mut songs = weak_songs(3);
    songs.push(mk("s", "Gidiyorum", "Sezen Aksu")); // song rank 3
    let videos = vec![mk("v", "Sezen Aksu - Gidiyorum (Official Audio)", "Kanal")]; // rank 0
    let r = merge_ranked("Sezen Aksu Gidiyorum", songs, videos);
    assert_eq!(pos(&r, "s"), 0);
    let r = merge_ranked(
        "Gidiyorum",
        vec![mk("s", "Gidiyorum", "Sezen Aksu - Topic")],
        vec![mk("v", "Gidiyorum", "Baska Kanal - Topic")],
    );
    assert_eq!(pos(&r, "s"), 0);
}

#[test]
fn ranking_karaoke_penalty_and_exemption() {
    let build = || {
        vec![
            mk("b", "Belki", "Karaoke Band"),
            mk("a", "Belki (Karaoke)", "Dedublüman"),
        ]
    };
    // Query without the marker: the karaoke version loses.
    let r = merge_ranked("Belki", vec![], build());
    assert_eq!(pos(&r, "b"), 0);
    // Query with the marker: only the exemption lets the karaoke version win here
    // (without it, a would score 3 lower and lose to b).
    let r = merge_ranked("Belki karaoke", vec![], build());
    assert_eq!(pos(&r, "a"), 0);
}

#[test]
fn ranking_marker_variants_and_cover_scope() {
    // "lyric video" is exempted by a "lyrics" query and vice versa.
    let vids = || {
        vec![
            mk("o", "Belki", "Dedublüman"),
            mk("l", "Belki (Lyric Video)", "Dedublüman"),
        ]
    };
    let r = merge_ranked("Belki Dedublüman", vec![], vids());
    assert_eq!(pos(&r, "o"), 0);
    let r = merge_ranked("Belki Dedublüman lyric", vec![], vids());
    assert_eq!(pos(&r, "l"), 0);
    // "cover" is a marker only in brackets / after " - ".
    let r = merge_ranked(
        "Cover Me Up",
        vec![],
        vec![
            mk("w", "Zzz", "Qqq"),
            mk("c", "Cover Me Up", "Jason Isbell"),
        ],
    );
    assert_eq!(pos(&r, "c"), 0);
    let r = merge_ranked(
        "Belki",
        vec![],
        vec![mk("a", "Belki (Cover)", "X"), mk("b", "Belki", "Y")],
    );
    assert_eq!(pos(&r, "b"), 0);
    let r = merge_ranked(
        "Belki",
        vec![],
        vec![mk("a", "Belki 1 Hours", "X"), mk("b", "Belki", "Y")],
    );
    assert_eq!(pos(&r, "b"), 0);
}

#[test]
fn ranking_whole_tokens_only() {
    let r = merge_ranked(
        "love",
        vec![],
        vec![
            mk("g", "Glove Story", "Kanal"),
            mk("l", "Love Story", "Kanal2"),
        ],
    );
    assert_eq!(pos(&r, "l"), 0);
}

#[test]
fn ranking_turkish_fold_matches_ascii_query() {
    let r = merge_ranked(
        "isiklar sondu",
        weak_songs(5),
        vec![mk("t", "Işıklar Söndü", "Ezhel")],
    );
    assert_eq!(pos(&r, "t"), 0);
}

#[test]
fn ranking_empty_query_keeps_order() {
    let songs = vec![mk("s1", "A", "X"), mk("s2", "B", "X")];
    let videos = vec![mk("v1", "C", "Y"), mk("v2", "D", "Y")];
    for q in ["", "  ", "!!! ..."] {
        let r = merge_ranked(q, songs.clone(), videos.clone());
        let ids: Vec<_> = r.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["s1", "s2", "v1", "v2"]);
    }
}

#[test]
fn ranking_handles_large_lists_and_long_queries() {
    let songs: Vec<_> = (0..60)
        .map(|i| mk(&format!("s{i}"), &format!("Sarki {i}"), "A"))
        .collect();
    let mut videos: Vec<_> = (0..60)
        .map(|i| mk(&format!("v{i}"), &format!("Video {i}"), "B"))
        .collect();
    videos.push(mk(
        "hit",
        "bir iki uc dort bes alti yedi sekiz dokuz on",
        "Kanal",
    ));
    let q = "bir iki uc dort bes alti yedi sekiz dokuz on onbir oniki onuc ondort onbes";
    let r = merge_ranked(q, songs, videos);
    assert_eq!(r.len(), 121);
    assert_eq!(pos(&r, "hit"), 0);
}

#[test]
fn ranking_ties_follow_youtube_order() {
    let songs = vec![
        mk("a", "Ayni", "X"),
        mk("b", "Ayni2", "X"),
        mk("c", "Ayni3", "X"),
    ];
    let r = merge_ranked("zzz", songs, vec![]);
    let ids: Vec<_> = r.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c"]);
}

#[test]
fn ranking_prefix_token_match_but_not_substring() {
    // Partial word: "gidiyor" hits "Gidiyorum".
    let r = merge_ranked(
        "gidiyor",
        vec![],
        vec![
            mk("x", "Baska Sarki", "Kanal"),
            mk("g", "Gidiyorum", "Sezen Aksu"),
        ],
    );
    assert_eq!(pos(&r, "g"), 0);
    // Exact token beats a prefix-only hit.
    let r = merge_ranked(
        "gidiyor",
        vec![],
        vec![mk("p", "Gidiyorum", "A"), mk("e", "Gidiyor", "B")],
    );
    assert_eq!(pos(&r, "e"), 0);
    // Type-ahead on the last token of a multi-word query.
    let r = merge_ranked(
        "sezen aksu gidiy",
        vec![],
        vec![
            mk("x", "Sezen Aksu Baska", "Kanal"),
            mk("g", "Gidiyorum", "Sezen Aksu"),
        ],
    );
    assert_eq!(pos(&r, "g"), 0);
    // Not a substring: "love" must not hit "glove".
    let r = merge_ranked(
        "love",
        vec![],
        vec![mk("g", "Glove", "K1"), mk("l", "Lovely Day", "K2")],
    );
    assert_eq!(pos(&r, "l"), 0);
}

#[test]
fn ranking_n_hours_marker() {
    for title in ["Belki (10 Hours)", "Belki [3 hour]", "Belki - 1 Hour"] {
        let r = merge_ranked(
            "Belki",
            vec![],
            vec![mk("a", title, "X"), mk("b", "Belki", "Y")],
        );
        assert_eq!(pos(&r, "b"), 0, "{title}");
    }
    // Asked for it: no penalty.
    let r = merge_ranked(
        "Belki 10 hours",
        vec![],
        vec![mk("b", "Belki", "Y"), mk("a", "Belki (10 Hours)", "X")],
    );
    assert_eq!(pos(&r, "a"), 0);
}

#[test]
fn hour_marker_only_in_brackets_or_suffix() {
    let r = merge_ranked(
        "24 Hour Party People",
        vec![],
        vec![
            mk("z", "Zzz", "Q"),
            mk("h", "24 Hour Party People", "Happy Mondays"),
        ],
    );
    assert_eq!(pos(&r, "h"), 0);
    // Not penalized in plain text: ties follow YouTube order.
    let r = merge_ranked(
        "Belki",
        vec![],
        vec![mk("a", "Belki 10 Hours", "X"), mk("c", "Belki Zzz", "Y")],
    );
    assert_eq!(pos(&r, "a"), 0);
}

#[test]
fn feat_cut_is_safe_with_unicode_case_mapping() {
    // `İ` lowercases to two chars; offsets must still land on the original string.
    let songs = vec![mk("s", "İSTANBUL ft. Biri", "Ezhel")];
    let videos = vec![
        mk("v1", "İSTANBUL (Official Audio)", "Ezhel"), // different key: kept
        mk("v2", "istanbul", "ezhel"),                  // same key as the song: dropped
    ];
    let ids: Vec<_> = merge_ranked("istanbul", songs, videos)
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert!(ids.contains(&"s".to_string()) && ids.contains(&"v1".to_string()));
    assert!(!ids.contains(&"v2".to_string()));
}

#[test]
fn token_count_is_capped() {
    let long = (0..500)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let r = merge_ranked(&long, vec![mk("s", &long, "A")], vec![mk("v", &long, "B")]);
    assert_eq!(r.len(), 2); // no panic / blow-up; different artists are both kept
}

#[test]
fn release_page_keeps_the_source_order_kind_and_year() {
    let raw = include_str!("fixtures/releases_page.json");
    let p = parse_release_page(raw, "UCa", "ilk", None).unwrap();
    assert!(p.ordered);
    assert_eq!(p.next, None);
    assert_eq!(p.releases.len(), 16);
    let first = &p.releases[0];
    assert_eq!((first.title.as_str(), first.year), ("Amor", Some(2026)));
    assert_eq!(first.kind, Some(AlbumKind::Single));
    assert_eq!(first.artists[0].name, "Adamlar");
    assert_eq!(first.artists[0].id.as_deref(), Some("UCa"));
    assert_eq!(first.thumbnails.last().unwrap().width, 544);
    assert_eq!(p.releases[4].kind, Some(AlbumKind::Album));
    assert_eq!(p.releases[5].kind, Some(AlbumKind::Ep));
    // Ana bloktan sonra gelen remiksler yeniden yeni bir yılla başlar; sıra bozulmaz.
    assert_eq!(p.releases[11].year, Some(2014));
    assert_eq!(p.releases[12].year, Some(2025));
}

#[test]
fn release_continuation_carries_the_visitor_and_artist() {
    let raw = include_str!("fixtures/releases_continuation.json");
    let p = parse_release_page(raw, "UCa", "ilk", Some("Armin van Buuren")).unwrap();
    assert_eq!(p.releases.len(), 3);
    assert_eq!(p.releases[0].artists[0].name, "Armin van Buuren");
    let token: Vec<String> = serde_json::from_str(p.next.as_deref().unwrap()).unwrap();
    assert_eq!(
        token,
        ["ZIYARETCI_ORNEK", "DEVAM_ORNEK_2", "Armin van Buuren"]
    );
}

#[test]
fn release_error_message_is_not_an_empty_discography() {
    // YouTube hatayı 200 yanıtında ileti olarak döndürür.
    let raw = json!({"contents": {"messageRenderer": {"subtext": "Something went wrong"}}});
    assert!(parse_release_page(&raw.to_string(), "UCa", "v", None).is_err());
    assert!(parse_release_page("{", "UCa", "v", None).is_err());
}

#[test]
fn an_empty_last_page_ends_the_list_but_an_unknown_shape_is_an_error() {
    let page = |grid: serde_json::Value| {
        let raw = json!({"continuationContents": {"gridContinuation": grid}});
        parse_release_page(&raw.to_string(), "UCa", "v", Some("A"))
    };
    let more = json!([{"nextContinuationData": {"continuation": "D"}}]);
    let end = page(json!({"items": []})).unwrap();
    assert!(end.releases.is_empty() && end.next.is_none() && end.ordered);
    let blank = json!([{"nextContinuationData": {"continuation": ""}}]);
    let end = page(json!({"items": [], "continuations": blank})).unwrap();
    assert_eq!(end.next, None);
    // Boş ama devamı var, öğe listesi yok ya da öğeler tanınmıyor: yarım liste tam sayılmaz.
    assert!(page(json!({"items": [], "continuations": more})).is_err());
    assert!(page(json!({})).is_err());
    assert!(page(json!({"items": [{"yeniTur": {}}]})).is_err());
}

fn release_json(id: &str, title: &str, year: &str, thumbs: serde_json::Value) -> serde_json::Value {
    json!({"musicTwoRowItemRenderer": {
        "title": {"runs": [{"text": title}]},
        "subtitle": {"runs": [{"text": "Album"}, {"text": " • "}, {"text": year}]},
        "thumbnailRenderer": {"x": {"thumbnails": thumbs}},
        "navigationEndpoint": {"browseEndpoint": {"browseId": id}}}})
}

#[test]
fn unreadable_releases_are_an_error_not_an_empty_discography() {
    let page = |items: Vec<serde_json::Value>| {
        let raw = json!({"gridRenderer": {"items": items}});
        parse_release_page(&raw.to_string(), "UCa", "v", None)
    };
    let broken = || release_json("MPREb_1", "", "2026", json!([]));
    let list = || release_json("VLPL1", "Liste", "", json!([]));
    assert!(page(vec![broken(), broken()]).is_err());
    assert!(page(vec![broken(), list()]).is_err());
    // Boş kimlik "yayın değil" demek değildir.
    let blank = || release_json("", "A", "2026", json!([]));
    assert!(page(vec![blank(), blank()]).is_err());
    assert!(page(vec![blank(), list()]).is_err());
    // Yalnız çalma listesi: gerçekten yayın yok.
    assert!(page(vec![list()]).unwrap().releases.is_empty());
    // Bir bozuk öğe sayfayı düşürmez.
    let good = release_json("MPREb_2", "A", "2026", json!([]));
    assert_eq!(page(vec![broken(), good]).unwrap().releases.len(), 1);
}

#[test]
fn an_empty_visitor_does_not_replace_the_known_one() {
    let raw = json!({"responseContext": {"visitorData": ""}, "gridRenderer": {
        "items": [release_json("MPREb_1", "A", "2026", json!([]))],
        "continuations": [{"nextContinuationData": {"continuation": "D"}}]}});
    let p = parse_release_page(&raw.to_string(), "UCa", "bilinen", Some("A")).unwrap();
    let token: Vec<String> = serde_json::from_str(p.next.as_deref().unwrap()).unwrap();
    assert_eq!(token[0], "bilinen");
}

#[test]
fn release_year_is_four_digits_in_a_sane_range() {
    for (text, want) in [
        ("2026", Some(2026)),
        ("1959", Some(1959)),
        ("+202", None),
        ("0000", None),
        ("9999", None),
        ("٢٠", None),
    ] {
        let raw =
            json!({"gridRenderer": {"items": [release_json("MPREb_1", "A", text, json!([]))]}});
        let p = parse_release_page(&raw.to_string(), "UCa", "v", None).unwrap();
        assert_eq!(p.releases[0].year, want, "{text}");
    }
}

#[test]
fn an_oversized_release_page_is_limited() {
    let thumb = |url: String| json!({"url": url, "width": 1, "height": 1});
    let page = |items: Vec<serde_json::Value>, token: &str| {
        let raw = json!({"gridRenderer": {"items": items,
            "continuations": [{"nextContinuationData": {"continuation": token}}]}});
        parse_release_page(&raw.to_string(), "UCa", "v", Some("A"))
    };
    let mut thumbs = vec![thumb("u".repeat(3000))];
    thumbs.extend((0..40).map(|i| thumb(format!("https://x/{i}"))));
    let one = || release_json("MPREb_1", &"ğ".repeat(1000), "2026", json!(thumbs));
    let long_id = release_json(
        &format!("MPREb_{}", "x".repeat(200)),
        "B",
        "2026",
        json!([]),
    );
    let p = page(vec![one(), long_id], "D").unwrap();
    assert_eq!(p.releases.len(), 1, "aşırı uzun kimlik atlanır");
    // Harf ortadan bölünmez.
    assert_eq!(p.releases[0].title, "ğ".repeat(300));
    assert_eq!(p.releases[0].thumbnails.len(), 16);
    assert_eq!(p.releases[0].thumbnails[0].url, "https://x/0");
    // Kırpılmış liste tam sanılmasın diye bunlar hatadır.
    assert!(page(vec![one(); 501], "D").is_err());
    assert!(page(vec![one()], &"d".repeat(20_000)).is_err());
    let padded = format!(
        "{}{}",
        json!({"gridRenderer": {"items": []}}),
        " ".repeat(9 << 20)
    );
    assert!(parse_release_page(&padded, "UCa", "v", None).is_err());
}

#[test]
fn unknown_release_kind_and_year_stay_empty() {
    let raw = json!({"contents": {"gridRenderer": {"items": [
        {"musicTwoRowItemRenderer": {
            "title": {"runs": [{"text": "Ad"}]},
            "subtitle": {"runs": [{"text": "Audiobook"}]},
            "navigationEndpoint": {"browseEndpoint": {"browseId": "MPREb_1"}}}},
        {"musicTwoRowItemRenderer": {
            "title": {"runs": [{"text": "Liste"}]},
            "navigationEndpoint": {"browseEndpoint": {"browseId": "VLPL1"}}}}
    ]}}});
    let p = parse_release_page(&raw.to_string(), "UCa", "v", None).unwrap();
    assert_eq!(p.releases.len(), 1);
    assert_eq!((p.releases[0].kind, p.releases[0].year), (None, None));
    assert!(p.releases[0].artists.is_empty());
}
