//! Canlı ağ testleri: `cargo test -p flowy-ytmusic -- --ignored --nocapture`
use flowy_plugin_api::MetadataProvider;
use flowy_ytmusic::YtMusic;

fn client() -> std::sync::Arc<YtMusic> {
    let dir = std::env::temp_dir().join("flowy-ytmusic-live");
    std::fs::create_dir_all(&dir).unwrap();
    YtMusic::new(&dir).unwrap()
}

#[tokio::test]
#[ignore]
async fn search_album_artist_radio() {
    let yt = client();
    let r = yt.search("Sezen Aksu Gidiyorum").await.unwrap();
    println!(
        "tracks={} albums={} artists={} playlists={}",
        r.tracks.len(),
        r.albums.len(),
        r.artists.len(),
        r.playlists.len()
    );
    assert!(!r.tracks.is_empty());
    let first = &r.tracks[0];
    println!("ilk: {} - {}", first.artist_line(), first.title);

    let album_id = first.album.as_ref().expect("albüm bilgisi").id.clone();
    let album = yt.album(&album_id).await.unwrap();
    println!(
        "albüm: {} ({} şarkı)",
        album.summary.title,
        album.tracks.len()
    );
    assert!(!album.tracks.is_empty());

    let artist_id = first.artists[0].id.clone().expect("sanatçı id");
    let artist = yt.artist(&artist_id).await.unwrap();
    println!(
        "sanatçı: {} top={} albüm={} single={} benzer={}",
        artist.summary.name,
        artist.top_tracks.len(),
        artist.albums.len(),
        artist.singles.len(),
        artist.related.len()
    );

    let radio = yt.radio(&first.id).await.unwrap();
    println!("radyo: {} şarkı", radio.len());
    assert!(radio.len() >= 5);

    let sug = yt.search_suggestions("sezen").await.unwrap();
    println!("öneriler: {sug:?}");
    assert!(!sug.is_empty());
    assert!(yt.visitor_data().is_some());
}

#[tokio::test]
#[ignore]
async fn home_shelves() {
    let yt = client();
    let shelves = yt.home().await.unwrap();
    for s in &shelves {
        println!("raf: {} ({})", s.title, s.items.len());
    }
    assert!(!shelves.is_empty());
}

#[tokio::test]
#[ignore]
async fn playlist_from_charts() {
    let yt = client();
    let shelves = yt.home().await.unwrap();
    let pl = shelves
        .iter()
        .flat_map(|s| s.items.iter())
        .find_map(|i| match i {
            flowy_plugin_api::MediaItem::Playlist(p) => Some(p.id.clone()),
            _ => None,
        })
        .expect("ana sayfada çalma listesi");
    let p = yt.playlist(&pl).await.unwrap();
    println!("liste: {} ({} şarkı)", p.summary.title, p.tracks.len());
    assert!(!p.tracks.is_empty());
}

#[tokio::test]
#[ignore]
async fn resolve_streams_range_beyond_2mib_is_206() {
    use flowy_plugin_api::{AudioProvider, MetadataProvider};
    let yt = client();
    let r = yt.search("Sezen Aksu Gidiyorum").await.unwrap();
    let track = &r.tracks[0];
    let streams = yt.resolve_streams(track).await.unwrap();
    let s = &streams[0];
    println!(
        "codec={:?} bitrate={} expires_at={:?} loudness={:?}",
        s.codec, s.bitrate, s.expires_at, s.loudness_db
    );
    let http = reqwest::Client::builder()
        .user_agent(&s.headers[0].1)
        .connect_timeout(std::time::Duration::from_millis(1500))
        .build()
        .unwrap();
    let rw = yt.url_rewriter();
    let mut url = rw.rewrite(&s.url);
    let mut resp = http
        .get(&url)
        .header("Range", "bytes=2097152-2162687")
        .send()
        .await;
    if resp.is_err()
        && let Some(alt) = rw.failover(&url)
    {
        println!("yedek düğüm kullanıldı");
        url = alt;
        resp = http
            .get(&url)
            .header("Range", "bytes=2097152-2162687")
            .send()
            .await;
    }
    let resp = resp.unwrap();
    println!("durum: {}", resp.status());
    assert_eq!(resp.status().as_u16(), 206);
}
