import CodyncKit
import SwiftUI
import UIKit
import WebKit

/// WKWebView host for L4 sandboxed plugin UIs on iOS.
/// Enforces:
/// - Virtual origin `https://<plugin-id>.plugin.codync.invalid/<bundleHash>/<entry>`
/// - Bridge SDK injected at `.atDocumentStart` for main frame only
/// - Strict validation of `isMainFrame`, origin host, `codync/bridge/v1`, and 13-method allowlist
/// - External links (`http`/`https`/`mailto`/`tel`) opened only on explicit user gesture or `ui.openLink`
/// - Zero Bridge Token exposure to web content; all `/channel` calls run natively inside `BotStore`
struct PluginWebView: UIViewRepresentable {
    let pluginId: String
    let bundleHash: String
    let entry: String
    let htmlContent: String
    let botsRevision: Int
    let pluginsRevision: Int64
    let colorScheme: ColorScheme
    @Environment(BotStore.self) private var store
    let onOpenBot: (String) -> Void
    let onNotify: (String) -> Void
    let onCrash: () -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(
            pluginId: pluginId,
            bundleHash: bundleHash,
            store: store,
            onOpenBot: onOpenBot,
            onNotify: onNotify,
            onCrash: onCrash
        )
    }

    func makeUIView(context: Context) -> WKWebView {
        let controller = WKUserContentController()
        let sdkScript = WKUserScript(
            source: PluginBridgePolicy.generateBridgeSdkJs(pluginId: pluginId, uiHash: bundleHash),
            injectionTime: .atDocumentStart,
            forMainFrameOnly: true
        )
        controller.addUserScript(sdkScript)
        controller.add(WeakScriptMessageHandler(context.coordinator), name: PluginBridgePolicy.handlerName)

        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.userContentController = controller
        config.allowsInlineMediaPlayback = true
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        let webpagePrefs = WKWebpagePreferences()
        webpagePrefs.allowsContentJavaScript = true
        config.defaultWebpagePreferences = webpagePrefs

        let webView = WKWebView(frame: .zero, configuration: config)
        webView.navigationDelegate = context.coordinator
        webView.uiDelegate = context.coordinator
        webView.isOpaque = false
        webView.backgroundColor = .clear
        webView.scrollView.backgroundColor = .clear
        #if DEBUG
        if #available(iOS 16.4, *) {
            webView.isInspectable = true
        }
        #endif

        context.coordinator.attach(webView: webView, colorScheme: colorScheme)
        context.coordinator.loadIfNeeded(
            webView: webView,
            bundleHash: bundleHash,
            entry: entry,
            htmlContent: htmlContent
        )
        return webView
    }

    func updateUIView(_ webView: WKWebView, context: Context) {
        let coord = context.coordinator
        coord.updateCallbacks(store: store, onOpenBot: onOpenBot, onNotify: onNotify, onCrash: onCrash)
        coord.loadIfNeeded(
            webView: webView,
            bundleHash: bundleHash,
            entry: entry,
            htmlContent: htmlContent
        )
        coord.notifyTopicUpdates(
            botsRevision: botsRevision,
            pluginsRevision: pluginsRevision,
            colorScheme: colorScheme
        )
    }

    static func dismantleUIView(_ webView: WKWebView, coordinator: Coordinator) {
        coordinator.teardown(webView: webView)
    }

    // MARK: - Coordinator

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandler {
        private let pluginId: String
        private var mountedHash: String
        private var store: BotStore
        private var onOpenBot: (String) -> Void
        private var onNotify: (String) -> Void
        private var onCrash: () -> Void

        private weak var webView: WKWebView?
        private var loadedKey: String?
        private var watchedTopics: Set<String> = []
        private var lastBotsRevision: Int?
        private var lastPluginsRevision: Int64?
        private var currentColorScheme: ColorScheme = .light
        private var inFlightTasks: Set<Task<Void, Never>> = []
        private var tornDown = false

        init(
            pluginId: String,
            bundleHash: String,
            store: BotStore,
            onOpenBot: @escaping (String) -> Void,
            onNotify: @escaping (String) -> Void,
            onCrash: @escaping () -> Void
        ) {
            self.pluginId = pluginId
            self.mountedHash = bundleHash
            self.store = store
            self.onOpenBot = onOpenBot
            self.onNotify = onNotify
            self.onCrash = onCrash
        }

        func attach(webView: WKWebView, colorScheme: ColorScheme) {
            self.webView = webView
            self.currentColorScheme = colorScheme
        }

        func updateCallbacks(
            store: BotStore,
            onOpenBot: @escaping (String) -> Void,
            onNotify: @escaping (String) -> Void,
            onCrash: @escaping () -> Void
        ) {
            self.store = store
            self.onOpenBot = onOpenBot
            self.onNotify = onNotify
            self.onCrash = onCrash
        }

        func loadIfNeeded(webView: WKWebView, bundleHash: String, entry: String, htmlContent: String) {
            guard !tornDown else { return }
            let key = "\(bundleHash)::\(entry)::\(htmlContent.hashValue)"
            guard key != loadedKey else { return }
            loadedKey = key
            mountedHash = bundleHash
            watchedTopics.removeAll()
            guard let baseURL = PluginBridgePolicy.sandboxFrameURL(pluginId: pluginId, bundleHash: bundleHash, entry: entry) else {
                return
            }
            webView.loadHTMLString(htmlContent, baseURL: baseURL)
        }

        func teardown(webView: WKWebView) {
            tornDown = true
            watchedTopics.removeAll()
            for task in inFlightTasks { task.cancel() }
            inFlightTasks.removeAll()
            webView.stopLoading()
            webView.navigationDelegate = nil
            webView.uiDelegate = nil
            webView.configuration.userContentController.removeScriptMessageHandler(forName: PluginBridgePolicy.handlerName)
            webView.configuration.userContentController.removeAllUserScripts()
            self.webView = nil
        }

        func notifyTopicUpdates(botsRevision: Int, pluginsRevision: Int64, colorScheme: ColorScheme) {
            guard !tornDown else { return }
            if botsRevision != lastBotsRevision {
                lastBotsRevision = botsRevision
                if watchedTopics.contains("bots") {
                    deliverEvent("bots", payload: ["rev": botsRevision])
                }
            }
            if pluginsRevision != lastPluginsRevision {
                lastPluginsRevision = pluginsRevision
                if watchedTopics.contains("plugins") {
                    deliverEvent("plugins", payload: ["rev": pluginsRevision])
                }
            }
            if colorScheme != currentColorScheme {
                currentColorScheme = colorScheme
                if watchedTopics.contains("theme") {
                    deliverEvent("theme", payload: ["resolved": resolvedTheme()])
                }
            }
        }

        // MARK: WKScriptMessageHandler

        func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
            guard !tornDown, message.name == PluginBridgePolicy.handlerName else { return }
            guard let request = PluginBridgePolicy.validateBridgeMessage(
                message.body,
                isMainFrame: message.frameInfo.isMainFrame,
                frameURL: message.frameInfo.request.url,
                expectedPluginId: pluginId
            ) else {
                return
            }
            handleBridgeRequest(request)
        }

        private func handleBridgeRequest(_ request: ValidatedBridgeRequest) {
            let params = ((try? JSONSerialization.jsonObject(with: request.paramsData)) as? [String: Any]) ?? [:]
            switch request.method {
            case "host.watch":
                guard let topic = PluginBridgePolicy.sanitizeWatchTopic(params["topic"]) else {
                    deliverError(id: request.id, status: 400, message: "Unsupported watch topic")
                    return
                }
                watchedTopics.insert(topic)
                deliverSuccess(id: request.id, result: ["ok": true, "topic": topic])
            case "host.unwatch":
                guard let topic = PluginBridgePolicy.sanitizeWatchTopic(params["topic"]) else {
                    deliverError(id: request.id, status: 400, message: "Unsupported watch topic")
                    return
                }
                watchedTopics.remove(topic)
                deliverSuccess(id: request.id, result: ["ok": true, "topic": topic])
            case "ui.getTheme":
                deliverSuccess(id: request.id, result: ["resolved": resolvedTheme()])
            case "ui.openBot":
                guard let rawBotId = params["botId"] as? String else {
                    deliverError(id: request.id, status: 400, message: "`botId` is required")
                    return
                }
                let trimmed = rawBotId.trimmingCharacters(in: .whitespacesAndNewlines)
                guard !trimmed.isEmpty else {
                    deliverError(id: request.id, status: 400, message: "`botId` is required")
                    return
                }
                onOpenBot(trimmed)
                deliverSuccess(id: request.id, result: ["ok": true])
            case "ui.openLink":
                guard let rawUrl = params["url"] as? String,
                      let url = URL(string: rawUrl.trimmingCharacters(in: .whitespacesAndNewlines)),
                      PluginBridgePolicy.isAllowedExternalURL(url)
                else {
                    deliverError(id: request.id, status: 400, message: "Only https, http, mailto, and tel links are allowed")
                    return
                }
                UIApplication.shared.open(url)
                deliverSuccess(id: request.id, result: ["ok": true])
            case "ui.notify":
                let message = (params["message"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                guard !message.isEmpty else {
                    deliverError(id: request.id, status: 400, message: "`message` is required")
                    return
                }
                onNotify(message)
                deliverSuccess(id: request.id, result: ["ok": true])
            default:
                let store = self.store
                let pluginId = self.pluginId
                let expectedHash = self.mountedHash
                var task: Task<Void, Never>?
                task = Task { @MainActor [weak self] in
                    defer {
                        if let task { self?.inFlightTasks.remove(task) }
                    }
                    do {
                        let result = try await store.executePluginBridgeCall(
                            pluginId: pluginId,
                            expectedHash: expectedHash,
                            method: request.method,
                            paramsData: request.paramsData
                        )
                        guard let self, !self.tornDown else { return }
                        self.deliverSuccess(id: request.id, result: result)
                    } catch let error as HostError {
                        guard let self, !self.tornDown else { return }
                        let status: Int
                        let msg: String
                        switch error {
                        case let .http(code, detail):
                            status = code
                            msg = detail
                        default:
                            status = 500
                            msg = error.localizedDescription
                        }
                        self.deliverError(id: request.id, status: status, message: msg)
                    } catch {
                        guard let self, !self.tornDown else { return }
                        self.deliverError(id: request.id, status: 500, message: error.localizedDescription)
                    }
                }
                if let task { inFlightTasks.insert(task) }
            }
        }

        private func resolvedTheme() -> String {
            currentColorScheme == .dark ? "dark" : "light"
        }

        private func deliverSuccess(id: String, result: Any) {
            deliverEnvelope([
                "kind": PluginBridgePolicy.messageKind,
                "apiVersion": PluginBridgePolicy.apiVersion,
                "id": id,
                "ok": true,
                "result": result,
            ])
        }

        private func deliverError(id: String, status: Int, message: String) {
            deliverEnvelope([
                "kind": PluginBridgePolicy.messageKind,
                "apiVersion": PluginBridgePolicy.apiVersion,
                "id": id,
                "ok": false,
                "error": [
                    "status": status,
                    "message": message,
                ],
            ])
        }

        private func deliverEvent(_ topic: String, payload: Any) {
            deliverEnvelope([
                "kind": PluginBridgePolicy.messageKind,
                "apiVersion": PluginBridgePolicy.apiVersion,
                "event": topic,
                "payload": payload,
            ])
        }

        private func deliverEnvelope(_ object: [String: Any]) {
            guard !tornDown, let webView,
                  JSONSerialization.isValidJSONObject(object),
                  let data = try? JSONSerialization.data(withJSONObject: object),
                  let json = String(data: data, encoding: .utf8)
            else { return }
            webView.evaluateJavaScript("window.__codyncBridgeDeliver && window.__codyncBridgeDeliver(\(json));") { _, _ in }
        }

        // MARK: WKNavigationDelegate & WKUIDelegate

        func webView(
            _ webView: WKWebView,
            decidePolicyFor navigationAction: WKNavigationAction,
            decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void
        ) {
            let url = navigationAction.request.url
            if navigationAction.targetFrame?.isMainFrame == true,
               PluginBridgePolicy.isOriginMatch(url, pluginId: pluginId),
               navigationAction.navigationType == .other
            {
                decisionHandler(.allow)
                return
            }
            if navigationAction.navigationType == .linkActivated,
               let url,
               PluginBridgePolicy.isAllowedExternalURL(url)
            {
                UIApplication.shared.open(url)
            }
            decisionHandler(.cancel)
        }

        func webView(
            _ webView: WKWebView,
            createWebViewWith configuration: WKWebViewConfiguration,
            for navigationAction: WKNavigationAction,
            windowFeatures: WKWindowFeatures
        ) -> WKWebView? {
            // Disallow popups / new webviews; open external allowed URLs in Safari when user taps a link.
            if let url = navigationAction.request.url,
               navigationAction.navigationType == .linkActivated,
               PluginBridgePolicy.isAllowedExternalURL(url)
            {
                UIApplication.shared.open(url)
            }
            return nil
        }

        func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
            guard !tornDown else { return }
            onCrash()
        }
    }
}

@MainActor
private final class WeakScriptMessageHandler: NSObject, WKScriptMessageHandler {
    private weak var target: (any WKScriptMessageHandler)?

    init(_ target: any WKScriptMessageHandler) {
        self.target = target
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        target?.userContentController(userContentController, didReceive: message)
    }
}
