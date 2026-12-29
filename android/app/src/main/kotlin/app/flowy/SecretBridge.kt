package app.flowy

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.io.FileOutputStream
import android.security.keystore.KeyPermanentlyInvalidatedException
import java.security.KeyStore
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.UnrecoverableKeyException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Gizli değerler (YouTube Music OAuth, ListenBrainz belirteci, Last.fm oturumu) için kalıcı depo.
 * Rust (`flowy-android::secrets`) bunu `keyring` kimlik bilgisi arka ucu olarak kullanır.
 *
 *  - Anahtar: AndroidKeyStore'da AES-256-GCM, dışa aktarılamaz (uygulama yalnız şifreler/çözer).
 *  - Değerler: `filesDir/secrets/<sha256(AAD)>.sec`, biçim `[SÜRÜM][IV 12][şifreli+etiket]`.
 *    Kimlik (AAD) kanonik ve NUL'dan bağımsızdır: `[SÜRÜM][u32be len][servis][u32be len][hesap]`;
 *    GCM ek verisi olarak bağlanır, dosyalar birbirinin yerine konamaz, sürüm baytı da korunur.
 *  - Düz metin diske hiç yazılmaz; değer ve kimlik günlüğe yazılmaz (yalnız hata sınıfı adı).
 *  - KALICI anahtar kaybı (alias yok, `KeyPermanentlyInvalidatedException`,
 *    `UnrecoverableKeyException`): şifreli kayıtlar çözülemez; alias silinir, çözülemeyen dosyalar
 *    sır içermeyen bir günlük notuyla silinir ve bir sonraki yazma yeni anahtar üretir.
 *  - GEÇİCİ hata (KeyStore/IPC kesintisi, G/Ç): istisna olarak Rust'a döner, hiçbir veri silinmez.
 */
object SecretBridge {
    private const val PROVIDER = "AndroidKeyStore"
    private const val ALIAS = "flowy.secrets.v1"
    private const val VERSION: Byte = 1
    private const val IV_BYTES = 12
    private const val TAG_BITS = 128

    /** Tek değer için üst sınır (YouTube Music çerezleri parçalı gelir; her parça küçüktür). */
    private const val MAX_VALUE = 256 * 1024
    private const val MAX_NAME = 512

    /** Dosya boyutu üst sınırı: sürüm + IV + en büyük değer + GCM etiketi. */
    private const val MAX_FILE = 1L + IV_BYTES + MAX_VALUE + TAG_BITS / 8

    private val lock = Any()
    private val random = SecureRandom()

    /** Anahtar kalıcı olarak kaybolmuş (geçici hata DEĞİL). */
    private class KeyLost(cause: Throwable?) : Exception(cause)

    private fun dir(): File {
        val base = MediaBridge.context()?.filesDir ?: throw IllegalStateException("bağlam yok")
        val d = File(base, "secrets")
        if (!d.isDirectory && !d.mkdirs() && !d.isDirectory) throw java.io.IOException("klasör yok")
        return d
    }

    private fun u32(n: Int): ByteArray =
        byteArrayOf((n ushr 24).toByte(), (n ushr 16).toByte(), (n ushr 8).toByte(), n.toByte())

    /** Kanonik, belirsizliksiz kimlik baytları (AAD ve dosya adı karması için). */
    internal fun entryId(service: String, account: String): ByteArray {
        val s = service.toByteArray(Charsets.UTF_8)
        val a = account.toByteArray(Charsets.UTF_8)
        return byteArrayOf(VERSION) + u32(s.size) + s + u32(a.size) + a
    }

    private fun fileFor(id: ByteArray): File {
        val hash = MessageDigest.getInstance("SHA-256").digest(id)
        val hex = hash.joinToString("") { "%02x".format(it) }
        return File(dir(), "$hex.sec")
    }

