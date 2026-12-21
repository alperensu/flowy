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

    private const val DIR = "doc-import"

    /** Sistem belge seçicisini açar; sonuç [nativeDocPicked] ile gelir. */
    @JvmStatic
    fun pick(): Boolean {
        val act = MediaBridge.currentActivity() ?: return false
        clear()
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

    internal fun deliver(code: Int, path: String?) {
        try {
            nativeDocPicked(code, path)
        } catch (e: UnsatisfiedLinkError) {
            android.util.Log.w("flowy", "Rust tarafı henüz yüklü değil: $e")
        }
    }

    /** Önceki seçimlerin geçici dosyalarını siler. */
    @JvmStatic
    fun clear() {
        val c = MediaBridge.context() ?: return
        File(c.cacheDir, DIR).listFiles()?.forEach { it.delete() }
    }

    /** `uri` içeriğini sınırlı olarak önbelleğe kopyalar; olmazsa `null` (kısmi dosya silinir). */
    internal fun copyToCache(ctx: Context, uri: Uri): File? {
        val dir = File(ctx.cacheDir, DIR)
        if (!dir.isDirectory && !dir.mkdirs() && !dir.isDirectory) return null
        val out = File(dir, UUID.randomUUID().toString().take(8) + "-" + safeName(displayName(ctx, uri)))
        return try {
            val size = size(ctx, uri)
            if (size != null && size > MAX_BYTES) return null
            var total = 0L
            ctx.contentResolver.openInputStream(uri)?.use { input ->
                FileOutputStream(out).use { sink ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        val n = input.read(buf)
                        if (n < 0) break
                        total += n
                        if (total > MAX_BYTES) throw java.io.IOException("çok büyük")
                        sink.write(buf, 0, n)
                    }
                }
            } ?: return null
            out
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
