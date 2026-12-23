//! Dar JNI köprüsü: Rust çalar durumu → Kotlin `MediaBridge.update`, Kotlin komutları → aynı
//! denetleyici (`flowy_app::android_media`). Çalma Rust'ta kalır.

use std::sync::OnceLock;

use flowy_app::android_media::{MediaCommand, MediaSnapshot, command, set_sink};
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jint, jlong, jstring};
use jni::{JNIEnv, JavaVM};

struct Bridge {
    vm: JavaVM,
    class: GlobalRef,
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

/// `android_main` iş parçacığından, Slint kurulduktan sonra çağrılır: `MediaBridge` sınıfını
/// uygulamanın sınıf yükleyicisinden bulur, uygulama bağlamını verir ve durum akışını bağlar.
pub fn init(activity: *mut std::ffi::c_void) {
    if let Err(e) = try_init(activity) {
        log::error!("medya köprüsü kurulamadı: {e}");
    }
}

fn try_init(activity_ptr: *mut std::ffi::c_void) -> Result<(), String> {
    if BRIDGE.get().is_some() {
        // Etkinlik yeniden yaratıldı: yalnız yeni bağlamı ilet.
        return rebind(activity_ptr);
    }
    let ctx = ndk_context::android_context();
    // SAFETY: ndk-context, android-activity'nin verdiği geçerli JavaVM işaretçisini tutar.
    let vm = unsafe { JavaVM::from_raw(ctx.vm().cast()) }.map_err(|e| e.to_string())?;
    let class = {
        let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
        // SAFETY: android-activity'nin verdiği, etkinlik yaşadıkça geçerli Activity başvurusu.
        let activity = unsafe { JObject::from_raw(activity_ptr.cast()) };
        let loader = env
            .call_method(
                &activity,
                "getClassLoader",
                "()Ljava/lang/ClassLoader;",
                &[],
            )
            .and_then(|v| v.l())
            .map_err(|e| e.to_string())?;
        let name = env
            .new_string("app.flowy.MediaBridge")
            .map_err(|e| e.to_string())?;
        let cls = env
            .call_method(
                &loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[(&name).into()],
            )
            .and_then(|v| v.l())
            .map_err(|e| e.to_string())?;
        let global = env.new_global_ref(&cls).map_err(|e| e.to_string())?;
        // Yerel müzik (SAF) köprüsü: aynı sınıf yükleyiciden, yerel yöntemi açıkça kaydederek.
        let saf_name = env
            .new_string("app.flowy.SafBridge")
            .map_err(|e| e.to_string())?;
        let saf_cls = env
            .call_method(
                &loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[(&saf_name).into()],
            )
            .and_then(|v| v.l())
            .map_err(|e| e.to_string())?;
        let saf_global = env.new_global_ref(&saf_cls).map_err(|e| e.to_string())?;
        let saf_reg = env.new_local_ref(&saf_cls).map_err(|e| e.to_string())?;
        env.register_native_methods(
            JClass::from(saf_reg),
            &[jni::NativeMethod {
                name: "nativeFolderPicked".into(),
                sig: "(Ljava/lang/String;)V".into(),
                fn_ptr: crate::saf::Java_app_flowy_SafBridge_nativeFolderPicked
                    as *mut std::ffi::c_void,
            }],
        )
        .map_err(|e| e.to_string())?;
        // SAFETY: aynı süreçteki geçerli JavaVM işaretçisi.
        let saf_vm =
            unsafe { JavaVM::from_raw(vm.get_java_vm_pointer()) }.map_err(|e| e.to_string())?;
        crate::saf::install(saf_vm, saf_global);
        // Kalıcı gizli depo (keyring arka ucu): çekirdek başlamadan önce kurulmalı.
        if let Err(e) = crate::secrets::setup(&mut env, &vm, &loader) {
            crate::media::clear_pending(&mut env);
            log::warn!("gizli depo köprüsü kurulamadı: {e}");
        }
        // Pano, tarayıcı, paylaşım sayfası, dokunsal geri bildirim, belge seçici.
        if let Err(e) = crate::platform::setup(&mut env, &vm, &loader) {
            crate::media::clear_pending(&mut env);
            log::warn!("sistem köprüleri kurulamadı: {e}");
        }
        // Uygulama içi güncelleyici köprüsü: başarısızlık çalmayı etkilemez.
        if let Err(e) = crate::update::setup(&mut env, &vm, &loader) {
            crate::media::clear_pending(&mut env);
            log::warn!("güncelleme köprüsü kurulamadı: {e}");
        }
        // QR eşleşme tarayıcısı köprüsü: başarısızlık çalmayı etkilemez.
        if let Err(e) = crate::qr::setup(&mut env, &vm, &loader) {
            crate::media::clear_pending(&mut env);
            log::warn!("QR tarayıcı köprüsü kurulamadı: {e}");
        }
        // NativeActivity kitaplığı bu sınıf yükleyicisine System.loadLibrary ile kaydedilmediği
        // için ada göre arama başarısız olur; yerel yöntemi açıkça kaydet.
        let reg_cls = env.new_local_ref(&cls).map_err(|e| e.to_string())?;
        env.register_native_methods(
            JClass::from(reg_cls),
            &[
                jni::NativeMethod {
                    name: "nativeCommand".into(),
                    sig: "(IJ)V".into(),
                    fn_ptr: Java_app_flowy_MediaBridge_nativeCommand as *mut std::ffi::c_void,
                },
                jni::NativeMethod {
                    name: "nativeIncoming".into(),
                    sig: "(Ljava/lang/String;Z)V".into(),
                    fn_ptr: Java_app_flowy_MediaBridge_nativeIncoming as *mut std::ffi::c_void,
                },
                // Widget/bildirim/oturum Kaydet düğmesi (Dalga 2). Ada göre arama burada da
                // çalışmadığı için açıkça kaydedilir.
                jni::NativeMethod {
                    name: "nativeLike".into(),
                    sig: "(Ljava/lang/String;Z)V".into(),
                    fn_ptr: Java_app_flowy_MediaBridge_nativeLike as *mut std::ffi::c_void,
                },
                jni::NativeMethod {
                    name: "nativeService".into(),
                    sig: "(Z)V".into(),
                    fn_ptr: Java_app_flowy_MediaBridge_nativeService as *mut std::ffi::c_void,
                },
                // Android Auto göz atma ağacı (MediaLibraryService).
                jni::NativeMethod {
                    name: "nativeBrowse".into(),
                    sig: "(Ljava/lang/String;)Ljava/lang/String;".into(),
                    fn_ptr: Java_app_flowy_MediaBridge_nativeBrowse as *mut std::ffi::c_void,
                },
                jni::NativeMethod {
                    name: "nativePlayItem".into(),
                    sig: "(Ljava/lang/String;)Z".into(),
                    fn_ptr: Java_app_flowy_MediaBridge_nativePlayItem as *mut std::ffi::c_void,
                },
            ],
        )
        .map_err(|e| e.to_string())?;
        env.call_static_method(
            JClass::from(cls),
            "init",
            "(Landroid/content/Context;)V",
            &[JValue::Object(&activity)],
        )
        .map_err(|e| e.to_string())?;
        global
    };
    let _ = BRIDGE.set(Bridge { vm, class });
    set_sink(Box::new(push));
    log::info!("medya köprüsü hazır");
    // Bağlam artık hazır: istenmişse gizli depo öz sınaması.
    crate::platform::cleanup_stale_docs();
    #[cfg(debug_assertions)]
    {
        crate::secrets::self_test_if_requested();
        crate::platform::self_test_if_requested();
    }
    Ok(())
}

/// Bekleyen Java özel durumu varsa (ayrıntısı günlüğe yazılmadan) temizler; varsa `true`.
/// JNI'de bekleyen özel durumla başka çağrı yapmak tanımsızdır (CheckJNI çöker).
pub(crate) fn clear_pending(env: &mut JNIEnv) -> bool {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
        true
    } else {
        false
    }
}

