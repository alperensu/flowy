//! Canlı gecikme probu (teşhis): çözüm, ilk Range okuması ve çözücü açılışı ayrı ayrı.
//! `cargo test -p flowy-app --test probe_latency -- --ignored --nocapture`
//! `PROBE_URLS=<dosya>` verilirse akış adreslerinin yalnız ana makine + yolu oraya yazılır.
use std::io::{Read, Seek, SeekFrom};
use std::time::Instant;

use flowy_audio::decoder::{DurationHints, TrackDecoder, TrackSource};
use flowy_audio::range_reader::{RangeReader, default_client};
use flowy_plugin_api::{AudioProvider, MetadataProvider};
use flowy_ytmusic::YtMusic;

#[tokio::test]
#[ignore]
async fn latency_probe() {
    let dir = std::env::var("PROBE_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("flowy-probe-latency"));
    std::fs::create_dir_all(&dir).unwrap();
    let yt = YtMusic::new(&dir).unwrap();
    let t0 = Instant::now();
    let r = yt.search("Motive").await.unwrap();
    println!(
        "ilk arama (ziyaretçi verisi dahil) {}ms",
        t0.elapsed().as_millis()
    );
    let mut resolved = vec![];
    for t in r.tracks.iter().take(10) {
        let t1 = Instant::now();
        match yt.resolve_streams(t).await {
            Ok(s) => resolved.push((t.clone(), s[0].clone(), t1.elapsed().as_millis())),
            Err(e) => println!("{} çözüm FAIL {e}", t.id),
        }
    }
    if let Ok(p) = std::env::var("PROBE_URLS") {
        // Yalnız ana makine + yol: imzalı sorgu (ip=, sig=) dosyaya yazılmaz.
        let urls: Vec<&str> = resolved
            .iter()
            .map(|(_, s, _)| s.url.split(['?', '#']).next().unwrap_or(""))
            .collect();
        std::fs::write(p, urls.join("\n")).unwrap();
    }
    let rw = yt.url_rewriter();
    tokio::task::spawn_blocking(move || {
        // Motorla aynı: tek paylaşılan istemci (bağlantı yeniden kullanımı).
        let client = default_client();
        for (t, s, resolve) in resolved {
            let a = Instant::now();
            let mut reader = RangeReader::new(client.clone(), s.clone(), rw.clone()).unwrap();
            let mut head = Vec::new();
            let head_ok = reader
                .by_ref()
                .take(256 * 1024)
                .read_to_end(&mut head)
                .is_ok();
            let first = a.elapsed().as_millis();
            reader.seek(SeekFrom::Start(0)).unwrap();
            let b = Instant::now();
            let hints = DurationHints {
                sidx_ms: None,
                estimate_ms: None,
            };
            let dec_ok = TrackDecoder::open(reader, hints).is_ok();
            let dec = b.elapsed().as_millis();
            let c = Instant::now();
            let full_ok =
                TrackSource::open(client.clone(), s, rw.clone(), 48_000, 2, 0, false).is_ok();
            println!(
                "{} {:<28} resolve={resolve}ms ilk256KiB={first}ms({head_ok}) decoder_open={dec}ms({dec_ok}) TrackSource::open(2.kez)={}ms({full_ok})",
                t.id,
                t.title.chars().take(28).collect::<String>(),
                c.elapsed().as_millis(),
            );
        }
    })
    .await
    .unwrap();
}
