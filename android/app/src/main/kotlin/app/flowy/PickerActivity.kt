package app.flowy

import android.app.Activity
import android.content.Intent
import android.os.Bundle

/**
 * Şeffaf yardımcı etkinlik: sistem klasör seçicisini (ACTION_OPEN_DOCUMENT_TREE) açar, kalıcı
 * okuma iznini alır ve sonucu Rust'a iletir. NativeActivity sonuç almadığı için ayrı etkinlik gerekir.
 */
class PickerActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) return
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).addFlags(
            Intent.FLAG_GRANT_READ_URI_PERMISSION or
                Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION or
                Intent.FLAG_GRANT_PREFIX_URI_PERMISSION
        )
        try {
            startActivityForResult(intent, REQUEST)
        } catch (e: Exception) {
            android.util.Log.w("flowy", "klasör seçici bulunamadı: $e")
            SafBridge.deliver(null)
            finish()
        }
    }

    @Deprecated("NativeActivity ile uyumlu yalın etkinlik API'si")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        var uri = if (resultCode == RESULT_OK) data?.data else null
        if (uri != null) {
            try {
                contentResolver.takePersistableUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
            } catch (e: Exception) {
                android.util.Log.w("flowy", "kalıcı izin alınamadı: $e")
                uri = null
            }
        }
        SafBridge.deliver(uri?.toString())
        finish()
    }

    private companion object {
        const val REQUEST = 7001
    }
}
