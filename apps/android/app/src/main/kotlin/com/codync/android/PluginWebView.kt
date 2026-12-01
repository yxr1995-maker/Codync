package com.codync.android

import android.annotation.SuppressLint
import android.content.Context
import android.webkit.CookieManager
import android.webkit.JavascriptInterface
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.viewinterop.AndroidView
import com.codync.android.core.HostError
import com.codync.android.core.PluginBridgePolicy
import com.codync.android.core.WireJson
import com.codync.android.design.LocalDark
import java.io.ByteArrayInputStream
import java.nio.charset.StandardCharsets
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

/**
 * Sandboxed WebView hosting a static L4 plugin bundle on Android.
 *
 * Security invariants (mirroring iOS `PluginWebView` and Desktop `PluginSandboxView`):
 * 1. Origin locked to `https://<plugin-id>.plugin.codync.invalid/<bundleHash>/<entry>`.
 * 2. Every network request is intercepted by `shouldInterceptRequest`; ONLY matching same-origin
 *    `/<bundleHash>/<path>` requests resolve via `PluginAssetCache` (`/channel` `pluginUiAsset`).
 *    All external network fetches return 403 empty responses.
 * 3. Entry HTML gets a strict CSP `<meta>` tag + locked-down `window.codync` SDK injected inline.
 * 4. Bridge Token never enters JS/DOM/localStorage — `@JavascriptInterface postMessage` validates
 *    main-frame `webView.url` origin on the main thread, checks `codync/bridge/v1` + method
 *    allowlist, and delegates host/storage calls natively through `AppStore.executePluginBridgeCall`.
 */
@Composable
internal fun PluginWebView(
    pluginId: String,
    bundleHash: String,
    entry: String,
    store: AppStore,
    botsRevision: Int,
    pluginsRevision: Long,
    onOpenBot: (String) -> Unit,
    onNotify: (String) -> Unit,
    onLoadError: (String) -> Unit,
    onGone: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val uriHandler = LocalUriHandler.current
    val dark = LocalDark.current
    val scope = rememberCoroutineScope()

    val currentOpenBot by rememberUpdatedState(onOpenBot)
    val currentNotify by rememberUpdatedState(onNotify)
    val currentLoadError by rememberUpdatedState(onLoadError)
    val currentGone by rememberUpdatedState(onGone)

    val view = remember(pluginId, bundleHash, entry) {
        SandboxedPluginWebView(
            context = context,
            pluginId = pluginId,
            bundleHash = bundleHash,
            entry = entry,
            store = store,
            scope = scope,
            initialDark = dark,
            onOpenBot = { botId -> currentOpenBot(botId) },
            onOpenExternalUrl = { url -> runCatching { uriHandler.openUri(url) } },
            onNotify = { msg -> currentNotify(msg) },
            onLoadError = { err -> currentLoadError(err) },
            onGone = { currentGone() },
        )
    }

    LaunchedEffect(view, botsRevision, pluginsRevision, dark) {
        view.updateTopicValues(botsRevision = botsRevision, pluginsRevision = pluginsRevision, dark = dark)
    }

    AndroidView(
        factory = { view },
        modifier = modifier,
        onRelease = { webView ->
            webView.destroyBridge()
            webView.destroy()
        },
        update = { webView ->
            webView.mountIfNeeded()
        },
    )
}

