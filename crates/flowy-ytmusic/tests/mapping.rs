use flowy_plugin_api::{ErrorKind, ProviderError};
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

#[test]
fn ranking_lifts_matching_videos_above_weak_songs() {
    let videos = vec![
        mk(
            "GSM8WGYuxpA",
            "Motive - Negatif Enerji (Official Audio)",
            "Furkan Karaca",
        ),
        mk("zz", "Rastgele Video", "Kanal"),
    ];
    let r = merge_ranked("Motive Negatif Enerji", weak_songs(20), videos);
    let pos = r.iter().position(|t| t.id == "GSM8WGYuxpA").unwrap();
    assert!(pos < 3, "pos={pos}");

    let videos = vec![mk(
        "4EMnqhiFdQI",
        "motive - die wanna savana (AI - prodby.wyro)",
        "uhhh",
    )];
    let r = merge_ranked("motive die wanna savana", weak_songs(20), videos);
    let pos = r.iter().position(|t| t.id == "4EMnqhiFdQI").unwrap();
    assert!(pos < 3, "pos={pos}");
}

#[test]
fn ranking_keeps_official_song_first() {
    let songs = vec![
        mk("s1", "Gidiyorum", "Sezen Aksu"),
        mk("s2", "Sorma", "Sezen Aksu"),
    ];
    let videos = vec![
        mk("v1", "Sezen Aksu - Gidiyorum (Lyrics)", "Kanal"),
        mk("v2", "Gidiyorum Sezen Aksu canli", "Baska"),
    ];
    let r = merge_ranked("Sezen Aksu Gidiyorum", songs, videos);
    assert_eq!(r[0].id, "s1");
}

#[test]
fn ranking_penalizes_karaoke_unless_asked() {
    let videos = || {
        vec![
            mk("k", "Belki (Karaoke)", "Dedublüman"),
            mk("o", "Belki", "Dedublüman"),
        ]
    };
    let r = merge_ranked("Dedublüman Belki", vec![], videos());
    assert_eq!(r[0].id, "o");
    // Asked for karaoke: no penalty, YouTube order decides.
    let r = merge_ranked("Dedublüman Belki karaoke", vec![], videos());
    assert_eq!(r[0].id, "k");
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
