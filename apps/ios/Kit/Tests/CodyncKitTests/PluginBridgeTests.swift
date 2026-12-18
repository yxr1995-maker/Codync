import Foundation
import Testing
@testable import CodyncKit

@Test func pluginIdAndAssetPathValidation() {
    #expect(PluginBridgePolicy.isValidPluginId("org-chart"))
    #expect(PluginBridgePolicy.isValidPluginId("team.view_1"))
    #expect(!PluginBridgePolicy.isValidPluginId("OrgChart"))
    #expect(!PluginBridgePolicy.isValidPluginId("../escape"))
    #expect(!PluginBridgePolicy.isValidPluginId("a"))

    #expect(PluginBridgePolicy.isSafeAssetPath("index.html"))
    #expect(PluginBridgePolicy.isSafeAssetPath("assets/app.js"))
    #expect(!PluginBridgePolicy.isSafeAssetPath("../secret.txt"))
    #expect(!PluginBridgePolicy.isSafeAssetPath("assets//app.js"))
    #expect(!PluginBridgePolicy.isSafeAssetPath("app.js?bust=1"))
    #expect(!PluginBridgePolicy.isSafeAssetPath("http://evil.com/a.js"))

    #expect(PluginBridgePolicy.normalizeRelativeAssetPath("styles.css", relativeTo: "index.html") == "styles.css")
    #expect(PluginBridgePolicy.normalizeRelativeAssetPath("./lib/graph.js?v=2", relativeTo: "ui/index.html") == "ui/lib/graph.js")
    #expect(PluginBridgePolicy.normalizeRelativeAssetPath("../../etc/passwd", relativeTo: "ui/index.html") == nil)
    #expect(PluginBridgePolicy.normalizeRelativeAssetPath("https://cdn.example/a.js", relativeTo: "index.html") == nil)
}

@Test func validateBridgeMessageEnforcesFrameOriginProtocolAndAllowlist() {
    let validURL = PluginBridgePolicy.sandboxFrameURL(pluginId: "org-chart", bundleHash: "abc123", entry: "index.html")
    let validPayload: [String: Any] = [
        "kind": PluginBridgePolicy.messageKind,
        "apiVersion": PluginBridgePolicy.apiVersion,
        "id": "req_1",
        "method": "host.getBots",
        "params": [:],
    ]

    let ok = PluginBridgePolicy.validateBridgeMessage(
        validPayload,
        isMainFrame: true,
        frameURL: validURL,
        expectedPluginId: "org-chart"
    )
    #expect(ok?.id == "req_1")
    #expect(ok?.method == "host.getBots")

    // Subframe rejected
    #expect(PluginBridgePolicy.validateBridgeMessage(
        validPayload,
        isMainFrame: false,
        frameURL: validURL,
        expectedPluginId: "org-chart"
    ) == nil)

    // Mismatched plugin origin rejected
    let otherURL = PluginBridgePolicy.sandboxFrameURL(pluginId: "other-plugin", bundleHash: "abc123", entry: "index.html")
    #expect(PluginBridgePolicy.validateBridgeMessage(
        validPayload,
        isMainFrame: true,
        frameURL: otherURL,
        expectedPluginId: "org-chart"
    ) == nil)

    // External origin rejected
    #expect(PluginBridgePolicy.validateBridgeMessage(
        validPayload,
        isMainFrame: true,
        frameURL: URL(string: "https://evil.example/index.html"),
        expectedPluginId: "org-chart"
    ) == nil)

    // Disallowed method rejected
    var badMethod = validPayload
    badMethod["method"] = "host.execShell"
    #expect(PluginBridgePolicy.validateBridgeMessage(
        badMethod,
        isMainFrame: true,
        frameURL: validURL,
        expectedPluginId: "org-chart"
    ) == nil)

    // Wrong apiVersion rejected
    var badVersion = validPayload
    badVersion["apiVersion"] = "codync/bridge/v99"
    #expect(PluginBridgePolicy.validateBridgeMessage(
        badVersion,
        isMainFrame: true,
        frameURL: validURL,
        expectedPluginId: "org-chart"
    ) == nil)

    // Explicit null params rejected
    var nullParams = validPayload
    nullParams["params"] = NSNull()
    #expect(PluginBridgePolicy.validateBridgeMessage(
        nullParams,
        isMainFrame: true,
        frameURL: validURL,
        expectedPluginId: "org-chart"
    ) == nil)
}

