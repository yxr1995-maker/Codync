import CodyncKit
import Foundation

extension BotStore {
    /// Active L4 `main-nav` plugin tabs when this computer is online.
    public var mainNavPluginSlots: [PluginNavSlot] {
        guard connection == .online else { return [] }
        return PluginBridgePolicy.extractMainNavSlots(computerId: computer.id, plugins: hostPlugins)
    }

    /// Incrementally syncs loaded host plugins using `pluginsSnapshot(sinceRev:)`.
    /// Skips mutating `hostPlugins` when `unchanged == true` to avoid SwiftUI churn.
    public func syncHostPlugins(force: Bool = false) async {
        guard !retired, let client else { return }
        let knownRev: Int64? = (!force && hostPluginsLoaded && hostPluginsRev > 0) ? hostPluginsRev : nil
        do {
            let response = try await client.pluginsSnapshot(sinceRev: knownRev)
            guard !Task.isCancelled, !retired else { return }
            if response.unchanged == true {
                if response.rev > hostPluginsRev { hostPluginsRev = response.rev }
                if !hostPluginsLoaded { hostPluginsLoaded = true }
                if hostPluginError != nil { hostPluginError = nil }
                return
            }
            if let list = response.plugins {
                applyHostPluginsSnapshot(rev: response.rev, plugins: list)
            }
        } catch let error as HostError {
            if case .http(404, _) = error {
                // Older host without plugins RPC: leave empty cleanly without error UI.
                if !hostPlugins.isEmpty { hostPlugins = [] }
                hostPluginsLoaded = true
                hostPluginError = nil
                return
            }
            if case let .http(_, message) = error, message.lowercased().contains("unknown method") {
                if !hostPlugins.isEmpty { hostPlugins = [] }
                hostPluginsLoaded = true
                hostPluginError = nil
                return
            }
            hostPluginError = error.localizedDescription
        } catch {
            if !Task.isCancelled, !retired {
                hostPluginError = error.localizedDescription
            }
        }
    }

    func applyHostPluginsSnapshot(rev: Int64, plugins: [PluginSummary]) {
        invalidateStalePluginTokens(against: plugins)
        if hostPlugins != plugins {
            hostPlugins = plugins
        }
        if rev >= hostPluginsRev {
            hostPluginsRev = rev
        }
        hostPluginsLoaded = true
        hostPluginError = nil
        onPluginsChanged?()
    }

    func applyHostPluginsChanged(_ event: PluginsChangedEvent) {
        if let list = event.plugins {
            applyHostPluginsSnapshot(rev: event.rev, plugins: list)
            return
        }
        guard let pluginId = event.pluginId, !pluginId.isEmpty else {
            Task { [weak self] in await self?.syncHostPlugins(force: true) }
            return
        }

        if event.uninstalled || event.state == "uninstalled" {
            invalidatePluginToken(pluginId)
            let filtered = hostPlugins.filter { $0.id != pluginId }
            if filtered != hostPlugins {
                hostPlugins = filtered
            }
            if event.rev > hostPluginsRev { hostPluginsRev = event.rev }
            hostPluginsLoaded = true
            onPluginsChanged?()
            return
        }

        if let updated = event.plugin {
            var next = hostPlugins
            if let idx = next.firstIndex(where: { $0.id == updated.id }) {
                next[idx] = updated
            } else {
                next.append(updated)
            }
            applyHostPluginsSnapshot(rev: event.rev, plugins: next)
            return
        }

        if let nextState = event.state {
            if let idx = hostPlugins.firstIndex(where: { $0.id == pluginId }) {
                var next = hostPlugins
                next[idx].state = nextState
                if nextState == "disabled" { next[idx].enabled = false }
                applyHostPluginsSnapshot(rev: event.rev, plugins: next)
                return
            }
        }

        // Fallback for partial delta mentioning an unseen plugin: pull full snapshot.
        Task { [weak self] in await self?.syncHostPlugins(force: true) }
    }

