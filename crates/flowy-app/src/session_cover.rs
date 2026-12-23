//! Medya oturumunun kapağı (kilit ekranı, bildirim, ana ekran bileşeni, Android Auto "şimdi çalıyor").
//!
//! Oturum kapağı uzak adres olarak değil, uygulamanın kendi görsel önbelleğindeki dosya olarak
//! gider: çevrimdışıyken de çalar. Çalan parçanın önbellekte kapağı varsa en büyüğü kullanılır;
//! yoksa ağ varken tek bir arka plan iş parçacığı onu indirip önbelleğe yazar (bir dahaki sefere
//! hazır olsun diye), ağ yokken geri çekilerek yeniden dener. Disk, çözme ve ağ işi yalnız bu
//! iş parçacığında yapılır; medya merkezinin kilidi hiçbir zaman bu işlerle birlikte tutulmaz.
//!
//! Aynı modül, çevrimdışı çalabilen şarkıların kapağını kayıtlı tutar: indirilmiş şarkılarda
//! eksik kapaklar Wi-Fi'da küçük gruplarla sessizce tamamlanır, bilgisayardan kopyalanan (LAN)
//! şarkıların kapağı kopyayla birlikte kaydedilir.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use flowy_plugin_api::Track;
use flowy_store::{CachedFile, ImageCache, Store, cached_files, url_hash};

/// Oturuma giden kapağın en büyük kenarı (Kotlin tarafı bu sınıra JPEG'e küçültür).
pub const SESSION_PX: u32 = 512;
/// Başarısız denemeler arası bekleme (son değer tekrarlanır).
const BACKOFF: [Duration; 6] = [
    Duration::from_secs(3),
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(120),
    Duration::from_secs(300),
];
/// Bir turda en çok kaç eksik kapaklı indirme işlenir.
const BACKFILL_BATCH: usize = 4;
/// Gruplar arası bekleme (sessiz, düşük yük).
const BACKFILL_GAP: Duration = Duration::from_secs(20);
/// Yapacak iş kalmadığında yeniden bakma aralığı.
const BACKFILL_IDLE: Duration = Duration::from_secs(30 * 60);
/// Aynı şarkının kapağı başarısız olduktan sonra bu süre geçmeden yeniden denenmez.
const BACKFILL_RETRY: Duration = Duration::from_secs(6 * 3600);

/// Görsel önbelleğinin klasörü ve disk bütçesi.
#[derive(Clone)]
struct Config {
    dir: PathBuf,
    disk_limit: u64,
}

static CONFIG: Mutex<Option<Config>> = Mutex::new(None);
static CACHE: Mutex<Option<(PathBuf, Arc<ImageCache>)>> = Mutex::new(None);

/// Görsel önbelleği klasörünü bildirir (çekirdek kurulurken).
pub fn configure(dir: PathBuf, disk_limit: u64) {
    *CONFIG.lock().unwrap_or_else(|e| e.into_inner()) = Some(Config { dir, disk_limit });
}

/// Kullanıcı görsel önbelleği boyutunu değiştirince oturum kapakları da aynı bütçeyi izler.
pub fn set_disk_limit(bytes: u64) {
    if let Some(c) = CONFIG.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        c.disk_limit = bytes;
    }
    // Önbellek kurulmuşsa yeni bütçe hemen uygulanır (kurulmadıysa kurulurken okunur).
    let built = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|(_, c)| c.clone());
    if let Some(c) = built {
        c.set_disk_limit(bytes);
    }
}