fn rebind(activity_ptr: *mut std::ffi::c_void) -> Result<(), String> {
    let b = BRIDGE.get().ok_or("köprü yok")?;
    let mut env = b.vm.attach_current_thread().map_err(|e| e.to_string())?;
    // SAFETY: yukarıdakiyle aynı.
    let activity = unsafe { JObject::from_raw(activity_ptr.cast()) };
    let cls = unsafe { JClass::from_raw(b.class.as_obj().as_raw()) };
    env.call_static_method(
        &cls,
        "init",
        "(Landroid/content/Context;)V",
        &[JValue::Object(&activity)],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Çekirdek olay iş parçacığından çağrılır.
fn push(s: &MediaSnapshot) {
    let Some(b) = BRIDGE.get() else { return };
    let Ok(mut env) = b.vm.attach_current_thread_permanently() else {
        return;
    };
    let res = env.with_local_frame(16, |env| -> jni::errors::Result<()> {
        let key = env.new_string(&s.key)?;
        let title = env.new_string(&s.title)?;
        let artist = env.new_string(&s.artist)?;
        let album = env.new_string(&s.album)?;
        let art = env.new_string(&s.art_url)?;
        // SAFETY: genel başvuru bir `Class`; yerel çerçevede yalnız ödünç görünüm.
        let cls = unsafe { JClass::from_raw(b.class.as_obj().as_raw()) };
        env.call_static_method(
            &cls,
            "update",
            "(ZLjava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;JJZZZZJ)V",
            &[
                JValue::Bool(s.has_track as u8),
                JValue::Object(&key),
                JValue::Object(&title),
                JValue::Object(&artist),
                JValue::Object(&album),
                JValue::Object(&art),
                JValue::Long(s.duration_ms),
                JValue::Long(s.position_ms),
                JValue::Bool(s.playing as u8),
                JValue::Bool(s.has_next as u8),
                JValue::Bool(s.has_prev as u8),
                JValue::Bool(s.liked as u8),
                JValue::Long(s.seq as i64),
            ],
        )?;
        Ok(())
    });
    if let Err(e) = res {
        log::warn!("medya durumu iletilemedi: {e}");
        let _ = env.exception_clear();
    }
}

/// Kotlin `MediaBridge.nativeService(alive)`: ön plan hizmeti oluştu/yok oldu.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_MediaBridge_nativeService(
    _env: JNIEnv,
    _class: JClass,
    alive: jni::sys::jboolean,
) {
    log::info!("medya hizmeti: {}", alive != 0);
    flowy_app::android_media::service_alive(alive != 0);
}

/// Kotlin `MediaBridge.nativeCommand(cmd, arg)`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_MediaBridge_nativeCommand(
    _env: JNIEnv,
    _class: JClass,
    cmd: jint,
    arg: jlong,
) {
    log::info!("medya komutu: {cmd} ({arg})");
    let c = match cmd {
        1 => MediaCommand::Play,
        2 => MediaCommand::Pause,
        3 => MediaCommand::Next,
        4 => MediaCommand::Prev,
        5 => MediaCommand::Seek(arg.max(0) as u64),
        6 => MediaCommand::Stop,
        7 => MediaCommand::Duck(arg != 0),
        _ => return,
    };
    command(c);
}

