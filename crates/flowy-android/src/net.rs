use jni::{
    JavaVM,
    objects::{GlobalRef, JClass, JObject, JValue},
};

pub fn init(activity_ptr: *mut std::ffi::c_void) {
    if let Err(e) = setup(activity_ptr) {
        log::warn!("Ağ köprüsü kurulamadı: {e}");
    }
}

fn setup(activity_ptr: *mut std::ffi::c_void) -> jni::errors::Result<()> {
    let context = ndk_context::android_context();
    let vm = unsafe { JavaVM::from_raw(context.vm().cast()) }?;
    let class: GlobalRef = {
        let mut env = vm.attach_current_thread()?;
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
        let class = env
            .call_method(
                loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[JValue::Object(&name)],
            )?
            .l()?;
        env.new_global_ref(class)?
    };
    flowy_app::pages::settings::install_metered_query(Box::new(move || {
        let Ok(mut env) = vm.attach_current_thread() else {
            return true;
        };
        let cls = unsafe { JClass::from_raw(class.as_obj().as_raw()) };
        let result = env
            .call_static_method(&cls, "metered", "()Z", &[])
            .and_then(|v| v.z());
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
            return true;
        }
        result.unwrap_or(true)
    }));
    Ok(())
}
