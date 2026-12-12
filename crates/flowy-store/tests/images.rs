use flowy_store::ImageCache;
use image::{Rgba, RgbaImage};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;

/// Test cache that may talk plain http to the local server.
fn cache(dir: &std::path::Path, mem: usize) -> ImageCache {
    ImageCache::new(dir.to_path_buf(), mem)
        .with_allowed_hosts(vec!["127.0.0.1".into(), "localhost".into()])
        .allow_insecure_http(true)
}

fn png(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_pixel(w, h, Rgba(color));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// Serves `/a`, `/b`, `/big` etc. and counts requests.
fn serve() -> (String, Arc<AtomicUsize>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let port = server.server_addr().to_ip().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    thread::spawn(move || {
        for req in server.incoming_requests() {
            h.fetch_add(1, Ordering::SeqCst);
            if req.url() == "/redir" {
                let loc = format!("Location: http://localhost:{port}/a");
                let resp = tiny_http::Response::empty(302)
                    .with_header(loc.parse::<tiny_http::Header>().unwrap());
                let _ = req.respond(resp);
                continue;
            }
            let body = match req.url() {
                "/a" => png(40, 40, [200, 10, 10, 255]),
                "/b" => png(40, 40, [10, 200, 10, 255]),
                "/bomb" => png(5000, 8, [1, 2, 3, 255]),
                "/wide" => png(800, 400, [50, 60, 70, 255]),
                "/big" => vec![0u8; 11 * 1024 * 1024],
                "/junk" => b"not an image".to_vec(),
                _ => {
                    let _ = req.respond(tiny_http::Response::empty(404));
                    continue;
                }
            };
            let _ = req.respond(tiny_http::Response::from_data(body));
        }
    });
    (base, hits)
}

#[test]
fn fetch_resizes_and_caches_on_disk() {
    let (base, hits) = serve();
    let dir = tempfile::tempdir().unwrap();
    let c = cache(dir.path(), 32 << 20);
    let img = c.get_or_fetch(&format!("{base}/a"), 16).unwrap();
    assert_eq!((img.width(), img.height()), (16, 16));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // second call is served from memory
    c.get_or_fetch(&format!("{base}/a"), 16).unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // new instance: served from disk, no network
    let c2 = cache(dir.path(), 32 << 20);
    c2.get_or_fetch(&format!("{base}/a"), 16).unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(std::fs::read_dir(dir.path()).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with("_16.webp")
    }));
}

#[test]
fn lru_eviction() {
    let (base, hits) = serve();
    let dir = tempfile::tempdir().unwrap();
    let c = cache(dir.path(), 1024 * 2);
    let (a, b) = (format!("{base}/a"), format!("{base}/b"));
    let ia = c.get_or_fetch(&a, 16).unwrap();
    c.get_or_fetch(&b, 16).unwrap();
    // a and b fit together; a third (different size) evicts the oldest (a).
    c.get_or_fetch(&b, 8).unwrap();
    c.get_or_fetch(&b, 8).unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    // a must have been evicted from memory: new Arc, no network.
    let again = c.get_or_fetch(&a, 16).unwrap();
    assert!(!Arc::ptr_eq(&ia, &again));
    assert_eq!(*ia, *again);
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}

#[test]
fn rejects_bad_input() {
    let (base, _) = serve();
    let dir = tempfile::tempdir().unwrap();
    let c = cache(dir.path(), 1 << 20);
    assert!(c.get_or_fetch("file:///etc/passwd", 16).is_err());
    assert!(c.get_or_fetch("ftp://x/y.png", 16).is_err());
    assert!(c.get_or_fetch(&format!("{base}/big"), 16).is_err());
    assert!(c.get_or_fetch(&format!("{base}/junk"), 16).is_err());
    assert!(c.get_or_fetch(&format!("{base}/missing"), 16).is_err());
}

#[test]
fn blurred_background_is_640_dark_and_cached_separately() {
    let (base, hits) = serve();
    let dir = tempfile::tempdir().unwrap();
    let c = cache(dir.path(), 64 << 20);
    let url = format!("{base}/a");
    let bg = c.blurred_background(&url).unwrap();
    // 40x40 source is not upscaled; a flat color survives the blur and is 35% darker.
    let px = bg.get_pixel(bg.width() / 2, bg.height() / 2);
    assert_eq!(px[3], 255);
    assert!(
        (px[0] as i32 - (200.0f32 * 0.65).round() as i32).abs() <= 2,
        "{px:?}"
    );
    let n = hits.load(Ordering::SeqCst);
    c.blurred_background(&url).unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), n);
    // separate key: the normal image is a separate file
    c.get_or_fetch(&url, 16).unwrap();
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().any(|n| n.ends_with("_bg.webp")));
    assert!(names.iter().any(|n| n.ends_with("_16.webp")));
}

#[test]
fn blurred_background_downscales_to_640() {
    let (base, _) = serve();
    let dir = tempfile::tempdir().unwrap();
    let c = cache(dir.path(), 64 << 20);
    let bg = c.blurred_background(&format!("{base}/wide")).unwrap();
    assert_eq!((bg.width(), bg.height()), (640, 320));
}

