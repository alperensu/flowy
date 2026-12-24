//! Ağ köprüsü: Kotlin `NetBridge.metered()` → çekirdeğin "tarifeli ağ mı" sorgusu. Sorgu sık
//! çağrılmaz (çekirdek sonucu birkaç saniye önbelleğe alır); yine de her çağrı yerel çerçeve
//! içinde çalışır, bekleyen Java istisnası temizlenir ve yanıt alınamazsa ağ tarifeli sayılır.

use std::sync::OnceLock;

use jni::{
    JavaVM,
    objects::{GlobalRef, JClass, JObject, JValue},
};

/// Köprü bir kez kurulur: etkinlik yeniden yaratılınca sorgu ve sınıf başvurusu aynı kalır.
static INSTALLED: OnceLock<()> = OnceLock::new();

pub fn init(activity_ptr: *mut std::ffi::c_void) {
    if INSTALLED.get().is_some() {
        return;
    }
    match setup(activity_ptr) {
        Ok(()) => {
            let _ = INSTALLED.set(());
        }
        Err(e) => log::warn!("Ağ köprüsü kurulamadı: {e}"),
    }
}

/// Bekleyen bir Java istisnası varsa günlüğe yazıp temizler (sonraki JNI çağrısı çökmesin).
fn clear_exception(env: &mut jni::JNIEnv) -> bool {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
        return true;
    }
    false
}

fn setup(activity_ptr: *mut std::ffi::c_void) -> jni::errors::Result<()> {
    if activity_ptr.is_null() {
        return Err(jni::errors::Error::NullPtr("activity"));
    }
    let context = ndk_context::android_context();
    // SAFETY: ndk-context, android-activity'nin verdiği geçerli JavaVM işaretçisini tutar.
    let vm = unsafe { JavaVM::from_raw(context.vm().cast()) }?;
    let class: GlobalRef = {
        let mut env = vm.attach_current_thread()?;
        let class = env.with_local_frame_returning_local(8, |env| {
            // SAFETY: yukarıda boş olmadığı denetlendi; etkinlik yaşadıkça geçerli başvuru.
            let activity = unsafe { JObject::from_raw(activity_ptr.cast()) };
            let loader = env
                .call_method(
                    &activity,
                    "getClassLoader",
                    "()Ljava/lang/ClassLoader;",
                    &[],
                )?
                .l()?;
            let name = env.new_string("app.flowy.NetBridge")?;
            env.call_method(
                loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[JValue::Object(&name)],
            )?
            .l()
        });
        let class = match class {
            Ok(c) => c,
            Err(e) => {
                clear_exception(&mut env);
                return Err(e);
            }
        };
        match env.new_global_ref(class) {
            Ok(g) => g,
            Err(e) => {
                clear_exception(&mut env);
                return Err(e);
            }
        }
    };
    // Network changes wake the waiting downloads at once (Kotlin calls
    // `nativeNetworkChanged`); without the listener they look again on their own timer.
    {
        let mut env = vm.attach_current_thread()?;
        let listened = env.with_local_frame(4, |env| {
            // SAFETY: global başvuru yukarıda kuruldu ve bu blok boyunca yaşar.
            let cls = unsafe { JClass::from_raw(class.as_obj().as_raw()) };
            // NativeActivity's library is not known to this class loader: a lookup by name fails
            // at the call, so the methods are registered before anything can call them.
            env.register_native_methods(
                &cls,
                &[
                    jni::NativeMethod {
                        name: "nativeNetworkChanged".into(),
                        sig: "()V".into(),
                        fn_ptr: Java_app_flowy_NetBridge_nativeNetworkChanged
                            as *mut std::ffi::c_void,
                    },
                    jni::NativeMethod {
                        name: "nativeNetworkBack".into(),
                        sig: "()V".into(),
                        fn_ptr: Java_app_flowy_NetBridge_nativeNetworkBack as *mut std::ffi::c_void,
                    },
                ],
            )?;
            env.call_static_method(&cls, "listen", "()V", &[])
                .map(|_| ())
        });
        if clear_exception(&mut env) || listened.is_err() {
            log::warn!("Ağ değişikliği dinleyicisi kurulamadı");
        }
    }
    flowy_app::pages::settings::install_metered_query(Box::new(move || {
        // Kalıcı bağlanma: iş parçacığı başına bir kez; her sorguda bağlan/ayrıl maliyeti yok.
        let Ok(mut env) = vm.attach_current_thread_permanently() else {
            return true;
        };
        let result = env.with_local_frame(4, |env| {
            // SAFETY: global başvuru bu kapanışla birlikte yaşar; yalnız ödünç alınan görünüm.
            let cls = unsafe { JClass::from_raw(class.as_obj().as_raw()) };
            env.call_static_method(&cls, "metered", "()Z", &[])
                .and_then(|v| v.z())
        });
        if clear_exception(&mut env) {
            return true;
        }
        result.unwrap_or(true)
    }));
    Ok(())
}

/// Kotlin `NetBridge.nativeNetworkChanged()`: the default network changed (metered or not).
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_NetBridge_nativeNetworkChanged(
    _env: jni::JNIEnv,
    _class: JClass,
) {
    flowy_app::pages::settings::network_changed();
}

/// Kotlin `NetBridge.nativeNetworkBack()`: the default network reaches the internet (again).
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_NetBridge_nativeNetworkBack(
    _env: jni::JNIEnv,
    _class: JClass,
) {
    flowy_app::pages::settings::network_back();
}
