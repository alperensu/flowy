package app.flowy

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import android.os.Bundle
import androidx.media3.session.CommandButton
import androidx.media3.session.MediaLibraryService
import androidx.media3.session.MediaLibraryService.MediaLibrarySession
import androidx.media3.session.MediaSession
import androidx.media3.session.SessionCommand
import androidx.media3.session.MediaStyleNotificationHelper

/**
 * Ön plan medya hizmeti (mediaPlayback): bildirim, kilit ekranı, kulaklık düğmeleri, ses odağı ve
 * kulaklık çıkarılınca duraklatma. Çalma Rust'ta; bu sınıf yalnız platform oturumudur.
 */
class FlowyPlaybackService : MediaLibraryService() {
    companion object {
        const val NOTIF_ID = 1001
        const val CHANNEL_ID = "flowy_media"
        const val ACTION_PREV = "app.flowy.PREV"
        const val ACTION_NEXT = "app.flowy.NEXT"
        const val ACTION_TOGGLE = "app.flowy.TOGGLE"
        const val ACTION_LIKE = "app.flowy.LIKE"
        const val ACTION_STOP = "app.flowy.STOP"
        const val EXTRA_TOKEN = "tok"
        const val EXTRA_KEY = "key"
        const val EXTRA_LIKED = "liked"
        /** Durdurma onayı hiç gelmezse (Rust ek durum bildirmezse) yok sayma en geç bu sürede biter. */
        private const val STOP_ACK_MAX_MS = 5000L
    }

    private var player: BridgePlayer? = null
    private var session: MediaLibrarySession? = null
    private var library: AutoLibrary? = null
    private lateinit var audio: AudioManager
    private var focus: AudioFocusRequest? = null
    /** Odak şu an bizde mi; geçici kayıpta (arama, gezinme sesi) istek durur ama odak başkasındadır. */
    private var focusHeld = false
    private var resumeOnGain = false
    private var ducked = false
    /** Durdur istendi: hizmet kapanıyor, bildirim yeniden ön plana alınmaz. */
    private var stopping = false
    private var stoppedAt = 0L
    /** Durdurma anında Rust hâlâ "çalıyor" diyordu: "çalmıyor" onayı gelene kadar eski durum yok sayılır. */
    private var stopAckPending = false
    /** Bu örnek, uygulamanın kendi (belirteçli ya da eylemsiz) başlatma isteğini aldı mı. */
    private var legit = false
    private val main = Handler(Looper.getMainLooper())
    private val likeCommand = SessionCommand(ACTION_LIKE, Bundle.EMPTY)
    private var lastLike: Pair<Boolean, Boolean>? = null

    private fun likeButton(): CommandButton {
        val s = MediaBridge.snapshot
        return CommandButton.Builder()
            .setSessionCommand(likeCommand)
            .setIconResId(if (s.liked) R.drawable.ic_saved else R.drawable.ic_save)
            .setDisplayName(getString(if (s.liked) R.string.unsave else R.string.save))
            .setEnabled(s.hasTrack)
            .build()
    }

