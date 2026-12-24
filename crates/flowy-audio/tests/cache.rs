mod common;

use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use common::{Behavior, fixture_named, pattern, serve, stream};
use flowy_audio::cache::{
    AudioCache, CacheKey, CacheListener, FillError, NoListener, fetch_to_cache, finish, format_of,
    is_disk_full, prefetch,
};
use flowy_audio::decoder::TrackSource;
use flowy_audio::mixer::FrameSource;
use flowy_audio::range_reader::{CHUNK, RangeReader, default_client};
use flowy_plugin_api::{NoRewrite, UrlRewriter};

#[derive(Default)]
struct Recorder {
    created: Mutex<Vec<(String, u64)>>,
    completed: Mutex<Vec<(String, u64)>>,
}

impl CacheListener for Recorder {
    fn created(&self, key: &CacheKey, total: u64, _: Option<f32>) {
        self.created.lock().unwrap().push((key.stem(), total));
    }
    fn completed(&self, key: &CacheKey, total: u64) {
        self.completed.lock().unwrap().push((key.stem(), total));
    }
}

fn key(id: &str) -> CacheKey {
    CacheKey::new("ytmusic", id, "140")
}

#[test]
fn key_stem_is_hash_and_format_comes_from_itag() {
    let a = key("abc").stem();
    assert_eq!(a.len(), 32);
    assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(a, CacheKey::new("ytmusic", "abc", "251").stem());
    // Hostile ids never reach the file name.
    assert!(!key("../../x").stem().contains('.'));
    assert_eq!(
        format_of("https://r.googlevideo.com/videoplayback?expire=9&itag=140&x=1"),
        "140"
    );
    assert_eq!(format_of("https://x/y?itag=14%2F0"), "14");
    assert_eq!(format_of("https://x/y"), "0");
    assert!(is_disk_full(&std::io::Error::from_raw_os_error(112)));
    assert!(!is_disk_full(&std::io::Error::other("x")));
}

/// Every address is refused; the job is cancelled while the provider looks for the first one.
struct CancelsOnRenew {
    cancel: AtomicBool,
    renewals: AtomicUsize,
}

impl UrlRewriter for CancelsOnRenew {
    fn rewrite(&self, url: &str) -> String {
        url.to_string()
    }
    fn failover(&self, _url: &str) -> Option<String> {
        None
    }
    fn remember(&self, _from_host: &str, _to_host: &str) {}
    fn renew(&self, url: &str, _cancelled: &dyn Fn() -> bool) -> Option<String> {
        self.renewals.fetch_add(1, Ordering::SeqCst);
        self.cancel.store(true, Ordering::SeqCst);
        Some(format!("{url}x"))
    }
}

