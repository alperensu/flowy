package app.flowy

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.os.Build

/**
 * PackageInstaller oturum sonucu. `PENDING_USER_ACTION`: sistemin "Yükle" penceresi açılır
 * (kullanıcı onayı şarttır). Sonuç kodları Rust `android_update::status` ile aynıdır.
 */
class UpdateReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                @Suppress("DEPRECATION")
                val confirm: Intent? = if (Build.VERSION.SDK_INT >= 33) {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)
                } else {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT)
                }
                if (confirm == null) {
                    UpdateBridge.deliver(8)
                    return
                }
                try {
                    context.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                    UpdateBridge.deliver(1)
                } catch (e: Exception) {
                    android.util.Log.w("flowy", "kurulum penceresi açılamadı: $e")
                    UpdateBridge.deliver(8)
                }
            }
            PackageInstaller.STATUS_SUCCESS -> UpdateBridge.deliver(0)
            PackageInstaller.STATUS_FAILURE_ABORTED -> UpdateBridge.deliver(2)
            PackageInstaller.STATUS_FAILURE_BLOCKED -> UpdateBridge.deliver(3)
            PackageInstaller.STATUS_FAILURE_CONFLICT -> UpdateBridge.deliver(4)
            PackageInstaller.STATUS_FAILURE_INCOMPATIBLE -> UpdateBridge.deliver(5)
            PackageInstaller.STATUS_FAILURE_STORAGE -> UpdateBridge.deliver(6)
            else -> UpdateBridge.deliver(8)
        }
    }
}