    /**
     * Oturumun "Kaydet" düğmesi. Bağlantı ve güven kararı [AutoLibrary.onConnect]'te: düğme ve
     * komut yalnız tam güvenilen denetleyicilere (sistem medya kartı, uygulamanın kendisi,
     * platformun güvendiği ve doğrulanmış araç denetleyicileri) verilir; diğerleri reddedilir ya
     * da (yalnız platformun eski denetleyicisi) özel komutsuz çalma denetimi alır.
     */
    private val likeExtras = object : AutoLibrary.SessionExtras {
        override val command: SessionCommand get() = likeCommand
        override fun layout(): List<CommandButton> = listOf(likeButton())
        override fun run(args: Bundle): Boolean {
            val s = MediaBridge.snapshot
            if (!s.hasTrack) return false
            // Denetleyici hedefi bildirdiyse o, yoksa komutun alındığı andaki parça ve ters durum.
            val key = args.getString(EXTRA_KEY) ?: s.key
            val liked = if (args.containsKey(EXTRA_LIKED)) args.getBoolean(EXTRA_LIKED) else !s.liked
            MediaBridge.like(key, liked)
            return true
        }
    }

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
        val p = BridgePlayer(Looper.getMainLooper()) { wantPlay() }
        player = p
        val lib = AutoLibrary(this, likeExtras)
        library = lib
        // Kitaplık oturumu: bildirim/kilit ekranı aynı oturumla sürer; Android Auto ağaca göz atar.
        session = MediaLibrarySession.Builder(this, p, lib).setId("flowy").build()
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
        MediaBridge.serviceStarted()
        if (act != null && act.startsWith("app.flowy.") &&
            intent.getStringExtra(EXTRA_TOKEN) != MediaBridge.token
        ) {
            // Başka bir uygulamanın gönderdiği özel eylem: yok say. Durdurulmuş/boş hizmetin
            // bildirimi yeniden oluşmaz: ön plan yükümlülüğü geçici bildirimle karşılanıp hemen kapanır.
            android.util.Log.w("flowy", "güvenilmeyen hizmet eylemi yok sayıldı")
            if (!legit || stopping || !MediaBridge.snapshot.hasTrack) {
                // Yetkisiz istekle (yeniden) oluşan hizmet bildirim bırakmaz: geçici bildirim + hemen kapan.
                postNotification(force = true)
                stopPlayback()
            } else {
                postNotification()
            }
            return START_NOT_STICKY
        }
        if (act == ACTION_STOP) {
            MediaBridge.optimisticPlaying(false)
            MediaBridge.command(MediaBridge.CMD_STOP)
            // Bu çağrı startForegroundService ile geldiyse önce startForeground gerekir.
            postNotification(force = true)
            stopPlayback()
            return START_NOT_STICKY
        }
        legit = true
        // Önce ön plana geç, sonra ses odağını iste, sonra çal (Android 15: ön plan hizmeti
        // olmadan arka plandaki uygulamanın odak isteği reddedilebilir).
        stopping = false
        stopAckPending = false
        postNotification()
        when (act) {
            ACTION_PREV -> MediaBridge.command(MediaBridge.CMD_PREV)
            ACTION_NEXT -> MediaBridge.command(MediaBridge.CMD_NEXT)
            ACTION_LIKE -> {
                // Bildirimin gösterdiği parça + istenen durum: yürütmede Rust doğrular.
                val key = intent?.getStringExtra(EXTRA_KEY)
                if (intent != null && key != null && intent.hasExtra(EXTRA_LIKED)) {
                    MediaBridge.like(key, intent.getBooleanExtra(EXTRA_LIKED, false))
                }
            }
            ACTION_TOGGLE -> {
                // Karar Rust'ta verilir (Oynat/Duraklat son isteği izler): gecikmiş durum ters çevirmez.
                if (MediaBridge.snapshot.playing) {
                    MediaBridge.optimisticPlaying(false)
                    MediaBridge.command(MediaBridge.CMD_PAUSE)
                } else if (requestFocus()) {
                    MediaBridge.optimisticPlaying(true)
                    MediaBridge.command(MediaBridge.CMD_PLAY)
                }
                player?.refresh()
            }
        }
        if (MediaBridge.pendingPlay) {
            MediaBridge.pendingPlay = false
            if (requestFocus()) {
                MediaBridge.optimisticPlaying(true)
                MediaBridge.command(MediaBridge.CMD_PLAY)
            }
        }
        val r = super.onStartCommand(intent, flags, startId)
        // Hizmet, çalma başladıktan sonra açılır: odak burada (ön plandan sonra) alınır; alınamazsa duraklat.
        if (MediaBridge.snapshot.playing && focus == null && !requestFocus()) {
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
        // Rust durdurma komutunu henüz işlemediyse (hâlâ "çalıyor"), onayı bekle: gecikmiş durum
        // hizmeti geri getirmez; onaydan sonra gelen gerçek bir çal isteği getirir.
        stopAckPending = MediaBridge.rustPlaying
        resumeOnGain = false
        stopForeground(STOP_FOREGROUND_REMOVE)
        abandonFocus()
        stopSelf()
    }

    override fun onUpdateNotification(session: MediaSession, startInForegroundRequired: Boolean) {
        // Bildirimi kendimiz yönetiyoruz (bkz. onStartCommand).
    }

    private fun action(code: Int, icon: Int, title: String, act: String,
        extras: Intent.() -> Unit = {}): NotificationCompat.Action {
        // Bildirim düğmeleri süreç başına rastgele belirteç taşır; belirtecsiz özel eylemler yok sayılır.
        val pi = PendingIntent.getForegroundService(
            this, code,
            Intent(this, FlowyPlaybackService::class.java).setAction(act)
                .putExtra(EXTRA_TOKEN, MediaBridge.token).apply(extras),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        return NotificationCompat.Action.Builder(icon, title, pi).build()
    }

    fun artworkChanged() {
        player?.refresh()
        postNotification()
    }

    /** Kilit ekranı sürümü: parça, sanatçı, kapak, beğeni durumu ve düğmeler yok. */
    private fun publicNotification(): android.app.Notification =
        NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_flowy)
            .setContentTitle("Flowy")
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .build()

