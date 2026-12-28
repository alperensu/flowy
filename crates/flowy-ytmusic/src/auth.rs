//! İsteğe bağlı YouTube Music hesabı. İki ayrı yetenek vardır:
//!
//! - **Aygıt kodu girişi** (OAuth): TV istemcisiyle kimlikli oynatma ve kitaplık aktarımı.
//! - **Çerez içe aktarma**: kütüphane, beğenilen şarkılar ve kişisel raflar.
//!
//! rustypipe OAuth belirtecini (`oauth_token`) ve çerezi (`auth_cookie`) kendi önbellek
//! JSON'una yazar. [`KeyringStorage`] bu JSON'u böler: iki gizli alan yalnızca işletim
//! sistemi anahtar deposuna (servis "Flowy", hesap "ytmusic"; büyükse "ytmusic#1"...
//! parçalarına) gider; diske yalnızca izin listesindeki alanlar (`clients`, `deobf`)
//! yazılır, bilinmeyen her alan atılır. Belirteç diske düz metin yazılmaz, günlüğe veya
//! hata metnine girmez, genel API'den dönmez.
//!
//! Çıkışta veya hesap değişiminde uygulama ayrıca `Store::cache_clear()` çağırmalıdır
//! (önceki hesaba ait kişisel önbellek kalmasın).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use flowy_plugin_api::{
    ErrorKind, Playlist, PlaylistSummary, ProviderError, ProviderResult, with_timeout,
};
use rustypipe::cache::CacheStorage;
use rustypipe::error::{AuthError, Error as RpError};
use serde_json::{Map, Value};
use url::Url;

use crate::YtMusic;
use crate::mapping::{map_music_playlist, map_playlist_item};

/// Anahtar deposu servis adı.
pub const KEYRING_SERVICE: &str = "Flowy";
/// Anahtar deposu hesap adı (ek parçalar `ytmusic#1`, `ytmusic#2`...).
pub const KEYRING_ACCOUNT: &str = "ytmusic";
/// rustypipe önbellek dosyasının adı.
pub const CACHE_FILE: &str = "rustypipe_cache.json";

const OAUTH_KEY: &str = "oauth_token";
const COOKIE_KEY: &str = "auth_cookie";
/// Önbellek JSON'unda gizli sayılan alanlar.
const SECRET_KEYS: [&str; 2] = [OAUTH_KEY, COOKIE_KEY];
/// Diske yazılmasına izin verilen tek alanlar; geri kalanı atılır.
const DISK_KEYS: [&str; 2] = ["clients", "deobf"];

/// Windows Kimlik Bilgisi Yöneticisi bir girdide 2560 bayta izin verir; pay bırakılır.
const CHUNK_BYTES: usize = 2000;
const MAX_CHUNKS: usize = 16;
const MANIFEST_PREFIX: &[u8] = b"FS1:";

const SAVE_NONE: u8 = 255;
const SAVE_OK: u8 = 0;
const SAVE_TOO_LARGE: u8 = 1;
const SAVE_FAILED: u8 = 2;

const CODE_TIMEOUT: Duration = Duration::from_secs(15);
const REVOKE_TIMEOUT: Duration = Duration::from_secs(5);
const COOKIE_TIMEOUT: Duration = Duration::from_secs(20);
const LIBRARY_TIMEOUT: Duration = Duration::from_secs(15);
const LIBRARY_LIMIT: usize = 200;

/// Hesabın hangi yeteneklerinin etkin olduğu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccountCaps {
    /// Aygıt kodu oturumu var: yaş kısıtlı içerik için kimlikli oynatma.
    pub authenticated_playback: bool,
    /// YouTube Music çerez oturumu var ve geçerli: web kitaplığı ve kişisel raflar.
    pub library: bool,
}

/// Kullanıcıya gösterilecek aygıt kodu bilgisi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCode {
    pub user_code: String,
    /// Doğrulanmış (https, tam konak ve yol) bağlantı; tarayıcıda açılabilir.
    pub verification_url: String,
    pub expires_in_s: u32,
}

/// Doğrulama bağlantısı yalnızca `https://(www.)google.com/device` veya
/// `https://(www.)youtube.com/(device|activate)` olabilir (sorgu/parça/kimlik/özel port yok).
pub fn validate_verification_url(raw: &str) -> ProviderResult<String> {
    let bad = || ProviderError::new(ErrorKind::Auth, "doğrulama bağlantısı güvenli değil");
    let raw = raw.trim();
    // Sunucu şemasız verirse ("google.com/device") https varsay.
    let candidate = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let url = Url::parse(&candidate).map_err(|_| bad())?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port().is_some_and(|p| p != 443)
    {
        return Err(bad());
    }
    let host = url.host_str().ok_or_else(bad)?.to_ascii_lowercase();
    let path = url.path().trim_end_matches('/');
    let ok = match host.as_str() {
        "www.google.com" | "google.com" => path == "/device",
        "www.youtube.com" | "youtube.com" => path == "/device" || path == "/activate",
        _ => false,
    };
    if !ok {
        return Err(bad());
    }
    Ok(format!("https://{host}{path}"))
}

// ---------------------------------------------------------------------------
// Çerez süzme
// ---------------------------------------------------------------------------

/// Oturum için gereken çerez adları; geri kalanı saklanmaz.
const COOKIE_ALLOW: &[&str] = &[
    "SID",
    "HSID",
    "SSID",
    "APISID",
    "SAPISID",
    "SIDCC",
    "LOGIN_INFO",
    "SOCS",
    "PREF",
    "YSC",
    "VISITOR_INFO1_LIVE",
    "VISITOR_PRIVACY_METADATA",
    "__Secure-1PSID",
    "__Secure-3PSID",
    "__Secure-1PAPISID",
    "__Secure-3PAPISID",
    "__Secure-1PSIDTS",
    "__Secure-3PSIDTS",
    "__Secure-1PSIDCC",
    "__Secure-3PSIDCC",
];
const MAX_COOKIE_INPUT: usize = 512 * 1024;

/// Yalnızca `youtube.com` ve alt alanları (rustypipe'ın kendi ayrıştırıcısı gibi);
/// `google.com` çerezleri Google hesabının ana oturumudur, saklanmaz.
fn cookie_domain_ok(domain: &str) -> bool {
    let d = domain.trim_start_matches('.').to_ascii_lowercase();
    d == "youtube.com" || d.ends_with(".youtube.com")
}

