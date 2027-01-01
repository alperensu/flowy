//! Sistem köprüleri (pano, tarayıcı, paylaşım sayfası, dokunsal geri bildirim, belge seçici):
//! `flowy_app::android_platform::Platform`'u Kotlin `PlatformBridge`/`DocBridge` ile karşılar.
//! Metinler ve adresler günlüğe yazılmaz; yalnız sonuç türü yazılır.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use flowy_app::android_platform::{DocPick, HapticKind, Platform, set_platform};
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};

type Done = Box<dyn FnOnce(DocPick) + Send>;

struct Plat {
    vm: JavaVM,
    bridge: GlobalRef,
    docs: GlobalRef,
}

static PENDING: Mutex<Option<Done>> = Mutex::new(None);
static PLAT: OnceLock<()> = OnceLock::new();
static PLAT_REF: OnceLock<Arc<Plat>> = OnceLock::new();

impl Plat {
    /// Çağıran iş parçacığını bağlar; `class` üzerinde `f`'yi yerel çerçevede çalıştırır.
    /// Java özel durumu `false`/`None` sonucuna çevrilir (günlüğe yalnız tanım yazılır).
    fn run<R>(
        &self,
        class: &GlobalRef,
        f: impl FnOnce(&mut JNIEnv, &JClass) -> jni::errors::Result<R>,
    ) -> Option<R> {
        let mut env = self.vm.attach_current_thread().ok()?;
        // SAFETY: genel başvuru bir `Class`; yalnız ödünç görünüm.
        let cls = unsafe { JClass::from_raw(class.as_obj().as_raw()) };
        let out = env.with_local_frame(16, |env| f(env, &cls));
        // Bekleyen Java özel durumu her yolda temizlenir; `exception_describe` ÇAĞRILMAZ (metin ya
        // da adres içeren özel durum iletisi günlüğe sızmasın).
        if crate::media::clear_pending(&mut env) {
            return None;
        }
        out.ok()
    }

    fn string_to_bool(&self, name: &str, text: &str) -> bool {
        self.run(&self.bridge, |env, cls| {
            let s = env.new_string(text)?;
            env.call_static_method(cls, name, "(Ljava/lang/String;)Z", &[JValue::Object(&s)])?
                .z()
        })
        .unwrap_or(false)
    }

    fn copy(&self, text: &str, sensitive: bool) -> bool {
        self.run(&self.bridge, |env, cls| {
            let s = env.new_string(text)?;
            env.call_static_method(
                cls,
                "copyText",
                "(Ljava/lang/String;Z)Z",
                &[JValue::Object(&s), JValue::Bool(sensitive.into())],
            )?
            .z()
        })
        .unwrap_or(false)
    }
}

impl Platform for Plat {
    fn copy_text(&self, text: &str, sensitive: bool) -> bool {
        self.copy(text, sensitive)
    }

    fn open_url(&self, url: &str) -> bool {
        self.string_to_bool("openUrl", url)
    }

    fn share_text(&self, text: &str) -> bool {
        self.string_to_bool("shareText", text)
    }

    fn share_image(&self, path: &std::path::Path) -> bool {
        // Yol günlüğe yazılmaz; Kotlin yolu yeniden denetler (yalnız önbellekteki share/).
        path.to_str()
            .is_some_and(|p| self.string_to_bool("shareImage", p))
    }

    fn save_image(&self, path: &std::path::Path) -> bool {
        // Kotlin yolu yeniden denetler; galeriye kopyalama Kotlin'dedir (MediaStore).
        path.to_str()
            .is_some_and(|p| self.string_to_bool("saveImage", p))
    }

    fn haptic(&self, kind: HapticKind) {
        let code = match kind {
            HapticKind::Click => 0,
            HapticKind::LongPress => 1,
        };
        let _ = self.run(&self.bridge, |env, cls| {
            env.call_static_method(cls, "haptic", "(I)V", &[JValue::Int(code)])?;
            Ok(())
        });
    }

    fn animators_enabled(&self) -> bool {
        // Köprü okunamazsa animasyon açık sayılır.
        self.run(&self.bridge, |env, cls| {
            env.call_static_method(cls, "animatorsEnabled", "()Z", &[])?
                .z()
        })
        .unwrap_or(true)
    }

