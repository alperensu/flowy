package app.flowy

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.net.Uri
import android.os.Handler
import android.os.Looper
import androidx.core.content.ContextCompat
import androidx.media3.datasource.DataSourceBitmapLoader
import java.io.ByteArrayOutputStream
import java.io.File
import java.util.concurrent.Executors

/**
 * Tek kapak yükleyici: oturum, bildirim ve widget aynı güncel görüntüyü kullanır.
 *
 * Durum yalnız ana iş parçacığında okunur/yazılır. Dosya okuma, çözme, küçültme ve JPEG'e çevirme
 * ayrı bir iş parçacığında yapılır; sonuç ana iş parçacığına geri gelir ve yalnız o an hâlâ
 * istenen adresse uygulanır (gecikmiş sonuç önceki şarkının kapağını göstermez). Bellekteki
 * bitmap en çok 512 px'tir.
 */
object MediaArtwork {
    private const val MAX_PX = 512
    private const val WIDGET_PX = 160
    private const val PLACEHOLDER_PX = 256
    private const val MAX_FILE_BYTES = 8L * 1024 * 1024

    /** Kapağın çözülmüş hâli: bildirim bitmap'i, oturuma gömülecek JPEG ve küçük kare widget görüntüsü. */
    private class Art(val bitmap: Bitmap, val jpeg: ByteArray, val widget: Bitmap)

    private val main = Handler(Looper.getMainLooper())
    private val io = Executors.newSingleThreadExecutor { r -> Thread(r, "flowy-artwork").apply { isDaemon = true } }
    private var appContext: Context? = null
    private var currentUri = ""
    private var loader: DataSourceBitmapLoader? = null
    private var art: Art? = null
    private var placeholderBitmap: Bitmap? = null
    private var placeholderJpeg: ByteArray? = null

    fun bitmapFor(uri: String): Bitmap? = art?.bitmap.takeIf { uri == currentUri }
    fun widgetBitmapFor(uri: String): Bitmap? = art?.widget.takeIf { uri == currentUri }

    /** Oturum meta verisine gömülecek JPEG (en çok 512 px); adres ya da dosya yolu değil. */
    fun dataFor(uri: String): ByteArray? = art?.jpeg.takeIf { uri == currentUri }

    /** Kapak yokken (ya da henüz yüklenirken) gösterilen tarafsız yer tutucu. */
    fun placeholder(ctx: Context): Bitmap {
        placeholderBitmap?.let { return it }
        val bmp = Bitmap.createBitmap(PLACEHOLDER_PX, PLACEHOLDER_PX, Bitmap.Config.ARGB_8888)
        ContextCompat.getDrawable(ctx, R.drawable.cover_placeholder)?.let {
            it.setBounds(0, 0, PLACEHOLDER_PX, PLACEHOLDER_PX)
            it.draw(Canvas(bmp))
        }
        placeholderBitmap = bmp
        return bmp
    }

    /** Yer tutucunun oturum için JPEG hâli (bağlam bilinmiyorsa `null`). */
    fun placeholderData(): ByteArray? {
        placeholderJpeg?.let { return it }
        val ctx = appContext ?: return null
        val bytes = ByteArrayOutputStream().use {
            placeholder(ctx).compress(Bitmap.CompressFormat.JPEG, 88, it)
            it.toByteArray()
        }
        placeholderJpeg = bytes
        return bytes
    }

    private fun under(file: File, base: File): Boolean =
        file.path.startsWith(base.canonicalFile.path + File.separator)

    /**
     * Yalnız uygulamanın kendi özel klasörleri: yerel kapaklar (`local-covers`) ve görsel önbelleği
     * (`images`, sabitlenmiş kopyalar dâhil). Yol önce çözümlenir (`..` ve bağlantılar dışarı çıkamaz).
     */
    private fun allowedFile(ctx: Context, uri: Uri): File? = try {
        val file = File(uri.path ?: return null).canonicalFile
        val ok = under(file, File(ctx.filesDir, "local-covers")) || under(file, File(ctx.filesDir, "images"))
        file.takeIf { ok && it.isFile && it.length() in 1..MAX_FILE_BYTES }
    } catch (_: Exception) { null }

    /** Disk ve çözme işi: iş parçacığında çağrılır. */
    private fun decodeFile(file: File): Art? {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeFile(file.path, bounds)
        val longest = maxOf(bounds.outWidth, bounds.outHeight)
        if (longest <= 0) return null
        var sample = 1
        while (longest / (sample * 2) >= MAX_PX) sample *= 2
        val raw = BitmapFactory.decodeFile(file.path, BitmapFactory.Options().apply { inSampleSize = sample })
        return raw?.let { bounded(it) }
    }

    /** Bitmap'i 512 px'e sığdırır, JPEG'e çevirir, kare küçük widget görüntüsünü üretir. */
    private fun bounded(src: Bitmap): Art {
        val scale = minOf(1f, MAX_PX.toFloat() / maxOf(src.width, src.height))
        val bmp = if (scale < 1f) {
            Bitmap.createScaledBitmap(src, maxOf(1, (src.width * scale).toInt()),
                maxOf(1, (src.height * scale).toInt()), true)
        } else src
        val side = minOf(bmp.width, bmp.height)
        val square = Bitmap.createBitmap(bmp, (bmp.width - side) / 2, (bmp.height - side) / 2, side, side)
        val widget = Bitmap.createScaledBitmap(square, WIDGET_PX, WIDGET_PX, true)
        val jpeg = ByteArrayOutputStream().use {
            bmp.compress(Bitmap.CompressFormat.JPEG, 88, it)
            it.toByteArray()
        }
        // Ara bitmap'ler hemen bırakılır (dönen ikisi hariç).
        if (square !== bmp && square !== widget) square.recycle()
        if (bmp !== src) src.recycle()
        return Art(bmp, jpeg, widget)
    }

    fun refresh(ctx: Context, value: String) {
        val app = ctx.applicationContext
        appContext = app
        if (currentUri == value) return
        currentUri = value
        art = null
        if (value.isEmpty()) return
        val uri = Uri.parse(value)
        when (uri.scheme) {
            "file" -> io.execute {
                val result = try {
                    allowedFile(app, uri)?.let { decodeFile(it) }
                } catch (_: Exception) { null } catch (_: OutOfMemoryError) { null }
                main.post { deliver(app, value, result) }
            }
            // Yalnız önbelleğin kabul etmediği adresler için yedek yol (Rust normalde dosya verir).
            "https" -> {
                val source = loader ?: DataSourceBitmapLoader(app).also { loader = it }
                val future = source.loadBitmap(uri)
                future.addListener({
                    io.execute {
                        val result = try { bounded(future.get()) } catch (_: Exception) { null }
                            catch (_: OutOfMemoryError) { null }
                        main.post { deliver(app, value, result) }
                    }
                }, io)
            }
        }
    }

    private fun deliver(ctx: Context, value: String, result: Art?) {
        // Gecikmiş sonuç: şarkı değişmiş olabilir; yalnız hâlâ istenen adres uygulanır.
        if (result == null || currentUri != value || MediaBridge.snapshot.artUri != value) return
        art = result
        MediaBridge.service?.artworkChanged()
        FlowyWidgetProvider.refreshAll(ctx)
    }
}