/// Bu çerez saklanacaklar arasında mı (youtube.com alanı ve izin listesindeki ad). Giriş
/// penceresi gerisini hiç okuyup taşımaz.
pub fn cookie_wanted(domain: &str, name: &str) -> bool {
    cookie_domain_ok(domain) && COOKIE_ALLOW.contains(&name)
}

fn cookie_value_ok(v: &str) -> bool {
    !v.is_empty() && !v.chars().any(|c| c.is_control() || c == ';' || c == ' ')
}

/// Netscape `cookies.txt` ya da ham `Cookie` başlığından yalnızca youtube.com
/// çerezlerinden gereken adları süzer (google.com çerezleri alınmaz); `ad=değer; ad=değer` başlığı döner. `SAPISID`
/// yoksa hata.
pub fn filter_cookies(text: &str) -> ProviderResult<String> {
    let bad = |m: &str| ProviderError::new(ErrorKind::Auth, m.to_string());
    if text.len() > MAX_COOKIE_INPUT {
        return Err(bad("çerez metni çok büyük"));
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut push = |name: &str, value: &str| {
        if COOKIE_ALLOW.contains(&name)
            && cookie_value_ok(value)
            && !pairs.iter().any(|(n, _)| n == name)
        {
            pairs.push((name.to_string(), value.to_string()));
        }
    };
    if text.lines().any(|l| l.contains('\t')) {
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 7 || !cookie_domain_ok(f[0]) {
                continue;
            }
            push(f[5].trim(), f[6].trim());
        }
    } else {
        let t = text.trim();
        let t = t
            .strip_prefix("Cookie:")
            .or_else(|| t.strip_prefix("cookie:"))
            .unwrap_or(t);
        for part in t.split(';') {
            if let Some((n, v)) = part.trim().split_once('=') {
                push(n.trim(), v.trim());
            }
        }
    }
    if !pairs.iter().any(|(n, _)| n == "SAPISID") {
        return Err(bad("gerekli oturum çerezleri (SAPISID) bulunamadı"));
    }
    Ok(pairs
        .iter()
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join("; "))
}

// ---------------------------------------------------------------------------
// Anahtar deposu (parçalı)
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum SaveError {
    TooLarge,
    Failed,
}

pub(crate) struct Core {
    base: keyring::Entry,
    extras: Vec<keyring::Entry>,
    /// Çıkış silinemediyse süreç boyunca gizli veri yüklenmez/yazılmaz.
    suppressed: bool,
    /// Bu örnek anahtar deposundan gizli veri yüklediyse/yazdıysa.
    had_secrets: bool,
    /// Son başarılı okuma/yazmanın gizli verisi; geçici bir okuma hatasında bu döner.
    cache: Map<String, Value>,
    /// Son okuma geçici bir anahtar deposu hatasıyla bitti (girdi yok değil). Bu durumda
    /// hiçbir girdi silinmez.
    read_failed: bool,
}

/// Okuma sonucu: `Ok(None)` girdi gerçekten yok (veya tanınmayan biçim), `Err` geçici hata.
type RawRead = Result<Option<Vec<u8>>, ()>;

fn secret_or(r: keyring::Result<Vec<u8>>) -> Result<Option<Vec<u8>>, ()> {
    match r {
        Ok(b) => Ok(Some(b)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err(()),
    }
}

fn no_entry_ok(r: keyring::Result<()>) -> bool {
    matches!(r, Ok(()) | Err(keyring::Error::NoEntry))
}

impl Core {
    fn extra(&mut self, i: usize) -> Option<&keyring::Entry> {
        while self.extras.len() < i {
            let n = self.extras.len() + 1;
            let e = keyring::Entry::new(KEYRING_SERVICE, &format!("{KEYRING_ACCOUNT}#{n}")).ok()?;
            self.extras.push(e);
        }
        self.extras.get(i - 1)
    }

    /// Ham gizli bayt dizisini (parçalar birleşik) okur. Girdi yoksa veya biçim bozuksa
    /// `Ok(None)`; anahtar deposu geçici olarak okunamazsa `Err`.
    fn read_raw(&mut self) -> RawRead {
        let Some(base) = secret_or(self.base.get_secret())? else {
            return Ok(None);
        };
        let Some(rest) = base.strip_prefix(MANIFEST_PREFIX) else {
            return Ok(Some(base)); // manifestsiz düz JSON
        };
        let Some(nl) = rest.iter().position(|b| *b == b'\n') else {
            return Ok(None);
        };
        let n: usize = match std::str::from_utf8(&rest[..nl])
            .ok()
            .and_then(|s| s.parse().ok())
        {
            Some(n) if n > 0 && n <= MAX_CHUNKS => n,
            _ => return Ok(None),
        };
        let mut data = rest[nl + 1..].to_vec();
        for i in 1..n {
            let Some(e) = self.extra(i) else {
                return Err(());
            };
            match secret_or(e.get_secret())? {
                Some(c) => data.extend(c),
                None => return Ok(None),
            }
        }
        Ok(Some(data))
    }

    /// Ana girdi var, manifestsiz ve JSON olarak da ayrıştırılamıyor mu?
    fn is_unmanifested_junk(&self) -> bool {
        match self.base.get_secret() {
            Ok(b) => {
                !b.starts_with(MANIFEST_PREFIX)
                    && !matches!(serde_json::from_slice::<Value>(&b), Ok(Value::Object(_)))
            }
            Err(_) => false,
        }
    }

    fn manifest_len(&self) -> usize {
        match self.base.get_secret() {
            Ok(b) => b
                .strip_prefix(MANIFEST_PREFIX)
                .and_then(|r| {
                    let nl = r.iter().position(|c| *c == b'\n')?;
                    std::str::from_utf8(&r[..nl]).ok()?.parse().ok()
                })
                .unwrap_or(1),
            Err(_) => 0,
        }
    }

    fn load(&mut self) -> Map<String, Value> {
        if self.suppressed {
            return Map::new();
        }
        let raw = match self.read_raw() {
            Err(()) => {
                // Geçici hata: bilinen son oturum korunur (yeni istemci kimliksiz kalıp
                // sonraki önbellek yazımında oturumu kalıcı silmesin).
                self.read_failed = true;
                return self.cache.clone();
            }
            Ok(None) => {
                self.read_failed = false;
                self.cache.clear();
                return Map::new();
            }
            Ok(Some(raw)) => {
                self.read_failed = false;
                raw
            }
        };
        let mut out = Map::new();
        if let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&raw) {
            for k in SECRET_KEYS {
                if let Some(v) = m.get(k)
                    && !v.is_null()
                {
                    out.insert(k.to_string(), v.clone());
                }
            }
        } else if self.is_unmanifested_junk() {
            // Eski sürümün (UTF-16 `set_password`) ya da bozuk yazılmış girdisi: tanınmayan
            // gizli veri anahtar deposunda kalmasın.
            self.delete();
        }
        if !out.is_empty() {
            self.had_secrets = true;
        }
        self.cache = out.clone();
        out
    }

    fn save(&mut self, secrets: &Map<String, Value>) -> Result<(), SaveError> {
        if self.suppressed {
            return Err(SaveError::Failed);
        }
        let payload = serde_json::to_vec(secrets).map_err(|_| SaveError::Failed)?;
        let chunks: Vec<&[u8]> = payload.chunks(CHUNK_BYTES).collect();
        let n = chunks.len().max(1);
        if n > MAX_CHUNKS {
            return Err(SaveError::TooLarge);
        }
        let old_n = self.manifest_len();
        let map_err = |e: keyring::Error| match e {
            keyring::Error::TooLong(..) => SaveError::TooLarge,
            _ => SaveError::Failed,
        };
        // Ek parçalar önce, manifestli ana girdi en son. Herhangi bir yazma başarısız olursa
        // az önce yazılanlar dahil her şey silinir (artık parça kalmaz, oturum kapalı kalır).
        let mut res: Result<(), SaveError> = Ok(());
        for (i, c) in chunks.iter().enumerate().skip(1) {
            let r = match self.extra(i) {
                Some(e) => e.set_secret(c).map_err(map_err),
                None => Err(SaveError::Failed),
            };
            if let Err(e) = r {
                res = Err(e);
                break;
            }
        }
        if res.is_ok() {
            let mut base = format!("FS1:{n}\n").into_bytes();
            base.extend_from_slice(chunks.first().copied().unwrap_or(&[]));
            res = self.base.set_secret(&base).map_err(map_err);
        }
        if let Err(e) = res {
            self.delete();
            return Err(e);
        }
        for i in n..old_n.min(MAX_CHUNKS) {
            if let Some(e) = self.extra(i) {
                let _ = e.delete_credential();
            }
        }
        self.had_secrets = true;
        self.cache = secrets.clone();
        Ok(())
    }

    /// Tüm parçaları ve ana girdiyi siler; zaten yoksa başarılı.
    fn delete(&mut self) -> bool {
        let mut ok = true;
        for i in 1..MAX_CHUNKS {
            match self.extra(i) {
                Some(e) => ok &= no_entry_ok(e.delete_credential()),
                None => ok = false,
            }
        }
        ok &= no_entry_ok(self.base.delete_credential());
        self.had_secrets = false;
        self.cache.clear();
        ok
    }
}

