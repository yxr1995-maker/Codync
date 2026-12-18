package com.codync.android

import android.content.Context
import com.codync.android.core.PluginBridgePolicy
import com.codync.android.core.PluginUiAsset
import java.io.File
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.util.Base64
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

internal class CachedPluginAsset(
    val mimeType: String,
    val bytes: ByteArray,
)

/**
 * Persistent hash-keyed static UI bundle cache for Android plugin WebViews.
 * Assets are fetched solely via `/channel` (`pluginUiAsset`) and cached under
 * `cacheDir/CodyncPlugins/<computerHash>/<pluginHash>/<bundleHash>/<pathHash>`
 * so reopening or flaky networks never blank-screen a plugin tab.
 */
internal class PluginAssetCache(context: Context) {
    private val rootDir = File(context.cacheDir, "CodyncPlugins")
    private val memory = object : LinkedHashMap<String, CachedPluginAsset>(64, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, CachedPluginAsset>?): Boolean = size > 128
    }

    suspend fun getOrFetch(
        computerId: String,
        pluginId: String,
        bundleHash: String,
        assetPath: String,
        fetch: suspend (String) -> PluginUiAsset,
    ): CachedPluginAsset {
        require(PluginBridgePolicy.isValidPluginId(pluginId)) { "Invalid plugin id" }
        require(PluginBridgePolicy.isSafeAssetPath(assetPath)) { "Unsafe asset path" }
        val normalizedPath = assetPath.trim('/')
        val memKey = "$computerId::$pluginId::$bundleHash::$normalizedPath"

        synchronized(memory) {
            memory[memKey]?.let { return it }
        }

        val (bodyFile, metaFile) = diskFiles(computerId, pluginId, bundleHash, normalizedPath)
        val fromDisk = withContext(Dispatchers.IO) {
            if (bodyFile.isFile) {
                val bytes = runCatching { bodyFile.readBytes() }.getOrNull()
                if (bytes != null) {
                    val mime = runCatching { metaFile.takeIf { it.isFile }?.readText(StandardCharsets.UTF_8)?.trim() }
                        .getOrNull()?.takeIf { it.isNotEmpty() } ?: inferMimeType(normalizedPath, null)
                    CachedPluginAsset(mimeType = mime, bytes = bytes)
                } else null
            } else null
        }
        if (fromDisk != null) {
            synchronized(memory) { memory[memKey] = fromDisk }
            return fromDisk
        }

        val asset = fetch(normalizedPath)
        val rawBytes = if (asset.encoding.equals("base64", ignoreCase = true)) {
            Base64.getDecoder().decode(asset.body)
        } else {
            asset.body.toByteArray(StandardCharsets.UTF_8)
        }
        val mime = inferMimeType(normalizedPath, asset.contentType)
        val cached = CachedPluginAsset(mimeType = mime, bytes = rawBytes)

        withContext(Dispatchers.IO) {
            runCatching {
                bodyFile.parentFile?.mkdirs()
                bodyFile.writeBytes(rawBytes)
                metaFile.writeText(mime, StandardCharsets.UTF_8)
            }
        }
        synchronized(memory) { memory[memKey] = cached }
        return cached
    }

    private fun diskFiles(computerId: String, pluginId: String, bundleHash: String, normalizedPath: String): Pair<File, File> {
        val dir = File(
            File(File(File(rootDir, sha256Hex(computerId)), sha256Hex(pluginId)), sha256Hex(bundleHash)),
            sha256Hex(normalizedPath),
        )
        return File(dir, "body.bin") to File(dir, "mime.txt")
    }

    companion object {
        private const val SANDBOX_CSP =
            "default-src 'none'; " +
                "script-src 'self' 'unsafe-inline'; " +
                "style-src 'self' 'unsafe-inline'; " +
                "img-src 'self' data: blob:; " +
                "font-src 'self' data:; " +
                "connect-src 'none'; " +
                "frame-src 'none'; " +
                "object-src 'none'; " +
                "base-uri 'none'; " +
                "form-action 'none';"

        fun injectSandboxHeaders(html: String, pluginId: String, bundleHash: String): String {
            val cspTag = "<meta http-equiv=\"Content-Security-Policy\" content=\"$SANDBOX_CSP\">"
            val sdkSource = PluginBridgePolicy.generateBridgeSdkJs(pluginId, bundleHash)
                .replace("</script", "<\\/script", ignoreCase = true)
            val bridgeTag = "<script>\n$sdkSource\n</script>"
            val injection = "$cspTag\n$bridgeTag"

            val headRegex = Regex("<head(?:\\s[^>]*)?>", RegexOption.IGNORE_CASE)
            val headMatch = headRegex.find(html)
            if (headMatch != null) {
                val idx = headMatch.range.last + 1
                return html.substring(0, idx) + "\n" + injection + html.substring(idx)
            }
            val htmlRegex = Regex("<html(?:\\s[^>]*)?>", RegexOption.IGNORE_CASE)
            val htmlMatch = htmlRegex.find(html)
            if (htmlMatch != null) {
                val idx = htmlMatch.range.last + 1
                return html.substring(0, idx) + "\n<head>$injection</head>" + html.substring(idx)
            }
            return "<!doctype html><html><head>$injection</head><body>$html</body></html>"
        }

        internal fun inferMimeType(path: String, explicit: String?): String {
            val clean = explicit?.substringBefore(';')?.trim()?.lowercase()
            if (!clean.isNullOrEmpty() && clean != "application/octet-stream") return clean
            return when (path.substringAfterLast('.', "").lowercase()) {
                "html", "htm" -> "text/html"
                "js", "mjs" -> "application/javascript"
                "css" -> "text/css"
                "json", "map" -> "application/json"
                "svg" -> "image/svg+xml"
                "png" -> "image/png"
                "jpg", "jpeg" -> "image/jpeg"
                "gif" -> "image/gif"
                "webp" -> "image/webp"
                "woff2" -> "font/woff2"
                "woff" -> "font/woff"
                "ttf" -> "font/ttf"
                "txt" -> "text/plain"
                else -> "application/octet-stream"
            }
        }

        private fun sha256Hex(input: String): String {
            val digest = MessageDigest.getInstance("SHA-256").digest(input.toByteArray(StandardCharsets.UTF_8))
            return digest.joinToString("") { "%02x".format(it) }
        }
    }
}
