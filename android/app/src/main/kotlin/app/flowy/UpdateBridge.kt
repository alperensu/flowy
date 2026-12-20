package app.flowy

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.pm.PackageInfoCompat
import java.io.File
import java.security.MessageDigest

/**
 * Uygulama içi güncelleyicinin platform tarafı. Sürüm seçimi, indirme ve SHA-256 doğrulaması
 * Rust'ta (flowy-update); burada yalnız Android'e özgü işler var: ABI, "bilinmeyen kaynak" izni,
 * APK'nın imza/paket/sürüm denetimi ve PackageInstaller oturumu. Sessiz kurulum denenmez:
 * kullanıcı sistem penceresinde "Yükle"ye dokunur.
 */
object UpdateBridge {
    private const val ACTION_RESULT = "app.flowy.UPDATE_RESULT"

    /** [verify] sonuçları (Rust `ApkCheck` ile aynı sıra). */
    private const val V_OK = 0
    private const val V_UNREADABLE = 1
    private const val V_PACKAGE = 2
    private const val V_SIGNATURE = 3
    private const val V_NOT_NEWER = 4

    private fun ctx(): Context? = MediaBridge.context()

    @Suppress("DEPRECATION")
    private val sigFlags: Int
        get() = if (Build.VERSION.SDK_INT >= 28) PackageManager.GET_SIGNING_CERTIFICATES
        else PackageManager.GET_SIGNATURES

    /** Cihazın birincil ABI'si (`arm64-v8a`, `x86_64` …). */
    @JvmStatic
    fun abi(): String = Build.SUPPORTED_ABIS.firstOrNull() ?: ""

    /** Çalışan uygulamanın `versionName` değeri. */
    @JvmStatic
    fun versionName(): String {
        val c = ctx() ?: return ""
        return try {
            c.packageManager.getPackageInfo(c.packageName, 0).versionName ?: ""
        } catch (e: Exception) {
            ""
        }
    }

    /** "Bilinmeyen uygulamaları yükle" izni Flowy için açık mı. */
    @JvmStatic
    fun canInstall(): Boolean = ctx()?.packageManager?.canRequestPackageInstalls() ?: false

    /** Flowy'nin "Bu kaynaktan yükle" ayar ekranını açar. */
    @JvmStatic
    fun openInstallSettings(): Boolean {
        val c = ctx() ?: return false
        return try {
            val i = Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:${c.packageName}"))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            val act = MediaBridge.currentActivity()
            if (act != null) act.startActivity(i) else c.startActivity(i)
            true
        } catch (e: Exception) {
            android.util.Log.w("flowy", "izin ekranı açılamadı: $e")
            false
        }
    }

    private fun certs(info: PackageInfo?): Set<String>? {
        if (info == null) return null
        @Suppress("DEPRECATION")
        val sigs = if (Build.VERSION.SDK_INT >= 28) {
            info.signingInfo?.apkContentsSigners
        } else {
            info.signatures
        }
        if (sigs == null || sigs.isEmpty()) return null
        val md = MessageDigest.getInstance("SHA-256")
        return sigs.map { s -> md.digest(s.toByteArray()).joinToString("") { "%02x".format(it) } }.toSet()
    }

    /**
     * İndirilen APK: paket adı `app.flowy`, imza sertifikası çalışan uygulamanınkiyle aynı,
     * `versionCode` yüklü olandan büyük. Android da imzayı kurulumda zorlar; burada erken ve
     * anlaşılır bir ret için bakılır. Sıra: paket, imza, sürüm.
     */
    @JvmStatic
    @Suppress("DEPRECATION")
    fun verify(path: String): Int {
        val c = ctx() ?: return V_UNREADABLE
        val pm = c.packageManager
        val archive = try {
            pm.getPackageArchiveInfo(path, sigFlags)
        } catch (e: Exception) {
            null
        } ?: return V_UNREADABLE
        if (archive.packageName != c.packageName) return V_PACKAGE
        val installed = try {
            pm.getPackageInfo(c.packageName, sigFlags)
        } catch (e: Exception) {
            return V_UNREADABLE
        }
        val a = certs(archive)
        val b = certs(installed)
        if (a == null || b == null || a != b) return V_SIGNATURE
        if (PackageInfoCompat.getLongVersionCode(archive) <= PackageInfoCompat.getLongVersionCode(installed)) {
            return V_NOT_NEWER
        }
        return V_OK
    }

    /**
     * PackageInstaller oturumu açar, APK'yı yazar ve işler. Sistem onay penceresini açma ve sonuç
     * [UpdateReceiver] üzerinden gelir. `null`: oturum işlendi; aksi hâlde hata iletisi.
     */
    @JvmStatic
    fun install(path: String): String? {
        val c = ctx() ?: return "bağlam yok"
        val file = File(path)
        if (!file.isFile) return "dosya yok"
        val installer = c.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
        params.setAppPackageName(c.packageName)
        var sessionId = -1
        try {
            sessionId = installer.createSession(params)
            installer.openSession(sessionId).use { session ->
                session.openWrite("flowy.apk", 0, file.length()).use { out ->
                    file.inputStream().use { it.copyTo(out) }
                    session.fsync(out)
                }
                val intent = Intent(c, UpdateReceiver::class.java).setAction(ACTION_RESULT)
                val flags = PendingIntent.FLAG_UPDATE_CURRENT or
                    (if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0)
                val pending = PendingIntent.getBroadcast(c, sessionId, intent, flags)
                session.commit(pending.intentSender)
            }
            return null
        } catch (e: Exception) {
            android.util.Log.w("flowy", "kurulum oturumu başarısız: $e")
            if (sessionId >= 0) {
                try {
                    installer.abandonSession(sessionId)
                } catch (_: Exception) {
                }
            }
            return e.javaClass.simpleName
        }
    }

    /** [UpdateReceiver]: oturum sonucu Rust'a (süreç yeniden başladıysa sessizce yutulur). */
    internal fun deliver(code: Int) {
        try {
            nativeInstallStatus(code)
        } catch (e: UnsatisfiedLinkError) {
            android.util.Log.w("flowy", "Rust çalar henüz yüklü değil: $e")
        }
    }

    @JvmStatic
    private external fun nativeInstallStatus(code: Int)
}
