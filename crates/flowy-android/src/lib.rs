//! Flowy Android girişi: NativeActivity `android_main` ve Slint Android arka ucu.
#![cfg(target_os = "android")]

mod media;
mod net;
mod platform;
mod qr;
mod saf;
mod secrets;
mod update;

/// Yaşam döngüsü olayları (arayüz iş parçacığında): arka planda hareket durur.
fn on_poll_event(event: &slint::android::android_activity::PollEvent<'_>) {
    use flowy_app::android_platform::{Lifecycle, lifecycle};
    use slint::android::android_activity::{MainEvent, PollEvent};
    let state = match event {
        PollEvent::Main(MainEvent::Resume { .. }) => Lifecycle::Resumed,
        PollEvent::Main(MainEvent::Pause | MainEvent::Stop) => Lifecycle::Paused,
        PollEvent::Main(MainEvent::GainedFocus) => Lifecycle::Focused,
        _ => return,
    };
    lifecycle(state);
}

#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("flowy"),
    );
    log::info!("Flowy Android iskeleti başlıyor");
    slint::android::init_with_event_listener(app.clone(), on_poll_event)
        .expect("Slint Android arka ucu başlatılamadı");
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
