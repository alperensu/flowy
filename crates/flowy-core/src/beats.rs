//! Beat grids for beat-matched transitions: measured in the background, at low priority, from
//! a complete cached file (nothing is downloaded for it) and kept in `track_beats`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use flowy_audio::beat::beats_of_file;
use flowy_audio::realtime::lower_current_thread_priority;
use flowy_audio::{BeatGrid, SongBeats};
use flowy_store::{Store, StoredBeats};

/// Rises when the measurement changes; older rows are measured again.
const BEATS_VERSION: u32 = 1;

pub(crate) fn stored(store: &Store, provider: &str, track_id: &str) -> Option<SongBeats> {
    let row = store.beats_get(provider, track_id, BEATS_VERSION)?;
    let grid = |g: Option<(f64, f64)>| {
        g.map(|(period_ms, anchor_ms)| BeatGrid {
            period_ms,
            anchor_ms,
        })
        .filter(BeatGrid::is_plausible)
    };
    Some(SongBeats {
        head: grid(row.head),
        tail: grid(row.tail),
    })
}

fn save(store: &Store, provider: &str, track_id: &str, beats: SongBeats) {
    let row = |g: Option<BeatGrid>| g.map(|g| (g.period_ms, g.anchor_ms));
    let beats = StoredBeats {
        head: row(beats.head),
        tail: row(beats.tail),
    };
    if let Err(e) = store.beats_put(provider, track_id, BEATS_VERSION, beats) {
        eprintln!("[uyarı] flowy: vuruş ölçümü kaydedilemedi: {e}");
    }
}

pub(crate) struct Job {
    pub provider: String,
    pub track_id: String,
    pub path: PathBuf,
    pub store: Store,
    pub cancel: Arc<AtomicBool>,
    /// Called once when the job ends, however it ends.
    pub done: Box<dyn FnOnce() + Send>,
}

pub(crate) fn spawn(job: Job) {
    let spawned = std::thread::Builder::new()
        .name("vuruş-ölçümü".into())
        .spawn(move || run(job));
    if let Err(e) = spawned {
        eprintln!("[uyarı] flowy: vuruş ölçümü başlatılamadı: {e}");
    }
}

fn run(job: Job) {
    lower_current_thread_priority();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        beats_of_file(&job.path, &job.cancel)
    }));
    match result {
        Ok(Ok(Some(beats))) => {
            if !job.cancel.load(Ordering::Relaxed) {
                save(&job.store, &job.provider, &job.track_id, beats);
            }
        }
        Ok(Ok(None)) => {}
        Ok(Err(e)) => eprintln!("[uyarı] flowy: vuruş ölçülemedi: {e}"),
        Err(_) => eprintln!("[uyarı] flowy: vuruş ölçülemedi: çözücü çöktü"),
    }
    (job.done)();
}
