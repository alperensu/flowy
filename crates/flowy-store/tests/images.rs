use flowy_store::ImageCache;
use image::{Rgba, RgbaImage};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;

fn png(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_pixel(w, h, Rgba(color));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// `/a`, `/b`, `/big` yollarını sunar; istek sayısını sayar.
fn serve() -> (String, Arc<AtomicUsize>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    thread::spawn(move || {
        for req in server.incoming_requests() {
            h.fetch_add(1, Ordering::SeqCst);
            let body = match req.url() {
                "/a" => png(40, 40, [200, 10, 10, 255]),
                "/b" => png(40, 40, [10, 200, 10, 255]),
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
    let c = ImageCache::new(dir.path().to_path_buf(), 32 << 20);
    let img = c.get_or_fetch(&format!("{base}/a"), 16).unwrap();
    assert_eq!((img.width(), img.height()), (16, 16));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // ikinci çağrı bellekten
    c.get_or_fetch(&format!("{base}/a"), 16).unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // yeni örnek: diskten, ağa çıkmaz
    let c2 = ImageCache::new(dir.path().to_path_buf(), 32 << 20);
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
    let c = ImageCache::new(dir.path().to_path_buf(), 1024 * 2);
    let (a, b) = (format!("{base}/a"), format!("{base}/b"));
    let ia = c.get_or_fetch(&a, 16).unwrap();
    c.get_or_fetch(&b, 16).unwrap();
    // a, b ile sığar; üçüncü (farklı boyut) en eskiyi (a) düşürür.
    c.get_or_fetch(&b, 8).unwrap();
    c.get_or_fetch(&b, 8).unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    // a bellekten düşmüş olmalı: yeni Arc, ağ yok.
    let again = c.get_or_fetch(&a, 16).unwrap();
    assert!(!Arc::ptr_eq(&ia, &again));
    assert_eq!(*ia, *again);
    assert_eq!(hits.load(Ordering::SeqCst), 3);
}

#[test]
fn rejects_bad_input() {
    let (base, _) = serve();
    let dir = tempfile::tempdir().unwrap();
    let c = ImageCache::new(dir.path().to_path_buf(), 1 << 20);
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
    let c = ImageCache::new(dir.path().to_path_buf(), 64 << 20);
    let url = format!("{base}/a");
    let bg = c.blurred_background(&url).unwrap();
    // kaynak 40x40 küçük: büyütülmez, ama düz renk bulanıklıkta korunur ve %35 kararır.
    let px = bg.get_pixel(bg.width() / 2, bg.height() / 2);
    assert_eq!(px[3], 255);
    assert!(
        (px[0] as i32 - (200.0f32 * 0.65).round() as i32).abs() <= 2,
        "{px:?}"
    );
    let n = hits.load(Ordering::SeqCst);
    c.blurred_background(&url).unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), n);
    // ayrı anahtar: normal görsel de ayrı dosya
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
    let c = ImageCache::new(dir.path().to_path_buf(), 64 << 20);
    let bg = c.blurred_background(&format!("{base}/wide")).unwrap();
    assert_eq!((bg.width(), bg.height()), (640, 320));
}