    private fun checkNames(service: String, account: String) {
        require(service.isNotEmpty() && account.isNotEmpty()) { "boş ad" }
        require(service.length <= MAX_NAME && account.length <= MAX_NAME) { "ad çok uzun" }
        require('\u0000' !in service && '\u0000' !in account) { "adda NUL var" }
    }

    private fun keyStore(): KeyStore = KeyStore.getInstance(PROVIDER).apply { load(null) }

    /**
     * Var olan anahtar; yoksa `create` ise üretir, değilse `null`. Kalıcı kayıp [KeyLost] fırlatır;
     * geçici KeyStore hataları (KeyStoreException vb.) olduğu gibi yukarı çıkar.
     */
    private fun key(create: Boolean): SecretKey? {
        val ks = keyStore()
        if (!ks.containsAlias(ALIAS)) {
            if (!create) return null
            return generate()
        }
        val k = try {
            ks.getKey(ALIAS, null)
        } catch (e: UnrecoverableKeyException) {
            throw KeyLost(e)
        }
        return k as? SecretKey ?: throw KeyLost(null)
    }

    private fun generate(): SecretKey {
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)
        gen.init(
            KeyGenParameterSpec.Builder(
                ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .setRandomizedEncryptionRequired(true)
                .build()
        )
        return gen.generateKey()
    }

    /**
     * Kalıcı anahtar kaybı: geçersiz alias'ı siler, çözülemeyen tüm kayıtları siler. Alias
     * silinemezse (geçici hata) istisna fırlar ve dosyalara dokunulmaz.
     */
    private fun resetStore(why: String) {
        val ks = keyStore()
        if (ks.containsAlias(ALIAS)) ks.deleteEntry(ALIAS)
        var dropped = 0
        dir().listFiles()?.forEach {
            if ((it.name.endsWith(".sec") || it.name.endsWith(".tmp")) && it.delete()) dropped++
        }
        android.util.Log.w("flowy", "gizli depo sıfırlandı ($why); çözülemeyen $dropped kayıt silindi")
    }

    /** Şifreleme için hazır GCM çarkı; kalıcı anahtar kaybında depoyu sıfırlayıp bir kez yeniden dener. */
    private fun encryptCipher(): Cipher {
        for (attempt in 0..1) {
            try {
                val k = key(true) ?: throw KeyLost(null)
                val c = Cipher.getInstance("AES/GCM/NoPadding")
                c.init(Cipher.ENCRYPT_MODE, k) // IV'yi Keystore üretir (rastgele, tekrar etmez)
                return c
            } catch (e: KeyLost) {
                if (attempt == 1) throw e
                resetStore("anahtar kayıp")
            } catch (e: KeyPermanentlyInvalidatedException) {
                if (attempt == 1) throw e
                resetStore("anahtar geçersiz")
            }
        }
        throw IllegalStateException("ulaşılamaz")
    }

    /**
     * Yazım sırasında ölen süreçten kalan geçici dosyaları siler; silinemeyeni boşaltır. `put`
     * kilit boyunca çalıştığından kilit altında görülen her `.tmp` artıktır. Dönüş: ne silinen ne
     * boşaltılabilen (içinde hâlâ şifreli sır olan) dosyalar.
     */
    private fun sweepTemps(): List<String> =
        dir().listFiles { _, name -> name.endsWith(".tmp") }.orEmpty().filter { f ->
            if (f.delete()) return@filter false
            runCatching { FileOutputStream(f).close() }
            f.exists() && f.length() > 0
        }.map { it.name }

    /** Bu girdinin temizlenemeyen artığı varsa istisna: Rust onu diğer kalıntılar gibi bildirir. */
    private fun requireNoTemps(target: File) {
        if (sweepTemps().any { it.startsWith(target.name + ".") }) {
            throw java.io.IOException("geçici dosya silinemedi")
        }
    }

