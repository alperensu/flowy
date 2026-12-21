//! Kalıcı gizli depo: `keyring` için Android Keystore arka ucu. YouTube Music OAuth çerezleri,
//! ListenBrainz belirteci ve Last.fm oturumu `keyring::Entry` üzerinden buraya gelir (uygulama
//! kodu değişmez). Değerleri Kotlin `SecretBridge` AES-256-GCM ile şifreler (anahtar
//! AndroidKeyStore'da, dışa aktarılamaz) ve uygulamaya özel `filesDir/secrets/` altında tutar.
//! Değerler ve girdi adları günlüğe yazılmaz.

use std::any::Any;
use std::sync::Arc;

use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
#[cfg(debug_assertions)]
use keyring::Entry;
use keyring::credential::{
    Credential, CredentialApi, CredentialBuilder, CredentialBuilderApi, CredentialPersistence,
};
use keyring::{Error, Result};

/// Servis/hesap adı için üst sınır (Kotlin tarafıyla aynı).
const MAX_NAME: usize = 512;
/// Tek değer için üst sınır (Kotlin tarafıyla aynı).
const MAX_VALUE: usize = 256 * 1024;

static STORE: std::sync::OnceLock<Arc<Store>> = std::sync::OnceLock::new();

struct Store {
    vm: JavaVM,
    class: GlobalRef,
}

#[derive(Debug)]
struct Fail(&'static str);
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Fail {}

fn platform(msg: &'static str) -> Error {
    Error::PlatformFailure(Box::new(Fail(msg)))
}

impl Store {
    /// Çağıran iş parçacığını bağlar; Java özel durumunu hataya çevirir (ayrıntı yok).
    fn call<R>(&self, f: impl FnOnce(&mut JNIEnv, &JClass) -> jni::errors::Result<R>) -> Result<R> {
        let mut env = self
            .vm
            .attach_current_thread()
            .map_err(|_| platform("JNI bağlanamadı"))?;
        // SAFETY: genel başvuru bir `Class`; yalnız ödünç görünüm.
        let cls = unsafe { JClass::from_raw(self.class.as_obj().as_raw()) };
        let out = env.with_local_frame(16, |env| f(env, &cls));
        // Özel durum metni değer içermez ama günlüğe de yazılmaz (`exception_describe` yok).
        if crate::media::clear_pending(&mut env) {
            return Err(platform("anahtar deposu hatası"));
        }
        out.map_err(|_| platform("JNI çağrısı başarısız"))
    }
}

struct AndroidCredential {
    store: Arc<Store>,
    service: String,
    account: String,
}

impl AndroidCredential {
    fn names<'a>(&self, env: &mut JNIEnv<'a>) -> jni::errors::Result<(JString<'a>, JString<'a>)> {
        Ok((
            env.new_string(&self.service)?,
            env.new_string(&self.account)?,
        ))
    }
}

impl CredentialApi for AndroidCredential {
    fn set_secret(&self, secret: &[u8]) -> Result<()> {
        if secret.len() > MAX_VALUE {
            return Err(Error::TooLong("secret".into(), MAX_VALUE as u32));
        }
        let ok = self.store.call(|env, cls| {
            let (s, a) = self.names(env)?;
            let v = env.byte_array_from_slice(secret)?;
            env.call_static_method(
                cls,
                "put",
                "(Ljava/lang/String;Ljava/lang/String;[B)Z",
                &[JValue::Object(&s), JValue::Object(&a), JValue::Object(&v)],
            )?
            .z()
        })?;
        if ok {
            Ok(())
        } else {
            Err(platform("yazılamadı"))
        }
    }

    fn get_secret(&self) -> Result<Vec<u8>> {
        let bytes = self.store.call(|env, cls| {
            let (s, a) = self.names(env)?;
            let obj = env
                .call_static_method(
                    cls,
                    "get",
                    "(Ljava/lang/String;Ljava/lang/String;)[B",
                    &[JValue::Object(&s), JValue::Object(&a)],
                )?
                .l()?;
            if obj.is_null() {
                return Ok(None);
            }
            let arr = JByteArray::from(obj);
            env.convert_byte_array(&arr).map(Some)
        })?;
        bytes.ok_or(Error::NoEntry)
    }

    fn delete_credential(&self) -> Result<()> {
        let code = self.store.call(|env, cls| {
            let (s, a) = self.names(env)?;
            env.call_static_method(
                cls,
                "delete",
                "(Ljava/lang/String;Ljava/lang/String;)I",
                &[JValue::Object(&s), JValue::Object(&a)],
            )?
            .i()
        })?;
        if code == 0 {
            Ok(())
        } else {
            Err(Error::NoEntry)
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl std::fmt::Debug for AndroidCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Ad değeri sızdırmaz; yalnız tür.
        f.write_str("AndroidCredential")
    }
}

struct AndroidBuilder {
    store: Arc<Store>,
}

impl CredentialBuilderApi for AndroidBuilder {
    fn build(&self, target: Option<&str>, service: &str, user: &str) -> Result<Box<Credential>> {
        if target.is_some() {
            return Err(Error::Invalid("target".into(), "desteklenmiyor".into()));
        }
        for (what, v) in [("service", service), ("user", user)] {
            if v.is_empty() {
                return Err(Error::Invalid(what.into(), "boş".into()));
            }
            if v.len() > MAX_NAME {
                return Err(Error::TooLong(what.into(), MAX_NAME as u32));
            }
            // NUL kimlikte belirsizliğe yol açmasın (Kotlin tarafı da reddeder).
            if v.contains('\0') {
                return Err(Error::Invalid(what.into(), "NUL içeremez".into()));
            }
        }
        Ok(Box::new(AndroidCredential {
            store: self.store.clone(),
            service: service.to_string(),
            account: user.to_string(),
        }))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn persistence(&self) -> CredentialPersistence {
        CredentialPersistence::UntilDelete
    }
}

impl std::fmt::Debug for AndroidBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AndroidBuilder")
    }
}

