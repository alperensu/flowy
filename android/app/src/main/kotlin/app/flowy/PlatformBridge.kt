package app.flowy

import android.animation.ValueAnimator
import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.net.Uri
import android.os.Build
import android.os.Looper
import android.os.PersistableBundle
import android.os.PowerManager
import android.view.HapticFeedbackConstants
import android.view.View
import android.view.WindowInsetsController
import java.util.Locale
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Küçük sistem köprüleri: pano, tarayıcıda açma, sistem paylaşım sayfası ve dokunsal geri
 * bildirim. Rust (`flowy-app::android_platform`) bunları JNI ile çağırır; metinler burada
 * yorumlanmaz ve günlüğe yazılmaz. Yalnız `http`/`https` adresleri açılır (`file:`, `content:`,
 * `intent:` gibi şemalar reddedilir); Rust tarafı da aynı denetimi yapar (çift savunma).
 */
object PlatformBridge {
    /** Rust `HapticKind` eşlemesi. */
    private const val HAPTIC_CLICK = 0
    private const val HAPTIC_LONG_PRESS = 1

    /** Pano / paylaşım metni için üst sınır (UTF-16 birimi). */
    private const val MAX_TEXT = 64 * 1024

    /** Depolama izni isteği (yalnız Android 8 ve 9). */
    private const val STORAGE_REQUEST = 4102
    private const val STORAGE_WAIT_SECONDS = 120L

    private fun ctx(): Context? = MediaBridge.context()

    /** "Animasyonları kaldır" (erişilebilirlik / geliştirici ölçeği 0) açık değilse `true`. */
    @JvmStatic
    fun animatorsEnabled(): Boolean = ValueAnimator.areAnimatorsEnabled()

    /** Android pil tasarrufu açık mı (arka plan ölçümü bekler). */
    @JvmStatic
    fun powerSaving(): Boolean =
        (ctx()?.getSystemService(Context.POWER_SERVICE) as? PowerManager)?.isPowerSaveMode == true

    /**
     * Metni panoya yazar. `sensitive` ise (eşleşme kodu, MCP anahtarı gibi gizli metin) Android 13+
     * `EXTRA_IS_SENSITIVE` işaretlenir: pano önizlemesinde içerik gizlenir. Bağlantılar gizli
     * değildir (herkese açık YouTube Music adresleri): `sensitive=false`.
     */
    @JvmStatic
    fun copyText(text: String, sensitive: Boolean): Boolean {
        if (text.length > MAX_TEXT) return false
        val c = ctx() ?: return false
        return try {
            val cm = c.getSystemService(ClipboardManager::class.java) ?: return false
            val clip = ClipData.newPlainText("Flowy", text)
            if (sensitive && Build.VERSION.SDK_INT >= 33) {
                clip.description.extras = PersistableBundle().apply {
                    putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
                }
            }
            cm.setPrimaryClip(clip)
            true
        } catch (e: Exception) {
            android.util.Log.w("flowy", "pano yazılamadı: ${e.javaClass.simpleName}")
            false
        }
    }

    /** Yalnız güvenli bir http/https adresini varsayılan tarayıcıda açar (`ACTION_VIEW`). */
    @JvmStatic
    fun openUrl(url: String): Boolean {
        val uri = safeHttpUri(url) ?: return false
        val intent = Intent(Intent.ACTION_VIEW, uri).addCategory(Intent.CATEGORY_BROWSABLE)
        return launch(intent)
    }

    /** Sistem paylaşım sayfasını açar (`ACTION_SEND`, `text/plain`). */
    @JvmStatic
    fun shareText(text: String): Boolean {
        if (text.isEmpty() || text.length > MAX_TEXT) return false
        val send = Intent(Intent.ACTION_SEND)
            .setType("text/plain")
            .putExtra(Intent.EXTRA_TEXT, text)
        return launch(Intent.createChooser(send, null))
    }

