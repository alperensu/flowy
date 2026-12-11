//! İsteğe bağlı YouTube Music hesabı: aygıt kodu girişi ve oturum belirteçlerinin
//! yalnızca işletim sistemi anahtar deposunda (keyring) saklanması.
//!
//! rustypipe OAuth belirtecini ve çerezini kendi önbellek JSON'una yazar. Bu modüldeki
//! [`KeyringStorage`] o JSON'u ikiye böler: gizli kısım (`oauth_token`, `auth_cookie`)
//! anahtar deposuna (servis "Flowy", hesap "ytmusic"), geri kalanı
//! `rustypipe_cache.json` dosyasına gider. Belirteç diske düz metin yazılmaz, günlüğe
//! veya hata metnine girmez, genel API'den dönmez.
//!
//! Çıkış veya hesap değişiminde uygulama ayrıca `Store::cache_clear()` çağırmalıdır
//! (önceki hesaba ait kişisel önbellek kalmasın).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rustypipe::cache::CacheStorage;
use serde_json::{Map, Value};
use url::Url;

use flowy_plugin_api::{ErrorKind, ProviderError, ProviderResult};

/// Anahtar deposu servis adı.
pub const KEYRING_SERVICE: &str = "Flowy";
/// Anahtar deposu hesap adı.
pub const KEYRING_ACCOUNT: &str = "ytmusic";
/// rustypipe önbellek dosyasının adı.
pub const CACHE_FILE: &str = "rustypipe_cache.json";

/// Önbellek JSON'unda gizli sayılan alanlar.
const SECRET_KEYS: [&str; 2] = ["oauth_token", "auth_cookie"];

/// Kullanıcıya gösterilecek aygıt kodu bilgisi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCode {
    pub user_code: String,
    /// Doğrulanmış (https, google.com / youtube.com) bağlantı; tarayıcıda açılabilir.
    pub verification_url: String,
    pub expires_in_s: u32,
}

/// Doğrulama bağlantısı https değilse veya sunucusu google.com / youtube.com (ya da alt
/// alanı) değilse hata verir. Dönen metin ayrıştırılmış, normalleşmiş bağlantıdır.
pub fn validate_verification_url(raw: &str) -> ProviderResult<String> {
    let bad = || ProviderError::new(ErrorKind::Auth, "doğrulama bağlantısı güvenli değil");
    let raw = raw.trim();
    // Sunucu kimliksiz gelirse ("google.com/device") https varsay.
    let candidate = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let url = Url::parse(&candidate).map_err(|_| bad())?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(bad());
    }
    if url.port().is_some_and(|p| p != 443) {
        return Err(bad());
    }
    let host = url.host_str().ok_or_else(bad)?.to_ascii_lowercase();
    let ok = ["google.com", "youtube.com"]
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")));
    if !ok {
        return Err(bad());
    }
    Ok(url.to_string())
}

/// Anahtar deposu girdisini tutar; gizli verinin yazma/okuma/silme yolu.
pub(crate) struct SecretStore {
    entry: keyring::Entry,
}

impl SecretStore {
    pub(crate) fn new(entry: keyring::Entry) -> Self {
        Self { entry }
    }

    /// Varsayılan (işletim sistemi) girdisi; servis "Flowy", hesap "ytmusic".
    pub(crate) fn system() -> ProviderResult<Self> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
            .map(Self::new)
            .map_err(|_| keyring_err())
    }

    /// Kayıtlı gizli alanlar; yoksa veya okunamazsa boş.
    fn load(&self) -> Map<String, Value> {
        let Ok(text) = self.entry.get_password() else {
            return Map::new();
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        }
    }

    /// Gizli alanları yazar. Boş küme girdiye dokunmaz: anahtar deposu geçici olarak
    /// okunamadığında oturum yanlışlıkla silinmesin; silme yalnız `delete` iledir.
    fn save(&self, secrets: &Map<String, Value>) -> bool {
        if secrets.is_empty() {
            return true;
        }
        let Ok(text) = serde_json::to_string(secrets) else {
            return false;
        };
        self.entry.set_password(&text).is_ok()
    }

    /// Girdiyi siler; zaten yoksa başarılı sayılır.
    pub(crate) fn delete(&self) -> bool {
        matches!(
            self.entry.delete_credential(),
            Ok(()) | Err(keyring::Error::NoEntry)
        )
    }

    /// Anahtar deposunda geçerli bir OAuth belirteci veya çerez var mı.
    pub(crate) fn has_session(&self) -> bool {
        let m = self.load();
        SECRET_KEYS
            .iter()
            .any(|k| m.get(*k).is_some_and(|v| !v.is_null()))
    }
}

