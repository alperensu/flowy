package app.flowy

import android.content.Context
import android.content.Intent
import android.os.Handler
import android.os.Looper
import androidx.core.content.ContextCompat

/** Rust çalarının anlık görüntüsü (Rust → Kotlin). Tek doğruluk kaynağı Rust'tır. */
data class MediaSnapshot(
    val hasTrack: Boolean = false,
    val key: String = "",
    val title: String = "",
    val artist: String = "",
    val album: String = "",
    val artUri: String = "",
    val durationMs: Long = -1,
    val positionMs: Long = 0,
    val playing: Boolean = false,
    val hasNext: Boolean = false,
    val hasPrev: Boolean = true,
    val liked: Boolean = false,
)

/**
 * Rust ↔ Kotlin köprüsü. Rust, [update] ile durumu iletir; Kotlin komutları [nativeCommand] ile
 * aynı Rust kuyruğuna/çaları gönderir. Burada ikinci bir kuyruk ya da çalar yoktur.
 */
object MediaBridge {
    const val CMD_PLAY = 1
    const val CMD_PAUSE = 2
    const val CMD_NEXT = 3
    const val CMD_PREV = 4
    const val CMD_SEEK = 5
    const val CMD_STOP = 6
    const val CMD_DUCK = 7

    @Volatile var snapshot = MediaSnapshot()
        private set

    /** Rust'ın bildirdiği son çalma durumu (iyimser yerel güncellemelerden bağımsız). */
    @Volatile var rustPlaying = false
        private set
    @Volatile private var appContext: Context? = null
    @Volatile var service: FlowyPlaybackService? = null
    @Volatile private var starting = false

    /** Her hizmet başlatma girişimine kimlik: eski girişimin zaman aşımı yenisini iptal edemez. */
    private var startAttempt = 0

    /** Bildirim düğmeleri için süreç başına rastgele belirteç (dışarıdan özel eylem gönderilemesin). */
    val token: String = java.util.UUID.randomUUID().toString()
    private val main = Handler(Looper.getMainLooper())

    @Volatile private var activity: java.lang.ref.WeakReference<android.app.Activity>? = null

    private var nativeReady = false
    private var pendingLink: Pair<String, Boolean>? = null

    @Synchronized
    internal fun incoming(text: String, shared: Boolean) {
        if (nativeReady) nativeIncoming(text, shared)
        else pendingLink = text to shared
    }

    @Synchronized
    private fun readyForLinks() {
        nativeReady = true
        pendingLink?.let { nativeIncoming(it.first, it.second) }
        pendingLink = null
    }

    @JvmStatic
    fun init(ctx: Context) {
        appContext = ctx.applicationContext
        activity = (ctx as? android.app.Activity)?.let { java.lang.ref.WeakReference(it) }
        // Yerel kitaplık hizmetten sonra yüklendiyse (ya da JNI yeniden bağlandıysa) Rust hizmet
        // durumunu henüz bilmiyordur: mevcut/bekleyen hizmeti şimdi bildir.
        if (service != null || starting) command0Service(true)
        readyForLinks()
    }

    internal fun context(): Context? = appContext
    internal fun currentActivity(): android.app.Activity? = activity?.get()

