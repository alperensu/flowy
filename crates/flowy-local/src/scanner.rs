//! Folder scanner: walks a root, reads tags on two worker threads and writes the catalog in
//! batches. Interim batches only insert or update rows for files that are certain (new paths,
//! or the same file still at its path). Everything that reassigns a UUID or marks a row
//! `missing` happens in the single final commit of a scan that walked every directory and was
//! not cancelled.
//!
//! UUID continuity: the same path and the same native file id keeps the UUID (tags may have
//! changed); a different file id at the path is a new file. The same file id at a new path
//! (same volume) is a move. Where the file system gives no id, a unique match of size, mtime
//! and tag signature is the fallback.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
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
/// Two durations this close (ms) count as the same recording when no file id can tell.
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
    /// Görünen ad (uzantı ve başlık yedeği için); masaüstünde göreli yolun kendisi.
    name: String,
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
    file_key: Option<String>,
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
    if root.is_saf() {
        return walk_saf(root, opts, progress, counters);
    }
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
            name: rel.clone(),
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

/// SAF kökünü sağlayıcı üzerinden gezer (klasör listeleme; bağlantı kavramı yoktur).
fn walk_saf(
    root: &RootHandle,
    opts: &ScanOptions,
    progress: &mut dyn FnMut(&ScanProgress),
    counters: &mut ScanProgress,
) -> Walked {
    let uri = root.path().to_string_lossy().into_owned();
    let mut found = Vec::new();
    let mut clean = true;
    let Some(provider) = crate::saf::provider() else {
        return Walked {
            found,
            clean: false,
            cancelled: false,
        };
    };
    // Klasörler de belge kimliğiyle gezilir (`""` = kök).
    let mut stack: Vec<(String, usize)> = vec![(String::new(), 0)];
    // Aynı belge/klasör birden fazla üst klasörden dönerse tek kez işlenir (tek aday, tek UUID).
    let mut visited: HashSet<String> = HashSet::new();
    while let Some((dir, depth)) = stack.pop() {
        if opts.cancel.load(Ordering::Relaxed) {
            return Walked {
                found,
                clean,
                cancelled: true,
            };
        }
        let mut entries = match provider.list(&uri, &dir) {
            Ok(e) => e,
            Err(_) => {
                clean = false;
                counters.errors += 1;
                continue;
            }
        };
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        for e in entries {
            if e.id.is_empty() || e.id.len() > crate::saf::MAX_DOC_ID_BYTES {
                counters.errors += 1;
                continue;
            }
            if !visited.insert(e.id.clone()) {
                continue;
            }
            if e.is_dir {
                if depth + 1 >= MAX_DEPTH {
                    clean = false;
                } else {
                    stack.push((e.id.clone(), depth + 1));
                }
                continue;
            }
            let rel = crate::saf::rel_for(&e.id, &e.name);
            if tags::container_for_ext(Path::new(&e.name).extension().unwrap_or_default()).is_none()
            {
                continue;
            }
            found.push(Candidate {
                rel,
                name: e.name.clone(),
                size: e.size,
                mtime_ms: e.mtime_ms,
            });
            counters.files_seen += 1;
            if counters.files_seen.is_multiple_of(200) {
                progress(counters);
            }
        }
    }
    found.sort_by(|a, b| a.rel.cmp(&b.rel));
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
        native_file_key: p.file_key,
        available: true,
    }
}

fn parse_one(root: &RootHandle, cand: &Candidate, cache_dir: &Path) -> anyhow::Result<Parsed> {
    let verified = root.open_file(&cand.rel)?;
    let (len, mtime_ms, file_key) = (verified.len, verified.mtime_ms, verified.file_key);
    let mut tags = tags::read_tags(verified.file, &cand.name)?;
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
        file_key,
    })
}

/// Fallback when no file id can tell: still the same recording?
fn same_recording(old: &LocalTrackIndex, new: &ParsedTags) -> bool {
    let duration_ok = match (old.duration_ms, new.duration_ms) {
        (Some(a), Some(b)) => a.abs_diff(b) <= SAME_DURATION_MS,
        (None, None) => true,
        _ => false,
    };
    duration_ok && old.title == new.title && old.artists == new.artists && old.album == new.album
}

