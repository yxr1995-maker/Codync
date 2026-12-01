package com.codync.android

import com.codync.android.core.HostError
import com.codync.android.core.LinkState
import com.codync.android.core.MirrorEvent
import com.codync.android.core.PluginBridgePolicy
import com.codync.android.core.PluginClient
import com.codync.android.core.PluginNavSlot
import com.codync.android.core.PluginSummary
import com.codync.android.core.PluginsChangedEvent
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put

internal fun mainNavPluginSlots(states: List<AppState>): List<PluginNavSlot> =
    states.flatMap { it.mainNavPluginSlots }

internal suspend fun AppStore.syncHostPlugins(force: Boolean = false) {
    val active = channel?.takeIf { it.state.value is LinkState.Ready } ?: return
    val current = state.value
    val knownRev = if (!force && current.hostPluginsLoaded && current.hostPluginsRev > 0) current.hostPluginsRev else null
    try {
        val response = PluginClient.pluginsSnapshot(active, sinceRev = knownRev)
        if (response.unchanged == true) {
            mutableState.update { state ->
                val nextRev = if (response.rev > state.hostPluginsRev) response.rev else state.hostPluginsRev
                if (state.hostPluginsRev == nextRev && state.hostPluginsLoaded && state.hostPluginError == null) state
                else state.copy(hostPluginsRev = nextRev, hostPluginsLoaded = true, hostPluginError = null)
            }
            return
        }
        response.plugins?.let { applyHostPluginsSnapshot(response.rev, it) }
    } catch (error: CancellationException) {
        throw error
    } catch (error: HostError) {
        if (error.status == 404 || error.message.contains("unknown method", ignoreCase = true)) {
            mutableState.update { state ->
                if (state.hostPlugins.isEmpty() && state.hostPluginsLoaded && state.hostPluginError == null) state
                else state.copy(hostPlugins = emptyList(), hostPluginsLoaded = true, hostPluginError = null)
            }
            return
        }
        mutableState.update { it.copy(hostPluginError = error.message) }
    } catch (error: Exception) {
        mutableState.update { it.copy(hostPluginError = error.message ?: "Couldn't load plugins.") }
    }
}

internal fun AppStore.applyHostPluginsSnapshot(rev: Long, plugins: List<PluginSummary>) {
    invalidateStalePluginTokens(plugins)
    mutableState.update { state ->
        val nextRev = if (rev >= state.hostPluginsRev) rev else state.hostPluginsRev
        val nextPlugins = if (state.hostPlugins == plugins) state.hostPlugins else plugins
        state.copy(
            hostPlugins = nextPlugins,
            hostPluginsRev = nextRev,
            hostPluginsLoaded = true,
            hostPluginError = null,
        )
    }
}

internal fun AppStore.applyHostPluginsChanged(event: PluginsChangedEvent) {
    event.plugins?.let { list ->
        applyHostPluginsSnapshot(event.rev, list)
        return
    }
    val pluginId = event.pluginId?.takeIf { it.isNotEmpty() }
    if (pluginId == null) {
        contextScope.launch { syncHostPlugins(force = true) }
        return
    }

    if (event.uninstalled || event.state == "uninstalled") {
        invalidatePluginToken(pluginId)
        mutableState.update { state ->
            val filtered = state.hostPlugins.filterNot { it.id == pluginId }
            val nextRev = if (event.rev > state.hostPluginsRev) event.rev else state.hostPluginsRev
            state.copy(
                hostPlugins = if (filtered == state.hostPlugins) state.hostPlugins else filtered,
                hostPluginsRev = nextRev,
                hostPluginsLoaded = true,
                hostPluginError = null,
            )
        }
        return
    }

    event.plugin?.let { updated ->
        val next = state.value.hostPlugins.toMutableList()
        val idx = next.indexOfFirst { it.id == updated.id }
        if (idx >= 0) next[idx] = updated else next.add(updated)
        applyHostPluginsSnapshot(event.rev, next)
        return
    }

    val nextState = event.state
    if (!nextState.isNullOrEmpty()) {
        val currentList = state.value.hostPlugins
        val idx = currentList.indexOfFirst { it.id == pluginId }
        if (idx >= 0) {
            val existing = currentList[idx]
            val updated = existing.copy(
                state = nextState,
                enabled = if (nextState == "disabled") false else existing.enabled,
            )
            val next = currentList.toMutableList().apply { set(idx, updated) }
            applyHostPluginsSnapshot(event.rev, next)
            return
        }
    }

    // Fallback for partial delta referencing an unknown plugin.
    contextScope.launch { syncHostPlugins(force = true) }
}

