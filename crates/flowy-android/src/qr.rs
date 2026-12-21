//! QR tarayıcı köprüsü: `flowy_app::android_qr::Scanner`'ı Kotlin `QrBridge` ile karşılar.
//! Ekran açılırken bekleyen tek bir sonuç işleyicisi tutulur; Kotlin `nativeScanResult` ile
//! sonucu tam bir kez bildirir. Okunan metin güvenilmezdir ve burada günlüğe yazılmaz.

use std::sync::{Arc, Mutex, OnceLock};

use flowy_app::android_qr::{ScanLabels, ScanOutcome, Scanner, set_scanner};
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};

type Done = Box<dyn FnOnce(ScanOutcome) + Send>;

struct Qr {
    vm: JavaVM,
    class: GlobalRef,
}

static PENDING: Mutex<Option<Done>> = Mutex::new(None);
static QR: OnceLock<()> = OnceLock::new();

/// `QrBridge` sınıfını bağlar ve tarayıcıyı uygulamaya verir (bir kez).
pub fn install(vm: JavaVM, class: GlobalRef) {
    if QR.set(()).is_err() {
        return;
    }
    set_scanner(Arc::new(Qr { vm, class }));
    log::info!("QR tarayıcı köprüsü hazır");
}

impl Scanner for Qr {
    fn scan(&self, labels: &ScanLabels, done: Done) -> bool {
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(done);
        let opened = (|| -> jni::errors::Result<bool> {
            let mut env = self.vm.attach_current_thread()?;
            // SAFETY: genel başvuru bir `Class`; yalnız ödünç görünüm.
            let cls = unsafe { JClass::from_raw(self.class.as_obj().as_raw()) };
            let out = env.with_local_frame(16, |env| {
                let hint = env.new_string(&labels.hint)?;
                let cancel = env.new_string(&labels.cancel)?;
                env.call_static_method(
                    &cls,
                    "scan",
                    "(Ljava/lang/String;Ljava/lang/String;)Z",
                    &[JValue::Object(&hint), JValue::Object(&cancel)],
                )?
                .z()
            });
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_describe();
                let _ = env.exception_clear();
                return Ok(false);
            }
            out
        })()
        .unwrap_or(false);
        if !opened {
            PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        opened
    }
}

/// Kotlin `QrBridge.nativeScanResult(code, text)`: 0 metin, 1 vazgeçildi, 2 izin yok, 3 yok.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_QrBridge_nativeScanResult(
    mut env: JNIEnv,
    _class: JClass,
    code: jni::sys::jint,
    text: JObject,
) {
    let outcome = match code {
        0 if !text.is_null() => match env.get_string(&JString::from(text)) {
            // Uzunluk ve içerik doğrulaması Rust uygulamasındadır (`validate_scanned`).
            Ok(s) => ScanOutcome::Text(s.into()),
            Err(_) => ScanOutcome::Unavailable,
        },
        0 => ScanOutcome::Cancelled,
        2 => ScanOutcome::PermissionDenied,
        3 => ScanOutcome::Unavailable,
        _ => ScanOutcome::Cancelled,
    };
    // Metin gizli kod içerebilir: yalnız sonucun türü günlüğe yazılır.
    log::info!(
        "QR ekranı sonucu: {}",
        match &outcome {
            ScanOutcome::Text(_) => "metin",
            ScanOutcome::Cancelled => "vazgeçildi",
            ScanOutcome::PermissionDenied => "izin yok",
            ScanOutcome::Unavailable => "yok",
        }
    );
    if let Some(done) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take() {
        done(outcome);
    }
}

/// `android_main` iş parçacığından: `QrBridge` sınıfını yükler, yerel yöntemi kaydeder ve kurar.
pub fn setup(env: &mut JNIEnv, vm: &JavaVM, loader: &JObject) -> Result<(), String> {
    let name = env
        .new_string("app.flowy.QrBridge")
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
            name: "nativeScanResult".into(),
            sig: "(ILjava/lang/String;)V".into(),
            fn_ptr: Java_app_flowy_QrBridge_nativeScanResult as *mut std::ffi::c_void,
        }],
    )
    .map_err(|e| e.to_string())?;
    // SAFETY: aynı süreçteki geçerli JavaVM işaretçisi.
    let vm2 = unsafe { JavaVM::from_raw(vm.get_java_vm_pointer()) }.map_err(|e| e.to_string())?;
    install(vm2, global);
    Ok(())
}