    private fun postNotification(force: Boolean = false) {
        val sess = session ?: return
        if (stopping && !force) return
        val s = MediaBridge.snapshot
        MediaArtwork.refresh(this, s.artUri)
        val liked = s.hasTrack to s.liked
        if (lastLike != liked) {
            lastLike = liked
            sess.setCustomLayout(listOf(likeButton()))
        }
        val launch = packageManager.getLaunchIntentForPackage(packageName)
        val content = PendingIntent.getActivity(this, 0, launch, PendingIntent.FLAG_IMMUTABLE)
        val n = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_flowy)
            .setContentTitle(s.title.ifEmpty { "Flowy" })
            .setContentText(s.artist)
            .setSubText(s.album.ifEmpty { null })
            .setLargeIcon(MediaArtwork.bitmapFor(s.artUri) ?: MediaArtwork.placeholder(this))
            .setContentIntent(content)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .setOngoing(s.playing)
            .setCategory(NotificationCompat.CATEGORY_TRANSPORT)
            // Kilit ekranında parça adı, kapak ve beğeni durumu gizlenir; yalnız sade sürüm görünür.
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(publicNotification())
            .addAction(action(1, android.R.drawable.ic_media_previous, "Önceki", ACTION_PREV))
            .addAction(
                if (s.playing) action(2, android.R.drawable.ic_media_pause, "Duraklat", ACTION_TOGGLE)
                else action(2, android.R.drawable.ic_media_play, "Çal", ACTION_TOGGLE)
            )
            .addAction(action(3, android.R.drawable.ic_media_next, "Sonraki", ACTION_NEXT))
            .addAction(action(5, if (s.liked) R.drawable.ic_saved else R.drawable.ic_save,
                getString(if (s.liked) R.string.unsave else R.string.save), ACTION_LIKE) {
                putExtra(EXTRA_KEY, s.key)
                putExtra(EXTRA_LIKED, !s.liked)
            })
            .addAction(action(4, android.R.drawable.ic_menu_close_clear_cancel, "Kapat", ACTION_STOP))
            .setStyle(MediaStyleNotificationHelper.MediaStyle(sess).setShowActionsInCompactView(0, 1, 2))
            .build()
        // Android Auto hizmete yalnız bağlanabilir (başlatma isteği yok): arka planda ön plana
        // geçiş sistemce reddedilirse süreç çökmez, çalma bildirimsiz sürer.
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(NOTIF_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
            } else {
                startForeground(NOTIF_ID, n)
            }
        } catch (e: IllegalStateException) {
            android.util.Log.w("flowy", "ön plana geçilemedi: ${e.javaClass.simpleName}")
        }
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaLibrarySession? = session

    /** Rust'tan yeni anlık görüntü geldi. */
    fun refresh(rustPlayingNow: Boolean = MediaBridge.rustPlaying) {
        val s = MediaBridge.snapshot
        if (stopping) {
            // Durdurma sonrası: Rust'ın "çalmıyor" onayı (nesil) görülene kadar gecikmiş "çalıyor"
            // durumu yok sayılır; onaydan sonra gelen "çalıyor" gerçek bir çal isteğidir ve hizmeti
            // yeniden ön plana alır.
            if (stopAckPending) {
                if (!rustPlayingNow ||
                    android.os.SystemClock.uptimeMillis() - stoppedAt > STOP_ACK_MAX_MS
                ) stopAckPending = false
                return
            }
            if (!rustPlayingNow) return
            MediaBridge.requestServiceStart()
            return
        }
        if (s.playing) {
            // Ses odağı alınamazsa (arama, başka uygulama) Rust çalması başlamış olsa da duraklatılır.
            // Geçici kayıpta yeniden istenmez: gecikmiş bir "çalıyor" durumu odağı geri çalmasın.
            if (focus == null && !requestFocus()) {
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

    /** Oturumdan gelen çal isteği: durdurulmuş hizmet yeniden başlatılır, sonra odak istenir. */
    private fun wantPlay(): Boolean {
        if (stopping) {
            // Hizmet kapanıyor/kapalı: isteği beklet; yeniden başlayan onStartCommand ön plana geçer,
            // odağı ister ve çalar. Burada (ön plan yokken) odak istenmez.
            stopAckPending = false
            MediaBridge.pendingPlay = true
            MediaBridge.requestServiceStart()
            return false
        }
        if (requestFocus()) return true
        // Android 15 odağı yalnız öndeki uygulamaya ya da ön plan hizmetine verir. Sistem hizmeti
        // sessizce ön plandan düşürdüyse istek reddedilir: öne geç, bir kez daha iste.
        postNotification()
        val ok = requestFocus()
        android.util.Log.w("flowy", "ses odağı ilk istekte verilmedi; ikinci istek: $ok")
        return ok
    }

    private fun requestFocus(): Boolean {
        if (focus != null && focusHeld) return true
        val req = focus ?: AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
            )
            .setOnAudioFocusChangeListener(focusListener, main)
            // Kısmayı uygulama yapar (Rust, DUCK_FACTOR): sistemin kısması müziği neredeyse susturur.
            .setWillPauseWhenDucked(true)
            .build()
        val ok = audio.requestAudioFocus(req) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
        if (ok) {
            focus = req
            focusHeld = true
            resumeOnGain = false
            restoreDuck()
        }
        return ok
    }

    private fun abandonFocus() {
        focus?.let { audio.abandonAudioFocusRequest(it) }
        focus = null
        focusHeld = false
        // Odak bırakılınca GAIN gelmez: kısılmış ses burada açılır, sonraki çalma yarım kalmaz.
        restoreDuck()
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
                focusHeld = false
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
                focusHeld = true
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
        library?.release()
        library = null
        player = null
        MediaBridge.serviceDestroyed(this)
        super.onDestroy()
    }
}
