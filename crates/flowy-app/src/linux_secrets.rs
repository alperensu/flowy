//! Secret Service erişilemezse tüm hesaplar bu süreçte ortak bir bellek deposu kullanır.
use keyring::credential::{Credential, CredentialApi, CredentialBuilderApi};
use keyring::{Error, Result};
use std::{
    any::Any,
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

type Name = (Option<String>, String, String);
static TEMPORARY: AtomicBool = AtomicBool::new(false);
static MEMORY: Mutex<Option<HashMap<Name, Vec<u8>>>> = Mutex::new(None);

struct Builder;
struct Entry {
    name: Name,
    system: Box<Credential>,
}

pub fn install() {
    keyring::set_default_credential_builder(Box::new(Builder));
}

pub fn temporary() -> bool {
    TEMPORARY.load(Ordering::Acquire)
}

impl CredentialBuilderApi for Builder {
    fn build(&self, target: Option<&str>, service: &str, user: &str) -> Result<Box<Credential>> {
        let system =
            keyring::secret_service::default_credential_builder().build(target, service, user)?;
        Ok(Box::new(Entry {
            name: (target.map(str::to_owned), service.into(), user.into()),
            system,
        }))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Entry {
    fn access<T>(
        &self,
        persistent: impl FnOnce(&Credential) -> Result<T>,
        temporary: impl FnOnce(&mut HashMap<Name, Vec<u8>>) -> Result<T>,
    ) -> Result<T> {
        // Bölünmüş kayıtlar aynı depoya gider. Geçici kipten oturum ortasında geri dönülmez.
        let mut memory = MEMORY.lock().unwrap_or_else(|e| e.into_inner());
        if memory.is_none() {
            match persistent(self.system.as_ref()) {
                Err(Error::NoStorageAccess(_) | Error::PlatformFailure(_)) => {
                    *memory = Some(HashMap::new());
                    TEMPORARY.store(true, Ordering::Release);
                    crate::bridge::post(|sh| sh.show_toast(crate::i18n::t(NOTICE)));
                }
                result => return result,
            }
        }
        temporary(memory.as_mut().expect("geçici depo"))
    }
}

pub const NOTICE: &str =
    "Güvenli anahtar deposuna erişilemiyor. Flowy’yi kapatınca oturumun sona erecek.";

impl CredentialApi for Entry {
    fn set_secret(&self, bytes: &[u8]) -> Result<()> {
        self.access(
            |entry| entry.set_secret(bytes),
            |memory| {
                memory.insert(self.name.clone(), bytes.to_vec());
                Ok(())
            },
        )
    }

    fn get_secret(&self) -> Result<Vec<u8>> {
        self.access(
            |entry| entry.get_secret(),
            |memory| memory.get(&self.name).cloned().ok_or(Error::NoEntry),
        )
    }

    fn delete_credential(&self) -> Result<()> {
        self.access(
            |entry| entry.delete_credential(),
            |memory| memory.remove(&self.name).map(|_| ()).ok_or(Error::NoEntry),
        )
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
