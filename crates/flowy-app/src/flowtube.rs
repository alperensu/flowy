//! Flowtube düzenlerini başsız görüntü sınamasına açar.
use slint::ComponentHandle;

use crate::{AppWindow, Theme};

#[doc(hidden)]
pub fn onizle(ui: &AppWindow) {
    crate::theme_fonts::prepare(ui, 9);
    ui.global::<Theme>().set_kind(9);
}