@SuppressLint("SetJavaScriptEnabled", "ViewConstructor", "AddJavascriptInterface")
private class SandboxedPluginWebView(
    context: Context,
    private val pluginId: String,
    private val bundleHash: String,
    private val entry: String,
    private val store: AppStore,
    private val scope: CoroutineScope,
    initialDark: Boolean,
    private val onOpenBot: (String) -> Unit,
    private val onOpenExternalUrl: (String) -> Unit,
    private val onNotify: (String) -> Unit,
    private val onLoadError: (String) -> Unit,
    private val onGone: () -> Unit,
) : WebView(context) {
    private val normalizedEntry = entry.trim('/').ifEmpty { "index.html" }
    private var mounted = false
    private var destroyed = false
    private var darkMode = initialDark
    private var lastBotsRev: Int? = null
    private var lastPluginsRev: Long? = null
    private var lastTheme: String? = null
    private val watchedTopics = mutableSetOf<String>()

    init {
        settings.javaScriptEnabled = true
        settings.domStorageEnabled = true
        settings.allowFileAccess = false
        settings.allowContentAccess = false
        settings.javaScriptCanOpenWindowsAutomatically = false
        settings.setSupportMultipleWindows(false)
        runCatching { CookieManager.getInstance().setAcceptThirdPartyCookies(this, false) }

        addJavascriptInterface(BridgeHostInterface(), PluginBridgePolicy.INTERFACE_NAME)

        webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse {
                val requestUrl = request.url?.toString()
                val assetPath = PluginBridgePolicy.resolveSandboxAssetRequest(requestUrl, pluginId, bundleHash)
                    ?: return emptyResponse(403, "Forbidden")

                return try {
                    val asset = runBlocking { store.fetchPluginAsset(pluginId, bundleHash, assetPath) }
                    if (assetPath == normalizedEntry && asset.mimeType.startsWith("text/html", ignoreCase = true)) {
                        val rawHtml = String(asset.bytes, StandardCharsets.UTF_8)
                        val hardenedHtml = PluginAssetCache.injectSandboxHeaders(rawHtml, pluginId, bundleHash)
                        WebResourceResponse(
                            "text/html",
                            "utf-8",
                            200,
                            "OK",
                            mapOf("Cache-Control" to "no-store"),
                            ByteArrayInputStream(hardenedHtml.toByteArray(StandardCharsets.UTF_8)),
                        )
                    } else {
                        WebResourceResponse(
                            asset.mimeType,
                            "utf-8",
                            200,
                            "OK",
                            mapOf("Cache-Control" to "max-age=31536000, immutable"),
                            ByteArrayInputStream(asset.bytes),
                        )
                    }
                } catch (error: Exception) {
                    if (request.isForMainFrame) {
                        val message = error.message ?: "Failed to load plugin bundle."
                        post { if (!destroyed) onLoadError(message) }
                    }
                    emptyResponse(502, "Plugin Asset Unavailable")
                }
            }

            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                val url = request.url
                val urlStr = url.toString()
                if (url.scheme == "about") return false
                if (PluginBridgePolicy.resolveSandboxAssetRequest(urlStr, pluginId, bundleHash) != null) return false
                if (PluginBridgePolicy.isOriginMatch(urlStr, pluginId) && !url.fragment.isNullOrEmpty()) return false
                if (request.hasGesture() && PluginBridgePolicy.isAllowedExternalUrl(urlStr)) {
                    onOpenExternalUrl(urlStr)
                }
                return true
            }

            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                destroyed = true
                onGone()
                return true
            }
        }
    }

    fun mountIfNeeded() {
        if (mounted || destroyed) return
        mounted = true
        val frameUrl = PluginBridgePolicy.sandboxFrameUrl(pluginId, bundleHash, normalizedEntry)
        loadUrl(frameUrl)
    }

    fun updateTopicValues(botsRevision: Int, pluginsRevision: Long, dark: Boolean) {
        darkMode = dark
        val themeValue = if (dark) "dark" else "light"
        if (lastTheme != null && lastTheme != themeValue && "theme" in watchedTopics) {
            pushTopicEvent("theme", buildJsonObject { put("resolved", themeValue) })
        }
        lastTheme = themeValue

        if (lastBotsRev != null && lastBotsRev != botsRevision && "bots" in watchedTopics) {
            pushTopicEvent("bots", buildJsonObject { put("rev", botsRevision) })
        }
        lastBotsRev = botsRevision

        if (lastPluginsRev != null && lastPluginsRev != pluginsRevision && "plugins" in watchedTopics) {
            pushTopicEvent("plugins", buildJsonObject { put("rev", pluginsRevision) })
        }
        lastPluginsRev = pluginsRevision
    }

    fun destroyBridge() {
        if (destroyed) return
        destroyed = true
        watchedTopics.clear()
        runCatching { removeJavascriptInterface(PluginBridgePolicy.INTERFACE_NAME) }
        runCatching { stopLoading() }
        runCatching { loadUrl("about:blank") }
        runCatching { clearHistory() }
    }

    private inner class BridgeHostInterface {
        @JavascriptInterface
        fun postMessage(rawJson: String) {
            post {
                if (destroyed) return@post
                // WebView.getUrl() must be accessed on the main thread right when dispatching.
                val request = PluginBridgePolicy.validateBridgeMessage(rawJson, url, pluginId) ?: return@post
                handleValidatedRequest(request.id, request.method, request.params)
            }
        }
    }

    private fun handleValidatedRequest(id: String, method: String, params: JsonObject) {
        when (method) {
            "ui.getTheme" -> {
                val resolved = if (darkMode) "dark" else "light"
                deliverResponse(id, ok = true, result = buildJsonObject { put("resolved", resolved) })
            }
            "ui.openBot" -> {
                val botId = params["botId"]?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                if (botId.isEmpty()) {
                    deliverError(id, 400, "ui.openBot requires botId")
                    return
                }
                onOpenBot(botId)
                deliverResponse(id, ok = true, result = buildJsonObject { put("ok", true) })
            }
            "ui.openLink" -> {
                val targetUrl = params["url"]?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                if (!PluginBridgePolicy.isAllowedExternalUrl(targetUrl)) {
                    deliverError(id, 403, "URL scheme is not permitted")
                    return
                }
                onOpenExternalUrl(targetUrl)
                deliverResponse(id, ok = true, result = buildJsonObject { put("ok", true) })
            }
            "ui.notify" -> {
                val message = params["message"]?.jsonPrimitive?.contentOrNull?.trim().orEmpty()
                if (message.isEmpty()) {
                    deliverError(id, 400, "ui.notify requires message")
                    return
                }
                onNotify(message)
                deliverResponse(id, ok = true, result = buildJsonObject { put("ok", true) })
            }
            "host.watch" -> {
                val topic = PluginBridgePolicy.sanitizeWatchTopic(params["topic"])
                if (topic == null) {
                    deliverError(id, 400, "Unsupported watch topic")
                    return
                }
                watchedTopics += topic
                deliverResponse(id, ok = true, result = buildJsonObject { put("ok", true); put("topic", topic) })
                if (topic == "theme") {
                    val resolved = if (darkMode) "dark" else "light"
                    pushTopicEvent("theme", buildJsonObject { put("resolved", resolved) })
                }
            }
            "host.unwatch" -> {
                val topic = PluginBridgePolicy.sanitizeWatchTopic(params["topic"])
                if (topic == null) {
                    deliverError(id, 400, "Unsupported watch topic")
                    return
                }
                watchedTopics -= topic
                deliverResponse(id, ok = true, result = buildJsonObject { put("ok", true); put("topic", topic) })
            }
            else -> {
                scope.launch {
                    try {
                        val result = store.executePluginBridgeCall(pluginId, bundleHash, method, params)
                        if (!destroyed) deliverResponse(id, ok = true, result = result)
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (error: HostError) {
                        if (!destroyed) deliverError(id, error.status, error.message)
                    } catch (error: Exception) {
                        if (!destroyed) deliverError(id, 500, error.message ?: "Bridge call failed")
                    }
                }
            }
        }
    }

    private fun deliverResponse(id: String, ok: Boolean, result: JsonElement? = null) {
        val envelope = buildJsonObject {
            put("kind", PluginBridgePolicy.MESSAGE_KIND)
            put("apiVersion", PluginBridgePolicy.API_VERSION)
            put("id", id)
            put("ok", ok)
            if (ok && result != null) put("result", result)
        }
        evaluateBridgeEnvelope(envelope)
    }

    private fun deliverError(id: String, status: Int, message: String) {
        val envelope = buildJsonObject {
            put("kind", PluginBridgePolicy.MESSAGE_KIND)
            put("apiVersion", PluginBridgePolicy.API_VERSION)
            put("id", id)
            put("ok", false)
            put("error", buildJsonObject {
                put("status", status)
                put("message", message)
            })
        }
        evaluateBridgeEnvelope(envelope)
    }

    private fun pushTopicEvent(topic: String, payload: JsonElement) {
        val envelope = buildJsonObject {
            put("kind", PluginBridgePolicy.MESSAGE_KIND)
            put("apiVersion", PluginBridgePolicy.API_VERSION)
            put("event", topic)
            put("payload", payload)
        }
        evaluateBridgeEnvelope(envelope)
    }

    private fun evaluateBridgeEnvelope(envelope: JsonObject) {
        if (destroyed) return
        val json = WireJson.encodeToString(JsonObject.serializer(), envelope)
        val js = "window.__codyncBridgeDeliver && window.__codyncBridgeDeliver($json);"
        post {
            if (!destroyed) evaluateJavascript(js, null)
        }
    }

    private fun emptyResponse(statusCode: Int, reasonPhrase: String): WebResourceResponse =
        WebResourceResponse(
            "text/plain",
            "utf-8",
            statusCode,
            reasonPhrase,
            emptyMap(),
            ByteArrayInputStream(ByteArray(0)),
        )
}
