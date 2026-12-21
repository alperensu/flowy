package app.flowy

import android.app.Activity
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Şeffaf yardımcı etkinlik: sistem belge seçicisini (ACTION_OPEN_DOCUMENT) açar, seçilen belgeyi
 * önbelleğe kopyalar ve yolunu Rust'a iletir. NativeActivity sonuç almadığı için ayrı etkinlik gerekir.
 *
 * Sonuç tam bir kez teslim edilir ([delivered]); kopya ayrı iş parçacığında, ilerleme izleyicisi ve
 * iptalle çalışır: etkinlik kapanırsa ya da okuma takılırsa kopya durdurulur, yarım dosya silinir.
 */
class DocActivity : Activity() {
    private val delivered = AtomicBoolean(false)
    private val job = DocBridge.Copy()
    private val handler = Handler(Looper.getMainLooper())
    private var watching = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) {
            // Süreç yeniden yaratıldıysa bekleyen Rust geri çağrısı da yoktur.
            finish()
            return
        }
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
        if (requestCode != REQUEST) return
        val uri = if (resultCode == RESULT_OK) data?.data else null
        if (uri == null) {
            finishWith(DocBridge.CANCELLED, null)
            return
        }
        // Kopyalama arayüzü kilitlemesin: ayrı iş parçacığında.
        val ctx = applicationContext
        Thread({
            val file = DocBridge.copyToCache(ctx, uri, job)
            if (file != null && !finishWithAsync(DocBridge.PICKED, file.absolutePath)) file.delete()
            if (file == null) finishWithAsync(DocBridge.FAILED, null)
        }, "flowy-doc-copy").start()
        watching = true
        handler.postDelayed(watchdog, WATCH_MS)
    }

    /** Okuma takılırsa (sağlayıcı yanıt vermiyor) kopyayı iptal eder ve başarısız bildirir. */
    private val watchdog = object : Runnable {
        override fun run() {
            if (delivered.get() || isFinishing) return
            if (job.stalled(System.currentTimeMillis())) {
                android.util.Log.w("flowy", "belge kopyası zaman aşımına uğradı; iptal")
                job.abort()
                finishWith(DocBridge.FAILED, null)
            } else {
                handler.postDelayed(this, WATCH_MS)
            }
        }
    }

    override fun onDestroy() {
        super.onDestroy()
        handler.removeCallbacks(watchdog)
        // Sonuç gelmeden kapatıldıysa: kopyayı durdur, Rust'ı bekletme.
        if (!delivered.get()) {
            job.abort()
            if (delivered.compareAndSet(false, true)) DocBridge.deliver(DocBridge.CANCELLED, null)
        } else if (watching) {
            job.abort()
        }
    }

    /** Teslim ettiyse `true`; önceden teslim edilmişse (ör. etkinlik kapandı) `false`. */
    private fun finishWithAsync(code: Int, path: String?): Boolean {
        val won = delivered.compareAndSet(false, true)
        if (won) DocBridge.deliver(code, path)
        runOnUiThread { if (!isFinishing && !isDestroyed) finish() }
        return won
    }

    private fun finishWith(code: Int, path: String?) {
        if (delivered.compareAndSet(false, true)) DocBridge.deliver(code, path)
        if (!isFinishing) finish()
    }

    private companion object {
        const val REQUEST = 7002
        const val WATCH_MS = 5_000L
    }
}
