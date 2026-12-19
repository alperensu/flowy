package app.flowy

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import java.util.concurrent.ConcurrentHashMap

/**
 * Yerel müzik için Storage Access Framework köprüsü. Rust (flowy-local) klasörleri `content://…`
 * ağaç adresiyle tutar; liste ve dosya açma burada ContentResolver ile yapılır. Dosya, Rust'a
 * ayrı sahipli bir dosya tanıtıcısı (detachFd) olarak verilir; okuma/arama Rust'ta kalır.
 */
object SafBridge {
    private const val ERR_NOT_FOUND = -1
    private const val ERR_PERMISSION = -2
    private const val ERR_OTHER = -3

    /** Aranamayan (pipe/soket) kaynağın aranabilir geçici kopyası için üst sınır. */
    private const val MAX_COPY_BYTES = 512L * 1024 * 1024

    /** Aranamayan kaynağın kopyası için üst süre. */
    private const val COPY_TIMEOUT_MS = 60_000L

    private fun ctx(): Context? = MediaBridge.context()
    private fun resolver(): ContentResolver? = ctx()?.contentResolver

    /** Sistem klasör seçicisini açar (kalıcı okuma izniyle); sonuç [nativeFolderPicked] ile gelir. */
    @JvmStatic
    fun pick(): Boolean {
        val act = MediaBridge.currentActivity() ?: return false
        act.runOnUiThread {
            try {
                act.startActivity(Intent(act, PickerActivity::class.java))
            } catch (e: Exception) {
                android.util.Log.w("flowy", "klasör seçici açılamadı: $e")
                deliver(null)
            }
        }
        return true
    }

    internal fun deliver(uri: String?) {
        try {
            nativeFolderPicked(uri)
        } catch (e: UnsatisfiedLinkError) {
            android.util.Log.w("flowy", "Rust çalar henüz yüklü değil: $e")
        }
    }

    private fun treeUri(root: String): Uri = Uri.parse(root)

    private fun hasGrant(root: String): Boolean {
        val r = resolver() ?: return false
        return r.persistedUriPermissions.any { it.isReadPermission && it.uri.toString() == root }
    }

    /** Kökün görünen adı (seçilen klasörün adı). */
    @JvmStatic
    fun rootName(root: String): String? {
        val r = resolver() ?: return null
        return try {
            val tree = treeUri(root)
            val doc = DocumentsContract.buildDocumentUriUsingTree(
                tree, DocumentsContract.getTreeDocumentId(tree)
            )
            r.query(doc, arrayOf(DocumentsContract.Document.COLUMN_DISPLAY_NAME), null, null, null)
                ?.use { if (it.moveToFirst()) it.getString(0) else null }
        } catch (e: Exception) {
            null
        }
    }

    /** 0: tamam, 1: izin yok/geri alındı, 2: kök okunamıyor (taşındı/silindi/sağlayıcı yok). */
    @JvmStatic
    fun rootStatus(root: String): Int {
        if (resolver() == null) return 2
        if (!hasGrant(root)) return 1
        return try {
            if (rootName(root) == null) 2 else 0
        } catch (e: SecurityException) {
            1
        }
    }

    private class Child(val id: String, val name: String, val isDir: Boolean, val size: Long, val mtime: Long)

    private fun children(root: String, parentId: String): List<Child>? {
        val r = resolver() ?: return null
        val tree = treeUri(root)
        val uri = DocumentsContract.buildChildDocumentsUriUsingTree(tree, parentId)
        val cols = arrayOf(
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE,
            DocumentsContract.Document.COLUMN_SIZE,
            DocumentsContract.Document.COLUMN_LAST_MODIFIED,
        )
        val raw = ArrayList<Child>()
        r.query(uri, cols, null, null, null)?.use { c ->
            while (c.moveToNext()) {
                raw.add(
                    Child(
                        c.getString(0), c.getString(1) ?: continue,
                        c.getString(2) == DocumentsContract.Document.MIME_TYPE_DIR,
                        if (c.isNull(3)) 0 else c.getLong(3),
                        if (c.isNull(4)) 0 else c.getLong(4),
                    )
                )
            }
        } ?: return null
        return raw
    }

