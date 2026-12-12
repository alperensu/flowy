//! Akor çözümlemesi: önbellekteki ses dosyasını arka planda, düşük öncelikte çözer.
//! Ağdan hiçbir şey indirmez; tam önbellek dosyası yoksa `NeedsCache` bildirilir.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam_channel::Sender;
use flowy_audio::pcm::decode_mono;
use flowy_audio::realtime::lower_current_thread_priority;
use flowy_chords::{ANALYSIS_VERSION, Analysis, ChordAnalyzer};
use flowy_store::Store;

use crate::state::{ChordsState, CoreEvent};

/// Bu aralıktan sık ilerleme bildirilmez.
const PROGRESS_STEP: f32 = 0.04;

/// Dosyayı çözümler. İptalde `Ok(None)`.
pub(crate) fn analyze_file(
    path: &Path,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(f32),
) -> Result<Option<Analysis>, String> {
    let mut analyzer: Option<ChordAnalyzer> = None;
    let mut first_rate = 0u32;
    let mut rate_changed = false;
    let finished = decode_mono(path, cancel, |mono, rate, progress| {
        if analyzer.is_some() && rate != first_rate {
            // Çözümleyici ilk hızla kuruldu; sonrası yanlış zaman ekseni verirdi.
            rate_changed = true;
            return false;
        }
        first_rate = rate;
        let a = analyzer.get_or_insert_with(|| ChordAnalyzer::new(rate));
        a.push(mono);
        on_progress(progress);
        true
    })
    .map_err(|e| e.to_string())?;
    if rate_changed {
        return Err("örnekleme hızı akış ortasında değişti".to_string());
    }
    if !finished || cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    finish_analysis(analyzer)
}

/// Çözme bitti: hiç örnek gelmediyse (paketsiz ya da yalnız üst veri taşıyan dosya) başarısızlık.
fn finish_analysis(analyzer: Option<ChordAnalyzer>) -> Result<Option<Analysis>, String> {
    analyzer
        .map(|a| Some(a.finish()))
        .ok_or_else(|| "dosyada çözülebilir ses örneği yok".to_string())
}

pub(crate) fn stored(store: &Store, provider: &str, track_id: &str) -> Option<Analysis> {
    let json = store.chords_get(provider, track_id, ANALYSIS_VERSION)?;
    serde_json_from_str(&json)
}

fn serde_json_from_str(s: &str) -> Option<Analysis> {
    flowy_chords::from_json(s)
}

pub(crate) struct Job {
    pub key: String,
    pub provider: String,
    pub track_id: String,
    pub path: PathBuf,
    pub store: Store,
    pub events: Sender<CoreEvent>,
    pub cancel: Arc<AtomicBool>,
}

pub(crate) fn spawn(job: Job) {
    let spawned = std::thread::Builder::new()
        .name("akor-analiz".into())
        .spawn(move || run(job));
    if let Err(e) = spawned {
        eprintln!("[uyarı] flowy: akor analizi başlatılamadı: {e}");
    }
}

fn run(job: Job) {
    lower_current_thread_priority();
    let send = |state: ChordsState| {
        if !job.cancel.load(Ordering::Relaxed) {
            let _ = job.events.send(CoreEvent::Chords {
                key: job.key.clone(),
                state,
            });
        }
    };
    send(ChordsState::Progress(0.0));
    let mut last = 0.0f32;
    // Bozuk bir paket çözücüde paniğe yol açabilir: iş parçacığı sessizce ölüp ilerleme ekranı
    // takılı kalmasın, `Failed` gitsin.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        analyze_file(&job.path, &job.cancel, |p| {
            if p - last >= PROGRESS_STEP {
                last = p;
                send(ChordsState::Progress(p.min(0.99)));
            }
        })
    }))
    .unwrap_or_else(|_| Err("çözücü çöktü".to_string()));
    match result {
        Ok(Some(analysis)) => {
            if let Some(json) = flowy_chords::to_json(&analysis)
                && let Err(e) =
                    job.store
                        .chords_put(&job.provider, &job.track_id, ANALYSIS_VERSION, &json)
            {
                eprintln!("[uyarı] flowy: akorlar kaydedilemedi: {e}");
            }
            send(ChordsState::Ready(Arc::new(analysis)));
        }
        Ok(None) => {}
        Err(e) => {
            eprintln!("[uyarı] flowy: akor analizi başarısız: {e}");
            send(ChordsState::Failed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../flowy-audio/tests/fixtures/tone_44k.m4a")
    }

    #[test]
    fn analyzes_a_real_aac_file_with_progress() {
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let a = analyze_file(&fixture(), &cancel, |p| seen.push(p))
            .unwrap()
            .expect("tamamlandı");
        assert!(a.duration_ms > 1000, "{}", a.duration_ms);
        assert!(!a.segments.is_empty());
        assert!(seen.last().copied().unwrap_or(0.0) > 0.9);
        assert!(seen.windows(2).all(|w| w[0] <= w[1]));
        // 440 Hz: A perde sınıfı baskın, gitar/ukulele tablosunda karşılığı olan bir akor.
        assert_eq!(a.segments[0].start_ms, 0);
    }

    #[test]
    fn a_file_without_any_samples_is_a_failure_not_a_silent_cancel() {
        assert!(finish_analysis(None).is_err());
        assert!(
            finish_analysis(Some(ChordAnalyzer::new(44_100)))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn cancel_returns_none_and_bad_file_errors() {
        let cancel = AtomicBool::new(true);
        assert_eq!(analyze_file(&fixture(), &cancel, |_| {}), Ok(None));
        let live = AtomicBool::new(false);
        assert!(analyze_file(Path::new("yok.m4a"), &live, |_| {}).is_err());
    }
}
