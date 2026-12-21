package app.flowy

import android.content.Context
import android.net.ConnectivityManager
import android.util.Log

object NetBridge {
    private const val TAG = "FlowyNet"
    private var warned = false

    /**
     * Whether the active network is metered. No active network, an unknown state or a failed
     * query count as metered (the conservative answer: nothing is downloaded behind the user's
     * back). Needs `ACCESS_NETWORK_STATE`; a failure is logged once, never silent.
     */
    @JvmStatic
    fun metered(): Boolean = try {
        val manager = MediaBridge.context()?.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
        manager == null || manager.activeNetwork == null || manager.isActiveNetworkMetered
    } catch (e: Exception) {
        if (!warned) {
            warned = true
            Log.w(TAG, "Ağ durumu okunamadı (tarifeli sayılır)", e)
        }
        true
    }
}
