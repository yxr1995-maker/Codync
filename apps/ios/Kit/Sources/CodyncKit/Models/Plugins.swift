import Foundation

public struct PluginSlot: Codable, Hashable, Sendable {
    public var slot: String
    public var title: String?
    public var icon: String?
    public var entry: String?

    public init(slot: String, title: String? = nil, icon: String? = nil, entry: String? = nil) {
        self.slot = slot
        self.title = title
        self.icon = icon
        self.entry = entry
    }
}

public struct PluginUiSummary: Codable, Hashable, Sendable {
    public var entry: String?
    public var bundleHash: String?
    public var slots: [String]?

    public init(entry: String? = nil, bundleHash: String? = nil, slots: [String]? = nil) {
        self.entry = entry
        self.bundleHash = bundleHash
        self.slots = slots
    }
}

public struct PluginSummary: Codable, Hashable, Sendable, Identifiable {
    public var id: String
    public var name: String
    public var version: String?
    public var apiVersion: String?
    public var state: String
    public var enabled: Bool
    public var scopes: [String]
    public var slots: [PluginSlot]
    public var ui: PluginUiSummary?
    public var crashCount: Int
    public var lastError: String?

    public init(
        id: String,
        name: String,
        version: String? = nil,
        apiVersion: String? = nil,
        state: String,
        enabled: Bool = true,
        scopes: [String] = [],
        slots: [PluginSlot] = [],
        ui: PluginUiSummary? = nil,
        crashCount: Int = 0,
        lastError: String? = nil
    ) {
        self.id = id
        self.name = name
        self.version = version
        self.apiVersion = apiVersion
        self.state = state
        self.enabled = enabled
        self.scopes = scopes
        self.slots = slots
        self.ui = ui
        self.crashCount = crashCount
        self.lastError = lastError
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? id
        version = try c.decodeIfPresent(String.self, forKey: .version)
        apiVersion = try c.decodeIfPresent(String.self, forKey: .apiVersion)
        state = try c.decodeIfPresent(String.self, forKey: .state) ?? "unknown"
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? (state == "running")
        scopes = try c.decodeIfPresent([String].self, forKey: .scopes) ?? []
        slots = try c.decodeIfPresent([PluginSlot].self, forKey: .slots) ?? []
        ui = try c.decodeIfPresent(PluginUiSummary.self, forKey: .ui)
        crashCount = try c.decodeIfPresent(Int.self, forKey: .crashCount) ?? 0
        lastError = try c.decodeIfPresent(String.self, forKey: .lastError)
    }
}

public struct PluginsSnapshotResponse: Codable, Sendable {
    public var type: String?
    public var rev: Int64
    public var plugins: [PluginSummary]?
    public var unchanged: Bool?

    public init(type: String? = "plugins.snapshot", rev: Int64, plugins: [PluginSummary]? = nil, unchanged: Bool? = nil) {
        self.type = type
        self.rev = rev
        self.plugins = plugins
        self.unchanged = unchanged
    }
}

public struct PluginsChangedEvent: Hashable, Sendable {
    public var rev: Int64
    public var plugins: [PluginSummary]?
    public var pluginId: String?
    public var state: String?
    public var plugin: PluginSummary?
    public var uninstalled: Bool

    public init(
        rev: Int64,
        plugins: [PluginSummary]? = nil,
        pluginId: String? = nil,
        state: String? = nil,
        plugin: PluginSummary? = nil,
        uninstalled: Bool = false
    ) {
        self.rev = rev
        self.plugins = plugins
        self.pluginId = pluginId
        self.state = state
        self.plugin = plugin
        self.uninstalled = uninstalled
    }
}

public struct PluginUiAsset: Decodable, Sendable {
    public var contentType: String?
    public var cacheControl: String?
    public var encoding: String?
    public var body: String
}

public struct PluginBridgeToken: Decodable, Sendable, Hashable {
    public var pluginId: String?
    public var token: String
    public var scopes: [String]?
    public var uiBundleHash: String?
    public var issuedAt: Int64?
    public var expiresAt: Int64

