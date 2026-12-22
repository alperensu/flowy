package app.flowy

import android.content.Context
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.Player
import androidx.media3.session.LibraryResult
import androidx.media3.session.MediaLibraryService.LibraryParams
import androidx.media3.session.MediaLibraryService.MediaLibrarySession
import androidx.media3.session.MediaSession
import com.google.common.collect.ImmutableList
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import com.google.common.util.concurrent.MoreExecutors
import org.json.JSONArray
import java.util.concurrent.Executors

/**
 * Android Auto göz atma ağacı (Son çalınanlar, Beğenilenler, İndirilenler, Listeler). Ağaç Rust'ta
 * kurulur (`auto_browse`); burada yalnız `MediaItem`'a çevrilir. Depo okuması tek bir arka plan
 * iş parçacığındadır (ana iş parçacığı beklemez). Ağaca ve seçime yalnız güvenilen denetleyiciler
 * erişir: uygulamanın kendisi, Media3'ün güvendiği denetleyiciler (sistem/medya denetim izni,
 * bildirim dinleyicisi) ve bilinen araç uygulamaları (sistem uygulamasıysa ya da Play Store'dan
 * kurulduysa). Kimliği bilinen diğer uygulamalar bağlanamaz (bkz. [onConnect]).
 */
class AutoLibrary(private val ctx: Context) : MediaLibrarySession.Callback {
    companion object {
        const val ROOT = "root"
        /** Android Auto ve Android Automotive medya ana bilgisayarları. */
        private val CAR_PACKAGES = setOf(
            "com.google.android.projection.gearhead",
            "com.google.android.carassistant",
            "com.android.car.media",
            "com.google.android.apps.automotive.media",
        )
        private const val PLAY_STORE = "com.android.vending"
    }

    private val worker = MoreExecutors.listeningDecorator(Executors.newSingleThreadExecutor())

    fun release() = worker.shutdownNow()

    private fun trusted(c: MediaSession.ControllerInfo): Boolean {
        if (c.packageName == ctx.packageName || c.isTrusted) return true
        if (c.packageName !in CAR_PACKAGES) return false
        return try {
            val pm = ctx.packageManager
            // Paket adı uid ile eşleşmeli (başka bir uygulama araç paketinin adını taşıyamaz).
            val owners = pm.getPackagesForUid(c.uid) ?: return false
            if (c.packageName !in owners) return false
            val info = pm.getApplicationInfo(c.packageName, 0)
            if (info.flags and ApplicationInfo.FLAG_SYSTEM != 0) return true
            val installer = if (Build.VERSION.SDK_INT >= 30) {
                pm.getInstallSourceInfo(c.packageName).installingPackageName
            } else {
                @Suppress("DEPRECATION")
                pm.getInstallerPackageName(c.packageName)
            }
            installer == PLAY_STORE
        } catch (_: PackageManager.NameNotFoundException) {
            false
        } catch (_: Exception) {
            false
        }
    }

    /**
     * Yalnız güvenilen denetleyiciler bağlanır. Tek istisna, platform oturumu üzerinden gelen ve
     * kimliği bilinmeyen eski denetleyicilerdir (Bluetooth/AVRCP, kilit ekranı, eski sistem
     * arayüzü; platform oturum belirtecini yalnız sistem ve kullanıcının bildirim erişimi verdiği
     * uygulamalar alabilir): bunlar yalnız çal/duraklat alır, ağaca göz atamaz ve öğe gönderemez.
     * Kimliği bilinen ama güvenilmeyen her uygulama reddedilir.
     */
    override fun onConnect(
        session: MediaSession,
        controller: MediaSession.ControllerInfo,
    ): MediaSession.ConnectionResult {
        val base = MediaSession.ConnectionResult.AcceptedResultBuilder(session)
        if (trusted(controller)) return base.build()
        if (controller.packageName != MediaSession.ControllerInfo.LEGACY_CONTROLLER_PACKAGE_NAME) {
            android.util.Log.w("flowy", "güvenilmeyen medya denetleyicisi reddedildi")
            return MediaSession.ConnectionResult.reject()
        }
        val player = MediaSession.ConnectionResult.DEFAULT_PLAYER_COMMANDS.buildUpon()
            .remove(Player.COMMAND_SET_MEDIA_ITEM)
            .remove(Player.COMMAND_CHANGE_MEDIA_ITEMS)
            .build()
        return base
            .setAvailableSessionCommands(MediaSession.ConnectionResult.DEFAULT_SESSION_COMMANDS)
            .setAvailablePlayerCommands(player)
            .build()
    }

    private fun folder(id: String, title: String): MediaItem = MediaItem.Builder()
        .setMediaId(id)
        .setMediaMetadata(
            MediaMetadata.Builder()
                .setTitle(title)
                .setIsBrowsable(true)
                .setIsPlayable(false)
                .setMediaType(MediaMetadata.MEDIA_TYPE_FOLDER_MIXED)
                .build()
        )
        .build()