/// Runs `jobs` on `workers` threads and hands every result to `on_done` on this thread.
fn run_jobs(root: &RootHandle, jobs: Vec<Job>, opts: &ScanOptions, mut on_done: impl FnMut(Done)) {
    if jobs.is_empty() {
        return;
    }
    let workers = opts.workers.clamp(1, 8);
    let (job_tx, job_rx) = crossbeam_channel::bounded::<Job>(workers * 4);
    let (done_tx, done_rx) = crossbeam_channel::bounded::<Done>(workers * 4);
    let cancel = &opts.cancel;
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
                        parse_one(root, &job.cand, &cache)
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
            on_done(done);
        }
    });
}

/// A row whose UUID may continue at another path.
struct Cand {
    id: String,
    key: Option<String>,
    size: u64,
    mtime_ms: i64,
    sig: String,
}

impl Cand {
    fn of(row: &LocalTrackIndex) -> Self {
        Self {
            id: row.id.clone(),
            key: row.native_file_key.clone(),
            size: row.size_bytes,
            mtime_ms: row.mtime_ms,
            sig: row.tag_sig.clone(),
        }
    }
}

/// Groups of `(count, index)`: only the count and the single member are kept, so memory stays
/// linear however many identical files there are.
fn group<K: std::hash::Hash + Eq>(
    items: impl Iterator<Item = (usize, K)>,
) -> HashMap<K, (u32, usize)> {
    let mut map: HashMap<K, (u32, usize)> = HashMap::new();
    for (i, k) in items {
        let e = map.entry(k).or_insert((0, i));
        e.0 += 1;
    }
    map
}

/// Pairs pending records with vanished rows: `pending index -> candidate index`. A pair needs
/// exactly one member on each side of its group.
fn match_moves(cands: &[Cand], pending: &[LocalTrackRecord]) -> HashMap<usize, usize> {
    let mut pairs = HashMap::new();
    // Primary: the same native file id.
    let cg = group(
        cands
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.key.as_deref().map(|k| (i, k))),
    );
    let pg = group(
        pending
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.native_file_key.as_deref().map(|k| (i, k))),
    );
    for (key, (pn, pi)) in &pg {
        if let Some((cn, ci)) = cg.get(key)
            && *pn == 1
            && *cn == 1
        {
            pairs.insert(*pi, *ci);
        }
    }
    // Fallback: no file id on the vanished row; size, mtime and tags must agree uniquely.
    let used_c: HashSet<usize> = pairs.values().copied().collect();
    let cg = group(
        cands
            .iter()
            .enumerate()
            .filter(|(i, c)| c.key.is_none() && !used_c.contains(i))
            .map(|(i, c)| (i, (c.size, c.mtime_ms, c.sig.as_str()))),
    );
    let pg = group(
        pending
            .iter()
            .enumerate()
            .filter(|(i, _)| !pairs.contains_key(i))
            .map(|(i, p)| (i, (p.size_bytes, p.mtime_ms, p.tag_sig.as_str()))),
    );
    for (key, (pn, pi)) in &pg {
        if let Some((cn, ci)) = cg.get(key)
            && *pn == 1
            && *cn == 1
        {
            pairs.insert(*pi, *ci);
        }
    }
    pairs
}

struct State<'a> {
    store: &'a Store,
    root: &'a LocalRoot,
    opts: &'a ScanOptions,
    generation: i64,
    walk_clean: bool,
    report: ScanReport,
    counters: ScanProgress,
    batch: Vec<LocalTrackRecord>,
    /// Records whose UUID is decided at the final commit.
    pending: Vec<LocalTrackRecord>,
    /// Rows that stopped being the file at their path (replaced), candidates for a move.
    displaced: Vec<Cand>,
    cand_keys: HashSet<String>,
    cand_nokey_sm: HashSet<(u64, i64)>,
    live_keys: HashSet<String>,
    put_art: HashSet<String>,
    write_err: Option<anyhow::Error>,
}