    /// Drops cached native bridge tokens for `pluginId` (or all plugins on this computer when nil).
    public func invalidatePluginToken(_ pluginId: String? = nil) {
        if let pluginId {
            pluginBridgeTokens.removeValue(forKey: pluginId)
            pluginTokenTasks.removeValue(forKey: pluginId)?.cancel()
        } else {
            pluginBridgeTokens.removeAll()
            for (_, task) in pluginTokenTasks { task.cancel() }
            pluginTokenTasks.removeAll()
        }
    }

    private func invalidateStalePluginTokens(against next: [PluginSummary]) {
        let byId = Dictionary(uniqueKeysWithValues: next.map { ($0.id, $0) })
        for (pluginId, cached) in pluginBridgeTokens {
            guard let summary = byId[pluginId],
                  summary.state == "running",
                  (summary.ui?.bundleHash ?? "") == cached.bundleHash
            else {
                invalidatePluginToken(pluginId)
                continue
            }
        }
    }

    /// Assembles a static plugin HTML bundle via `/channel` (`pluginUiAsset`) with persistent hash-keyed cache.
    public func loadPluginBundleHTML(pluginId: String, bundleHash: String, entry: String) async throws -> String {
        guard !retired, connection == .online else {
            throw HostError.http(503, "Host is offline.")
        }
        guard let plugin = hostPlugins.first(where: { $0.id == pluginId }),
              plugin.state == "running",
              (plugin.ui?.bundleHash ?? "") == bundleHash
        else {
            throw HostError.http(409, "Plugin is not running on the active bundle.")
        }
        let client = try await ready()
        return try await pluginAssets.assembledBundleHTML(
            computerId: computer.id,
            pluginId: pluginId,
            bundleHash: bundleHash,
            entry: entry
        ) { assetPath in
            try await client.pluginUiAsset(id: pluginId, hash: bundleHash, path: assetPath)
        }
    }

    /// Executes a `codync/bridge/v1` host/storage RPC via `/channel` (`pluginBridgeCall`),
    /// obtaining and caching the Bridge Token exclusively inside native `BotStore` memory.
    public func executePluginBridgeCall(
        pluginId: String,
        expectedHash: String,
        method: String,
        paramsData: Data
    ) async throws -> Any {
        guard PluginBridgePolicy.allowedMethods.contains(method) else {
            throw HostError.http(403, "Bridge method not allowed: \(method)")
        }
        guard connection == .online,
              let plugin = hostPlugins.first(where: { $0.id == pluginId }),
              plugin.state == "running"
        else {
            invalidatePluginToken(pluginId)
            throw HostError.http(403, "Plugin is not active.")
        }
        if !expectedHash.isEmpty, (plugin.ui?.bundleHash ?? "") != expectedHash {
            invalidatePluginToken(pluginId)
            throw HostError.http(409, "Plugin bundle updated; reload required.")
        }

        let mapped = try Self.mapBridgeMethodToHost(method: method, paramsData: paramsData)
        let client = try await ready()

        let token = try await bridgeToken(client: client, pluginId: pluginId, expectedHash: expectedHash)
        do {
            let rawData = try await client.pluginBridgeCall(bridgeToken: token, method: mapped.hostMethod, paramsData: mapped.hostParamsData)
            return try Self.unwrapBridgeResponse(rawData, method: method)
        } catch let error as HostError {
            if case .http(401, _) = error {
                invalidatePluginToken(pluginId)
                let refreshed = try await bridgeToken(client: client, pluginId: pluginId, expectedHash: expectedHash, forceRefresh: true)
                let retryData = try await client.pluginBridgeCall(bridgeToken: refreshed, method: mapped.hostMethod, paramsData: mapped.hostParamsData)
                return try Self.unwrapBridgeResponse(retryData, method: method)
            }
            throw error
        }
    }

