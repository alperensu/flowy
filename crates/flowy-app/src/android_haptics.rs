//! Dokunsal geri bildirim. Android'de Kotlin `PlatformBridge.haptic` (View.performHapticFeedback,
//! sistemin dokunma geri bildirimi ayarına uyar); masaüstünde hiçbir şey yapmaz. Arayüz bunu
//! olay işleyicilerinden çağırır: `crate::android_haptics::tap(HapticKind::Click)`.

pub use crate::android_platform::HapticKind;

/// Hafif titreşim; köprü yoksa (masaüstü) etkisizdir, hiç hata vermez.
pub fn tap(kind: HapticKind) {
    crate::android_platform::haptic(kind);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tap_is_a_no_op_on_desktop() {
        tap(HapticKind::Click);
        tap(HapticKind::LongPress);
    }
}