impl State<'_> {
    fn flush(&mut self) {
        if self.batch.is_empty() {
            return;
        }
        if let Err(e) =
            self.store
                .local_write_scan_batch(&self.root.id, self.generation, &self.batch)
        {
            self.write_err.get_or_insert(e);
            self.opts.cancel.store(true, Ordering::Relaxed);
        }
        self.batch.clear();
    }

    fn add_candidate(&mut self, c: &Cand) {
        match &c.key {
            Some(k) => {
                self.cand_keys.insert(k.clone());
            }
            None => {
                self.cand_nokey_sm.insert((c.size, c.mtime_ms));
            }
        }
    }

    fn handle(&mut self, done: Done, progress: &mut dyn FnMut(&ScanProgress)) {
        self.counters.parsed += 1;
        match done.result {
            Err(_) => self.counters.errors += 1,
            Ok(parsed) => self.decide(done.job, parsed),
        }
        progress(&self.counters);
    }

    fn decide(&mut self, job: Job, parsed: Parsed) {
        if let Some(c) = &parsed.cover
            && self.put_art.insert(c.key.clone())
        {
            let art = LocalArtwork {
                cover_key: c.key.clone(),
                width: c.width,
                height: c.height,
                mime: "image/jpeg".into(),
                byte_count: c.byte_count,
            };
            if let Err(e) = self.store.local_put_artwork(&art) {
                self.write_err.get_or_insert(e);
            }
        }
        let rel = job.cand.rel.clone();
        match job.existing {
            Some(old) => {
                let same = match (&old.native_file_key, &parsed.file_key) {
                    (Some(a), Some(b)) => a == b,
                    _ => same_recording(&old, &parsed.tags),
                };
                if same {
                    self.report.updated += 1;
                    self.batch
                        .push(record_from(self.root, old.id, &rel, parsed));
                } else if self.walk_clean {
                    // A different file took the path: the old row may still turn up elsewhere,
                    // so nothing is written before the final commit.
                    let c = Cand::of(&old);
                    if let Some(k) = &c.key {
                        // No longer the file at a live path: not a hard-link twin any more.
                        self.live_keys.remove(k);
                    }
                    self.add_candidate(&c);
                    self.displaced.push(c);
                    self.pending
                        .push(record_from(self.root, String::new(), &rel, parsed));
                }
            }
            None => {
                let by_key = parsed
                    .file_key
                    .as_ref()
                    .is_some_and(|k| self.cand_keys.contains(k) && !self.live_keys.contains(k));
                let by_tags = self.cand_nokey_sm.contains(&(parsed.len, parsed.mtime_ms));
                let hit = self.walk_clean && (by_key || by_tags);
                if hit {
                    self.pending
                        .push(record_from(self.root, String::new(), &rel, parsed));
                } else {
                    self.report.added += 1;
                    let id = uuid::Uuid::new_v4().to_string();
                    self.batch.push(record_from(self.root, id, &rel, parsed));
                }
            }
        }
        if self.batch.len() >= self.opts.batch_size.max(1) {
            self.flush();
        }
    }
}

