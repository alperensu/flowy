use super::*;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use flowy_audio::cache::{AudioCache, CacheKey, NoListener, fetch_to_cache, finish};
use flowy_audio::range_reader::{CHUNK, RangeReader, default_client, is_expired};
use flowy_plugin_api::AudioCodec;

/// Yerel "YouTube": `kN` kimlikleri sırayla verilir, ilk `limited` tanesi kısıtlıdır.
struct World {
    base: String,
    body: Vec<u8>,
    limited: usize,
    scrapes: AtomicUsize,
    players: AtomicUsize,
    refusals: AtomicUsize,
    requests: AtomicUsize,
    /// Kimlik isteği ardında takılan bir engelleyici iş (DNS sorgusu gibi) bırakır.
    hangs: AtomicBool,
}

struct FakeWeb(Arc<World>);

#[async_trait]
impl Web for FakeWeb {
    async fn scrape(&self) -> ProviderResult<String> {
        if self.0.hangs.load(Ordering::SeqCst) {
            tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_secs(5)));
            tokio::task::yield_now().await;
        }
        let n = self.0.scrapes.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(format!("k{n}"))
    }
    async fn player(&self, video: &str, visitor: &str) -> ProviderResult<Vec<AudioStream>> {
        self.0.players.fetch_add(1, Ordering::SeqCst);
        let len = self.0.body.len();
        Ok([(140, len), (139, len / 2)]
            .map(|(itag, clen)| AudioStream {
                url: format!(
                    "{}/{visitor}/{video}?itag={itag}&clen={clen}&lmt=7&expire=9999999999",
                    self.0.base
                ),
                codec: AudioCodec::Aac,
                bitrate: 128_000,
                content_length: Some(clen as u64),
                expires_at: Some(9_999_999_999),
                loudness_db: None,
                headers: vec![],
            })
            .into())
    }
}

fn serve(server: &tiny_http::Server, w: &World) {
    for rq in server.incoming_requests() {
        w.requests.fetch_add(1, Ordering::SeqCst);
        let visitor: usize = rq.url()[2..].split('/').next().unwrap().parse().unwrap();
        let (a, b): (usize, usize) = {
            let range = rq
                .headers()
                .iter()
                .find(|h| h.field.equiv("Range"))
                .and_then(|h| h.value.as_str().strip_prefix("bytes="))
                .unwrap();
            let (a, b) = range.split_once('-').unwrap();
            (a.parse().unwrap(), b.parse().unwrap())
        };
        if visitor <= w.limited && a as u64 >= CHUNK {
            w.refusals.fetch_add(1, Ordering::SeqCst);
            let _ = rq.respond(tiny_http::Response::empty(403));
            continue;
        }
        let b = b.min(w.body.len() - 1);
        let cr = format!("bytes {a}-{b}/{}", w.body.len());
        let cr = tiny_http::Header::from_bytes(&b"Content-Range"[..], cr.as_bytes()).unwrap();
        let _ = rq.respond(
            tiny_http::Response::from_data(&w.body[a..=b])
                .with_status_code(206)
                .with_header(cr),
        );
    }
}

/// `limited`: ilk kaç kimlik ilk 1 MiB'dan sonrasını reddeder.
fn world(limited: usize) -> (Arc<World>, Arc<StreamSource>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let w = Arc::new(World {
        base: format!("http://{}", server.server_addr().to_ip().unwrap()),
        body: (0..CHUNK as usize * 3 + 777)
            .map(|i| ((i * 31 + i / 251) % 256) as u8)
            .collect(),
        limited,
        scrapes: AtomicUsize::new(0),
        players: AtomicUsize::new(0),
        refusals: AtomicUsize::new(0),
        requests: AtomicUsize::new(0),
        hangs: AtomicBool::new(false),
    });
    let served = w.clone();
    std::thread::spawn(move || serve(&server, &served));
    let web = w.clone();
    let source = StreamSource::with_web(Box::new(move || Ok(Box::new(FakeWeb(web.clone())))));
    (w, Arc::new(source))
}

fn resolve(s: &StreamSource, video: &str) -> AudioStream {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    rt.block_on(s.resolve(video)).unwrap().remove(0)
}

fn play(s: &Arc<StreamSource>, stream: AudioStream) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    RangeReader::new(default_client(), stream, s.clone())?.read_to_end(&mut out)?;
    Ok(out)
}

fn count(n: &AtomicUsize) -> usize {
    n.load(Ordering::SeqCst)
}

#[test]
fn playback_goes_on_with_a_second_visitor() {
    let (w, s) = world(1);
    let first = resolve(&s, "song");
    assert!(play(&s, first.clone()).unwrap() == w.body);
    assert_eq!(count(&w.scrapes), 2, "ilk kimlik ve tek değişim");
    // Eski adres artık dağıtılmaz; yenisi olağan biçimde kullanılır.
    assert!(!s.usable(&first.url));
    assert!(s.is_limited("k1"));
    assert!(s.usable(&resolve(&s, "song").url));
}

