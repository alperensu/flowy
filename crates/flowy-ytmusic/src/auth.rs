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
use std::pin::Pin;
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
use crate::client::{Life, Session};
use crate::mapping::{map_music_playlist, map_playlist_item};

/// Anahtar deposu servis adı.
/// Deneme derlemesi (`FLOWY_DENEME` ile derlenir) kurulu Flowy'nin oturumlarına dokunmaz.
pub const KEYRING_SERVICE: &str = if option_env!("FLOWY_DENEME").is_some() {
    "Flowy Deneme"
} else {
    "Flowy"
};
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
// FS1: #1..#15 (0.5.10), FS2: #16..#30. Ana girdi hangi kümenin etkin olduğunu belirtir.
const MANIFESTS: [&str; 2] = ["FS1:", "FS2:"];
const EXTRA_COUNT: usize = MAX_CHUNKS - 1;
pub const SESSION_LOST: &str = "önceki oturum geri yüklenemedi";
pub const SESSION_UNCONFIRMED: &str = "oturumun silindiği doğrulanamadı";
pub const ACCOUNT_MISMATCH: &str = "giriş hesapları farklı";
/// Yerel oturum kapandı; güvenli depoda kullanılamayan bir parça kaldı.
pub const SESSION_RESIDUE: &str = "çıkış tamamlandı: anahtar deposunda bir kalıntı silinemedi";
/// Yerel oturum kapandı; Google tarafındaki erişim kaldırılamadı.
pub const REVOKE_FAILED: &str = "çıkış tamamlandı: sunucudaki erişim kaldırılamadı";
/// Başka bir hatanın iletisine eklenir: sunucudaki erişim de kaldırılamadı.
const UNREVOKED: &str = " (+sunucu erişimi)";

/// İletiyi asıl hata ve "sunucudaki erişim de kaldırılamadı" bilgisine ayırır.
pub fn split_unrevoked(message: &str) -> (&str, bool) {
    message
        .strip_suffix(UNREVOKED)
        .map_or((message, false), |base| (base, true))
}

fn unrevoked(mut error: ProviderError) -> ProviderError {
    error.message.push_str(UNREVOKED);
    error
}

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
    /// Güvenli depoda silinemeyen bir şey kaldı: oturum görünmese de çıkış yeniden denenebilir.
    pub sign_out_pending: bool,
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
    SessionLost,
}

