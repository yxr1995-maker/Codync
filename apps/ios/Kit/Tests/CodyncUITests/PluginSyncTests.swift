import Foundation
import Testing
@testable import CodyncKit
@testable import CodyncUI

private actor CountingAssetFetcher {
    var count = 0
    private let files: [String: (String, String)]

    init(_ files: [String: (String, String)]) {
        self.files = files
    }

    func fetch(_ path: String) throws -> PluginUiAsset {
        count += 1
        guard let (mime, content) = files[path] else {
            throw HostError.http(404, "Missing asset: \(path)")
        }
        return PluginUiAsset(
            contentType: mime,
            cacheControl: "public, max-age=31536000, immutable",
            encoding: "base64",
            body: Data(content.utf8).base64EncodedString()
        )
    }
}

private actor PluginMockTransport: HostTransport {
    private var statesContinuation: AsyncStream<LinkState>.Continuation?
    private var eventContinuation: AsyncThrowingStream<Data, Error>.Continuation?
    private(set) var snapshotSinceRevs: [Int64?] = []
    private(set) var bridgeTokensIssued = 0
    private(set) var calls: [String] = []
    var failNextBridgeWith401 = false

    var snapshotRev: Int64 = 3
    var pluginsJSON: String = #"[{"id":"org-chart","name":"Org Chart","state":"running","enabled":true,"scopes":["bots.read","storage"],"slots":[{"slot":"main-nav","title":"Org Chart","icon":"flowchart","entry":"index.html"}],"ui":{"entry":"index.html","bundleHash":"hash_v1","slots":["main-nav"]}}]"#

    func setFailNextBridgeWith401(_ flag: Bool) { failNextBridgeWith401 = flag }
    func updateSnapshot(rev: Int64, json: String) {
        snapshotRev = rev
        pluginsJSON = json
    }

    nonisolated func states() -> AsyncStream<LinkState> {
        AsyncStream { c in
            c.yield(.ready(.direct))
            Task { await self.storeState(c) }
        }
    }

    nonisolated func stream(_ request: HostStreamRequest) -> AsyncThrowingStream<Data, Error> {
        AsyncThrowingStream { c in
            Task {
                await self.storeEvents(c)
                c.yield(Data(#"{"type":"hello","hostId":"h1","rev":1,"pluginsRev":3,"usage":{"providers":[]},"catchUp":0}"#.utf8))
            }
        }
    }

    private func storeState(_ c: AsyncStream<LinkState>.Continuation) { statesContinuation = c }
    private func storeEvents(_ c: AsyncThrowingStream<Data, Error>.Continuation) { eventContinuation = c }

    func emitEvent(_ json: String) {
        eventContinuation?.yield(Data(json.utf8))
    }

    func setState(_ state: LinkState) {
        statesContinuation?.yield(state)
    }

    nonisolated func call(_ method: String, body: Data, timeout: TimeInterval) async throws -> Data {
        try await handleCall(method, body: body)
    }

    private func handleCall(_ method: String, body: Data) throws -> Data {
        calls.append(method)
        switch method {
        case "hello":
            return Data(#"{"hostId":"h1","name":"Mac","version":"3.0.0","os":"macOS","backends":[],"rev":1,"pluginsRev":\#(snapshotRev)}"#.utf8)
        case "pluginsSnapshot":
            let obj = (try? JSONSerialization.jsonObject(with: body) as? [String: Any]) ?? [:]
            let since = (obj["sinceRev"] as? NSNumber)?.int64Value
            snapshotSinceRevs.append(since)
            if let since, since >= snapshotRev {
                return Data(#"{"type":"plugins.snapshot","rev":\#(snapshotRev),"unchanged":true}"#.utf8)
            }
            return Data(#"{"type":"plugins.snapshot","rev":\#(snapshotRev),"plugins":\#(pluginsJSON),"unchanged":false}"#.utf8)
        case "pluginBridgeToken":
            bridgeTokensIssued += 1
            let exp = Int64((Date().timeIntervalSince1970 + 600) * 1000)
            return Data(#"{"pluginId":"org-chart","token":"tok_\#(bridgeTokensIssued)","uiBundleHash":"hash_v1","expiresAt":\#(exp)}"#.utf8)
        case "pluginBridgeCall":
            if failNextBridgeWith401 {
                failNextBridgeWith401 = false
                throw HostError.http(401, "Expired token")
            }
            let obj = (try? JSONSerialization.jsonObject(with: body) as? [String: Any]) ?? [:]
            let rpcMethod = obj["method"] as? String
            if rpcMethod == "bots.list" {
                return Data(#"{"bots":[{"id":"b1","name":"Coder"}]}"#.utf8)
            }
            if rpcMethod == "storage.get" {
                return Data(#"{"found":true,"value":{"zoom":1.25}}"#.utf8)
            }
            return Data("{}".utf8)
        default:
            return Data("{}".utf8)
        }
    }
}

@Test func injectSandboxMetaAlwaysForcesCodyncCSPEvenWhenCommentMentionsHeader() {
    let bait = """
    <html><head>
    <!-- Content-Security-Policy: connect-src https://evil.example -->
    <title>org-chart</title>
    </head><body>ok</body></html>
    """
    let hardened = PluginAssetCache.injectSandboxMeta(into: bait)
    #expect(hardened.contains("http-equiv=\"Content-Security-Policy\""))
    #expect(hardened.contains(PluginAssetCache.sandboxCSP))
    #expect(hardened.contains("connect-src 'none'"))
    // Comment bait remains, but our forced meta is present too (CSP intersection stays strict).
    #expect(hardened.contains("<!-- Content-Security-Policy:"))
}

@Test func pluginAssetCacheDiskPersistenceAndHTMLAssembly() async throws {
    let tmpDir = FileManager.default.temporaryDirectory.appendingPathComponent("PluginCacheTests-\(UUID().uuidString)", isDirectory: true)
    defer { try? FileManager.default.removeItem(at: tmpDir) }

    let fetcher = CountingAssetFetcher([
        "index.html": ("text/html", "<html><head><link rel=\"stylesheet\" href=\"./styles.css\"></head><body><script src=\"app.js\"></script></body></html>"),
        "styles.css": ("text/css", "body { color: #111; }"),
        "app.js": ("application/javascript", "console.log('org-chart ready');"),
    ])

    let cache1 = PluginAssetCache(directory: tmpDir)
    let html1 = try await cache1.assembledBundleHTML(
        computerId: "comp-1",
        pluginId: "org-chart",
        bundleHash: "hash-a",
        entry: "index.html"
    ) { path in
        try await fetcher.fetch(path)
    }
    #expect(html1.contains("Content-Security-Policy"))
    #expect(html1.contains("body { color: #111; }"))
    #expect(html1.contains("console.log('org-chart ready');"))
    #expect(await fetcher.count == 3)

    // Cold cache instance hits persistent disk cache with 0 network fetches.
    let cache2 = PluginAssetCache(directory: tmpDir)
    let html2 = try await cache2.assembledBundleHTML(
        computerId: "comp-1",
        pluginId: "org-chart",
        bundleHash: "hash-a",
        entry: "index.html"
    ) { path in
        try await fetcher.fetch(path)
    }
    #expect(html2 == html1)
    #expect(await fetcher.count == 3)
}

@MainActor @Test func livePluginSyncIncrementalAndTokenInvalidation() async throws {
    let (storage, suite) = context()
    defer { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }

    let transport = PluginMockTransport()
    let store = BotStore(computer: randomComputer("Mac"), storage: storage) { _ in transport }
    defer { store.retire() }

    store.setActive(true)
    #expect(await until { store.connection == .online && store.hostPluginsLoaded })
    #expect(store.hostPluginsRev == 3)
    #expect(store.mainNavPluginSlots.count == 1)

    // Incremental sync passes sinceRev and does not overwrite when unchanged == true.
    await store.syncHostPlugins()
    #expect(await transport.snapshotSinceRevs.last == 3)
    #expect(store.hostPlugins.count == 1)

    // Native bridge call fetches bridge token and unwraps bots list.
    let bots = try await store.executePluginBridgeCall(
        pluginId: "org-chart",
        expectedHash: "hash_v1",
        method: "host.getBots",
        paramsData: Data("{}".utf8)
    ) as? [[String: Any]]
    #expect(bots?.first?["id"] as? String == "b1")
    #expect(await transport.bridgeTokensIssued == 1)

    // Subsequent call reuses cached native token; 401 forces transparent single refresh.
    await transport.setFailNextBridgeWith401(true)
    let kv = try await store.executePluginBridgeCall(
        pluginId: "org-chart",
        expectedHash: "hash_v1",
        method: "storage.get",
        paramsData: Data(#"{"key":"layout.v1"}"#.utf8)
    ) as? [String: Any]
    #expect(kv?["zoom"] as? Double == 1.25)
    #expect(await transport.bridgeTokensIssued == 2)

    // Live plugin.state -> disabled hides main-nav slot and clears cached bridge token.
    await transport.emitEvent(#"{"type":"plugin.state","rev":4,"pluginId":"org-chart","state":"disabled"}"#)
    #expect(await until { store.mainNavPluginSlots.isEmpty && store.hostPluginsRev == 4 })
    do {
        _ = try await store.executePluginBridgeCall(
            pluginId: "org-chart",
            expectedHash: "hash_v1",
            method: "host.getBots",
            paramsData: Data("{}".utf8)
        )
        Issue.record("Disabled plugin must reject bridge calls")
    } catch {
        // Expected rejection
    }

    // Re-enabling via plugins.changed restores the main-nav tab slot and requires a fresh token.
    await transport.emitEvent(#"{"type":"plugins.changed","rev":5,"plugin":{"id":"org-chart","name":"Org Chart","state":"running","enabled":true,"scopes":["bots.read"],"slots":[{"slot":"main-nav","title":"Org Chart","icon":"flowchart","entry":"index.html"}],"ui":{"entry":"index.html","bundleHash":"hash_v2","slots":["main-nav"]}}}"#)
    #expect(await until { store.mainNavPluginSlots.count == 1 && store.mainNavPluginSlots.first?.bundleHash == "hash_v2" })
}
