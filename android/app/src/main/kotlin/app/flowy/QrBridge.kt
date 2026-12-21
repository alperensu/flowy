package app.flowy

import android.content.Intent

/**
 * QR ile eşleşme köprüsü. Rust (`flowy-app::android_qr`) tarayıcı ekranını [scan] ile açar;
 * [ScanActivity] sonucu [deliver] ile `nativeScanResult` üzerinden Rust'a bildirir (klasör
 * seçicideki [SafBridge] ile aynı örüntü). Okunan metin GÜVENİLMEZ girdidir: burada
 * yorumlanmaz, günlüğe yazılmaz, URL olarak açılmaz; doğrulama Rust'tadır.
 */
object QrBridge {
    /** Sonuç kodları (Rust `ScanOutcome` eşlemesi). */
    const val TEXT = 0
    const val CANCELLED = 1
    const val PERMISSION_DENIED = 2
    const val UNAVAILABLE = 3

    internal const val EXTRA_HINT = "hint"
    internal const val EXTRA_CANCEL = "cancel"

    /** Tarayıcı ekranını açar; yönerge ve düğme metni Rust'tan (çevrilmiş) gelir. */
    @JvmStatic
    fun scan(hint: String, cancel: String): Boolean {
        val act = MediaBridge.currentActivity() ?: return false
        act.runOnUiThread {
            try {
                act.startActivity(
                    Intent(act, ScanActivity::class.java)
                        .putExtra(EXTRA_HINT, hint)
                        .putExtra(EXTRA_CANCEL, cancel)
                )
            } catch (e: Exception) {
                android.util.Log.w("flowy", "QR tarayıcı açılamadı: ${e.javaClass.simpleName}")
                deliver(UNAVAILABLE, null)
            }
        }
        return true
    }

    internal fun deliver(code: Int, text: String?) {
        try {
            nativeScanResult(code, text)
        } catch (e: UnsatisfiedLinkError) {
            android.util.Log.w("flowy", "Rust tarafı henüz yüklü değil: $e")
        }
    }

    @JvmStatic
    external fun nativeScanResult(code: Int, text: String?)
}