    /**
     * `dirId` belge kimlikli klasörün altındaki girdiler (`""` = ağaç kökü): "OK" satırı, sonra
     * "d|f \t kimlik \t ad \t boyut \t değişme(ms)" satırları. Adresleme yalnız sağlayıcının
     * kalıcı belge kimliğiyledir; görünen ad değişse ya da çakışsa kimlik aynı kalır.
     * Hata: "PERM", "NOTFOUND" ya da "ERR".
     */
    @JvmStatic
    fun list(root: String, dirId: String): String {
        return try {
            if (!hasGrant(root)) return "PERM"
            val parent = if (dirId.isEmpty()) DocumentsContract.getTreeDocumentId(treeUri(root)) else dirId
            val kids = children(root, parent) ?: return "ERR"
            val sb = StringBuilder("OK\n")
            for (k in kids) {
                if (k.name.any { it == '\t' || it == '\n' || it == '\r' }) continue
                if (k.id.any { it == '\t' || it == '\n' || it == '\r' }) continue
                sb.append(if (k.isDir) 'd' else 'f').append('\t').append(k.id).append('\t')
                    .append(k.name).append('\t').append(k.size).append('\t').append(k.mtime).append('\n')
            }
            sb.toString()
        } catch (e: SecurityException) {
            "PERM"
        } catch (e: java.io.FileNotFoundException) {
            "NOTFOUND"
        } catch (e: Exception) {
            android.util.Log.w("flowy", "SAF listeleme hatası: $e")
            "ERR"
        }
    }

    /** Belgeyi kimliğiyle, okumak için ayrı sahipli tanıtıcıyla açar; hata: -1 yok, -2 izin yok, -3 diğer. */
    @JvmStatic
    fun open(root: String, docId: String): Int {
        val r = resolver() ?: return ERR_OTHER
        if (!hasGrant(root)) return ERR_PERMISSION
        return try {
            // Ağacın dışındaki bir kimlik sistem tarafından SecurityException ile reddedilir.
            val doc = DocumentsContract.buildDocumentUriUsingTree(treeUri(root), docId)
            val pfd = r.openFileDescriptor(doc, "r") ?: return ERR_NOT_FOUND
            seekableFd(pfd)
        } catch (e: SecurityException) {
            ERR_PERMISSION
        } catch (e: java.io.FileNotFoundException) {
            ERR_NOT_FOUND
        } catch (e: Exception) {
            android.util.Log.w("flowy", "SAF açma hatası: $e")
            ERR_OTHER
        }
    }

    private fun isSeekable(pfd: ParcelFileDescriptor): Boolean = try {
        Os.lseek(pfd.fileDescriptor, 0, OsConstants.SEEK_CUR)
        true
    } catch (_: ErrnoException) {
        false
    }

    private val copier: java.util.concurrent.ExecutorService =
        java.util.concurrent.Executors.newCachedThreadPool { r ->
            Thread(r, "flowy-saf-copy").apply { isDaemon = true }
        }

    /** Çağıran ile kopya işi arasında fd devri; tüm erişim `synchronized(h)` altındadır. */
    private class Handoff {
        var fd = -1
        var done = false
        @Volatile var abandoned = false
    }