#[test]
fn a_cancelled_download_asks_for_no_further_address() {
    let srv = serve(Vec::new(), Behavior::Forbidden);
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let rw = Arc::new(CancelsOnRenew {
        cancel: AtomicBool::new(false),
        renewals: AtomicUsize::new(0),
    });
    let e = fetch_to_cache(
        default_client(),
        &stream(srv.url("/a.m4a"), Some(CHUNK * 2)),
        rw.clone(),
        &cache.entry(&key("t")),
        &rw.cancel,
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(matches!(e, FillError::Cancelled), "{e}");
    assert_eq!(rw.renewals.load(Ordering::SeqCst), 1);
    assert_eq!(
        srv.hits.load(Ordering::SeqCst),
        1,
        "no request after the cancel"
    );
}

#[test]
fn chunks_out_of_order_complete_verified_file() {
    let dir = tempfile::tempdir().unwrap();
    let rec = Arc::new(Recorder::default());
    let cache = AudioCache::open(dir.path().to_path_buf(), rec.clone()).unwrap();
    let body = pattern((CHUNK * 2 + 1234) as usize);
    let e = cache.entry(&key("t1"));
    e.init_total(body.len() as u64).unwrap();
    assert_eq!(rec.created.lock().unwrap().len(), 1);
    // A wrong-length chunk is refused.
    assert!(e.write_chunk(0, &body[..10]).is_err());
    let e = {
        drop(e);
        cache.entry(&key("t1")) // a write error disabled the old handle; reload fresh
    };
    for idx in [2u64, 0, 1] {
        let s = (idx * CHUNK) as usize;
        let end = (s + CHUNK as usize).min(body.len());
        assert!(!e.is_complete());
        e.write_chunk(idx, &body[s..end]).unwrap();
    }
    assert!(e.is_complete());
    let stem = key("t1").stem();
    assert_eq!(
        rec.completed.lock().unwrap().as_slice(),
        &[(stem.clone(), body.len() as u64)]
    );
    let on_disk = std::fs::read(dir.path().join(format!("{stem}.m4a"))).unwrap();
    assert_eq!(on_disk, body);
    assert!(!dir.path().join(format!("{stem}.part")).exists());
    assert!(!dir.path().join(format!("{stem}.map")).exists());
    assert_eq!(cache.complete_len(&stem), Some(body.len() as u64));
    assert_eq!(e.read_chunk(2).unwrap(), body[(2 * CHUNK) as usize..]);
}

#[test]
fn partial_file_resumes_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let body = pattern((CHUNK * 3) as usize);
    {
        let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
        let e = cache.entry(&key("t2"));
        e.init_total(body.len() as u64).unwrap();
        e.write_chunk(1, &body[CHUNK as usize..(2 * CHUNK) as usize])
            .unwrap();
    }
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let e = cache.entry(&key("t2"));
    assert_eq!(e.total(), Some(body.len() as u64));
    assert_eq!(e.missing_chunks(), vec![0, 2]);
    assert_eq!(e.bytes_cached(), CHUNK);
    assert_eq!(
        e.read_chunk(1).unwrap(),
        body[CHUNK as usize..(2 * CHUNK) as usize]
    );
    // A different length (new format at the same key) discards the partial file.
    e.init_total(body.len() as u64 + 1).unwrap();
    assert_eq!(e.missing_chunks(), vec![0, 1, 2, 3]);
}

#[test]
fn crash_leftovers_are_never_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let body = pattern((CHUNK * 2) as usize);
    let stem = key("t3").stem();
    {
        let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
        let e = cache.entry(&key("t3"));
        e.init_total(body.len() as u64).unwrap();
        e.write_chunk(0, &body[..CHUNK as usize]).unwrap();
        e.write_chunk(1, &body[CHUNK as usize..]).unwrap();
        assert!(e.is_complete());
    }
    // Crash 1: the map claims chunk 1 but the data never reached the file (truncated part).
    let s2 = key("t4").stem();
    {
        let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
        let e = cache.entry(&key("t4"));
        e.init_total(body.len() as u64).unwrap();
        e.write_chunk(0, &body[..CHUNK as usize]).unwrap();
    }
    // Forge a map claiming both chunks over a part file holding only chunk 0.
    let map = dir.path().join(format!("{s2}.map"));
    let mut m = std::fs::read(&map).unwrap();
    *m.last_mut().unwrap() = 0b11;
    std::fs::write(&map, m).unwrap();
    // Crash 2: bytes written but the map was not updated yet (t5 has data, no claim).
    let s3 = key("t5").stem();
    {
        let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
        let e = cache.entry(&key("t5"));
        e.init_total(body.len() as u64).unwrap();
    }
    std::fs::write(dir.path().join(format!("{s3}.part")), &body).unwrap();
    // Crash 3: temp files and an orphan part without a map.
    std::fs::write(dir.path().join("deadbeef.map.tmp123-1"), b"x").unwrap();
    std::fs::write(dir.path().join("cafe.part"), b"x").unwrap();

    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    assert!(!dir.path().join("deadbeef.map.tmp123-1").exists());
    assert!(!dir.path().join("cafe.part").exists());
    assert!(cache.entry(&key("t3")).is_complete());
    assert_eq!(cache.complete_len(&stem), Some(body.len() as u64));
    let e4 = cache.entry(&key("t4"));
    assert_eq!(e4.missing_chunks(), vec![1], "unbacked claim dropped");
    let e5 = cache.entry(&key("t5"));
    assert_eq!(e5.missing_chunks(), vec![0, 1], "unclaimed bytes ignored");
    assert!(e5.read_chunk(0).is_none());
}