pub(crate) struct SecretStore {
    core: Mutex<Core>,
    playback: AtomicBool,
    library: AtomicBool,
    last_save: AtomicU8,
}

impl SecretStore {
    pub(crate) fn new(entry: keyring::Entry) -> Self {
        Self {
            core: Mutex::new(Core {
                base: entry,
                extras: Vec::new(),
                suppressed: false,
                had_secrets: false,
                cache: Map::new(),
                read_failed: false,
            }),
            playback: AtomicBool::new(false),
            library: AtomicBool::new(false),
            last_save: AtomicU8::new(SAVE_NONE),
        }
    }

    /// Varsayılan (işletim sistemi) girdisi; servis "Flowy", hesap "ytmusic".
    pub(crate) fn system() -> ProviderResult<Self> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
            .map(Self::new)
            .map_err(|_| keyring_err())
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set_caps(&self, m: &Map<String, Value>) {
        self.playback
            .store(m.contains_key(OAUTH_KEY), Ordering::SeqCst);
        self.library
            .store(m.contains_key(COOKIE_KEY), Ordering::SeqCst);
    }

    /// Anahtar deposunu okur ve yetenekleri günceller.
    pub(crate) fn refresh(&self) -> Map<String, Value> {
        let m = self.lock().load();
        self.set_caps(&m);
        m
    }

    #[cfg(test)]
    pub(crate) fn has_session(&self) -> bool {
        !self.refresh().is_empty()
    }

    /// Önceki yetenekleri geri yükler (iptal edilen bir istemci yenilemesinden sonra).
    pub(crate) fn restore_caps(&self, (playback, library): (bool, bool)) {
        self.playback.store(playback, Ordering::SeqCst);
        self.library.store(library, Ordering::SeqCst);
    }

    pub(crate) fn caps(&self) -> (bool, bool) {
        (
            self.playback.load(Ordering::SeqCst),
            self.library.load(Ordering::SeqCst),
        )
    }

    fn reset_last_save(&self) {
        self.last_save.store(SAVE_NONE, Ordering::SeqCst);
    }

    fn last_save(&self) -> u8 {
        self.last_save.load(Ordering::SeqCst)
    }
}

fn keyring_err() -> ProviderError {
    ProviderError::new(
        ErrorKind::Other,
        "işletim sistemi anahtar deposuna erişilemedi",
    )
}

// ---------------------------------------------------------------------------
// İptal ile kalıcılaştırma yarışı
// ---------------------------------------------------------------------------

const GATE_OPEN: u8 = 0;
const GATE_CANCELLED: u8 = 1;
const GATE_COMMITTED: u8 = 2;

/// Girişte "İptal" ile oturumun güvenli depoya yazılması arasındaki yarış: ikisinden yalnız
/// biri kazanır. Her giriş kendi kapısını alır.
#[derive(Debug, Default)]
pub struct CommitGate(AtomicU8, tokio::sync::Notify);

impl CommitGate {
    /// Vazgeçer. `false`: oturum yazılmaya çoktan başladı, iptal geç kaldı.
    pub fn cancel(&self) -> bool {
        let cancelled = self
            .0
            .compare_exchange(
                GATE_OPEN,
                GATE_CANCELLED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .map_or_else(|state| state == GATE_CANCELLED, |_| true);
        if cancelled {
            self.1.notify_one();
        }
        cancelled
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst) == GATE_CANCELLED
    }

    fn commit(&self) -> bool {
        self.0
            .compare_exchange(
                GATE_OPEN,
                GATE_COMMITTED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }
}

/// Doğrulama istemcisinin deposu: hiçbir yere yazmaz, yalnız oturum kaydını bellekte tutar.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Option<Value>>>);

impl CacheStorage for Capture {
    fn write(&self, data: &str) {
        if let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(data)
            && let Some(cookie) = map.remove(COOKIE_KEY).filter(|v| !v.is_null())
        {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(cookie);
        }
    }

