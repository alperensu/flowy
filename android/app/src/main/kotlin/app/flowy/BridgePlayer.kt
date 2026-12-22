package app.flowy

import android.net.Uri
import android.os.Looper
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MediaMetadata
import androidx.media3.common.Player
import androidx.media3.common.SimpleBasePlayer
import com.google.common.collect.ImmutableList
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture

/**
 * Media3 oyuncusu: gerÃ§ek oynatma Rust'ta. Durum [MediaBridge.snapshot]'tan okunur, eylemler
 * Rust komutlarÄ±na Ã§evrilir (aynÄ± kuyruk, aynÄ± motor).
 */
class BridgePlayer(looper: Looper, private val onWantPlay: () -> Boolean) : SimpleBasePlayer(looper) {

    fun refresh() = invalidateState()

    override fun getState(): State {
        val s = MediaBridge.snapshot
        val cmds = Player.Commands.Builder()
            .add(Player.COMMAND_PLAY_PAUSE)
            .add(Player.COMMAND_STOP)
            .add(Player.COMMAND_GET_CURRENT_MEDIA_ITEM)
            .add(Player.COMMAND_GET_METADATA)
            .add(Player.COMMAND_GET_TIMELINE)
            .add(Player.COMMAND_SEEK_IN_CURRENT_MEDIA_ITEM)
            .add(Player.COMMAND_SEEK_TO_PREVIOUS)
            .add(Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM)
            // Android Auto'da seçilen öğe: oturum geri çağrısı (AutoLibrary) Rust'ta çaldırır;
            // güvenilmeyen denetleyiciler bu komutları bağlanırken almaz.
            .add(Player.COMMAND_SET_MEDIA_ITEM)
            .add(Player.COMMAND_CHANGE_MEDIA_ITEMS)
        if (s.hasNext) {
            cmds.add(Player.COMMAND_SEEK_TO_NEXT).add(Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM)
        }
        val b = State.Builder().setAvailableCommands(cmds.build())
        if (!s.hasTrack) {
            return b.setPlaybackState(Player.STATE_IDLE).build()
        }
        val meta = MediaMetadata.Builder()
            .setTitle(s.title)
            .setArtist(s.artist)
            .setAlbumTitle(s.album.ifEmpty { null })
            .setIsPlayable(true)
        // Oturum meta verisine yalnız uzak (https) kapak adresi girer; yerel dosya yolu dışarı verilmez.
        if (s.artUri.startsWith("https://")) meta.setArtworkUri(Uri.parse(s.artUri))
        else if (s.artUri.startsWith("file://")) {
            MediaArtwork.dataFor(s.artUri)?.let { meta.setArtworkData(it, MediaMetadata.PICTURE_TYPE_FRONT_COVER) }
        }
        val item = MediaItemData.Builder(s.key)
            .setMediaItem(MediaItem.Builder().setMediaId(s.key).setMediaMetadata(meta.build()).build())
            .setMediaMetadata(meta.build())
            .setDurationUs(if (s.durationMs > 0) s.durationMs * 1000 else C.TIME_UNSET)
            .setIsSeekable(s.durationMs > 0)
            .build()
        // Media3 "sonraki/önceki" düğmelerini ancak çevrede öğe varsa etkinleştirir: gerçek kuyruk
        // Rust'ta; burada yalnız yer tutucu öğeler vardır (içerikleri gösterilmez).
        val items = ImmutableList.builder<MediaItemData>()
        var cur = 0
        if (s.hasPrev) {
            items.add(MediaItemData.Builder("flowy-prev").setIsPlaceholder(true).build())
            cur = 1
        }
        items.add(item)
        if (s.hasNext) items.add(MediaItemData.Builder("flowy-next").setIsPlaceholder(true).build())
        b.setPlaylist(items.build())
            .setCurrentMediaItemIndex(cur)
            .setPlaybackState(Player.STATE_READY)
            .setPlayWhenReady(s.playing, Player.PLAY_WHEN_READY_CHANGE_REASON_USER_REQUEST)
        if (s.playing) {
            b.setContentPositionMs(PositionSupplier.getExtrapolating(s.positionMs, 1f))
        } else {
            b.setContentPositionMs(s.positionMs)
        }
        return b.build()
    }

    override fun handleSetPlayWhenReady(playWhenReady: Boolean): ListenableFuture<*> {
        if (playWhenReady) {
            if (onWantPlay()) {
                MediaBridge.optimisticPlaying(true)
                MediaBridge.command(MediaBridge.CMD_PLAY)
            }
        } else {
            MediaBridge.optimisticPlaying(false)
            MediaBridge.command(MediaBridge.CMD_PAUSE)
        }
        return Futures.immediateVoidFuture()
    }

    override fun handleSeek(mediaItemIndex: Int, positionMs: Long, seekCommand: Int): ListenableFuture<*> {
        when (seekCommand) {
            Player.COMMAND_SEEK_TO_NEXT, Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM ->
                MediaBridge.command(MediaBridge.CMD_NEXT)
            Player.COMMAND_SEEK_TO_PREVIOUS, Player.COMMAND_SEEK_TO_PREVIOUS_MEDIA_ITEM ->
                MediaBridge.command(MediaBridge.CMD_PREV)
            Player.COMMAND_SEEK_IN_CURRENT_MEDIA_ITEM ->
                MediaBridge.command(MediaBridge.CMD_SEEK, positionMs.coerceAtLeast(0))
            else -> {}
        }
        return Futures.immediateVoidFuture()
    }

    // Kuyruk Rust'tadır: öğe listesi değişiklikleri burada uygulanmaz (seçim AutoLibrary'de
    // Rust'a gider, durum bir sonraki anlık görüntüyle gelir). Varsayılan uygulama özel durum
    // fırlattığı için hepsi etkisiz tamamlanır.
    override fun handleSetMediaItems(
        mediaItems: MutableList<MediaItem>, startIndex: Int, startPositionMs: Long,
    ): ListenableFuture<*> = Futures.immediateVoidFuture()

    override fun handleAddMediaItems(index: Int, mediaItems: MutableList<MediaItem>): ListenableFuture<*> =
        Futures.immediateVoidFuture()

    override fun handleMoveMediaItems(fromIndex: Int, toIndex: Int, newIndex: Int): ListenableFuture<*> =
        Futures.immediateVoidFuture()

    override fun handleReplaceMediaItems(
        fromIndex: Int, toIndex: Int, mediaItems: MutableList<MediaItem>,
    ): ListenableFuture<*> = Futures.immediateVoidFuture()

    override fun handleRemoveMediaItems(fromIndex: Int, toIndex: Int): ListenableFuture<*> =
        Futures.immediateVoidFuture()

    override fun handleStop(): ListenableFuture<*> {
        MediaBridge.optimisticPlaying(false)
        MediaBridge.command(MediaBridge.CMD_STOP)
        // Durdurma: hizmet ve bildirim kesin kalkar (bağlı denetleyici olsa da); sonraki çalmada yeniden başlar.
        MediaBridge.service?.stopPlayback()
        return Futures.immediateVoidFuture()
    }
}
