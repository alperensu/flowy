//! Canlı ölçüm (ağ kullanır, varsayılan olarak çalışmaz):
//! `FLOWY_SAMPLE_IDS=<dosya> cargo test -p flowy-import --test live_sample -- --ignored --nocapture`
//! Dosyada satır başına bir Spotify şarkı kimliği bulunur. Yalnız toplu sayılar yazılır.

use std::sync::Arc;

use flowy_import::{ImportProgress, Importer, MatchOutcome};
use flowy_ytmusic::YtMusic;

fn ids() -> Vec<String> {
    let p = std::env::var("FLOWY_SAMPLE_IDS").expect("FLOWY_SAMPLE_IDS");
    std::fs::read_to_string(p)
        .unwrap()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn sample_full_import() {
    keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
    let dir = tempfile::tempdir().unwrap();
    let entry = keyring::Entry::new("flowy-import-live-test", "anon").unwrap();
    let yt: Arc<YtMusic> = YtMusic::with_keyring_entry(dir.path(), entry).unwrap();
    let imp = Importer::new(yt).unwrap();
    let ids = ids();
    let text = ids
        .iter()
        .map(|i| format!("https://open.spotify.com/track/{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let t0 = std::time::Instant::now();
    let (mut rx, h) = imp.import(&text);
    let (mut waiting, mut episodes) = (false, 0);
    while let Some(p) = rx.recv().await {
        if !matches!(p, ImportProgress::Waiting { .. }) {
            waiting = false;
        }
        match p {
            ImportProgress::Reading { done, total } if done.is_multiple_of(25) => {
                println!("okundu {done}/{total} t={:?}", t0.elapsed());
            }
            ImportProgress::Waiting { secs, done, total } => {
                if !waiting {
                    episodes += 1;
                    println!(
                        "bekleme basladi: {secs} sn ({done}/{total}) t={:?}",
                        t0.elapsed()
                    );
                }
                waiting = true;
            }
            ImportProgress::Listed { total, .. } => {
                println!("eslestirme basliyor {total} t={:?}", t0.elapsed())
            }
            _ => {}
        }
    }
    let r = h.await.unwrap();
    let r = match r {
        Ok(r) => r,
        Err(e) => {
            println!("HATA: {e}");
            return;
        }
    };
    let (mut m, mut u, mut nf, mut unread) = (0, 0, 0, 0);
    let (mut k_nf, mut k_lim, mut k_net) = (0, 0, 0);
    let mut reasons = std::collections::BTreeMap::<String, usize>::new();
    for it in &r.items {
        match &it.outcome {
            MatchOutcome::Matched { .. } => m += 1,
            MatchOutcome::Uncertain { .. } => u += 1,
            MatchOutcome::NotFound => nf += 1,
            MatchOutcome::Failed { reason, kind } => {
                match kind {
                    flowy_import::FailKind::NotFound => k_nf += 1,
                    flowy_import::FailKind::SpotifyLimit => k_lim += 1,
                    flowy_import::FailKind::Network => k_net += 1,
                }
                unread += 1;
                *reasons.entry(reason.clone()).or_default() += 1;
            }
        }
    }
    println!(
        "SONUC n={} eslesti={m} belirsiz={u} bulunamadi={nf} basarisiz={unread} (spotify_yok={k_nf} spotify_siniri={k_lim} ag={k_net}) bekleme_sayisi={episodes} sure={:?}",
        r.items.len(),
        t0.elapsed()
    );
    println!("durduruldu: {:?}", r.stopped);
    if std::env::var("FLOWY_SAMPLE_DETAIL").is_ok() {
        // Yalnız yerel inceleme için: eşleşmeyenler ve elle kontrol edilecek eşleşmeler.
        let mut k = 0usize;
        for it in &r.items {
            let src = format!(
                "{} - {:?} {}s",
                it.source.title,
                it.source.artists,
                it.source.duration_ms.unwrap_or(0) / 1000
            );
            match &it.outcome {
                MatchOutcome::Matched { track, confidence } => {
                    k += 1;
                    if k.is_multiple_of(6)
                        || std::env::var("FLOWY_SAMPLE_DETAIL").as_deref() == Ok("all")
                    {
                        println!(
                            "EL OK {confidence:.2} | {src} => {} - {:?} {}s",
                            track.title,
                            track
                                .artists
                                .iter()
                                .map(|a| a.name.as_str())
                                .collect::<Vec<_>>(),
                            track.duration_ms.unwrap_or(0) / 1000
                        );
                    }
                }
                MatchOutcome::Uncertain {
                    best, confidence, ..
                } => println!(
                    "EL ?? {confidence:.2} | {src} => {} - {:?} {}s",
                    best.title,
                    best.artists
                        .iter()
                        .map(|a| a.name.as_str())
                        .collect::<Vec<_>>(),
                    best.duration_ms.unwrap_or(0) / 1000
                ),
                MatchOutcome::NotFound => println!("EL -- | {src}"),
                MatchOutcome::Failed { reason, kind } => {
                    println!("EL !! {kind:?} {reason} | {src}")
                }
            }
        }
    }
    println!("sebepler: {reasons:?}");
}
