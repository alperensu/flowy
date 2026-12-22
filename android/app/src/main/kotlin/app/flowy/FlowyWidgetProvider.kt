package app.flowy

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.widget.RemoteViews
import androidx.core.content.ContextCompat

/** Ana ekran denetimleri aynı Rust medya durumuna bağlıdır. */
class FlowyWidgetProvider : AppWidgetProvider() {
    companion object {
        private const val TOGGLE = "app.flowy.widget.TOGGLE"
        private const val NEXT = "app.flowy.widget.NEXT"
        private const val SAVE = "app.flowy.widget.SAVE"
        private const val EXTRA_KEY = "key"
        private const val EXTRA_LIKED = "liked"

        fun refreshAll(ctx: Context) {
            val mgr = AppWidgetManager.getInstance(ctx)
            val ids = mgr.getAppWidgetIds(ComponentName(ctx, FlowyWidgetProvider::class.java))
            for (id in ids) mgr.updateAppWidget(id, views(ctx))
        }

        private fun button(ctx: Context, action: String, code: Int, extras: Intent.() -> Unit = {}): PendingIntent =
            PendingIntent.getBroadcast(ctx, code,
                Intent(ctx, FlowyWidgetProvider::class.java).setAction(action).apply(extras),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)

        private fun launch(ctx: Context): PendingIntent =
            PendingIntent.getActivity(ctx, 20, Intent(ctx, FlowyActivity::class.java),
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)

        private fun views(ctx: Context): RemoteViews {
            val s = MediaBridge.snapshot
            val view = RemoteViews(ctx.packageName, R.layout.widget_player)
            view.setTextViewText(R.id.widget_title, s.title.ifEmpty { ctx.getString(R.string.widget_empty) })
            view.setTextViewText(R.id.widget_artist, s.artist)
            view.setImageViewResource(R.id.widget_toggle,
                if (s.playing) android.R.drawable.ic_media_pause else android.R.drawable.ic_media_play)
            view.setImageViewResource(R.id.widget_save, if (s.liked) R.drawable.ic_saved else R.drawable.ic_save)
            view.setContentDescription(R.id.widget_toggle, ctx.getString(if (s.playing) R.string.pause else R.string.play))
            view.setContentDescription(R.id.widget_save, ctx.getString(if (s.liked) R.string.unsave else R.string.save))
            val art = MediaArtwork.bitmapFor(s.artUri)
            if (art != null) {
                // RemoteViews Binder sınırı: küçük kare kapak.
                val scaled = Bitmap.createScaledBitmap(art, 160, 160, true)
                view.setImageViewBitmap(R.id.widget_cover, scaled)
            } else view.setImageViewResource(R.id.widget_cover, R.mipmap.ic_launcher)
            view.setOnClickPendingIntent(R.id.widget_title, launch(ctx))
            view.setOnClickPendingIntent(R.id.widget_cover, launch(ctx))
            view.setOnClickPendingIntent(R.id.widget_toggle, button(ctx, TOGGLE, 21))
            view.setOnClickPendingIntent(R.id.widget_next, button(ctx, NEXT, 22))
            // Kaydet: ekranda görünen parça ve istenen durum düğmeye gömülür; yürütmede Rust
            // çalan parçayla karşılaştırır (A gösterilirken B'ye geçildiyse B değişmez).
            view.setOnClickPendingIntent(R.id.widget_save, button(ctx, SAVE, 23) {
                putExtra(EXTRA_KEY, s.key)
                putExtra(EXTRA_LIKED, !s.liked)
            })
            return view
        }
    }

    override fun onUpdate(ctx: Context, mgr: AppWidgetManager, ids: IntArray) {
        for (id in ids) mgr.updateAppWidget(id, views(ctx))
    }

    override fun onReceive(ctx: Context, intent: Intent) {
        if (intent.action !in setOf(TOGGLE, NEXT, SAVE)) {
            super.onReceive(ctx, intent)
            return
        }
        if (!MediaBridge.snapshot.hasTrack) {
            // Süreç/çekirdek yoksa uygulama açılır; kullanıcının geri yüklenen kuyruğu seçilebilir.
            launch(ctx).send()
            return
        }
        when (intent.action) {
            TOGGLE -> try {
                ContextCompat.startForegroundService(ctx,
                    Intent(ctx, FlowyPlaybackService::class.java)
                        .setAction(FlowyPlaybackService.ACTION_TOGGLE)
                        .putExtra(FlowyPlaybackService.EXTRA_TOKEN, MediaBridge.token))
            } catch (_: RuntimeException) { launch(ctx).send() }
            NEXT -> if (MediaBridge.snapshot.hasNext) MediaBridge.command(MediaBridge.CMD_NEXT)
            SAVE -> {
                val key = intent.getStringExtra(EXTRA_KEY)
                if (key != null && intent.hasExtra(EXTRA_LIKED)) {
                    MediaBridge.like(key, intent.getBooleanExtra(EXTRA_LIKED, false))
                }
            }
        }
    }
}