internal fun AppStore.receiveHostPlugins(events: List<MirrorEvent>) {
    for (event in events) {
        when (event) {
            is MirrorEvent.PluginsSnapshot -> applyHostPluginsSnapshot(event.rev, event.plugins)
            is MirrorEvent.PluginsChanged -> applyHostPluginsChanged(event.event)
            else -> {}
        }
    }
}

internal fun AppStore.invalidatePluginToken(pluginId: String? = null) {
    if (pluginId != null) {
        pluginBridgeTokens.remove(pluginId)
    } else {
        pluginBridgeTokens.clear()
    }
}

private fun AppStore.invalidateStalePluginTokens(next: List<PluginSummary>) {
    val byId = next.associateBy { it.id }
    for ((pluginId, cached) in pluginBridgeTokens.entries.toList()) {
        val summary = byId[pluginId]
        val hash = summary?.ui?.bundleHash.orEmpty()
        if (summary == null || summary.state != "running" || hash != cached.bundleHash) {
            pluginBridgeTokens.remove(pluginId)
        }
    }
}

internal suspend fun AppStore.fetchPluginAsset(
    pluginId: String,
    bundleHash: String,
    assetPath: String,
): CachedPluginAsset {
    val current = state.value
    if (current.connection !is LinkState.Ready) {
        throw HostError(503, "Host is offline.")
    }
    val plugin = current.hostPlugins.firstOrNull { it.id == pluginId }
    if (plugin == null || plugin.state != "running" || plugin.ui?.bundleHash.orEmpty() != bundleHash) {
        throw HostError(409, "Plugin is not running on the active bundle.")
    }
    val active = ready()
    return pluginAssets.getOrFetch(
        computerId = current.computer.id,
        pluginId = pluginId,
        bundleHash = bundleHash,
        assetPath = assetPath,
    ) { path ->
        PluginClient.pluginUiAsset(active, pluginId, bundleHash, path)
    }
}

internal suspend fun AppStore.executePluginBridgeCall(
    pluginId: String,
    expectedHash: String,
    method: String,
    params: JsonObject,
): JsonElement {
    if (method !in PluginBridgePolicy.ALLOWED_METHODS) {
        throw HostError(403, "Bridge method not allowed: $method")
    }
    val current = state.value
    val plugin = current.hostPlugins.firstOrNull { it.id == pluginId }
    if (current.connection !is LinkState.Ready || plugin == null || plugin.state != "running") {
        invalidatePluginToken(pluginId)
        throw HostError(403, "Plugin is not active.")
    }
    if (expectedHash.isNotEmpty() && plugin.ui?.bundleHash.orEmpty() != expectedHash) {
        invalidatePluginToken(pluginId)
        throw HostError(409, "Plugin bundle updated; reload required.")
    }

    val (hostMethod, hostParams) = mapBridgeMethodToHost(method, params)
    val active = ready()
    val token = resolvePluginBridgeToken(active, pluginId, expectedHash, forceRefresh = false)
    return try {
        val raw = PluginClient.pluginBridgeCall(active, token, hostMethod, hostParams)
        unwrapBridgeResponse(raw, method)
    } catch (error: HostError) {
        if (error.status == 401) {
            invalidatePluginToken(pluginId)
            val refreshed = resolvePluginBridgeToken(active, pluginId, expectedHash, forceRefresh = true)
            val retry = PluginClient.pluginBridgeCall(active, refreshed, hostMethod, hostParams)
            unwrapBridgeResponse(retry, method)
        } else {
            throw error
        }
    }
}

