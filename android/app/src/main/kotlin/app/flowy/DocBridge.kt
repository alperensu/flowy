package app.flowy

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import java.io.File
import java.io.FileOutputStream
import java.util.UUID

/**
 * Belge seçici köprüsü (ACTION_OPEN_DOCUMENT): Spotify ZIP/JSON ve `.flowy-share` içe
 * aktarma için. Rust (`flowy-app::android_platform`) [pick] ile [DocActivity]'yi açar; seçilen
 * belge uygulamaya özel önbellekteki geçici bir dosyaya kopyalanır ve yolu `nativeDocPicked`
 * ile Rust'a bildirilir (içe aktarıcılar normal dosya yolu okur). Geçici dosyalar her yeni
 * seçimde ve süreç başında silinir. İçerik burada yorumlanmaz; doğrulama içe aktarıcıdadır.
 */
object DocBridge {
    /** Sonuç kodları (Rust `DocPick` eşlemesi). */
    const val PICKED = 0
    const val CANCELLED = 1
    const val FAILED = 2

    /** Kopyalanacak dosya için üst sınır. */
    private const val MAX_BYTES = 256L * 1024 * 1024

    /** Okuma ilerlemesi bu kadar süre durursa (takılan sağlayıcı) kopya iptal edilir. */
    internal const val STALL_MS = 30_000L

    /** Tüm kopya için üst süre. */
    internal const val TOTAL_MS = 10L * 60 * 1000

    /** Süreç başında silinmeyen, çalışan içe aktarmanın dosyasını korumak için bayat eşiği. */
    private const val STALE_MS = 60L * 60 * 1000

    private const val DIR = "doc-import"

    /** Tek seferde tek seçici: sonuç teslim edilene kadar `true`. */
    private val busy = java.util.concurrent.atomic.AtomicBoolean(false)

    /** Sistem belge seçicisini açar; sonuç [nativeDocPicked] ile gelir. Meşgulse/etkinlik yoksa `false`. */
    @JvmStatic
    fun pick(): Boolean {
        val act = MediaBridge.currentActivity()?.takeUnless { it.isFinishing || it.isDestroyed }
            ?: return false
        if (!busy.compareAndSet(false, true)) return false
        clearStale()
        act.runOnUiThread {
            try {
                act.startActivity(android.content.Intent(act, DocActivity::class.java))
            } catch (e: Exception) {
                android.util.Log.w("flowy", "belge seçici açılamadı: ${e.javaClass.simpleName}")
                deliver(FAILED, null)
            }
        }
        return true
    }

    /**
     * Sonucu tam bir kez Rust'a iletir (ikinci çağrı, ör. yok edilen etkinlik, sessizce yutulur ve
     * varsa dosyayı siler). Rust tarafı geri çağrıyı kendi iş parçacığında çalıştırır.
     */
    internal fun deliver(code: Int, path: String?) {
        if (!busy.getAndSet(false)) {
            if (path != null) java.io.File(path).delete()
            return
        }
        try {
            nativeDocPicked(code, path)
        } catch (e: UnsatisfiedLinkError) {
            android.util.Log.w("flowy", "Rust tarafı henüz yüklü değil: $e")
        }
    }

    /** Süreç başında (bağlam hazırken) önceki oturumdan kalan tüm içe aktarma kopyalarını siler. */
    @JvmStatic
    fun clear() {
        val c = MediaBridge.context() ?: return
        File(c.cacheDir, DIR).listFiles()?.forEach { it.delete() }
    }

    /** Yeni seçimde yalnız bayat kopyaları siler (az önce teslim edilen dosya hâlâ okunuyor olabilir). */
    private fun clearStale() {
        val c = MediaBridge.context() ?: return
        val limit = System.currentTimeMillis() - STALE_MS
        File(c.cacheDir, DIR).listFiles()?.forEach { if (it.lastModified() < limit) it.delete() }
    }

    /** Devam eden bir kopyanın iptali ve ilerleme izleyicisi. */
    internal class Copy {
        @Volatile var cancelled = false
        @Volatile var progressAt = System.currentTimeMillis()
        @Volatile var stream: java.io.Closeable? = null
        val startedAt = System.currentTimeMillis()

        /** İptal eder ve takılı okumayı çözmek için akışı kapatır. */
        fun abort() {
            cancelled = true
            try { stream?.close() } catch (_: Exception) {}
        }

        fun stalled(now: Long) = now - progressAt > STALL_MS || now - startedAt > TOTAL_MS
    }

    /**
     * `uri` içeriğini sınırlı olarak önbelleğe kopyalar; olmazsa/iptal edilirse `null` (kısmi
     * dosya silinir). Boyut üst sınırı, ilerleme izleme ([Copy.stalled]) ve iptal ([Copy.abort]) vardır.
     */
    internal fun copyToCache(ctx: Context, uri: Uri, job: Copy): File? {
        val dir = File(ctx.cacheDir, DIR)
        if (!dir.isDirectory && !dir.mkdirs() && !dir.isDirectory) return null
        val out = File(dir, UUID.randomUUID().toString().take(8) + "-" + safeName(displayName(ctx, uri)))
        return try {
            val size = size(ctx, uri)
            if (size != null && size > MAX_BYTES) return null
            var total = 0L
            val input = ctx.contentResolver.openInputStream(uri) ?: return null
            job.stream = input
            input.use {
                FileOutputStream(out).use { sink ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        if (job.cancelled) throw java.io.IOException("iptal")
                        val n = input.read(buf)
                        if (n < 0) break
                        job.progressAt = System.currentTimeMillis()
                        total += n
                        if (total > MAX_BYTES) throw java.io.IOException("çok büyük")
                        sink.write(buf, 0, n)
                    }
                }
            }
            if (job.cancelled) {
                out.delete()
                null
            } else {
                out
            }
        } catch (e: Exception) {
            android.util.Log.w("flowy", "belge kopyalanamadı: ${e.javaClass.simpleName}")
            out.delete()
            null
        }
    }

    private fun displayName(ctx: Context, uri: Uri): String? = try {
        ctx.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
            ?.use { if (it.moveToFirst()) it.getString(0) else null }
    } catch (e: Exception) {
        null
    }

    private fun size(ctx: Context, uri: Uri): Long? = try {
        ctx.contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)
            ?.use { if (it.moveToFirst() && !it.isNull(0)) it.getLong(0) else null }
    } catch (e: Exception) {
        null
    }

    /** Yol ayırıcı/denetim karakteri sızmasın; uzantı korunur. */
    internal fun safeName(name: String?): String {
        val base = (name ?: "belge").substringAfterLast('/').substringAfterLast('\\')
        val clean = base.map { if (it.isLetterOrDigit() || it == '.' || it == '-' || it == '_') it else '_' }
            .joinToString("")
            .trimStart('.')
        val trimmed = if (clean.length > 80) clean.takeLast(80) else clean
        return trimmed.ifEmpty { "belge" }
    }

    @JvmStatic
    external fun nativeDocPicked(code: Int, path: String?)
}