    public init(
        pluginId: String? = nil,
        token: String,
        scopes: [String]? = nil,
        uiBundleHash: String? = nil,
        issuedAt: Int64? = nil,
        expiresAt: Int64
    ) {
        self.pluginId = pluginId
        self.token = token
        self.scopes = scopes
        self.uiBundleHash = uiBundleHash
        self.issuedAt = issuedAt
        self.expiresAt = expiresAt
    }
}

public struct PluginNavSlot: Identifiable, Hashable, Sendable {
    public var key: String
    public var computerId: ComputerID
    public var pluginId: String
    public var bundleHash: String
    public var entry: String
    public var title: String
    public var icon: String

    public var id: String { key }

    public init(
        key: String,
        computerId: ComputerID,
        pluginId: String,
        bundleHash: String,
        entry: String,
        title: String,
        icon: String
    ) {
        self.key = key
        self.computerId = computerId
        self.pluginId = pluginId
        self.bundleHash = bundleHash
        self.entry = entry
        self.title = title
        self.icon = icon
    }
}

public enum PluginSandboxResolution: Equatable, Sendable {
    case ready(bundleHash: String, entry: String)
    case unavailable(reason: String)
}

public struct ValidatedBridgeRequest: Equatable, Sendable {
    public var id: String
    public var method: String
    public var paramsData: Data

    public init(id: String, method: String, paramsData: Data = Data("{}".utf8)) {
        self.id = id
        self.method = method
        self.paramsData = paramsData
    }
}

public enum PluginBridgePolicy {
    public static let apiVersion = "codync/bridge/v1"
    public static let messageKind = "codync-plugin-bridge"
    public static let handlerName = "codyncBridge"
    public static let sandboxHostSuffix = ".plugin.codync.invalid"

    public static let allowedMethods: Set<String> = [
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
    ]

    public static let allowedWatchTopics: Set<String> = ["bots", "plugins", "theme", "routines"]
    public static let allowedLinkSchemes: Set<String> = ["http", "https", "mailto", "tel"]

    private static let pluginIdRegex = try! NSRegularExpression(pattern: "^[a-z0-9][a-z0-9._-]{1,62}$")

    public static func isValidPluginId(_ id: String) -> Bool {
        let range = NSRange(id.startIndex..<id.endIndex, in: id)
        return pluginIdRegex.firstMatch(in: id, options: [], range: range) != nil
    }

    public static func sandboxHost(pluginId: String) -> String {
        "\(pluginId.lowercased())\(sandboxHostSuffix)"
    }

    public static func sandboxBaseURL(pluginId: String) -> URL? {
        URL(string: "https://\(sandboxHost(pluginId: pluginId))/")
    }

    public static func sandboxFrameURL(pluginId: String, bundleHash: String, entry: String) -> URL? {
        let cleanEntry = entry.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        let encodedHash = bundleHash.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? bundleHash
        let encodedEntry = cleanEntry
            .split(separator: "/")
            .map { String($0).addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? String($0) }
            .joined(separator: "/")
        return URL(string: "https://\(sandboxHost(pluginId: pluginId))/\(encodedHash)/\(encodedEntry)")
    }

    public static func isOriginMatch(_ url: URL?, pluginId: String) -> Bool {
        guard let url,
              let scheme = url.scheme?.lowercased(),
              scheme == "https",
              let host = url.host?.lowercased(),
              isValidPluginId(pluginId)
        else { return false }
        return host == sandboxHost(pluginId: pluginId)
    }

    public static func isSafeAssetPath(_ raw: String) -> Bool {
        guard !raw.isEmpty,
              !raw.contains("\\"),
              !raw.contains("?"),
              !raw.contains("#"),
              !raw.contains(":"),
              !raw.contains("//")
        else { return false }
        let trimmed = raw.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard !trimmed.isEmpty else { return false }
        let parts = trimmed.split(separator: "/", omittingEmptySubsequences: false)
        return parts.allSatisfy { !$0.isEmpty && $0 != "." && $0 != ".." }
    }

