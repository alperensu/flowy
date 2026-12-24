package app.flowy

import android.app.NativeActivity
import android.content.Intent
import android.os.Bundle

/** Yalnız URI/metin alır; hiçbir harici Intent veya dosyayı aktarmadan Rust doğrulamasına verir. */
class FlowyActivity : NativeActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        if (savedInstanceState == null) accept(intent)
        super.onCreate(savedInstanceState)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        accept(intent)
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        if (!PlatformBridge.onPermissionResult(requestCode, grantResults)) {
            super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        }
    }

    private fun accept(intent: Intent?) {
        try {
            when (intent?.action) {
                Intent.ACTION_VIEW -> intent.dataString?.takeIf { it.length <= 256 }?.let {
                    MediaBridge.incoming(it, false)
                }
                Intent.ACTION_SEND -> if (intent.type == "text/plain") {
                    intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.takeIf { it.length <= 4096 }?.let {
                        MediaBridge.incoming(it.toString(), true)
                    }
                }
            }
        } catch (_: RuntimeException) {
            // Geçersiz veya kötü biçimli Bundle.
        }
    }
}
