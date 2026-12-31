//! Gizli değerler (belirteç, gizli anahtar, oturum anahtarı) yalnızca işletim sistemi
//! anahtar deposunda durur. Değerler günlüğe, hata metnine veya duruma girmez.

use std::collections::HashMap;
use std::sync::Mutex;

/// Anahtar deposu servis adı (flowy-ytmusic ile aynı).
/// Deneme derlemesi (`FLOWY_DENEME` ile derlenir) kurulu Flowy'nin oturumlarına dokunmaz.
pub const KEYRING_SERVICE: &str = if option_env!("FLOWY_DENEME").is_some() {
    "Flowy Deneme"
} else {
    "Flowy"
};
pub const ACCOUNT_LISTENBRAINZ: &str = "listenbrainz";
pub const ACCOUNT_LASTFM_SECRET: &str = "lastfm-secret";
pub const ACCOUNT_LASTFM_SESSION: &str = "lastfm-session";

/// Anahtar deposu okuma hatası. İkisi de kaydın yok olduğu anlamına GELMEZ (bekleyen
/// işler silinmez); fark yalnızca yeniden deneme biçimidir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretError {
    /// Geçici (depo meşgul, servis yok): geri çekilmeyle yeniden denenir.
    Unavailable,
    /// Erişim reddedildi/kilitli: yeniden okumak işletim sistemi istemini yeniden
    /// açabilir. Kullanıcı ayarlardan bir işlem yapana (`refresh`/`set_*`/`clear_*`)
    /// kadar yeniden denenmez.
    Denied,
}

pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Option<String>;
    /// `Ok(None)`: kayıt yok. `Err`: depo okunamadı (bkz. [`SecretError`]).
    fn get_checked(&self, account: &str) -> Result<Option<String>, SecretError> {
        Ok(self.get(account))
    }
    fn set(&self, account: &str, value: &str) -> Result<(), String>;
    fn delete(&self, account: &str);
    fn delete_checked(&self, account: &str) -> Result<(), SecretError> {
        self.delete(account);
        Ok(())
    }
}

/// İşletim sistemi anahtar deposu.
pub struct KeyringSecrets;

impl SecretStore for KeyringSecrets {
    fn get(&self, account: &str) -> Option<String> {
        keyring::Entry::new(KEYRING_SERVICE, account)
            .ok()?
            .get_password()
            .ok()
            .filter(|s| !s.is_empty())
    }

    fn get_checked(&self, account: &str) -> Result<Option<String>, SecretError> {
        let e =
            keyring::Entry::new(KEYRING_SERVICE, account).map_err(|_| SecretError::Unavailable)?;
        match e.get_password() {
            Ok(p) => Ok(Some(p).filter(|s| !s.is_empty())),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(classify(&err)),
        }
    }

    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        keyring::Entry::new(KEYRING_SERVICE, account)
            .and_then(|e| e.set_password(value))
            .map_err(|_| "Anahtar deposuna yazılamadı".to_string())
    }

    #[cfg(target_os = "linux")]
    fn delete_checked(&self, account: &str) -> Result<(), SecretError> {
        let e =
            keyring::Entry::new(KEYRING_SERVICE, account).map_err(|_| SecretError::Unavailable)?;
        match e.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(classify(&err)),
        }
    }

    fn delete(&self, account: &str) {
        if let Ok(e) = keyring::Entry::new(KEYRING_SERVICE, account) {
            let _ = e.delete_credential();
        }
    }
}

/// Okuma hatasını sınıflandırır. Windows Kimlik Bilgisi Yöneticisi istem göstermez: hep
/// geçici. macOS'ta kullanıcının "Reddet"/iptal yanıtı (errSecUserCanceled,
/// errSecAuthFailed) `PlatformFailure` olarak gelir ve koddan ayırt edilemez; yeniden
/// okumak istemi yeniden açabileceğinden macOS'ta her hata ret sayılır. Linux Secret
/// Service'te kapatılan istem ve kilitli koleksiyon `NoStorageAccess` olur.
fn classify(err: &keyring::Error) -> SecretError {
    if cfg!(windows) {
        SecretError::Unavailable
    } else if cfg!(target_os = "macos") || matches!(err, keyring::Error::NoStorageAccess(_)) {
        SecretError::Denied
    } else {
        SecretError::Unavailable
    }
}

/// Bellek içi depo (testler).
#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<String, String>>);

impl SecretStore for MemorySecrets {
    fn get(&self, account: &str) -> Option<String> {
        self.0.lock().ok()?.get(account).cloned()
    }

    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        self.0
            .lock()
            .map_err(|_| "kilit".to_string())?
            .insert(account.into(), value.into());
        Ok(())
    }

    fn delete(&self, account: &str) {
        if let Ok(mut m) = self.0.lock() {
            m.remove(account);
        }
    }
}