@Test func extractMainNavSlotsAndResolveState() {
    let running = PluginSummary(
        id: "org-chart",
        name: "Org Chart",
        state: "running",
        enabled: true,
        scopes: ["bots.read"],
        slots: [PluginSlot(slot: "main-nav", title: "Org Chart", icon: "flowchart", entry: "index.html")],
        ui: PluginUiSummary(entry: "index.html", bundleHash: "hash_1", slots: ["main-nav"])
    )
    let disabled = PluginSummary(
        id: "disabled-p",
        name: "Disabled",
        state: "disabled",
        enabled: false,
        slots: [PluginSlot(slot: "main-nav", title: "Disabled")],
        ui: PluginUiSummary(entry: "index.html", bundleHash: "hash_2", slots: ["main-nav"])
    )

    let slots = PluginBridgePolicy.extractMainNavSlots(computerId: "c1", plugins: [running, disabled])
    #expect(slots.count == 1)
    #expect(slots[0].pluginId == "org-chart")
    #expect(slots[0].icon == "point.3.connected.trianglepath.dotted")

    #expect(PluginBridgePolicy.resolveSandboxState(online: true, plugin: running) == .ready(bundleHash: "hash_1", entry: "index.html"))
    if case .unavailable = PluginBridgePolicy.resolveSandboxState(online: false, plugin: running) {} else {
        Issue.record("Expected unavailable when offline")
    }
    if case .unavailable = PluginBridgePolicy.resolveSandboxState(online: true, plugin: disabled) {} else {
        Issue.record("Expected unavailable when disabled")
    }
    #expect(PluginBridgePolicy.hasBundleUpdate(mountedHash: "hash_1", latestHash: "hash_2"))
    #expect(!PluginBridgePolicy.hasBundleUpdate(mountedHash: "hash_1", latestHash: "hash_1"))
}

@Test func decodeHelloAndPluginStreamEvents() throws {
    let helloJSON = Data(#"{"hostId":"h1","name":"Mac","version":"3.0.0","os":"macOS","backends":[],"rev":10,"pluginsRev":7,"pluginCapabilities":["bridge/v1"]}"#.utf8)
    let hello = try JSONDecoder().decode(Hello.self, from: helloJSON)
    #expect(hello.pluginsRev == 7)
    #expect(hello.pluginCapabilities == ["bridge/v1"])

    let helloEvent = HostClient.parseEvent(Data(#"{"type":"hello","hostId":"h1","rev":10,"pluginsRev":8,"usage":{"providers":[]}}"#.utf8))
    if case let .hello(_, _, _, _, _, _, _, pluginsRev) = helloEvent {
        #expect(pluginsRev == 8)
    } else {
        Issue.record("Expected .hello event")
    }

    let snapEvent = HostClient.parseEvent(Data(#"{"type":"plugins.snapshot","rev":9,"plugins":[{"id":"org-chart","name":"Org Chart","state":"running","enabled":true,"scopes":[],"slots":[{"slot":"main-nav","title":"Org Chart","icon":"flowchart"}],"ui":{"entry":"index.html","bundleHash":"h1","slots":["main-nav"]}}]}"#.utf8))
    if case let .pluginsSnapshot(rev, plugins) = snapEvent {
        #expect(rev == 9)
        #expect(plugins.count == 1)
        #expect(plugins[0].id == "org-chart")
    } else {
        Issue.record("Expected .pluginsSnapshot event")
    }

    let stateEvent = HostClient.parseEvent(Data(#"{"type":"plugin.state","rev":10,"pluginId":"org-chart","state":"disabled"}"#.utf8))
    if case let .pluginsChanged(ev) = stateEvent {
        #expect(ev.rev == 10)
        #expect(ev.pluginId == "org-chart")
        #expect(ev.state == "disabled")
    } else {
        Issue.record("Expected .pluginsChanged event")
    }

    let uninstallEvent = HostClient.parseEvent(Data(#"{"type":"plugin.uninstalled","rev":11,"pluginId":"org-chart"}"#.utf8))
    if case let .pluginsChanged(ev) = uninstallEvent {
        #expect(ev.uninstalled)
        #expect(ev.pluginId == "org-chart")
    } else {
        Issue.record("Expected uninstalled .pluginsChanged event")
    }
}

@Test func bridgeSdkAndExternalUrlPolicies() {
    let sdk = PluginBridgePolicy.generateBridgeSdkJs(pluginId: "org-chart", uiHash: "h123")
    #expect(sdk.contains("codync/bridge/v1"))
    #expect(sdk.contains("codyncBridge"))
    #expect(sdk.contains("__codyncBridgeDeliver"))
    #expect(!sdk.contains("Authorization"))
    #expect(!sdk.contains("Bearer"))

    #expect(PluginBridgePolicy.isAllowedExternalURLString("https://example.com/docs"))
    #expect(PluginBridgePolicy.isAllowedExternalURLString("mailto:team@example.com"))
    #expect(PluginBridgePolicy.isAllowedExternalURLString("tel:+15551234567"))
    #expect(!PluginBridgePolicy.isAllowedExternalURLString("javascript:alert(1)"))
    #expect(!PluginBridgePolicy.isAllowedExternalURLString("file:///etc/passwd"))
}
