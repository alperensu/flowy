package app.flowy

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import androidx.media3.datasource.DataSourceBitmapLoader
import androidx.media3.session.MediaSession
import androidx.media3.session.MediaSessionService
import androidx.media3.session.MediaStyleNotificationHelper

/**
 * Ön plan medya hizmeti (mediaPlayback): bildirim, kilit ekranı, kulaklık düğmeleri, ses odağı ve
 * kulaklık çıkarılınca duraklatma. Çalma Rust'ta; bu sınıf yalnız platform oturumudur.
 */
class FlowyPlaybackService : MediaSessionService() {
    companion object {
        const val NOTIF_ID = 1001
        const val CHANNEL_ID = "flowy_media"
        const val ACTION_PREV = "app.flowy.PREV"
        const val ACTION_NEXT = "app.flowy.NEXT"
        const val ACTION_TOGGLE = "app.flowy.TOGGLE"
        const val ACTION_STOP = "app.flowy.STOP"
        const val EXTRA_TOKEN = "tok"
        /** Durdurmadan sonra bu süre içinde gelen (gecikmiş) "çalıyor" anlık görüntüleri yok sayılır. */
        private const val STOP_QUIET_MS = 1500L
    }

    private var player: BridgePlayer? = null
    private var session: MediaSession? = null
    private lateinit var audio: AudioManager
    private var focus: AudioFocusRequest? = null
    private var resumeOnGain = false
    private var ducked = false
    /** Durdur istendi: hizmet kapanıyor, bildirim yeniden ön plana alınmaz. */
    private var stopping = false
    private var stoppedAt = 0L
    private val main = Handler(Looper.getMainLooper())
    private var largeIcon: Bitmap? = null
    private var largeIconUri = ""
    private val bitmaps by lazy { DataSourceBitmapLoader(this) }

    private val noisy = object : BroadcastReceiver() {
        override fun onReceive(c: Context?, i: Intent?) = onBecomingNoisy()
    }

    /** Kulaklık çıkarıldı / Bluetooth koptu: sesi hoparlöre vermeden duraklat. */
    fun onBecomingNoisy() {
        if (MediaBridge.snapshot.playing) {
            android.util.Log.i("flowy", "ses yolu koptu (BECOMING_NOISY): duraklatılıyor")
            resumeOnGain = false
            MediaBridge.optimisticPlaying(false)
            MediaBridge.command(MediaBridge.CMD_PAUSE)
            player?.refresh()
            postNotification()
        }
    }