fn keyring_err() -> ProviderError {
    ProviderError::new(
        ErrorKind::Other,
        "işletim sistemi anahtar deposuna erişilemedi",
    )
}

struct Inner {
    path: PathBuf,
    secrets: Arc<SecretStore>,
    /// Kapatılmış depolama hiçbir şey yazmaz (çıkıştan sonra gecikmiş yazmalar).
    closed: AtomicBool,
}

/// rustypipe önbelleğini böler: gizli alanlar anahtar deposuna, kalanı dosyaya.
#[derive(Clone)]
pub struct KeyringStorage(Arc<Inner>);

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

    /// Bu depolamanın sonraki yazmalarını durdurur.
    pub(crate) fn close(&self) {
        self.0.closed.store(true, Ordering::SeqCst);
    }

    fn write_file(&self, rest: &Value) {
        let Ok(text) = serde_json::to_string(rest) else {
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
        if self.0.closed.load(Ordering::SeqCst) {
            return;
        }
        let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(data) else {
            return;
        };
        let mut secrets = Map::new();
        for k in SECRET_KEYS {
            if let Some(v) = map.remove(k)
                && !v.is_null()
            {
                secrets.insert(k.to_string(), v);
            }
        }
        // Anahtar deposu yazılamazsa gizli veri yine de diske gitmez.
        self.0.secrets.save(&secrets);
        self.write_file(&Value::Object(map));
    }

    fn read(&self) -> Option<String> {
        let text = std::fs::read_to_string(&self.0.path).ok();
        let mut map = match text.as_deref().map(serde_json::from_str::<Value>) {
            Some(Ok(Value::Object(m))) => m,
            _ => Map::new(),
        };
        // Dosyada kalmış düz metin gizli veri (eski sürüm) anahtar deposuna taşınır.
        let mut legacy = Map::new();
        for k in SECRET_KEYS {
            if let Some(v) = map.remove(k)
                && !v.is_null()
            {
                legacy.insert(k.to_string(), v);
            }
        }
        let mut secrets = self.0.secrets.load();
        if !legacy.is_empty() {
            for (k, v) in legacy {
                secrets.entry(k).or_insert(v);
            }
            if self.0.secrets.save(&secrets) {
                self.write_file(&Value::Object(map.clone()));
            }
        }
        for (k, v) in secrets {
            if SECRET_KEYS.contains(&k.as_str()) {
                map.insert(k, v);
            }
        }
        if map.is_empty() {
            return None;
        }
        serde_json::to_string(&Value::Object(map)).ok()
    }
}

// ---------------------------------------------------------------------------
// YtMusic: giriş / çıkış / kütüphane
// ---------------------------------------------------------------------------

use std::time::Duration;

use flowy_plugin_api::{Playlist, PlaylistSummary, with_timeout};
use rustypipe::error::{AuthError, Error as RpError};

use crate::YtMusic;
use crate::mapping::{map_music_playlist, map_playlist_item};

const CODE_TIMEOUT: Duration = Duration::from_secs(15);
const REVOKE_TIMEOUT: Duration = Duration::from_secs(5);
const LIBRARY_TIMEOUT: Duration = Duration::from_secs(15);
const LIBRARY_LIMIT: usize = 200;

