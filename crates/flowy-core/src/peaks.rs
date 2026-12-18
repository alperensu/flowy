//! Dalga biçimi tepeleri: önbellekteki ses dosyası arka planda, düşük öncelikle çözülür ve
//! sabit sayıda (400) tepe değerine indirilir. Akor çözümlemesiyle aynı çözücü kullanılır
//! (`flowy_audio::pcm::decode_mono`); ağdan hiçbir şey indirilmez, arayüz iş parçacığında
//! çözme yapılmaz. Sonuç `track_peaks` tablosunda saklanır.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam_channel::Sender;
use flowy_audio::pcm::decode_mono;
use flowy_audio::realtime::lower_current_thread_priority;
use flowy_store::Store;

use crate::state::CoreEvent;

/// Hesaplama sürümü: algoritma değişirse artar, eski kayıtlar yeniden hesaplanır.
pub const PEAKS_VERSION: u32 = 1;
/// Parça başına tepe sayısı.
pub const BUCKETS: usize = 400;
/// İnce pencere (örnek sayısı): önce bu pencerelerin tepeleri, sonra `BUCKETS`'a indirilir.
const WINDOW: usize = 2048;

/// Çözülen örneklerden tepe çıkarır; toplam uzunluğu önceden bilmez.
#[derive(Default)]
pub struct PeakBuilder {
    fine: Vec<f32>,
    max: f32,
    sum_sq: f64,
    count: usize,
}

impl PeakBuilder {
    pub fn push(&mut self, mono: &[f32]) {
        for &s in mono {
            let a = s.abs();
            if a > self.max {
                self.max = a;
            }
            self.sum_sq += f64::from(s) * f64::from(s);
            self.count += 1;
            if self.count == WINDOW {
                self.flush();
            }
        }
    }

    fn flush(&mut self) {
        if self.count == 0 {
            return;
        }
        let rms = (self.sum_sq / self.count as f64).sqrt() as f32;
        // Tepe ile ortalama güç karışımı: yalnız tek tük tıkırtı çubuğu şişirmez.
        self.fine.push(0.4 * self.max + 0.6 * rms * 1.6);
        self.max = 0.0;
        self.sum_sq = 0.0;
        self.count = 0;
    }

    /// `buckets` değerli tepe vektörü (0..=255); hiç örnek yoksa `None`.
    pub fn finish(mut self, buckets: usize) -> Option<Vec<u8>> {
        self.flush();
        let n = self.fine.len();
        if n == 0 || buckets == 0 {
            return None;
        }
        let mut out: Vec<f32> = (0..buckets)
            .map(|b| {
                let start = (b * n / buckets).min(n - 1);
                let end = ((b + 1) * n / buckets).clamp(start + 1, n);
                self.fine[start..end].iter().copied().fold(0.0, f32::max)
            })
            .collect();
        // En yüksek %1'lik dilim bir tıkırtı olabilir: ölçek 99. yüzdelikten alınır.
        let mut sorted = out.clone();
        sorted.sort_by(f32::total_cmp);
        let top = sorted[(sorted.len() * 99 / 100).min(sorted.len() - 1)].max(1e-6);
        if sorted[sorted.len() - 1] <= 1e-6 {
            // Tam sessiz dosya: düz çizgi.
            return Some(vec![0; buckets]);
        }
        for v in &mut out {
            // Kök sıkıştırması: sessiz bölümler de görünür kalır.
            *v = (*v / top).min(1.0).sqrt();
        }
        Some(out.iter().map(|v| (v * 255.0).round() as u8).collect())
    }
}

/// Dosyayı çözümler. İptalde `Ok(None)`.
pub(crate) fn peaks_of_file(path: &Path, cancel: &AtomicBool) -> Result<Option<Vec<u8>>, String> {
    let mut builder = PeakBuilder::default();
    let finished = decode_mono(path, cancel, |mono, _rate, _progress| {
        builder.push(mono);
        true
    })
    .map_err(|e| e.to_string())?;
    if !finished || cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    builder
        .finish(BUCKETS)
        .map(Some)
        .ok_or_else(|| "dosyada çözülebilir ses örneği yok".to_string())
}

