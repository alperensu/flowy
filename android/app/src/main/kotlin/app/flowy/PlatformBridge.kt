package app.flowy

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Looper
import android.view.HapticFeedbackConstants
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

    /** Açılacak adres için üst sınır. */
    private const val MAX_URL = 2048

    private fun ctx(): Context? = MediaBridge.context()

    /** Metni panoya yazar. */
    @JvmStatic
    fun copyText(text: String): Boolean {
        if (text.length > MAX_TEXT) return false
        val c = ctx() ?: return false
        return try {
            val cm = c.getSystemService(ClipboardManager::class.java) ?: return false
            cm.setPrimaryClip(ClipData.newPlainText("Flowy", text))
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
     * Hata ayıklama: `filesDir/platform-selftest` işaret dosyası varsa siler ve `true` döner
     * (Rust sahte değerlerle pano/paylaşım/tarayıcı/dokunsal köprüleri dener). İşareti yalnız
     * bu uygulamanın kullanıcısı (`adb run-as`) koyabilir.
     */
    @JvmStatic
    fun takeSelfTestMarker(): Boolean {
        val base = MediaBridge.context()?.filesDir ?: return false
        val marker = java.io.File(base, "platform-selftest")
        return marker.isFile && marker.delete()
    }

    /**
     * Adres açılabilir mi: yalnız `http`/`https`, ana makine adı var, denetim/boşluk karakteri
     * yok, makul uzunlukta. Başarısızsa `null`.
     */
    internal fun safeHttpUri(url: String): Uri? {
        if (url.isEmpty() || url.length > MAX_URL) return null
        if (url.any { it.isISOControl() || it.isWhitespace() }) return null
        val uri = Uri.parse(url)
        if (uri.isOpaque) return null
        val scheme = uri.scheme?.lowercase()
        if (scheme != "http" && scheme != "https") return null
        if (uri.host.isNullOrEmpty()) return null
        return uri
    }

    /** `startActivity` arayüz iş parçacığında çalışır; sonuç (bulunamadı/izin) beklenir. */
    private fun launch(intent: Intent): Boolean {
        val act = MediaBridge.currentActivity()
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