fn config() -> Option<Config> {
    CONFIG.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Bu işlemin görsel önbelleği (yalnız arka plan iş parçacıklarında çağrılır: ilk kurulum diski
/// temizler). Disk bütçesi kullanıcının ayarıdır; varsayılana göre kırpma yapmaz.
fn cache() -> Option<Arc<ImageCache>> {
    let cfg = config()?;
    let mut slot = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((dir, c)) = slot.as_ref()
        && *dir == cfg.dir
    {
        return Some(c.clone());
    }
    let c = Arc::new(ImageCache::with_limit(
        cfg.dir.clone(),
        256 * 1024,
        cfg.disk_limit,
    ));
    *slot = Some((cfg.dir, c.clone()));
    Some(c)
}

/// Arayüzün görsel önbelleğinden istediği `(adres, boyut)` çiftleri: indirilen şarkının kapağı
/// çevrimdışıyken aynı anahtarlarla bulunsun diye bunlar sabitlenir. Oturum boyutu da vardır.
pub fn ui_cover_urls(t: &Track) -> Vec<(String, Option<u32>)> {
    use crate::pages::{LARGE_ART_PX, NOW_ART_PX, ROW_ART_PX};
    let mut v = vec![
        (crate::pages::row_art_url(t).to_string(), Some(ROW_ART_PX)),
        (
            crate::pages::large_art_url(&t.thumbnails),
            Some(LARGE_ART_PX),
        ),
    ];
    if let Some(th) = t.best_thumbnail(crate::images::COVER_PX) {
        v.push((th.url.clone(), Some(crate::images::COVER_PX)));
    }
    if let Some(th) = t.best_thumbnail(400) {
        v.push((th.url.clone(), None));
    }
    // Oturum (kilit ekranı) kapağı: hizmet `best_thumbnail(512)`'yi ister.
    if let Some(th) = t.best_thumbnail(SESSION_PX) {
        v.push((th.url.clone(), Some(SESSION_PX)));
    }
    let (now, fallback) = crate::pages::now_art_urls(&t.thumbnails);
    v.push((now, Some(NOW_ART_PX)));
    if let Some(f) = fallback {
        v.push((f, Some(NOW_ART_PX)));
    }
    v.retain(|(u, _)| !u.is_empty());
    v
}

/// Şarkının önbellekte aranabilecek tüm adresleri: arayüz anahtarları ve ham küçük resimler.
pub fn candidate_urls(t: &Track) -> Vec<String> {
    let mut seen = HashSet::new();
    ui_cover_urls(t)
        .into_iter()
        .map(|(u, _)| u)
        .chain(t.thumbnails.iter().map(|th| th.url.clone()))
        .filter(|u| !u.is_empty() && seen.insert(u.clone()))
        .collect()
}

/// Önbellekteki en büyük kapak (eşitlikte sabitlenmiş olan).
pub fn largest(files: Vec<CachedFile>) -> Option<CachedFile> {
    files.into_iter().max_by_key(|f| (f.size_px, f.pinned))
}

/// Oturuma verilecek hazır kapak dosyası: yerel kitaplığın kendi küçük JPEG'i ya da görsel
/// önbelleğindeki en büyük kopya. Yalnız disk okur (ağ yok).
pub fn local_file(dir: &Path, t: &Track) -> Option<PathBuf> {
    for th in &t.thumbnails {
        if th.url.starts_with(flowy_store::LOCAL_COVER_URL_PREFIX) {
            return crate::images::local_cover_file(&th.url).filter(|p| p.is_file());
        }
    }
    largest(cached_files(dir, &candidate_urls(t))).map(|f| f.path)
}

/// Oturumun gördüğü adres biçimi.
pub fn file_url(path: &Path) -> String {
    format!("file://{}", path.to_string_lossy().replace('\\', "/"))
}

enum Msg {
    /// Çalan parça değişti.
    Request { key: String, track: Box<Track> },
    /// Ağ döndü ya da kapak başka yoldan hazır olmuş olabilir: şimdi yeniden dene.
    Poke,
}

static WORKER: OnceLock<Sender<Msg>> = OnceLock::new();

fn worker() -> &'static Sender<Msg> {
    WORKER.get_or_init(|| {
        let (tx, rx) = unbounded();
        let _ = std::thread::Builder::new()
            .name("flowy-session-cover".into())
            .spawn(move || run(&rx));
        tx
    })
}

/// Çalan parçanın oturum kapağını hazırlatır (hemen döner; iş arka planda).
pub fn request(key: String, track: Track) {
    let _ = worker().send(Msg::Request {
        key,
        track: Box::new(track),
    });
}

/// Ağ döndü ya da çalan parçanın kapağı hazır olmuş olabilir.
pub fn poke() {
    if WORKER.get().is_some() {
        let _ = worker().send(Msg::Poke);
    }
}

/// Bir denemenin sonucu.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// Yayımlandı ya da yapılacak bir şey yok.
    Done,
    /// Ağ/önbellek şimdilik yetmedi: geri çekilip yeniden denenecek.
    Retry,
}