    /** Değeri şifreleyip kalıcı yazar (önce geçici dosya, sonra yeniden adlandırma). */
    @JvmStatic
    fun put(service: String, account: String, value: ByteArray): Boolean {
        checkNames(service, account)
        require(value.size <= MAX_VALUE) { "değer çok büyük" }
        synchronized(lock) {
            val id = entryId(service, account)
            val cipher = encryptCipher()
            cipher.updateAAD(id)
            val iv = cipher.iv ?: return false
            if (iv.size != IV_BYTES) return false
            val sealed = cipher.doFinal(value)
            val target = fileFor(id)
            val tmp = File(target.parentFile, target.name + "." + random.nextInt().toUInt() + ".tmp")
            try {
                FileOutputStream(tmp).use { out ->
                    out.write(byteArrayOf(VERSION))
                    out.write(iv)
                    out.write(sealed)
                    out.fd.sync()
                }
                if (!tmp.renameTo(target)) return false
            } finally {
                if (tmp.exists()) tmp.delete()
            }
            return true
        }
    }

    /**
     * Çözülmüş değer; girdi yoksa ya da kalıcı olarak kurtarılamıyorsa (bozuk dosya, kayıp anahtar)
     * `null`. Geçici hatada (KeyStore/G/Ç) istisna: veri silinmez.
     */
    @JvmStatic
    fun get(service: String, account: String): ByteArray? {
        checkNames(service, account)
        synchronized(lock) {
            val id = entryId(service, account)
            val f = fileFor(id)
            requireNoTemps(f)
            if (!f.isFile) return null
            if (f.length() > MAX_FILE) return discard(f, "boyut")
            val raw = f.readBytes()
            if (raw.size < 1 + IV_BYTES + TAG_BITS / 8 || raw[0] != VERSION) return discard(f, "biçim")
            val k = try {
                key(false)
            } catch (e: KeyLost) {
                resetStore("anahtar kayıp")
                return null
            } ?: return discard(f, "anahtar yok")
            return try {
                val cipher = Cipher.getInstance("AES/GCM/NoPadding")
                cipher.init(
                    Cipher.DECRYPT_MODE, k,
                    GCMParameterSpec(TAG_BITS, raw, 1, IV_BYTES)
                )
                cipher.updateAAD(id)
                cipher.doFinal(raw, 1 + IV_BYTES, raw.size - 1 - IV_BYTES)
            } catch (e: javax.crypto.AEADBadTagException) {
                discard(f, "etiket")
            } catch (e: KeyPermanentlyInvalidatedException) {
                resetStore("anahtar geçersiz")
                null
            }
            // Diğer InvalidKeyException/ProviderException: geçici sayılır, istisna yukarı çıkar.
        }
    }

    /** 0: silindi, 1: girdi yoktu. G/Ç hatasında istisna. */
    @JvmStatic
    fun delete(service: String, account: String): Int {
        checkNames(service, account)
        synchronized(lock) {
            val f = fileFor(entryId(service, account))
            val existed = f.exists()
            if (existed && !f.delete() && f.exists()) throw java.io.IOException("silinemedi")
            requireNoTemps(f)
            return if (existed) 0 else 1
        }
    }

    /**
     * Hata ayıklama: `filesDir/secret-selftest` işaret dosyası varsa siler ve `true` döner
     * (Rust sahte değerle bir yazma/okuma/silme turu yapar). Yayın derlemesinde (debuggable
     * değil) hiçbir şey yapmaz.
     */
    @JvmStatic
    fun takeSelfTestMarker(): Boolean {
        val c = MediaBridge.context() ?: return false
        if (!PlatformBridge.isDebuggable(c)) return false
        val marker = File(c.filesDir, "secret-selftest")
        return marker.isFile && marker.delete()
    }

    private fun discard(f: File, why: String): ByteArray? {
        android.util.Log.w("flowy", "gizli girdi kurtarılamadı ($why); silindi")
        f.delete()
        return null
    }
}
