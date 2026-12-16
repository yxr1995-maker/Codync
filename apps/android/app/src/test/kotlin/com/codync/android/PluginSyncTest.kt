package com.codync.android

import com.codync.android.core.HostError
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class PluginSyncTest {
    @Test fun `injects CSP meta and bridge sdk inline into plugin entry HTML`() {
        val html = "<html><head><title>Org</title></head><body><div id=\"app\"></div></body></html>"
        val hardened = PluginAssetCache.injectSandboxHeaders(html, "org-chart", "hash123")
        assertTrue(hardened.contains("Content-Security-Policy"))
        assertTrue(hardened.contains("connect-src 'none'"))
        assertTrue(hardened.contains("window, 'codync'"))
        assertTrue(hardened.contains("hash123"))
        assertTrue(hardened.indexOf("<script>") < hardened.indexOf("<title>Org</title>"))
    }

    @Test fun `infers mime types safely from static asset extensions`() {
        assertEquals("text/html", PluginAssetCache.inferMimeType("index.html", null))
        assertEquals("application/javascript", PluginAssetCache.inferMimeType("assets/app.mjs", "application/octet-stream"))
        assertEquals("text/css", PluginAssetCache.inferMimeType("assets/main.css", null))
        assertEquals("image/svg+xml", PluginAssetCache.inferMimeType("logo.svg", null))
    }

    @Test fun `maps bridge rpc methods to host calls and unwraps envelopes`() {
        val (botsMethod, _) = mapBridgeMethodToHost("host.getBots", JsonObject(emptyMap()))
        assertEquals("bots.list", botsMethod)
        val unwrappedBots = unwrapBridgeResponse(
            buildJsonObject {
                put("bots", buildJsonArray { add(buildJsonObject { put("id", "b1") }) })
            },
            "host.getBots",
        )
        assertTrue(unwrappedBots is JsonArray)
        assertEquals(1, unwrappedBots.jsonArraySize())

        val (storageMethod, storageParams) = mapBridgeMethodToHost(
            "storage.set",
            buildJsonObject { put("key", "viewport"); put("value", JsonPrimitive(1.5)) },
        )
        assertEquals("storage.set", storageMethod)
        assertEquals(JsonPrimitive("viewport"), storageParams["key"])

        val missingKey = unwrapBridgeResponse(buildJsonObject { put("found", false) }, "storage.get")
        assertEquals(JsonNull, missingKey)
    }

    @Test(expected = HostError::class)
    fun `rejects unsupported host get resource`() {
        mapBridgeMethodToHost("host.get", buildJsonObject { put("resource", "secrets") })
    }

    @Test fun `app tab saver preserves plugin tabs cleanly`() {
        val saver = AppTab.saver()
        val pluginTab = AppTab.Plugin("comp-abc", "org-chart")
        val saved = with(saver) {
            androidx.compose.runtime.saveable.SaverScope { true }.save(pluginTab)
        }
        assertEquals("plugin:comp-abc:org-chart", saved)
        assertEquals(pluginTab, saver.restore(saved!!))
        assertEquals(AppTab.Bots, saver.restore("plugin:broken"))
    }

    private fun kotlinx.serialization.json.JsonElement.jsonArraySize(): Int = (this as JsonArray).size
}