/// `attempt`. denemeden sonraki bekleme; geri çekilmeler bitince `None` (artık zamanlayıcı yok,
/// yalnız ağ dönüşü ya da indirme bitişi yeniden açar).
fn retry_wait(attempt: usize) -> Option<Duration> {
    BACKOFF.get(attempt).copied()
}

fn run(rx: &Receiver<Msg>) {
    let mut current: Option<(String, Box<Track>)> = None;
    let mut attempt = 0usize;
    let mut done = true;
    loop {
        // Sınırlı deneme: bütün geri çekilmeler bitince uyanma yok; ağ dönünce (`Poke`) ya da
        // indirme bitince yeniden denenir (mobil veride boşuna uyanıp ağa çıkmasın).
        let msg = if let (true, Some(wait)) = (current.is_some() && !done, retry_wait(attempt)) {
            match rx.recv_timeout(wait) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => return,
            }
        };
        match msg {
            Some(Msg::Request { key, track }) => {
                // Birikenlerden yalnız en sonuncusu.
                let (mut key, mut track) = (key, track);
                for m in rx.try_iter() {
                    if let Msg::Request { key: k, track: t } = m {
                        (key, track) = (k, t);
                    }
                }
                current = Some((key, track));
                attempt = 0;
                done = false;
            }
            Some(Msg::Poke) => {
                // Biten iş ağ değişikliğiyle yeniden açılmaz.
                if current.is_none() || done {
                    continue;
                }
                if let Some(c) = cache() {
                    c.clear_failures();
                }
                attempt = 0;
            }
            None => attempt += 1,
        }
        if done {
            continue;
        }
        let Some((key, track)) = current.as_ref() else {
            continue;
        };
        // Parça bu arada değiştiyse eski iş hiç başlamaz.
        if !crate::android_media::is_current(key) {
            current = None;
            done = true;
            continue;
        }
        if attempt_once(key, track) == Outcome::Done {
            done = true;
        }
    }
}

fn attempt_once(key: &str, track: &Track) -> Outcome {
    let Some(cfg) = config() else {
        return Outcome::Done;
    };
    if let Some(path) = local_file(&cfg.dir, track) {
        crate::android_media::publish_art(key, &file_url(&path));
        return Outcome::Done;
    }
    let Some(thumb) = track.best_thumbnail(SESSION_PX) else {
        return Outcome::Done;
    };
    let url = thumb.url.clone();
    let Some(cache) = cache() else {
        return Outcome::Done;
    };
    if url.starts_with(flowy_store::LAN_COVER_URL_PREFIX) {
        // Bilgisayardaki kapak: bağlıysa alınıp yazılır; değilse (çevrimdışı) kapaksız kalır.
        return match crate::pages::devices::service()
            .map(|s| crate::images::lan_now_cover(s.receiver(), &url, SESSION_PX))
        {
            Some(Ok(img)) if cache.put(&url, SESSION_PX, &img, false).is_ok() => {
                publish_cached(key, &cfg.dir, track)
            }
            _ => Outcome::Retry,
        };
    }
    if !cache.allows(&url) {
        // Önbelleğin güvenlik kurallarına uymayan adres (başka CDN): önceki gibi uzak adres
        // oturuma verilir, Kotlin kendisi yükler (çevrimdışıyken yine kapaksız).
        if url.starts_with("https://") {
            crate::android_media::publish_art(key, &url);
        }
        return Outcome::Done;
    }
    match cache.get_or_fetch(&url, SESSION_PX) {
        Ok(img) => match publish_cached(key, &cfg.dir, track) {
            Outcome::Retry => {
                // Bellekten geldi ama dosya yok (disk yazımı olmadı): bir kez yazmayı dene;
                // olmazsa sonsuz döngüye girme, vazgeç.
                if cache.put(&url, SESSION_PX, &img, false).is_ok() {
                    publish_cached(key, &cfg.dir, track);
                }
                Outcome::Done
            }
            done => done,
        },
        Err(_) => Outcome::Retry,
    }
}

