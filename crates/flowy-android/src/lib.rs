//! Flowy Android girişi: NativeActivity `android_main` ve Slint Android arka ucu.
#![cfg(target_os = "android")]

mod media;
mod net;
mod platform;
mod qr;
mod saf;
mod secrets;
mod update;

#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("flowy"),
    );
    log::info!("Flowy Android iskeleti başlıyor");
    slint::android::init(app.clone()).expect("Slint Android arka ucu başlatılamadı");
    media::init(app.activity_as_ptr());
    net::init(app.activity_as_ptr());
    let files_dir = app.internal_data_path().expect("filesDir yok");
    let cache_dir = files_dir
        .parent()
        .map(|p| p.join("cache"))
        .unwrap_or_else(|| files_dir.join("cache"));
    let _ = std::fs::create_dir_all(&cache_dir);
    let cfg = app.config();
    let language = cfg.language().unwrap_or_default();
    let country = cfg.country().unwrap_or_default();
    let locale = if country.is_empty() {
        language
    } else {
        format!("{language}-{country}")
    };
    log::info!("cihaz dili: {locale}");
    let locales = if locale.is_empty() {
        Vec::new()
    } else {
        vec![locale]
    };
    flowy_app::android_entry::run(flowy_app::android_entry::AndroidPaths {
        files_dir,
        cache_dir,
        locales,
        country: Some(country).filter(|c| !c.is_empty()),
    });
}
