//! Folder scanner: walks a root, reads tags on two worker threads and writes the catalog in
//! batches. Only a scan that walked every directory, read the root's identity and was not
//! cancelled reaches the single final commit, which alone moves UUIDs between paths and marks
//! files `missing`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use anyhow::Context;
use flowy_store::{LocalArtwork, LocalRoot, LocalTrackIndex, LocalTrackRecord, Store};
use walkdir::WalkDir;

use crate::access::{self, RootHandle, is_link_like};
use crate::cover;
use crate::tags::{self, ParsedTags};

/// Deepest folder level scanned below a root.
pub const MAX_DEPTH: usize = 32;
/// Parsing threads.
pub const DEFAULT_WORKERS: usize = 2;
/// Rows per database transaction.
pub const BATCH_SIZE: usize = 100;
/// Two durations this close (ms) count as the same recording when a file at a known path
/// changes.
const SAME_DURATION_MS: u64 = 1000;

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
    /// True when the final commit ran (moves and missing state reconciled).
    pub complete: bool,
    /// True when some directory could not be read; the commit was skipped for that reason.
    pub incomplete_walk: bool,
}

struct Candidate {
    rel: String,
    size: u64,
    mtime_ms: i64,
}

struct Job {
    cand: Candidate,
    existing: Option<LocalTrackIndex>,
}

struct Parsed {
    tags: ParsedTags,
    cover: Option<cover::StoredCover>,
    /// Read from the opened handle, not from the directory walk.
    len: u64,
    mtime_ms: i64,
}

struct Done {
    job: Job,
    result: anyhow::Result<Parsed>,
}

struct Walked {
    found: Vec<Candidate>,
    clean: bool,
    cancelled: bool,
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Lists the supported files below the root. Any unreadable entry or folder cut off by the
/// depth cap makes the walk unclean.
fn walk(
    root: &RootHandle,
    opts: &ScanOptions,
    progress: &mut dyn FnMut(&ScanProgress),
    counters: &mut ScanProgress,
) -> Walked {
    let mut found = Vec::new();
    let mut clean = true;
    let mut it = WalkDir::new(root.path())
        .max_depth(MAX_DEPTH)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter();
    while let Some(entry) = it.next() {
        if opts.cancel.load(Ordering::Relaxed) {
            return Walked {
                found,
                clean,
                cancelled: true,
            };
        }
        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                clean = false;
                counters.errors += 1;
                continue;
            }
        };
        if entry.depth() == 0 {
            continue;
        }
        let is_dir = entry.file_type().is_dir();
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => {
                clean = false;
                counters.errors += 1;
                if is_dir {
                    it.skip_current_dir();
                }
                continue;
            }
        };
        if is_link_like(&meta) {
            // Never enter or index links and junctions.
            if is_dir {
                it.skip_current_dir();
            }
            continue;
        }
        if is_dir {
            if entry.depth() >= MAX_DEPTH {
                clean = false;
                it.skip_current_dir();
            }
            continue;
        }
        if !meta.is_file()
            || tags::container_for_ext(entry.path().extension().unwrap_or_default()).is_none()
        {
            continue;
        }
        let Ok(rel) = access::rel_of(root.path(), entry.path()) else {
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
    Walked {
        found,
        clean,
        cancelled: false,
    }
}

fn record_from(root: &LocalRoot, id: String, rel: &str, p: Parsed) -> LocalTrackRecord {
    let tags = p.tags;
    LocalTrackRecord {
        tag_sig: tags.signature(),
        id,
        root_id: root.id.clone(),
        rel_path: rel.to_string(),
        size_bytes: p.len,
        mtime_ms: p.mtime_ms,
        container: tags.container.to_string(),
        duration_ms: tags.duration_ms,
        title: tags.title,
        artists: tags.artists,
        album: tags.album,
        album_artist: tags.album_artist,
        disc_no: tags.disc_no,
        track_no: tags.track_no,
        year: tags.year,
        cover_key: p.cover.map(|c| c.key),
        available: true,
    }
}