    private func bridgeToken(
        client: HostClient,
        pluginId: String,
        expectedHash: String,
        forceRefresh: Bool = false
    ) async throws -> String {
        let nowMs = Int64(Date().timeIntervalSince1970 * 1000)
        if !forceRefresh,
           let cached = pluginBridgeTokens[pluginId],
           cached.bundleHash == expectedHash,
           nowMs < cached.expiresAt - 30_000
        {
            return cached.token
        }
        if !forceRefresh, let inFlight = pluginTokenTasks[pluginId] {
            return try await inFlight.value
        }

        let task = Task<String, Error> { @MainActor [weak self] in
            defer { self?.pluginTokenTasks.removeValue(forKey: pluginId) }
            let issued = try await client.pluginBridgeToken(id: pluginId)
            let actualHash = issued.uiBundleHash ?? ""
            if !expectedHash.isEmpty && !actualHash.isEmpty && actualHash != expectedHash {
                throw HostError.http(409, "Plugin bundle updated; reload required.")
            }
            self?.pluginBridgeTokens[pluginId] = (
                token: issued.token,
                bundleHash: expectedHash.isEmpty ? actualHash : expectedHash,
                expiresAt: issued.expiresAt
            )
            return issued.token
        }
        pluginTokenTasks[pluginId] = task
        return try await task.value
    }

    private static func mapBridgeMethodToHost(method: String, paramsData: Data) throws -> (hostMethod: String, hostParamsData: Data) {
        let params = ((try? JSONSerialization.jsonObject(with: paramsData)) as? [String: Any]) ?? [:]
        switch method {
        case "host.getBots":
            return ("bots.list", Data("{}".utf8))
        case "host.getRoutines":
            var payload: [String: Any] = [:]
            if let botId = params["botId"] as? String, !botId.isEmpty {
                payload["botId"] = botId
            }
            return ("routines.list", try JSONSerialization.data(withJSONObject: payload))
        case "host.get":
            let resource = params["resource"] as? String
            if resource == "bots" {
                return ("bots.list", Data("{}".utf8))
            }
            if resource == "routines" {
                var payload: [String: Any] = [:]
                if let botId = params["botId"] as? String, !botId.isEmpty {
                    payload["botId"] = botId
                }
                return ("routines.list", try JSONSerialization.data(withJSONObject: payload))
            }
            throw HostError.http(400, "Unsupported host resource: \(resource ?? "nil")")
        case "storage.get":
            let payload: [String: Any] = ["key": params["key"] ?? NSNull()]
            return ("storage.get", try JSONSerialization.data(withJSONObject: payload))
        case "storage.set":
            let payload: [String: Any] = [
                "key": params["key"] ?? NSNull(),
                "value": params["value"] ?? NSNull(),
            ]
            return ("storage.set", try JSONSerialization.data(withJSONObject: payload))
        case "storage.remove":
            let payload: [String: Any] = ["key": params["key"] ?? NSNull()]
            return ("storage.remove", try JSONSerialization.data(withJSONObject: payload))
        case "storage.list":
            return ("storage.list", Data("{}".utf8))
        default:
            throw HostError.http(400, "Unsupported bridge method: \(method)")
        }
    }

    private static func unwrapBridgeResponse(_ data: Data, method: String) throws -> Any {
        let obj = ((try? JSONSerialization.jsonObject(with: data)) as? [String: Any]) ?? [:]
        switch method {
        case "host.getBots":
            return obj["bots"] ?? []
        case "host.getRoutines":
            return obj["routines"] ?? []
        case "host.get":
            if obj["bots"] != nil { return obj["bots"] ?? [] }
            if obj["routines"] != nil { return obj["routines"] ?? [] }
            return obj
        case "storage.get":
            let found = (obj["found"] as? Bool) ?? false
            return found ? (obj["value"] ?? NSNull()) : NSNull()
        case "storage.list":
            return obj["keys"] ?? []
        default:
            return obj
        }
    }
}