    public static func normalizeRelativeAssetPath(_ raw: String, relativeTo entryPath: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let lower = trimmed.lowercased()
        if lower.hasPrefix("http://") || lower.hasPrefix("https://") || lower.hasPrefix("//")
            || lower.hasPrefix("data:") || lower.hasPrefix("blob:") || lower.hasPrefix("javascript:")
        {
            return nil
        }
        let noQuery = trimmed.split(separator: "?", maxSplits: 1).first.map(String.init) ?? trimmed
        let noHash = noQuery.split(separator: "#", maxSplits: 1).first.map(String.init) ?? noQuery
        let candidate: String
        if noHash.hasPrefix("/") {
            candidate = String(noHash.dropFirst())
        } else {
            let entryDir = (entryPath as NSString).deletingLastPathComponent
            let cleanDir = entryDir == "." ? "" : entryDir.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            let joined = cleanDir.isEmpty ? noHash : "\(cleanDir)/\(noHash)"
            var stack: [Substring] = []
            for segment in joined.split(separator: "/") {
                if segment == "." { continue }
                if segment == ".." {
                    guard !stack.isEmpty else { return nil }
                    stack.removeLast()
                    continue
                }
                stack.append(segment)
            }
            candidate = stack.joined(separator: "/")
        }
        return isSafeAssetPath(candidate) ? candidate : nil
    }

    public static func isAllowedExternalURL(_ url: URL) -> Bool {
        guard let scheme = url.scheme?.lowercased() else { return false }
        return allowedLinkSchemes.contains(scheme)
    }

    public static func isAllowedExternalURLString(_ raw: String) -> Bool {
        guard let url = URL(string: raw.trimmingCharacters(in: .whitespacesAndNewlines)) else { return false }
        return isAllowedExternalURL(url)
    }

    public static func sanitizeWatchTopic(_ raw: Any?) -> String? {
        guard let topic = raw as? String, allowedWatchTopics.contains(topic) else { return nil }
        return topic
    }

    public static func extractMainNavSlots(computerId: ComputerID, plugins: [PluginSummary]) -> [PluginNavSlot] {
        var out: [PluginNavSlot] = []
        for plugin in plugins {
            guard plugin.state == "running",
                  let bundleHash = plugin.ui?.bundleHash, !bundleHash.isEmpty,
                  isValidPluginId(plugin.id)
            else { continue }
            let explicit = plugin.slots.filter { $0.slot == "main-nav" }
            if !explicit.isEmpty {
                for slot in explicit {
                    out.append(PluginNavSlot(
                        key: "plugin:\(computerId):\(plugin.id)",
                        computerId: computerId,
                        pluginId: plugin.id,
                        bundleHash: bundleHash,
                        entry: slot.entry?.isEmpty == false ? slot.entry! : (plugin.ui?.entry?.isEmpty == false ? plugin.ui!.entry! : "index.html"),
                        title: slot.title?.isEmpty == false ? slot.title! : (plugin.name.isEmpty ? plugin.id : plugin.name),
                        icon: systemImage(for: slot.icon)
                    ))
                }
            } else if plugin.ui?.slots?.contains("main-nav") == true {
                out.append(PluginNavSlot(
                    key: "plugin:\(computerId):\(plugin.id)",
                    computerId: computerId,
                    pluginId: plugin.id,
                    bundleHash: bundleHash,
                    entry: plugin.ui?.entry?.isEmpty == false ? plugin.ui!.entry! : "index.html",
                    title: plugin.name.isEmpty ? plugin.id : plugin.name,
                    icon: systemImage(for: nil)
                ))
            }
        }
        return out
    }

    public static func systemImage(for icon: String?) -> String {
        switch icon?.lowercased() {
        case "flowchart", "org-chart", "topology", "diagram":
            return "point.3.connected.trianglepath.dotted"
        case nil, "", "puzzlepiece", "puzzle":
            return "puzzlepiece.extension"
        default:
            if let icon, icon.contains(".") { return icon }
            return "puzzlepiece.extension"
        }
    }

