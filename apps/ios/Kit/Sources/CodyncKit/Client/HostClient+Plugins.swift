import Foundation

public extension HostClient {
    /// Fetches plugin summaries from the host, optionally skipping the list when `sinceRev` matches.
    func pluginsSnapshot(sinceRev: Int64? = nil) async throws -> PluginsSnapshotResponse {
        struct Body: Encodable { var sinceRev: Int64? }
        return try await call("pluginsSnapshot", Body(sinceRev: sinceRev))
    }

    /// Fetches one static plugin UI asset over `/channel` (base64 encoded).
    func pluginUiAsset(id: String, hash: String, path: String) async throws -> PluginUiAsset {
        struct Body: Encodable { var id: String; var hash: String; var path: String }
        return try await call("pluginUiAsset", Body(id: id, hash: hash, path: path), timeout: 30)
    }

    /// Issues a short-lived bridge token kept strictly inside native memory (never exposed to WebView JS).
    func pluginBridgeToken(id: String) async throws -> PluginBridgeToken {
        try await call("pluginBridgeToken", ["id": id])
    }

    /// Invokes a host bridge RPC on behalf of a plugin using a native-held bridge token.
    func pluginBridgeCall(bridgeToken: String, method: String, paramsData: Data) async throws -> Data {
        let paramsObj = (try? JSONSerialization.jsonObject(with: paramsData)) ?? [String: Any]()
        let payload: [String: Any] = [
            "token": bridgeToken,
            "method": method,
            "params": paramsObj,
        ]
        let body = try JSONSerialization.data(withJSONObject: payload)
        return try await transport.call("pluginBridgeCall", body: body, timeout: 30)
    }
}
