//! Çizim arka ucu seçimi: varsayılan Skia OpenGL, hafif modda Skia software.

use crate::window::Backdrop;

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

#[cfg(not(target_os = "android"))]
fn selector(name: &str, backdrop: Backdrop) -> slint::BackendSelector {
    let (backend, renderer) = split(name);
    slint::BackendSelector::new()
        .backend_name(backend.into())
        .renderer_name(renderer.into())
        .with_winit_window_attributes_hook(move |attrs| {
            if MINI_WINDOW.with(std::cell::Cell::get) {
                mini_window(attrs)
            } else {
                creation_backdrop(attrs, backdrop)
            }
        })
}

#[cfg(not(target_os = "android"))]
thread_local! {
    static MINI_WINDOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `build` içinde oluşturulan pencere mini oynatıcınınkidir: opak, çerçevesiz, odak almadan ve
/// görev çubuğu düğmesi olmadan açılır.
#[cfg(not(target_os = "android"))]
pub fn for_mini_window<T>(build: impl FnOnce() -> T) -> T {
    MINI_WINDOW.with(|m| m.set(true));
    let out = build();
    MINI_WINDOW.with(|m| m.set(false));
    out
}

#[cfg(not(target_os = "android"))]
fn mini_window(
    attrs: slint::winit_030::winit::window::WindowAttributes,
) -> slint::winit_030::winit::window::WindowAttributes {
    let attrs = attrs
        .with_transparent(false)
        .with_decorations(false)
        .with_resizable(false)
        .with_active(false);
    #[cfg(target_os = "windows")]
    let attrs = {
        use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
        attrs.with_skip_taskbar(true)
    };
    attrs
}

/// Mica/Acrylic pencere oluşturulurken istenir: ilk karede saydam/siyah titreme olmaz.
/// (`window::schedule_backdrop` window-vibrancy ile ayrıca dener; desteklenmeyen sistemlerde
/// yedek yol odur.)
#[cfg(target_os = "windows")]
fn creation_backdrop(
    attrs: slint::winit_030::winit::window::WindowAttributes,
    backdrop: Backdrop,
) -> slint::winit_030::winit::window::WindowAttributes {
    use slint::winit_030::winit::platform::windows::{BackdropType, WindowAttributesExtWindows};
    use slint::winit_030::winit::window::Theme;
    match backdrop {
        Backdrop::None => attrs,
        Backdrop::Mica => attrs
            .with_theme(Some(Theme::Dark))
            .with_system_backdrop(BackdropType::MainWindow),
        Backdrop::Acrylic => attrs
            .with_theme(Some(Theme::Dark))
            .with_system_backdrop(BackdropType::TransientWindow),
    }
}

#[cfg(not(any(target_os = "windows", target_os = "android")))]
fn creation_backdrop(
    attrs: slint::winit_030::winit::window::WindowAttributes,
    _backdrop: Backdrop,
) -> slint::winit_030::winit::window::WindowAttributes {
    #[cfg(target_os = "linux")]
    let attrs = {
        use slint::winit_030::winit::platform::x11::WindowAttributesExtX11;
        attrs
            .with_decorations(true)
            .with_transparent(false)
            .with_name("flowy", "flowy")
    };
    attrs
}

/// Android: arka ucu `slint::android::init` kurar; burada seçilecek bir şey yok.
#[cfg(target_os = "android")]
pub fn apply(_light_mode: bool, _backdrop: Backdrop) -> Result<bool, slint::PlatformError> {
    Ok(false)
}

/// Seçilen arka ucu etkinleştirir. Başarısız olursa yazılım çizimine düşer;
/// dönen `bool` geri düşüş olduysa `true`. Yazılım çiziminde zemin efekti uygulanmaz.
#[cfg(not(target_os = "android"))]
pub fn apply(light_mode: bool, backdrop: Backdrop) -> Result<bool, slint::PlatformError> {
    let backdrop = if light_mode { Backdrop::None } else { backdrop };
    match selector(select_backend(light_mode), backdrop).select() {
        Ok(()) => Ok(false),
        Err(e) if !light_mode => {
            crate::warn(format!(
                "OpenGL arka ucu seçilemedi ({e}); yazılım çizimine geçiliyor"
            ));
            selector(select_backend(true), Backdrop::None).select()?;
            Ok(true)
        }
        Err(e) => Err(e),
    }
}
