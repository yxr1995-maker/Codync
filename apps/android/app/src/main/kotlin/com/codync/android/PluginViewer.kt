package com.codync.android

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.codync.android.core.LinkState
import com.codync.android.core.PluginBridgePolicy
import com.codync.android.core.PluginNavSlot
import com.codync.android.core.PluginSandboxResolution
import com.codync.android.design.*
import com.kyant.shapes.Capsule
import com.kyant.shapes.RoundedRectangle
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay

internal fun resolvedPluginSymbol(icon: String): String =
    if (symbolRes(icon) != null) icon else "square.grid.2x2"

/**
 * Container tab view for an L4 plugin `main-nav` slot on Android.
 * Handles active-state resolution vs graceful fallback card, `/channel`-cached WebView mounting,
 * `ui.bundleHash` update reload banners, and transient `ui.notify` toasts.
 */
@Composable
internal fun PluginViewer(
    slot: PluginNavSlot,
    state: AppState,
    store: AppStore,
    barSpace: Dp,
    onOpenBot: (String) -> Unit,
    onBackToBots: () -> Unit,
    onOpenPluginSettings: () -> Unit,
) {
    val currentPlugin = state.hostPlugins.firstOrNull { it.id == slot.pluginId }
    val online = state.connection is LinkState.Ready
    val resolution = PluginBridgePolicy.resolveSandboxState(
        online = online,
        plugin = currentPlugin,
        expectedEntry = slot.entry,
    )

    var mountedHash by remember(slot.key) { mutableStateOf<String?>(null) }
    var mountedEntry by remember(slot.key) { mutableStateOf<String?>(null) }
    var loadError by remember(slot.key) { mutableStateOf<String?>(null) }
    var crashed by remember(slot.key) { mutableStateOf(false) }
    var reloadEpoch by remember(slot.key) { mutableIntStateOf(0) }
    var toastMessage by remember(slot.key) { mutableStateOf<String?>(null) }
    var toastSeq by remember(slot.key) { mutableIntStateOf(0) }

    fun reloadBundle() {
        crashed = false
        loadError = null
        mountedHash = null
        mountedEntry = null
        store.invalidatePluginToken(slot.pluginId)
        reloadEpoch += 1
    }

    LaunchedEffect(resolution) {
        if (resolution is PluginSandboxResolution.Unavailable) {
            store.invalidatePluginToken(slot.pluginId)
            mountedHash = null
            mountedEntry = null
            loadError = null
            crashed = false
        }
    }

    val readyHash = (resolution as? PluginSandboxResolution.Ready)?.bundleHash
    val readyEntry = (resolution as? PluginSandboxResolution.Ready)?.entry
    LaunchedEffect(slot.key, readyHash, readyEntry, reloadEpoch) {
        if (readyHash == null || readyEntry == null) return@LaunchedEffect
        // Keep the active bundle mounted across background updates until the user taps Reload.
        if (mountedHash != null) return@LaunchedEffect
        loadError = null
        try {
            val normalizedEntry = readyEntry.trim('/').ifEmpty { "index.html" }
            store.fetchPluginAsset(slot.pluginId, readyHash, normalizedEntry)
            mountedHash = readyHash
            mountedEntry = normalizedEntry
            crashed = false
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (error: Exception) {
            loadError = error.message ?: "Could not load plugin."
        }
    }

    LaunchedEffect(toastSeq) {
        if (toastMessage != null) {
            delay(3_000)
            toastMessage = null
        }
    }

    val symbol = resolvedPluginSymbol(slot.icon)

    Box(Modifier.fillMaxSize().background(Palette.background).statusBarsPadding()) {
        Column(Modifier.fillMaxSize()) {
            ScreenHeader(
                title = {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        Text(
                            slot.title,
                            style = Type.body.semibold,
                            color = Palette.text,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            state.computerName,
                            style = Type.caption,
                            color = Palette.secondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                },
                trailing = {
                    if (resolution is PluginSandboxResolution.Ready) {
                        IconButton("Reload", "arrow.clockwise") { reloadBundle() }
                    }
                },
            )

            Box(Modifier.weight(1f).fillMaxWidth().padding(bottom = barSpace)) {
                when (resolution) {
                    is PluginSandboxResolution.Unavailable -> {
                        PluginFallbackCard(
                            symbol = symbol,
                            title = "Plugin unavailable",
                            message = resolution.reason,
                            onBackToBots = onBackToBots,
                            onOpenPluginSettings = onOpenPluginSettings,
                        )
                    }
                    is PluginSandboxResolution.Ready -> {
                        val activeHash = mountedHash
                        val activeEntry = mountedEntry
                        when {
                            crashed -> {
                                PluginFallbackCard(
                                    symbol = symbol,
                                    title = "Plugin view stopped",
                                    message = "The embedded view encountered an unexpected error.",
                                    onBackToBots = onBackToBots,
                                    onReload = ::reloadBundle,
                                )
                            }
                            loadError != null && activeHash == null -> {
                                PluginFallbackCard(
                                    symbol = symbol,
                                    title = "Could not load plugin",
                                    message = loadError ?: "Could not load plugin.",
                                    onBackToBots = onBackToBots,
                                    onReload = ::reloadBundle,
                                )
                            }
                            activeHash != null && activeEntry != null -> {
                                Box(Modifier.fillMaxSize()) {
                                    key("${slot.key}::$activeHash::$reloadEpoch") {
                                        PluginWebView(
                                            pluginId = slot.pluginId,
                                            bundleHash = activeHash,
                                            entry = activeEntry,
                                            store = store,
                                            botsRevision = state.bots.size,
                                            pluginsRevision = state.hostPluginsRev,
                                            onOpenBot = onOpenBot,
                                            onNotify = { msg ->
                                                toastMessage = msg
                                                toastSeq += 1
                                            },
                                            onLoadError = { err ->
                                                loadError = err
                                                mountedHash = null
                                                mountedEntry = null
                                            },
                                            onGone = {
                                                crashed = true
                                                store.invalidatePluginToken(slot.pluginId)
                                            },
                                            modifier = Modifier.fillMaxSize(),
                                        )
                                    }

                                    if (PluginBridgePolicy.hasBundleUpdate(activeHash, resolution.bundleHash)) {
                                        PluginUpdateBanner(
                                            onReload = ::reloadBundle,
                                            modifier = Modifier
                                                .align(Alignment.TopCenter)
                                                .padding(horizontal = 12.dp, vertical = 8.dp),
                                        )
                                    }
                                }
                            }
                            else -> {
                                Column(
                                    Modifier.fillMaxSize(),
                                    horizontalAlignment = Alignment.CenterHorizontally,
                                    verticalArrangement = Arrangement.spacedBy(12.dp, Alignment.CenterVertically),
                                ) {
                                    Spinner(24.dp)
                                    Text(
                                        "${tr("Loading")} ${slot.title}…",
                                        style = Type.subheadline,
                                        color = Palette.secondary,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }

        AnimatedVisibility(
            visible = toastMessage != null,
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .padding(bottom = barSpace + 12.dp, start = 16.dp, end = 16.dp),
            enter = fadeIn(Motion.fade()) + slideInVertically(Motion.layoutOffset) { it / 2 },
            exit = fadeOut(Motion.fade()) + slideOutVertically(Motion.layoutOffset) { it / 2 },
        ) {
            toastMessage?.let { message ->
                Text(
                    message,
                    style = Type.subheadline.medium,
                    color = Palette.text,
                    modifier = Modifier
                        .clip(Capsule())
                        .background(Palette.bubbleAgent)
                        .padding(horizontal = 14.dp, vertical = 9.dp),
                )
            }
        }
    }
}

@Composable
private fun PluginUpdateBanner(
    onReload: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Row(
        modifier
            .fillMaxWidth()
            .clip(RoundedRectangle(14.dp))
            .background(Palette.surface)
            .border(1.dp, Palette.border, RoundedRectangle(14.dp))
            .padding(horizontal = 12.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Symbol("arrow.triangle.2.circlepath", size = 18.dp, tint = Palette.text)
        Text(
            tr("New plugin UI available"),
            style = Type.subheadline.medium,
            color = Palette.text,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        Spacer(Modifier.weight(1f))
        PrimaryButton("Reload", action = onReload)
    }
}

@Composable
private fun PluginFallbackCard(
    symbol: String,
    title: String,
    message: String,
    onBackToBots: () -> Unit,
    onOpenPluginSettings: (() -> Unit)? = null,
    onReload: (() -> Unit)? = null,
) {
    Column(
        Modifier.fillMaxSize().padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(16.dp, Alignment.CenterVertically),
    ) {
        EmptyState(symbol, title, message = message)
        Row(
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            if (onReload != null) {
                PrimaryButton("Reload", action = onReload)
                SecondaryButton("Back to Bots", action = onBackToBots)
            } else {
                if (onOpenPluginSettings != null) {
                    SecondaryButton("Open Plugin Settings", action = onOpenPluginSettings)
                }
                PrimaryButton("Back to Bots", action = onBackToBots)
            }
        }
    }
}
