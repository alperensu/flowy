//! Uygulama içi güncelleyici köprüsü: `flowy_app::android_update::Platform`'u Kotlin
//! `UpdateBridge` ile karşılar (ABI, izin, imza denetimi, PackageInstaller oturumu).

use std::path::Path;
use std::sync::{Arc, OnceLock};

use flowy_app::android_update::{ApkCheck, Platform, on_install_status, set_platform};
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};

struct Update {
    vm: JavaVM,
    class: GlobalRef,
}

static UPDATE: OnceLock<()> = OnceLock::new();

/// `UpdateBridge` sınıfını bağlar ve platformu güncelleyiciye verir (bir kez).
pub fn install(vm: JavaVM, class: GlobalRef) {
    if UPDATE.set(()).is_err() {
        return;
    }
    set_platform(Arc::new(Update { vm, class }));
    log::info!("güncelleme köprüsü hazır");
}

impl Update {
    fn call<R>(&self, f: impl FnOnce(&mut JNIEnv, &JClass) -> jni::errors::Result<R>) -> Option<R> {
        let mut env = self.vm.attach_current_thread().ok()?;
        // SAFETY: genel başvuru bir `Class`; yalnız ödünç görünüm.
        let cls = unsafe { JClass::from_raw(self.class.as_obj().as_raw()) };
        let out = env.with_local_frame(32, |env| f(env, &cls));
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_describe();
            let _ = env.exception_clear();
            return None;
        }
        out.ok()
    }

    fn string(&self, name: &str) -> String {
        self.call(|env, cls| {
            let obj = env
                .call_static_method(cls, name, "()Ljava/lang/String;", &[])?
                .l()?;
            if obj.is_null() {
                return Ok(String::new());
            }
            Ok(env.get_string(&JString::from(obj))?.into())
        })
        .unwrap_or_default()
    }

    fn flag(&self, name: &str) -> bool {
        self.call(|env, cls| env.call_static_method(cls, name, "()Z", &[])?.z())
            .unwrap_or(false)
    }
}

impl Platform for Update {
    fn abi(&self) -> String {
        self.string("abi")
    }

    fn version_name(&self) -> String {
        self.string("versionName")
    }

    fn can_install(&self) -> bool {
        self.flag("canInstall")
    }

    fn open_install_settings(&self) -> bool {
        self.flag("openInstallSettings")
    }

    fn verify_apk(&self, path: &Path) -> Result<String, ApkCheck> {
        self.call(|env, cls| {
            let p = env.new_string(path.to_string_lossy())?;
            let version = env.new_object_array(1, "java/lang/String", JObject::null())?;
            let code = env
                .call_static_method(
                    cls,
                    "verify",
                    "(Ljava/lang/String;[Ljava/lang/String;)I",
                    &[JValue::Object(&p), JValue::Object(&version)],
                )?
                .i()?;
            Ok(match code {
                0 => {
                    let name = env.get_object_array_element(&version, 0)?;
                    if name.is_null() {
                        return Ok(Err(ApkCheck::Unreadable));
                    }
                    Ok(env.get_string(&JString::from(name))?.into())
                }
                2 => Err(ApkCheck::WrongPackage),
                3 => Err(ApkCheck::WrongSignature),
                4 => Err(ApkCheck::NotNewer),
                5 => Err(ApkCheck::SignatureUnreadable),
                _ => Err(ApkCheck::Unreadable),
            })
        })
        .unwrap_or(Err(ApkCheck::Unreadable))
    }

    fn install(&self, path: &Path, title: &str, text: &str) -> Result<i32, String> {
        let out = self
            .call(|env, cls| {
                let p = env.new_string(path.to_string_lossy())?;
                let ti = env.new_string(title)?;
                let te = env.new_string(text)?;
                let obj = env
                    .call_static_method(
                        cls,
                        "install",
                        "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                        &[
                            JValue::Object(&p),
                            JValue::Object(&ti),
                            JValue::Object(&te),
                        ],
                    )?
                    .l()?;
                if obj.is_null() {
                    return Ok(String::new());
                }
                let s: String = env.get_string(&JString::from(obj))?.into();
                Ok(s)
            })
            .ok_or_else(|| "JNI çağrısı başarısız".to_string())?;
        // Kotlin: başarıda `ok:<oturum kimliği>`, aksi hâlde hata iletisi.
        match out
            .strip_prefix("ok:")
            .and_then(|id| id.parse::<i32>().ok())
        {
            Some(id) => Ok(id),
            None => Err(out),
        }
    }

    fn download_notice(&self, percent: i32, text: &str) {
        let _ = self.call(|env, cls| {
            let t = env.new_string(text)?;
            env.call_static_method(
                cls,
                "downloadNotice",
                "(ILjava/lang/String;)V",
                &[JValue::Int(percent), JValue::Object(&t)],
            )?;
            Ok(())
        });
    }
}

/// Kotlin `UpdateBridge.nativeInstallStatus(code, session)`: kurulum oturumunun sonucu.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_UpdateBridge_nativeInstallStatus(
    _env: JNIEnv,
    _class: JClass,
    code: jni::sys::jint,
    session: jni::sys::jint,
) {
    log::info!("kurulum durumu: {code} (oturum {session})");
    on_install_status(code, session);
}

/// Sınıf yükleyiciden `UpdateBridge`'i bulur, yerel yöntemini kaydeder ve köprüyü kurar.
pub fn setup(env: &mut JNIEnv, vm: &JavaVM, loader: &JObject) -> Result<(), String> {
    let name = env
        .new_string("app.flowy.UpdateBridge")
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
    let global = env.new_global_ref(&cls).map_err(|e| e.to_string())?;
    let reg = env.new_local_ref(&cls).map_err(|e| e.to_string())?;
    env.register_native_methods(
        JClass::from(reg),
        &[jni::NativeMethod {
            name: "nativeInstallStatus".into(),
            sig: "(II)V".into(),
            fn_ptr: Java_app_flowy_UpdateBridge_nativeInstallStatus as *mut std::ffi::c_void,
        }],
    )
    .map_err(|e| e.to_string())?;
    // SAFETY: aynı süreçteki geçerli JavaVM işaretçisi.
    let vm2 = unsafe { JavaVM::from_raw(vm.get_java_vm_pointer()) }.map_err(|e| e.to_string())?;
    install(vm2, global);
    Ok(())
}