fn parse_one(
    root: &RootHandle,
    cand: &Candidate,
    cache_dir: &std::path::Path,
) -> anyhow::Result<Parsed> {
    let verified = root.open_file(&cand.rel)?;
    let (len, mtime_ms) = (verified.len, verified.mtime_ms);
    let mut tags = tags::read_tags(verified.file, &cand.rel)?;
    // A bad cover never costs the track.
    let cover = tags
        .cover
        .take()
        .and_then(|data| cover::store_cover(&data, cache_dir).ok());
    Ok(Parsed {
        tags,
        cover,
        len,
        mtime_ms,
    })
}

/// A changed file at a known path keeps its UUID only when it is still the same recording.
fn same_recording(old: &LocalTrackIndex, new: &ParsedTags) -> bool {
    let duration_ok = match (old.duration_ms, new.duration_ms) {
        (Some(a), Some(b)) => a.abs_diff(b) <= SAME_DURATION_MS,
        (None, None) => true,
        _ => false,
    };
    duration_ok && old.title == new.title && old.artists == new.artists && old.album == new.album
}

/// Scans one registered root (the caller holds the per-root scan lock). Errors leave the
/// catalog's missing state untouched; per-file problems only count in `errors`.
pub(crate) fn scan_root(
    store: &Store,
    root: &LocalRoot,
    opts: &ScanOptions,
    progress: &mut dyn FnMut(&ScanProgress),
) -> anyhow::Result<ScanReport> {
    let rh = RootHandle::open(std::path::Path::new(&root.path), root.identity.as_deref())
        .context("kitaplık klasörü doğrulanamadı")?;
    let generation = store.local_begin_scan(&root.id)?;
    let mut counters = ScanProgress::default();
    let mut report = ScanReport::default();

    let walked = walk(&rh, opts, progress, &mut counters);
    report.files_seen = counters.files_seen;
    report.errors = counters.errors;
    if walked.cancelled {
        report.cancelled = true;
        return Ok(report);
    }
    let walk_clean = walked.clean;
    report.incomplete_walk = !walk_clean;

    let index = store.local_track_index(&root.id)?;
    let by_rel: HashMap<&str, &LocalTrackIndex> =
        index.iter().map(|i| (i.rel_path.as_str(), i)).collect();
    let seen_paths: HashSet<&str> = walked.found.iter().map(|c| c.rel.as_str()).collect();

    // Rows whose file is not at its path any more: missing, unless a new file proves to be
    // them (move), decided only at the final commit.
    let mut gone: Vec<&LocalTrackIndex> = index
        .iter()
        .filter(|i| !seen_paths.contains(i.rel_path.as_str()))
        .collect();
    gone.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    let gone_keys: HashSet<(u64, i64)> = gone.iter().map(|g| (g.size_bytes, g.mtime_ms)).collect();

    let mut jobs = Vec::new();
    let mut reappeared = Vec::new();
    for cand in walked.found {
        match by_rel.get(cand.rel.as_str()) {
            Some(row) if row.size_bytes == cand.size && row.mtime_ms == cand.mtime_ms => {
                report.unchanged += 1;
                if !row.available {
                    reappeared.push(row.id.clone());
                }
            }
            Some(row) => jobs.push(Job {
                existing: Some((*row).clone()),
                cand,
            }),
            None => jobs.push(Job {
                existing: None,
                cand,
            }),
        }
    }
    counters.phase = ScanPhase::Reading;
    counters.to_parse = jobs.len() as u64;
    progress(&counters);

    let workers = opts.workers.clamp(1, 8);
    let (job_tx, job_rx) = crossbeam_channel::bounded::<Job>(workers * 4);
    let (done_tx, done_rx) = crossbeam_channel::bounded::<Done>(workers * 4);
    let mut batch: Vec<LocalTrackRecord> = Vec::new();
    // Records whose UUID depends on a possible move; decided at the final commit.
    let mut pending: Vec<LocalTrackRecord> = Vec::new();
    let mut put_art: HashSet<String> = HashSet::new();
    let mut write_err: Option<anyhow::Error> = None;
    let cancel = &opts.cancel;
    let rh_ref = &rh;

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let job_rx = job_rx.clone();
            let done_tx = done_tx.clone();
            let cache = opts.cache_dir.clone();
            scope.spawn(move || {
                for job in job_rx {
                    let result = if cancel.load(Ordering::Relaxed) {
                        Err(anyhow::anyhow!("iptal edildi"))
                    } else {
                        parse_one(rh_ref, &job.cand, &cache)
                    };
                    if done_tx.send(Done { job, result }).is_err() {
                        break;
                    }
                }
            });
        }
        drop(done_tx);
        drop(job_rx);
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
                Err(_) => counters.errors += 1,
                Ok(parsed) => {
                    let Done { job, .. } = done;
                    if let Some(c) = &parsed.cover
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
                    let key = (parsed.len, parsed.mtime_ms);
                    let keep_own = job
                        .existing
                        .as_ref()
                        .filter(|old| same_recording(old, &parsed.tags))
                        .map(|old| old.id.clone());
                    if let Some(id) = keep_own {
                        report.updated += 1;
                        batch.push(record_from(root, id, &job.cand.rel, parsed));
                    } else if walk_clean && gone_keys.contains(&key) {
                        pending.push(record_from(root, String::new(), &job.cand.rel, parsed));
                    } else {
                        report.added += 1;
                        let id = uuid::Uuid::new_v4().to_string();
                        batch.push(record_from(root, id, &job.cand.rel, parsed));
                    }
                    if batch.len() >= opts.batch_size.max(1) {
                        if let Err(e) = store.local_write_scan_batch(&root.id, generation, &batch) {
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
    report.parsed = counters.parsed;
    report.errors = counters.errors;
    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        return Ok(report);
    }

    counters.phase = ScanPhase::Finishing;
    progress(&counters);
    // The last cancellation point: past this check the commit is one atomic transaction.
    if cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        return Ok(report);
    }

    // Decide the pending identities: a move only when exactly one vanished row and exactly one
    // new file share size, mtime and tags.
    let mut claimed: HashMap<usize, usize> = HashMap::new(); // pending index -> gone index
    let mut candidates_of: Vec<Vec<usize>> = Vec::with_capacity(pending.len());
    for p in &pending {
        candidates_of.push(
            gone.iter()
                .enumerate()
                .filter(|(_, g)| {
                    g.size_bytes == p.size_bytes
                        && g.mtime_ms == p.mtime_ms
                        && g.tag_sig == p.tag_sig
                })
                .map(|(i, _)| i)
                .collect(),
        );
    }
    let mut gone_hits: HashMap<usize, usize> = HashMap::new();
    for c in &candidates_of {
        for g in c {
            *gone_hits.entry(*g).or_default() += 1;
        }
    }
    for (pi, c) in candidates_of.iter().enumerate() {
        if let [g] = c[..]
            && gone_hits.get(&g) == Some(&1)
        {
            claimed.insert(pi, g);
        }
    }
    let mut tail = Vec::with_capacity(pending.len());
    let mut claimed_gone: HashSet<usize> = HashSet::new();
    for (pi, mut rec) in pending.into_iter().enumerate() {
        match claimed.get(&pi) {
            Some(g) => {
                rec.id = gone[*g].id.clone();
                claimed_gone.insert(*g);
                report.moved += 1;
            }
            None => {
                rec.id = uuid::Uuid::new_v4().to_string();
                report.added += 1;
            }
        }
        tail.push(rec);
    }
    batch.extend(tail);

    if walk_clean {
        let missing: Vec<String> = gone
            .iter()
            .enumerate()
            .filter(|(i, _)| !claimed_gone.contains(i))
            .map(|(_, g)| g.id.clone())
            .collect();
        report.missing = missing.len() as u64;
        store.local_commit_scan(&root.id, generation, &batch, &reappeared, &missing)?;
        report.complete = true;
    } else if !batch.is_empty() {
        // Incomplete walk: index what was found, change no missing or moved state.
        store.local_write_scan_batch(&root.id, generation, &batch)?;
    }
    Ok(report)
}
