//! Folder scanner: walks a root, reads tags on two worker threads and writes the catalog in
//! batches. A scan that finished without cancellation or directory errors is "complete" and is
//! the only kind that may mark unseen files `missing`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use anyhow::Context;
use flowy_store::{LocalArtwork, LocalRoot, LocalTrackIndex, LocalTrackRecord, Store};
use walkdir::WalkDir;

use crate::access::{self, is_link_like};
use crate::cover;
use crate::tags::{self, ParsedTags};

/// Deepest folder level scanned below a root.
pub const MAX_DEPTH: usize = 32;
/// Parsing threads.
pub const DEFAULT_WORKERS: usize = 2;
/// Rows per database transaction.
pub const BATCH_SIZE: usize = 100;

#[derive(Clone)]
pub struct ScanOptions {
    /// Directory for cover thumbnails (created on demand).
    pub cache_dir: PathBuf,
    /// Set to `true` from any thread to stop the scan.
    pub cancel: Arc<AtomicBool>,
    pub workers: usize,
    pub batch_size: usize,
}

impl ScanOptions {
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            cache_dir: cache_dir.into(),
            cancel: Arc::new(AtomicBool::new(false)),
            workers: DEFAULT_WORKERS,
            batch_size: BATCH_SIZE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScanPhase {
    #[default]
    Walking,
    Reading,
    Finishing,
}

/// Counters handed to the progress callback.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanProgress {
    pub phase: ScanPhase,
    /// Supported audio files found so far.
    pub files_seen: u64,
    /// Files whose tags were read (or that failed).
    pub parsed: u64,
    /// Files to read in total (known once walking ends).
    pub to_parse: u64,
    pub errors: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub files_seen: u64,
    pub parsed: u64,
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
    pub moved: u64,
    /// Rows marked missing by this scan (only when `complete`).
    pub missing: u64,
    pub errors: u64,
    pub cancelled: bool,
    /// True when missing state was reconciled.
    pub complete: bool,
}

struct Candidate {
    rel: String,
    size: u64,
    mtime_ms: i64,
}

struct Job {
    cand: Candidate,
    existing_id: Option<String>,
}

struct Done {
    job: Job,
    result: anyhow::Result<(ParsedTags, Option<cover::StoredCover>)>,
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Lists the supported files below `root`. Returns the candidates and whether every directory
/// could be read.
fn walk(
    root: &Path,
    opts: &ScanOptions,
    progress: &mut dyn FnMut(&ScanProgress),
    counters: &mut ScanProgress,
) -> (Vec<Candidate>, bool, bool) {
    let mut found = Vec::new();
    let mut clean = true;
    let iter = WalkDir::new(root)
        .max_depth(MAX_DEPTH)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            // Never enter links or junctions.
            e.depth() == 0 || e.metadata().map(|m| !is_link_like(&m)).unwrap_or(false)
        });
    for entry in iter {
        if opts.cancel.load(Ordering::Relaxed) {
            return (found, clean, true);
        }
        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                clean = false;
                counters.errors += 1;
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        if tags::container_for_ext(entry.path().extension().unwrap_or_default()).is_none() {
            continue;
        }
        let Ok(rel) = access::rel_of(root, entry.path()) else {
            counters.errors += 1;
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            clean = false;
            counters.errors += 1;
            continue;
        };
        found.push(Candidate {
            rel,
            size: meta.len(),
            mtime_ms: mtime_ms(&meta),
        });
        counters.files_seen += 1;
        if counters.files_seen.is_multiple_of(200) {
            progress(counters);
        }
    }
    (found, clean, false)
}

fn record_from(
    root: &LocalRoot,
    id: String,
    cand: &Candidate,
    tags: ParsedTags,
    cover: Option<&cover::StoredCover>,
) -> LocalTrackRecord {
    LocalTrackRecord {
        tag_sig: tags.signature(),
        id,
        root_id: root.id.clone(),
        rel_path: cand.rel.clone(),
        size_bytes: cand.size,
        mtime_ms: cand.mtime_ms,
        container: tags.container.to_string(),
        duration_ms: tags.duration_ms,
        title: tags.title,
        artists: tags.artists,
        album: tags.album,
        album_artist: tags.album_artist,
        disc_no: tags.disc_no,
        track_no: tags.track_no,
        year: tags.year,
        cover_key: cover.map(|c| c.key.clone()),
        available: true,
    }
}

fn parse_one(
    root: &Path,
    cand: &Candidate,
    cache_dir: &Path,
) -> anyhow::Result<(ParsedTags, Option<cover::StoredCover>)> {
    let (file, _len) = access::open_under_root(root, &cand.rel)?;
    let mut parsed = tags::read_tags(file, &cand.rel)?;
    // A bad cover never costs the track.
    let stored = parsed
        .cover
        .take()
        .and_then(|data| cover::store_cover(&data, cache_dir).ok());
    Ok((parsed, stored))
}

