//! İlk erişimde Secret Service yoksa tüm hesaplar bu süreçte ortak bir bellek deposu kullanır.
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
enum Store {
    First,
    Persistent,
    Temporary(HashMap<Name, Vec<u8>>),
}
static STORE: Mutex<Store> = Mutex::new(Store::First);

fn service_absent() -> bool {
    const SERVICE: &str = "org.freedesktop.secrets";
    let Ok(bus) = zbus::blocking::Connection::session() else {
        return false;
    };
    let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(&bus) else {
        return false;
    };
    matches!(
        dbus.name_has_owner(SERVICE.try_into().expect("D-Bus adı")),
        Ok(false)
    ) && dbus
        .list_activatable_names()
        .is_ok_and(|names| !names.iter().any(|name| name.as_str() == SERVICE))
}

struct Builder;
struct Entry {
    name: Name,
    system: Box<Credential>,
    store: &'static Mutex<Store>,
    absent: fn() -> bool,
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
            store: &STORE,
            absent: service_absent,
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
        temporary: impl FnOnce(&mut HashMap<Name, Vec<u8>>, &Credential) -> Result<T>,
    ) -> Result<T> {
        // Bölünmüş kayıtlar aynı depoya gider. Belirsiz bir yanıt da kalıcı kipi seçer.
        let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*store, Store::First) {
            if (self.absent)() {
                *store = Store::Temporary(HashMap::new());
                if std::ptr::eq(self.store, &STORE) {
                    TEMPORARY.store(true, Ordering::Release);
                    crate::bridge::post(|sh| sh.show_toast(crate::i18n::t(NOTICE)));
                }
            } else {
                *store = Store::Persistent;
            }
        }
        match &mut *store {
            Store::Temporary(memory) => temporary(memory, self.system.as_ref()),
            _ => persistent(self.system.as_ref()),
        }
    }
}

pub const NOTICE: &str =
    "Güvenli anahtar deposuna erişilemiyor. Flowy’yi kapatınca oturumun sona erecek.";

impl CredentialApi for Entry {
    fn set_secret(&self, bytes: &[u8]) -> Result<()> {
        self.access(
            |entry| entry.set_secret(bytes),
            |memory, _| {
                memory.insert(self.name.clone(), bytes.to_vec());
                Ok(())
            },
        )
    }

    fn get_secret(&self) -> Result<Vec<u8>> {
        self.access(
            |entry| entry.get_secret(),
            |memory, _| memory.get(&self.name).cloned().ok_or(Error::NoEntry),
        )
    }

    fn delete_credential(&self) -> Result<()> {
        self.access(
            |entry| entry.delete_credential(),
            |memory, system| {
                // Boş bellek, kalıcı kaydın silindiğini kanıtlamaz.
                if memory.remove(&self.name).is_some() {
                    Ok(())
                } else {
                    system.delete_credential()
                }
            },
        )
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(AtomicBool);

    impl CredentialApi for Fake {
        fn set_secret(&self, _: &[u8]) -> Result<()> {
            Err(Error::NoStorageAccess(
                std::io::Error::other("locked").into(),
            ))
        }
        fn get_secret(&self) -> Result<Vec<u8>> {
            if self.0.swap(false, Ordering::Relaxed) {
                Ok(vec![1])
            } else {
                Err(Error::NoStorageAccess(
                    std::io::Error::other("locked").into(),
                ))
            }
        }
        fn delete_credential(&self) -> Result<()> {
            Err(Error::PlatformFailure(
                std::io::Error::other("offline").into(),
            ))
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn entry(absent: fn() -> bool) -> Entry {
        Entry {
            name: (None, "test".into(), "user".into()),
            system: Box::new(Fake(AtomicBool::new(true))),
            store: Box::leak(Box::new(Mutex::new(Store::First))),
            absent,
        }
    }

    #[test]
    fn persistent_errors_survive_a_successful_read() {
        let e = entry(|| false);
        assert_eq!(e.get_secret().unwrap(), [1]);
        assert!(matches!(e.get_secret(), Err(Error::NoStorageAccess(_))));
        assert!(matches!(
            e.delete_credential(),
            Err(Error::PlatformFailure(_))
        ));
    }

    #[test]
    fn only_absence_at_first_access_selects_memory() {
        let e = entry(|| true);
        assert!(matches!(e.get_secret(), Err(Error::NoEntry)));
        assert!(matches!(
            e.delete_credential(),
            Err(Error::PlatformFailure(_))
        ));
        e.set_secret(b"test").unwrap();
        assert_eq!(e.get_secret().unwrap(), b"test");
        e.delete_credential().unwrap();

        let locked = entry(|| false);
        assert!(matches!(
            locked.set_secret(b"test"),
            Err(Error::NoStorageAccess(_))
        ));
        assert!(matches!(
            locked.delete_credential(),
            Err(Error::PlatformFailure(_))
        ));
    }
}