#[test]
fn download_and_cache_fill_finish_with_a_second_visitor() {
    let (w, s) = world(1);
    let dir = tempfile::tempdir().unwrap();
    let cache = AudioCache::open(dir.path().to_path_buf(), Arc::new(NoListener)).unwrap();
    let never = AtomicBool::new(false);
    let old = resolve(&s, "a");
    let download = cache.entry(&CacheKey::new("ytmusic", "a", "140"));
    fetch_to_cache(
        default_client(),
        &old,
        s.clone(),
        &download,
        &never,
        &mut |_, _| {},
    )
    .unwrap();
    // Arka plan doldurması eski adresi hatırlasa da yenisiyle tamamlar.
    let fill = cache.entry(&CacheKey::new("ytmusic", "a2", "140"));
    finish(default_client(), &old, s.clone(), &fill, &never).unwrap();
    for e in [download, fill] {
        assert!(e.is_complete());
        for idx in 0..4u64 {
            let at = (idx * CHUNK) as usize;
            let end = w.body.len().min(at + CHUNK as usize);
            assert!(e.read_chunk(idx).unwrap() == w.body[at..end]);
        }
    }
    assert_eq!(count(&w.scrapes), 2);
}

#[test]
fn many_refusals_at_once_replace_the_visitor_once() {
    let (w, s) = world(1);
    let songs: Vec<_> = ["a", "b", "c", "a", "b", "c"]
        .iter()
        .map(|v| resolve(&s, v))
        .collect();
    assert_eq!(count(&w.scrapes), 1);
    let gate = std::sync::Barrier::new(songs.len());
    std::thread::scope(|t| {
        for song in &songs {
            t.spawn(|| {
                gate.wait();
                let new = s.renew(&song.url, &|| false).unwrap();
                assert!(new.contains("/k2/"), "{new}");
            });
        }
    });
    assert_eq!(count(&w.scrapes), 2);
    // Altı ilk çözüm ve şarkı başına bir oynatıcı isteği.
    assert_eq!(count(&w.players), 9);
}

#[test]
fn a_late_refusal_of_an_old_visitor_keeps_the_new_one() {
    let (w, s) = world(1);
    let (a, b) = (resolve(&s, "a"), resolve(&s, "b"));
    for url in [&a.url, &b.url, &a.url] {
        assert!(s.renew(url, &|| false).unwrap().contains("/k2/"));
    }
    assert_eq!(count(&w.scrapes), 2);
    assert_eq!(s.visitor_at(Instant::now()).unwrap().id, "k2");
}

#[test]
fn attempts_are_bounded_when_every_visitor_is_limited() {
    let (w, s) = world(usize::MAX);
    let stream = resolve(&s, "song");
    let e = play(&s, stream.clone()).unwrap_err();
    assert!(is_expired(&e), "bugünkü hata: {e}");
    assert_eq!(count(&w.scrapes), 1 + MAX_SCRAPES_PER_SONG);
    // Yeniden denemek ve başka şarkılar da sınırı aşmaz; son kimlik elde kalır.
    assert!(play(&s, stream).is_err());
    assert_eq!(count(&w.scrapes), 1 + MAX_SCRAPES_PER_SONG);
    for i in 0..10 {
        let song = resolve(&s, &format!("other{i}"));
        assert!(s.usable(&song.url));
        assert!(play(&s, song).is_err());
    }
    assert_eq!(count(&w.scrapes), 1 + MAX_SCRAPES);
    assert!(s.visitor_at(Instant::now()).is_some());
}

#[test]
fn a_good_visitor_costs_no_extra_request() {
    let (w, s) = world(0);
    for song in ["a", "b"] {
        let stream = resolve(&s, song);
        assert!(play(&s, stream.clone()).unwrap() == w.body);
        assert!(s.usable(&stream.url));
    }
    assert_eq!((count(&w.scrapes), count(&w.players)), (1, 2));
    // Dört parçalık iki şarkı: parça başına bir istek.
    assert_eq!((count(&w.requests), count(&w.refusals)), (8, 0));
}

#[test]
fn expired_and_foreign_addresses_are_not_renewed() {
    let (w, s) = world(1);
    let old = resolve(&s, "a").url.replace("9999999999", "1000");
    s.state().issued[0].urls.push(old.clone());
    assert_eq!(s.renew(&old, &|| false), None);
    // Hesap (TV) ve yt-dlp adresleri bu kaynaktan çıkmaz.
    let foreign = "https://rr1.googlevideo.com/x?itag=140";
    assert_eq!(s.renew(foreign, &|| false), None);
    assert_eq!(count(&w.scrapes), 1);
    assert_eq!(s.visitor_at(Instant::now()).unwrap().id, "k1");
}

#[test]
fn a_cancelled_reader_spends_no_new_visitor() {
    let (w, s) = world(1);
    let song = resolve(&s, "a");
    assert_eq!(s.renew(&song.url, &|| true), None);
    assert_eq!(count(&w.scrapes), 1);
    assert_eq!(s.visitor_at(Instant::now()).unwrap().id, "k1");
}

#[test]
fn a_hanging_lookup_does_not_hold_the_renewal() {
    let (w, s) = world(1);
    let song = resolve(&s, "a");
    w.hangs.store(true, Ordering::SeqCst);
    let began = Instant::now();
    assert!(s.renew(&song.url, &|| false).is_some());
    assert!(began.elapsed() < Duration::from_secs(3));
}

#[test]
fn only_the_same_file_replaces_an_address() {
    let u = "https://a/v?itag=140&clen=10&lmt=5&sig=1";
    assert!(same_file(u, "https://b/v?lmt=5&itag=140&sig=2&clen=10"));
    for other in ["itag=139&clen=10&lmt=5", "itag=140&clen=11&lmt=5", "x=1"] {
        assert!(!same_file(u, &format!("https://b/v?{other}")), "{other}");
    }
    assert!(!same_file("https://a/v", "https://b/v"));
}