    /**
     * Rust arama (seek) ister. Sağlayıcı pipe/soket verdiyse içerik, boyutu ve süresi sınırlı geçici
     * bir dosyaya aktarılır ve onun tanıtıcısı verilir. Geçici dosyanın sahibi ve temizleyicisi
     * ÇALIŞAN İŞTİR (oluşturur, kopyalar, açar, siler; her yolda `finally`). Devir `Handoff`
     * üzerinde kilitle yapılır: çağıran vazgeçtiyse (`abandoned`) iş tanıtıcıyı hiç ayırmaz/kapatır;
     * iş ayırdıysa (`done`) çağıran onu alır ya da (hata yolunda) KAPATIR. Kaynak `pfd` her yolda kapanır.
     */
    internal fun seekableFd(pfd: ParcelFileDescriptor, timeoutMs: Long = COPY_TIMEOUT_MS): Int {
        if (isSeekable(pfd)) return pfd.detachFd()
        val dir = ctx()?.cacheDir
        if (dir == null) {
            pfd.close()
            return ERR_OTHER
        }
        val h = Handoff()
        val task = copier.submit {
            var tmp: java.io.File? = null
            var out: ParcelFileDescriptor? = null
            try {
                tmp = java.io.File.createTempFile("saf-", ".tmp", dir)
                var total = 0L
                var ok = true
                ParcelFileDescriptor.AutoCloseInputStream(pfd).use { input ->
                    tmp.outputStream().use { o ->
                        val buf = ByteArray(64 * 1024)
                        while (!h.abandoned) {
                            val n = input.read(buf)
                            if (n < 0) break
                            total += n
                            if (total > MAX_COPY_BYTES) {
                                android.util.Log.w("flowy", "aranamayan SAF kaynağı çok büyük, atlandı")
                                ok = false
                                break
                            }
                            o.write(buf, 0, n)
                        }
                    }
                }
                if (ok && !h.abandoned) {
                    out = ParcelFileDescriptor.open(tmp, ParcelFileDescriptor.MODE_READ_ONLY)
                    synchronized(h) {
                        if (!h.abandoned) {
                            h.fd = out.detachFd()
                            out = null
                            h.done = true
                        }
                    }
                }
            } catch (e: Exception) {
                android.util.Log.w("flowy", "aranamayan SAF kaynağı kopyalanamadı: $e")
            } finally {
                try { out?.close() } catch (_: Exception) {} // devredilmeyen tanıtıcıyı iş kapatır
                try { pfd.close() } catch (_: Exception) {}
                tmp?.delete()
            }
        }
        var timedOut = false
        try {
            task.get(timeoutMs, java.util.concurrent.TimeUnit.MILLISECONDS)
        } catch (e: java.util.concurrent.TimeoutException) {
            timedOut = true
        } catch (e: Exception) {
            android.util.Log.w("flowy", "aranamayan SAF kaynağı beklenirken hata: $e")
        }
        synchronized(h) {
            if (h.done && h.fd >= 0) {
                val fd = h.fd
                h.fd = -1
                return fd
            }
            h.abandoned = true
        }
        if (timedOut) android.util.Log.w("flowy", "aranamayan SAF kaynağı zamanında okunamadı, iptal edildi")
        task.cancel(true)
        try { pfd.close() } catch (_: Exception) {} // takılı okumayı çözmeye çalışır
        return ERR_OTHER
    }

    /** Kök kitaplıktan kaldırıldı: yalnız o ağacın kalıcı okuma iznini bırakır. */
    @JvmStatic
    fun release(root: String) {
        val r = resolver() ?: return
        try {
            r.releasePersistableUriPermission(treeUri(root), Intent.FLAG_GRANT_READ_URI_PERMISSION)
        } catch (e: Exception) {
            android.util.Log.w("flowy", "klasör izni bırakılamadı: $e")
        }
    }

    /** Hata ayıklama: kalıcı izni geri bırakır (kurtarma durumunu denemek için). */
    @JvmStatic
    fun releaseGrants() {
        val r = resolver() ?: return
        for (p in r.persistedUriPermissions) {
            try {
                r.releasePersistableUriPermission(p.uri, Intent.FLAG_GRANT_READ_URI_PERMISSION)
            } catch (_: Exception) {
            }
        }
    }

    @JvmStatic
    external fun nativeFolderPicked(uri: String?)
}
