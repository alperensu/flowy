package app.flowy

import android.content.Context
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Process
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.Player
import androidx.media3.session.CommandButton
import androidx.media3.session.LibraryResult
import androidx.media3.session.MediaLibraryService.LibraryParams
import androidx.media3.session.MediaLibraryService.MediaLibrarySession
import androidx.media3.session.MediaSession
import androidx.media3.session.SessionCommand
import androidx.media3.session.SessionCommands
import androidx.media3.session.SessionResult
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
class AutoLibrary(
    private val ctx: Context,
    private val extras: SessionExtras,
) : MediaLibrarySession.Callback {
    /** Hizmetin oturuma eklediği özel komut (Kaydet düğmesi): yalnız tam güvenilenlere verilir. */
    interface SessionExtras {
        val command: SessionCommand
        fun layout(): List<CommandButton>
        /** Komutu uygular; `false`: uygulanacak bir şey yok. */
        fun run(args: Bundle): Boolean
    }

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
        /** Göz atma ağacı yokken (çekirdek başlamadı) gösterilen tek bilgi satırının kimliği. */
        private const val OPEN_HINT = "flowy-open"

        /**
         * Eski denetleyicinin alabileceği komutların tamamı (açık izin listesi): çalma denetimi
         * (çal/duraklat, durdur, ileri/geri, şarkı içinde konum; kulaklık ve araç düğmeleri ileri/
         * geri ister) ve bunları göstermek için gereken salt okunur durum. Kitaplık, öğe değiştirme
         * ve özel komut yoktur.
         */
        private val LEGACY_PLAYER_COMMANDS: Player.Commands = Player.Commands.Builder()
            .addAll(
                Player.COMMAND_PLAY_PAUSE,
                Player.COMMAND_STOP,
                Player.COMMAND_SEEK_TO_NEXT,
                Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM,
                Player.COMMAND_SEEK_TO_PREVIOUS,
                Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM,
                Player.COMMAND_SEEK_IN_CURRENT_MEDIA_ITEM,
                Player.COMMAND_GET_CURRENT_MEDIA_ITEM,
                Player.COMMAND_GET_METADATA,
                Player.COMMAND_GET_TIMELINE,
            )
            .build()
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
     * Kimliği bilinmeyen eski denetleyici yalnız gerçekten platformdan geliyorsa kabul edilir:
     * bağlanan uid bir sistem uid'i olmalı (sistem sunucusu, Bluetooth/AVRCP; uygulamalar bu
     * aralıkta uid alamaz) ve hiçbir kurulu paket Media3'ün yer tutucu adını taşımamalı. O adı
     * taşıyan bir uygulama varsa (adını kendisi seçmiş olabilir) bağlantı reddedilir.
     */
    private fun platformLegacy(c: MediaSession.ControllerInfo): Boolean {
        val legacy = MediaSession.ControllerInfo.LEGACY_CONTROLLER_PACKAGE_NAME
        if (c.packageName != legacy) return false
        if (c.uid < 0 || c.uid >= Process.FIRST_APPLICATION_UID) return false
        val pm = ctx.packageManager
        return try {
            val owners = pm.getPackagesForUid(c.uid)
            if (owners != null && legacy in owners) return false
            pm.getPackageInfo(legacy, 0)
            false
        } catch (_: PackageManager.NameNotFoundException) {
            true
        } catch (_: Exception) {
            false
        }
    }

    /**
     * Tam denetim: sistem arayüzünün medya kartı (bildirim/kilit ekranı), uygulamanın kendisi,
     * platformun güvendiği denetleyiciler ve doğrulanmış araç uygulamaları ([trusted]).
     */
    private fun fullControl(session: MediaSession, c: MediaSession.ControllerInfo): Boolean =
        session.isMediaNotificationController(c) || trusted(c)

    /**
     * Tam güvenilenler varsayılan komutlarla ve Kaydet düğmesiyle bağlanır. Tek istisna
     * platformdan gelen, kimliği bilinmeyen eski denetleyicidir ([platformLegacy]): yalnız
     * [LEGACY_PLAYER_COMMANDS] alır; ağaca göz atamaz, öğe gönderemez, özel komut gönderemez.
     * Diğer her denetleyici reddedilir.
     */
    override fun onConnect(
        session: MediaSession,
        controller: MediaSession.ControllerInfo,
    ): MediaSession.ConnectionResult {
        if (fullControl(session, controller)) {
            return MediaSession.ConnectionResult.AcceptedResultBuilder(session)
                .setAvailableSessionCommands(
                    MediaSession.ConnectionResult.DEFAULT_SESSION_AND_LIBRARY_COMMANDS.buildUpon()
                        .add(extras.command)
                        .build()
                )
                .setCustomLayout(extras.layout())
                .build()
        }
        if (!platformLegacy(controller)) {
            android.util.Log.w("flowy", "güvenilmeyen medya denetleyicisi reddedildi: ${controller.packageName}")
            return MediaSession.ConnectionResult.reject()
        }
        return MediaSession.ConnectionResult.AcceptedResultBuilder(session)
            .setAvailableSessionCommands(SessionCommands.EMPTY)
            .setAvailablePlayerCommands(LEGACY_PLAYER_COMMANDS)
            .build()
    }

    /** Çekirdek henüz başlamadıysa (Flowy telefonda hiç açılmadı) sürücüye ne yapacağını söyler. */
    private fun openHint(): ImmutableList<MediaItem> = ImmutableList.of(
        MediaItem.Builder()
            .setMediaId(OPEN_HINT)
            .setMediaMetadata(
                MediaMetadata.Builder()
                    .setTitle(ctx.getString(R.string.auto_open_title))
                    .setSubtitle(ctx.getString(R.string.auto_open_body))
                    .setIsBrowsable(false)
                    .setIsPlayable(false)
                    .build()
            )
            .build()
    )

    override fun onCustomCommand(
        session: MediaSession,
        controller: MediaSession.ControllerInfo,
        customCommand: SessionCommand,
        args: Bundle,
    ): ListenableFuture<SessionResult> {
        if (customCommand == extras.command && fullControl(session, controller) && extras.run(args)) {
            return Futures.immediateFuture(SessionResult(SessionResult.RESULT_SUCCESS))
        }
        return Futures.immediateFuture(SessionResult(SessionResult.RESULT_ERROR_PERMISSION_DENIED))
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
            if (json == MediaBridge.BROWSE_OFFLINE) {
                // Çekirdek kapalı: Rust çekirdeği yalnız uygulama açılınca başlar.
                LibraryResult.ofItemList(openHint(), params)
            } else if (json == null) {
                // Bilinmeyen ya da artık geçersiz kimlik.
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