#[test]
fn files_in_use_are_not_removed() {
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let body = pattern(1000);
    let e = cache.entry(&key("t6"));
    e.init_total(1000).unwrap();
    e.write_chunk(0, &body).unwrap();
    let stem = e.stem().to_string();
    assert_eq!(cache.active_stems(), vec![stem.clone()]);
    assert!(!cache.remove(&stem));
    assert!(cache.complete_len(&stem).is_some());
    drop(e);
    assert!(cache.remove(&stem));
    assert!(cache.complete_len(&stem).is_none());
}

#[test]
fn download_fills_cache_then_reader_needs_no_network() {
    let body = pattern((CHUNK * 2 + 77) as usize);
    let srv = serve(body.clone(), Behavior::Normal);
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let e = cache.entry(&key("t7"));
    let st = stream(srv.url("/a.m4a"), None);
    let calls = AtomicUsize::new(0);
    let total = fetch_to_cache(
        default_client(),
        &st,
        Arc::new(NoRewrite),
        &e,
        &AtomicBool::new(false),
        &mut |_, _| {
            calls.fetch_add(1, Ordering::Relaxed);
        },
    )
    .unwrap();
    assert_eq!(total, body.len() as u64);
    assert!(e.is_complete());
    assert!(calls.load(Ordering::Relaxed) >= 3);
    drop(srv);
    // Server gone: the reader serves everything from disk.
    let mut r = RangeReader::with_cache(
        default_client(),
        stream("http://127.0.0.1:9/gone".into(), None),
        Arc::new(NoRewrite),
        Some(e.clone()),
    )
    .unwrap();
    let mut got = Vec::new();
    r.read_to_end(&mut got).unwrap();
    assert_eq!(got, body);
}