private suspend fun AppStore.resolvePluginBridgeToken(
    active: com.codync.android.core.EncryptedChannel,
    pluginId: String,
    expectedHash: String,
    forceRefresh: Boolean,
): String {
    val mutex = pluginTokenLocks.computeIfAbsent(pluginId) { Mutex() }
    return mutex.withLock {
        val nowMs = System.currentTimeMillis()
        if (!forceRefresh) {
            val cached = pluginBridgeTokens[pluginId]
            if (cached != null && cached.bundleHash == expectedHash && nowMs < cached.expiresAt - 30_000L) {
                return@withLock cached.token
            }
        }
        val issued = PluginClient.pluginBridgeToken(active, pluginId)
        val actualHash = issued.uiBundleHash.orEmpty()
        if (expectedHash.isNotEmpty() && actualHash.isNotEmpty() && actualHash != expectedHash) {
            throw HostError(409, "Plugin bundle updated; reload required.")
        }
        pluginBridgeTokens[pluginId] = AppStore.CachedPluginBridgeToken(
            token = issued.token,
            bundleHash = if (expectedHash.isNotEmpty()) expectedHash else actualHash,
            expiresAt = issued.expiresAt,
        )
        issued.token
    }
}

internal fun mapBridgeMethodToHost(method: String, params: JsonObject): Pair<String, JsonObject> = when (method) {
    "host.getBots" -> "bots.list" to JsonObject(emptyMap())
    "host.getRoutines" -> {
        val botId = params["botId"]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotEmpty() }
        val payload = buildJsonObject { if (botId != null) put("botId", botId) }
        "routines.list" to payload
    }
    "host.get" -> {
        val resource = params["resource"]?.jsonPrimitive?.contentOrNull
        when (resource) {
            "bots" -> "bots.list" to JsonObject(emptyMap())
            "routines" -> {
                val botId = params["botId"]?.jsonPrimitive?.contentOrNull?.takeIf { it.isNotEmpty() }
                val payload = buildJsonObject { if (botId != null) put("botId", botId) }
                "routines.list" to payload
            }
            else -> throw HostError(400, "Unsupported host resource: ${resource ?: "nil"}")
        }
    }
    "storage.get" -> {
        val key = params["key"] ?: JsonNull
        "storage.get" to buildJsonObject { put("key", key) }
    }
    "storage.set" -> {
        val key = params["key"] ?: JsonNull
        val value = params["value"] ?: JsonNull
        "storage.set" to buildJsonObject { put("key", key); put("value", value) }
    }
    "storage.remove" -> {
        val key = params["key"] ?: JsonNull
        "storage.remove" to buildJsonObject { put("key", key) }
    }
    "storage.list" -> "storage.list" to JsonObject(emptyMap())
    else -> throw HostError(400, "Unsupported bridge method: $method")
}

internal fun unwrapBridgeResponse(element: JsonElement, method: String): JsonElement {
    val obj = element as? JsonObject ?: return element
    return when (method) {
        "host.getBots" -> obj["bots"] ?: JsonArray(emptyList())
        "host.getRoutines" -> obj["routines"] ?: JsonArray(emptyList())
        "host.get" -> obj["bots"] ?: obj["routines"] ?: obj
        "storage.get" -> {
            val found = obj["found"]?.jsonPrimitive?.booleanOrNull == true
            if (found) (obj["value"] ?: JsonNull) else JsonNull
        }
        "storage.list" -> obj["keys"] ?: JsonArray(emptyList())
        else -> obj
    }
}
