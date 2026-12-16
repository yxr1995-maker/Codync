package com.codync.android

import android.graphics.SurfaceTexture
import android.media.MediaPlayer
import android.view.Surface
import android.view.TextureView
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import com.codync.android.core.Entry
import com.codync.android.core.SharedFile
import com.codync.android.design.*
import com.kyant.shapes.RoundedRectangle
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

/** A small video a bot shared: system MediaPlayer over the verified local cache, no Media3 dependency. */
@Composable internal fun VideoPreviewCard(entry: Entry, file: SharedFile, menu: MessageMenu, state: AppState, store: AppStore) {
    val context = LocalContext.current
    val tr = translator()
    val scope = rememberCoroutineScope()
    val player = remember { VideoFilePlayer() }
    var loaded by remember { mutableStateOf(false) }
    var loading by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    var generation by remember { mutableIntStateOf(0) }
    val download = state.fileDownloads[file.id]
    val caption = detail(file, download, null, tr)

    DisposableEffect(player) { onDispose { player.release() } }
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { player.pause() }

    suspend fun load() {
        if (loading) return
        val started = generation
        loading = true
        failed = false
        try {
            val cached = store.sharedFile(entryId = entry.id, file = file)
            if (generation != started) return
            player.source(cached.absolutePath)
            loaded = true
        } catch (error: Exception) {
            if (error is CancellationException || generation != started) return
            failed = true
            Analytics.capture(AnalyticsEvent.ChatVideoPreviewPlayed(VideoPreviewFailure.Load))
        } finally {
            if (generation == started) loading = false
        }
    }

    Column(Modifier.fillMaxWidth().clip(RoundedRectangle(16.dp)).background(Palette.bubbleAgent)
        .contextActions(reactions = menu.reactions) { menu.items(listOf(textCopyItem(context, entry.text))) }.padding(14.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Box(Modifier.fillMaxWidth().heightIn(max = 240.dp).clip(RoundedRectangle(10.dp)).background(Palette.bubbleUser)) {
            if (loaded) {
                AndroidView({ ctx -> TextureView(ctx).apply {
                    surfaceTextureListener = player
                    player.attach(this)
                } }, Modifier.fillMaxWidth().height(200.dp))
            } else {
                Box(Modifier.fillMaxWidth().height(160.dp)
                    .semantics(mergeDescendants = true) { contentDescription = tr(if (loading) "Loading" else "Play") }
                    .plainButton(enabled = !loading) { scope.launch { load() } },
                    contentAlignment = Alignment.Center) {
                    if (loading) Text(tr("Loading…"), style = Type.caption2, color = Palette.secondary)
                    else Symbol("play.circle.fill", size = 40.dp, tint = Palette.text)
                }
            }
        }
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Symbol("film", size = 24.dp, tint = Palette.secondary)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Text(file.name, style = Type.subheadline.semibold, color = Palette.text, maxLines = 2, overflow = TextOverflow.Ellipsis)
                Text(if (failed) tr("Couldn't play. Tap to retry.") else caption,
                    style = Type.caption2, color = if (failed) Palette.danger else Palette.secondary)
            }
            Box(Modifier.size(48.dp)
                .semantics(mergeDescendants = true) { contentDescription = tr(if (state.fileDownloads[file.id] is FileDownloadState.Downloading) "Cancel download" else "Download") + " " + file.name }
                .plainButton {
                    if (state.fileDownloads[file.id] is FileDownloadState.Downloading) store.cancelFile(file.id)
                    else store.saveFile(entry.id, entry.botId, file)
                }, contentAlignment = Alignment.Center) {
                Symbol(if (state.fileDownloads[file.id] is FileDownloadState.Downloading) "xmark" else "arrow.down.to.line", size = 20.dp, tint = Palette.text)
            }
        }
        if (loaded) {
            Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Box(Modifier.size(48.dp)
                    .semantics(mergeDescendants = true) { contentDescription = tr("Play") }
                    .plainButton { player.play() }, contentAlignment = Alignment.Center) {
                    Symbol("play.circle", size = 24.dp, tint = Palette.text)
                }
                Box(Modifier.size(48.dp)
                    .semantics(mergeDescendants = true) { contentDescription = tr("Pause") }
                    .plainButton { player.pause() }, contentAlignment = Alignment.Center) {
                    Symbol("pause.circle", size = 24.dp, tint = Palette.text)
                }
                AudioProgress(player)
            }
        }
    }
}