    public static func resolveSandboxState(
        online: Bool,
        plugin: PluginSummary?,
        expectedEntry: String? = nil
    ) -> PluginSandboxResolution {
        guard online else {
            return .unavailable(reason: "Host is offline. Plugin views will resume when reconnected.")
        }
        guard let plugin else {
            return .unavailable(reason: "This plugin is no longer installed on the host.")
        }
        guard plugin.state == "running" else {
            let reason: String
            switch plugin.state {
            case "disabled":
                reason = "This plugin is currently disabled."
            case "degraded":
                reason = plugin.lastError?.isEmpty == false
                    ? "This plugin stopped due to repeated errors: \(plugin.lastError!)"
                    : "This plugin is degraded and was stopped."
            default:
                reason = "Plugin is \(plugin.state)."
            }
            return .unavailable(reason: reason)
        }
        guard let bundleHash = plugin.ui?.bundleHash, !bundleHash.isEmpty else {
            return .unavailable(reason: "This plugin does not expose a static UI bundle.")
        }
        let navEntry = plugin.slots.first(where: { $0.slot == "main-nav" })?.entry
        let entry = expectedEntry?.isEmpty == false ? expectedEntry!
            : (navEntry?.isEmpty == false ? navEntry!
                : (plugin.ui?.entry?.isEmpty == false ? plugin.ui!.entry! : "index.html"))
        return .ready(bundleHash: bundleHash, entry: entry)
    }

    public static func hasBundleUpdate(mountedHash: String?, latestHash: String?) -> Bool {
        guard let mountedHash, !mountedHash.isEmpty,
              let latestHash, !latestHash.isEmpty
        else { return false }
        return mountedHash != latestHash
    }

    public static func validateBridgeMessage(
        _ body: Any,
        isMainFrame: Bool,
        frameURL: URL?,
        expectedPluginId: String
    ) -> ValidatedBridgeRequest? {
        guard isMainFrame, isOriginMatch(frameURL, pluginId: expectedPluginId) else {
            return nil
        }
        guard let dict = body as? [String: Any],
              dict["kind"] as? String == messageKind,
              dict["apiVersion"] as? String == apiVersion,
              let id = dict["id"] as? String, !id.isEmpty, id.count <= 128,
              let method = dict["method"] as? String, allowedMethods.contains(method)
        else { return nil }

        let paramsAny = dict["params"]
        let paramsDict: [String: Any]
        if let rawParams = paramsAny {
            guard !(rawParams is NSNull) else { return nil }
            guard let object = rawParams as? [String: Any] else { return nil }
            paramsDict = object
        } else {
            paramsDict = [:]
        }

        guard let paramsData = try? JSONSerialization.data(withJSONObject: paramsDict) else {
            return nil
        }
        return ValidatedBridgeRequest(id: id, method: method, paramsData: paramsData)
    }

    /// Generates the locked-down JS SDK (`window.codync`, `apiVersion: "codync/bridge/v1"`)
    /// executed inside the plugin WKWebView sandbox. Bridge Tokens are never passed to JS.
    public static func generateBridgeSdkJs(pluginId: String, uiHash: String) -> String {
        let idLit = jsonStringLiteral(pluginId)
        let hashLit = jsonStringLiteral(uiHash)
        let verLit = jsonStringLiteral(apiVersion)
        let kindLit = jsonStringLiteral(messageKind)
        let handlerLit = jsonStringLiteral(handlerName)
        return """
        (function () {
          'use strict';
          var API_VERSION = \(verLit);
          var KIND = \(kindLit);
          var PLUGIN_ID = \(idLit);
          var UI_HASH = \(hashLit);
          var HANDLER = \(handlerLit);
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
              var handler = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers[HANDLER];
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
                handler.postMessage({
                  kind: KIND,
                  apiVersion: API_VERSION,
                  id: id,
                  method: method,
                  params: params || {}
                });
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
        """
    }

    private static func jsonStringLiteral(_ value: String) -> String {
        guard let data = try? JSONEncoder().encode(value),
              let encoded = String(data: data, encoding: .utf8)
        else { return "\"\"" }
        return encoded
    }
}