/// Scans one root. Errors (unreadable root, database failure) leave the catalog's missing state
/// untouched; per-file problems only count in `errors`.
pub fn scan_root(
    store: &Store,
    root: &LocalRoot,
    opts: &ScanOptions,
    progress: &mut dyn FnMut(&ScanProgress),
) -> anyhow::Result<ScanReport> {
    let root_path = Path::new(&root.path);
    let canon = access::canonical_root(root_path).context("kitaplık klasörü okunamıyor")?;
    let mut counters = ScanProgress::default();
    let mut report = ScanReport::default();

    let (candidates, walk_clean, cancelled) = walk(&canon, opts, progress, &mut counters);
    if cancelled {
        report.cancelled = true;
        report.files_seen = counters.files_seen;
        report.errors = counters.errors;
        return Ok(report);
    }

    let index = store.local_track_index(&root.id)?;
    let by_rel: HashMap<&str, &LocalTrackIndex> =
        index.iter().map(|i| (i.rel_path.as_str(), i)).collect();
    let seen_paths: HashSet<&str> = candidates.iter().map(|c| c.rel.as_str()).collect();

    // Rows whose file is no longer at its path: missing, unless a new file claims them (move).
    let mut gone: Vec<&LocalTrackIndex> = index
        .iter()
        .filter(|i| !seen_paths.contains(i.rel_path.as_str()))
        .collect();
    gone.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let mut jobs = Vec::new();
    let mut reappeared = Vec::new();
    for cand in candidates {
        match by_rel.get(cand.rel.as_str()) {
            Some(row) if row.size_bytes == cand.size && row.mtime_ms == cand.mtime_ms => {
                report.unchanged += 1;
                if !row.available {
                    reappeared.push(row.id.clone());
                }
            }
            Some(row) => jobs.push(Job {
                existing_id: Some(row.id.clone()),
                cand,
            }),
            None => jobs.push(Job {
                existing_id: None,
                cand,
            }),
        }
    }
    report.files_seen = counters.files_seen;
    counters.phase = ScanPhase::Reading;
    counters.to_parse = jobs.len() as u64;
    progress(&counters);

    let workers = opts.workers.clamp(1, 8);
    let (job_tx, job_rx) = crossbeam_channel::bounded::<Job>(workers * 4);
    let (done_tx, done_rx) = crossbeam_channel::bounded::<Done>(workers * 4);
    let mut batch: Vec<LocalTrackRecord> = Vec::new();
    let mut put_art: HashSet<String> = HashSet::new();
    let mut claimed: HashSet<String> = HashSet::new();
    let mut write_err: Option<anyhow::Error> = None;
    let cancel = &opts.cancel;

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let job_rx = job_rx.clone();
            let done_tx = done_tx.clone();
            let canon = canon.clone();
            let cache = opts.cache_dir.clone();
            scope.spawn(move || {
                for job in job_rx {
                    let result = if cancel.load(Ordering::Relaxed) {
                        Err(anyhow::anyhow!("iptal edildi"))
                    } else {
                        parse_one(&canon, &job.cand, &cache)
                    };
                    if done_tx.send(Done { job, result }).is_err() {
                        break;
                    }
                }
            });
        }
        drop(done_tx);
        drop(job_rx);
        // Feed jobs from a thread so results can drain meanwhile.
        scope.spawn(move || {
            for job in jobs {
                if cancel.load(Ordering::Relaxed) || job_tx.send(job).is_err() {
                    break;
                }
            }
        });

        for done in done_rx {
            counters.parsed += 1;
            match done.result {
                Err(_) => {
                    counters.errors += 1;
                    report.errors += 1;
                }
                Ok((parsed, stored)) => {
                    let Done { job, .. } = done;
                    let sig = parsed.signature();
                    let id = match job.existing_id {
                        Some(id) => {
                            report.updated += 1;
                            id
                        }
                        None => {
                            let hit = gone.iter().position(|g| {
                                !claimed.contains(&g.id)
                                    && g.size_bytes == job.cand.size
                                    && g.mtime_ms == job.cand.mtime_ms
                                    && g.tag_sig == sig
                            });
                            match hit {
                                Some(pos) => {
                                    claimed.insert(gone[pos].id.clone());
                                    report.moved += 1;
                                    gone[pos].id.clone()
                                }
                                None => {
                                    report.added += 1;
                                    uuid::Uuid::new_v4().to_string()
                                }
                            }
                        }
                    };
                    if let Some(c) = &stored
                        && put_art.insert(c.key.clone())
                    {
                        let art = LocalArtwork {
                            cover_key: c.key.clone(),
                            width: c.width,
                            height: c.height,
                            mime: "image/jpeg".into(),
                            byte_count: c.byte_count,
                        };
                        if let Err(e) = store.local_put_artwork(&art) {
                            write_err.get_or_insert(e);
                        }
                    }
                    batch.push(record_from(root, id, &job.cand, parsed, stored.as_ref()));
                    if batch.len() >= opts.batch_size.max(1) {
                        if let Err(e) = store.local_upsert_tracks(&batch) {
                            write_err.get_or_insert(e);
                            cancel.store(true, Ordering::Relaxed);
                        }
                        batch.clear();
                    }
                }
            }
            progress(&counters);
        }
    });

    if let Some(e) = write_err {
        return Err(e.context("kitaplık veritabanına yazılamadı"));
    }
    if !batch.is_empty() {
        store.local_upsert_tracks(&batch)?;
    }
    report.parsed = counters.parsed;

    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        report.errors = counters.errors;
        return Ok(report);
    }
    report.errors = counters.errors;
    counters.phase = ScanPhase::Finishing;
    progress(&counters);

    if walk_clean {
        store.local_mark_available(&reappeared)?;
        let missing: Vec<String> = gone
            .iter()
            .filter(|g| !claimed.contains(&g.id))
            .map(|g| g.id.clone())
            .collect();
        report.missing = missing.len() as u64;
        store.local_complete_scan(&root.id, &missing)?;
        report.complete = true;
    }
    Ok(report)
}