/** One MediaPlayer over the cached file, with a seekable progress bar and no autoplay. */
private class VideoFilePlayer : TextureView.SurfaceTextureListener {
    private val player = MediaPlayer()
    private var surface: Surface? = null
    private var path: String? = null
    private var texture: TextureView? = null
    private var prepared = false
    private var reported = false
    private var failed = false
    private var surfaceReady = false

    val elapsed: Int get() = if (prepared) player.currentPosition else 0
    val duration: Int get() = if (prepared) player.duration else 0

    fun source(path: String) {
        this.path = path
        if (prepared || surfaceReady) prepare()
    }

    fun attach(texture: TextureView) {
        this.texture = texture
        surface?.release()
        surface = texture.surfaceTexture?.let(::Surface)?.also(player::setSurface)
        surfaceReady = true
        if (path != null) prepare()
    }

    fun play() {
        if (prepared && !failed) {
            player.start()
            if (!reported) {
                reported = true
                Analytics.capture(AnalyticsEvent.ChatVideoPreviewPlayed())
            }
        }
    }

    fun pause() {
        if (prepared) player.pause()
    }

    fun seek(fraction: Float) {
        if (!prepared || duration <= 0) return
        player.seekTo((duration * fraction.coerceIn(0f, 1f)).toInt())
    }

    fun release() {
        player.setOnPreparedListener(null)
        player.setOnErrorListener(null)
        player.setOnCompletionListener(null)
        player.release()
        surface?.release()
        surface = null
        texture = null
        surfaceReady = false
        prepared = false
    }

    private fun prepare() {
        val source = path ?: return
        prepared = false
        failed = false
        try {
            player.reset()
            surface?.let(player::setSurface)
            player.setDataSource(source)
            player.setOnPreparedListener { prepared = true }
            player.setOnErrorListener { _, _, _ ->
                failed = true
                Analytics.capture(AnalyticsEvent.ChatVideoPreviewPlayed(VideoPreviewFailure.Playback))
                true
            }
            player.setOnCompletionListener { player.seekTo(0) }
            player.prepareAsync()
        } catch (error: Exception) {
            failed = true
            Analytics.capture(AnalyticsEvent.ChatVideoPreviewPlayed(VideoPreviewFailure.Load))
        }
    }

    override fun onSurfaceTextureAvailable(texture: SurfaceTexture, width: Int, height: Int) {
        attach(this.texture ?: return)
    }

    override fun onSurfaceTextureDestroyed(texture: SurfaceTexture): Boolean {
        surface?.release()
        surface = null
        surfaceReady = false
        prepared = false
        return true
    }

    override fun onSurfaceTextureSizeChanged(texture: SurfaceTexture, width: Int, height: Int) {}
    override fun onSurfaceTextureUpdated(texture: SurfaceTexture) {}
}

/** The playback bar: a tap seeks, a volume-key adjustment moves five percent. */
@Composable private fun AudioProgress(player: VideoFilePlayer) {
    var elapsed by remember { mutableStateOf(0) }
    val duration = player.duration
    LaunchedEffect(player) {
        while (true) {
            elapsed = player.elapsed
            kotlinx.coroutines.delay(250)
        }
    }
    Box(Modifier.size(48.dp).plainButton { player.seek(elapsed.toFloat() / duration.coerceAtLeast(1)) }
        .semantics(mergeDescendants = true) { contentDescription = "${elapsed / 1000}s / ${duration / 1000}s" },
        contentAlignment = Alignment.CenterStart) {
        Box(Modifier.fillMaxWidth().height(4.dp).clip(RoundedRectangle(4.dp)).background(Palette.tertiary))
        Box(Modifier.fillMaxWidth((elapsed.toFloat() / duration.coerceAtLeast(1)).coerceIn(0f, 1f)).height(4.dp)
            .clip(RoundedRectangle(4.dp)).background(Palette.text))
    }
}
