package app.flowy

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.os.Build

/**
 * PackageInstaller oturum sonucu. `PENDING_USER_ACTION`: sistemin "Yükle" penceresi, Flowy önde
 * ise hemen, değilse bildirimle / Flowy öne gelince açılır (kullanıcı onayı şarttır). Sonuç
 * kodları Rust `android_update::status` ile aynıdır (9: onay arka planda bekliyor).
 */
class UpdateReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        // Oturum denetimi ve durum değişimi tek kilit altında: install() ile yarışmaz.
        synchronized(UpdateBridge.SESSION_LOCK) { handle(context, intent) }
    }

    private fun handle(context: Context, intent: Intent) {
        // Yalnız etkin oturumun sonucu işlenir: terk edilmiş eski oturumdan gecikmiş bir bildirim
        // yeni oturumun onay bildirimini silemez ya da durumunu ezemez.
        val session = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1)
        if (session < 0 || session != UpdateBridge.activeSession) {
            android.util.Log.i("flowy", "eski kurulum oturumu sonucu yok sayıldı: $session")
            return
        }
        when (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                @Suppress("DEPRECATION")
                val confirm: Intent? = if (Build.VERSION.SDK_INT >= 33) {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)
                } else {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT)
                }
                if (confirm == null) {
                    UpdateBridge.deliver(8, session)
                    return
                }
                UpdateBridge.deliver(if (UpdateBridge.onPendingUserAction(context, confirm)) 1 else 9, session)
            }
            else -> {
                UpdateBridge.activeSession = -1
                UpdateBridge.clearPending(context)
                UpdateBridge.deliver(
                    when (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
                        PackageInstaller.STATUS_SUCCESS -> 0
                        PackageInstaller.STATUS_FAILURE_ABORTED -> 2
                        PackageInstaller.STATUS_FAILURE_BLOCKED -> 3
                        PackageInstaller.STATUS_FAILURE_CONFLICT -> 4
                        PackageInstaller.STATUS_FAILURE_INCOMPATIBLE -> 5
                        PackageInstaller.STATUS_FAILURE_STORAGE -> 6
                        else -> 8
                    },
                    session
                )
            }
        }
    }
}
