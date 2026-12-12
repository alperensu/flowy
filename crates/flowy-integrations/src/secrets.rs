//! Gizli değerler (belirteç, gizli anahtar, oturum anahtarı) yalnızca işletim sistemi
//! anahtar deposunda durur. Değerler günlüğe, hata metnine veya duruma girmez.

use std::collections::HashMap;
use std::sync::Mutex;

/// Anahtar deposu servis adı (flowy-ytmusic ile aynı).
pub const KEYRING_SERVICE: &str = "Flowy";
pub const ACCOUNT_LISTENBRAINZ: &str = "listenbrainz";
pub const ACCOUNT_LASTFM_SECRET: &str = "lastfm-secret";
pub const ACCOUNT_LASTFM_SESSION: &str = "lastfm-session";

pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Option<String>;
    fn set(&self, account: &str, value: &str) -> Result<(), String>;
    fn delete(&self, account: &str);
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

    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        keyring::Entry::new(KEYRING_SERVICE, account)
            .and_then(|e| e.set_password(value))
            .map_err(|_| "Anahtar deposuna yazılamadı".to_string())
    }

    fn delete(&self, account: &str) {
        if let Ok(e) = keyring::Entry::new(KEYRING_SERVICE, account) {
            let _ = e.delete_credential();
        }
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
