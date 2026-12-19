//! Flowy Android girişi: NativeActivity `android_main` ve Slint Android arka ucu.
#![cfg(target_os = "android")]

#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("flowy"),
    );
    log::info!("Flowy Android iskeleti başlıyor");
    slint::android::init(app.clone()).expect("Slint Android arka ucu başlatılamadı");
    let files_dir = app.internal_data_path().expect("filesDir yok");
    let cache_dir = files_dir.parent().map(|p| p.join("cache")).unwrap_or_else(|| files_dir.join("cache"));
    let _ = std::fs::create_dir_all(&cache_dir);
    flowy_app::android_entry::run(flowy_app::android_entry::AndroidPaths { files_dir, cache_dir });
}
