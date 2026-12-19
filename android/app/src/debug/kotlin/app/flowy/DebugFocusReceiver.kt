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
        if (i.getStringExtra("kind") == "pipe_stall") {
            // Hiç veri yazmayan pipe: kopya süre sınırında iptal edilmeli, çağıran takılmamalı.
            val pipe = android.os.ParcelFileDescriptor.createPipe()
            val t0 = android.os.SystemClock.uptimeMillis()
            val fd = SafBridge.seekableFd(pipe[0], 2000)
            android.util.Log.i("flowy", "pipe_stall: kod $fd, ${android.os.SystemClock.uptimeMillis() - t0} ms")
            try { pipe[1].close() } catch (_: Exception) {}
            return
        }
        if (i.getStringExtra("kind") == "pipe_test") {
            // Aranamayan (pipe) kaynak: SafBridge.seekableFd kopyalayıp aranabilir dosya vermeli.
            val path = i.getStringExtra("path") ?: return
            val pipe = android.os.ParcelFileDescriptor.createPipe()
            val writer = Thread {
                try {
                    java.io.FileInputStream(path).use { src ->
                        android.os.ParcelFileDescriptor.AutoCloseOutputStream(pipe[1]).use { src.copyTo(it) }
                    }
                } catch (e: Exception) { android.util.Log.w("flowy", "pipe yazıcı: $e") }
            }
            writer.start()
            val fd = SafBridge.seekableFd(pipe[0])
            if (fd < 0) {
                android.util.Log.i("flowy", "pipe_test: hata kodu $fd")
            } else {
                val pfd = android.os.ParcelFileDescriptor.adoptFd(fd)
                val seek = try { android.system.Os.lseek(pfd.fileDescriptor, 0, android.system.OsConstants.SEEK_END) } catch (e: Exception) { -1L }
                android.util.Log.i("flowy", "pipe_test: aranabilir boyut=$seek (kaynak=${java.io.File(path).length()})")
                pfd.close()
            }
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