    private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
        main.post { onFocusChange(change) }
    }

    override fun onCreate() {
        super.onCreate()
        audio = getSystemService(Context.AUDIO_SERVICE) as AudioManager
        val p = BridgePlayer(Looper.getMainLooper()) { requestFocus() }
        player = p
        session = MediaSession.Builder(this, p).setId("flowy").build()
        createChannel()
        registerReceiver(noisy, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY))
        MediaBridge.serviceCreated(this)
    }

    private fun createChannel() {
        if (Build.VERSION.SDK_INT >= 26) {
            getSystemService(NotificationManager::class.java).createNotificationChannel(
                NotificationChannel(CHANNEL_ID, "Müzik çalma", NotificationManager.IMPORTANCE_LOW)
            )
        }
    }

    /**
     * startForegroundService'ten sonra 10 sn içinde startForeground şarttır; Media3'ün kendi bildirim
     * yöneticisi ilk durumda bildirimi göndermediği için bildirim bizde (aynı kimlik, MediaStyle:
     * kilit ekranı ve ayar panelindeki medya kartı oturuma bağlanır).
     */
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val act = intent?.action
        if (act != null && act.startsWith("app.flowy.") &&
            intent.getStringExtra(EXTRA_TOKEN) != MediaBridge.token
        ) {
            // Başka bir uygulamanın gönderdiği özel eylem: yok say (yalnız ön plan yükümlülüğü).
            android.util.Log.w("flowy", "güvenilmeyen hizmet eylemi yok sayıldı")
            stopping = false
            settleForeground()
            return START_NOT_STICKY
        }
        stopping = false
        when (act) {
            ACTION_PREV -> MediaBridge.command(MediaBridge.CMD_PREV)
            ACTION_NEXT -> MediaBridge.command(MediaBridge.CMD_NEXT)
            ACTION_TOGGLE -> {
                // Karar Rust'ta verilir (Oynat/Duraklat idempotenttir): gecikmiş durum ters çevirmez.
                if (MediaBridge.snapshot.playing) {
                    MediaBridge.optimisticPlaying(false)
                    MediaBridge.command(MediaBridge.CMD_PAUSE)
                } else if (requestFocus()) {
                    MediaBridge.optimisticPlaying(true)
                    MediaBridge.command(MediaBridge.CMD_PLAY)
                }
                player?.refresh()
            }
            ACTION_STOP -> {
                MediaBridge.optimisticPlaying(false)
                MediaBridge.command(MediaBridge.CMD_STOP)
                // Bu çağrı startForegroundService ile geldiyse önce startForeground gerekir.
                postNotification()
                stopPlayback()
                return START_NOT_STICKY
            }
        }
        val r = super.onStartCommand(intent, flags, startId)
        // Hizmet, çalma başladıktan sonra açılır: ses odağı burada da alınmalı; alınamazsa duraklat.
        if (MediaBridge.snapshot.playing && !requestFocus()) {
            resumeOnGain = false
            pauseForFocus()
        }
        settleForeground()
        return r
    }

    /** Ön plan yükümlülüğünü yerine getirir; çalacak parça yoksa hemen kapanır (boş bildirim kalmaz). */
    private fun settleForeground() {
        postNotification()
        if (!MediaBridge.snapshot.hasTrack) stopPlayback()
    }

    /**
     * Hizmeti ve bildirimi kesin kapatır (bildirim, medya oturumu ve kuyruk boşalması ortak yolu).
     * Bağlı bir MediaController hizmeti ayakta tutsa da ön plan kalkar ve bildirim yeniden gelmez.
     */
    fun stopPlayback() {
        stopping = true
        stoppedAt = android.os.SystemClock.uptimeMillis()
        resumeOnGain = false
        stopForeground(STOP_FOREGROUND_REMOVE)
        abandonFocus()
        stopSelf()
    }

    override fun onUpdateNotification(session: MediaSession, startInForegroundRequired: Boolean) {
        // Bildirimi kendimiz yönetiyoruz (bkz. onStartCommand).
    }

    private fun action(code: Int, icon: Int, title: String, act: String): NotificationCompat.Action {
        // Bildirim düğmeleri süreç başına rastgele belirteç taşır; belirtecsiz özel eylemler yok sayılır.
        val pi = PendingIntent.getForegroundService(
            this, code,
            Intent(this, FlowyPlaybackService::class.java).setAction(act)
                .putExtra(EXTRA_TOKEN, MediaBridge.token),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        return NotificationCompat.Action.Builder(icon, title, pi).build()
    }

    /** Kapak yalnız https ya da uygulamanın kendi dosya klasöründeki (yerel kapak önbelleği) dosyadır. */
    private fun artAllowed(u: Uri): Boolean = when (u.scheme) {
        "https" -> true
        "file" -> try {
            val base = filesDir.canonicalFile.path + java.io.File.separator
            java.io.File(u.path ?: "").canonicalFile.path.startsWith(base)
        } catch (_: Exception) {
            false
        }
        else -> false
    }

    private fun loadArtwork(uri: String) {
        if (uri == largeIconUri) return
        largeIconUri = uri
        // Kapaksız parçaya geçildiğinde önceki parçanın kapağı kalmasın.
        largeIcon = null
        if (uri.isEmpty()) return
        val parsed = Uri.parse(uri)
        if (!artAllowed(parsed)) {
            android.util.Log.w("flowy", "kapak adresi reddedildi (şema)")
            return
        }
        val f = bitmaps.loadBitmap(parsed)
        f.addListener({
            try {
                val bmp = f.get()
                if (largeIconUri == uri) {
                    largeIcon = bmp
                    postNotification()
                }
            } catch (e: Exception) {
                android.util.Log.w("flowy", "kapak yüklenemedi: $e")
            }
        }, ContextCompat.getMainExecutor(this))
    }

    private fun postNotification() {
        val sess = session ?: return
        if (stopping) return
        val s = MediaBridge.snapshot
        loadArtwork(s.artUri)
        val launch = packageManager.getLaunchIntentForPackage(packageName)
        val content = PendingIntent.getActivity(this, 0, launch, PendingIntent.FLAG_IMMUTABLE)
        val n = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(androidx.media3.session.R.drawable.media3_notification_small_icon)
            .setContentTitle(s.title.ifEmpty { "Flowy" })
            .setContentText(s.artist)
            .setSubText(s.album.ifEmpty { null })
            .setLargeIcon(largeIcon)
            .setContentIntent(content)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .setOngoing(s.playing)
            .setCategory(NotificationCompat.CATEGORY_TRANSPORT)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .addAction(action(1, android.R.drawable.ic_media_previous, "Önceki", ACTION_PREV))
            .addAction(
                if (s.playing) action(2, android.R.drawable.ic_media_pause, "Duraklat", ACTION_TOGGLE)
                else action(2, android.R.drawable.ic_media_play, "Çal", ACTION_TOGGLE)
            )
            .addAction(action(3, android.R.drawable.ic_media_next, "Sonraki", ACTION_NEXT))
            .addAction(action(4, android.R.drawable.ic_menu_close_clear_cancel, "Kapat", ACTION_STOP))
            .setStyle(MediaStyleNotificationHelper.MediaStyle(sess).setShowActionsInCompactView(0, 1, 2))
            .build()
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(NOTIF_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
        } else {
            startForeground(NOTIF_ID, n)
        }
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaSession? = session

    /** Rust'tan yeni anlık görüntü geldi. */
    fun refresh() {
        val s = MediaBridge.snapshot
        if (stopping) {
            // Durdurulduktan hemen sonra gelen gecikmiş "çalıyor" durumu hizmeti geri getirmez; yeni
            // bir çalma isteği ise hizmeti yeniden ön plana alır.
            if (!s.playing || !s.hasTrack ||
                android.os.SystemClock.uptimeMillis() - stoppedAt < STOP_QUIET_MS
            ) return
            stopping = false
            ContextCompat.startForegroundService(this, Intent(this, FlowyPlaybackService::class.java))
            return
        }
        if (s.playing) {
            // Ses odağı alınamazsa (arama, başka uygulama) Rust çalması başlamış olsa da duraklatılır.
            if (!requestFocus()) {
                android.util.Log.i("flowy", "ses odağı verilmedi: çalma duraklatılıyor")
                resumeOnGain = false
                pauseForFocus()
            }
        } else if (!resumeOnGain) {
            abandonFocus()
        }
        player?.refresh()
        if (!s.hasTrack) {
            // Kuyruk boşaldı: hizmet ve bildirim kalkar; sonraki çalmada yeniden başlar.
            stopPlayback()
            return
        }
        postNotification()
    }

    private fun requestFocus(): Boolean {
        if (focus != null) return true
        val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
            )
            .setOnAudioFocusChangeListener(focusListener, main)
            .setWillPauseWhenDucked(false)
            .build()
        val ok = audio.requestAudioFocus(req) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
        if (ok) focus = req
        return ok
    }

    private fun abandonFocus() {
        focus?.let { audio.abandonAudioFocusRequest(it) }
        focus = null
    }

    private fun onFocusChange(change: Int) {
        android.util.Log.i("flowy", "ses odağı değişti: $change")
        when (change) {
            AudioManager.AUDIOFOCUS_LOSS -> {
                restoreDuck()
                resumeOnGain = false
                pauseForFocus()
                abandonFocus()
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                restoreDuck()
                resumeOnGain = MediaBridge.snapshot.playing || resumeOnGain
                pauseForFocus()
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                if (MediaBridge.snapshot.playing && !ducked) {
                    ducked = true
                    MediaBridge.command(MediaBridge.CMD_DUCK, 1)
                }
            }
            AudioManager.AUDIOFOCUS_GAIN -> {
                restoreDuck()
                if (resumeOnGain) {
                    resumeOnGain = false
                    MediaBridge.optimisticPlaying(true)
                    MediaBridge.command(MediaBridge.CMD_PLAY)
                    player?.refresh()
                    postNotification()
                }
            }
        }
    }

    /** Kısılmış ses varsa kullanıcının düzeyine döndürür (kalıcı/geçici kayıpta kısık kalmasın). */
    private fun restoreDuck() {
        if (ducked) {
            ducked = false
            MediaBridge.command(MediaBridge.CMD_DUCK, 0)
        }
    }

    private fun pauseForFocus() {
        if (MediaBridge.snapshot.playing) {
            MediaBridge.optimisticPlaying(false)
            MediaBridge.command(MediaBridge.CMD_PAUSE)
            player?.refresh()
            postNotification()
        }
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        // Uygulama son uygulamalardan kaydırıldı: çalmıyorsa hizmet kalmasın.
        if (!MediaBridge.snapshot.playing) stopPlayback()
    }

    override fun onDestroy() {
        try { unregisterReceiver(noisy) } catch (_: Exception) {}
        if (ducked) MediaBridge.command(MediaBridge.CMD_DUCK, 0)
        abandonFocus()
        session?.release()
        session = null
        player = null
        MediaBridge.serviceDestroyed(this)
        super.onDestroy()
    }
}
