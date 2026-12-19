package app.flowy

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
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

    /** "kök|göreli yol" → belge kimliği (listelemelerde dolar, bayatlarsa yeniden çözülür). */
    private val ids = ConcurrentHashMap<String, String>()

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
        val out = ArrayList<Child>()
        r.query(uri, cols, null, null, null)?.use { c ->
            while (c.moveToNext()) {
                out.add(
                    Child(
                        c.getString(0), c.getString(1) ?: continue,
                        c.getString(2) == DocumentsContract.Document.MIME_TYPE_DIR,
                        if (c.isNull(3)) 0 else c.getLong(3),
                        if (c.isNull(4)) 0 else c.getLong(4),
                    )
                )
            }
        } ?: return null
        return out
    }

    /** `rel` belgesinin kimliği; önbellekte yoksa üst klasörleri listeleyerek çözer. */
    private fun resolve(root: String, rel: String, fresh: Boolean): String? {
        val tree = treeUri(root)
        if (rel.isEmpty()) return DocumentsContract.getTreeDocumentId(tree)
        val key = "$root|$rel"
        if (!fresh) ids[key]?.let { return it }
        val slash = rel.lastIndexOf('/')
        val parentRel = if (slash < 0) "" else rel.substring(0, slash)
        val name = rel.substring(slash + 1)
        val parent = resolve(root, parentRel, fresh) ?: return null
        val kids = children(root, parent) ?: return null
        var found: String? = null
        for (k in kids) {
            val kr = if (parentRel.isEmpty()) k.name else "$parentRel/${k.name}"
            ids["$root|$kr"] = k.id
            if (k.name == name) found = k.id
        }
        return found
    }

    /**
     * `relDir` altındaki girdiler: "OK" satırı, sonra "d|f \t ad \t boyut \t değişme(ms)" satırları.
     * Hata: "PERM", "NOTFOUND" ya da "ERR".
     */
    @JvmStatic
    fun list(root: String, relDir: String): String {
        return try {
            if (!hasGrant(root)) return "PERM"
            val parent = resolve(root, relDir, false) ?: return "NOTFOUND"
            val kids = children(root, parent) ?: return "ERR"
            val sb = StringBuilder("OK\n")
            for (k in kids) {
                if (k.name.any { it == '\t' || it == '\n' || it == '\r' }) continue
                val kr = if (relDir.isEmpty()) k.name else "$relDir/${k.name}"
                ids["$root|$kr"] = k.id
                sb.append(if (k.isDir) 'd' else 'f').append('\t').append(k.name).append('\t')
                    .append(k.size).append('\t').append(k.mtime).append('\n')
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

    /** Dosyayı okumak için ayrı sahipli tanıtıcıyla açar; hata: -1 yok, -2 izin yok, -3 diğer. */
    @JvmStatic
    fun open(root: String, rel: String): Int {
        val r = resolver() ?: return ERR_OTHER
        if (!hasGrant(root)) return ERR_PERMISSION
        for (fresh in booleanArrayOf(false, true)) {
            try {
                val id = resolve(root, rel, fresh) ?: continue
                val doc = DocumentsContract.buildDocumentUriUsingTree(treeUri(root), id)
                val pfd = r.openFileDescriptor(doc, "r") ?: continue
                return pfd.detachFd()
            } catch (e: SecurityException) {
                return ERR_PERMISSION
            } catch (e: java.io.FileNotFoundException) {
                ids.remove("$root|$rel")
            } catch (e: Exception) {
                android.util.Log.w("flowy", "SAF açma hatası: $e")
                return ERR_OTHER
            }
        }
        return ERR_NOT_FOUND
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
