package app.flowy

import android.content.Context
import android.net.ConnectivityManager

object NetBridge {
    /** No active network or unknown state is treated conservatively as metered. */
    @JvmStatic
    fun metered(): Boolean = try {
        val manager = MediaBridge.context()?.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
        manager == null || manager.activeNetwork == null || manager.isActiveNetworkMetered
    } catch (_: Exception) {
        true
    }
}
