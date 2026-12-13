mod build_i18n;

fn main() {
    let translations = build_i18n::bundle();
    // Yalnız testlerin kullandığı başsız koşumlar (ui/test_harness.slint, ui/visual_harness.slint).
    // Ayrı dosyalar olarak derlenir ve yalnız testte `include!` ile alınır; üretim ikilisine girmez.
    // Slint'in `SLINT_INCLUDE_GENERATED` ayarı son derlemeye bakar, bu yüzden uygulama arayüzü
    // SONRA derlenir.
    println!("cargo:rustc-check-cfg=cfg(visual_harness)");
    if std::env::var("PROFILE").as_deref() != Ok("release") {
        slint_build::compile_with_config(
            "ui/test_harness.slint",
            slint_build::CompilerConfiguration::new()
                .with_style("fluent-dark".into())
                .with_debug_info(true),
        )
        .expect("Slint test koşumu derlenemedi");
        // Görsel testler yalnız koşum üretildiyse derlenir (`#![cfg(visual_harness)]`).
        println!("cargo:rustc-cfg=visual_harness");
        slint_build::compile_with_config(
            "ui/visual_harness.slint",
            slint_build::CompilerConfiguration::new()
                .with_bundled_translations(&translations)
                .with_default_translation_context(slint_build::DefaultTranslationContext::None)
                .with_style("fluent-dark".into())
                .with_debug_info(true),
        )
        .expect("Slint görsel koşumu derlenemedi");
    }
    slint_build::compile_with_config(
        "ui/app.slint",
        // Hata ayıklama kurulumunda öğe sorgulama (başsız arayüz testleri) için hata ayıklama bilgisi.
        slint_build::CompilerConfiguration::new()
            .with_bundled_translations(translations)
            .with_default_translation_context(slint_build::DefaultTranslationContext::None)
            .with_style("fluent-dark".into())
            .with_debug_info(std::env::var("PROFILE").as_deref() != Ok("release")),
    )
    .expect("Slint arayüzü derlenemedi");

    // Windows: exe simgesi (Gezgin, görev çubuğu, Alt+Tab). Kaynak: assets/brand/icon/flowy.ico.
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let ico = "../../assets/brand/icon/flowy.ico";
        println!("cargo:rerun-if-changed={ico}");
        let mut res = winresource::WindowsResource::new();
        res.set_icon(ico);
        // Sürüm bilgisi (VS_VERSIONINFO): güncelleyici ve sign-update.ps1 bunu okur.
        let version = std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION yok");
        res.set("ProductName", "Flowy")
            .set("FileDescription", "Flowy")
            .set("InternalName", "Flowy")
            .set("FileVersion", &version)
            .set("ProductVersion", &version);
        res.compile().expect("Windows simge kaynağı derlenemedi");
    }
}