/// Giriş akışı hataları: sunucu metni (belirteç içerebilir) asla iletilmez.
fn login_err(e: &RpError) -> ProviderError {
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
fn library_err(e: &RpError) -> ProviderError {
    let mut pe = crate::mapping::map_error(e);
    pe.message = match pe.kind {
        ErrorKind::Auth => "YouTube Music oturumu gerekli veya geçersiz".to_string(),
        ErrorKind::Network => "ağ hatası".to_string(),
        ErrorKind::RateLimited => "çok fazla istek".to_string(),
        _ => "kütüphane okunamadı".to_string(),
    };
    pe
}

fn not_logged_in() -> ProviderError {
    ProviderError::new(ErrorKind::Auth, "oturum açılmamış")
}

impl YtMusic {
    /// Hesap bağlı mı (anahtar deposunda oturum var ve çıkış yapılmadı).
    pub fn is_logged_in(&self) -> bool {
        self.logged_in.load(Ordering::SeqCst)
    }

    /// Aygıt kodu akışını başlatır. Dönen bağlantı doğrulanmıştır (https, google.com /
    /// youtube.com); arayüz tarayıcıda açıp `user_code`'u gösterir, ardından
    /// [`YtMusic::finish_login`] çağrılır.
    pub async fn begin_login(&self) -> ProviderResult<DeviceCode> {
        let rp = self.rp_handle();
        let code = with_timeout(CODE_TIMEOUT, async {
            rp.user_auth_get_code().await.map_err(|e| login_err(&e))
        })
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
    /// deposuna yazılır. Anahtar deposuna yazılamazsa giriş geri alınır.
    pub async fn finish_login(&self) -> ProviderResult<()> {
        let code = self
            .pending_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| ProviderError::new(ErrorKind::Auth, "önce giriş başlatılmalı"))?;
        let rp = self.rp_handle();
        let wait = Duration::from_secs(u64::from(code.expires_in) + 5);
        let res = with_timeout(wait, async {
            rp.user_auth_wait_for_login(&code)
                .await
                .map_err(|e| login_err(&e))
        })
        .await;
        match res {
            Ok(()) => {}
            Err(e) => {
                if e.kind != ErrorKind::Network {
                    // Süre doldu / reddedildi: kod bir daha kullanılamaz.
                    self.pending_login
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take();
                }
                return Err(e);
            }
        }
        self.pending_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if !self.secrets.has_session() {
            // Belirteç güvenli depoya yazılamadı; diske düz metin yazmaktansa vazgeç.
            self.logout().await;
            return Err(ProviderError::new(
                ErrorKind::Other,
                "oturum güvenli depoya kaydedilemedi",
            ));
        }
        self.logged_in.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Oturumu kapatır: anahtar deposu girdisini siler, bellekteki belirteci atar
    /// (rustypipe örneği yenilenir) ve elden geldiğince sunucuda iptal eder. Uygulama
    /// ayrıca `Store::cache_clear()` çağırmalıdır (kişisel önbellek kalmasın).
    pub async fn logout(&self) {
        self.logged_in.store(false, Ordering::SeqCst);
        self.pending_login
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let old = self.rp_handle();
        // Sunucuda iptal en iyi çabayla; başarısızlık yerel çıkışı engellemez.
        let _ = tokio::time::timeout(REVOKE_TIMEOUT, old.user_auth_logout()).await;
        // Eski örneğin gecikmiş yazmaları belirteci geri koymasın.
        self.storage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .close();
        self.secrets.delete();
        let _ = self.replace_rustypipe();
    }

    /// Beğenilen şarkılar (salt okunur). Oturum yoksa `ErrorKind::Auth`.
    pub async fn liked_tracks(&self) -> ProviderResult<Playlist> {
        if !self.is_logged_in() {
            return Err(not_logged_in());
        }
        let q = self.query().authenticated();
        with_timeout(LIBRARY_TIMEOUT, async {
            let mut p = q.music_liked_tracks().await.map_err(|e| library_err(&e))?;
            let _ = p.tracks.extend_limit(&q, LIBRARY_LIMIT).await;
            Ok(map_music_playlist(&p, &p.tracks.items))
        })
        .await
    }

    /// Kütüphanedeki kayıtlı çalma listeleri (salt okunur). Oturum yoksa `Auth`.
    pub async fn library_playlists(&self) -> ProviderResult<Vec<PlaylistSummary>> {
        if !self.is_logged_in() {
            return Err(not_logged_in());
        }
        let q = self.query().authenticated();
        with_timeout(LIBRARY_TIMEOUT, async {
            let mut p = q
                .music_saved_playlists()
                .await
                .map_err(|e| library_err(&e))?;
            let _ = p.extend_limit(&q, LIBRARY_LIMIT).await;
            Ok(p.items.iter().map(map_playlist_item).collect())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn logout_deletes_keyring_entry() {
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        let dir = tempfile::tempdir().unwrap();
        let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).unwrap();
        entry
            .set_password(r#"{"oauth_token":{"access_token":"a","refresh_token":"r"}}"#)
            .unwrap();
        let yt = YtMusic::with_keyring_entry(dir.path(), entry).unwrap();
        assert!(yt.secrets.has_session());
        yt.logout().await;
        assert!(!yt.secrets.has_session());
        assert!(matches!(
            yt.secrets.entry.get_password(),
            Err(keyring::Error::NoEntry)
        ));
    }
}
