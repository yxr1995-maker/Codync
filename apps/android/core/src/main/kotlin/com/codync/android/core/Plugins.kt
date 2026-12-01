package com.codync.android.core

import java.net.URI
import java.net.URLEncoder
import java.nio.charset.StandardCharsets
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

@Serializable
data class PluginSlot(
    val slot: String,
    val title: String? = null,
    val icon: String? = null,
    val entry: String? = null,
)

@Serializable
data class PluginUiSummary(
    val entry: String? = null,
    val bundleHash: String? = null,
    val slots: List<String>? = null,
)

@Serializable
data class PluginSummary(
    val id: String,
    val name: String = "",
    val version: String? = null,
    val apiVersion: String? = null,
    val state: String = "unknown",
    val enabled: Boolean = true,
    val scopes: List<String> = emptyList(),
    val slots: List<PluginSlot> = emptyList(),
    val ui: PluginUiSummary? = null,
    val crashCount: Int = 0,
    val lastError: String? = null,
) {
    val displayName: String get() = name.ifEmpty { id }

    companion object {
        fun decodeLenient(obj: JsonObject): PluginSummary {
            val raw = WireJson.decodeFromJsonElement<PluginSummary>(obj)
            val resolvedName = obj.text("name") ?: raw.id
            val resolvedEnabled = obj["enabled"]?.jsonPrimitive?.booleanOrNull ?: (raw.state == "running")
            return raw.copy(name = resolvedName, enabled = resolvedEnabled)
        }
    }
}

@Serializable
data class PluginsSnapshotResponse(
    val type: String? = "plugins.snapshot",
    val rev: Long = 0L,
    val plugins: List<PluginSummary>? = null,
    val unchanged: Boolean? = null,
)

data class PluginsChangedEvent(
    val rev: Long,
    val plugins: List<PluginSummary>? = null,
    val pluginId: String? = null,
    val state: String? = null,
    val plugin: PluginSummary? = null,
    val uninstalled: Boolean = false,
)

@Serializable
data class PluginUiAsset(
    val contentType: String? = null,
    val cacheControl: String? = null,
    val encoding: String? = null,
    val body: String = "",
)

@Serializable
data class PluginBridgeToken(
    val pluginId: String? = null,
    val token: String,
    val scopes: List<String>? = null,
    val uiBundleHash: String? = null,
    val issuedAt: Long? = null,
    val expiresAt: Long,
)

data class PluginNavSlot(
    val key: String,
    val computerId: String,
    val pluginId: String,
    val bundleHash: String,
    val entry: String,
    val title: String,
    val icon: String,
)

sealed interface PluginSandboxResolution {
    data class Ready(val bundleHash: String, val entry: String) : PluginSandboxResolution
    data class Unavailable(val reason: String) : PluginSandboxResolution
}

data class ValidatedBridgeRequest(
    val id: String,
    val method: String,
    val params: JsonObject = JsonObject(emptyMap()),
)

object PluginBridgePolicy {
    const val API_VERSION = "codync/bridge/v1"
    const val MESSAGE_KIND = "codync-plugin-bridge"
    const val INTERFACE_NAME = "_codyncBridge"
    const val SANDBOX_HOST_SUFFIX = ".plugin.codync.invalid"

    val ALLOWED_METHODS: Set<String> = setOf(
        "host.getBots",
        "host.getRoutines",
        "host.get",
        "host.watch",
        "host.unwatch",
        "storage.get",
        "storage.set",
        "storage.remove",
        "storage.list",
        "ui.getTheme",
        "ui.openBot",
        "ui.openLink",
        "ui.notify",
    )

    val ALLOWED_WATCH_TOPICS: Set<String> = setOf("bots", "plugins", "theme", "routines")
    val ALLOWED_LINK_SCHEMES: Set<String> = setOf("http", "https", "mailto", "tel")

    private val PLUGIN_ID_REGEX = Regex("^[a-z0-9][a-z0-9._-]{1,62}$")

    fun isValidPluginId(id: String): Boolean = PLUGIN_ID_REGEX.matches(id)

    fun sandboxHost(pluginId: String): String = "${pluginId.lowercase()}$SANDBOX_HOST_SUFFIX"

    fun sandboxBaseUrl(pluginId: String): String = "https://${sandboxHost(pluginId)}/"

    fun sandboxFrameUrl(pluginId: String, bundleHash: String, entry: String): String {
        val cleanEntry = entry.trim('/')
        val encodedHash = encodePathSegment(bundleHash)
        val encodedEntry = cleanEntry.split('/')
            .filter { it.isNotEmpty() }
            .joinToString("/") { encodePathSegment(it) }
        return "https://${sandboxHost(pluginId)}/$encodedHash/$encodedEntry"
    }