    fn power_saving(&self) -> bool {
        // An unreadable bridge counts as not saving.
        self.run(&self.bridge, |env, cls| {
            env.call_static_method(cls, "powerSaving", "()Z", &[])?.z()
        })
        .unwrap_or(false)
    }

    fn set_system_bars(&self, top_light: bool, bottom_light: bool) {
        let _ = self.run(&self.bridge, |env, cls| {
            env.call_static_method(
                cls,
                "setSystemBars",
                "(ZZ)V",
                &[
                    JValue::Bool(top_light.into()),
                    JValue::Bool(bottom_light.into()),
                ],
            )?;
            Ok(())
        });
    }

    fn pick_document(&self, done: Done) -> bool {
        // Tek bekleyen seçici: doluysa mevcut geri çağrı ezilmez, yeni istek reddedilir.
        {
            let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
            if pending.is_some() {
                return false;
            }
            *pending = Some(done);
        }
        let opened = self
            .run(&self.docs, |env, cls| {
                env.call_static_method(cls, "pick", "()Z", &[])?.z()
            })
            .unwrap_or(false);
        if !opened {
            PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        opened
    }
}

/// Kotlin `DocBridge.nativeDocPicked(code, path)`: 0 seçildi, 1 vazgeçildi, 2 başarısız.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_DocBridge_nativeDocPicked(
    mut env: JNIEnv,
    _class: JClass,
    code: jni::sys::jint,
    path: JObject,
) {
    let pick = match code {
        0 if !path.is_null() => match env.get_string(&JString::from(path)) {
            Ok(p) => DocPick::Picked(PathBuf::from(String::from(p))),
            Err(_) => {
                crate::media::clear_pending(&mut env);
                DocPick::Failed
            }
        },
        0 | 2 => DocPick::Failed,
        _ => DocPick::Cancelled,
    };
    log::info!(
        "belge seçici sonucu: {}",
        match &pick {
            DocPick::Picked(_) => "seçildi",
            DocPick::Cancelled => "vazgeçildi",
            DocPick::Failed => "başarısız",
        }
    );
    let Some(done) = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    // Geri çağrı (büyük ZIP açma, JSON ayrıştırma) Android ana iş parçacığını TUTMASIN: ayrı
    // iş parçacığında çalışır, `nativeDocPicked` hemen döner ve `DocActivity` kapanır.
    let slot = Arc::new(Mutex::new(Some((done, pick))));
    let worker = slot.clone();
    let spawned = std::thread::Builder::new()
        .name("flowy-doc-done".into())
        .spawn(move || {
            if let Some((done, pick)) = worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
                done(pick);
            }
        });
    if spawned.is_err() {
        // İş parçacığı açılamadı: sonucu yutmamak için burada çalıştır.
        if let Some((done, pick)) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            done(pick);
        }
    }
}

fn load_class(env: &mut JNIEnv, loader: &JObject, name: &str) -> Result<GlobalRef, String> {
    let n = env.new_string(name).map_err(|e| e.to_string())?;
    let cls = env
        .call_method(
            loader,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[(&n).into()],
        )
        .and_then(|v| v.l())
        .map_err(|e| e.to_string())?;
    env.new_global_ref(&cls).map_err(|e| e.to_string())
}

/// Süreç başında, `MediaBridge.init` SONRASI çağrılır (bağlam hazır): önceki oturumdan kalan belge
/// içe aktarma kopyalarını (Spotify verisi) önbellekten siler.
pub fn cleanup_stale_docs() {
    let Some(plat) = PLAT_REF.get() else {
        return;
    };
    let _ = plat.run(&plat.docs, |env, cls| {
        env.call_static_method(cls, "clear", "()V", &[])?;
        Ok(())
    });
}

