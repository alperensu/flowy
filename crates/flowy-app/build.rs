fn main() {
    slint_build::compile_with_config(
        "ui/app.slint",
        // Hata ayıklama kurulumunda öğe sorgulama (başsız arayüz testleri) için hata ayıklama bilgisi.
        slint_build::CompilerConfiguration::new()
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