    fun isOriginMatch(frameUrl: String?, pluginId: String): Boolean {
        if (frameUrl.isNullOrBlank() || !isValidPluginId(pluginId)) return false
        val uri = runCatching { URI(frameUrl) }.getOrNull() ?: return false
        if (!uri.scheme.equals("https", ignoreCase = true)) return false
        if (uri.rawUserInfo != null) return false
        val host = uri.host?.lowercase() ?: return false
        return host == sandboxHost(pluginId)
    }

    fun isSafeAssetPath(raw: String): Boolean {
        if (raw.isEmpty() || '\\' in raw || '?' in raw || '#' in raw || ':' in raw || "//" in raw) return false
        val trimmed = raw.trim('/')
        if (trimmed.isEmpty()) return false
        val parts = trimmed.split('/')
        return parts.all { it.isNotEmpty() && it != "." && it != ".." }
    }

    /**
     * Extracts a safe relative `/channel` asset path from a `shouldInterceptRequest` URL under
     * `https://<plugin-id>.plugin.codync.invalid/<bundleHash>/<path>`. Returns null for external URLs,
     * mismatched origins, mismatched bundle hashes, or unsafe paths.
     */
    fun resolveSandboxAssetRequest(requestUrl: String?, pluginId: String, expectedBundleHash: String): String? {
        if (!isOriginMatch(requestUrl, pluginId) || expectedBundleHash.isEmpty()) return null
        val uri = runCatching { URI(requestUrl) }.getOrNull() ?: return null
        val rawPath = uri.path?.trimStart('/') ?: return null
        val slash = rawPath.indexOf('/')
        if (slash <= 0) return null
        val reqHash = rawPath.substring(0, slash)
        if (reqHash != expectedBundleHash) return null
        val assetPath = rawPath.substring(slash + 1)
        return assetPath.takeIf(::isSafeAssetPath)
    }

    fun isAllowedExternalUrl(raw: String): Boolean {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return false
        val uri = runCatching { URI(trimmed) }.getOrNull() ?: return false
        val scheme = uri.scheme?.lowercase() ?: return false
        return scheme in ALLOWED_LINK_SCHEMES
    }