    /**
     * Android 13+: bildirim izni ilk çalmada bir kez istenir. Çalma izne bağlı değildir; reddedilirse
     * ses ve oturum çalışır, yalnız bildirim/kilit ekranı kartı görünmez.
     */
    private fun askNotificationPermissionOnce() {
        val ctx = appContext ?: return
        if (android.os.Build.VERSION.SDK_INT < 33) return
        if (ctx.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) ==
            android.content.pm.PackageManager.PERMISSION_GRANTED
        ) return
        val prefs = ctx.getSharedPreferences("media", Context.MODE_PRIVATE)
        if (prefs.getBoolean("asked_notif", false)) return
        val act = activity?.get()
        if (act == null) {
            android.util.Log.w("flowy", "bildirim izni: etkinlik yok (bağlam=${ctx.javaClass.name})")
            return
        }
        prefs.edit().putBoolean("asked_notif", true).apply()
        act.runOnUiThread {
            try {
                act.requestPermissions(arrayOf(android.Manifest.permission.POST_NOTIFICATIONS), 4101)
            } catch (e: Exception) {
                android.util.Log.w("flowy", "bildirim izni istenemedi: $e")
            }
        }
    }

    /** Son kabul edilen anlık görüntünün sıra numarası (Rust merkezin kilidi altında verir). */
    private var lastSeq = 0L

    @JvmStatic
    @Synchronized
    fun update(
        hasTrack: Boolean, key: String, title: String, artist: String, album: String, artUri: String,
        durationMs: Long, positionMs: Long, playing: Boolean, hasNext: Boolean, hasPrev: Boolean, liked: Boolean,
        seq: Long,
    ) {
        // İletim sırası karışabilir (farklı Rust iş parçacıkları): eski görüntü yeniyi ezmez.
        if (seq <= lastSeq) return
        lastSeq = seq
        snapshot = MediaSnapshot(hasTrack, key, title, artist, album, artUri, durationMs, positionMs, playing, hasNext, hasPrev, liked)
        val rp = playing && hasTrack
        rustPlaying = rp
        // Her geri çağrı kendi "çalıyor" değerini taşır: art arda gelen güncellemeler paylaşılan
        // son değeri okuyup birbirinin durdurma onayını yutmaz.
        main.post { onSnapshot(rp) }
    }

    /** Durdurulmuş hizmette bekleyen çal isteği: hizmet ön plana geçip odak alınınca yürütülür. */
    @Volatile var pendingPlay = false

    private fun onSnapshot(rp: Boolean) {
        appContext?.let {
            MediaArtwork.refresh(it, snapshot.artUri)
            FlowyWidgetProvider.refreshAll(it)
        }
        if (snapshot.playing && snapshot.hasTrack) askNotificationPermissionOnce()
        val svc = service
        if (svc != null) {
            svc.refresh(rp)
            return
        }
        // Hizmet yalnız çalma başladığında (kullanıcının çal eylemi) başlatılır.
        if (snapshot.playing && snapshot.hasTrack) requestServiceStart()
    }

    /**
     * Ön plan hizmetini başlatır (yoksa oluşturur, durdurulmuşsa yeniden başlatır). Bekleyen
     * başlangıç de yaşam döngüsüne sayılır: onCreate/onStartCommand'dan önce Activity yok edilse de
     * Rust çekirdeği (çalar) kapatmaz. Her girişimin kimliği vardır: eski girişimin zaman aşımı
     * yenisini iptal edemez.
     */
    internal fun requestServiceStart() {
        if (starting) return
        val ctx = appContext ?: return
        starting = true
        val attempt = ++startAttempt
        command0Service(true)
        try {
            ContextCompat.startForegroundService(ctx, Intent(ctx, FlowyPlaybackService::class.java))
            main.postDelayed({
                if (attempt == startAttempt && starting) {
                    starting = false
                    if (service == null) command0Service(false)
                }
            }, 15_000)
        } catch (e: Exception) {
            starting = false
            if (service == null) command0Service(false)
            android.util.Log.w("flowy", "medya hizmeti başlatılamadı: $e")
        }
    }

    /** Hizmet bir başlatma isteğini aldı (onCreate ya da onStartCommand): bekleyen girişim biter. */
    internal fun serviceStarted() {
        starting = false
        startAttempt++
    }

    internal fun serviceCreated(s: FlowyPlaybackService) {
        service = s
        serviceStarted()
        command0Service(true)
    }

    internal fun serviceDestroyed(s: FlowyPlaybackService) {
        if (service === s) service = null
        // Yeni bir başlangıç beklerken eski örneğin yok oluşu "hizmet yok" diye bildirilmez.
        if (!starting) command0Service(false)
    }

    private fun command0Service(alive: Boolean) {
        try {
            nativeService(alive)
        } catch (e: UnsatisfiedLinkError) {
            android.util.Log.w("flowy", "Rust çalar henüz yüklü değil: $e")
        }
    }

    /** Oturum eylemi hemen yansısın diye yerel (iyimser) güncelleme; Rust'ın bildirimi düzeltir. */
    internal fun optimisticPlaying(playing: Boolean) {
        snapshot = snapshot.copy(playing = playing)
    }

    internal fun command(cmd: Int, arg: Long = 0) {
        try {
            nativeCommand(cmd, arg)
        } catch (e: UnsatisfiedLinkError) {
            android.util.Log.w("flowy", "Rust çalar henüz yüklü değil: $e")
        }
    }

    /** Rust çekirdeği çalışmıyor (`auto_browse::OFFLINE` ile aynı). */
    internal const val BROWSE_OFFLINE = "{\"offline\":true}"

    /**
     * Android Auto göz atma ağacı: `parent` kimliğinin çocukları (JSON dizi), Rust çekirdeği
     * yoksa [BROWSE_OFFLINE], kimlik bilinmiyorsa `null`. Depo okuması içerir: ana iş
     * parçacığında çağrılmaz.
     */
    internal fun browse(parent: String): String? = try {
        nativeBrowse(parent)
    } catch (e: UnsatisfiedLinkError) {
        android.util.Log.w("flowy", "Rust çalar henüz yüklü değil: $e")
        BROWSE_OFFLINE
    }

    /** Araçta seçilen öğe: klasörü o öğeden çalar. Ana iş parçacığında çağrılmaz. */
    internal fun playItem(mediaId: String): Boolean = try {
        nativePlayItem(mediaId)
    } catch (e: UnsatisfiedLinkError) {
        android.util.Log.w("flowy", "Rust çalar henüz yüklü değil: $e")
        false
    }

    /**
     * Kaydet/beğen: hedef parça anahtarı ve istenen durum Rust'a gider; Rust çalan parçaya karşı
     * ve uygulamadaki kalple aynı kurallarla doğrular (gecikmiş dokunuş başka parçayı değiştirmez).
     */
    internal fun like(key: String, liked: Boolean) {
        if (key.isEmpty()) return
        try {
            nativeLike(key, liked)
        } catch (e: UnsatisfiedLinkError) {
            android.util.Log.w("flowy", "Rust çalar henüz yüklü değil: $e")
        }
    }

    @JvmStatic
    external fun nativeLike(key: String, liked: Boolean)

    @JvmStatic
    external fun nativeIncoming(text: String, shared: Boolean)

    @JvmStatic
    external fun nativeCommand(cmd: Int, arg: Long)

    @JvmStatic
    external fun nativeBrowse(parent: String): String?

    @JvmStatic
    external fun nativePlayItem(mediaId: String): Boolean

    @JvmStatic
    external fun nativeService(alive: Boolean)
}
