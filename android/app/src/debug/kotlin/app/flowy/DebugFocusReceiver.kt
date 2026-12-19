package app.flowy

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager

/** adb shell am broadcast -a app.flowy.debug.FOCUS --es kind loss|transient|duck|release */
class DebugFocusReceiver : BroadcastReceiver() {
    companion object { private var req: AudioFocusRequest? = null }

    override fun onReceive(c: Context, i: Intent) {
        if (i.getStringExtra("kind") == "saf_release") {
            // Kurtarma durumunu denemek için kalıcı klasör izinlerini bırakır.
            SafBridge.releaseGrants()
            return
        }
        if (i.getStringExtra("kind") == "noisy") {
            // Sistem yayını kabuktan gönderilemez: aynı işleyiciyi doğrudan çağır.
            MediaBridge.service?.onBecomingNoisy()
            return
        }
        val am = c.getSystemService(Context.AUDIO_SERVICE) as AudioManager
        req?.let { am.abandonAudioFocusRequest(it) }
        req = null
        val gain = when (i.getStringExtra("kind")) {
            "loss" -> AudioManager.AUDIOFOCUS_GAIN
            "transient" -> AudioManager.AUDIOFOCUS_GAIN_TRANSIENT
            "duck" -> AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK
            else -> return
        }
        val r = AudioFocusRequest.Builder(gain)
            .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
            .setOnAudioFocusChangeListener { }
            .build()
        val ok = am.requestAudioFocus(r)
        req = r
        android.util.Log.i("flowy", "hata ayıklama ses odağı istendi: $gain -> $ok")
    }
}