    fun sanitizeWatchTopic(raw: JsonElement?): String? {
        val topic = (raw as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull ?: return null
        return topic.takeIf { it in ALLOWED_WATCH_TOPICS }
    }

    fun extractMainNavSlots(computerId: String, plugins: List<PluginSummary>): List<PluginNavSlot> {
        val out = mutableListOf<PluginNavSlot>()
        for (plugin in plugins) {
            val bundleHash = plugin.ui?.bundleHash?.takeIf { it.isNotEmpty() } ?: continue
            if (plugin.state != "running" || !isValidPluginId(plugin.id)) continue
            val explicit = plugin.slots.filter { it.slot == "main-nav" }
            if (explicit.isNotEmpty()) {
                for (slot in explicit) {
                    val entry = slot.entry?.takeIf { it.isNotEmpty() }
                        ?: plugin.ui.entry?.takeIf { it.isNotEmpty() }
                        ?: "index.html"
                    val title = slot.title?.takeIf { it.isNotEmpty() } ?: plugin.displayName
                    out += PluginNavSlot(
                        key = "plugin:$computerId:${plugin.id}",
                        computerId = computerId,
                        pluginId = plugin.id,
                        bundleHash = bundleHash,
                        entry = entry,
                        title = title,
                        icon = systemImage(slot.icon),
                    )
                }
            } else if (plugin.ui.slots?.contains("main-nav") == true) {
                out += PluginNavSlot(
                    key = "plugin:$computerId:${plugin.id}",
                    computerId = computerId,
                    pluginId = plugin.id,
                    bundleHash = bundleHash,
                    entry = plugin.ui.entry?.takeIf { it.isNotEmpty() } ?: "index.html",
                    title = plugin.displayName,
                    icon = systemImage(null),
                )
            }
        }
        return out
    }

    fun systemImage(icon: String?): String = when (icon?.lowercase()) {
        "flowchart", "org-chart", "topology", "diagram" -> "point.3.connected.trianglepath.dotted"
        null, "", "puzzlepiece", "puzzle" -> "square.grid.2x2"
        else -> if ('.' in icon) icon else "square.grid.2x2"
    }

    fun resolveSandboxState(
        online: Boolean,
        plugin: PluginSummary?,
        expectedEntry: String? = null,
    ): PluginSandboxResolution {
        if (!online) {
            return PluginSandboxResolution.Unavailable("Host is offline. Plugin views will resume when reconnected.")
        }
        if (plugin == null) {
            return PluginSandboxResolution.Unavailable("This plugin is no longer installed on the host.")
        }
        if (plugin.state != "running") {
            val reason = when (plugin.state) {
                "disabled" -> "This plugin is currently disabled."
                "degraded" -> if (!plugin.lastError.isNullOrEmpty()) {
                    "This plugin stopped due to repeated errors: ${plugin.lastError}"
                } else {
                    "This plugin is degraded and was stopped."
                }
                else -> "Plugin is ${plugin.state}."
            }
            return PluginSandboxResolution.Unavailable(reason)
        }
        val bundleHash = plugin.ui?.bundleHash?.takeIf { it.isNotEmpty() }
            ?: return PluginSandboxResolution.Unavailable("This plugin does not expose a static UI bundle.")
        val navEntry = plugin.slots.firstOrNull { it.slot == "main-nav" }?.entry
        val entry = expectedEntry?.takeIf { it.isNotEmpty() }
            ?: navEntry?.takeIf { it.isNotEmpty() }
            ?: plugin.ui.entry?.takeIf { it.isNotEmpty() }
            ?: "index.html"
        return PluginSandboxResolution.Ready(bundleHash = bundleHash, entry = entry)
    }

    fun hasBundleUpdate(mountedHash: String?, latestHash: String?): Boolean =
        !mountedHash.isNullOrEmpty() && !latestHash.isNullOrEmpty() && mountedHash != latestHash

    fun validateBridgeMessage(
        rawJson: String,
        frameUrl: String?,
        expectedPluginId: String,
    ): ValidatedBridgeRequest? {
        if (!isOriginMatch(frameUrl, expectedPluginId)) return null
        val obj = runCatching { WireJson.parseToJsonElement(rawJson) as? JsonObject }.getOrNull() ?: return null
        if (obj.text("kind") != MESSAGE_KIND) return null
        if (obj.text("apiVersion") != API_VERSION) return null
        val id = obj.text("id")?.takeIf { it.isNotEmpty() && it.length <= 128 } ?: return null
        val method = obj.text("method")?.takeIf { it in ALLOWED_METHODS } ?: return null
        val params = when (val rawParams = obj["params"]) {
            null -> JsonObject(emptyMap())
            is JsonObject -> rawParams
            is JsonNull -> return null
            else -> return null
        }
        return ValidatedBridgeRequest(id = id, method = method, params = params)
    }

    /**
     * Generates the locked-down JS SDK (`window.codync`, `apiVersion: "codync/bridge/v1"`)
     * executed inside the plugin Android WebView sandbox. Bridge Tokens are never passed to JS.
     */
    fun generateBridgeSdkJs(pluginId: String, uiHash: String): String {
        val idLit = jsonStringLiteral(pluginId)
        val hashLit = jsonStringLiteral(uiHash)
        val verLit = jsonStringLiteral(API_VERSION)
        val kindLit = jsonStringLiteral(MESSAGE_KIND)
        val ifaceLit = jsonStringLiteral(INTERFACE_NAME)
        return """
        (function () {
          'use strict';
          var API_VERSION = $verLit;
          var KIND = $kindLit;
          var PLUGIN_ID = $idLit;
          var UI_HASH = $hashLit;
          var IFACE = $ifaceLit;
          if (window.codync && window.codync.apiVersion === API_VERSION) return;

          var pending = new Map();
          var watchers = new Map();
          var seq = 0;

          function deliverFromHost(data) {
            if (!data || typeof data !== 'object') return;
            if (data.kind !== KIND || data.apiVersion !== API_VERSION) return;
            if (typeof data.event === 'string') {
              var set = watchers.get(data.event);
              if (set) {
                set.forEach(function (fn) {
                  try { fn(data.payload); } catch (e) { console.error('[codync bridge] watcher error', e); }
                });
              }
              return;
            }
            if (typeof data.id === 'string' && pending.has(data.id)) {
              var entry = pending.get(data.id);
              pending.delete(data.id);
              if (data.ok) entry.resolve(data.result);
              else {
                var msg = (data.error && data.error.message) || 'Bridge call failed';
                var err = new Error(msg);
                if (data.error && typeof data.error.status === 'number') err.status = data.error.status;
                entry.reject(err);
              }
            }
          }

          Object.defineProperty(window, '__codyncBridgeDeliver', {
            value: deliverFromHost,
            writable: false,
            configurable: false,
            enumerable: false
          });

          function call(method, params) {
            return new Promise(function (resolve, reject) {
              var handler = window[IFACE];
              if (!handler || typeof handler.postMessage !== 'function') {
                reject(new Error('Codync bridge handler unavailable'));
                return;
              }
              var id = 'req_' + (++seq) + '_' + Math.random().toString(36).slice(2, 8);
              var timer = setTimeout(function () {
                if (pending.has(id)) {
                  pending.delete(id);
                  reject(new Error('Bridge request timed out: ' + method));
                }
              }, 20000);
              pending.set(id, {
                resolve: function (v) { clearTimeout(timer); resolve(v); },
                reject: function (e) { clearTimeout(timer); reject(e); }
              });
              try {
                handler.postMessage(JSON.stringify({
                  kind: KIND,
                  apiVersion: API_VERSION,
                  id: id,
                  method: method,
                  params: params || {}
                }));
              } catch (err) {
                clearTimeout(timer);
                pending.delete(id);
                reject(err);
              }
            });
          }

          var codyncApi = Object.freeze({
            apiVersion: API_VERSION,
            pluginId: PLUGIN_ID,
            uiHash: UI_HASH,
            host: Object.freeze({
              getBots: function () { return call('host.getBots', {}); },
              getRoutines: function (botId) { return call('host.getRoutines', botId ? { botId: botId } : {}); },
              get: function (resource, params) { return call('host.get', Object.assign({ resource: resource }, params || {})); },
              watch: function (topic, callback) {
                if (typeof callback !== 'function') throw new TypeError('watch callback must be a function');
                var set = watchers.get(topic);
                var first = !set;
                if (!set) {
                  set = new Set();
                  watchers.set(topic, set);
                }
                set.add(callback);
                if (first) void call('host.watch', { topic: topic }).catch(function () {});
                return function () {
                  var cur = watchers.get(topic);
                  if (!cur) return;
                  cur.delete(callback);
                  if (cur.size === 0) {
                    watchers.delete(topic);
                    void call('host.unwatch', { topic: topic }).catch(function () {});
                  }
                };
              }
            }),
            storage: Object.freeze({
              get: function (key) { return call('storage.get', { key: key }); },
              set: function (key, value) { return call('storage.set', { key: key, value: value }); },
              remove: function (key) { return call('storage.remove', { key: key }); },
              list: function () { return call('storage.list', {}); }
            }),
            ui: Object.freeze({
              getTheme: function () { return call('ui.getTheme', {}); },
              openBot: function (botId) { return call('ui.openBot', { botId: botId }); },
              openLink: function (url) { return call('ui.openLink', { url: url }); },
              notify: function (messageOrOpts) {
                var params = typeof messageOrOpts === 'string' ? { message: messageOrOpts } : (messageOrOpts || {});
                return call('ui.notify', params);
              }
            })
          });

          Object.defineProperty(window, 'codync', {
            value: codyncApi,
            writable: false,
            configurable: false,
            enumerable: true
          });
        })();
        """.trimIndent()
    }

    private fun jsonStringLiteral(value: String): String =
        WireJson.encodeToString(JsonPrimitive(value))

    private fun encodePathSegment(segment: String): String =
        URLEncoder.encode(segment, StandardCharsets.UTF_8.name()).replace("+", "%20")
}

object PluginClient {
    suspend fun pluginsSnapshot(channel: EncryptedChannel, sinceRev: Long? = null): PluginsSnapshotResponse {
        val params = buildJsonObject {
            if (sinceRev != null && sinceRev > 0) put("sinceRev", sinceRev)
        }
        val response = channel.call("pluginsSnapshot", params, 15_000).jsonObject
        val rev = response["rev"]?.jsonPrimitive?.longOrNull ?: 0L
        val unchanged = response["unchanged"]?.jsonPrimitive?.booleanOrNull
        val plugins = (response["plugins"] as? JsonArray)?.mapNotNull { item ->
            runCatching { PluginSummary.decodeLenient(item.jsonObject) }.getOrNull()
        }
        return PluginsSnapshotResponse(
            type = response.text("type") ?: "plugins.snapshot",
            rev = rev,
            plugins = plugins,
            unchanged = unchanged,
        )
    }

