package app.flowy

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

/**
 * Güncelleme indirmesi sürerken süreci "ön plan" tutan küçük hizmet (dataSync).
 * Yalnız indirme etkinken çalışır; Android, arka plandaki önbellek sürecinin ağını keser
 * (`blocked=APP_BACKGROUND`), ön plan hizmeti bunu önler. İndirme Rust'ta yapılır; bu yalnız
 * bildirimi gösterir. Bildirim izni reddedilse de hizmet çalışır (yalnız bildirim görünmez).
 * Medya (Media3) hizmetiyle ilgisi yoktur.
 */
class UpdateDownloadService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (!wanted) {
            // Başlatma ile durdurma yarıştı: indirme zaten bitti.
            stopSelf()
            return START_NOT_STICKY
        }
        instance = this
        val n = build(this, percent, text)
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(NOTIFICATION_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
            } else {
                startForeground(NOTIFICATION_ID, n)
            }
        } catch (e: Exception) {
            android.util.Log.w("flowy", "güncelleme ön plan hizmeti başlatılamadı: $e")
            wanted = false
            stopSelf()
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        if (instance === this) instance = null
        super.onDestroy()
    }

    companion object {
        private const val CHANNEL_ID = "flowy_update_download"
        private const val NOTIFICATION_ID = 7702

        @Volatile private var wanted = false
        @Volatile private var percent = 0
        @Volatile private var text = ""
        @Volatile private var instance: UpdateDownloadService? = null

        private fun build(c: Context, pct: Int, msg: String): Notification {
            val nm = c.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            if (Build.VERSION.SDK_INT >= 26) {
                nm.createNotificationChannel(
                    NotificationChannel(CHANNEL_ID, "Flowy güncellemesi", NotificationManager.IMPORTANCE_LOW)
                )
            }
            val launch = c.packageManager.getLaunchIntentForPackage(c.packageName)
            val pi = launch?.let {
                PendingIntent.getActivity(
                    c, NOTIFICATION_ID, it, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
                )
            }
            return (if (Build.VERSION.SDK_INT >= 26) Notification.Builder(c, CHANNEL_ID)
            else @Suppress("DEPRECATION") Notification.Builder(c))
                .setSmallIcon(R.drawable.ic_stat_flowy)
                .setContentTitle(msg)
                .setProgress(100, pct.coerceIn(0, 100), false)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setContentIntent(pi)
                .build()
        }

        /**
         * İndirme başladı/ilerledi (`pct` 0..100) ya da bitti (`pct < 0`). Hizmet yalnız Flowy
         * görünürken başlatılır (Android 12+ ön plan hizmeti kısıtı); başlatılamazsa indirme
         * yine sürer, kesilirse Range ile devam eder.
         */
        @JvmStatic
        fun update(c: Context, pct: Int, msg: String, canStart: Boolean) {
            if (pct < 0) {
                wanted = false
                instance?.stopForeground(true)
                instance?.stopSelf()
                if (instance == null) {
                    try {
                        c.stopService(Intent(c, UpdateDownloadService::class.java))
                    } catch (_: Exception) {
                    }
                }
                return
            }
            percent = pct
            text = msg
            val running = instance
            if (running != null) {
                try {
                    val nm = c.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                    nm.notify(NOTIFICATION_ID, build(c, pct, msg))
                } catch (_: Exception) {
                }
                return
            }
            if (wanted || !canStart) return
            wanted = true
            try {
                val i = Intent(c, UpdateDownloadService::class.java)
                if (Build.VERSION.SDK_INT >= 26) c.startForegroundService(i) else c.startService(i)
            } catch (e: Exception) {
                wanted = false
                android.util.Log.w("flowy", "güncelleme hizmeti başlatılamadı: $e")
            }
        }
    }
}