#[test]
fn cancelled_download_keeps_partial_progress() {
    let body = pattern((CHUNK * 3) as usize);
    let srv = serve(body.clone(), Behavior::Normal);
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let e = cache.entry(&key("t8"));
    let cancel = AtomicBool::new(false);
    let res = fetch_to_cache(
        default_client(),
        &stream(srv.url("/a"), Some(body.len() as u64)),
        Arc::new(NoRewrite),
        &e,
        &cancel,
        &mut |done, _| {
            if done >= CHUNK {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    );
    assert!(matches!(res, Err(flowy_audio::cache::FillError::Cancelled)));
    assert_eq!(e.missing_chunks(), vec![1, 2]);
}

#[test]
fn prefetch_stores_only_the_first_chunk() {
    let body = pattern((CHUNK * 2 + 5) as usize);
    let srv = serve(body.clone(), Behavior::Normal);
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let e = cache.entry(&key("t9"));
    prefetch(
        default_client(),
        &stream(srv.url("/a"), Some(body.len() as u64)),
        Arc::new(NoRewrite),
        Some(&e),
    )
    .unwrap();
    assert_eq!(e.missing_chunks(), vec![1, 2]);
    assert_eq!(e.read_chunk(0).unwrap(), body[..CHUNK as usize]);
    // Without an entry it only warms the connection (one tiny request).
    let before = srv.hits.load(Ordering::SeqCst);
    prefetch(
        default_client(),
        &stream(srv.url("/a"), Some(body.len() as u64)),
        Arc::new(NoRewrite),
        None,
    )
    .unwrap();
    assert_eq!(srv.hits.load(Ordering::SeqCst), before + 1);
}

#[test]
fn prefetch_refuses_a_server_that_ignores_range() {
    let body = pattern((CHUNK * 2 + 5) as usize);
    let srv = serve(body.clone(), Behavior::IgnoreRange);
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let e = cache.entry(&key("t10"));
    let s = stream(srv.url("/a"), Some(body.len() as u64));
    assert!(prefetch(default_client(), &s, Arc::new(NoRewrite), Some(&e)).is_err());
    assert!(!e.has_chunk(0), "no full body was cached");
    // No entry: the warm-up request is refused the same way, and not retried.
    let before = srv.hits.load(Ordering::SeqCst);
    assert!(prefetch(default_client(), &s, Arc::new(NoRewrite), None).is_err());
    assert_eq!(srv.hits.load(Ordering::SeqCst), before + 1);
}

fn decode_all(s: &mut TrackSource) -> usize {
    let mut n_total = 0;
    let mut buf = vec![0.0f32; 2048];
    let t = std::time::Instant::now();
    loop {
        let n = s.read(&mut buf);
        n_total += n;
        if n == 0 {
            if s.finished() {
                return n_total;
            }
            assert!(t.elapsed() < std::time::Duration::from_secs(30), "stalled");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

#[test]
fn offline_playback_from_cached_fixture() {
    let body = fixture_named("tone_long_40s.m4a");
    assert!(body.len() as u64 > CHUNK, "fixture spans two chunks");
    let srv = serve(body.clone(), Behavior::Normal);
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let k = key("tone");
    // First play streams from the server and tees every chunk into the cache.
    let online = {
        let mut s = TrackSource::open_cached(
            default_client(),
            stream(srv.url("/tone.m4a"), Some(body.len() as u64)),
            Arc::new(NoRewrite),
            44_100,
            2,
            0,
            false,
            Some(cache.entry(&k)),
        )
        .unwrap();
        decode_all(&mut s)
    };
    assert!(cache.entry(&k).is_complete());
    drop(srv);
    // Second play: network unreachable, the stream URL is a dead loopback port.
    let start = std::time::Instant::now();
    let mut s = TrackSource::open_cached(
        default_client(),
        stream("http://127.0.0.1:9/dead".into(), None),
        Arc::new(NoRewrite),
        44_100,
        2,
        0,
        false,
        Some(cache.entry(&k)),
    )
    .unwrap();
    let opened = start.elapsed();
    let offline = decode_all(&mut s);
    assert_eq!(offline, online);
    assert!(s.duration_ms().unwrap() > 39_000);
    assert!(opened < std::time::Duration::from_secs(2), "{opened:?}");
}

#[test]
fn background_fill_survives_a_reopened_reader() {
    let body = pattern((CHUNK * 3 + 10) as usize);
    let srv = serve(body.clone(), Behavior::Normal);
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let e = cache.entry(&key("reopen"));
    let open = || {
        RangeReader::with_cache(
            default_client(),
            stream(srv.url("/a"), Some(body.len() as u64)),
            Arc::new(NoRewrite),
            Some(e.clone()),
        )
        .unwrap()
    };
    // Like a seek that reopens the decoder: the new reader exists before the old one drops.
    let first = open();
    let second = open();
    drop(first);
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !e.is_complete() {
        assert!(
            std::time::Instant::now() < end,
            "fill stopped with the old reader"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    drop(second);
    assert_eq!(e.read_chunk(3).unwrap(), body[(3 * CHUNK) as usize..]);
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !done() {
        assert!(std::time::Instant::now() < end, "timed out: {what}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// A cache entry holding only the first chunk, served by a host that is `down`, and a running
/// [`finish`] with its stop flag.
struct Finishing {
    body: Vec<u8>,
    srv: common::TestServer,
    down: Arc<AtomicBool>,
    entry: Arc<flowy_audio::cache::CacheEntry>,
    stop: Arc<AtomicBool>,
    job: std::thread::JoinHandle<Result<(), flowy_audio::cache::FillError>>,
    _dir: tempfile::TempDir,
}

fn finishing(id: &str) -> Finishing {
    let body = pattern((CHUNK * 2 + 10) as usize);
    let down = Arc::new(AtomicBool::new(false));
    let srv = serve(body.clone(), Behavior::Down(down.clone()));
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let entry = cache.entry(&key(id));
    let st = stream(srv.url("/a"), Some(body.len() as u64));
    prefetch(default_client(), &st, Arc::new(NoRewrite), Some(&entry)).unwrap();
    assert_eq!(entry.missing_chunks(), vec![1, 2]);
    down.store(true, Ordering::SeqCst);
    let stop = Arc::new(AtomicBool::new(false));
    let job = std::thread::spawn({
        let (entry, stop) = (entry.clone(), stop.clone());
        move || finish(default_client(), &st, Arc::new(NoRewrite), &entry, &stop)
    });
    // The first round of requests has failed (that is where a plain fill gives up).
    wait_until("requests", || srv.hits.load(Ordering::SeqCst) >= 6);
    Finishing {
        body,
        srv,
        down,
        entry,
        stop,
        job,
        _dir: dir,
    }
}

#[test]
fn finish_keeps_at_it_through_a_network_failure_and_fetches_only_what_is_missing() {
    let f = finishing("finish");
    f.down.store(false, Ordering::SeqCst);
    f.job.join().unwrap().unwrap();
    assert!(f.entry.is_complete());
    assert_eq!(*f.srv.served.lock().unwrap(), vec![0, CHUNK, 2 * CHUNK]);
    assert_eq!(
        f.entry.read_chunk(2).unwrap(),
        f.body[(2 * CHUNK) as usize..]
    );
}

#[test]
fn a_stopped_finish_sends_nothing_more_and_keeps_the_partial_file() {
    let f = finishing("finish-stop");
    f.stop.store(true, Ordering::SeqCst);
    assert!(matches!(
        f.job.join().unwrap(),
        Err(flowy_audio::cache::FillError::Cancelled)
    ));
    let hits = f.srv.hits.load(Ordering::SeqCst);
    f.down.store(false, Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert_eq!(f.srv.hits.load(Ordering::SeqCst), hits);
    assert_eq!(f.entry.missing_chunks(), vec![1, 2]);
    assert_eq!(f.entry.read_chunk(0).unwrap(), f.body[..CHUNK as usize]);
}

#[test]
fn a_reader_opened_during_finish_still_gets_its_file_completed_after_the_stop() {
    let f = finishing("finish-reader");
    let reader = RangeReader::with_cache(
        default_client(),
        stream(f.srv.url("/a"), Some(f.body.len() as u64)),
        Arc::new(NoRewrite),
        Some(f.entry.clone()),
    )
    .unwrap();
    f.stop.store(true, Ordering::SeqCst);
    f.down.store(false, Ordering::SeqCst);
    wait_until("completion", || f.entry.is_complete());
    drop(reader);
    f.job.join().unwrap().unwrap();
}

#[test]
fn finish_leaves_the_start_of_a_new_load_to_the_reader() {
    let body = pattern((CHUNK * 2) as usize);
    let srv = serve(body.clone(), Behavior::Normal);
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let e = cache.entry(&key("finish-load"));
    let st = stream(srv.url("/a"), Some(body.len() as u64));
    let stop = Arc::new(AtomicBool::new(false));
    // The card is open while another song loads: `finish` starts before the reader does.
    let job = std::thread::spawn({
        let (e, st, stop) = (e.clone(), st.clone(), stop.clone());
        move || finish(default_client(), &st, Arc::new(NoRewrite), &e, &stop)
    });
    std::thread::sleep(std::time::Duration::from_millis(700));
    assert_eq!(srv.hits.load(Ordering::SeqCst), 0, "raced the first audio");
    let mut r = RangeReader::with_cache(default_client(), st, Arc::new(NoRewrite), Some(e.clone()))
        .unwrap();
    let mut all = Vec::new();
    r.read_to_end(&mut all).unwrap();
    assert_eq!(all, body);
    job.join().unwrap().unwrap();
    let mut served = srv.served.lock().unwrap().clone();
    served.sort_unstable();
    assert_eq!(served, vec![0, CHUNK]);
    // The wait itself ends at once with the stop.
    let e = cache.entry(&key("finish-load-2"));
    let job = std::thread::spawn({
        let st = stream(srv.url("/b"), Some(body.len() as u64));
        let stop = stop.clone();
        move || finish(default_client(), &st, Arc::new(NoRewrite), &e, &stop)
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    let asked = std::time::Instant::now();
    stop.store(true, Ordering::SeqCst);
    assert!(job.join().unwrap().is_err());
    assert!(asked.elapsed() < std::time::Duration::from_secs(1));
    assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
}

#[test]
fn finish_retries_a_wrong_body_only_once() {
    let srv = serve(pattern(CHUNK as usize), Behavior::WrongRange);
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let e = cache.entry(&key("finish-wrong"));
    let st = stream(srv.url("/a"), Some(CHUNK));
    let res = finish(
        default_client(),
        &st,
        Arc::new(NoRewrite),
        &e,
        &AtomicBool::new(false),
    );
    assert!(res.is_err());
    assert_eq!(srv.hits.load(Ordering::SeqCst), 2);
}

#[test]
fn a_cancelled_fill_gives_up_the_retries_of_its_request() {
    let body = pattern(CHUNK as usize);
    let down = Arc::new(AtomicBool::new(true));
    let srv = serve(body.clone(), Behavior::Down(down));
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let e = cache.entry(&key("cancel-retry"));
    let cancel = Arc::new(AtomicBool::new(false));
    let job = std::thread::spawn({
        let st = stream(srv.url("/a"), Some(body.len() as u64));
        let cancel = cancel.clone();
        move || {
            fetch_to_cache(
                default_client(),
                &st,
                Arc::new(NoRewrite),
                &e,
                &cancel,
                &mut |_, _| {},
            )
        }
    });
    wait_until("a request", || srv.hits.load(Ordering::SeqCst) >= 1);
    cancel.store(true, Ordering::SeqCst);
    assert!(matches!(
        job.join().unwrap(),
        Err(flowy_audio::cache::FillError::Cancelled)
    ));
    assert!(srv.hits.load(Ordering::SeqCst) <= 2);
}

#[test]
fn a_fill_never_fetches_a_chunk_the_reader_is_fetching() {
    let body = pattern((CHUNK * 3) as usize);
    // Chunk 2 is still on its way to the reader when the background fill starts (3 s).
    let srv = serve(
        body.clone(),
        Behavior::StallAfter(1, std::time::Duration::from_secs(2)),
    );
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let e = cache.entry(&key("claim"));
    let st = stream(srv.url("/a"), Some(body.len() as u64));
    let mut r = RangeReader::with_cache(
        default_client(),
        st.clone(),
        Arc::new(NoRewrite),
        Some(e.clone()),
    )
    .unwrap();
    let mut first = [0u8; 16];
    r.read_exact(&mut first).unwrap();
    finish(
        default_client(),
        &st,
        Arc::new(NoRewrite),
        &e,
        &AtomicBool::new(false),
    )
    .unwrap();
    // Playback reads on undisturbed, and nothing was downloaded twice.
    let mut rest = Vec::new();
    r.read_to_end(&mut rest).unwrap();
    assert_eq!(first[..], body[..16]);
    assert_eq!(rest, body[16..]);
    std::thread::sleep(std::time::Duration::from_millis(2300));
    let mut served = srv.served.lock().unwrap().clone();
    served.sort_unstable();
    assert_eq!(served, vec![0, CHUNK, 2 * CHUNK]);
}

#[test]
fn partial_file_holding_every_chunk_is_finished_on_next_use() {
    let dir = tempfile::tempdir().unwrap();
    let body = pattern((CHUNK * 2 + 77) as usize);
    let stem = key("crash").stem();
    {
        let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
        let e = cache.entry(&key("crash"));
        e.init_total(body.len() as u64).unwrap();
        e.write_chunk(0, &body[..CHUNK as usize]).unwrap();
        e.write_chunk(1, &body[CHUNK as usize..2 * CHUNK as usize])
            .unwrap();
    }
    // The last chunk reached the file and the map, then the app stopped before the rename.
    let part = dir.path().join(format!("{stem}.part"));
    let mut f = std::fs::OpenOptions::new().write(true).open(&part).unwrap();
    use std::io::{Seek, SeekFrom, Write};
    f.seek(SeekFrom::Start(2 * CHUNK)).unwrap();
    f.write_all(&body[2 * CHUNK as usize..]).unwrap();
    drop(f);
    let mut map = b"FLWYMAP1".to_vec();
    map.extend_from_slice(&(body.len() as u64).to_le_bytes());
    map.push(0b111);
    std::fs::write(dir.path().join(format!("{stem}.map")), map).unwrap();

    let rec = Arc::new(Recorder::default());
    let cache = AudioCache::open(dir.path().to_path_buf(), rec.clone()).unwrap();
    let e = cache.entry(&key("crash"));
    assert!(!e.is_complete());
    assert!(e.missing_chunks().is_empty());
    assert!(e.complete_if_ready());
    assert_eq!(cache.complete_len(&stem), Some(body.len() as u64));
    assert_eq!(rec.completed.lock().unwrap().len(), 1);
}

#[test]
fn remove_reports_only_real_deletions_and_validity_needs_a_container_header() {
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let stem = key("v").stem();
    let path = dir.path().join(format!("{stem}.m4a"));
    std::fs::write(&path, [0u8; 64]).unwrap();
    assert!(!cache.looks_valid(&stem));
    let mut mp4 = vec![0u8; 64];
    mp4[4..8].copy_from_slice(b"ftyp");
    std::fs::write(&path, &mp4).unwrap();
    assert!(cache.looks_valid(&stem));
    let mut webm = vec![0u8; 64];
    webm[..4].copy_from_slice(&[0x1A, 0x45, 0xDF, 0xA3]);
    std::fs::write(&path, &webm).unwrap();
    assert!(cache.looks_valid(&stem));
    // Nothing on disk is still a successful removal.
    assert!(cache.remove(&stem));
    assert!(cache.remove(&stem));
    assert!(!path.exists());
}

#[test]
fn oversized_map_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let stem = key("bigmap").stem();
    let mut map = b"FLWYMAP1".to_vec();
    map.extend_from_slice(&(CHUNK * 2).to_le_bytes());
    map.extend_from_slice(&[0xFF; 4096]);
    std::fs::write(dir.path().join(format!("{stem}.map")), map).unwrap();
    std::fs::write(dir.path().join(format!("{stem}.part")), vec![1u8; 10]).unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let e = cache.entry(&key("bigmap"));
    assert_eq!(e.total(), None, "the oversized map was not trusted");
}

#[cfg(windows)]
#[test]
fn junction_cache_folder_and_linked_files_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("elsewhere");
    std::fs::create_dir_all(&target).unwrap();
    let link = dir.path().join("audio-cache");
    let ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&target)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("mklink /J unavailable: skipped");
        return;
    }
    assert!(AudioCache::open(link, Arc::new(NoListener)).is_err());

    // A complete file that is a junction is not read.
    let real = dir.path().join("real");
    std::fs::create_dir_all(&real).unwrap();
    let cache = AudioCache::open(real.clone(), Arc::new(NoListener)).unwrap();
    let stem = key("lnk").stem();
    let ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(real.join(format!("{stem}.m4a")))
        .arg(&target)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(ok);
    assert!(cache.complete_len(&stem).is_none());
    assert!(!cache.looks_valid(&stem));
}

#[test]
fn only_junction_and_symlink_tags_count_as_links() {
    use flowy_audio::cache::is_link_tag;
    assert!(is_link_tag(0xA000_0003)); // mount point (junction)
    assert!(is_link_tag(0xA000_000C)); // symbolic link
    assert!(!is_link_tag(0x9000_601A)); // OneDrive cloud placeholder
    assert!(!is_link_tag(0x8000_0013)); // dedup
    assert!(!is_link_tag(0x8000_0017)); // WOF compressed
}

#[cfg(windows)]
#[test]
fn locked_file_is_unavailable_not_corrupt() {
    use flowy_audio::cache::FileCheck;
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let stem = key("lock").stem();
    let path = dir.path().join(format!("{stem}.m4a"));
    let mut body = vec![0u8; 64];
    body[4..8].copy_from_slice(b"ftyp");
    std::fs::write(&path, &body).unwrap();
    assert_eq!(cache.check_complete(&stem, 64), FileCheck::Valid);
    assert_eq!(cache.check_complete(&stem, 65), FileCheck::Corrupt);
    // Injected I/O error: another handle holds the file with no sharing.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    assert_eq!(cache.check_complete(&stem, 64), FileCheck::Unavailable);
    drop(lock);
    std::fs::write(&path, [0u8; 64]).unwrap();
    assert_eq!(cache.check_complete(&stem, 64), FileCheck::Corrupt);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(cache.check_complete(&stem, 64), FileCheck::Corrupt);
}
