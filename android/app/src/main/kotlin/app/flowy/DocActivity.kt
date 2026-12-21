package app.flowy

import android.app.Activity
import android.content.Intent
import android.os.Bundle

/**
 * Şeffaf yardımcı etkinlik: sistem belge seçicisini (ACTION_OPEN_DOCUMENT) açar, seçilen belgeyi
 * önbelleğe kopyalar ve yolunu Rust'a iletir. NativeActivity sonuç almadığı için ayrı etkinlik gerekir.
 */
class DocActivity : Activity() {
    private var delivered = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) return
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT)
            .addCategory(Intent.CATEGORY_OPENABLE)
            .setType("*/*")
        try {
            startActivityForResult(intent, REQUEST)
        } catch (e: Exception) {
            android.util.Log.w("flowy", "belge seçici bulunamadı: ${e.javaClass.simpleName}")
            finishWith(DocBridge.FAILED, null)
        }
    }

    @Deprecated("NativeActivity ile uyumlu yalın etkinlik API'si")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        val uri = if (resultCode == RESULT_OK) data?.data else null
        if (uri == null) {
            finishWith(DocBridge.CANCELLED, null)
            return
        }
        // Kopyalama arayüzü kilitlemesin: ayrı iş parçacığında.
        val ctx = applicationContext
        Thread({
            val file = DocBridge.copyToCache(ctx, uri)
            runOnUiThread {
                if (file != null) finishWith(DocBridge.PICKED, file.absolutePath)
                else finishWith(DocBridge.FAILED, null)
            }
        }, "flowy-doc-copy").start()
    }

    override fun onDestroy() {
        super.onDestroy()
        // Sonuç gelmeden kapatıldıysa (sistem) Rust'ı bekletme.
        if (!delivered && isFinishing) finishWith(DocBridge.CANCELLED, null)
    }

    private fun finishWith(code: Int, path: String?) {
        if (!delivered) {
            delivered = true
            DocBridge.deliver(code, path)
        }
        if (!isFinishing) finish()
    }

    private companion object {
        const val REQUEST = 7002
    }
}
