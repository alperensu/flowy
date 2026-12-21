package app.flowy

import android.Manifest
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.os.Bundle
import android.util.Size
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Eşleşme karekodu tarayıcısı: CameraX önizlemesi + zxing çözümü (Google Play Hizmetleri/ML Kit
 * YOK; Google'sız telefonlarda da çalışır). Kamera izni yalnız bu ekran açılınca istenir. İlk
 * çözülen QR'ın metni Rust'a verilir ve ekran kapanır; geri/Vazgeç hiçbir şey döndürmez.
 */
class ScanActivity : ComponentActivity() {
    private val delivered = AtomicBoolean(false)
    private var analysisExecutor: ExecutorService? = null
    private var provider: ProcessCameraProvider? = null
    private lateinit var preview: PreviewView

    private val askCamera =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) startCamera() else finishWith(QrBridge.PERMISSION_DENIED, null)
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        // Süreç öldürülüp etkinlik geri yüklendiyse sonuç bekleyen Rust tarafı kalmamıştır.
        if (savedInstanceState != null) {
            delivered.set(true)
            finish()
            return
        }
        if (!packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)) {
            finishWith(QrBridge.UNAVAILABLE, null)
            return
        }
        buildUi(
            intent.getStringExtra(QrBridge.EXTRA_HINT).orEmpty(),
            intent.getStringExtra(QrBridge.EXTRA_CANCEL).orEmpty().ifBlank { "X" },
        )
        if (checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            startCamera()
        } else {
            askCamera.launch(Manifest.permission.CAMERA)
        }
    }

    private fun buildUi(hint: String, cancel: String) {
        val dp = resources.displayMetrics.density
        val root = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }
        preview = PreviewView(this).apply {
            implementationMode = PreviewView.ImplementationMode.COMPATIBLE
            scaleType = PreviewView.ScaleType.FILL_CENTER
        }
        root.addView(preview, ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)

        // Hedef çerçeve: yalnız görsel yönerge (tarama tüm kareyi okur).
        val side = (minOf(resources.displayMetrics.widthPixels, resources.displayMetrics.heightPixels) * 0.66f).toInt()
        val frame = View(this).apply {
            background = GradientDrawable().apply {
                setColor(Color.TRANSPARENT)
                setStroke((3 * dp).toInt(), Color.WHITE)
                cornerRadius = 16 * dp
            }
        }
        root.addView(frame, FrameLayout.LayoutParams(side, side, Gravity.CENTER))

        val label = TextView(this).apply {
            text = hint
            setTextColor(Color.WHITE)
            textSize = 16f
            gravity = Gravity.CENTER
            setBackgroundColor(0x99000000.toInt())
            val pad = (14 * dp).toInt()
            setPadding(pad, pad, pad, pad)
        }
        root.addView(label, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP))

        val button = Button(this).apply {
            text = cancel
            setOnClickListener { finishWith(QrBridge.CANCELLED, null) }
        }
        val bp = FrameLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL)
        bp.bottomMargin = (24 * dp).toInt()
        root.addView(button, bp)

        // targetSdk 35 kenardan kenara çizer: üst yönerge ve alt düğme sistem çubuklarının altında kalmasın.
        ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars())
            (label.layoutParams as FrameLayout.LayoutParams).topMargin = bars.top
            (button.layoutParams as FrameLayout.LayoutParams).bottomMargin = bars.bottom + (24 * dp).toInt()
            label.requestLayout()
            button.requestLayout()
            insets
        }
        setContentView(root)
    }

    private fun startCamera() {
        val future = ProcessCameraProvider.getInstance(this)
        future.addListener({
            try {
                val p = future.get()
                provider = p
                val exec = Executors.newSingleThreadExecutor()
                analysisExecutor = exec
                val prev = Preview.Builder().build().also { it.surfaceProvider = preview.surfaceProvider }
                val analysis = ImageAnalysis.Builder()
                    .setResolutionSelector(
                        ResolutionSelector.Builder()
                            .setResolutionStrategy(
                                ResolutionStrategy(Size(1280, 720), ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER)
                            )
                            .build()
                    )
                    .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                    .build()
                analysis.setAnalyzer(exec, QrAnalyzer { text -> runOnUiThread { finishWith(QrBridge.TEXT, text) } })
                p.unbindAll()
                p.bindToLifecycle(this, CameraSelector.DEFAULT_BACK_CAMERA, prev, analysis)
            } catch (e: Exception) {
                // Arka kamera yoksa (ör. yalnız ön kamera) ya da kamera açılamadıysa yedek yola dön.
                android.util.Log.w("flowy", "kamera başlatılamadı: ${e.javaClass.simpleName}")
                finishWith(QrBridge.UNAVAILABLE, null)
            }
        }, ContextCompat.getMainExecutor(this))
    }

    /** Sonucu tam bir kez Rust'a verir ve ekranı kapatır. */
    private fun finishWith(code: Int, text: String?) {
        if (delivered.compareAndSet(false, true)) QrBridge.deliver(code, text)
        if (!isFinishing) finish()
    }

    override fun onDestroy() {
        // Geri tuşu / sistem kapatması: sonuç verilmediyse "vazgeçildi" bildir.
        if (delivered.compareAndSet(false, true)) QrBridge.deliver(QrBridge.CANCELLED, null)
        try { provider?.unbindAll() } catch (_: Exception) {}
        analysisExecutor?.shutdown()
        super.onDestroy()
    }
}

/** Y (parlaklık) düzleminden yalnız QR çözer; çözülen ilk metni bir kez bildirir. */
private class QrAnalyzer(private val onText: (String) -> Unit) : ImageAnalysis.Analyzer {
    private val reader = MultiFormatReader().apply {
        setHints(
            mapOf(
                DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
                DecodeHintType.TRY_HARDER to true,
            )
        )
    }
    private val fired = AtomicBoolean(false)

    override fun analyze(image: ImageProxy) {
        try {
            if (fired.get()) return
            val plane = image.planes[0]
            val buf = plane.buffer
            val data = ByteArray(buf.remaining())
            buf.get(data)
            val source = PlanarYUVLuminanceSource(
                data, plane.rowStride, image.height, 0, 0, image.width, image.height, false
            )
            val result = try {
                reader.decodeWithState(BinaryBitmap(HybridBinarizer(source)))
            } catch (_: Exception) {
                null // bu karede QR yok ya da okunamadı; sonraki kare denenir
            } finally {
                reader.reset()
            }
            val text = result?.text
            if (text != null && fired.compareAndSet(false, true)) onText(text)
        } finally {
            image.close()
        }
    }
}
