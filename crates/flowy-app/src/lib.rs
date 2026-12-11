//! Flowy masaüstü uygulaması: Slint arayüz iskeleti, tema ve çekirdek köprüsü.

slint::include_modules!();

pub mod backend;
pub mod bridge;
pub mod images;
pub mod window;

/// Ayar anahtarları (`Store::get`/`set`).
pub mod keys {
    /// `bool`: Skia software + saydamlık kapalı (yeniden başlatma ister).
    pub const LIGHT_MODE: &str = "ui.light_mode";
    /// `bool`: cam bulanıklığı.
    pub const TRANSPARENCY: &str = "ui.transparency";
    /// `"none" | "mica" | "acrylic"`.
    pub const BACKDROP: &str = "ui.backdrop";
    /// `f32` 0..1.
    pub const VOLUME: &str = "player.volume";
}
