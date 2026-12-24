package app.flowy

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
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

    private var listening = false

    /**
     * Reports every change of the default network (Wi-Fi joined or left, metered or not) to the
     * core, so waiting downloads look again at once. Registered once; a failure is logged and the
     * core then only notices the change at its next periodic look.
     */
    @JvmStatic
    @Synchronized
    fun listen() {
        if (listening) return
        try {
            val manager = MediaBridge.context()?.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
                ?: return
            manager.registerDefaultNetworkCallback(object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) = changed()
                override fun onLost(network: Network) {
                    if (network == working) working = null
                    changed()
                }
                override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
                    changed()
                    reaches(network, caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED))
                }
            })
            listening = true
        } catch (e: Exception) {
            Log.w(TAG, "Ağ değişikliği dinlenemiyor", e)
        }
    }

    /** Last answer reported: only a real change (metered or not) reaches the core. */
    @Volatile private var lastMetered: Boolean? = null

    private fun changed() {
        val now = metered()
        if (lastMetered == now) return
        lastMetered = now
        try {
            nativeNetworkChanged()
        } catch (e: Throwable) {
            Log.w(TAG, "Ağ değişikliği bildirilemedi", e)
        }
    }

    /** The default network known to reach the internet; touched only by the network callback. */
    private var working: Network? = null

    /**
     * Reports once that a working network took over. [changed] cannot tell this: "no network"
     * and "mobile data" are both metered, and Wi-Fi is reported before it reaches the internet.
     */
    private fun reaches(network: Network, validated: Boolean) {
        if (!validated) {
            working = null
            return
        }
        if (network == working) return
        working = network
        try {
            nativeNetworkBack()
        } catch (e: Throwable) {
            Log.w(TAG, "Bağlantının döndüğü bildirilemedi", e)
        }
    }

    @JvmStatic
    external fun nativeNetworkChanged()

    @JvmStatic
    external fun nativeNetworkBack()
}
