//! Çizim arka ucu seçimi: varsayılan Skia OpenGL, hafif modda Skia software.

/// Hafif mod açıksa Skia software, değilse Skia OpenGL.
pub fn select_backend(light_mode: bool) -> &'static str {
    if light_mode {
        "winit-skia-software"
    } else {
        "winit-skia-opengl"
    }
}

/// Komut satırı bayrağı: OpenGL başlatılamadığında uygulama kendini bununla yeniden başlatır.
pub const SOFTWARE_FALLBACK_FLAG: &str = "--software-fallback";

/// Toast metni (yalnız geri düşüşten sonraki ilk açılışta bir kez gösterilir).
pub const FALLBACK_TOAST: &str =
    "Grafik sürücüsü OpenGL'i başlatamadı; hafif çizim moduna geçildi.";

/// `"winit-skia-opengl"` → (`"winit"`, `"skia-opengl"`).
fn split(name: &str) -> (&str, &str) {
    name.split_once('-').unwrap_or((name, ""))
}

/// Seçilen arka ucu etkinleştirir. Başarısız olursa yazılım çizimine düşer;
/// dönen `bool` geri düşüş olduysa `true`.
pub fn apply(light_mode: bool) -> Result<bool, slint::PlatformError> {
    let (backend, renderer) = split(select_backend(light_mode));
    let res = slint::BackendSelector::new()
        .backend_name(backend.into())
        .renderer_name(renderer.into())
        .select();
    match res {
        Ok(()) => Ok(false),
        Err(e) if !light_mode => {
            eprintln!("flowy: OpenGL arka ucu seçilemedi ({e}); yazılım çizimine geçiliyor");
            let (backend, renderer) = split(select_backend(true));
            slint::BackendSelector::new()
                .backend_name(backend.into())
                .renderer_name(renderer.into())
                .select()?;
            Ok(true)
        }
        Err(e) => Err(e),
    }
}