pub(crate) struct Core {
    base: keyring::Entry,
    #[cfg(test)]
    fail_base_writes: bool,
    #[cfg(test)]
    fail_base_deletes: bool,
    #[cfg(test)]
    fail_invalidation: bool,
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
    /// Bir girdi ne silinebildi ne ezilebildi; başarılı bir `delete` sıfırlar.
    leftover: Arc<AtomicBool>,
    // Yalnız doğrulanmış bir okumadan sonra temizlenebilecek parçalar.
    orphans: Option<std::ops::RangeInclusive<usize>>,
}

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

    /// Parçaları birleştirir. Bozuk manifest veya eksik parça, ana girdinin yokluğu değildir.
    fn read_raw(&mut self, base: Vec<u8>) -> Result<Option<(Vec<u8>, usize)>, ()> {
        let Some((slot, rest)) = MANIFESTS.iter().enumerate().find_map(|(slot, prefix)| {
            base.strip_prefix(prefix.as_bytes())
                .map(|rest| (slot, rest))
        }) else {
            return Ok(Some((base, 0))); // manifestsiz düz JSON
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
            let Some(e) = self.extra(slot * EXTRA_COUNT + i) else {
                return Err(());
            };
            match secret_or(e.get_secret())? {
                Some(c) => data.extend(c),
                None => return Ok(None),
            }
        }
        Ok(Some((data, slot)))
    }

    /// Ana girdi var, manifestsiz ve JSON olarak da ayrıştırılamıyor mu?
    fn is_unmanifested_junk(&self) -> bool {
        match self.base.get_secret() {
            Ok(b) => {
                !MANIFESTS
                    .iter()
                    .any(|prefix| b.starts_with(prefix.as_bytes()))
                    && !matches!(serde_json::from_slice::<Value>(&b), Ok(Value::Object(_)))
            }
            Err(_) => false,
        }
    }

    fn load(&mut self) -> Map<String, Value> {
        if self.suppressed {
            return Map::new();
        }
        self.orphans = None;
        let record = match secret_or(self.base.get_secret()) {
            Ok(None) => {
                self.orphans = Some(1..=2 * EXTRA_COUNT);
                Ok(None)
            }
            Ok(Some(base)) => self.read_raw(base),
            Err(()) => Err(()),
        };
        let (raw, slot) = match record {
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
            Ok(Some(record)) => {
                self.read_failed = false;
                record
            }
        };
        let mut out = Map::new();
        if let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&raw) {
            let offset = (1 - slot) * EXTRA_COUNT;
            self.orphans = Some(offset + 1..=offset + EXTRA_COUNT);
            for k in SECRET_KEYS {
                if let Some(v) = m.get(k)
                    && !v.is_null()
                {
                    out.insert(k.to_string(), v.clone());
                }
            }
            if out.is_empty() {
                // Silinemediği için ezilen kayıt etkin kümeyi söylemez: hiçbir parça etkin değil.
                self.orphans = Some(1..=2 * EXTRA_COUNT);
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

    fn write_base(&self, data: &[u8]) -> keyring::Result<()> {
        crash_point();
        #[cfg(test)]
        if self.fail_base_writes {
            self.base.delete_credential().ok();
            return Err(keyring::Error::NoStorageAccess("hata".into()));
        }
        self.base.set_secret(data)
    }

    fn save(&mut self, secrets: &Map<String, Value>) -> Result<(), SaveError> {
        self.orphans = None;
        if self.suppressed {
            return Err(SaveError::Failed);
        }
        let payload = serde_json::to_vec(secrets).map_err(|_| SaveError::Failed)?;
        let chunks: Vec<&[u8]> = payload.chunks(CHUNK_BYTES).collect();
        let n = chunks.len().max(1);
        if n > MAX_CHUNKS {
            return Err(SaveError::TooLarge);
        }
        let previous = secret_or(self.base.get_secret()).map_err(|_| SaveError::Failed)?;
        let slot = usize::from(
            previous
                .as_ref()
                .is_some_and(|b| b.starts_with(MANIFESTS[0].as_bytes())),
        );
        let offset = slot * EXTRA_COUNT;
        let mut base = format!("{}{n}\n", MANIFESTS[slot]).into_bytes();
        base.extend_from_slice(chunks[0]);
        // Önce etkin olmayan kümeyi doldur. Ana girdi yazılana kadar eski kayıt okunabilir.
        for (i, c) in chunks.iter().enumerate().skip(1) {
            crash_point();
            if self
                .extra(offset + i)
                .is_none_or(|e| e.set_secret(c).is_err())
            {
                self.clear_extras(offset, 1..=i);
                return Err(SaveError::Failed);
            }
        }
        if self.write_base(&base).is_err() {
            self.clear_extras(offset, 1..n);
            // Bazı depolar başarısız ana yazımda eski girdiyi de düşürebilir.
            if let Some(previous) = previous
                && matches!(secret_or(self.base.get_secret()), Ok(None))
                && self.write_base(&previous).is_err()
            {
                self.delete();
                return Err(SaveError::SessionLost);
            }
            return Err(SaveError::Failed);
        }
        self.clear_extras((1 - slot) * EXTRA_COUNT, 1..MAX_CHUNKS);
        self.clear_extras(offset, n..MAX_CHUNKS);
        self.had_secrets = true;
        self.cache = secrets.clone();
        Ok(())
    }

    fn clear_extras(&mut self, offset: usize, indices: impl Iterator<Item = usize>) {
        let write = self.overwrite_works();
        for i in indices {
            // Kalan parçayı çıkış yeniden siler ve temizleyemezse bildirir.
            if self.extra(offset + i).is_some_and(|e| !wipe(e, write)) {
                self.leftover.store(true, Ordering::SeqCst);
            }
        }
    }

    fn delete_base(&self) -> bool {
        crash_point();
        #[cfg(test)]
        if self.fail_base_deletes {
            return false;
        }
        no_entry_ok(self.base.delete_credential())
    }

    /// Tüm parçaları ve ana girdiyi siler; zaten yoksa başarılı. Silme reddedilen girdinin
    /// üzerine yazılıp geri okunur: doğrulanırsa o girdi de temizlenmiş sayılır.
    fn delete(&mut self) -> bool {
        self.orphans = None;
        let write = self.overwrite_works();
        let base = self.delete_base() || overwrite(&self.base, write);
        // Ana girdi temizlenemediyse bu süreçte gizli veri yüklenmez.
        self.suppressed = !base;
        let mut ok = base;
        for i in 1..=2 * EXTRA_COUNT {
            match self.extra(i) {
                Some(e) => ok &= wipe(e, write),
                None => ok = false,
            }
        }
        self.had_secrets = false;
        self.cache.clear();
        self.leftover.store(!ok, Ordering::SeqCst);
        ok
    }

    /// Testte yazım "etkisiz kalmış" sayılabilir: karar geri okumaya kalır.
    fn overwrite_works(&self) -> bool {
        #[cfg(test)]
        return !self.fail_invalidation;
        #[cfg(not(test))]
        true
    }
}

/// Testte süreç, anahtar deposundaki bir değişiklikten hemen önce ölebilir.
#[inline]
fn crash_point() {
    #[cfg(test)]
    tests::crash_point();
}

fn wipe(entry: &keyring::Entry, write: bool) -> bool {
    crash_point();
    no_entry_ok(entry.delete_credential()) || overwrite(entry, write)
}

/// Silme reddedilirse sırrı boş JSON ile ez. Boş JSON yeniden açılışta oturum olarak
/// yüklenmez. Yalnız yazım sonucuna güvenme.
fn overwrite(entry: &keyring::Entry, write: bool) -> bool {
    if write {
        crash_point();
        let _ = entry.set_secret(b"{}");
    }
    match secret_or(entry.get_secret()) {
        Ok(None) => true,
        Ok(Some(bytes)) => bytes == b"{}",
        Err(()) => false,
    }
}

pub(crate) struct SecretStore {
    core: Arc<Mutex<Core>>,
    system: bool,
    leftover: Arc<AtomicBool>,
}

impl SecretStore {
    pub(crate) fn new(entry: keyring::Entry) -> Self {
        let leftover = Arc::<AtomicBool>::default();
        Self {
            core: Arc::new(Mutex::new(Core {
                base: entry,
                #[cfg(test)]
                fail_base_writes: false,
                #[cfg(test)]
                fail_base_deletes: false,
                #[cfg(test)]
                fail_invalidation: false,
                extras: Vec::new(),
                suppressed: false,
                had_secrets: false,
                cache: Map::new(),
                read_failed: false,
                leftover: leftover.clone(),
                orphans: None,
            })),
            system: false,
            leftover,
        }
    }

    /// Varsayılan (işletim sistemi) girdisi; servis "Flowy", hesap "ytmusic".
    pub(crate) fn system() -> ProviderResult<Self> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
            .map(|entry| Self {
                system: true,
                ..Self::new(entry)
            })
            .map_err(|_| keyring_err())
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Anahtar deposunu okur; ilk doğrulanmış okumada artık parçaları temizletir.
    pub(crate) fn refresh(&self) -> Map<String, Value> {
        static SWEPT: AtomicBool = AtomicBool::new(false);
        let mut core = self.lock();
        let m = core.load();
        if self.system
            && let Some(indices) = core.orphans.clone()
            && !SWEPT.swap(true, Ordering::SeqCst)
        {
            // Başlangıçta ve arayüzde anahtar deposunun toplu silmesini bekleme.
            let shared = self.core.clone();
            let _ = std::thread::Builder::new().spawn(move || Self::sweep(&shared, indices));
        }
        m
    }

    /// Oturum kaydının bir alanı. Okunamayan depo "kayıt yok" sayılmaz.
    fn stored(&self, key: &str) -> ProviderResult<Option<Value>> {
        let mut core = self.lock();
        let mut record = core.load();
        if core.read_failed {
            return Err(keyring_err());
        }
        Ok(record.remove(key))
    }

    fn sweep(shared: &Mutex<Core>, indices: std::ops::RangeInclusive<usize>) {
        for i in indices {
            let mut core = shared.lock().unwrap_or_else(|e| e.into_inner());
            // Arada yazım veya başka bir okuma olduysa etkin parçaya dokunma.
            if !core
                .orphans
                .as_ref()
                .is_some_and(|range| range.contains(&i))
            {
                break;
            }
            core.clear_extras(0, std::iter::once(i));
        }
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

/// Geçici istemcinin deposu: hiçbir yere yazmaz, yalnız istenen oturum kaydını bellekte
/// tutar.
#[derive(Clone)]
struct Capture {
    key: &'static str,
    value: Arc<Mutex<Option<Value>>>,
}

impl Capture {
    fn new(key: &'static str) -> Self {
        Self {
            key,
            value: Default::default(),
        }
    }

    fn get(&self) -> Option<Value> {
        self.value.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl CacheStorage for Capture {
    fn write(&self, data: &str) {
        if let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(data)
            && let Some(value) = map.remove(self.key).filter(|v| !v.is_null())
        {
            *self.value.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
        }
    }

    fn read(&self) -> Option<String> {
        None
    }
}

fn account_id(id: &str) -> Option<&str> {
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

/// TV yanıtındaki `kanal||kullanıcı` çifti. `x||` biçimi kullanıcı da marka kanalı da
/// olabilir; kesin sayılmaz.
fn tv_ids(response: &Value) -> Option<[&str; 2]> {
    let context = response.pointer("/responseContext/mainAppWebResponseContext")?;
    if context["loggedOut"].as_bool() != Some(false) {
        return None;
    }
    let sync = context
        .get("datasyncId")
        .or_else(|| context.get("dataSyncId"))?
        .as_str()?;
    let (channel, user) = sync.split_once("||")?;
    Some([account_id(channel)?, account_id(user)?])
}

/// Meşru girişi reddetmek uyuşmazlığı kaçırmaktan kötüdür: yalnız iki tarafta da kesin
/// kullanıcı kimliği varken ve çerezin hiçbir kimliği eşleşmezken reddet.
fn check_account(cookie: &Value, tv: Option<[&str; 2]>) -> ProviderResult<()> {
    let id = |key: &str| cookie[key].as_str().and_then(account_id);
    if let (Some(user), Some(tv)) = (id("user_syncid"), tv)
        && ![Some(user), id("channel_syncid")]
            .into_iter()
            .flatten()
            .any(|web| tv.contains(&web))
    {
        return Err(ProviderError::new(ErrorKind::Auth, ACCOUNT_MISMATCH));
    }
    Ok(())
}

fn session_unconfirmed() -> ProviderError {
    ProviderError::new(ErrorKind::Other, SESSION_UNCONFIRMED)
}

fn login_incomplete() -> ProviderError {
    ProviderError::new(ErrorKind::Internal, "giriş tamamlanamadı")
}

fn login_cancelled() -> ProviderError {
    ProviderError::new(ErrorKind::Auth, "giriş iptal edildi")
}

fn save_err(e: &SaveError) -> ProviderError {
    ProviderError::new(
        ErrorKind::Other,
        match e {
            SaveError::TooLarge => "oturum anahtar deposuna sığmadı",
            SaveError::Failed => "oturum güvenli depoya kaydedilemedi",
            SaveError::SessionLost => SESSION_LOST,
        },
    )
}

// ---------------------------------------------------------------------------
// CacheStorage
// ---------------------------------------------------------------------------

struct Inner {
    path: PathBuf,
    secrets: Arc<SecretStore>,
    /// Bu deponun oturumu; bittikten sonra hiçbir şey yazılmaz.
    life: Arc<Life>,
    /// Henüz devreye girmemiş ya da panik sonrası yenisiyle değişmiş istemcinin deposu:
    /// yazmaz. `secrets` kilidi altında değişir.
    closed: AtomicBool,
    /// Kurulurken anahtar deposu okunamadı: kimliksizlik "kayıt yok" demek değildir.
    unread: AtomicBool,
    // Hazırlanan istemci, yazım tamamlanana dek yalnız bu bellek kopyasını okur.
    snapshot: Mutex<Option<Map<String, Value>>>,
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
        Self::with_secrets(
            cache_file.as_ref(),
            Arc::new(SecretStore::new(entry)),
            Arc::default(),
        )
    }

    pub(crate) fn with_secrets(
        cache_file: &Path,
        secrets: Arc<SecretStore>,
        life: Arc<Life>,
    ) -> Self {
        Self(Arc::new(Inner {
            path: cache_file.to_path_buf(),
            secrets,
            life,
            closed: AtomicBool::new(false),
            unread: AtomicBool::new(false),
            snapshot: Mutex::new(None),
        }))
    }

    pub(crate) fn staged(
        cache_file: &Path,
        secrets: Arc<SecretStore>,
        snapshot: &Map<String, Value>,
    ) -> Self {
        let storage = Self::with_secrets(cache_file, secrets, Arc::default());
        storage.0.closed.store(true, Ordering::SeqCst);
        *storage.0.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = Some(snapshot.clone());
        storage
    }

    pub(crate) fn life(&self) -> &Arc<Life> {
        &self.0.life
    }

    /// Depoyu yazmaya açar (anahtar deposu kilidi altında çağrılır).
    pub(crate) fn activate(&self) {
        self.0
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.0.closed.store(false, Ordering::SeqCst);
    }

    /// Bu deponun sonraki yazmalarını durdurur (anahtar deposu kilidi altında çağrılır).
    pub(crate) fn close(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
    }

    fn unread(&self) -> bool {
        self.0.unread.load(Ordering::SeqCst)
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
        if self.0.closed.load(Ordering::SeqCst) || self.0.life.ended() {
            return;
        }
        if !secrets.is_empty() {
            // Diğer yazım hatalarında önceki kayıt etkin kalır. Kayıt tümden kaybolduysa oturum
            // burada biter; rustypipe kendi kilitlerini tuttuğu için istemci sonra değişir.
            if matches!(g.save(&secrets), Err(SaveError::SessionLost)) {
                self.0.life.end();
            }
        } else if g.had_secrets && !g.suppressed && !g.read_failed {
            // Sunucu belirteci iptal etti / rustypipe attı: kayıt da gitsin.
            g.delete();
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
        let snapshot = self
            .0
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let secrets = snapshot.unwrap_or_else(|| {
            let record = self.0.secrets.refresh();
            let unread = record.is_empty() && self.0.secrets.lock().read_failed;
            self.0.unread.store(unread, Ordering::SeqCst);
            record
        });
        for (k, v) in secrets {
            disk.insert(k, v);
        }
        if disk.is_empty() {
            return None;
        }
        serde_json::to_string(&Value::Object(disk)).ok()
    }

    fn session_ended(&self) -> bool {
        self.0.life.ended()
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
        AccountCaps {
            sign_out_pending: self.secrets.leftover.load(Ordering::SeqCst),
            ..self.session().caps()
        }
    }

    /// Yeteneklerden herhangi biri etkinse `true` (eski API; arayüz ayrıntı için
    /// [`YtMusic::capabilities`] kullanmalı).
    pub fn is_logged_in(&self) -> bool {
        let c = self.capabilities();
        c.authenticated_playback || c.library
    }

    /// Belirtecin TV yanıtını yazmayan bir örnekle alır: belirteç yenilense de mevcut
    /// oturuma yazamaz.
    #[cfg(not(test))]
    async fn tv_response(&self, token: &Value) -> Option<Value> {
        let snapshot = Map::from_iter([(OAUTH_KEY.to_string(), token.clone())]);
        let (rp, _) = self.prepare_rustypipe(&snapshot).ok()?;
        let probe = crate::guard::catch_panic(async {
            let text = rp
                .query()
                .authenticated()
                .raw(
                    rustypipe::client::ClientType::Tv,
                    "browse",
                    &serde_json::json!({"browseId":"FEmy_youtube"}),
                )
                .await
                .ok()?;
            serde_json::from_str::<Value>(&text).ok()
        });
        tokio::time::timeout(CODE_TIMEOUT, probe)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    }

    /// Testler ağa çıkmaz: verilen yanıt kullanılır.
    #[cfg(test)]
    async fn tv_response(&self, _token: &Value) -> Option<Value> {
        self.tv_reply
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    async fn compare_accounts(&self, cookie: &Value, token: &Value) -> ProviderResult<()> {
        if cookie["user_syncid"]
            .as_str()
            .and_then(account_id)
            .is_none()
        {
            return Ok(());
        }
        let response = self.tv_response(token).await;
        check_account(cookie, response.as_ref().and_then(tv_ids))
    }

    /// Aygıt kodu akışını başlatır. Dönen bağlantı
    /// doğrulanmıştır; arayüz tarayıcıda açıp `user_code`'u gösterir, ardından
    /// [`YtMusic::finish_login`] çağrılır. Zaten OAuth oturumu varsa hata verir.
    pub async fn begin_login(&self) -> ProviderResult<DeviceCode> {
        let _auth = self.auth_lock.lock().await;
        self.check_secure_store()?;
        let session = self.session();
        if session.caps().authenticated_playback {
            return Err(ProviderError::new(
                ErrorKind::Auth,
                "zaten giriş yapılmış; önce çıkış yap",
            ));
        }
        let code = with_timeout(
            CODE_TIMEOUT,
            self.guard(async {
                session
                    .rp
                    .user_auth_get_code()
                    .await
                    .map_err(|e| login_err(&e))
            }),
        )
        .await?;
        let verification_url = validate_verification_url(&code.verification_url)?;
        let out = DeviceCode {
            user_code: code.user_code.clone(),
            verification_url,
            expires_in_s: code.expires_in,
        };
        *self.pending_login.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(code));
        Ok(out)
    }

    /// Kullanıcı kodu onaylayana veya kodun süresi dolana kadar bekler; belirteç anahtar
    /// deposuna yazılır.
    pub async fn finish_login(&self) -> ProviderResult<()> {
        self.finish_login_cancellable(std::future::pending()).await
    }

    fn prepare_signed_out(&self) -> ProviderResult<(rustypipe::client::RustyPipe, KeyringStorage)> {
        self.prepare_rustypipe(&Map::new())
            .map_err(|_| ProviderError::new(ErrorKind::Internal, "oturumsuz istemci hazırlanamadı"))
    }

    /// Girişten önce güvenli depoyu denetler: biten oturumu bir kez bildirir, silinemeyen kaydı
    /// yeniden siler, kurulurken okunamayan oturumu yeniden okur. Kullanıcı ancak saklanabilecek
    /// bir giriş için tarayıcıya gönderilir.
    pub async fn ready_to_sign_in(&self) -> ProviderResult<()> {
        let _auth = self.auth_lock.lock().await;
        self.check_secure_store()
    }

    /// `auth_lock` tutulurken çağrılır.
    fn check_secure_store(&self) -> ProviderResult<()> {
        let session = self.session();
        if session.ended() {
            return self.drop_lost_session();
        }
        {
            let mut core = self.secrets.lock();
            if core.suppressed {
                core.delete();
                if core.suppressed {
                    return Err(session_unconfirmed());
                }
            }
            core.load();
            if core.read_failed {
                return Err(keyring_err());
            }
        }
        if session.storage.unread() {
            let next = self
                .build_replacement(Arc::default())
                .map_err(|_| login_incomplete())?;
            if next.1.unread() {
                return Err(keyring_err());
            }
            self.install_session(&self.secrets.lock(), next);
        }
        Ok(())
    }

    /// Uzun bekleyişten sonra (`auth_lock` altında): giriş hâlâ başladığı oturumun üstüne mi?
    fn still_current(&self, start: &Session) -> ProviderResult<()> {
        if !self.session().same(start) {
            // Beklerken çıkış ya da başka bir giriş yapıldı: bu giriş onu ezmez.
            return Err(login_cancelled());
        }
        if start.ended() {
            return self.drop_lost_session();
        }
        Ok(())
    }

    /// Aygıt kodu yoklamasını kullanıcı vazgeçtiğinde durdurur. Yoklama yazmayan geçici bir
    /// istemcide çalışır: kimlik denetimi ve iptal kararı bitmeden hiçbir şey saklanmaz.
    pub async fn finish_login_cancellable(
        &self,
        cancel: impl std::future::Future<Output = ()>,
    ) -> ProviderResult<()> {
        let auth = self.auth_lock.lock().await;
        let start = self.session();
        self.still_current(&start)?;
        let code = self
            .pending_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| ProviderError::new(ErrorKind::Auth, "önce giriş başlatılmalı"))?;
        let capture = Capture::new(OAUTH_KEY);
        let rp = self.transient_client(capture.clone())?;
        drop(auth);
        tokio::pin!(cancel);
        let polled = with_timeout(
            Duration::from_secs(u64::from(code.expires_in) + 5),
            self.guard(poll_code(
                code.interval,
                || rp.user_auth_login(&code),
                cancel.as_mut(),
            )),
        )
        .await
        .and_then(|()| capture.get().ok_or_else(login_incomplete));
        let result = self.complete_code_login(&start, polled, cancel).await;
        self.revoke_unsaved(&rp, result).await
    }

    /// Kod girişi başarısızsa alınmış belirteç saklanmamıştır; sunucuda da iptal edilir,
    /// edilemezse hata bunu da söyler.
    async fn revoke_unsaved(
        &self,
        rp: &rustypipe::client::RustyPipe,
        result: ProviderResult<()>,
    ) -> ProviderResult<()> {
        match result {
            Err(e) if crate::guard::auth_caps(rp).0 && !self.revoke(rp).await => Err(unrevoked(e)),
            result => result,
        }
    }

    /// Yoklamanın verdiği belirteci denetler ve ancak sonra kalıcılaştırır.
    async fn complete_code_login(
        &self,
        start: &Session,
        polled: ProviderResult<Value>,
        mut cancel: Pin<&mut impl std::future::Future<Output = ()>>,
    ) -> ProviderResult<()> {
        // Kilit yoklama boyunca tutulmaz: kullanıcı dakikalarca onaylayabilir.
        let _auth = self.auth_lock.lock().await;
        self.still_current(start)?;
        // Geçici ağ ve iç hatalarda kod tekrar kullanılabilir.
        if !matches!(&polled, Err(e) if matches!(e.kind, ErrorKind::Network | ErrorKind::Internal))
        {
            self.forget_code();
        }
        let token = polled?;
        // Süresi dolmuş, arayüzde görünmeyen web oturumu girişi engellemez (`persist` onu
        // kayıttan çıkarır).
        let cookie = self.secrets.stored(COOKIE_KEY)?;
        if let Some(cookie) = cookie.filter(|_| start.caps().library) {
            tokio::select! {
                biased;
                _ = &mut cancel => return Err(login_cancelled()),
                result = self.compare_accounts(&cookie, &token) => result?,
            }
        }
        // İptal kararı: bundan sonra gelen iptal geç kalmıştır.
        tokio::select! {
            biased;
            _ = &mut cancel => return Err(login_cancelled()),
            _ = std::future::ready(()) => {}
        }
        self.persist(start, OAUTH_KEY, token, || true)
    }

    fn forget_code(&self) {
        self.pending_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    /// Denetlenmiş girişi güvenli depoya yazar ve yeni oturumu oradan kurar (`auth_lock`
    /// tutulurken). `commit`: yazmadan hemen önceki son iptal kararı.
    fn persist(
        &self,
        start: &Session,
        key: &str,
        value: Value,
        commit: impl FnOnce() -> bool,
    ) -> ProviderResult<()> {
        let visible = start.caps();
        let mut core = self.secrets.lock();
        // Depo kilidi altında: süren bir yazım oturumu bundan sonra düşüremez.
        if start.ended() {
            drop(core);
            return self.drop_lost_session();
        }
        let mut next = core.load();
        if core.suppressed {
            return Err(session_unconfirmed());
        }
        if core.read_failed {
            return Err(keyring_err());
        }
        // Süresi dolmuş (arayüzde görünmeyen) oturum yeni girişe karışmaz.
        if !visible.authenticated_playback {
            next.remove(OAUTH_KEY);
        }
        if !visible.library {
            next.remove(COOKIE_KEY);
        }
        next.insert(key.to_string(), value);
        let replacement = self
            .prepare_rustypipe(&next)
            .map_err(|_| login_incomplete())?;
        let caps = crate::guard::auth_caps(&replacement.0);
        if caps.0 != next.contains_key(OAUTH_KEY) || caps.1 != next.contains_key(COOKIE_KEY) {
            return Err(login_incomplete());
        }
        if !commit() {
            return Err(login_cancelled());
        }
        match core.save(&next) {
            Ok(()) => self.install_session(&core, replacement),
            Err(SaveError::SessionLost) => {
                start.end();
                drop(core);
                return self.drop_lost_session();
            }
            Err(e) => return Err(save_err(&e)),
        }
        Ok(())
    }

    /// Kaydı kaybolmuş (bitmiş) oturumun yerine oturumsuz istemciyi kurar ve kaybı bildirir
    /// (`auth_lock` altında). İstemci hazırlanamazsa oturum yine bitmiştir; kayıp bir sonraki
    /// denemede bildirilir.
    fn drop_lost_session(&self) -> ProviderResult<()> {
        let next = self.prepare_signed_out()?;
        let core = self.secrets.lock();
        self.install_session(&core, next);
        Err(if core.suppressed {
            session_unconfirmed()
        } else {
            save_err(&SaveError::SessionLost)
        })
    }

    /// Kütüphane için çerez içe aktarır: Netscape `cookies.txt` ya da ham `Cookie`
    /// başlığı. Yalnızca youtube.com'un gereken çerezleri saklanır (gerisi
    /// atılır) ve yalnızca işletim sistemi anahtar deposuna yazılır. `gate` üzerinden yazma
    /// başlamadan vazgeçilirse hiçbir şey saklanmaz; var olan oturumlar olduğu gibi kalır.
    pub async fn import_cookie(&self, text: &str, gate: &CommitGate) -> ProviderResult<()> {
        let header = filter_cookies(text)?;
        self.ready_to_sign_in().await?;
        self.store_cookie(gate, self.validate_cookie(header)).await
    }

    /// Çerezi, hiçbir şey saklamayan geçici bir istemciyle doğrular; dönen değer rustypipe'ın
    /// oturum başlıklarını da eklediği `auth_cookie` kaydıdır.
    async fn validate_cookie(&self, header: String) -> ProviderResult<Value> {
        let capture = Capture::new(COOKIE_KEY);
        let rp = self.transient_client(capture.clone())?;
        with_timeout(
            COOKIE_TIMEOUT,
            self.guard(async {
                rp.user_auth_set_cookie(header)
                    .await
                    .map_err(|e| login_err(&e))
            }),
        )
        .await?;
        capture.get().ok_or_else(|| save_err(&SaveError::Failed))
    }

    /// Yalnız belleğe yazan, ana oturumdan bağımsız bir örnek.
    fn transient_client(&self, capture: Capture) -> ProviderResult<rustypipe::client::RustyPipe> {
        rustypipe::client::RustyPipe::builder()
            .storage(Box::new(capture))
            .country(self.country())
            .lang(self.language())
            .no_botguard()
            .no_reporter()
            .build()
            .map_err(|_| ProviderError::new(ErrorKind::Internal, "giriş doğrulanamadı"))
    }

    async fn store_cookie(
        &self,
        gate: &CommitGate,
        validate: impl std::future::Future<Output = ProviderResult<Value>>,
    ) -> ProviderResult<()> {
        // Doğrulama ayrı bir istemcide çalışır. İptal, ağ yanıtını beklemeden onu düşürür.
        let start = self.session();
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
        self.still_current(&start)?;
        let token = self.secrets.stored(OAUTH_KEY)?;
        if let Some(token) = token.filter(|_| start.caps().authenticated_playback) {
            tokio::select! {
                biased;
                _ = gate.1.notified() => return Err(login_cancelled()),
                result = self.compare_accounts(&cookie, &token) => result?,
            }
        }
        // İptal denetimi ile yazma arasında boşluk yoktur: `gate.commit` tek adımdır.
        self.persist(&start, COOKIE_KEY, cookie, || gate.commit())
    }

    /// Oturumu kapatır. Önce yerel: oturum biter (süren işlerin kopyaları dahil kimse
    /// belirteci/çerezi kullanamaz), kayıt anahtar deposundan silinir, oturumsuz istemci
    /// kurulur. Sonra belirteç sunucuda en iyi çabayla iptal edilir. `Internal` dışındaki
    /// hatalarda yerel oturum kapanmıştır; ileti neyin kaldığını söyler. Uygulama ayrıca
    /// `Store::cache_clear()` çağırmalıdır.
    pub async fn logout(&self) -> ProviderResult<()> {
        let auth = self.auth_lock.lock().await;
        let next = self.prepare_signed_out()?;
        let old = self.session();
        let (cleared, unconfirmed) = {
            let mut core = self.secrets.lock();
            old.end();
            let cleared = core.delete();
            self.install_session(&core, next);
            (cleared, core.suppressed)
        };
        drop(auth);
        let revoked = self.revoke(&old.rp).await;
        let local = if unconfirmed {
            Some(session_unconfirmed())
        } else {
            (!cleared).then(|| ProviderError::new(ErrorKind::Other, SESSION_RESIDUE))
        };
        match (local, revoked) {
            (None, true) => Ok(()),
            (None, false) => Err(ProviderError::new(ErrorKind::Other, REVOKE_FAILED)),
            (Some(e), true) => Err(e),
            (Some(e), false) => Err(unrevoked(e)),
        }
    }

    /// Belirteci sunucuda iptal eder; belirteç yoksa yapacak iş de yoktur (`true`).
    #[cfg(not(test))]
    async fn revoke(&self, rp: &rustypipe::client::RustyPipe) -> bool {
        let revoke = self.guard(async {
            match rp.user_auth_logout().await {
                Ok(()) | Err(RpError::Auth(AuthError::NoLogin)) => Ok(()),
                Err(e) => Err(login_err(&e)),
            }
        });
        matches!(
            tokio::time::timeout(REVOKE_TIMEOUT, revoke).await,
            Ok(Ok(()))
        )
    }

    /// Testler ağa çıkmaz: yanıtı (varsa) test verir. Belirtecin okunması gerçek yoldandır.
    #[cfg(test)]
    async fn revoke(&self, rp: &rustypipe::client::RustyPipe) -> bool {
        let reply = self
            .revoke_reply
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let sent = rp
            .user_auth_logout_with(|_| async move {
                let accepted = match reply {
                    Some(reply) => reply.await.unwrap_or(false),
                    None => true,
                };
                if accepted {
                    Ok(())
                } else {
                    Err(RpError::Other("iptal reddedildi".into()))
                }
            })
            .await;
        matches!(sent, Ok(()) | Err(RpError::Auth(AuthError::NoLogin)))
    }

    /// Beğenilen şarkılar. TV oturumunda şarkı listesi yoksa beğenilen videolar döner.
    pub async fn liked_tracks(&self) -> ProviderResult<Playlist> {
        self.liked_tracks_in(&self.session()).await
    }

    pub(crate) async fn liked_tracks_in(&self, session: &Session) -> ProviderResult<Playlist> {
        let caps = session.caps();
        if !caps.library {
            return if caps.authenticated_playback {
                self.tv_account_playlist(session, "LM", LIBRARY_LIMIT, |_| {})
                    .await
                    .map(|result| result.playlist)
            } else {
                Err(no_library())
            };
        }
        let q = session.rp.query().authenticated();
        self.library_call(session, async {
            let mut p = q.music_liked_tracks().await.map_err(|e| library_err(&e))?;
            let _ = p.tracks.extend_limit(&q, LIBRARY_LIMIT).await;
            Ok(map_music_playlist(&p, &p.tracks.items))
        })
        .await
    }

    /// Kütüphanedeki kayıtlı çalma listeleri (salt okunur).
    pub async fn library_playlists(&self) -> ProviderResult<Vec<PlaylistSummary>> {
        self.library_playlists_in(&self.session()).await
    }

    pub(crate) async fn library_playlists_in(
        &self,
        session: &Session,
    ) -> ProviderResult<Vec<PlaylistSummary>> {
        let caps = session.caps();
        if !caps.library {
            return if caps.authenticated_playback {
                self.tv_library_playlists(session).await
            } else {
                Err(no_library())
            };
        }
        let q = session.rp.query().authenticated();
        self.library_call(session, async {
            let mut p = q
                .music_saved_playlists()
                .await
                .map_err(|e| library_err(&e))?;
            let _ = p.extend_limit(&q, LIBRARY_LIMIT).await;
            Ok(p.items.iter().map(map_playlist_item).collect())
        })
        .await
    }

    /// Web oturumuyla tek bir kütüphane işi: sonuç ancak oturum hâlâ sürüyorsa kabul edilir.
    async fn library_call<T>(
        &self,
        session: &Session,
        call: impl std::future::Future<Output = ProviderResult<T>>,
    ) -> ProviderResult<T> {
        session.settle(with_timeout(LIBRARY_TIMEOUT, self.guard(call)).await)
    }
}

/// Kodu onaylanana kadar yoklar. İptal beklerken hemen etkilidir; süren istek ise (en çok
/// `REVOKE_TIMEOUT`) sonuna kadar beklenir: verilmiş bir belirteç sunucuda iptal edilebilsin.
/// Aralık RFC 8628'e göre: bildirilmemişse 5 sn, her `slow_down` yanıtında 5 sn daha.
async fn poll_code<F>(
    interval: u32,
    mut attempt: impl FnMut() -> F,
    mut cancel: Pin<&mut impl std::future::Future<Output = ()>>,
) -> ProviderResult<()>
where
    F: std::future::Future<Output = Result<bool, RpError>>,
{
    const STEP: Duration = Duration::from_secs(5);
    let mut wait = match interval {
        0 => STEP,
        s => Duration::from_secs(u64::from(s)),
    };
    let mut pause = Duration::ZERO;
    loop {
        tokio::select! {
            biased;
            _ = &mut cancel => return Err(login_cancelled()),
            _ = tokio::time::sleep(pause) => {}
        }
        let request = attempt();
        tokio::pin!(request);
        let result = tokio::select! {
            biased;
            result = &mut request => result,
            _ = &mut cancel => {
                let _ = tokio::time::timeout(REVOKE_TIMEOUT, request).await;
                return Err(login_cancelled());
            }
        };
        match result {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(RpError::Auth(AuthError::SlowDown)) => wait += STEP,
            Err(e) => return Err(login_err(&e)),
        }
        pause = wait;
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

    /// Kullanıcı kimliği bilinen web oturumu (uydurma değerler).
    const WEB: &str =
        r#"{"auth_cookie":{"cookie":"SAPISID=eski","session_index":"0","user_syncid":"123"}}"#;

    fn token() -> Value {
        serde_json::from_str::<Value>(TOKEN).unwrap()[OAUTH_KEY].clone()
    }

    fn tv_reply(yt: &YtMusic, sync: &str) {
        *yt.tv_reply.lock().unwrap() = Some(serde_json::json!({
            "responseContext": {"mainAppWebResponseContext": {
                "loggedOut": false, "datasyncId": sync
            }}
        }));
    }

    async fn code_login(
        yt: &YtMusic,
        cancel: impl std::future::Future<Output = ()>,
    ) -> ProviderResult<()> {
        set_pending_code(yt);
        yt.complete_code_login(&yt.session(), Ok(token()), std::pin::pin!(cancel))
            .await
    }

    async fn web_login(yt: &YtMusic, value: &str) -> ProviderResult<()> {
        yt.store_cookie(&CommitGate::default(), async { Ok(validated(value)) })
            .await
    }

    /// (kod, web) oturumu.
    fn caps(yt: &YtMusic) -> (bool, bool) {
        let caps = yt.capabilities();
        (caps.authenticated_playback, caps.library)
    }

    thread_local! {
        static CRASH_AFTER: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }

    /// Sayaç bitince "süreç ölür": o değişiklik ve sonrası hiç yapılmaz.
    pub(super) fn crash_point() {
        CRASH_AFTER.with(|c| match c.get() {
            Some(0) => panic!("süreç öldü"),
            Some(n) => c.set(Some(n - 1)),
            None => {}
        });
    }

    /// `n` anahtar deposu değişikliğinden sonra ölen süreçte `call`; `true`: süreç öldü.
    async fn crashing<T>(n: usize, call: impl std::future::Future<Output = T>) -> bool {
        CRASH_AFTER.with(|c| c.set(Some(n)));
        let crashed = crate::guard::catch_panic(call).await.is_err();
        CRASH_AFTER.with(|c| c.set(None));
        crashed
    }

    /// Yeni süreç: yalnız anahtar deposu kalır. Açılış okuması ve artık temizliği yapılır;
    /// kayıt ve temizlikten sonra etkin olmayan kümelerde kalan parça sayısı döner.
    fn restart(yt: &YtMusic) -> (Map<String, Value>, usize) {
        let mut core = yt.secrets.lock();
        core.suppressed = false;
        core.had_secrets = false;
        core.fail_base_deletes = false;
        core.cache.clear();
        let record = core.load();
        let orphans = core.orphans.clone().unwrap();
        drop(core);
        SecretStore::sweep(&yt.secrets.core, orphans.clone());
        let mut core = yt.secrets.lock();
        let left = orphans
            .filter(|i| core.extra(*i).unwrap().get_secret().is_ok())
            .count();
        (record, left)
    }

    fn raw_secret(yt: &YtMusic) -> Vec<u8> {
        yt.secrets.lock().base.get_secret().unwrap()
    }

    fn assert_web_only(yt: &YtMusic) {
        assert_eq!(caps(yt), (false, true));
    }

    #[test]
    fn a_second_account_is_rejected_only_on_unambiguous_ids() {
        let response = |sync: &str, logged_out: bool| {
            serde_json::json!({
                "responseContext": {"mainAppWebResponseContext": {
                    "loggedOut": logged_out, "datasyncId": sync
                }}
            })
        };
        let cookie = serde_json::json!({"user_syncid":"123", "channel_syncid":"800"});
        let check = |sync: &str| check_account(&cookie, tv_ids(&response(sync, false)));
        // Kullanıcı ya da marka kanalı eşleşiyor; `x||` belirsiz, engel değil.
        for sync in [
            "600||123", "800||456", "123||456", "800||", "456||", "", "a||456",
        ] {
            assert!(check(sync).is_ok(), "{sync}");
        }
        assert_eq!(check("600||456").unwrap_err().message, ACCOUNT_MISMATCH);
        assert_eq!(tv_ids(&response("600||456", true)), None);
        assert!(check_account(&Value::Null, Some(["600", "456"])).is_ok());
    }

    #[tokio::test]
    async fn code_login_adds_the_token_to_the_web_session() {
        let (_dir, yt) = yt_with(WEB);
        tv_reply(&yt, "600||123");
        code_login(&yt, std::future::pending()).await.unwrap();
        assert_eq!(caps(&yt), (true, true));
        let record = yt.secrets.refresh();
        assert!(record.contains_key(OAUTH_KEY) && record.contains_key(COOKIE_KEY));
        assert!(yt.pending_login.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn code_login_mismatch_or_late_cancel_writes_nothing() {
        let (_dir, yt) = yt_with(WEB);
        let before = raw_secret(&yt);
        let old = yt.session();
        tv_reply(&yt, "600||456");
        let err = code_login(&yt, std::future::pending()).await.unwrap_err();
        assert_eq!(err.message, ACCOUNT_MISMATCH);
        assert_eq!(raw_secret(&yt), before);

        // Belirteç alındıktan sonra, saklanmadan önce gelen iptal.
        tv_reply(&yt, "600||123");
        let err = code_login(&yt, std::future::ready(())).await.unwrap_err();
        assert_eq!(err, login_cancelled());
        assert_eq!(raw_secret(&yt), before);
        assert!(!old.ended());
        assert_web_only(&yt);
    }

    #[tokio::test]
    async fn an_expired_web_cookie_never_blocks_and_leaves_the_record() {
        let (_dir, yt) = yt_with(WEB);
        tv_reply(&yt, "600||456");
        expire(&yt.session());
        assert_eq!(caps(&yt), (false, false));
        code_login(&yt, std::future::pending()).await.unwrap();
        let record = yt.secrets.refresh();
        assert!(record.contains_key(OAUTH_KEY) && !record.contains_key(COOKIE_KEY));
        assert_eq!(caps(&yt), (true, false));
    }

    #[tokio::test]
    async fn window_sign_in_compares_with_the_stored_code_session() {
        let (_dir, yt) = yt_with(TOKEN);
        let before = raw_secret(&yt);
        let cookie = || {
            let mut cookie = validated("yeni");
            cookie["user_syncid"] = "123".into();
            cookie
        };
        tv_reply(&yt, "600||456");
        let err = yt
            .store_cookie(&CommitGate::default(), async { Ok(cookie()) })
            .await
            .unwrap_err();
        assert_eq!(err.message, ACCOUNT_MISMATCH);
        assert_eq!(raw_secret(&yt), before);
        assert_eq!(caps(&yt), (true, false));
        // Belirsiz biçim engellemez.
        tv_reply(&yt, "456||");
        yt.store_cookie(&CommitGate::default(), async { Ok(cookie()) })
            .await
            .unwrap();
        assert_eq!(stored_cookie(&yt), "SAPISID=yeni");
    }

    #[tokio::test]
    async fn code_login_errors_keep_the_stored_session() {
        let (_dir, yt) = yt_with(WEB);
        let before = raw_secret(&yt);
        set_pending_code(&yt);
        let network = ProviderError::new(ErrorKind::Network, "ağ hatası");
        let err = yt
            .complete_code_login(
                &yt.session(),
                Err(network),
                std::pin::pin!(std::future::pending()),
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Network);
        assert!(yt.pending_login.lock().unwrap().is_some());

        yt.fail_prepare.store(true, Ordering::SeqCst);
        assert!(code_login(&yt, std::future::pending()).await.is_err());
        assert!(yt.logout().await.is_err());
        assert_eq!(raw_secret(&yt), before);
        assert_web_only(&yt);
    }

    #[tokio::test]
    async fn a_code_login_that_loses_the_record_signs_out() {
        let (_dir, yt) = yt_with(WEB);
        yt.secrets.lock().fail_base_writes = true;
        let err = code_login(&yt, std::future::pending()).await.unwrap_err();
        assert_eq!(err.message, SESSION_LOST);
        assert!(yt.secrets.refresh().is_empty());
        assert_eq!(yt.capabilities(), AccountCaps::default());
    }

    fn expire(session: &Session) {
        let error = ProviderError::new(ErrorKind::Auth, "oturum geçersiz");
        assert!(session.settle::<()>(Err(error)).is_err());
    }

    #[tokio::test]
    async fn logout_disarms_clients_that_running_work_still_holds() {
        let (_dir, yt) = yt_with(WEB);
        // Panik sonrası yenileme oturumu değiştirmez: süren iş kesilmez.
        let before_rebuild = yt.session();
        yt.on_panic(std::time::Instant::now());
        assert_eq!(yt.client_rebuilds(), 1);
        before_rebuild.check().unwrap();
        assert!(before_rebuild.caps().library);
        // Yenilenmiş istemcinin eskisi artık depoya yazamaz.
        before_rebuild.storage.write(TOKEN);
        assert_eq!(caps(&yt), (false, true));
        assert_eq!(stored_cookie(&yt), "SAPISID=eski");

        let rebuilt = yt.session();
        yt.logout().await.unwrap();
        for held in [before_rebuild, rebuilt] {
            assert!(held.check().is_err());
            assert_eq!(held.caps(), AccountCaps::default());
        }
    }

    /// Bitmiş web oturumunun sayfası çıkıştan sonra gelir: veri de hatası da kullanılmaz.
    #[tokio::test]
    async fn a_result_that_arrives_after_sign_out_is_dropped() {
        for late in [Ok("gizli"), Err(ProviderError::new(ErrorKind::Auth, "x"))] {
            let (_dir, yt) = yt_with(WEB);
            let session = yt.session();
            let result = yt
                .library_call(&session, async {
                    yt.logout().await.unwrap();
                    web_login(&yt, "yeni").await.unwrap();
                    late
                })
                .await;
            assert_eq!(result.unwrap_err().message, "oturum değişti");
            assert_eq!(caps(&yt), (false, true), "yeni oturum sürer");
        }
    }

    /// Sunucu iptali sürerken yerel çıkış bitmiştir: başka hesapla giriş hemen yapılabilir.
    #[tokio::test]
    async fn another_account_can_sign_in_while_the_revoke_is_pending() {
        let (_dir, yt) = yt_with(BOTH);
        let old = yt.session();
        let (reply, wait) = tokio::sync::oneshot::channel();
        *yt.revoke_reply.lock().unwrap() = Some(wait);
        let (result, ()) = tokio::join!(yt.logout(), async {
            assert_eq!(caps(&yt), (false, false));
            assert!(yt.secrets.stored(OAUTH_KEY).unwrap().is_none());
            tokio::time::timeout(Duration::from_secs(5), web_login(&yt, "yeni"))
                .await
                .expect("giriş sunucu iptalini beklemez")
                .unwrap();
            // Eski oturumun geç hatası, geç yazımı.
            expire(&old);
            old.storage.write(BOTH);
            reply.send(false).unwrap();
        });
        assert_eq!(result.unwrap_err().message, REVOKE_FAILED);
        assert_eq!(caps(&yt), (false, true));
        assert_eq!(stored_cookie(&yt), "SAPISID=yeni");
        assert!(yt.secrets.stored(OAUTH_KEY).unwrap().is_none());
    }

    /// Uygulama sunucu iptali sürerken kapanırsa yerel oturum yine silinmiştir.
    #[tokio::test]
    async fn closing_during_the_revoke_leaves_no_session_behind() {
        let (_dir, yt) = yt_with(BOTH);
        let (_reply, wait) = tokio::sync::oneshot::channel();
        *yt.revoke_reply.lock().unwrap() = Some(wait);
        let logout = tokio::time::timeout(Duration::from_millis(20), yt.logout());
        assert!(logout.await.is_err());
        assert_eq!(restart(&yt), (Map::new(), 0));
    }

    #[tokio::test]
    async fn a_token_refresh_in_flight_at_sign_out_is_discarded() {
        let expired = TOKEN.replace("2030", "2020");
        let (_dir, yt) = yt_with(&expired);
        let old = yt.session();
        let result = old
            .rp
            .user_auth_access_token_with(|refresh| {
                let yt = &yt;
                async move {
                    assert_eq!(refresh, "r");
                    yt.logout().await.unwrap();
                    web_login(yt, "yeni").await.unwrap();
                    Ok(serde_json::from_value(token()).unwrap())
                }
            })
            .await;
        assert!(result.is_err());
        assert!(old.rp.user_auth_access_token().await.is_err());
        assert!(yt.secrets.stored(OAUTH_KEY).unwrap().is_none());
        assert_eq!(stored_cookie(&yt), "SAPISID=yeni");
        assert_eq!(caps(&yt), (false, true));
    }

    /// Yenileme, çıkışın oturumu bitirmesiyle sunucu iptali arasında biter: belirteç yalnız
    /// iptal için kalır, başarısız iptal de kullanıcıya bildirilir.
    #[tokio::test]
    async fn a_refresh_that_ends_after_sign_out_keeps_the_token_for_the_revoke() {
        let (_dir, yt) = yt_with(&TOKEN.replace("2030", "2020"));
        let old = yt.session();
        let result = old
            .rp
            .user_auth_access_token_with(|_| async {
                old.end();
                Ok(serde_json::from_value(token()).unwrap())
            })
            .await;
        assert!(result.is_err());
        assert!(old.rp.user_auth_access_token().await.is_err());
        assert!(!old.caps().authenticated_playback);
        let mut sent = None;
        let refused = old
            .rp
            .user_auth_logout_with(|refresh| {
                sent = Some(refresh);
                async { Err(RpError::Other("ağ".into())) }
            })
            .await;
        assert!(refused.is_err());
        assert_eq!(sent.as_deref(), Some("r"));
        let (reply, wait) = tokio::sync::oneshot::channel();
        *yt.revoke_reply.lock().unwrap() = Some(wait);
        reply.send(false).unwrap();
        assert_eq!(yt.logout().await.unwrap_err().message, REVOKE_FAILED);
        assert!(yt.secrets.stored(OAUTH_KEY).unwrap().is_none());
    }

    /// Her isteğe 503 döner, gelen istekleri sayar; `on_request` yanıttan önce çalışır.
    fn busy_server(
        on_request: impl Fn() + Send + 'static,
    ) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let _ = stream.read(&mut [0; 4096]);
                count.fetch_add(1, Ordering::SeqCst);
                on_request();
                let _ = stream
                    .write_all(b"HTTP/1.1 503 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        (url, hits)
    }

    /// Yeniden deneme uyurken çıkış yapılırsa kimlikli istek bir daha gönderilmez.
    #[tokio::test]
    async fn a_retry_never_resends_credentials_after_the_session_ends() {
        let (_dir, yt) = yt_with(WEB);
        let send = async |cookie: &str, header: &str| {
            let old = yt.session();
            let ending = old.clone();
            let (url, hits) = busy_server(move || ending.end());
            let request = reqwest::Client::new()
                .get(url)
                .header(
                    header.parse::<reqwest::header::HeaderName>().unwrap(),
                    cookie,
                )
                .build()
                .unwrap();
            let response = old.rp.http_request_retrying(&request).await.unwrap();
            assert_eq!(response.status(), 503);
            hits.load(Ordering::SeqCst)
        };
        assert_eq!(send("SAPISID=eski", "cookie").await, 1);
        assert_eq!(send("Bearer eski", "authorization").await, 1);
        // Kimliksiz istek (yalnız onay çerezi) denemelerini sürdürür.
        assert_eq!(send("SOCS=CAISAiAD", "cookie").await, 3);
    }

    fn refuse_revoke(yt: &YtMusic) {
        let (reply, wait) = tokio::sync::oneshot::channel();
        reply.send(false).unwrap();
        *yt.revoke_reply.lock().unwrap() = Some(wait);
    }

    /// Sunucu iptali başarısızsa iptal, uyuşmazlık ve depo hataları bunu da taşır.
    #[tokio::test]
    async fn a_failed_revoke_is_not_hidden_by_another_outcome() {
        let (_dir, yt) = yt_with(TOKEN);
        let rp = yt.session().rp;
        for error in [
            login_cancelled(),
            ProviderError::new(ErrorKind::Auth, ACCOUNT_MISMATCH),
        ] {
            let base = error.message.clone();
            refuse_revoke(&yt);
            let out = yt.revoke_unsaved(&rp, Err(error)).await.unwrap_err();
            assert_eq!(split_unrevoked(&out.message), (base.as_str(), true));
        }
        // Çıkış: doğrulanamayan silme ve depo kalıntısı.
        yt.secrets.lock().fail_base_deletes = true;
        yt.secrets.lock().fail_invalidation = true;
        refuse_revoke(&yt);
        let out = yt.logout().await.unwrap_err();
        assert_eq!(split_unrevoked(&out.message), (SESSION_UNCONFIRMED, true));

        let (_dir, yt) = yt_with(TOKEN);
        {
            let mut core = yt.secrets.lock();
            core.fail_invalidation = true;
            let extra = core.extra(1).unwrap();
            extra.set_secret(b"sir").unwrap();
            extra
                .get_credential()
                .downcast_ref::<keyring::mock::MockCredential>()
                .unwrap()
                .set_error(keyring::Error::NoStorageAccess("hata".into()));
        }
        refuse_revoke(&yt);
        let out = yt.logout().await.unwrap_err();
        assert_eq!(split_unrevoked(&out.message), (SESSION_RESIDUE, true));
    }

    #[tokio::test]
    async fn a_token_refresh_in_a_live_session_is_stored() {
        let (_dir, yt) = yt_with(&TOKEN.replace("2030", "2020"));
        let access = yt
            .session()
            .rp
            .user_auth_access_token_with(|_| async { Ok(serde_json::from_value(token()).unwrap()) })
            .await
            .unwrap();
        assert_eq!(access, "a");
        assert_eq!(yt.secrets.stored(OAUTH_KEY).unwrap(), Some(token()));
    }

    /// Süreç, yazımın hangi adımında ölürse ölsün ya eski ya yeni kayıt bütün olarak okunur.
    #[tokio::test]
    async fn a_crash_while_saving_leaves_the_old_or_the_new_record() {
        let mut outcomes = [0, 0];
        for n in 0.. {
            let (_dir, yt) = yt_with(BOTH);
            let mut old = yt.secrets.refresh();
            old.insert(COOKIE_KEY.into(), validated(&"a".repeat(CHUNK_BYTES * 2)));
            yt.secrets.lock().save(&old).unwrap();
            let mut new = old.clone();
            new.insert(COOKIE_KEY.into(), validated(&"b".repeat(CHUNK_BYTES * 3)));
            let gate = CommitGate::default();
            let login = yt.store_cookie(&gate, async { Ok(new[COOKIE_KEY].clone()) });
            let crashed = crashing(n, login).await;
            let (record, left) = restart(&yt);
            assert!(record == old || record == new, "{n}. adım");
            assert_eq!(left, 0, "{n}. adım");
            outcomes[usize::from(record == new)] += 1;
            if !crashed {
                assert_eq!(record, new);
                break;
            }
        }
        assert!(outcomes[0] > 1 && outcomes[1] > 1);
    }

    /// Çıkış yarıda ölürse ya eski kayıt bütündür ya da hiçbir gizli parça kalmaz; ana girdi
    /// silinemeyip ezilmiş olsa da.
    #[tokio::test]
    async fn a_crash_while_signing_out_leaves_no_loose_secret() {
        for refused in [false, true] {
            for n in 0.. {
                let (_dir, yt) = yt_with(BOTH);
                let mut old = yt.secrets.refresh();
                old.insert(COOKIE_KEY.into(), validated(&"a".repeat(CHUNK_BYTES * 2)));
                {
                    let mut core = yt.secrets.lock();
                    // İlk kayıt manifestsizdi: bu yazım 1. kümeye gider.
                    core.save(&old).unwrap();
                    assert!(core.extra(1).unwrap().get_secret().is_ok());
                    core.fail_base_deletes = refused;
                }
                let crashed = crashing(n, yt.logout()).await;
                let (record, left) = restart(&yt);
                assert!(record.is_empty() || record == old, "{n}. adım");
                assert_eq!(left, 0, "{n}. adım");
                if !crashed {
                    assert!(record.is_empty());
                    break;
                }
            }
        }
    }

    #[tokio::test]
    async fn a_session_lost_during_cookie_import_is_over_for_everyone() {
        let (_dir, yt) = yt_with(BOTH);
        let old = yt.session();
        set_pending_code(&yt);
        yt.secrets.lock().fail_base_writes = true;
        let err = web_login(&yt, "yeni").await.unwrap_err();
        assert_eq!(err.message, SESSION_LOST);
        assert!(old.check().is_err());
        assert_eq!(old.caps(), AccountCaps::default());
        assert_eq!(caps(&yt), (false, false));
        assert!(yt.pending_login.lock().unwrap().is_none());
        yt.secrets.lock().fail_base_writes = false;
        old.storage.write(BOTH);
        assert!(yt.secrets.refresh().is_empty());
        web_login(&yt, "yeni").await.unwrap();
        assert_eq!(caps(&yt), (false, true));
    }

    /// Kaydın silindiği doğrulanamadıysa giriş tarayıcıya gitmeden reddedilir, çıkış yeniden
    /// denenebilir.
    #[tokio::test]
    async fn an_unconfirmed_sign_out_can_be_retried() {
        let (_dir, yt) = yt_with(WEB);
        let refuse = |on: bool| {
            let mut core = yt.secrets.lock();
            core.fail_base_deletes = on;
            core.fail_invalidation = on;
        };
        refuse(true);
        assert_eq!(yt.logout().await.unwrap_err().message, SESSION_UNCONFIRMED);
        assert_eq!(caps(&yt), (false, false));
        assert!(yt.capabilities().sign_out_pending);
        let err = yt.begin_login().await.unwrap_err();
        assert_eq!(err.message, SESSION_UNCONFIRMED);
        let err = web_login(&yt, "yeni").await.unwrap_err();
        assert_eq!(err.message, SESSION_UNCONFIRMED);
        // Kaybın bildirimi de aynı uyarıyı taşır.
        yt.session().end();
        let err = web_login(&yt, "yeni").await.unwrap_err();
        assert_eq!(err.message, SESSION_UNCONFIRMED);
        refuse(false);
        yt.logout().await.unwrap();
        assert_eq!(yt.capabilities(), AccountCaps::default());
        assert!(yt.secrets.refresh().is_empty());

        // Depo düzelince giriş de yeniden siler: önce çıkış gerekmez.
        web_login(&yt, "eski").await.unwrap();
        refuse(true);
        assert_eq!(yt.logout().await.unwrap_err().message, SESSION_UNCONFIRMED);
        refuse(false);
        yt.ready_to_sign_in().await.unwrap();
        web_login(&yt, "yeni").await.unwrap();
        assert_eq!(caps(&yt), (false, true));
        assert!(!yt.capabilities().sign_out_pending);
    }

    /// Kod beklerken çıkılıp başka hesapla girildi: geç kod girişi yeni oturuma dokunmaz.
    #[tokio::test]
    async fn a_late_code_login_leaves_the_next_session_alone() {
        let (_dir, yt) = yt_with(WEB);
        let start = yt.session();
        yt.logout().await.unwrap();
        web_login(&yt, "yeni").await.unwrap();
        let before = raw_secret(&yt);
        let err = yt
            .complete_code_login(&start, Ok(token()), std::pin::pin!(std::future::pending()))
            .await
            .unwrap_err();
        assert_eq!(err, login_cancelled());
        assert_eq!(raw_secret(&yt), before);
        assert_eq!(caps(&yt), (false, true));
    }

    /// Kayıt, giriş beklerken (süren bir belirteç yazımında) kaybolur.
    #[tokio::test]
    async fn a_session_lost_while_the_code_is_pending_is_reported() {
        let (_dir, yt) = yt_with(WEB);
        let start = yt.session();
        yt.secrets.lock().fail_base_writes = true;
        start.storage.write(BOTH);
        assert_eq!(caps(&yt), (false, false), "kayıp hemen görünür");
        yt.secrets.lock().fail_base_writes = false;
        let err = yt
            .complete_code_login(&start, Ok(token()), std::pin::pin!(std::future::pending()))
            .await
            .unwrap_err();
        assert_eq!(err.message, SESSION_LOST);
        assert!(yt.secrets.refresh().is_empty());
    }

    #[tokio::test]
    async fn an_unreadable_key_store_is_an_error_not_an_empty_record() {
        // Girişte okunamayan kayıt: denetim atlanmaz, hiçbir şey yazılmaz.
        let (_dir, yt) = yt_with(WEB);
        let before = raw_secret(&yt);
        tv_reply(&yt, "600||456");
        fail_next_base_read(&yt);
        assert_eq!(
            code_login(&yt, std::future::pending()).await.unwrap_err(),
            keyring_err()
        );
        let (_dir2, tv) = yt_with(TOKEN);
        let tv_before = raw_secret(&tv);
        fail_next_base_read(&tv);
        assert_eq!(web_login(&tv, "yeni").await.unwrap_err(), keyring_err());
        assert_eq!(raw_secret(&yt), before);
        assert_eq!(raw_secret(&tv), tv_before);

        // Açılışta okunamayan kayıt: girişten önce yeniden okunur, eski oturum geri gelir.
        let dir = tempfile::tempdir().unwrap();
        let e = entry();
        e.set_password(WEB).unwrap();
        fail_next(&e);
        let yt = YtMusic::with_keyring_entry(dir.path(), e).unwrap();
        assert_eq!(caps(&yt), (false, false));
        fail_next_base_read(&yt);
        assert_eq!(yt.ready_to_sign_in().await.unwrap_err(), keyring_err());
        assert_eq!(caps(&yt), (false, false));
        yt.ready_to_sign_in().await.unwrap();
        assert_web_only(&yt);
        // Artık farklı hesabın kodu eski çerezle karışmaz.
        tv_reply(&yt, "600||456");
        let err = code_login(&yt, std::future::pending()).await.unwrap_err();
        assert_eq!(err.message, ACCOUNT_MISMATCH);
        assert_web_only(&yt);
    }

    #[tokio::test(start_paused = true)]
    async fn polling_waits_the_interval_and_slows_down_when_asked() {
        for (interval, expected) in [(0, [0, 5, 15, 25]), (3, [0, 3, 11, 19])] {
            let started = tokio::time::Instant::now();
            let mut asked = Vec::new();
            poll_code(
                interval,
                || {
                    asked.push(started.elapsed().as_secs());
                    let n = asked.len();
                    async move {
                        match n {
                            2 => Err(RpError::Auth(AuthError::SlowDown)),
                            4 => Ok(true),
                            _ => Ok(false),
                        }
                    }
                },
                std::pin::pin!(std::future::pending()),
            )
            .await
            .unwrap();
            assert_eq!(asked, expected);
        }
    }

    /// İptal, süren yoklama isteğini yarıda bırakmaz: verilmiş belirteç geri alınabilsin.
    #[tokio::test(start_paused = true)]
    async fn cancelling_lets_the_running_poll_finish() {
        let answered = std::cell::Cell::new(false);
        let request = || async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            answered.set(true);
            Ok(true)
        };
        let cancel = tokio::time::sleep(Duration::from_secs(1));
        let err = poll_code(5, request, std::pin::pin!(cancel)).await;
        assert_eq!(err.unwrap_err(), login_cancelled());
        assert!(answered.get());
        // Yanıt hiç gelmezse iptal yine de sonuçlanır; iki istek arasında ise hemen.
        let started = tokio::time::Instant::now();
        let hung = poll_code(
            5,
            std::future::pending,
            std::pin::pin!(std::future::ready(())),
        )
        .await;
        assert!(hung.is_err());
        assert_eq!(started.elapsed(), Duration::ZERO);
        let cancel = tokio::time::sleep(Duration::from_secs(1));
        let hung = poll_code(5, std::future::pending, std::pin::pin!(cancel)).await;
        assert!(hung.is_err());
        assert_eq!(started.elapsed(), Duration::from_secs(1) + REVOKE_TIMEOUT);
    }

    #[tokio::test]
    async fn a_refused_delete_is_success_once_the_overwrite_is_verified() {
        let (_dir, yt) = yt_with(WEB);
        yt.secrets.lock().fail_base_deletes = true;
        yt.logout().await.unwrap();
        let mut core = yt.secrets.lock();
        assert_eq!(core.base.get_secret().unwrap(), b"{}");
        assert!(!core.suppressed);
        core.cache.clear();
        assert!(core.load().is_empty());
    }

    #[tokio::test]
    async fn an_unverified_overwrite_warns_until_a_delete_succeeds() {
        let (_dir, yt) = yt_with(WEB);
        yt.secrets.lock().fail_base_deletes = true;
        yt.secrets.lock().fail_invalidation = true;
        let err = yt.logout().await.unwrap_err();
        assert_eq!(err.message, SESSION_UNCONFIRMED);
        // Geri okuma eski kaydı gördü: doğrulanmış sayılmaz.
        assert_ne!(raw_secret(&yt), b"{}");
        assert!(yt.secrets.lock().suppressed);
        yt.secrets.lock().fail_base_deletes = false;
        yt.secrets.lock().fail_invalidation = false;
        yt.logout().await.unwrap();
        assert!(!yt.secrets.lock().suppressed);
    }

    #[tokio::test]
    async fn a_refused_extra_delete_is_overwritten_or_reported() {
        for overwrite_fails in [false, true] {
            let (_dir, yt) = yt_with(WEB);
            {
                let mut core = yt.secrets.lock();
                core.fail_invalidation = overwrite_fails;
                let extra = core.extra(1).unwrap();
                extra.set_secret(b"sir").unwrap();
                extra
                    .get_credential()
                    .downcast_ref::<keyring::mock::MockCredential>()
                    .unwrap()
                    .set_error(keyring::Error::NoStorageAccess("hata".into()));
            }
            let result = yt.logout().await;
            let left = yt.secrets.lock().extra(1).unwrap().get_secret().unwrap();
            if overwrite_fails {
                assert_eq!(result.unwrap_err().message, SESSION_RESIDUE);
                assert!(yt.capabilities().sign_out_pending);
                assert_eq!(caps(&yt), (false, false));
                assert_eq!(left, b"sir");
            } else {
                result.unwrap();
                assert_eq!(left, b"{}");
            }
        }
    }

    #[tokio::test]
    async fn logout_deletes_keyring_entry() {
        mock();
        let dir = tempfile::tempdir().unwrap();
        let e = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
        e.set_password(TOKEN).unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), e).unwrap();
        assert!(yt.capabilities().authenticated_playback);
        yt.logout().await.unwrap();
        assert!(yt.secrets.refresh().is_empty());
        assert_eq!(yt.capabilities(), AccountCaps::default());
    }

    #[tokio::test]
    async fn failed_delete_logout_errors_and_suppresses_secrets() {
        mock();
        let dir = tempfile::tempdir().unwrap();
        let e = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
        e.set_password(TOKEN).unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), e).unwrap();
        // Silme hatası simülasyonu: ana girdiye sahte hata yükle.
        {
            let mut g = yt.secrets.lock();
            g.fail_invalidation = true;
            g.base
                .get_credential()
                .downcast_ref::<keyring::mock::MockCredential>()
                .unwrap()
                .set_error(keyring::Error::NoStorageAccess("kilitli".into()));
        }
        let r = yt.logout().await;
        assert!(r.is_err());
        // Belirteç bellekte/oturumda geri yüklenmez.
        assert_eq!(caps(&yt), (false, false));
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
        let old = yt.session().storage;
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
        let mut previous = yt.secrets.refresh();
        previous.insert(COOKIE_KEY.into(), validated(&"a".repeat(CHUNK_BYTES * 2)));
        yt.secrets.lock().save(&previous).unwrap();
        yt.secrets
            .lock()
            .extra(EXTRA_COUNT + 1)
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
        assert_eq!(yt.secrets.refresh(), previous);
        let caps = yt.capabilities();
        assert!(caps.library && caps.authenticated_playback);
    }

    #[test]
    fn sweep_only_clears_proven_orphans() {
        let st = SecretStore::new(entry());
        let mut g = st.lock();
        for i in [1, EXTRA_COUNT + 1] {
            g.extra(i).unwrap().set_secret(b"eski").unwrap();
        }
        g.base
            .get_credential()
            .downcast_ref::<keyring::mock::MockCredential>()
            .unwrap()
            .set_error(keyring::Error::NoStorageAccess("hata".into()));
        g.load();
        assert!(g.orphans.is_none());
        g.base.set_secret(b"FS1:3\n").unwrap();
        g.load();
        assert!(g.orphans.is_none());
        g.base.delete_credential().unwrap();
        g.load();
        let indices = g.orphans.clone().unwrap();
        drop(g);
        SecretStore::sweep(&st.core, indices);
        let mut g = st.lock();
        for i in [1, EXTRA_COUNT + 1] {
            assert!(matches!(
                g.extra(i).unwrap().get_secret(),
                Err(keyring::Error::NoEntry)
            ));
        }
        let active = big_secrets(4500);
        g.save(&active).unwrap();
        g.extra(EXTRA_COUNT + 1)
            .unwrap()
            .set_secret(b"eski")
            .unwrap();
        assert_eq!(g.load(), active);
        let indices = g.orphans.clone().unwrap();
        drop(g);
        SecretStore::sweep(&st.core, indices);
        let mut g = st.lock();
        assert_eq!(g.load(), active);
        assert!(matches!(
            g.extra(EXTRA_COUNT + 1).unwrap().get_secret(),
            Err(keyring::Error::NoEntry)
        ));
        let indices = g.orphans.clone().unwrap();
        g.save(&active).unwrap();
        drop(g);
        SecretStore::sweep(&st.core, indices);
        assert_eq!(st.refresh(), active);
    }

    #[test]
    fn orphan_delete_error_does_not_block_next_login() {
        let st = SecretStore::new(entry());
        let mut g = st.lock();
        g.save(&big_secrets(4500)).unwrap();
        g.extra(1)
            .unwrap()
            .get_credential()
            .downcast_ref::<keyring::mock::MockCredential>()
            .unwrap()
            .set_error(keyring::Error::NoStorageAccess("hata".into()));
        g.fail_base_writes = true;
        assert!(matches!(
            g.save(&big_secrets(10)),
            Err(SaveError::SessionLost)
        ));
        assert!(!g.suppressed);
        g.fail_base_writes = false;
        g.save(&big_secrets(10)).unwrap();
        g.fail_invalidation = true;
        let extra = g.extra(1).unwrap();
        extra.set_secret(b"sir").unwrap();
        extra
            .get_credential()
            .downcast_ref::<keyring::mock::MockCredential>()
            .unwrap()
            .set_error(keyring::Error::NoStorageAccess("hata".into()));
        assert!(!g.delete());
        assert!(matches!(g.base.get_secret(), Err(keyring::Error::NoEntry)));
        assert!(!g.suppressed);
    }

    #[test]
    fn failed_chunk_write_keeps_the_active_layout() {
        let st = SecretStore::new(entry());
        let old = big_secrets(4500);
        st.lock().save(&old).unwrap();
        let mut g = st.lock();
        g.extra(EXTRA_COUNT + 2)
            .unwrap()
            .get_credential()
            .downcast_ref::<keyring::mock::MockCredential>()
            .unwrap()
            .set_error(keyring::Error::NoStorageAccess("hata".into()));
        assert!(matches!(g.save(&big_secrets(6000)), Err(SaveError::Failed)));
        assert_eq!(g.load(), old);
        assert!(matches!(
            g.extra(EXTRA_COUNT + 1).unwrap().get_secret(),
            Err(keyring::Error::NoEntry)
        ));
        let new = big_secrets(5000);
        g.save(&new).unwrap();
        assert!(g.base.get_secret().unwrap().starts_with(b"FS2:"));
        assert_eq!(g.load(), new);
        g.extra(1).unwrap().set_secret(b"eski").unwrap();
        assert!(g.delete());
        assert!(
            g.extras
                .iter()
                .all(|e| matches!(e.get_secret(), Err(keyring::Error::NoEntry)))
        );
    }

    #[test]
    fn reads_a_released_fs1_record() {
        let st = SecretStore::new(entry());
        let old = big_secrets(CHUNK_BYTES + 10);
        let data = serde_json::to_vec(&old).unwrap();
        let mut g = st.lock();
        let mut base = b"FS1:2\n".to_vec();
        base.extend_from_slice(&data[..CHUNK_BYTES]);
        g.base.set_secret(&base).unwrap();
        g.extra(1)
            .unwrap()
            .set_secret(&data[CHUNK_BYTES..])
            .unwrap();
        assert_eq!(g.load(), old);
    }

    #[tokio::test]
    async fn oversized_cookie_does_not_write_or_roll_back() {
        let (_dir, yt) = yt_with(BOTH);
        yt.secrets.lock().fail_base_writes = true;
        let err = yt
            .store_cookie(&CommitGate::default(), async {
                Ok(validated(&"x".repeat(MAX_CHUNKS * CHUNK_BYTES)))
            })
            .await
            .unwrap_err();
        assert_eq!(err, save_err(&SaveError::TooLarge));
        assert_eq!(stored_cookie(&yt), "SAPISID=eski");
    }

    #[tokio::test]
    async fn invalid_prepared_client_leaves_the_old_session_writable() {
        let (_dir, yt) = yt_with(BOTH);
        let old = yt.session();
        let result = yt
            .store_cookie(&CommitGate::default(), async { Ok(Value::Bool(false)) })
            .await;
        assert!(result.is_err());
        assert_eq!(stored_cookie(&yt), "SAPISID=eski");
        assert!(!old.ended());
    }

    #[tokio::test]
    async fn loss_before_login_is_reported_once() {
        for web in [false, true] {
            let (_dir, yt) = yt_with(BOTH);
            let old = yt.session();
            yt.secrets.lock().fail_base_writes = true;
            yt.guard(async {
                old.storage.write(BOTH);
                Ok(())
            })
            .await
            .unwrap();
            assert!(old.ended());
            assert_eq!(yt.capabilities(), AccountCaps::default());
            assert!(yt.secrets.refresh().is_empty());

            let result = if web {
                yt.store_cookie(&CommitGate::default(), async { Ok(validated("yeni")) })
                    .await
            } else {
                set_pending_code(&yt);
                yt.finish_login_cancellable(std::future::ready(())).await
            };
            assert_eq!(result.unwrap_err().message, SESSION_LOST);
            assert!(!yt.session().ended());
            let next = yt
                .finish_login_cancellable(std::future::ready(()))
                .await
                .unwrap_err();
            assert_eq!(next.kind, ErrorKind::Auth);
        }
    }

    fn set_pending_code(yt: &YtMusic) {
        *yt.pending_login.lock().unwrap() = Some(Arc::new(
            serde_json::from_value(serde_json::json!({
                "device_code": "d", "user_code": "u", "expires_in": 60,
                "interval": 5, "verification_url": "https://www.google.com/device"
            }))
            .unwrap(),
        ));
    }

    #[tokio::test]
    async fn a_dropped_cookie_signs_out_even_if_the_entry_cannot_be_deleted() {
        let (_dir, yt) = yt_with(WEB);
        assert!(yt.capabilities().library);
        yt.secrets.lock().fail_base_deletes = true;
        yt.session().rp.user_auth_remove_cookie().await.unwrap();
        assert_eq!(yt.capabilities(), AccountCaps::default());
        assert!(yt.secrets.refresh().is_empty());
    }

    #[tokio::test]
    async fn failed_base_restore_signs_out_the_live_client_and_store() {
        let (_dir, yt) = yt_with(BOTH);
        let old = yt.session().storage;
        yt.secrets.lock().fail_base_writes = true;
        let err = yt
            .store_cookie(&CommitGate::default(), async { Ok(validated("yeni")) })
            .await
            .unwrap_err();
        assert_eq!(err.message, SESSION_LOST);
        old.write(BOTH);
        assert!(yt.secrets.refresh().is_empty());
        assert_eq!(yt.capabilities(), AccountCaps::default());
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
        fail_next(&yt.secrets.lock().base);
    }

    fn fail_next(entry: &keyring::Entry) {
        entry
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
        let storage = yt.session().storage;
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
