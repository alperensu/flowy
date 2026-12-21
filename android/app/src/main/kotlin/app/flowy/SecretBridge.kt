package app.flowy

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.io.FileOutputStream
import java.security.KeyStore
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Gizli değerler (YouTube Music OAuth, ListenBrainz belirteci, Last.fm oturumu) için kalıcı depo.
 * Rust (`flowy-android::secrets`) bunu `keyring` kimlik bilgisi arka ucu olarak kullanır.
 *
 *  - Anahtar: AndroidKeyStore'da AES-256-GCM, dışa aktarılamaz (uygulama yalnız şifreler/çözer).
 *  - Değerler: `filesDir/secrets/<sha256(servis NUL hesap)>.sec`, biçim `[1][IV 12][şifreli+etiket]`.
 *    Girdinin kimliği GCM ek verisine (AAD) bağlanır: dosyalar birbirinin yerine konamaz.
 *  - Düz metin diske hiç yazılmaz; değer ve kimlik günlüğe yazılmaz (yalnız hata sınıfı adı).
 *  - Anahtar yok/geçersiz ya da dosya bozuksa girdi "yok" sayılır ve dosya silinir (oturum
 *    yeniden açılır); G/Ç hataları istisna olarak Rust'a döner (geçici hata, silme yok).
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

    private val lock = Any()
    private val random = SecureRandom()

    private fun dir(): File {
        val base = MediaBridge.context()?.filesDir ?: throw IllegalStateException("bağlam yok")
        val d = File(base, "secrets")
        if (!d.isDirectory && !d.mkdirs() && !d.isDirectory) throw java.io.IOException("klasör yok")
        return d
    }

    private fun entryId(service: String, account: String): String =
        service + "\u0000" + account

    private fun fileFor(id: String): File {
        val hash = MessageDigest.getInstance("SHA-256").digest(id.toByteArray(Charsets.UTF_8))
        val hex = hash.joinToString("") { "%02x".format(it) }
        return File(dir(), "$hex.sec")
    }

    private fun checkNames(service: String, account: String) {
        require(service.isNotEmpty() && account.isNotEmpty()) { "boş ad" }
        require(service.length <= MAX_NAME && account.length <= MAX_NAME) { "ad çok uzun" }
    }

    private fun keyStore(): KeyStore = KeyStore.getInstance(PROVIDER).apply { load(null) }

    /** Var olan anahtar; `create` ise yoksa üretir. */
    private fun key(create: Boolean): SecretKey? {
        val ks = keyStore()
        (ks.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        if (!create) return null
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

    /** Değeri şifreleyip kalıcı yazar (önce geçici dosya, sonra yeniden adlandırma). */
    @JvmStatic
    fun put(service: String, account: String, value: ByteArray): Boolean {
        checkNames(service, account)
        require(value.size <= MAX_VALUE) { "değer çok büyük" }
        synchronized(lock) {
            val id = entryId(service, account)
            val k = key(true) ?: return false
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, k) // IV'yi Keystore üretir (rastgele, tekrar etmez)
            cipher.updateAAD(id.toByteArray(Charsets.UTF_8))
            val iv = cipher.iv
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

    /** Çözülmüş değer; girdi yoksa (ya da kurtarılamıyorsa) `null`. G/Ç hatasında istisna. */
    @JvmStatic
    fun get(service: String, account: String): ByteArray? {
        checkNames(service, account)
        synchronized(lock) {
            val id = entryId(service, account)
            val f = fileFor(id)
            if (!f.isFile) return null
            val raw = f.readBytes()
            if (raw.size < 1 + IV_BYTES + TAG_BITS / 8 || raw[0] != VERSION) return discard(f, "biçim")
            val k = try {
                key(false)
            } catch (e: java.security.GeneralSecurityException) {
                null
            } ?: return discard(f, "anahtar yok")
            return try {
                val cipher = Cipher.getInstance("AES/GCM/NoPadding")
                cipher.init(
                    Cipher.DECRYPT_MODE, k,
                    GCMParameterSpec(TAG_BITS, raw, 1, IV_BYTES)
                )
                cipher.updateAAD(id.toByteArray(Charsets.UTF_8))
                cipher.doFinal(raw, 1 + IV_BYTES, raw.size - 1 - IV_BYTES)
            } catch (e: javax.crypto.AEADBadTagException) {
                discard(f, "etiket")
            } catch (e: java.security.InvalidKeyException) {
                discard(f, "anahtar geçersiz")
            }
        }
    }

    /** 0: silindi, 1: girdi yoktu. G/Ç hatasında istisna. */
    @JvmStatic
    fun delete(service: String, account: String): Int {
        checkNames(service, account)
        synchronized(lock) {
            val f = fileFor(entryId(service, account))
            if (!f.exists()) return 1
            if (!f.delete() && f.exists()) throw java.io.IOException("silinemedi")
            return 0
        }
    }

    /**
     * Hata ayıklama: `filesDir/secret-selftest` işaret dosyası varsa siler ve `true` döner
     * (Rust sahte değerle bir yazma/okuma/silme turu yapar). İşareti yalnız bu uygulamanın
     * kullanıcısı (`adb run-as`) koyabilir.
     */
    @JvmStatic
    fun takeSelfTestMarker(): Boolean {
        val base = MediaBridge.context()?.filesDir ?: return false
        val marker = File(base, "secret-selftest")
        return marker.isFile && marker.delete()
    }

    private fun discard(f: File, why: String): ByteArray? {
        android.util.Log.w("flowy", "gizli girdi kurtarılamadı ($why); silindi")
        f.delete()
        return null
    }
}
