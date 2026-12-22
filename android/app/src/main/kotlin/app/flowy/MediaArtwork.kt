package app.flowy

import android.content.Context
import android.graphics.Bitmap
import android.net.Uri
import androidx.core.content.ContextCompat
import androidx.media3.datasource.DataSourceBitmapLoader
import java.io.ByteArrayOutputStream
import java.io.File

/** Tek kapak yükleyici: oturum, bildirim ve widget aynı güncel görüntüyü kullanır. Ana iş parçacığında. */
object MediaArtwork {
    private var currentUri = ""
    private var loader: DataSourceBitmapLoader? = null
    private var bitmap: Bitmap? = null
    private var localData: ByteArray? = null

    fun bitmapFor(uri: String): Bitmap? = bitmap.takeIf { uri == currentUri }
    fun dataFor(uri: String): ByteArray? = localData.takeIf { uri == currentUri }

    private fun allowed(ctx: Context, uri: Uri): Boolean = when (uri.scheme) {
        "https" -> true
        "file" -> try {
            val base = File(ctx.filesDir, "local-covers").canonicalFile.path + File.separator
            File(uri.path ?: "").canonicalFile.path.startsWith(base)
        } catch (_: Exception) { false }
        else -> false
    }

    fun refresh(ctx: Context, value: String) {
        if (currentUri == value) return
        currentUri = value
        bitmap = null
        localData = null
        if (value.isEmpty()) return
        val uri = Uri.parse(value)
        if (!allowed(ctx, uri)) return
        val source = loader ?: DataSourceBitmapLoader(ctx.applicationContext).also { loader = it }
        val future = source.loadBitmap(uri)
        future.addListener({
            try {
                if (currentUri == value && MediaBridge.snapshot.artUri == value) {
                    val loaded = future.get()
                    bitmap = loaded
                    // Yerel dosya yolu medya oturumuna verilmez. Özel uygulama dosyasının
                    // yüksek çözünürlüklü JPEG içeriği (en çok 512px) sistemle paylaşılır.
                    if (uri.scheme == "file") {
                        val scale = minOf(1f, 512f / maxOf(loaded.width, loaded.height))
                        val art = Bitmap.createScaledBitmap(loaded,
                            maxOf(1, (loaded.width * scale).toInt()),
                            maxOf(1, (loaded.height * scale).toInt()), true)
                        localData = ByteArrayOutputStream().use {
                            art.compress(Bitmap.CompressFormat.JPEG, 88, it)
                            it.toByteArray()
                        }
                    }
                    MediaBridge.service?.artworkChanged()
                    FlowyWidgetProvider.refreshAll(ctx)
                }
            } catch (_: Exception) { /* Kapaksız görünüm. */ }
        }, ContextCompat.getMainExecutor(ctx))
    }
}