    fn read(&self) -> Option<String> {
        None
    }
}

fn login_cancelled() -> ProviderError {
    ProviderError::new(ErrorKind::Auth, "giriş iptal edildi")
}

fn cookie_save_err(e: &SaveError) -> ProviderError {
    ProviderError::new(
        ErrorKind::Other,
        match e {
            SaveError::TooLarge => "çerezler anahtar deposuna sığmadı",
            SaveError::Failed => "çerez güvenli depoya kaydedilemedi",
        },
    )
}

// ---------------------------------------------------------------------------
// CacheStorage
// ---------------------------------------------------------------------------

struct Inner {
    path: PathBuf,
    secrets: Arc<SecretStore>,
    /// Kapatılmış depolama hiçbir şey yazmaz; `secrets` kilidi altında değişir.
    closed: AtomicBool,
}

/// rustypipe önbelleğini böler: gizli alanlar anahtar deposuna, izin listesindeki alanlar
/// dosyaya; geri kalan atılır.
#[derive(Clone)]
pub struct KeyringStorage(Arc<Inner>);

/// rustypipe'ın deobf "yeniden deneme kilidini" (`retry_at`, `failed_version`) atar: tek bir
/// çevrimdışı başarısızlık 24 saat boyunca diske yazılı kalmasın; kilit yalnız bellekte
/// (bu süreç ve bu istemci örneği boyunca) geçerli olur. Bir şey silindiyse `true`.
fn strip_retry_lock(disk: &mut Map<String, Value>) -> bool {
    let Some(Value::Object(deobf)) = disk.get_mut("deobf") else {
        return false;
    };
    let a = deobf.remove("retry_at").is_some();
    let b = deobf.remove("failed_version").is_some();
    a || b
}

fn pick(map: &mut Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    for k in keys {
        if let Some(v) = map.remove(*k)
            && !v.is_null()
        {
            out.insert((*k).to_string(), v);
        }
    }
    out
}

impl KeyringStorage {
    pub fn new(cache_file: impl AsRef<Path>, entry: keyring::Entry) -> Self {
        Self::with_secrets(cache_file.as_ref(), Arc::new(SecretStore::new(entry)))
    }

    pub(crate) fn with_secrets(cache_file: &Path, secrets: Arc<SecretStore>) -> Self {
        Self(Arc::new(Inner {
            path: cache_file.to_path_buf(),
            secrets,
            closed: AtomicBool::new(false),
        }))
    }

    /// Bu depolamanın sonraki yazmalarını durdurur (anahtar deposu kilidi altında).
    pub(crate) fn close(&self) {
        let _g = self.0.secrets.lock();
        self.0.closed.store(true, Ordering::SeqCst);
    }

    /// Kilit altında kapatıp anahtar deposunu siler; silinemezse gizli veri süreç boyunca
    /// bastırılır. Silme başarılıysa `true`.
    pub(crate) fn close_and_delete(&self) -> bool {
        let mut g = self.0.secrets.lock();
        self.0.closed.store(true, Ordering::SeqCst);
        let ok = g.delete();
        if !ok {
            g.suppressed = true;
        }
        drop(g);
        self.0.secrets.set_caps(&Map::new());
        ok
    }

    fn write_file(&self, disk: &Map<String, Value>) {
        let Ok(text) = serde_json::to_string(disk) else {
            return;
        };
        if let Some(dir) = self.0.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&self.0.path, text);
    }
}

impl CacheStorage for KeyringStorage {
    fn write(&self, data: &str) {
        let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(data) else {
            return;
        };
        let secrets = pick(&mut map, &SECRET_KEYS);
        // Yalnızca izin listesi diske gider; bilinmeyen kalan alanlar atılır.
        let mut disk = pick(&mut map, &DISK_KEYS);
        strip_retry_lock(&mut disk);
        let st = &self.0.secrets;
        let mut g = st.lock();
        if self.0.closed.load(Ordering::SeqCst) {
            return;
        }
        if !secrets.is_empty() {
            let code = match g.save(&secrets) {
                Ok(()) => {
                    st.set_caps(&secrets);
                    SAVE_OK
                }
                Err(e) => {
                    // Depo temizlendi (fail closed): yetenekler de düşer.
                    st.set_caps(&Map::new());
                    match e {
                        SaveError::TooLarge => SAVE_TOO_LARGE,
                        SaveError::Failed => SAVE_FAILED,
                    }
                }
            };
            st.last_save.store(code, Ordering::SeqCst);
        } else if g.had_secrets && !g.suppressed && !g.read_failed {
            // Sunucu belirteci iptal etti / rustypipe attı: kayıt ve yetenekler de gitsin.
            if g.delete() {
                st.set_caps(&Map::new());
            }
        }
        drop(g);
        self.write_file(&disk);
    }

    fn read(&self) -> Option<String> {
        let text = std::fs::read_to_string(&self.0.path).ok();
        let mut map = match text.as_deref().map(serde_json::from_str::<Value>) {
            Some(Ok(Value::Object(m))) => m,
            _ => Map::new(),
        };
        let had_file = text.is_some();
        let before = map.len();
        // Dosyadaki her şey (eski düz metin gizli alanlar dahil) izin listesine indirilir
        // ve dosya bu halde yeniden yazılır; göç yok, yalnız silme.
        let mut disk = pick(&mut map, &DISK_KEYS);
        let stripped = strip_retry_lock(&mut disk);
        if had_file && (before != disk.len() || stripped) {
            self.write_file(&disk);
        }
        let secrets = self.0.secrets.refresh();
        for (k, v) in secrets {
            disk.insert(k, v);
        }
        if disk.is_empty() {
            return None;
        }
        serde_json::to_string(&Value::Object(disk)).ok()
    }
}

// ---------------------------------------------------------------------------
// YtMusic: giriş / çerez / çıkış / kütüphane
// ---------------------------------------------------------------------------

