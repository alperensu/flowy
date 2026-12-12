//! Canlı teşhis: "kayıp" görünen parçalar neden bulunamıyor/çalınamıyor?
//! `cargo test -p flowy-ytmusic --test missing_tracks -- --ignored --nocapture`
//! Kimlikler `FLOWY_DIAG_IDS` (virgüllü) ile değiştirilebilir.
use flowy_plugin_api::{AudioProvider, MetadataProvider, Track};
use flowy_ytmusic::YtMusic;

const DEFAULT_IDS: &str = "4EMnqhiFdQI,GSM8WGYuxpA";

fn ascii(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'ı' | 'İ' => 'i',
            'ş' | 'Ş' => 's',
            'ğ' | 'Ğ' => 'g',
            'ü' | 'Ü' => 'u',
            'ö' | 'Ö' => 'o',
            'ç' | 'Ç' => 'c',
            c => c,
        })
        .collect()
}

fn pos(tracks: &[Track], id: &str) -> String {
    match tracks.iter().position(|t| t.id == id) {
        Some(i) => format!("#{} / {}", i + 1, tracks.len()),
        None => format!("YOK ({} sonuç)", tracks.len()),
    }
}

#[tokio::test]
#[ignore]
async fn diagnose_missing_tracks() {
    let dir = std::env::temp_dir().join("flowy-ytmusic-diag");
    std::fs::create_dir_all(&dir).unwrap();
    let yt = YtMusic::new(&dir).unwrap();
    let rp = rustypipe::client::RustyPipe::builder()
        .storage_dir(&dir)
        .build()
        .unwrap();
    let ids = std::env::var("FLOWY_DIAG_IDS").unwrap_or_else(|_| DEFAULT_IDS.into());
    for id in ids.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        println!("\n===== {id} =====");
        let q = rp.query();
        let mut title = String::new();
        let mut artist = String::new();
        match q.music_details(id).await {
            Ok(d) => {
                let t = &d.track;
                title = t.name.clone();
                artist = t
                    .artists
                    .first()
                    .map(|a| a.name.clone())
                    .unwrap_or_default();
                println!(
                    "music_details: '{}' artists={:?} album={:?} type={:?} dur={:?}",
                    t.name,
                    t.artists.iter().map(|a| &a.name).collect::<Vec<_>>(),
                    t.album.as_ref().map(|a| &a.name),
                    t.track_type,
                    t.duration
                );
            }
            Err(e) => println!("music_details HATA: {e}"),
        }
        match q.player(id).await {
            Ok(p) => {
                println!(
                    "player: '{:?}' len={}s live={} audio_streams={}",
                    p.details.name,
                    p.details.duration,
                    p.details.is_live,
                    p.audio_streams.len()
                );
                for a in &p.audio_streams {
                    println!(
                        "   itag={} {:?} br={} drm={:?}",
                        a.itag, a.codec, a.bitrate, a.drm_track_type
                    );
                }
            }
            Err(e) => println!("player HATA: {e}"),
        }
        if title.is_empty() {
            continue;
        }
        let queries = [
            title.clone(),
            format!("{artist} {title}"),
            ascii(&title),
            ascii(&format!("{artist} {title}")),
        ];
        for qs in &queries {
            match yt.search(qs).await {
                Ok(r) => println!("search({qs:?}) merged: {}", pos(&r.tracks, id)),
                Err(e) => println!("search({qs:?}) HATA: {e:?}"),
            }
            match yt.search_tracks_more(qs, 3).await {
                Ok(r) => println!("search_tracks_more({qs:?}): {}", pos(&r, id)),
                Err(e) => println!("search_tracks_more({qs:?}) HATA: {e:?}"),
            }
            let qr = rp.query();
            if let Ok(s) = qr.music_search_tracks(qs).await {
                println!(
                    "   raw songs: {}",
                    pos(
                        &s.items
                            .items
                            .iter()
                            .map(flowy_ytmusic::mapping::map_track)
                            .collect::<Vec<_>>(),
                        id
                    )
                );
            }
            if let Ok(s) = qr.music_search_videos(qs).await {
                println!(
                    "   raw videos: {}",
                    pos(
                        &s.items
                            .items
                            .iter()
                            .map(flowy_ytmusic::mapping::map_track)
                            .collect::<Vec<_>>(),
                        id
                    )
                );
            }
        }
        match yt.search_suggestions(&title).await {
            Ok(s) => println!("suggestions({title:?}): {s:?}"),
            Err(e) => println!("suggestions HATA: {e:?}"),
        }
        let tr = Track {
            provider: "ytmusic".into(),
            id: id.into(),
            title: title.clone(),
            artists: vec![],
            album: None,
            duration_ms: None,
            thumbnails: vec![],
            explicit: false,
            view_count: None,
        };
        match yt.resolve_streams(&tr).await {
            Ok(s) => {
                println!("resolve_streams: {} akış", s.len());
                for a in s.iter().take(4) {
                    println!("   {:?} br={}", a.codec, a.bitrate);
                }
            }
            Err(e) => println!("resolve_streams HATA: {e:?}"),
        }
    }
}