/// Scans one registered root (the caller holds the per-root scan lock). Errors leave the
/// catalog's missing state untouched; per-file problems only count in `errors`.
pub(crate) fn scan_root(
    store: &Store,
    root: &LocalRoot,
    opts: &ScanOptions,
    progress: &mut dyn FnMut(&ScanProgress),
) -> anyhow::Result<ScanReport> {
    let rh = RootHandle::open(Path::new(&root.path), root.identity.as_deref())
        .context("kitaplık klasörü doğrulanamadı")?;
    let generation = store.local_begin_scan(&root.id)?;
    let mut counters = ScanProgress::default();

    let walked = walk(&rh, opts, progress, &mut counters);
    let mut report = ScanReport {
        files_seen: counters.files_seen,
        errors: counters.errors,
        ..ScanReport::default()
    };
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

    // Rows whose file is no longer at its path.
    let mut gone: Vec<Cand> = index
        .iter()
        .filter(|i| !seen_paths.contains(i.rel_path.as_str()))
        .map(Cand::of)
        .collect();
    gone.sort_by(|a, b| a.id.cmp(&b.id));
    let mut live_keys: HashSet<String> = index
        .iter()
        .filter(|i| seen_paths.contains(i.rel_path.as_str()))
        .filter_map(|i| i.native_file_key.clone())
        .collect();

    let mut changed = Vec::new();
    let mut fresh = Vec::new();
    let mut reappeared = Vec::new();
    let mut fill_keys: Vec<(String, String)> = Vec::new();
    for cand in walked.found {
        match by_rel.get(cand.rel.as_str()) {
            Some(row) if row.size_bytes == cand.size && row.mtime_ms == cand.mtime_ms => {
                // Size and time match, but a different file may sit at the path (copied with
                // the old time stamp): the opened handle's file id decides.
                if opts.cancel.load(Ordering::Relaxed) {
                    break;
                }
                match rh.open_file(&cand.rel) {
                    Ok(v) => match (&row.native_file_key, v.file_key) {
                        (Some(old), Some(new)) if *old != new => {
                            changed.push(Job {
                                existing: Some((*row).clone()),
                                cand,
                            });
                            continue;
                        }
                        (None, Some(new)) => {
                            live_keys.insert(new.clone());
                            fill_keys.push((row.id.clone(), new));
                        }
                        _ => {}
                    },
                    Err(_) => counters.errors += 1,
                }
                report.unchanged += 1;
                if !row.available {
                    reappeared.push(row.id.clone());
                }
            }
            Some(row) => changed.push(Job {
                existing: Some((*row).clone()),
                cand,
            }),
            None => fresh.push(Job {
                existing: None,
                cand,
            }),
        }
    }
    if !fill_keys.is_empty() {
        store.local_fill_file_keys(&root.id, &fill_keys)?;
    }
    counters.phase = ScanPhase::Reading;
    counters.to_parse = (changed.len() + fresh.len()) as u64;
    progress(&counters);

    let mut state = State {
        store,
        root,
        opts,
        generation,
        walk_clean,
        report,
        counters,
        batch: Vec::new(),
        pending: Vec::new(),
        displaced: Vec::new(),
        cand_keys: HashSet::new(),
        cand_nokey_sm: HashSet::new(),
        live_keys,
        put_art: HashSet::new(),
        write_err: None,
    };
    for g in &gone {
        let c = Cand {
            id: g.id.clone(),
            key: g.key.clone(),
            size: g.size,
            mtime_ms: g.mtime_ms,
            sig: g.sig.clone(),
        };
        state.add_candidate(&c);
    }
    // Replaced files first: they decide which rows are move candidates for the new paths.
    run_jobs(&rh, changed, opts, |d| state.handle(d, progress));
    run_jobs(&rh, fresh, opts, |d| state.handle(d, progress));
    state.flush();

    if let Some(e) = state.write_err.take() {
        return Err(e.context("kitaplık veritabanına yazılamadı"));
    }
    let mut report = state.report;
    let mut counters = state.counters;
    report.parsed = counters.parsed;
    report.errors = counters.errors;
    if opts.cancel.load(Ordering::Relaxed) {
        report.cancelled = true;
        return Ok(report);
    }

    counters.phase = ScanPhase::Finishing;
    progress(&counters);
    if !walk_clean {
        // Incomplete walk: what was found is indexed; no move or missing state changes.
        return Ok(report);
    }

    let mut cands = gone;
    cands.extend(state.displaced);
    let mut pending = state.pending;
    let pairs = match_moves(&cands, &pending);
    let mut claimed: HashSet<usize> = HashSet::new();
    let mut added_by_commit = 0u64;
    for (pi, rec) in pending.iter_mut().enumerate() {
        match pairs.get(&pi) {
            Some(ci) => {
                rec.id = cands[*ci].id.clone();
                claimed.insert(*ci);
                report.moved += 1;
            }
            None => {
                rec.id = uuid::Uuid::new_v4().to_string();
                added_by_commit += 1;
            }
        }
    }
    let missing: Vec<String> = cands
        .iter()
        .enumerate()
        .filter(|(i, _)| !claimed.contains(i))
        .map(|(_, c)| c.id.clone())
        .collect();
    report.missing = missing.len() as u64;
    // The cancellation flag is read inside the commit transaction, as its last check.
    let committed = store.local_commit_scan(
        &root.id,
        generation,
        &pending,
        &reappeared,
        &missing,
        &|| opts.cancel.load(Ordering::Relaxed),
    )?;
    if committed {
        report.complete = true;
        report.added += added_by_commit;
    } else {
        report.cancelled = true;
        report.moved = 0;
        report.missing = 0;
    }
    Ok(report)
}