pub(crate) fn stored(store: &Store, provider: &str, track_id: &str) -> Option<Vec<u8>> {
    store
        .peaks_get(provider, track_id, PEAKS_VERSION)
        .filter(|p| p.len() == BUCKETS)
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
        .name("dalga-biçimi".into())
        .spawn(move || run(job));
    if let Err(e) = spawned {
        eprintln!("[uyarı] flowy: dalga biçimi başlatılamadı: {e}");
    }
}

fn run(job: Job) {
    lower_current_thread_priority();
    // Bozuk bir paket çözücüde paniğe yol açabilir: iş parçacığı sessizce ölsün, arayüz dalgasız kalsın.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        peaks_of_file(&job.path, &job.cancel)
    }))
    .unwrap_or_else(|_| Err("çözücü çöktü".to_string()));
    match result {
        Ok(Some(peaks)) => {
            if let Err(e) = job
                .store
                .peaks_put(&job.provider, &job.track_id, PEAKS_VERSION, &peaks)
            {
                eprintln!("[uyarı] flowy: dalga biçimi kaydedilemedi: {e}");
            }
            if !job.cancel.load(Ordering::Relaxed) {
                let _ = job.events.send(CoreEvent::Peaks {
                    key: job.key,
                    peaks: Arc::new(peaks),
                });
            }
        }
        Ok(None) => {}
        Err(e) => eprintln!("[uyarı] flowy: dalga biçimi hesaplanamadı: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../flowy-audio/tests/fixtures/tone_44k.m4a")
    }

    #[test]
    fn real_file_gives_a_full_bucket_vector() {
        let cancel = AtomicBool::new(false);
        let peaks = peaks_of_file(&fixture(), &cancel)
            .unwrap()
            .expect("tamamlandı");
        assert_eq!(peaks.len(), BUCKETS);
        assert!(peaks.iter().any(|&p| p > 100), "{peaks:?}");
    }

    #[test]
    fn cancel_returns_none_and_bad_file_errors() {
        let cancel = AtomicBool::new(true);
        assert_eq!(peaks_of_file(&fixture(), &cancel), Ok(None));
        let live = AtomicBool::new(false);
        assert!(peaks_of_file(Path::new("yok.m4a"), &live).is_err());
    }

    #[test]
    fn loud_part_is_taller_than_quiet_part_and_scale_is_normalized() {
        let mut b = PeakBuilder::default();
        // İlk yarı sessiz (0,05), ikinci yarı yüksek (0,8) kare dalga.
        for i in 0..(WINDOW * 400) {
            let amp = if i < WINDOW * 200 { 0.05 } else { 0.8 };
            b.push(&[if i % 2 == 0 { amp } else { -amp }]);
        }
        let p = b.finish(40).unwrap();
        assert_eq!(p.len(), 40);
        assert!(p[0] < p[39], "{p:?}");
        assert_eq!(*p.iter().max().unwrap(), 255);
        assert!(p[5] > 0, "sessiz bölüm de görünür kalır");
    }

    #[test]
    fn short_input_still_fills_every_bucket_and_silence_is_flat() {
        let mut b = PeakBuilder::default();
        b.push(&vec![0.5; 3000]);
        let p = b.finish(BUCKETS).unwrap();
        assert_eq!(p.len(), BUCKETS);
        assert!(p.iter().all(|&v| v > 0));
        let mut s = PeakBuilder::default();
        s.push(&vec![0.0; 10_000]);
        assert_eq!(s.finish(8).unwrap(), vec![0; 8]);
        assert_eq!(PeakBuilder::default().finish(8), None);
    }

    #[test]
    fn one_click_does_not_flatten_the_rest() {
        let mut b = PeakBuilder::default();
        for i in 0..(WINDOW * 400) {
            let amp = if i == WINDOW * 100 { 1.0 } else { 0.3 };
            b.push(&[if i % 2 == 0 { amp } else { -amp }]);
        }
        let p = b.finish(BUCKETS).unwrap();
        // 99. yüzdelikten ölçeklendiği için tıkırtı dışındaki bölümler tavana yakındır.
        let rest = p.iter().filter(|&&v| v > 200).count();
        assert!(rest >= BUCKETS - 6, "{rest}");
    }
}