/// `android_main` iş parçacığından, uygulama çekirdeği başlamadan ÖNCE: `SecretBridge` sınıfını
/// yükler ve `keyring`'in varsayılan kimlik bilgisi oluşturucusu yapar.
pub fn setup(env: &mut JNIEnv, vm: &JavaVM, loader: &JObject) -> std::result::Result<(), String> {
    let r = setup_inner(env, vm, loader);
    if r.is_err() {
        // Başarısız JNI çağrısından kalan Java özel durumu sonraki köprüleri bozmasın.
        crate::media::clear_pending(env);
    }
    r
}

fn setup_inner(env: &mut JNIEnv, vm: &JavaVM, loader: &JObject) -> std::result::Result<(), String> {
    let name = env
        .new_string("app.flowy.SecretBridge")
        .map_err(|e| e.to_string())?;
    let cls = env
        .call_method(
            loader,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[(&name).into()],
        )
        .and_then(|v| v.l())
        .map_err(|e| e.to_string())?;
    let class = env.new_global_ref(&cls).map_err(|e| e.to_string())?;
    // SAFETY: aynı süreçteki geçerli JavaVM işaretçisi.
    let vm2 = unsafe { JavaVM::from_raw(vm.get_java_vm_pointer()) }.map_err(|e| e.to_string())?;
    let store = Arc::new(Store { vm: vm2, class });
    let builder: Box<CredentialBuilder> = Box::new(AndroidBuilder {
        store: store.clone(),
    });
    keyring::set_default_credential_builder(builder);
    let _ = STORE.set(store);
    log::info!("Android Keystore gizli deposu hazır");
    Ok(())
}

#[cfg(debug_assertions)]
/// Hata ayıklama: uygulama özel klasöründe `secret-selftest` işaret dosyası varsa (yalnız
/// `adb run-as` ile konabilir) sahte bir değerle yazma/okuma/üzerine yazma/silme turu yapar,
/// yalnız sonucu günlüğe yazar. Sahte değer gerçek bir gizli değil. Uygulama bağlamı hazır
/// olduktan sonra (medya köprüsü kurulunca) çağrılır.
pub fn self_test_if_requested() {
    let Some(store) = STORE.get() else { return };
    let requested = store
        .call(|env, cls| {
            env.call_static_method(cls, "takeSelfTestMarker", "()Z", &[])?
                .z()
        })
        .unwrap_or(false);
    if !requested {
        return;
    }
    // Kalıcılık: önceki sürecin bıraktığı sahte girdi bu süreçte okunabiliyor mu? Okunursa silinir;
    // yoksa bir sonraki sınama için bırakılır (sürece yayılan kalıcılık ve diskte düz metin
    // olmadığı `adb` ile elle doğrulanır).
    if let Ok(e) = Entry::new("Flowy-selftest", "persist") {
        match e.get_secret() {
            Ok(v) if v == PERSIST_DUMMY => {
                log::info!("gizli depo kalıcılık: önceki süreçten okundu=true");
                let _ = e.delete_credential();
            }
            _ => {
                log::info!("gizli depo kalıcılık: önceki süreçten okundu=false; bırakılıyor");
                let _ = e.set_secret(PERSIST_DUMMY);
            }
        }
    }
    let ok = round_trip().is_ok();
    log::info!(
        "gizli depo öz sınaması: {}",
        if ok { "TAMAM" } else { "BAŞARISIZ" }
    );
}

#[cfg(debug_assertions)]
const PERSIST_DUMMY: &[u8] = b"flowy-persist-dummy-PLAINTEXT-CHECK";

#[cfg(debug_assertions)]
fn round_trip() -> std::result::Result<(), String> {
    const DUMMY: &[u8] = b"flowy-selftest-dummy-value-0000";
    let e = Entry::new("Flowy-selftest", "dummy").map_err(|e| e.to_string())?;
    let _ = e.delete_credential();
    if !matches!(e.get_secret(), Err(Error::NoEntry)) {
        return Err("başlangıçta girdi var".into());
    }
    e.set_secret(DUMMY).map_err(|e| e.to_string())?;
    if e.get_secret().map_err(|e| e.to_string())? != DUMMY {
        return Err("okunan değer farklı".into());
    }
    e.set_secret(b"second").map_err(|e| e.to_string())?;
    if e.get_secret().map_err(|e| e.to_string())? != b"second" {
        return Err("üzerine yazma başarısız".into());
    }
    // Çok parçalı değer (büyük) de gidip gelir.
    let big = vec![7u8; 100 * 1024];
    e.set_secret(&big).map_err(|e| e.to_string())?;
    if e.get_secret().map_err(|e| e.to_string())? != big {
        return Err("büyük değer farklı".into());
    }
    // NUL'lu ad reddedilir (kimlik çakışması olmaz).
    if Entry::new("a\0b", "c").is_ok() || Entry::new("a", "b\0c").is_ok() {
        return Err("NUL'lu ad kabul edildi".into());
    }
    e.delete_credential().map_err(|e| e.to_string())?;
    if !matches!(e.get_secret(), Err(Error::NoEntry)) {
        return Err("silindikten sonra hâlâ var".into());
    }
    if !matches!(e.delete_credential(), Err(Error::NoEntry)) {
        return Err("ikinci silme NoEntry değil".into());
    }
    Ok(())
}