    /** Rust'ın JSON çıktısı → öğeler. Kapak yalnız https (Rust da yalnız https verir). */
    private fun items(json: String): ImmutableList<MediaItem> {
        val out = ImmutableList.builder<MediaItem>()
        val arr = JSONArray(json)
        for (i in 0 until arr.length()) {
            val o = arr.getJSONObject(i)
            val playable = o.optBoolean("playable", false)
            val meta = MediaMetadata.Builder()
                .setTitle(o.optString("title"))
                .setIsBrowsable(!playable)
                .setIsPlayable(playable)
                .setMediaType(
                    if (playable) MediaMetadata.MEDIA_TYPE_MUSIC else MediaMetadata.MEDIA_TYPE_PLAYLIST
                )
            val sub = o.optString("subtitle")
            if (sub.isNotEmpty()) meta.setArtist(sub).setSubtitle(sub)
            val art = o.optString("art")
            if (art.startsWith("https://")) meta.setArtworkUri(Uri.parse(art))
            out.add(MediaItem.Builder().setMediaId(o.getString("id")).setMediaMetadata(meta.build()).build())
        }
        return out.build()
    }

    override fun onGetLibraryRoot(
        session: MediaLibrarySession,
        browser: MediaSession.ControllerInfo,
        params: LibraryParams?,
    ): ListenableFuture<LibraryResult<MediaItem>> {
        if (!trusted(browser)) {
            android.util.Log.w("flowy", "güvenilmeyen göz atma isteği reddedildi")
            return Futures.immediateFuture(LibraryResult.ofError(LibraryResult.RESULT_ERROR_PERMISSION_DENIED))
        }
        return Futures.immediateFuture(LibraryResult.ofItem(folder(ROOT, "Flowy"), params))
    }

    override fun onGetChildren(
        session: MediaLibrarySession,
        browser: MediaSession.ControllerInfo,
        parentId: String,
        page: Int,
        pageSize: Int,
        params: LibraryParams?,
    ): ListenableFuture<LibraryResult<ImmutableList<MediaItem>>> {
        if (!trusted(browser)) {
            return Futures.immediateFuture(LibraryResult.ofError(LibraryResult.RESULT_ERROR_PERMISSION_DENIED))
        }
        return worker.submit<LibraryResult<ImmutableList<MediaItem>>> {
            val json = MediaBridge.browse(parentId)
            if (json == null) {
                // Çekirdek kapalı (uygulama hiç açılmadı) ya da bilinmeyen kimlik.
                LibraryResult.ofError(LibraryResult.RESULT_ERROR_INVALID_STATE)
            } else {
                val all = try {
                    items(json)
                } catch (e: Exception) {
                    android.util.Log.w("flowy", "göz atma ağacı okunamadı: ${e.javaClass.simpleName}")
                    ImmutableList.of()
                }
                val size = if (pageSize > 0) pageSize else all.size.coerceAtLeast(1)
                val from = (page.coerceAtLeast(0).toLong() * size).coerceAtMost(all.size.toLong()).toInt()
                val to = (from + size).coerceAtMost(all.size)
                LibraryResult.ofItemList(all.subList(from, to), params)
            }
        }
    }

    override fun onGetItem(
        session: MediaLibrarySession,
        browser: MediaSession.ControllerInfo,
        mediaId: String,
    ): ListenableFuture<LibraryResult<MediaItem>> =
        Futures.immediateFuture(LibraryResult.ofError(LibraryResult.RESULT_ERROR_NOT_SUPPORTED))

    /**
     * Araçta bir şarkıya dokunuldu: Rust kimliği doğrular, şarkıyı depodan yeniden okur ve
     * klasörünü o şarkıdan başlatır. Oturuma dönen öğe yalnız seçimin kendisidir (asıl kuyruk Rust'ta).
     */
    override fun onSetMediaItems(
        mediaSession: MediaSession,
        controller: MediaSession.ControllerInfo,
        mediaItems: MutableList<MediaItem>,
        startIndex: Int,
        startPositionMs: Long,
    ): ListenableFuture<MediaSession.MediaItemsWithStartPosition> {
        val picked = mediaItems.getOrNull(if (startIndex in mediaItems.indices) startIndex else 0)
        if (!trusted(controller) || picked == null) {
            return Futures.immediateFailedFuture(UnsupportedOperationException())
        }
        val id = picked.mediaId
        return worker.submit<MediaSession.MediaItemsWithStartPosition> {
            if (!MediaBridge.playItem(id)) throw UnsupportedOperationException()
            MediaSession.MediaItemsWithStartPosition(ImmutableList.of(picked), 0, 0)
        }
    }

    override fun onAddMediaItems(
        mediaSession: MediaSession,
        controller: MediaSession.ControllerInfo,
        mediaItems: MutableList<MediaItem>,
    ): ListenableFuture<MutableList<MediaItem>> =
        Futures.immediateFailedFuture(UnsupportedOperationException())
}