/// Giriş akışı hataları: sunucu metni (belirteç içerebilir) asla iletilmez.
pub(crate) fn login_err(e: &RpError) -> ProviderError {
    match e {
        RpError::Auth(AuthError::DeviceCodeExpired) => {
            ProviderError::new(ErrorKind::Auth, "kodun süresi doldu; yeniden dene")
        }
        RpError::Auth(AuthError::NoLogin) => {
            ProviderError::new(ErrorKind::Auth, "oturum açılmamış")
        }
        RpError::Auth(_) => ProviderError::new(ErrorKind::Auth, "giriş doğrulanamadı"),
        RpError::Http(_) => ProviderError::new(ErrorKind::Network, "ağ hatası"),
        RpError::HttpStatus(429, _) => {
            ProviderError::new(ErrorKind::RateLimited, "çok fazla istek")
        }
        RpError::HttpStatus(401 | 403, _) => {
            ProviderError::new(ErrorKind::Auth, "giriş reddedildi")
        }
        RpError::HttpStatus(..) => ProviderError::new(ErrorKind::Network, "sunucu hatası"),
        _ => ProviderError::new(ErrorKind::Other, "giriş başarısız"),
    }
}

/// Kütüphane istekleri: hata türü korunur, ham metin atılır.
pub(crate) fn library_err(e: &RpError) -> ProviderError {
    let mut pe = crate::mapping::map_error(e);
    pe.message = match pe.kind {
        ErrorKind::Auth => "YouTube Music oturumu gerekli veya geçersiz".to_string(),
        ErrorKind::Network => "ağ hatası".to_string(),
        ErrorKind::RateLimited => "çok fazla istek".to_string(),
        _ => "kütüphane okunamadı".to_string(),
    };
    pe
}

pub(crate) fn no_library() -> ProviderError {
    ProviderError::new(
        ErrorKind::Auth,
        "kitaplığı okumak için YouTube hesabında oturum açılmalı",
    )
}

impl YtMusic {
    /// Etkin hesap yetenekleri. `library`, kütüphane çağrısı oturum hatası verdiyse
    /// (çerez süresi doldu) yeniden içe aktarılana kadar `false` döner.
    pub fn capabilities(&self) -> AccountCaps {
        let (playback, lib) = self.secrets.caps();
        AccountCaps {
            authenticated_playback: playback,
            library: lib && !self.session_expired.load(Ordering::SeqCst),
        }
    }

    /// Yeteneklerden herhangi biri etkinse `true` (eski API; arayüz ayrıntı için
    /// [`YtMusic::capabilities`] kullanmalı).
    pub fn is_logged_in(&self) -> bool {
        let c = self.capabilities();
        c.authenticated_playback || c.library
    }