    /**
     * Söz kartını sistem paylaşım sayfasıyla paylaşır (`image/png`). Yalnız uygulama önbelleğindeki
     * `share/` klasöründe duran bir PNG paylaşılır (FileProvider yalnız bu klasörü açar); alıcıya
     * yalnız okuma izni verilir.
     */
    @JvmStatic
    fun shareImage(path: String): Boolean {
        val c = ctx() ?: return false
        return try {
            val dir = java.io.File(c.cacheDir, "share").canonicalFile
            val f = java.io.File(path).canonicalFile
            if (f.parentFile != dir || !f.name.endsWith(".png") || !f.isFile) return false
            val uri = androidx.core.content.FileProvider.getUriForFile(c, c.packageName + ".share", f)
            val send = Intent(Intent.ACTION_SEND)
                .setType("image/png")
                .putExtra(Intent.EXTRA_STREAM, uri)
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            send.clipData = ClipData.newRawUri("", uri)
            launch(Intent.createChooser(send, null).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION))
        } catch (e: Exception) {
            android.util.Log.w("flowy", "görüntü paylaşılamadı: ${e.javaClass.simpleName}")
            false
        }
    }

    /**
     * Paylaşım kartını galeriye kopyalar (Resimler/Flowy, MediaStore). Yalnız uygulama önbelleğindeki
     * `share/` klasöründe duran bir PNG kopyalanır. Android 10 ve sonrası izin istemez; Android 8 ve 9'da
     * depolama izni yoksa istenir ve yanıt beklenir: izin verilince kaydetme kendiliğinden sürer. Rust bunu
     * kart iş parçacığından çağırır; ana iş parçacığında asla beklenmez.
     */
    @JvmStatic
    fun saveImage(path: String): Boolean {
        val c = ctx() ?: return false
        var target: android.net.Uri? = null
        val resolver = c.contentResolver
        return try {
            val dir = java.io.File(c.cacheDir, "share").canonicalFile
            val f = java.io.File(path).canonicalFile
            if (f.parentFile != dir || !f.name.endsWith(".png") || !f.isFile) return false
            val scoped = android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.Q
            val values = android.content.ContentValues().apply {
                put(android.provider.MediaStore.Images.Media.DISPLAY_NAME, f.name)
                put(android.provider.MediaStore.Images.Media.MIME_TYPE, "image/png")
            }
            if (scoped) {
                values.put(
                    android.provider.MediaStore.Images.Media.RELATIVE_PATH,
                    android.os.Environment.DIRECTORY_PICTURES + "/Flowy",
                )
                // Yazım bitene kadar öteki uygulamalar yarım dosyayı görmez.
                values.put(android.provider.MediaStore.Images.Media.IS_PENDING, 1)
            } else {
                val permission = android.Manifest.permission.WRITE_EXTERNAL_STORAGE
                if (c.checkSelfPermission(permission) != android.content.pm.PackageManager.PERMISSION_GRANTED) {
                    if (!askStorage(permission)) return false
                }
            }
            target = resolver.insert(android.provider.MediaStore.Images.Media.EXTERNAL_CONTENT_URI, values)
            val uri = target ?: return false
            val out = resolver.openOutputStream(uri) ?: throw java.io.IOException("akış açılamadı")
            out.use { o -> f.inputStream().use { it.copyTo(o) } }
            if (scoped) {
                values.clear()
                values.put(android.provider.MediaStore.Images.Media.IS_PENDING, 0)
                resolver.update(uri, values, null, null)
            }
            true
        } catch (e: Exception) {
            android.util.Log.w("flowy", "görüntü kaydedilemedi: ${e.javaClass.simpleName}")
            // Yarım kalan kayıt galeride boş görüntü olarak durmasın.
            target?.let { uri ->
                try {
                    resolver.delete(uri, null, null)
                } catch (d: Exception) {
                    android.util.Log.w("flowy", "yarım görüntü silinemedi: ${d.javaClass.simpleName}")
                }
            }
            false
        }
    }

    /** Yanıtı beklenen depolama izni isteği. */
    private class StorageAsk {
        val done = CountDownLatch(1)
        val granted = AtomicBoolean(false)
    }

    private val storageAsk = java.util.concurrent.atomic.AtomicReference<StorageAsk?>(null)

    /** İzin penceresini açar ve yanıtı bekler. Reddedilirse, yanıtsız kalırsa ya da ana iş parçacığındaysa `false`. */
    private fun askStorage(permission: String): Boolean {
        if (Looper.myLooper() == Looper.getMainLooper()) return false
        val act = MediaBridge.currentActivity() ?: return false
        val ask = StorageAsk()
        if (!storageAsk.compareAndSet(null, ask)) return false
        return try {
            act.runOnUiThread {
                try {
                    act.requestPermissions(arrayOf(permission), STORAGE_REQUEST)
                } catch (e: Exception) {
                    android.util.Log.w("flowy", "depolama izni istenemedi: ${e.javaClass.simpleName}")
                    ask.done.countDown()
                }
            }
            ask.done.await(STORAGE_WAIT_SECONDS, TimeUnit.SECONDS) && ask.granted.get()
        } finally {
            storageAsk.compareAndSet(ask, null)
        }
    }

    /** Etkinlikten gelen izin yanıtı; bu isteğe ait değilse `false`. */
    internal fun onPermissionResult(request: Int, results: IntArray): Boolean {
        if (request != STORAGE_REQUEST) return false
        val ask = storageAsk.get() ?: return true
        ask.granted.set(results.firstOrNull() == android.content.pm.PackageManager.PERMISSION_GRANTED)
        ask.done.countDown()
        return true
    }

    /** Hafif dokunsal geri bildirim; sistemin "dokunma geri bildirimi" ayarına uyar. */
    @JvmStatic
    fun haptic(kind: Int) {
        val act = MediaBridge.currentActivity() ?: return
        val constant = when (kind) {
            HAPTIC_CLICK -> HapticFeedbackConstants.VIRTUAL_KEY
            HAPTIC_LONG_PRESS -> HapticFeedbackConstants.LONG_PRESS
            else -> return
        }
        act.runOnUiThread {
            try {
                val done = act.window?.decorView?.performHapticFeedback(constant)
                android.util.Log.d("flowy", "dokunsal geri bildirim: tür=$kind uygulandı=$done")
            } catch (e: Exception) {
                // Titreşim yoksa sessizce geç.
            }
        }
    }

    /**
     * Durum ve gezinme çubuğu simgeleri: `true` = arkası açık, koyu simge. Slint'in pencere
     * zeminine göre yaptığı seçimin üstüne yazar.
     */
    @JvmStatic
    fun setSystemBars(topLight: Boolean, bottomLight: Boolean) {
        val act = MediaBridge.currentActivity() ?: return
        act.runOnUiThread {
            try {
                if (Build.VERSION.SDK_INT >= 30) {
                    val status = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                    val nav = WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
                    act.window.insetsController?.setSystemBarsAppearance(
                        (if (topLight) status else 0) or (if (bottomLight) nav else 0),
                        status or nav,
                    )
                } else {
                    @Suppress("DEPRECATION")
                    val status = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR
                    @Suppress("DEPRECATION")
                    val nav = View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR
                    val decor = act.window.decorView
                    @Suppress("DEPRECATION")
                    var flags = decor.systemUiVisibility and (status or nav).inv()
                    if (topLight) flags = flags or status
                    if (bottomLight) flags = flags or nav
                    @Suppress("DEPRECATION")
                    decor.systemUiVisibility = flags
                }
            } catch (e: Exception) {
                android.util.Log.w("flowy", "sistem çubuğu ayarlanamadı: ${e.javaClass.simpleName}")
            }
        }
    }

    /** Uygulama hata ayıklanabilir derleme mi (öz sınama kancaları yalnız orada çalışır). */
    internal fun isDebuggable(c: Context): Boolean =
        (c.applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0

    /**
     * Hata ayıklama: `filesDir/platform-selftest` işaret dosyası varsa siler ve `true` döner
     * (Rust sahte değerlerle pano/paylaşım/tarayıcı/dokunsal köprüleri dener). Yayın
     * derlemesinde (debuggable değil) hiçbir şey yapmaz ve `false` döner.
     */
    @JvmStatic
    fun takeSelfTestMarker(): Boolean {
        val c = ctx() ?: return false
        if (!isDebuggable(c)) return false
        val marker = java.io.File(c.filesDir, "platform-selftest")
        return marker.isFile && marker.delete()
    }

    /** Hata ayıklama öz sınaması: adres kuralı tablosunda uyuşmayan satır sayısı (-1: yayın). */
    @JvmStatic
    fun selfTestUrlRules(): Int {
        val c = ctx() ?: return -1
        if (!isDebuggable(c)) return -1
        return UrlRules.selfTestMismatches()
    }

    /**
     * Adres açılabilir mi: [UrlRules] (Rust ile aynı kural) + ayrıştırıcı da ana makine adı
     * görmeli ve kullanıcı bilgisi bulmamalı. Başarısızsa `null`.
     */
    internal fun safeHttpUri(url: String): Uri? {
        if (!UrlRules.isSafeHttpUrl(url)) return null
        val uri = Uri.parse(url)
        if (uri.isOpaque || uri.userInfo != null) return null
        val scheme = uri.scheme?.lowercase(Locale.ROOT)
        if (scheme != "http" && scheme != "https") return null
        if (uri.host.isNullOrEmpty()) return null
        return uri
    }

    /** `startActivity` arayüz iş parçacığında çalışır; sonuç (bulunamadı/izin) beklenir. */
    private fun launch(intent: Intent): Boolean {
        // Kapanmakta/yok edilmiş etkinlikte `runOnUiThread` işe yaramaz: uygulama bağlamıyla aç.
        val act = MediaBridge.currentActivity()?.takeUnless { it.isFinishing || it.isDestroyed }
        val c = ctx() ?: return false
        val run = {
            try {
                if (act != null) {
                    act.startActivity(intent)
                } else {
                    c.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                }
                true
            } catch (e: ActivityNotFoundException) {
                false
            } catch (e: SecurityException) {
                false
            } catch (e: Exception) {
                android.util.Log.w("flowy", "etkinlik açılamadı: ${e.javaClass.simpleName}")
                false
            }
        }
        if (act == null || Looper.myLooper() == Looper.getMainLooper()) return run()
        val ok = AtomicBoolean(false)
        val done = CountDownLatch(1)
        act.runOnUiThread {
            ok.set(run())
            done.countDown()
        }
        return done.await(3, TimeUnit.SECONDS) && ok.get()
    }
}