fn publish_cached(key: &str, dir: &Path, track: &Track) -> Outcome {
    match local_file(dir, track) {
        Some(path) => {
            crate::android_media::publish_art(key, &file_url(&path));
            Outcome::Done
        }
        None => Outcome::Retry,
    }
}

// ----- çevrimdışı şarkıların kapağı -----

/// Bilgisayardan kopyalanan (LAN) şarkının kapağını kopyayla birlikte kaydeder (sabitlenmiş:
/// önbellek temizliği silmez). `true`: kapak kayıtlı (zaten vardı ya da şimdi yazıldı).
pub fn save_lan_cover(receiver: &flowy_lan::LanReceiver, lan_track_id: &str) -> bool {
    let (Some(cfg), Some(cache)) = (config(), cache()) else {
        return false;
    };
    let url = format!("{}{lan_track_id}", flowy_store::LAN_COVER_URL_PREFIX);
    if cached_files(&cfg.dir, std::slice::from_ref(&url))
        .iter()
        .any(|f| f.pinned)
    {
        return true;
    }
    match crate::images::lan_now_cover(receiver, &url, SESSION_PX) {
        Ok(img) => cache.put(&url, SESSION_PX, &img, true).is_ok(),
        Err(_) => false,
    }
}

/// Çevrimdışı kopya silinince sabitlenmiş kapağı da bırakır.
pub fn forget_lan_cover(lan_track_id: &str) {
    let Some(cache) = cache() else {
        return;
    };
    let url = format!("{}{lan_track_id}", flowy_store::LAN_COVER_URL_PREFIX);
    cache.unpin(&url, Some(SESSION_PX));
}

/// Hangi indirmelerin sabitlenmiş kapağı yok: bir kez dizin okunarak.
fn missing_covers<'a>(dir: &Path, tracks: &'a [Track]) -> Vec<&'a Track> {
    let urls: Vec<Vec<String>> = tracks.iter().map(candidate_urls).collect();
    let all: Vec<String> = urls.iter().flatten().cloned().collect();
    let pinned: HashSet<String> = cached_files(dir, &all)
        .into_iter()
        .filter(|f| f.pinned)
        .map(|f| f.hash)
        .collect();
    tracks
        .iter()
        .zip(&urls)
        .filter(|(t, urls)| {
            !urls.is_empty()
                && !t.thumbnails.is_empty()
                && !urls.iter().any(|u| pinned.contains(&url_hash(u)))
        })
        .map(|(t, _)| t)
        .collect()
}

static BACKFILL_STORE: Mutex<Option<Store>> = Mutex::new(None);
static BACKFILL: OnceLock<Sender<()>> = OnceLock::new();

/// Eksik kapakları tamamlayan işçiyi başlatır (süreç başına bir kez); depoyu her çağrıda yeniler.
pub fn start_backfill(store: Store) {
    *BACKFILL_STORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(store);
    BACKFILL.get_or_init(|| {
        let (tx, rx) = unbounded::<()>();
        let _ = std::thread::Builder::new()
            .name("flowy-cover-backfill".into())
            .spawn(move || {
                let mut tried: HashMap<String, Instant> = HashMap::new();
                // Açılışta hemen yük bindirme: ilk tur biraz sonra.
                let mut wait = Some(Duration::from_secs(30));
                loop {
                    match wait {
                        Some(w) => match rx.recv_timeout(w) {
                            Err(RecvTimeoutError::Disconnected) => return,
                            Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                        },
                        // Ölçülü ağda uyanma yok: ağ değişince (`poke_backfill`) tekrar bakılır.
                        None => {
                            if rx.recv().is_err() {
                                return;
                            }
                        }
                    }
                    wait = match backfill_round(&mut tried) {
                        Round::More => Some(BACKFILL_GAP),
                        Round::Idle => Some(BACKFILL_IDLE),
                        Round::Blocked => None,
                    };
                }
            });
        tx
    });
}