    suspend fun pluginUiAsset(channel: EncryptedChannel, id: String, hash: String, path: String): PluginUiAsset {
        require(PluginBridgePolicy.isValidPluginId(id)) { "Invalid plugin id" }
        require(PluginBridgePolicy.isSafeAssetPath(path)) { "Invalid plugin asset path" }
        val response = channel.call(
            "pluginUiAsset",
            buildJsonObject {
                put("id", id)
                put("hash", hash)
                put("path", path)
            },
            30_000,
        )
        return WireJson.decodeFromJsonElement(response)
    }

    suspend fun pluginBridgeToken(channel: EncryptedChannel, id: String): PluginBridgeToken {
        require(PluginBridgePolicy.isValidPluginId(id)) { "Invalid plugin id" }
        val response = channel.call(
            "pluginBridgeToken",
            buildJsonObject { put("id", id) },
            15_000,
        )
        return WireJson.decodeFromJsonElement(response)
    }

    suspend fun pluginBridgeCall(
        channel: EncryptedChannel,
        bridgeToken: String,
        method: String,
        params: JsonObject,
    ): JsonElement = channel.call(
        "pluginBridgeCall",
        buildJsonObject {
            put("bridgeToken", bridgeToken)
            put("method", method)
            put("params", params)
        },
        20_000,
    )
}
