package app.flowy

import android.app.Activity
import android.app.ActivityManager
import android.app.Application
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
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
    private const val CHANNEL_ID = "flowy_update"
    private const val NOTIFICATION_ID = 7701

    /** [verify] sonuçları (Rust `ApkCheck` ile aynı sıra). */
    private const val V_OK = 0
    private const val V_UNREADABLE = 1
    private const val V_PACKAGE = 2
    private const val V_SIGNATURE = 3
    private const val V_NOT_NEWER = 4
    private const val V_SIG_UNREADABLE = 5

    /** Sistem onay penceresinin intent'i: arka plandayken açılamadıysa öne gelince açılır. */
    @Volatile private var pendingConfirm: Intent? = null
    @Volatile private var confirmLaunched = false
    /** Etkin kurulum oturumu; başka oturumdan gelen sonuçlar yok sayılır (-1: yok). */
    /** `activeSession` ve onay bekleyen durumun tek kilidi (UpdateReceiver de bunu kullanır). */
    internal val SESSION_LOCK = Any()

    @Volatile internal var activeSession = -1
    private var lifecycleHooked = false
    private var notifTitle = ""
    private var notifText = ""

    private fun ctx(): Context? = MediaBridge.context()

    @Suppress("DEPRECATION")
    private val sigFlags: Int
        get() = if (Build.VERSION.SDK_INT >= 28) PackageManager.GET_SIGNING_CERTIFICATES
        else PackageManager.GET_SIGNATURES

    /** Cihazın ABI'leri, öncelik sırasıyla, virgülle ayrılmış (`arm64-v8a,armeabi-v7a`). */
    @JvmStatic
    fun abi(): String {
        // Ön plana dönüşü Rust'a bildirmek için yaşam döngüsü ilk denetimde bağlanır.
        val c = ctx()
        c?.let { hookLifecycle(it) }
        // Kurulu APK'nın ABI'si ilk sıraya alınır: güncelleme aynı ABI'yle gelsin (bazı cihazlarda
        // 64 bit çalışan sürümün yanında 32 bit de desteklenir).
        val installed = try {
            c?.applicationInfo?.let {
                android.content.pm.ApplicationInfo::class.java.getField("primaryCpuAbi").get(it) as? String
            }
        } catch (_: Exception) {
            null
        }
        val all = Build.SUPPORTED_ABIS.toList()
        val ordered = if (installed != null && installed in all) listOf(installed) + (all - installed) else all
        return ordered.joinToString(",")
    }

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

    private fun sha256Hex(b: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(b).joinToString("") { "%02x".format(it) }

    /** Bir paketin imza sertifikaları: şimdiki imzacılar, (tek imzacıda) geçmiş zinciri, çok imzacı mı. */
    private class Certs(val current: Set<String>, val history: Set<String>, val multi: Boolean)

    @Suppress("DEPRECATION")
    private fun certs(info: PackageInfo?): Certs? {
        if (info == null) return null
        if (Build.VERSION.SDK_INT >= 28) {
            val si = info.signingInfo
            if (si != null) {
                val cur = si.apkContentsSigners?.map { sha256Hex(it.toByteArray()) }?.toSet()
                if (!cur.isNullOrEmpty()) {
                    val multi = si.hasMultipleSigners()
                    val hist = if (multi) cur else
                        (si.signingCertificateHistory?.map { sha256Hex(it.toByteArray()) }?.toSet() ?: cur) + cur
                    return Certs(cur, hist, multi)
                }
            }
        }
        // Eski yol (API < 28 ya da bazı MIUI/OEM sürümlerinde signingInfo boş gelir).
        val legacy = info.signatures?.map { sha256Hex(it.toByteArray()) }?.toSet()
        if (legacy.isNullOrEmpty()) return null
        return Certs(legacy, legacy, legacy.size > 1)
    }

    /**
     * Arşivin imzaları. `signingInfo` boş dönerse sırayla: eski `GET_SIGNATURES` okuması ve
     * `sourceDir/publicSourceDir`'i dosya yoluna ayarlayıp yeniden okuma (bilinen çözüm).
     * Hiçbiri sonuç vermezse `null` (asla "geçti" sayılmaz).
     */
    @Suppress("DEPRECATION")
    private fun archiveCerts(pm: PackageManager, path: String): Pair<PackageInfo, Certs?>? {
        // Her okuma yolu bağımsız denenir: biri null dönse ya da istisna atsa da sıradakine geçilir.
        // Hiçbiri imza vermezse ilk okunabilen bilgiyle `null` imza döner (asla "geçti" sayılmaz).
        var firstInfo: PackageInfo? = null
        for ((n, flags) in intArrayOf(sigFlags, PackageManager.GET_SIGNATURES, sigFlags).withIndex()) {
            try {
                val info = pm.getPackageArchiveInfo(path, flags) ?: continue
                if (firstInfo == null) firstInfo = info
                if (n > 0) {
                    // Bilinen çözüm: kaynak yolunu dosyaya ayarlayıp yeniden oku.
                    info.applicationInfo?.let {
                        it.sourceDir = path
                        it.publicSourceDir = path
                    }
                }
                certs(info)?.let { return Pair(firstInfo ?: info, it) }
            } catch (e: Exception) {
                android.util.Log.w("flowy", "arşiv imzası okunamadı (yol $n): $e")
            }
        }
        return firstInfo?.let { Pair(it, null) }
    }

    /**
     * İndirilen APK: paket adı `app.flowy`, imza sertifikası çalışan uygulamanınkiyle uyumlu,
     * `versionCode` yüklü olandan büyük. Android da imzayı kurulumda zorlar; burada erken ve
     * anlaşılır bir ret için bakılır. Sıra: paket, imza, sürüm. Tek imzacıda yüklü imzacı arşivin
     * sertifika geçmişinde (v3 anahtar dönüşümü) yer alıyorsa kabul edilir; çok imzacıda küme
     * tam eşit olmalıdır.
     */
    @JvmStatic
    @Suppress("DEPRECATION")
    fun verify(path: String, version: Array<String?>): Int {
        val c = ctx() ?: return V_UNREADABLE
        val pm = c.packageManager
        val (archive, ac) = archiveCerts(pm, path) ?: return V_UNREADABLE
        if (archive.packageName != c.packageName) return V_PACKAGE
        val installed = try {
            pm.getPackageInfo(c.packageName, sigFlags)
        } catch (e: Exception) {
            return V_UNREADABLE
        }
        val ic = certs(installed)
        if (ac == null || ic == null) return V_SIG_UNREADABLE
        val ok = if (ac.multi || ic.multi) {
            ac.current == ic.current
        } else {
            // Tek imzacı: yüklü imzacı arşivin geçmişinde.
            ic.current.all { it in ac.history }
        }
        if (!ok) return V_SIGNATURE
        if (PackageInfoCompat.getLongVersionCode(archive) <= PackageInfoCompat.getLongVersionCode(installed)) {
            return V_NOT_NEWER
        }
        version[0] = archive.versionName
        return V_OK
    }

    private fun isForeground(c: Context): Boolean {
        val info = ActivityManager.RunningAppProcessInfo()
        ActivityManager.getMyMemoryState(info)
        return info.importance <= ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND
    }

    @Synchronized
    private fun hookLifecycle(c: Context) {
        if (lifecycleHooked) return
        val app = c.applicationContext as? Application ?: return
        app.registerActivityLifecycleCallbacks(object : Application.ActivityLifecycleCallbacks {
            override fun onActivityResumed(activity: Activity) {
                // Arka plandayken açılamayan onay penceresi Flowy öne gelince bir kez açılır.
                if (activity is android.app.NativeActivity) {
                    launchPendingConfirm(activity)
                    // Arka planda ağı kesilen indirme öne gelince kaldığı yerden sürsün (kod 10).
                    deliver(10, 0)
                }
            }
            override fun onActivityCreated(a: Activity, b: Bundle?) {}
            override fun onActivityStarted(a: Activity) {}
            override fun onActivityPaused(a: Activity) {}
            override fun onActivityStopped(a: Activity) {}
            override fun onActivitySaveInstanceState(a: Activity, b: Bundle) {}
            override fun onActivityDestroyed(a: Activity) {}
        })
        lifecycleHooked = true
    }

    private fun launchPendingConfirm(c: Context): Boolean {
        val i = pendingConfirm ?: return false
        if (confirmLaunched) return false
        return try {
            c.startActivity(Intent(i).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            confirmLaunched = true
            true
        } catch (e: Exception) {
            android.util.Log.w("flowy", "kurulum penceresi açılamadı: $e")
            false
        }
    }

    /**
     * [UpdateReceiver] `PENDING_USER_ACTION` aldığında: intent saklanır. Flowy önde ise pencere
     * hemen açılır (`true`); değilse bildirim gösterilir ve Flowy öne gelince açılır (`false`).
     */
    internal fun onPendingUserAction(c: Context, confirm: Intent): Boolean {
        pendingConfirm = confirm
        confirmLaunched = false
        if (isForeground(c) && launchPendingConfirm(c)) return true
        postNotification(c, confirm)
        return false
    }

    private fun postNotification(c: Context, confirm: Intent) {
        try {
            val nm = c.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            if (Build.VERSION.SDK_INT >= 26) {
                nm.createNotificationChannel(
                    NotificationChannel(CHANNEL_ID, "Flowy", NotificationManager.IMPORTANCE_DEFAULT)
                )
            }
            val pi = PendingIntent.getActivity(
                c, NOTIFICATION_ID, Intent(confirm).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            )
            val n = (if (Build.VERSION.SDK_INT >= 26) Notification.Builder(c, CHANNEL_ID)
            else @Suppress("DEPRECATION") Notification.Builder(c))
                .setSmallIcon(R.drawable.ic_stat_flowy)
                .setContentTitle(notifTitle.ifEmpty { "Flowy" })
                .setContentText(notifText)
                .setContentIntent(pi)
                .setAutoCancel(true)
                .build()
            nm.notify(NOTIFICATION_ID, n)
        } catch (e: Exception) {
            // Bildirim izni yoksa yutulur; pencere Flowy öne gelince yine açılır.
            android.util.Log.w("flowy", "güncelleme bildirimi gösterilemedi: $e")
        }
    }

    /** İndirme ön plan hizmeti: `percent` 0..100 ilerleme, < 0 bitti (Rust `download_notice`). */
    @JvmStatic
    fun downloadNotice(percent: Int, text: String) {
        val c = ctx() ?: return
        UpdateDownloadService.update(c, percent, text, isForeground(c))
    }

    /** Oturum sona erdi (kurulum, iptal ya da hata): saklanan intent ve bildirim temizlenir. */
    internal fun clearPending(c: Context) {
        pendingConfirm = null
        confirmLaunched = false
        try {
            (c.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager).cancel(NOTIFICATION_ID)
        } catch (_: Exception) {
        }
    }

    /**
     * PackageInstaller oturumu açar, APK'yı yazar ve işler. Önce Flowy'nin eski (artık gereksiz)
     * oturumları bırakılır. Sistem onay penceresini açma ve sonuç [UpdateReceiver] üzerinden gelir.
     * Başarıda `ok:<oturum kimliği>`; aksi hâlde hata iletisi. `title`/`text`: bildirim metni (Rust çevirir).
     */
    @JvmStatic
    fun install(path: String, title: String, text: String): String {
        val c = ctx() ?: return "bağlam yok"
        val file = File(path)
        if (!file.isFile) return "dosya yok"
        notifTitle = title
        notifText = text
        hookLifecycle(c)
        synchronized(SESSION_LOCK) {
            clearPending(c)
            activeSession = -1
        }
        val installer = c.packageManager.packageInstaller
        try {
            for (s in installer.mySessions) {
                try {
                    installer.abandonSession(s.sessionId)
                } catch (_: Exception) {
                }
            }
        } catch (_: Exception) {
        }
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
        params.setAppPackageName(c.packageName)
        var sessionId = -1
        try {
            sessionId = installer.createSession(params)
            // commit() sonucu hemen gelebilir: oturum, commit'ten ÖNCE etkin olarak kaydedilir.
            synchronized(SESSION_LOCK) { activeSession = sessionId }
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
            return "ok:$sessionId"
        } catch (e: Exception) {
            android.util.Log.w("flowy", "kurulum oturumu başarısız: $e")
            if (sessionId >= 0) {
                // Geri al: yalnız hâlâ bu oturum etkinse.
                synchronized(SESSION_LOCK) {
                    if (activeSession == sessionId) activeSession = -1
                }
                try {
                    installer.abandonSession(sessionId)
                } catch (_: Exception) {
                }
            }
            return e.javaClass.simpleName
        }
    }

    /** [UpdateReceiver]: oturum sonucu Rust'a (süreç yeniden başladıysa sessizce yutulur). */
    internal fun deliver(code: Int, session: Int) {
        try {
            nativeInstallStatus(code, session)
        } catch (e: UnsatisfiedLinkError) {
            android.util.Log.w("flowy", "Rust çalar henüz yüklü değil: $e")
        }
    }

    @JvmStatic
    private external fun nativeInstallStatus(code: Int, session: Int)
}