/// Ağ değişti: bekleyen tamamlama hemen yeniden bakar.
pub fn poke_backfill() {
    if let Some(tx) = BACKFILL.get() {
        let _ = tx.send(());
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Round {
    More,
    Idle,
    Blocked,
}

fn backfill_round(tried: &mut HashMap<String, Instant>) -> Round {
    let Some(cfg) = config() else {
        return Round::Idle;
    };
    let Some(store) = BACKFILL_STORE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    else {
        return Round::Idle;
    };
    let mut more = false;
    // Ölçülü ağda (mobil veri) hiçbir ağ işi yapılmaz; bilgisayara bağlanma dahil.
    if flowy_core::network::metered() {
        return Round::Blocked;
    }
    // Bilgisayardan kopyalanan şarkılar: yalnız bilgisayar ulaşılabilirken (kendi ağımız).
    if let Some(service) = crate::pages::devices::service() {
        let receiver = service.receiver();
        if let Ok(rows) = receiver.offline_rows(None) {
            let rows: Vec<_> = rows
                .into_iter()
                .filter(|r| r.state == flowy_store::OFFLINE_COMPLETE)
                .map(|r| {
                    let id = flowy_store::lan_track_id(&r.host_id, &r.track_id);
                    let url = format!("{}{id}", flowy_store::LAN_COVER_URL_PREFIX);
                    (id, url)
                })
                .collect();
            // Dizin tek kez okunur (satır başına okuma O(N·M) olurdu).
            let urls: Vec<String> = rows.iter().map(|(_, u)| u.clone()).collect();
            let pinned: HashSet<String> = cached_files(&cfg.dir, &urls)
                .into_iter()
                .filter(|f| f.pinned)
                .map(|f| f.hash)
                .collect();
            let mut done = 0;
            for (id, url) in rows {
                if done >= BACKFILL_BATCH {
                    more = true;
                    break;
                }
                let key = format!("lan:{id}");
                if tried
                    .get(&key)
                    .is_some_and(|t| t.elapsed() < BACKFILL_RETRY)
                    || pinned.contains(&url_hash(&url))
                {
                    continue;
                }
                tried.insert(key, Instant::now());
                done += 1;
                let _ = save_lan_cover(receiver, &id);
            }
        }
    }
    // İndirilmiş şarkılar (aynı ölçüsüz ağ).
    let Ok(rows) = store.downloads_list() else {
        return Round::Idle;
    };
    let tracks: Vec<Track> = rows
        .into_iter()
        .filter(|r| r.state == flowy_core::DownloadState::Done)
        .map(|r| r.track)
        .filter(|t| t.provider != flowy_store::LOCAL_PROVIDER)
        .collect();
    let Some(cache) = cache() else {
        return Round::Idle;
    };
    let mut handled = 0;
    for t in missing_covers(&cfg.dir, &tracks) {
        let key = flowy_core::track_key(t);
        if tried
            .get(&key)
            .is_some_and(|at| at.elapsed() < BACKFILL_RETRY)
        {
            continue;
        }
        if handled >= BACKFILL_BATCH {
            more = true;
            break;
        }
        handled += 1;
        tried.insert(key, Instant::now());
        for (url, px) in ui_cover_urls(t) {
            let _ = cache.pin(&url, px);
        }
    }
    if tried.len() > 4096 {
        tried.retain(|_, at| at.elapsed() < BACKFILL_RETRY);
    }
    if more { Round::More } else { Round::Idle }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::Thumbnail;

    fn track(urls: &[(&str, u32)]) -> Track {
        Track {
            provider: "ytmusic".into(),
            id: "abc".into(),
            title: "t".into(),
            thumbnails: urls
                .iter()
                .map(|(u, px)| Thumbnail {
                    url: (*u).into(),
                    width: *px,
                    height: *px,
                })
                .collect(),
            artists: Vec::new(),
            album: None,
            duration_ms: None,
            explicit: false,
            view_count: None,
        }
    }

    fn px() -> image::RgbaImage {
        image::RgbaImage::from_pixel(4, 4, image::Rgba([9, 9, 9, 255]))
    }

    const U: &str = "https://lh3.googleusercontent.com/abc=w544-h544";

    #[test]
    fn retries_are_bounded_and_then_wait_for_the_network() {
        assert!(retry_wait(0).is_some());
        assert!(retry_wait(BACKOFF.len() - 1).is_some());
        assert_eq!(retry_wait(BACKOFF.len()), None);
    }

    #[test]
    fn the_disk_budget_follows_the_setting_for_a_built_cache() {
        let dir = tempfile::tempdir().unwrap();
        configure(dir.path().to_path_buf(), 50 << 20);
        let c = cache().unwrap();
        assert_eq!(c.disk_limit(), 50 << 20);
        set_disk_limit(80 << 20);
        assert_eq!(c.disk_limit(), 80 << 20);
        assert_eq!(config().unwrap().disk_limit, 80 << 20);
    }

    #[test]
    fn the_session_size_is_one_of_the_pinned_download_keys() {
        // Eski davranış: oturum `best_thumbnail(512)` ister ama indirme bunu hiç sabitlemezdi.
        let t = track(&[(U, 544)]);
        assert!(
            ui_cover_urls(&t)
                .iter()
                .any(|(u, px)| u == U && *px == Some(SESSION_PX))
        );
    }

    #[test]
    fn an_offline_song_gets_its_largest_cached_cover_not_the_remote_url() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().to_path_buf(), 1 << 16);
        let t = track(&[(U, 544)]);
        // Yalnız arayüzün küçük (72) ve 128'lik kopyaları var; 512 yok.
        cache.put(U, 72, &px(), true).unwrap();
        cache.put(U, 128, &px(), true).unwrap();
        let path = local_file(dir.path(), &t).expect("kapak bulunur");
        assert!(path.to_string_lossy().contains("pinned"));
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("_128.webp")
        );
        // Daha büyük bir kopya gelince o seçilir.
        cache.put(U, 480, &px(), false).unwrap();
        let path = local_file(dir.path(), &t).unwrap();
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("_480.webp")
        );
    }

    #[test]
    fn nothing_cached_means_no_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(local_file(dir.path(), &track(&[(U, 544)])).is_none());
        assert!(local_file(dir.path(), &track(&[])).is_none());
    }

    #[test]
    fn another_songs_cover_is_never_picked() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().to_path_buf(), 1 << 16);
        cache
            .put("https://lh3.googleusercontent.com/other", 512, &px(), false)
            .unwrap();
        assert!(local_file(dir.path(), &track(&[(U, 544)])).is_none());
    }

    #[test]
    fn missing_pinned_covers_are_found_in_one_pass() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ImageCache::new(dir.path().to_path_buf(), 1 << 16);
        let with = track(&[(U, 544)]);
        let u2 = "https://lh3.googleusercontent.com/zzz=w544-h544";
        let mut without = track(&[(u2, 544)]);
        without.id = "zzz".into();
        let mut unpinned = track(&[("https://lh3.googleusercontent.com/q", 544)]);
        unpinned.id = "q".into();
        cache.put(U, 128, &px(), true).unwrap();
        // Yalnız evict edilebilir kopyası olan, sabitlenmiş sayılmaz.
        cache
            .put("https://lh3.googleusercontent.com/q", 128, &px(), false)
            .unwrap();
        let all = vec![with, without, unpinned];
        let missing: Vec<String> = missing_covers(dir.path(), &all)
            .into_iter()
            .map(|t| t.id.clone())
            .collect();
        assert_eq!(missing, ["zzz", "q"]);
    }

    #[test]
    fn file_urls_use_forward_slashes() {
        assert_eq!(file_url(Path::new("C:\\a\\b.webp")), "file://C:/a/b.webp");
    }

    #[test]
    fn largest_prefers_size_then_pinned() {
        let f = |px, pinned| CachedFile {
            path: PathBuf::from(format!("{px}-{pinned}")),
            size_px: px,
            pinned,
            hash: String::new(),
        };
        let got = largest(vec![f(128, true), f(512, false), f(512, true), f(72, true)]).unwrap();
        assert_eq!((got.size_px, got.pinned), (512, true));
        assert!(largest(Vec::new()).is_none());
    }

    #[test]
    fn candidate_urls_are_deduplicated_and_include_raw_thumbnails() {
        let t = track(&[(U, 544), ("https://i.ytimg.com/vi/x/hqdefault.jpg", 360)]);
        let urls = candidate_urls(&t);
        assert!(urls.contains(&U.to_string()));
        assert!(urls.contains(&"https://i.ytimg.com/vi/x/hqdefault.jpg".to_string()));
        assert_eq!(urls.len(), urls.iter().collect::<HashSet<_>>().len());
    }
}
