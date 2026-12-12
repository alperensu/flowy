//! Canlı oynatma yolu probu (teşhis): çözüm + gerçek motor açılışı (`TrackSource::open`).
//! Motor gibi tek paylaşılan HTTP istemcisi kullanır; her şarkı için çözüm süresi + açılış
//! süresi (ilk sese kadar geçen sürenin ağ kısmı) yazılır.
//! `cargo test -p flowy-app --test probe_playback -- --ignored --nocapture`
use std::time::Instant;

use flowy_audio::decoder::TrackSource;
use flowy_audio::range_reader::default_client;
use flowy_plugin_api::{AudioProvider, MetadataProvider, Track};
use flowy_ytmusic::YtMusic;

type Job = (
    flowy_plugin_api::AudioStream,
    tokio::sync::oneshot::Sender<(u128, Result<(), String>)>,
);

#[tokio::test]
#[ignore]
async fn playback_probe() {
    let dir = std::env::var("PROBE_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("flowy-probe-playback"));
    std::fs::create_dir_all(&dir).unwrap();
    let yt = YtMusic::new(&dir).unwrap();
    let rounds: usize = std::env::var("PROBE_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    let pvg = yt.search("Motive pvg").await.unwrap();
    let r = yt.search("Motive").await.unwrap();
    let artist_id = r
        .artists
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("motive"))
        .or(r.artists.first())
        .map(|a| a.id.clone())
        .expect("sanatçı");
    let artist = yt.artist(&artist_id).await.unwrap();
    let pl_id = r
        .playlists
        .iter()
        .find(|p| p.title.contains("Presenting Motive"))
        .or(r.playlists.first())
        .map(|p| p.id.clone())
        .expect("liste");
    let pl = yt.playlist(&pl_id).await.unwrap();
    println!("liste '{}' {} şarkı", pl.summary.title, pl.tracks.len());
    let pl_tracks: Vec<Track> = pl.tracks.into_iter().take(15).collect();

    // Engelleyici istemci tek iş parçacığında yaşar (motor gibi, bağlantılar yeniden kullanılır).
    let (job_tx, job_rx) = std::sync::mpsc::channel::<Job>();
    let rw = yt.url_rewriter();
    let worker = std::thread::spawn(move || {
        let client = default_client();
        for (s, done) in job_rx {
            let t = Instant::now();
            let res = TrackSource::open(client.clone(), s, rw.clone(), 48_000, 2, 0, false)
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = done.send((t.elapsed().as_millis(), res));
        }
    });

    let mut ok_total = 0;
    let mut n_total = 0;
    let mut ttfa = vec![];
    for round in 0..rounds {
        for (label, list) in [
            (
                "pvg",
                pvg.tracks.iter().take(3).cloned().collect::<Vec<_>>(),
            ),
            ("top", artist.top_tracks.iter().take(6).cloned().collect()),
            ("pl", pl_tracks.clone()),
        ] {
            let label = format!("r{round}-{label}");
            let mut ok = 0;
            for t in &list {
                let title: String = t.title.chars().take(32).collect();
                let t0 = Instant::now();
                let r = yt.resolve_streams(t).await;
                let rms = t0.elapsed().as_millis();
                let s = match r {
                    Ok(v) => v[0].clone(),
                    Err(e) => {
                        println!(
                            "[{label}] {} {title:<32} resolve=FAIL {rms}ms {:?}: {}",
                            t.id, e.kind, e.message
                        );
                        continue;
                    }
                };
                let host = s.url.split('/').nth(2).unwrap_or("").to_string();
                let (tx, rx) = tokio::sync::oneshot::channel();
                job_tx.send((s, tx)).unwrap();
                let (oms, res) = rx.await.unwrap();
                match res {
                    Ok(()) => {
                        ok += 1;
                        ttfa.push(rms + oms);
                        println!(
                            "[{label}] {} {title:<32} resolve={rms}ms open=OK {oms}ms ttfa={}ms {host}",
                            t.id,
                            rms + oms
                        );
                    }
                    Err(e) => println!(
                        "[{label}] {} {title:<32} resolve={rms}ms open=FAIL {oms}ms {host}: {e}",
                        t.id
                    ),
                }
            }
            println!("[{label}] OZET {ok}/{}", list.len());
            ok_total += ok;
            n_total += list.len();
        }
    }
    drop(job_tx);
    worker.join().unwrap();
    ttfa.sort_unstable();
    let pct = |p: usize| {
        ttfa.get((ttfa.len() * p / 100).min(ttfa.len().saturating_sub(1)))
            .copied()
    };
    println!(
        "TOPLAM {ok_total}/{n_total} ttfa_ms p50={:?} p90={:?} max={:?}",
        pct(50),
        pct(90),
        ttfa.last()
    );
}
