package com.codync.android.core

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PluginBridgeTest {
    @Test fun `validates plugin ids and sandbox origins strictly`() {
        assertTrue(PluginBridgePolicy.isValidPluginId("org-chart"))
        assertTrue(PluginBridgePolicy.isValidPluginId("team.metrics_v2"))
        assertFalse(PluginBridgePolicy.isValidPluginId("A"))
        assertFalse(PluginBridgePolicy.isValidPluginId("../escape"))
        assertFalse(PluginBridgePolicy.isValidPluginId("bad/id"))

        val originUrl = "https://org-chart.plugin.codync.invalid/hash123/index.html"
        assertTrue(PluginBridgePolicy.isOriginMatch(originUrl, "org-chart"))
        assertFalse(PluginBridgePolicy.isOriginMatch(originUrl, "other-plugin"))
        assertFalse(PluginBridgePolicy.isOriginMatch("http://org-chart.plugin.codync.invalid/hash123/index.html", "org-chart"))
        assertFalse(PluginBridgePolicy.isOriginMatch("https://evil.example.com/hash123/index.html", "org-chart"))
        assertFalse(PluginBridgePolicy.isOriginMatch("https://user@org-chart.plugin.codync.invalid/hash123/index.html", "org-chart"))
    }

    @Test fun `validates safe asset paths and sandbox request interception`() {
        assertTrue(PluginBridgePolicy.isSafeAssetPath("index.html"))
        assertTrue(PluginBridgePolicy.isSafeAssetPath("assets/app.js"))
        assertFalse(PluginBridgePolicy.isSafeAssetPath("../secret.txt"))
        assertFalse(PluginBridgePolicy.isSafeAssetPath("assets/../../secret"))
        assertFalse(PluginBridgePolicy.isSafeAssetPath("index.html?x=1"))
        assertFalse(PluginBridgePolicy.isSafeAssetPath("a\\b.js"))

        assertEquals(
            "assets/app.js",
            PluginBridgePolicy.resolveSandboxAssetRequest(
                "https://org-chart.plugin.codync.invalid/abc123/assets/app.js",
                pluginId = "org-chart",
                expectedBundleHash = "abc123",
            ),
        )
        assertNull(
            PluginBridgePolicy.resolveSandboxAssetRequest(
                "https://org-chart.plugin.codync.invalid/wronghash/assets/app.js",
                pluginId = "org-chart",
                expectedBundleHash = "abc123",
            ),
        )
        assertNull(
            PluginBridgePolicy.resolveSandboxAssetRequest(
                "https://cdn.example.com/app.js",
                pluginId = "org-chart",
                expectedBundleHash = "abc123",
            ),
        )
    }

    @Test fun `validates codync bridge v1 messages and rejects spoofing or disallowed methods`() {
        val frameUrl = "https://org-chart.plugin.codync.invalid/h1/index.html"
        val validMsg = buildJsonObject {
            put("kind", PluginBridgePolicy.MESSAGE_KIND)
            put("apiVersion", PluginBridgePolicy.API_VERSION)
            put("id", "req_1")
            put("method", "storage.set")
            put("params", buildJsonObject { put("key", "layout"); put("value", 42) })
        }.toString()

        val validated = PluginBridgePolicy.validateBridgeMessage(validMsg, frameUrl, "org-chart")
        assertNotNull(validated)
        assertEquals("req_1", validated?.id)
        assertEquals("storage.set", validated?.method)

        assertNull(PluginBridgePolicy.validateBridgeMessage(validMsg, "https://other.plugin.codync.invalid/h1/index.html", "org-chart"))

        val wrongVersion = buildJsonObject {
            put("kind", PluginBridgePolicy.MESSAGE_KIND)
            put("apiVersion", "codync/bridge/v99")
            put("id", "req_2")
            put("method", "host.getBots")
        }.toString()
        assertNull(PluginBridgePolicy.validateBridgeMessage(wrongVersion, frameUrl, "org-chart"))

        val disallowedMethod = buildJsonObject {
            put("kind", PluginBridgePolicy.MESSAGE_KIND)
            put("apiVersion", PluginBridgePolicy.API_VERSION)
            put("id", "req_3")
            put("method", "system.exec")
        }.toString()
        assertNull(PluginBridgePolicy.validateBridgeMessage(disallowedMethod, frameUrl, "org-chart"))

        val nullParams = """{"kind":"${PluginBridgePolicy.MESSAGE_KIND}","apiVersion":"${PluginBridgePolicy.API_VERSION}","id":"req_4","method":"host.getBots","params":null}"""
        assertNull(PluginBridgePolicy.validateBridgeMessage(nullParams, frameUrl, "org-chart"))
    }

    @Test fun `enforces external link schemes and watch topic allowlist`() {
        assertTrue(PluginBridgePolicy.isAllowedExternalUrl("https://codync.com"))
        assertTrue(PluginBridgePolicy.isAllowedExternalUrl("mailto:team@example.com"))
        assertTrue(PluginBridgePolicy.isAllowedExternalUrl("tel:+15551234567"))
        assertFalse(PluginBridgePolicy.isAllowedExternalUrl("javascript:alert(1)"))
        assertFalse(PluginBridgePolicy.isAllowedExternalUrl("file:///etc/passwd"))
        assertFalse(PluginBridgePolicy.isAllowedExternalUrl("content://com.android.contacts"))

        assertEquals("bots", PluginBridgePolicy.sanitizeWatchTopic(JsonPrimitive("bots")))
        assertEquals("theme", PluginBridgePolicy.sanitizeWatchTopic(JsonPrimitive("theme")))
        assertNull(PluginBridgePolicy.sanitizeWatchTopic(JsonPrimitive("secrets")))
    }

    @Test fun `extracts main nav slots and resolves fallback state across plugin lifecycle`() {
        val running = PluginSummary(
            id = "org-chart",
            name = "Org Chart",
            state = "running",
            enabled = true,
            slots = listOf(PluginSlot(slot = "main-nav", title = "Org Chart", icon = "flowchart", entry = "index.html")),
            ui = PluginUiSummary(entry = "index.html", bundleHash = "hashA", slots = listOf("main-nav")),
        )
        val disabled = running.copy(id = "disabled-ui", state = "disabled", enabled = false)
        val slots = PluginBridgePolicy.extractMainNavSlots("comp-1", listOf(running, disabled))
        assertEquals(1, slots.size)
        assertEquals("org-chart", slots[0].pluginId)
        assertEquals("point.3.connected.trianglepath.dotted", slots[0].icon)

        assertEquals(
            PluginSandboxResolution.Ready("hashA", "index.html"),
            PluginBridgePolicy.resolveSandboxState(online = true, plugin = running),
        )
        assertEquals(
            PluginSandboxResolution.Unavailable("This plugin is currently disabled."),
            PluginBridgePolicy.resolveSandboxState(online = true, plugin = disabled),
        )
        assertEquals(
            PluginSandboxResolution.Unavailable("Host is offline. Plugin views will resume when reconnected."),
            PluginBridgePolicy.resolveSandboxState(online = false, plugin = running),
        )
        assertTrue(PluginBridgePolicy.hasBundleUpdate("hashA", "hashB"))
        assertFalse(PluginBridgePolicy.hasBundleUpdate("hashA", "hashA"))
    }

    @Test fun `decodes plugin hello and stream events without breaking older hosts`() {
        val hello = MirrorEvent.decode(buildJsonObject {
            put("type", "hello")
            put("hostId", "host-1")
            put("rev", 10)
            put("pluginsRev", 7)
        }) as MirrorEvent.Hello
        assertEquals(7L, hello.pluginsRev)

        val snapshot = MirrorEvent.decode(buildJsonObject {
            put("type", "plugins.snapshot")
            put("rev", 8)
            put("plugins", buildJsonArray {
                add(buildJsonObject {
                    put("id", "org-chart")
                    put("name", "Org Chart")
                    put("state", "running")
                })
            })
        }) as MirrorEvent.PluginsSnapshot
        assertEquals(8L, snapshot.rev)
        assertEquals(1, snapshot.plugins.size)
        assertTrue(snapshot.plugins[0].enabled)

        val changed = MirrorEvent.decode(buildJsonObject {
            put("type", "plugin.uninstalled")
            put("pluginsRev", 9)
            put("pluginId", "org-chart")
        }) as MirrorEvent.PluginsChanged
        assertEquals(9L, changed.event.rev)
        assertTrue(changed.event.uninstalled)
        assertEquals("org-chart", changed.event.pluginId)

        val malformed = MirrorEvent.decode(buildJsonObject {
            put("type", "plugins.snapshot")
            put("rev", 1)
            put("plugins", "not-an-array")
        })
        assertEquals(MirrorEvent.Ignored, malformed)
    }

    @Test fun `generated bridge sdk does not expose native secrets`() {
        val sdk = PluginBridgePolicy.generateBridgeSdkJs("org-chart", "hash123")
        assertTrue(sdk.contains("codync/bridge/v1"))
        assertTrue(sdk.contains("_codyncBridge"))
        assertFalse(sdk.contains("bridgeToken"))
    }
}
