import CodyncKit
import CryptoKit
import Foundation

public struct CachedPluginAsset: Sendable, Equatable {
    public var data: Data
    public var contentType: String
    public var cacheControl: String

    public init(data: Data, contentType: String, cacheControl: String) {
        self.data = data
        self.contentType = contentType
        self.cacheControl = cacheControl
    }
}

/// Memory LRU + disk cache under `Caches/CodyncPlugins` for static plugin UI bundles fetched over `/channel`.
/// Keyed strictly by `computerId + pluginId + bundleHash + path`.
public actor PluginAssetCache {
    public static let sandboxCSP =
        "default-src 'none'; script-src 'unsafe-inline' 'self'; style-src 'unsafe-inline' 'self'; " +
        "img-src 'self' data: blob:; font-src 'self' data:; object-src 'none'; " +
        "connect-src 'none'; base-uri 'none'; form-action 'none'"

    private struct CacheRecord: Codable {
        var contentType: String
        var cacheControl: String
    }

    private let maxMemoryEntries = 128
    private var memory: [String: CachedPluginAsset] = [:]
    private var lruOrder: [String] = []
    private let rootDirectory: URL

    public init(directory: URL? = nil) {
        if let directory {
            self.rootDirectory = directory
        } else {
            let base = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
                ?? FileManager.default.temporaryDirectory
            self.rootDirectory = base.appendingPathComponent("CodyncPlugins", isDirectory: true)
        }
    }

    public func fetchOrLoad(
        computerId: String,
        pluginId: String,
        bundleHash: String,
        path: String,
        fetcher: @Sendable () async throws -> PluginUiAsset
    ) async throws -> CachedPluginAsset {
        guard PluginBridgePolicy.isValidPluginId(pluginId),
              !bundleHash.isEmpty,
              PluginBridgePolicy.isSafeAssetPath(path)
        else {
            throw HostError.http(400, "Invalid plugin asset key.")
        }

        let key = "\(computerId)::\(pluginId)::\(bundleHash)::\(path)"
        if let hit = memory[key] {
            touchLRU(key)
            return hit
        }
        if let diskHit = loadFromDisk(computerId: computerId, pluginId: pluginId, bundleHash: bundleHash, path: path) {
            storeInMemory(key, asset: diskHit)
            return diskHit
        }

        let remote = try await fetcher()
        guard let decoded = Data(base64Encoded: remote.body) else {
            throw HostError.http(502, "Host returned invalid base64 for plugin asset \(path).")
        }
        let asset = CachedPluginAsset(
            data: decoded,
            contentType: remote.contentType ?? Self.guessMimeType(path),
            cacheControl: remote.cacheControl ?? "public, max-age=31536000, immutable"
        )
        storeInMemory(key, asset: asset)
        saveToDisk(computerId: computerId, pluginId: pluginId, bundleHash: bundleHash, path: path, asset: asset)
        return asset
    }

    /// Fetches the entry HTML and resolves any relative stylesheet `<link>` and `<script src>` assets via `/channel`,
    /// inlining them cleanly so `loadHTMLString` runs offline under `https://<plugin-id>.plugin.codync.invalid/`.
    public func assembledBundleHTML(
        computerId: String,
        pluginId: String,
        bundleHash: String,
        entry: String,
        fetcher: @escaping @Sendable (String) async throws -> PluginUiAsset
    ) async throws -> String {
        let entryPath = PluginBridgePolicy.isSafeAssetPath(entry) ? entry.trimmingCharacters(in: CharacterSet(charactersIn: "/")) : "index.html"
        let entryAsset = try await fetchOrLoad(
            computerId: computerId,
            pluginId: pluginId,
            bundleHash: bundleHash,
            path: entryPath
        ) {
            try await fetcher(entryPath)
        }
        guard let rawHtml = String(data: entryAsset.data, encoding: .utf8) else {
            throw HostError.http(502, "Plugin entry is not valid UTF-8 HTML.")
        }

        var cssCache: [String: String] = [:]
        var jsCache: [String: String] = [:]

        // Resolve relative `<link rel="stylesheet" href="...">`
        var html = try await Self.replaceMatches(
            in: rawHtml,
            pattern: #"<link\b([^>]*)/?>"#
        ) { whole, attrs in
            guard Self.isStylesheetLink(attrs),
                  let href = Self.extractAttribute("href", from: attrs),
                  let resolvedPath = PluginBridgePolicy.normalizeRelativeAssetPath(href, relativeTo: entryPath)
            else {
                return whole
            }
            if let existing = cssCache[resolvedPath] {
                return "<style>\n\(existing)\n</style>"
            }
            let asset = try await self.fetchOrLoad(
                computerId: computerId,
                pluginId: pluginId,
                bundleHash: bundleHash,
                path: resolvedPath
            ) {
                try await fetcher(resolvedPath)
            }
            let css = (String(data: asset.data, encoding: .utf8) ?? "")
                .replacingOccurrences(of: "</style", with: "<\\/style", options: .caseInsensitive)
            cssCache[resolvedPath] = css
            return "<style>\n\(css)\n</style>"
        }

        // Resolve relative `<script src="..."></script>`
        html = try await Self.replaceMatches(
            in: html,
            pattern: #"<script\b([^>]*)>\s*</script>"#
        ) { whole, attrs in
            guard let src = Self.extractAttribute("src", from: attrs),
                  let resolvedPath = PluginBridgePolicy.normalizeRelativeAssetPath(src, relativeTo: entryPath)
            else {
                return whole
            }
            if let existing = jsCache[resolvedPath] {
                return "<script>\n\(existing)\n</script>"
            }
            let asset = try await self.fetchOrLoad(
                computerId: computerId,
                pluginId: pluginId,
                bundleHash: bundleHash,
                path: resolvedPath
            ) {
                try await fetcher(resolvedPath)
            }
            let js = (String(data: asset.data, encoding: .utf8) ?? "")
                .replacingOccurrences(of: "</script", with: "<\\/script", options: .caseInsensitive)
            jsCache[resolvedPath] = js
            return "<script>\n\(js)\n</script>"
        }

        return Self.injectSandboxMeta(into: html)
    }

    public func clear(computerId: String? = nil) {
        if let computerId {
            let prefix = "\(computerId)::"
            memory = memory.filter { !$0.key.hasPrefix(prefix) }
            lruOrder.removeAll { $0.hasPrefix(prefix) }
            let dir = computerDirectory(computerId)
            try? FileManager.default.removeItem(at: dir)
        } else {
            memory.removeAll()
            lruOrder.removeAll()
            try? FileManager.default.removeItem(at: rootDirectory)
        }
    }

    // MARK: - Memory & Disk internals

    private func touchLRU(_ key: String) {
        lruOrder.removeAll { $0 == key }
        lruOrder.append(key)
    }

    private func storeInMemory(_ key: String, asset: CachedPluginAsset) {
        memory[key] = asset
        touchLRU(key)
        while lruOrder.count > maxMemoryEntries {
            let oldest = lruOrder.removeFirst()
            memory.removeValue(forKey: oldest)
        }
    }

    private func computerDirectory(_ computerId: String) -> URL {
        rootDirectory.appendingPathComponent(Self.digestComponent(computerId), isDirectory: true)
    }

    private func assetFileURL(computerId: String, pluginId: String, bundleHash: String, path: String) -> URL {
        let base = computerDirectory(computerId)
            .appendingPathComponent(Self.digestComponent(pluginId), isDirectory: true)
            .appendingPathComponent(Self.digestComponent(bundleHash), isDirectory: true)
        return base.appendingPathComponent(Self.digestComponent(path), isDirectory: false)
    }

    private func loadFromDisk(computerId: String, pluginId: String, bundleHash: String, path: String) -> CachedPluginAsset? {
        let dataURL = assetFileURL(computerId: computerId, pluginId: pluginId, bundleHash: bundleHash, path: path)
        let metaURL = dataURL.appendingPathExtension("meta.json")
        guard let data = try? Data(contentsOf: dataURL) else { return nil }
        let meta = (try? Data(contentsOf: metaURL)).flatMap { try? JSONDecoder().decode(CacheRecord.self, from: $0) }
        return CachedPluginAsset(
            data: data,
            contentType: meta?.contentType ?? Self.guessMimeType(path),
            cacheControl: meta?.cacheControl ?? "public, max-age=31536000, immutable"
        )
    }

    private func saveToDisk(computerId: String, pluginId: String, bundleHash: String, path: String, asset: CachedPluginAsset) {
        let dataURL = assetFileURL(computerId: computerId, pluginId: pluginId, bundleHash: bundleHash, path: path)
        let metaURL = dataURL.appendingPathExtension("meta.json")
        let dir = dataURL.deletingLastPathComponent()
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try? asset.data.write(to: dataURL, options: .atomic)
        if let meta = try? JSONEncoder().encode(CacheRecord(contentType: asset.contentType, cacheControl: asset.cacheControl)) {
            try? meta.write(to: metaURL, options: .atomic)
        }
    }

    private static func digestComponent(_ raw: String) -> String {
        let hash = SHA256.hash(data: Data(raw.utf8))
        return hash.map { String(format: "%02x", $0) }.joined()
    }

    private static func guessMimeType(_ path: String) -> String {
        let ext = (path as NSString).pathExtension.lowercased()
        switch ext {
        case "html", "htm": return "text/html; charset=utf-8"
        case "css": return "text/css; charset=utf-8"
        case "js", "mjs": return "application/javascript; charset=utf-8"
        case "json": return "application/json; charset=utf-8"
        case "svg": return "image/svg+xml"
        case "png": return "image/png"
        default: return "application/octet-stream"
        }
    }

    // MARK: - HTML Rewriting Helpers

    /// Always injects Codync's sandbox CSP. Multiple CSP policies combine as an intersection of
    /// the most restrictive rules, so an existing plugin CSP (or a comment that merely mentions
    /// the header name) cannot skip `connect-src 'none'`.
    static func injectSandboxMeta(into html: String) -> String {
        let cspMeta = "<meta http-equiv=\"Content-Security-Policy\" content=\"\(sandboxCSP)\">"
        if let headRange = html.range(of: "<head[^>]*>", options: [.regularExpression, .caseInsensitive]) {
            var copy = html
            copy.insert(contentsOf: "\n  \(cspMeta)", at: headRange.upperBound)
            return copy
        }
        return "\(cspMeta)\n\(html)"
    }

    private static func isStylesheetLink(_ attrs: String) -> Bool {
        guard let rel = extractAttribute("rel", from: attrs) else { return false }
        return rel.lowercased().split(whereSeparator: \.isWhitespace).contains("stylesheet")
    }

    private static func extractAttribute(_ name: String, from attrs: String) -> String? {
        let pattern = "(?:^|\\s)\(NSRegularExpression.escapedPattern(for: name))\\s*=\\s*(?:\"([^\"]*)\"|'([^']*)'|([^\\s\"'=<>`]+))"
        guard let regex = try? NSRegularExpression(pattern: pattern, options: .caseInsensitive) else { return nil }
        let ns = attrs as NSString
        guard let match = regex.firstMatch(in: attrs, options: [], range: NSRange(location: 0, length: ns.length)) else {
            return nil
        }
        for idx in 1...3 {
            let r = match.range(at: idx)
            if r.location != NSNotFound { return ns.substring(with: r) }
        }
        return nil
    }

    private static func replaceMatches(
        in input: String,
        pattern: String,
        transform: (String, String) async throws -> String
    ) async throws -> String {
        guard let regex = try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive, .dotMatchesLineSeparators]) else {
            return input
        }
        let ns = input as NSString
        let matches = regex.matches(in: input, options: [], range: NSRange(location: 0, length: ns.length))
        guard !matches.isEmpty else { return input }

        var output = ""
        var cursor = 0
        for match in matches {
            let fullRange = match.range(at: 0)
            let attrsRange = match.range(at: 1)
            output += ns.substring(with: NSRange(location: cursor, length: fullRange.location - cursor))
            let whole = ns.substring(with: fullRange)
            let attrs = attrsRange.location != NSNotFound ? ns.substring(with: attrsRange) : ""
            output += try await transform(whole, attrs)
            cursor = fullRange.location + fullRange.length
        }
        if cursor < ns.length {
            output += ns.substring(from: cursor)
        }
        return output
    }
}