/// Hata ayıklama: `filesDir/platform-selftest` işareti varsa (yalnız `adb run-as` koyabilir)
/// sahte değerlerle köprüleri sırayla dener ve yalnız sonuçları günlüğe yazar. Bağlam hazır
/// olduktan sonra çağrılır; arayüzü bloklamamak için ayrı iş parçacığında koşar.
#[cfg(debug_assertions)]
pub fn self_test_if_requested() {
    let Some(p) = flowy_app::android_platform::platform() else {
        return;
    };
    let Some(plat) = PLAT_REF.get() else { return };
    let asked = plat
        .run(&plat.bridge, |env, cls| {
            env.call_static_method(cls, "takeSelfTestMarker", "()Z", &[])?
                .z()
        })
        .unwrap_or(false);
    if !asked {
        return;
    }
    let mismatches = plat
        .run(&plat.bridge, |env, cls| {
            env.call_static_method(cls, "selfTestUrlRules", "()I", &[])?
                .i()
        })
        .unwrap_or(-2);
    log::info!("öz sınama: Kotlin adres kuralı uyuşmayan={mismatches}");
    let _ = std::thread::Builder::new()
        .name("flowy-platform-selftest".into())
        .spawn(move || {
            use flowy_app::android_platform as ap;
            std::thread::sleep(std::time::Duration::from_secs(5));
            log::info!("öz sınama: pano={}", ap::copy_text("flowy-selftest-pano"));
            log::info!(
                "öz sınama: gizli pano={}",
                ap::copy_text_sensitive("flowy-selftest-gizli")
            );
            p.haptic(HapticKind::Click);
            p.haptic(HapticKind::LongPress);
            for bad in [
                "file:///sdcard/x",
                "content://media/x",
                "intent://x#Intent;end",
                "javascript:alert(1)",
            ] {
                log::info!("öz sınama: kötü adres reddi={}", !ap::open_url(bad));
            }
            log::info!(
                "öz sınama: tarayıcı={}",
                ap::open_url("https://example.com/flowy-selftest")
            );
            std::thread::sleep(std::time::Duration::from_secs(6));
            log::info!(
                "öz sınama: paylaşım sayfası={}",
                ap::share_text(
                    "Flowy öz sınama bağlantısı https://music.youtube.com/watch?v=dQw4w9WgXcQ"
                )
            );
        });
}

/// `android_main` iş parçacığından: `PlatformBridge` ve `DocBridge` sınıflarını yükler, yerel
/// yöntemi kaydeder ve köprüyü kurar. Uygulama bağlamı bu noktada HENÜZ yoktur (`MediaBridge.init`
/// sonra çalışır): eski seçim kopyalarını silmek için bağlam hazır olunca [cleanup_stale_docs].
pub fn setup(env: &mut JNIEnv, vm: &JavaVM, loader: &JObject) -> Result<(), String> {
    let r = setup_inner(env, vm, loader);
    if r.is_err() {
        // Başarısız JNI çağrısından kalan Java özel durumu sonraki köprüleri bozmasın.
        crate::media::clear_pending(env);
    }
    r
}

fn setup_inner(env: &mut JNIEnv, vm: &JavaVM, loader: &JObject) -> Result<(), String> {
    if PLAT.get().is_some() {
        return Ok(());
    }
    let bridge = load_class(env, loader, "app.flowy.PlatformBridge")?;
    let docs = load_class(env, loader, "app.flowy.DocBridge")?;
    let reg = env
        .new_local_ref(docs.as_obj())
        .map_err(|e| e.to_string())?;
    env.register_native_methods(
        JClass::from(reg),
        &[jni::NativeMethod {
            name: "nativeDocPicked".into(),
            sig: "(ILjava/lang/String;)V".into(),
            fn_ptr: Java_app_flowy_DocBridge_nativeDocPicked as *mut std::ffi::c_void,
        }],
    )
    .map_err(|e| e.to_string())?;
    // SAFETY: aynı süreçteki geçerli JavaVM işaretçisi.
    let vm2 = unsafe { JavaVM::from_raw(vm.get_java_vm_pointer()) }.map_err(|e| e.to_string())?;
    let plat = Arc::new(Plat {
        vm: vm2,
        bridge,
        docs: docs.clone(),
    });
    if PLAT.set(()).is_ok() {
        let _ = PLAT_REF.set(plat.clone());
        set_platform(plat);
        log::info!("sistem köprüleri hazır");
    }
    Ok(())
}
