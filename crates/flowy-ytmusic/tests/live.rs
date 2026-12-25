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

/// Kapsam probu: Şarkılar / Videolar / karışık arama sayıları, bölge ve dil ile/siz.
#[tokio::test]
#[ignore]
async fn search_coverage_probe() {
    use rustypipe::client::RustyPipe;
    use rustypipe::param::{Country, Language};
    let dir = std::env::temp_dir().join("flowy-ytmusic-probe");
    std::fs::create_dir_all(&dir).unwrap();
    let rp = RustyPipe::builder()
        .storage_dir(&dir)
        .no_botguard()
        .no_reporter()
        .build()
        .unwrap();
    let queries = [
        "Sezen Aksu Gidiyorum",
        "Ezhel Geceler",
        "Dedublüman Belki",
        "Manuş Baba Dönersen Islık Çal",
        "Model Değmesin Ellerimiz",
    ];
    for (label, tr) in [("varsayılan(US/en)", false), ("TR/tr", true)] {
        for q in queries {
            let mut qr = rp.query();
            if tr {
                qr = qr.country(Country::Tr).lang(Language::Tr);
            }
            let (s, v, m) = tokio::join!(
                qr.music_search_tracks(q),
                qr.music_search_videos(q),
                qr.music_search_main(q)
            );
            let n = |r: Result<usize, String>| {
                r.map_or_else(|e| format!("HATA({e})"), |n| n.to_string())
            };
            println!(
                "[{label}] {q:?}: şarkı={} video={} karışık={}",
                n(s.as_ref()
                    .map(|r| r.items.items.len())
                    .map_err(|e| e.to_string())),
                n(v.as_ref()
                    .map(|r| r.items.items.len())
                    .map_err(|e| e.to_string())),
                n(m.map(|r| r.items.items.len()).map_err(|e| e.to_string())),
            );
            if let Ok(s) = &s {
                let top: Vec<_> = s
                    .items
                    .items
                    .iter()
                    .take(3)
                    .map(|t| t.name.as_str())
                    .collect();
                println!("    şarkı ilk3: {top:?}");
            }
            if let Ok(v) = v {
                let top: Vec<_> = v
                    .items
                    .items
                    .iter()
                    .take(3)
                    .map(|t| t.name.as_str())
                    .collect();
                println!("    video ilk3: {top:?}");
            }
        }
    }
}

/// Yalnızca "Videolar"da olan kayıtlar birleşik aramada görünür ve çözümleyici onları
/// çalınabilir akışa çevirir (AAC/itag 140 beklenir).
#[tokio::test]
#[ignore]
async fn video_results_are_merged_and_playable() {
    use flowy_plugin_api::{AudioProvider, MetadataProvider};
    let yt = client();
    let r = yt.search("Dedublüman Belki").await.unwrap();
    let songs = yt.search_tracks_more("Dedublüman Belki", 0).await.unwrap();
    println!(
        "birleşik={} (search) / {} (search_tracks_more)",
        r.tracks.len(),
        songs.len()
    );
    assert!(r.tracks.len() > 20, "video sonuçları eklenmedi");
    let mut ids = std::collections::HashSet::new();
    assert!(
        r.tracks.iter().all(|t| ids.insert(t.id.clone())),
        "yinelenen kimlik"
    );
    let more = yt.search_tracks_more("Dedublüman Belki", 1).await.unwrap();
    println!("2. sayfa ile={}", more.len());
    assert!(more.len() > songs.len());
    // Son sonuçlar video kaynaklıdır; birkaçını çözümle.
    let mut ok = 0;
    for t in r.tracks.iter().rev().take(3) {
        match yt.resolve_streams(t).await {
            Ok(s) => {
                println!(
                    "{}: {} akış, codec={:?}",
                    t.title,
                    s.len(),
                    s.iter()
                        .map(|x| format!("{:?}", x.codec))
                        .collect::<Vec<_>>()
                );
                if !s.is_empty() {
                    ok += 1;
                }
            }
            Err(e) => println!("{}: çözümlenemedi {:?}", t.title, e.kind),
        }
    }
    assert!(ok >= 1, "hiçbir video çalınabilir akışa çözülmedi");
}

#[tokio::test]
#[ignore]
async fn monthly_audience_probe() {
    let yt = client();
    let r = yt.search("Sezen Aksu Gidiyorum").await.unwrap();
    let id = r.tracks[0].artists[0].id.clone().unwrap();
    println!("aylık kitle: {:?}", yt.artist_monthly_audience(&id).await);
}

#[tokio::test]
#[ignore]
async fn artist_releases_probe() {
    // Duman (tek sayfa) ve Armin van Buuren (çok sayfa; yalnız ilk ikisi istenir).
    let yt = client();
    for (name, pages) in [("Duman", 1), ("Armin van Buuren", 2)] {
        let found = yt.search(name).await.unwrap();
        let id = found.artists[0].id.clone();
        let sizes: Vec<_> = yt.artist(&id).await.unwrap().summary.thumbnails;
        let sizes: Vec<_> = sizes.iter().map(|t| (t.width, t.height)).collect();
        println!("{name} görselleri: {sizes:?}");
        let mut next: Option<String> = None;
        for page in 0..pages {
            let p = yt.artist_releases(&id, next.as_deref()).await.unwrap();
            println!("{name} sayfa {page}: {} yayın", p.releases.len());
            for r in p.releases.iter().take(4) {
                println!("  {} {:?} {:?}", r.title, r.kind, r.year);
            }
            assert!(p.ordered && !p.releases.is_empty());
            next = p.next;
        }
    }
}