/// Araçtan gelen kimlik metni (`null`/bozuk ise `None`; uzunluk üst sınırı Rust tarafında).
fn read_id(env: &mut JNIEnv, s: JObject) -> Option<String> {
    if s.is_null() {
        return None;
    }
    match env.get_string(&JString::from(s)) {
        Ok(v) => Some(String::from(v)),
        Err(_) => {
            clear_pending(env);
            None
        }
    }
}

/// Kotlin `MediaBridge.nativeBrowse(parent)`: çocukların JSON dizisi; çekirdek yoksa
/// `auto_browse::OFFLINE`, üst kimlik bilinmiyorsa `null`. Depo okuması çağıranın (arka plan)
/// iş parçacığında yapılır. Panik JNI sınırını geçmez: yakalanır ve `null` döner.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_MediaBridge_nativeBrowse(
    mut env: JNIEnv,
    _class: JClass,
    parent: JObject,
) -> jstring {
    let run = std::panic::AssertUnwindSafe(|| {
        let Some(parent) = read_id(&mut env, parent) else {
            return std::ptr::null_mut();
        };
        match flowy_app::auto_browse::browse(&parent) {
            Some(json) => match env.new_string(json) {
                Ok(s) => s.into_raw(),
                Err(_) => {
                    clear_pending(&mut env);
                    std::ptr::null_mut()
                }
            },
            None => std::ptr::null_mut(),
        }
    });
    std::panic::catch_unwind(run).unwrap_or_else(|_| {
        log::warn!("araç göz atma isteği panikledi");
        std::ptr::null_mut()
    })
}

/// Kotlin `MediaBridge.nativePlayItem(mediaId)`: seçilen öğenin klasörü o öğeden çalar. Panik
/// JNI sınırını geçmez: yakalanır ve `false` döner.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_MediaBridge_nativePlayItem(
    mut env: JNIEnv,
    _class: JClass,
    media_id: JObject,
) -> jboolean {
    let run = std::panic::AssertUnwindSafe(|| {
        let Some(id) = read_id(&mut env, media_id) else {
            return false;
        };
        let ok = flowy_app::auto_browse::play(&id);
        log::info!("araç seçimi çalındı: {ok}");
        ok
    });
    std::panic::catch_unwind(run).unwrap_or_else(|_| {
        log::warn!("araç seçimi panikledi");
        false
    }) as jboolean
}

/// Kotlin `MediaBridge.nativeLike(key, liked)`: widget/bildirim/oturum kaydet isteği; hedef parça
/// anahtarı ve istenen durum Rust'ta çalan parçaya karşı doğrulanır.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_MediaBridge_nativeLike(
    mut env: JNIEnv,
    _class: JClass,
    key: jni::objects::JString,
    liked: jni::sys::jboolean,
) {
    // Panik JNI sınırını geçmez: yakalanır ve kaydedilir; bekleyen istisna her durumda temizlenir.
    let run = std::panic::AssertUnwindSafe(|| {
        if let Ok(key) = env.get_string(&key) {
            let key: String = key.into();
            command(MediaCommand::SetLike {
                key,
                liked: liked != 0,
            });
        }
    });
    if std::panic::catch_unwind(run).is_err() {
        log::warn!("kaydet isteği panikledi");
    }
    clear_pending(&mut env);
}

/// Yalnız metin/URI, başka Intent veya dosya aktarılmaz.
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_flowy_MediaBridge_nativeIncoming(
    mut env: JNIEnv,
    _class: JClass,
    raw: jni::objects::JString,
    shared: jni::sys::jboolean,
) {
    // Panik JNI sınırını geçmez: yakalanır ve kaydedilir; bekleyen istisna her durumda temizlenir.
    let run = std::panic::AssertUnwindSafe(|| {
        if let Ok(value) = env.get_string(&raw) {
            let value: String = value.into();
            flowy_app::android_entry::incoming_link(&value, shared != 0);
        }
    });
    if std::panic::catch_unwind(run).is_err() {
        log::warn!("gelen bağlantı işlenirken panik oldu");
    }
    clear_pending(&mut env);
}
