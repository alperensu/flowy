//! SAF sağlayıcısı: flowy-local'in `DocProvider` arayüzünü Kotlin `SafBridge` ile karşılar
//! (ContentResolver). Dosyalar ayrı sahipli tanıtıcı (fd) olarak gelir.

use std::fs::File;
use std::os::fd::FromRawFd;
use std::sync::{Arc, Mutex, OnceLock};

use flowy_local::saf::{DocEntry, DocError, DocProvider, set_provider};
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};

type PickDone = Box<dyn FnOnce(Option<String>) + Send>;

struct Saf {
    vm: JavaVM,
    class: GlobalRef,
}

static PENDING: Mutex<Option<PickDone>> = Mutex::new(None);
static SAF: OnceLock<()> = OnceLock::new();

/// `SafBridge` sınıfını bağlar ve sağlayıcıyı flowy-local'e enjekte eder (bir kez).
pub fn install(vm: JavaVM, class: GlobalRef) {
    if SAF.set(()).is_err() {
        return;
    }
    set_provider(Arc::new(Saf { vm, class }));
    log::info!("SAF sağlayıcısı hazır");
}

impl Saf {
    /// Çağıran iş parçacığını bağlar ve yerel çerçevede `f`'yi çalıştırır.
    fn call<R>(
        &self,
        f: impl FnOnce(&mut JNIEnv, &JClass) -> jni::errors::Result<R>,
    ) -> Result<R, DocError> {
        let mut env = self
            .vm
            .attach_current_thread()
            .map_err(|e| DocError::Other(e.to_string()))?;
        // SAFETY: genel başvuru bir `Class`; yalnız ödünç görünüm.
        let cls = unsafe { JClass::from_raw(self.class.as_obj().as_raw()) };
        let out = env.with_local_frame(32, |env| f(env, &cls));
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
            return Err(DocError::Other("Java özel durumu".into()));
        }
        out.map_err(|e| DocError::Other(e.to_string()))
    }

    fn string_call(
        &self,
        name: &str,
        sig: &str,
        args: &[&str],
    ) -> Result<Option<String>, DocError> {
        self.call(|env, cls| {
            let js: Vec<JString> = args
                .iter()
                .map(|a| env.new_string(a))
                .collect::<Result<_, _>>()?;
            let vals: Vec<JValue> = js.iter().map(|j| JValue::Object(j)).collect();
            let obj = env.call_static_method(cls, name, sig, &vals)?.l()?;
            if obj.is_null() {
                return Ok(None);
            }
            let s: String = env.get_string(&JString::from(obj))?.into();
            Ok(Some(s))
        })
    }
}

impl DocProvider for Saf {
    fn root_name(&self, root: &str) -> Option<String> {
        self.string_call(
            "rootName",
            "(Ljava/lang/String;)Ljava/lang/String;",
            &[root],
        )
        .ok()
        .flatten()
        .filter(|n| !n.trim().is_empty())
    }

    fn root_status(&self, root: &str) -> Result<(), DocError> {
        let code = self.call(|env, cls| {
            let r = env.new_string(root)?;
            env.call_static_method(
                cls,
                "rootStatus",
                "(Ljava/lang/String;)I",
                &[JValue::Object(&r)],
            )?
            .i()
        })?;
        match code {
            0 => Ok(()),
            1 => Err(DocError::PermissionLost),
            _ => Err(DocError::NotFound),
        }
    }

    fn list(&self, root: &str, dir_id: &str) -> Result<Vec<DocEntry>, DocError> {
        let text = self
            .string_call(
                "list",
                "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                &[root, dir_id],
            )?
            .ok_or(DocError::NotFound)?;
        let mut lines = text.lines();
        match lines.next() {
            Some("OK") => {}
            Some("PERM") => return Err(DocError::PermissionLost),
            Some("NOTFOUND") => return Err(DocError::NotFound),
            _ => return Err(DocError::Other("listeleme başarısız".into())),
        }
        let mut out = Vec::new();
        for line in lines {
            let mut f = line.split('\t');
            let (Some(kind), Some(id), Some(name), Some(size), Some(mtime)) =
                (f.next(), f.next(), f.next(), f.next(), f.next())
            else {
                continue;
            };
            out.push(DocEntry {
                id: id.to_string(),
                name: name.to_string(),
                is_dir: kind == "d",
                size: size.parse().unwrap_or(0),
                mtime_ms: mtime.parse().unwrap_or(0),
            });
        }
        Ok(out)
    }

    fn open(&self, root: &str, doc_id: &str) -> Result<File, DocError> {
        let fd = self.call(|env, cls| {
            let r = env.new_string(root)?;
            let p = env.new_string(doc_id)?;
            env.call_static_method(
                cls,
                "open",
                "(Ljava/lang/String;Ljava/lang/String;)I",
                &[JValue::Object(&r), JValue::Object(&p)],
            )?
            .i()
        })?;
        match fd {
            // SAFETY: Kotlin `detachFd` tanıtıcının sahipliğini bize bırakır; başka sahibi yok.
            fd if fd >= 0 => Ok(unsafe { File::from_raw_fd(fd) }),
            -1 => Err(DocError::NotFound),
            -2 => Err(DocError::PermissionLost),
            _ => Err(DocError::Other("dosya açılamadı".into())),
        }
    }

    fn release(&self, root: &str) {
        let _ = self.call(|env, cls| {
            let r = env.new_string(root)?;
            env.call_static_method(
                cls,
                "release",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&r)],
            )?;
            Ok(())
        });
    }

    fn pick_folder(&self, done: PickDone) -> bool {
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(done);
        let ok = self
            .call(|env, cls| env.call_static_method(cls, "pick", "()Z", &[])?.z())
            .unwrap_or(false);
        if !ok {
            PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        ok
    }
}

/// Kotlin `SafBridge.nativeFolderPicked(uri)`: seçim bitti (iptalde `null`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_SafBridge_nativeFolderPicked(
    mut env: JNIEnv,
    _class: JClass,
    uri: JObject,
) {
    let uri = if uri.is_null() {
        None
    } else {
        env.get_string(&JString::from(uri)).ok().map(String::from)
    };
    log::info!("klasör seçici sonucu: {}", uri.is_some());
    if let Some(done) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take() {
        done(uri);
    }
}