#[test]
fn defaults_reject_http_and_unlisted_hosts_without_network() {
    let (base, hits) = serve();
    let dir = tempfile::tempdir().unwrap();
    let c = ImageCache::new(dir.path().to_path_buf(), 1 << 20);
    // plain http to a non-allowlisted host
    assert!(c.get_or_fetch(&format!("{base}/a"), 16).is_err());
    assert!(c.blurred_background(&format!("{base}/a")).is_err());
    // https, but not an allowlisted host (and a look-alike suffix)
    assert!(c.get_or_fetch("https://example.com/a.png", 16).is_err());
    assert!(c.get_or_fetch("https://evilytimg.com/a.png", 16).is_err());
    // allowlisted host over plain http
    assert!(c.get_or_fetch("http://i.ytimg.com/a.png", 16).is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[test]
fn allowlist_entries_are_normalized() {
    let (base, _) = serve();
    let dir = tempfile::tempdir().unwrap();
    let ok = ImageCache::new(dir.path().to_path_buf(), 1 << 20)
        .with_allowed_hosts(vec!["".into(), " .127.0.0.1 ".into()])
        .allow_insecure_http(true);
    assert!(ok.get_or_fetch(&format!("{base}/a"), 16).is_ok());
    // an empty entry alone must not match anything
    let none = ImageCache::new(dir.path().join("2"), 1 << 20)
        .with_allowed_hosts(vec!["".into()])
        .allow_insecure_http(true);
    assert!(none.get_or_fetch(&format!("{base}/a"), 16).is_err());
}

#[test]
fn oversized_dimensions_are_rejected_and_failures_not_retried() {
    let (base, hits) = serve();
    let dir = tempfile::tempdir().unwrap();
    let c = cache(dir.path(), 1 << 20);
    let url = format!("{base}/bomb");
    assert!(c.get_or_fetch(&url, 16).is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // negative cache: the second attempt does not touch the network
    assert!(c.get_or_fetch(&url, 16).is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn prune_disk_evicts_oldest_and_removes_stale_tmp() {
    use std::time::{Duration, SystemTime};
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, age_secs: u64| {
        let p = dir.path().join(name);
        std::fs::write(&p, vec![0u8; 1000]).unwrap();
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(age_secs))
            .unwrap();
    };
    write("old.webp", 300);
    write("mid.webp", 200);
    write("new.webp", 100);
    write("stale.tmp1-2-ThreadId(3)", 7200);
    write("fresh.tmp1-3-ThreadId(3)", 10);
    let c = ImageCache::new(dir.path().to_path_buf(), 1 << 20).with_disk_limit(2500);
    c.prune_disk().unwrap();
    let names: std::collections::BTreeSet<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!names.contains("old.webp"));
    assert!(names.contains("mid.webp") && names.contains("new.webp"));
    assert!(!names.contains("stale.tmp1-2-ThreadId(3)"));
    assert!(names.contains("fresh.tmp1-3-ThreadId(3)"));
}

#[test]
fn lowering_the_disk_limit_of_a_running_cache_evicts_right_away() {
    let dir = tempfile::tempdir().unwrap();
    for (i, name) in ["a.webp", "b.webp", "c.webp"].iter().enumerate() {
        let p = dir.path().join(name);
        std::fs::write(&p, vec![0u8; 1000]).unwrap();
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(
            std::time::SystemTime::now() - std::time::Duration::from_secs(300 - i as u64 * 100),
        )
        .unwrap();
    }
    let c = ImageCache::new(dir.path().to_path_buf(), 1 << 20).with_disk_limit(10_000);
    assert!(dir.path().join("a.webp").exists());
    c.set_disk_limit(1500);
    assert_eq!(c.disk_limit(), 1500);
    assert!(!dir.path().join("a.webp").exists());
    assert!(!dir.path().join("b.webp").exists());
    assert!(dir.path().join("c.webp").exists());
}

#[test]
fn allowlist_blocks_redirect_to_other_host() {
    let (base, _) = serve();
    let dir = tempfile::tempdir().unwrap();
    let c = ImageCache::new(dir.path().to_path_buf(), 1 << 20)
        .with_allowed_hosts(vec!["127.0.0.1".into()])
        .allow_insecure_http(true);
    assert!(c.get_or_fetch(&format!("{base}/redir"), 16).is_err());
    // both hosts allowed: the same redirect is followed
    let c2 = cache(&dir.path().join("2"), 1 << 20);
    assert!(c2.get_or_fetch(&format!("{base}/redir"), 16).is_ok());
}

#[test]
fn clear_memory_drops_decoded_images_and_disk_refills_without_network() {
    let (base, hits) = serve();
    let dir = tempfile::tempdir().unwrap();
    let c = cache(dir.path(), 1 << 20);
    let url = format!("{base}/a");
    c.get_or_fetch(&url, 16).unwrap();
    assert!(c.memory_bytes() > 0);
    let fetched = hits.load(Ordering::SeqCst);
    assert!(c.clear_memory() > 0);
    assert_eq!(c.memory_bytes(), 0);
    // Read back lazily from disk: no new network request.
    c.get_or_fetch(&url, 16).unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), fetched);
    assert!(c.memory_bytes() > 0);
}