    /// Aygıt kodu akışını başlatır. Dönen bağlantı
    /// doğrulanmıştır; arayüz tarayıcıda açıp `user_code`'u gösterir, ardından
    /// [`YtMusic::finish_login`] çağrılır. Zaten OAuth oturumu varsa hata verir.
    pub async fn begin_login(&self) -> ProviderResult<DeviceCode> {
        let _auth = self.auth_lock.lock().await;
        if self.capabilities().authenticated_playback {
            return Err(ProviderError::new(
                ErrorKind::Auth,
                "zaten giriş yapılmış; önce çıkış yap",
            ));
        }
        let rp = self.rp_handle();
        let code = with_timeout(
            CODE_TIMEOUT,
            self.guard(async { rp.user_auth_get_code().await.map_err(|e| login_err(&e)) }),
        )
        .await?;
        let verification_url = validate_verification_url(&code.verification_url)?;
        let out = DeviceCode {
            user_code: code.user_code.clone(),
            verification_url,
            expires_in_s: code.expires_in,
        };
        *self
            .login_deadline
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(crate::guard::login_deadline(
            std::time::Instant::now(),
            code.expires_in,
        ));
        *self.pending_login.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(code));
        Ok(out)
    }

    /// Kullanıcı kodu onaylayana veya kodun süresi dolana kadar bekler; belirteç anahtar
    /// deposuna yazılır ve yazımın bu girişe ait olduğu doğrulanır; değilse geri alınır.
    pub async fn finish_login(&self) -> ProviderResult<()> {
        self.finish_login_cancellable(std::future::pending()).await
    }

    /// Aygıt kodu yoklamasını kullanıcı vazgeçtiğinde durdurur.
    pub async fn finish_login_cancellable(
        &self,
        cancel: impl std::future::Future<Output = ()>,
    ) -> ProviderResult<()> {
        let code = self
            .pending_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| ProviderError::new(ErrorKind::Auth, "önce giriş başlatılmalı"))?;
        let rp = self.rp_handle();
        let gen_at_start = self.auth_gen.load(Ordering::SeqCst);
        self.secrets.reset_last_save();
        let wait = Duration::from_secs(u64::from(code.expires_in) + 5);
        let poll = with_timeout(
            wait,
            self.guard(async {
                rp.user_auth_wait_for_login(&code)
                    .await
                    .map_err(|e| login_err(&e))
            }),
        );
        let res = tokio::select! {
            biased;
            _ = cancel => None,
            res = poll => Some(res),
        };
        // Bekleme boyunca yenilemeyi `pending_login` engeller (kullanıcı dakikalarca
        // onaylayabilir; kilit bu sürede tutulmaz). Sonrası kilit altında.
        let _auth = self.auth_lock.lock().await;
        if self.auth_gen.load(Ordering::SeqCst) != gen_at_start {
            // Beklerken çıkış yapıldı: bu giriş oturumu geri getirmez (eski deposu kapalı).
            return Err(ProviderError::new(ErrorKind::Auth, "giriş iptal edildi"));
        }
        let Some(res) = res else {
            self.pending_login
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            // RustyPipe belirteci belleğe yazdıktan sonra depoyu bekliyor olabilir.
            // O durumda kalıcı veriden yeni bir istemci kurarak yarım oturumu bırak.
            if crate::guard::auth_caps(&rp).0 {
                self.replace_rustypipe()
                    .map_err(|_| ProviderError::new(ErrorKind::Internal, "giriş durdurulamadı"))?;
            }
            return Err(ProviderError::new(ErrorKind::Auth, "giriş iptal edildi"));
        };
        if let Err(e) = res {
            // Ağ hatası ve yakalanan iç hata (panik) geçicidir: kod korunur, tekrar denenebilir.
            if !matches!(e.kind, ErrorKind::Network | ErrorKind::Internal) {
                // Süre doldu / reddedildi: kod bir daha kullanılamaz.
                self.pending_login
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
            }
            return Err(e);
        }
        self.pending_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        // Yalnızca bu girişin yazımı başarılıysa ve depoda OAuth belirteci varsa geçerli.
        let stored =
            self.secrets.last_save() == SAVE_OK && self.secrets.refresh().contains_key(OAUTH_KEY);
        if !stored {
            let _ = tokio::time::timeout(
                REVOKE_TIMEOUT,
                self.guard(async { rp.user_auth_logout().await.map_err(|e| login_err(&e)) }),
            )
            .await;
            // Bellekteki belirteç ve olası gecikmiş yazmalar atılır; çerez korunur.
            self.storage
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .close();
            let _ = self.replace_rustypipe();
            self.secrets.refresh();
            return Err(ProviderError::new(
                ErrorKind::Other,
                "oturum güvenli depoya kaydedilemedi",
            ));
        }
        Ok(())
    }

    /// Kütüphane için çerez içe aktarır: Netscape `cookies.txt` ya da ham `Cookie`
    /// başlığı. Yalnızca youtube.com'un gereken çerezleri saklanır (gerisi
    /// atılır) ve yalnızca işletim sistemi anahtar deposuna yazılır. `gate` üzerinden yazma
    /// başlamadan vazgeçilirse hiçbir şey saklanmaz; var olan oturumlar olduğu gibi kalır.
    pub async fn import_cookie(&self, text: &str, gate: &CommitGate) -> ProviderResult<()> {
        let header = filter_cookies(text)?;
        self.store_cookie(gate, self.validate_cookie(header)).await
    }

    /// Çerezi, hiçbir şey saklamayan geçici bir istemciyle doğrular; dönen değer rustypipe'ın
    /// oturum başlıklarını da eklediği `auth_cookie` kaydıdır.
    async fn validate_cookie(&self, header: String) -> ProviderResult<Value> {
        let capture = Capture::default();
        let rp = rustypipe::client::RustyPipe::builder()
            .storage(Box::new(capture.clone()))
            .country(self.country())
            .lang(self.language())
            .no_botguard()
            .no_reporter()
            .build()
            .map_err(|_| ProviderError::new(ErrorKind::Internal, "giriş doğrulanamadı"))?;
        with_timeout(
            COOKIE_TIMEOUT,
            self.guard(async {
                rp.user_auth_set_cookie(header)
                    .await
                    .map_err(|e| login_err(&e))
            }),
        )
        .await?;
        let cookie = capture.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        cookie.ok_or_else(|| cookie_save_err(&SaveError::Failed))
    }

    async fn store_cookie(
        &self,
        gate: &CommitGate,
        validate: impl std::future::Future<Output = ProviderResult<Value>>,
    ) -> ProviderResult<()> {
        // Doğrulama ayrı bir istemcide çalışır. İptal, ağ yanıtını beklemeden onu düşürür.
        let generation = self.auth_gen.load(Ordering::SeqCst);
        let cookie = tokio::select! {
            biased;
            _ = gate.1.notified() => return Err(login_cancelled()),
            result = validate => result?,
        };
        let _auth = tokio::select! {
            biased;
            _ = gate.1.notified() => return Err(login_cancelled()),
            lock = self.auth_lock.lock() => lock,
        };
        if generation != self.auth_gen.load(Ordering::SeqCst) {
            return Err(login_cancelled());
        }
        self.persist_cookie(cookie, gate)?;
        self.session_expired.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// Doğrulanmış çerezi güvenli depoya yazar ve istemciyi oradan yeniden kurar (`auth_lock`
    /// tutulurken). İptal denetimi ile yazma arasında boşluk yoktur: `gate.commit` tek adımdır.
    fn persist_cookie(&self, cookie: Value, gate: &CommitGate) -> ProviderResult<()> {
        let old = self
            .storage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        {
            let mut core = self.secrets.lock();
            let previous = core.load();
            // Okunamayan depoya yazmak var olan oturumu ezebilir.
            if core.read_failed {
                return Err(cookie_save_err(&SaveError::Failed));
            }
            if !gate.commit() {
                return Err(login_cancelled());
            }
            let mut next = previous.clone();
            next.insert(COOKIE_KEY.to_string(), cookie);
            if let Err(e) = core.save(&next) {
                // Başarısız yazma her şeyi siler: önceki oturum geri yazılır.
                if !previous.is_empty() {
                    let _ = core.save(&previous);
                }
                drop(core);
                self.secrets.refresh();
                return Err(cookie_save_err(&e));
            }
            // Eski istemci bu çerezi bilmiyor; aynı kilit altında kapatılır ki üstüne yazmasın.
            old.0.closed.store(true, Ordering::SeqCst);
        }
        self.replace_rustypipe()
            .map_err(|_| ProviderError::new(ErrorKind::Internal, "giriş tamamlanamadı"))
    }

    /// Oturumu kapatır: OAuth belirteci VE çerez anahtar deposundan silinir, bellekteki
    /// rustypipe örneği belirteçsiz yenisiyle değiştirilir, ziyaretçi verisi ve düğüm
    /// hafızası temizlenir, belirteç sunucuda en iyi çabayla iptal edilir. Anahtar
    /// deposu silinemezse `Err` döner ve gizli veri süreç boyunca bastırılır. Uygulama
    /// ayrıca `Store::cache_clear()` çağırmalıdır.
    pub async fn logout(&self) -> ProviderResult<()> {
        let _auth = self.auth_lock.lock().await;
        self.auth_gen.fetch_add(1, Ordering::SeqCst);
        self.pending_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let old = self.rp_handle();
        // Sunucuda iptal en iyi çabayla; başarısızlık yerel çıkışı engellemez.
        let _ = tokio::time::timeout(
            REVOKE_TIMEOUT,
            self.guard(async { old.user_auth_logout().await.map_err(|e| login_err(&e)) }),
        )
        .await;
        let deleted = self
            .storage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .close_and_delete();
        let _ = self.replace_rustypipe();
        self.session_expired.store(false, Ordering::SeqCst);
        self.clear_session_state();
        if deleted {
            Ok(())
        } else {
            Err(ProviderError::new(
                ErrorKind::Other,
                "çıkış tamamlanamadı: anahtar deposu girdisi silinemedi",
            ))
        }
    }

    pub(crate) fn mark_library_err(&self, e: &ProviderError) {
        if e.kind == ErrorKind::Auth {
            self.session_expired.store(true, Ordering::SeqCst);
        }
    }

    /// Beğenilen şarkılar. TV oturumunda şarkı listesi yoksa beğenilen videolar döner.
    pub async fn liked_tracks(&self) -> ProviderResult<Playlist> {
        let caps = self.capabilities();
        if !caps.library {
            return if caps.authenticated_playback {
                self.tv_account_playlist("LM", LIBRARY_LIMIT, |_| {})
                    .await
                    .map(|result| result.playlist)
            } else {
                Err(no_library())
            };
        }
        let q = self.query().authenticated();
        let r = with_timeout(
            LIBRARY_TIMEOUT,
            self.guard(async {
                let mut p = q.music_liked_tracks().await.map_err(|e| library_err(&e))?;
                let _ = p.tracks.extend_limit(&q, LIBRARY_LIMIT).await;
                Ok(map_music_playlist(&p, &p.tracks.items))
            }),
        )
        .await;
        if let Err(e) = &r {
            self.mark_library_err(e);
        }
        r
    }

    /// Kütüphanedeki kayıtlı çalma listeleri (salt okunur).
    pub async fn library_playlists(&self) -> ProviderResult<Vec<PlaylistSummary>> {
        let caps = self.capabilities();
        if !caps.library {
            return if caps.authenticated_playback {
                self.tv_library_playlists().await
            } else {
                Err(no_library())
            };
        }
        let q = self.query().authenticated();
        let r = with_timeout(
            LIBRARY_TIMEOUT,
            self.guard(async {
                let mut p = q
                    .music_saved_playlists()
                    .await
                    .map_err(|e| library_err(&e))?;
                let _ = p.extend_limit(&q, LIBRARY_LIMIT).await;
                Ok(p.items.iter().map(map_playlist_item).collect())
            }),
        )
        .await;
        if let Err(e) = &r {
            self.mark_library_err(e);
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock() {
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
    }

    fn entry() -> keyring::Entry {
        mock();
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap()
    }

    fn big_secrets(n: usize) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert(COOKIE_KEY.into(), Value::String("x".repeat(n)));
        m
    }

    #[test]
    fn chunked_roundtrip_and_cleanup() {
        let st = SecretStore::new(entry());
        let big = big_secrets(5000);
        st.lock().save(&big).unwrap();
        assert!(
            st.lock().extras.len() >= 2,
            "5000 bayt birden çok parçaya bölünmeli"
        );
        assert_eq!(st.refresh(), big);
        // Küçülünce eski ek parçalar silinir.
        let small = big_secrets(50);
        st.lock().save(&small).unwrap();
        assert!(matches!(
            st.lock().extras[0].get_secret(),
            Err(keyring::Error::NoEntry)
        ));
        assert_eq!(st.refresh(), small);
        // Silme hepsini kaldırır.
        assert!(st.lock().delete());
        assert!(st.refresh().is_empty());
        let g = st.lock();
        assert!(
            g.extras
                .iter()
                .all(|e| matches!(e.get_secret(), Err(keyring::Error::NoEntry)))
        );
    }

    #[test]
    fn too_large_is_a_clear_error() {
        let st = SecretStore::new(entry());
        let r = st.lock().save(&big_secrets(CHUNK_BYTES * MAX_CHUNKS + 10));
        assert!(matches!(r, Err(SaveError::TooLarge)));
    }

    #[tokio::test]
    async fn logout_deletes_keyring_entry() {
        mock();
        let dir = tempfile::tempdir().unwrap();
        let e = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
        e.set_password(r#"{"oauth_token":{"access_token":"a","refresh_token":"r"}}"#)
            .unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), e).unwrap();
        assert!(yt.capabilities().authenticated_playback);
        yt.logout().await.unwrap();
        assert!(!yt.secrets.has_session());
        assert_eq!(yt.capabilities(), AccountCaps::default());
    }

    #[tokio::test]
    async fn failed_delete_logout_errors_and_suppresses_secrets() {
        mock();
        let dir = tempfile::tempdir().unwrap();
        let e = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
        e.set_password(r#"{"oauth_token":{"access_token":"a","refresh_token":"r"}}"#)
            .unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), e).unwrap();
        // Silme hatası simülasyonu: ek parça girdisine sahte hata yükle.
        {
            let mut g = yt.secrets.lock();
            let extra = g.extra(1).unwrap();
            extra
                .get_credential()
                .downcast_ref::<keyring::mock::MockCredential>()
                .unwrap()
                .set_error(keyring::Error::NoStorageAccess("kilitli".into()));
        }
        let r = yt.logout().await;
        assert!(r.is_err());
        // Belirteç bellekte/oturumda geri yüklenmez.
        assert_eq!(yt.capabilities(), AccountCaps::default());
        assert!(yt.secrets.refresh().is_empty());
        // `suppressed` gerçekten uygulanır: anahtar deposuna geçerli oturum geri konsa
        // bile yüklenmez ve yazma reddedilir.
        yt.secrets
            .lock()
            .base
            .set_password(r#"{"oauth_token":{"access_token":"a","refresh_token":"r"}}"#)
            .unwrap();
        assert!(yt.secrets.refresh().is_empty());
        assert!(matches!(
            yt.secrets.lock().save(&big_secrets(10)),
            Err(SaveError::Failed)
        ));
    }

    /// TV oturumu + eski web çerezi (uydurma değerler).
    const BOTH: &str = r#"{"oauth_token":{"access_token":"a","refresh_token":"r","expires_at":"2030-01-01T00:00:00Z"},"auth_cookie":{"cookie":"SAPISID=eski","session_index":"0"}}"#;

    fn yt_with(secrets: &str) -> (tempfile::TempDir, std::sync::Arc<YtMusic>) {
        mock();
        let dir = tempfile::tempdir().unwrap();
        let e = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
        e.set_password(secrets).unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), e).unwrap();
        (dir, yt)
    }

    fn validated(value: &str) -> Value {
        serde_json::json!({ "cookie": format!("SAPISID={value}"), "session_index": "0" })
    }

    fn stored_cookie(yt: &YtMusic) -> String {
        yt.secrets.refresh()[COOKIE_KEY]["cookie"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn cancelling_a_stalled_validation_releases_the_request_immediately() {
        let (_dir, yt) = yt_with(BOTH);
        let gate = CommitGate::default();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            yt.store_cookie(&gate, async {
                assert!(yt.auth_lock.try_lock().is_ok());
                assert!(gate.cancel());
                std::future::pending().await
            }),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap_err(), login_cancelled());
        assert_eq!(stored_cookie(&yt), "SAPISID=eski");
    }

    #[tokio::test]
    async fn a_cancel_during_cookie_validation_persists_nothing() {
        for secrets in [TOKEN, BOTH] {
            let (_dir, yt) = yt_with(secrets);
            let before = yt.secrets.lock().base.get_secret().unwrap();
            let caps = yt.capabilities();
            let gate = CommitGate::default();
            let result = yt
                .store_cookie(&gate, async {
                    assert!(gate.cancel(), "doğrulama sürerken iptal kazanır");
                    Ok(validated("yeni"))
                })
                .await;
            assert!(result.is_err());
            assert_eq!(yt.secrets.lock().base.get_secret().unwrap(), before);
            assert_eq!(yt.capabilities(), caps);
        }
    }

    #[tokio::test]
    async fn a_validated_cookie_is_persisted_and_a_later_cancel_loses() {
        let (_dir, yt) = yt_with(TOKEN);
        let old = yt.storage.lock().unwrap().clone();
        let gate = CommitGate::default();
        yt.store_cookie(&gate, async { Ok(validated("yeni")) })
            .await
            .unwrap();
        assert!(!gate.cancel());
        assert!(!gate.is_cancelled());
        assert_eq!(stored_cookie(&yt), "SAPISID=yeni");
        let caps = yt.capabilities();
        assert!(caps.library && caps.authenticated_playback);
        assert!(
            yt.query()
                .auth_enabled(rustypipe::client::ClientType::Desktop)
        );
        // Eski istemcinin gecikmiş yazımı yeni çerezi ezemez.
        old.write(TOKEN);
        assert_eq!(stored_cookie(&yt), "SAPISID=yeni");
    }

    #[tokio::test]
    async fn a_failed_cookie_write_keeps_the_previous_sessions() {
        let (_dir, yt) = yt_with(BOTH);
        yt.secrets
            .lock()
            .extra(1)
            .unwrap()
            .get_credential()
            .downcast_ref::<keyring::mock::MockCredential>()
            .unwrap()
            .set_error(keyring::Error::NoStorageAccess("hata".into()));
        let result = yt
            .store_cookie(&CommitGate::default(), async {
                Ok(validated(&"x".repeat(5000)))
            })
            .await;
        assert!(result.is_err());
        assert_eq!(stored_cookie(&yt), "SAPISID=eski");
        let caps = yt.capabilities();
        assert!(caps.library && caps.authenticated_playback);
    }

    #[test]
    fn failed_chunk_write_cleans_up_everything() {
        let st = SecretStore::new(entry());
        // Eski oturum + ikinci ek parçaya yazma hatası (3 parçalık yeni gizli veri).
        st.lock().save(&big_secrets(4500)).unwrap();
        {
            let mut g = st.lock();
            g.extra(2)
                .unwrap()
                .get_credential()
                .downcast_ref::<keyring::mock::MockCredential>()
                .unwrap()
                .set_error(keyring::Error::NoStorageAccess("hata".into()));
        }
        let r = st.lock().save(&big_secrets(6000));
        assert!(matches!(r, Err(SaveError::Failed)));
        // Orphan parça yok, ana girdi yok; oturum kapalı (fail closed).
        let mut g = st.lock();
        assert!(matches!(g.base.get_secret(), Err(keyring::Error::NoEntry)));
        for e in &g.extras {
            assert!(matches!(e.get_secret(), Err(keyring::Error::NoEntry)));
        }
        assert!(g.load().is_empty());
    }

    #[test]
    fn stale_utf16_entry_from_old_format_is_deleted_on_load() {
        let e = entry();
        let json = r#"{"oauth_token":{"access_token":"a","refresh_token":"r"}}"#;
        let utf16: Vec<u8> = json.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        e.set_secret(&utf16).unwrap();
        let st = SecretStore::new(e);
        assert!(st.refresh().is_empty());
        assert!(matches!(
            st.lock().base.get_secret(),
            Err(keyring::Error::NoEntry)
        ));
    }

    const TOKEN: &str = r#"{"oauth_token":{"access_token":"a","refresh_token":"r","expires_at":"2030-01-01T00:00:00Z"}}"#;

    fn fail_next_base_read(yt: &YtMusic) {
        yt.secrets
            .lock()
            .base
            .get_credential()
            .downcast_ref::<keyring::mock::MockCredential>()
            .unwrap()
            .set_error(keyring::Error::PlatformFailure("geçici".into()));
    }

    #[test]
    fn transient_keyring_read_error_keeps_session_and_never_deletes() {
        mock();
        let dir = tempfile::tempdir().unwrap();
        let e = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
        e.set_password(TOKEN).unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), e).unwrap();
        assert!(yt.capabilities().authenticated_playback);
        // Geçici okuma hatası: bilinen oturum döner, yetenekler düşmez.
        fail_next_base_read(&yt);
        assert!(yt.secrets.refresh().contains_key(OAUTH_KEY));
        assert!(yt.capabilities().authenticated_playback);
        // O sırada gizli alansız bir önbellek yazımı girdiyi silmez.
        fail_next_base_read(&yt);
        let storage = yt.storage.lock().unwrap().clone();
        let _ = storage.read();
        storage.write(r#"{"clients":{}}"#);
        assert!(yt.secrets.lock().base.get_secret().is_ok());
    }

    #[test]
    fn rebuild_during_keyring_read_error_stays_authenticated() {
        mock();
        let dir = tempfile::tempdir().unwrap();
        let e = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
        e.set_password(TOKEN).unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), e).unwrap();
        let tv = rustypipe::client::ClientType::Tv;
        assert!(yt.query().auth_enabled(tv));
        fail_next_base_read(&yt);
        yt.on_panic(std::time::Instant::now());
        assert_eq!(yt.client_rebuilds(), 1);
        assert!(yt.query().auth_enabled(tv));
        assert!(yt.secrets.lock().base.get_secret().is_ok());
    }

    #[test]
    fn rebuild_that_would_drop_the_session_is_aborted() {
        mock();
        let dir = tempfile::tempdir().unwrap();
        let e = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
        e.set_password(TOKEN).unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), e).unwrap();
        let tv = rustypipe::client::ClientType::Tv;
        // Yeni örnek oturumsuz kurulacak (girdi dışarıdan silindi): yenileme iptal.
        yt.secrets.lock().base.delete_credential().unwrap();
        yt.on_panic(std::time::Instant::now());
        assert_eq!(yt.client_rebuilds(), 0);
        assert!(yt.query().auth_enabled(tv));
        // İptal edilen kurulum paylaşılan yetenekleri düşürmez.
        assert!(yt.capabilities().authenticated_playback);
    }
}
