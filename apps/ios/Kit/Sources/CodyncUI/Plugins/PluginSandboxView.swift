import CodyncKit
import SwiftUI

/// Container view for an L4 plugin `main-nav` tab on iOS.
/// Handles:
/// - Resolving active plugin state (`running` + online) vs graceful fallback card
/// - Mounting `PluginWebView` from `/channel`-cached static assets (offline/no blank screen)
/// - Detecting `ui.bundleHash` changes and offering a non-intrusive reload banner
/// - Surfacing `ui.notify` messages as a transient capsule toast
public struct PluginSandboxView: View {
    public let slot: PluginNavSlot
    public let onOpenBot: (BotReference) -> Void
    public let onBackToBots: () -> Void
    public let onOpenPluginSettings: (() -> Void)?

    @Environment(BotStore.self) private var store
    @Environment(\.colorScheme) private var colorScheme

    @State private var mountedHash: String?
    @State private var mountedEntry: String?
    @State private var mountedHTML: String?
    @State private var loading = false
    @State private var loadError: String?
    @State private var crashed = false
    @State private var reloadEpoch = 0
    @State private var toastMessage: String?
    @State private var toastDismissTask: Task<Void, Never>?

    public init(
        slot: PluginNavSlot,
        onOpenBot: @escaping (BotReference) -> Void,
        onBackToBots: @escaping () -> Void,
        onOpenPluginSettings: (() -> Void)? = nil
    ) {
        self.slot = slot
        self.onOpenBot = onOpenBot
        self.onBackToBots = onBackToBots
        self.onOpenPluginSettings = onOpenPluginSettings
    }

    private var currentPlugin: PluginSummary? {
        store.hostPlugins.first(where: { $0.id == slot.pluginId })
    }

    private var resolution: PluginSandboxResolution {
        PluginBridgePolicy.resolveSandboxState(
            online: store.connection == .online,
            plugin: currentPlugin,
            expectedEntry: slot.entry
        )
    }

    public var body: some View {
        VStack(spacing: 0) {
            ScreenHeader {
                EmptyView()
            } title: {
                HStack(spacing: 6) {
                    Text(slot.title)
                        .font(.body.weight(.semibold))
                        .foregroundStyle(Palette.text)
                        .lineLimit(1)
                    Text(store.hostName)
                        .font(.caption)
                        .foregroundStyle(Palette.secondary)
                        .lineLimit(1)
                }
            } trailing: {
                if case .ready = resolution {
                    IconButton("Reload", systemImage: "arrow.clockwise") {
                        reloadBundle()
                    }
                }
            }

            content
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background(Palette.background)
        .overlay(alignment: .bottom) {
            if let toastMessage {
                Text(toastMessage)
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(Palette.text)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background(Palette.bubbleAgent, in: Capsule())
                    .padding(.bottom, 16)
                    .padding(.horizontal, 16)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .animation(Motion.fade, value: toastMessage)
        .task(id: taskKey) {
            await loadActiveBundleIfNeeded()
        }
        .onChange(of: resolution) { _, newValue in
            if case .unavailable = newValue {
                // Immediately invalidate token and clear rendered HTML so WKWebView tears down cleanly.
                store.invalidatePluginToken(slot.pluginId)
                mountedHTML = nil
                mountedHash = nil
                mountedEntry = nil
                crashed = false
                loadError = nil
            }
        }
    }

    private var taskKey: String {
        let readyPart: String
        switch resolution {
        case let .ready(bundleHash, entry):
            readyPart = mountedHash == nil ? "ready:\(bundleHash):\(entry)" : "mounted:\(mountedHash ?? "")"
        case .unavailable:
            readyPart = "unavailable"
        }
        return "\(slot.computerId)::\(slot.pluginId)::\(readyPart)::\(reloadEpoch)"
    }

    @ViewBuilder
    private var content: some View {
        switch resolution {
        case let .unavailable(reason):
            unavailableCard(title: "Plugin unavailable", message: reason, showSettings: true)
        case let .ready(latestHash, _):
            if crashed {
                unavailableCard(
                    title: "Plugin view stopped",
                    message: "The embedded view encountered an unexpected error.",
                    showSettings: false,
                    canReload: true
                )
            } else if let html = mountedHTML, let activeHash = mountedHash, let activeEntry = mountedEntry {
                ZStack(alignment: .top) {
                    PluginWebView(
                        pluginId: slot.pluginId,
                        bundleHash: activeHash,
                        entry: activeEntry,
                        htmlContent: html,
                        botsRevision: store.bots.count,
                        pluginsRevision: store.hostPluginsRev,
                        colorScheme: colorScheme,
                        onOpenBot: { botId in
                            onOpenBot(BotReference(
                                accountId: store.storage.accountID,
                                computerId: store.computer.id,
                                botId: botId
                            ))
                        },
                        onNotify: { showToast($0) },
                        onCrash: {
                            crashed = true
                            store.invalidatePluginToken(slot.pluginId)
                        }
                    )
                    .id("\(slot.pluginId)::\(activeHash)::\(reloadEpoch)")

                    if PluginBridgePolicy.hasBundleUpdate(mountedHash: activeHash, latestHash: latestHash) {
                        updateBanner(latestHash: latestHash)
                            .padding(.horizontal, 12)
                            .padding(.top, 8)
                    }
                }
            } else if let loadError {
                unavailableCard(
                    title: "Could not load plugin",
                    message: loadError,
                    showSettings: false,
                    canReload: true
                )
            } else {
                VStack(spacing: 12) {
                    Spinner(size: 24)
                    Text(L10n.tr("Loading \(slot.title)…"))
                        .font(.subheadline)
                        .foregroundStyle(Palette.secondary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
    }

    private func updateBanner(latestHash: String) -> some View {
        HStack(spacing: 10) {
            Image(systemName: "arrow.triangle.2.circlepath")
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(Palette.text)
            Text(L10n.tr("New plugin UI available"))
                .font(.subheadline.weight(.medium))
                .foregroundStyle(Palette.text)
                .lineLimit(1)
            Spacer(minLength: 8)
            Button(L10n.tr("Reload")) {
                reloadBundle()
            }
            .buttonStyle(.primary)
            .controlSize(.small)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(Palette.surface, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(Palette.border)
        )
    }

    private func unavailableCard(
        title: String,
        message: String,
        showSettings: Bool,
        canReload: Bool = false
    ) -> some View {
        VStack(spacing: 14) {
            Image(systemName: slot.icon)
                .font(.system(size: 36))
                .foregroundStyle(Palette.tertiary)
            Text(L10n.tr(title))
                .font(.title3.weight(.semibold))
                .foregroundStyle(Palette.text)
            Text(L10n.tr(message))
                .font(.subheadline)
                .foregroundStyle(Palette.secondary)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 320)

            HStack(spacing: 10) {
                if canReload {
                    Button(L10n.tr("Reload")) {
                        reloadBundle()
                    }
                    .buttonStyle(.primary)
                } else if showSettings, let onOpenPluginSettings {
                    Button(L10n.tr("Open Plugin Settings")) {
                        onOpenPluginSettings()
                    }
                    .buttonStyle(.secondary)
                }
                Button(L10n.tr("Back to Bots")) {
                    onBackToBots()
                }
                .buttonStyle(canReload ? .secondary : .primary)
            }
            .padding(.top, 4)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func reloadBundle() {
        crashed = false
        loadError = nil
        mountedHash = nil
        mountedEntry = nil
        mountedHTML = nil
        store.invalidatePluginToken(slot.pluginId)
        reloadEpoch += 1
    }

    private func loadActiveBundleIfNeeded() async {
        guard case let .ready(bundleHash, entry) = resolution else { return }
        if mountedHTML != nil, mountedHash != nil, reloadEpoch >= 0 {
            // Keep mounted bundle alive unless user explicitly clicks Reload or initial mount hasn't completed.
            if mountedHash == bundleHash || mountedHTML != nil {
                return
            }
        }
        loading = true
        loadError = nil
        defer { loading = false }
        do {
            let html = try await store.loadPluginBundleHTML(
                pluginId: slot.pluginId,
                bundleHash: bundleHash,
                entry: entry
            )
            guard !Task.isCancelled else { return }
            mountedHash = bundleHash
            mountedEntry = entry
            mountedHTML = html
            crashed = false
        } catch {
            guard !Task.isCancelled else { return }
            loadError = error.localizedDescription
        }
    }

    private func showToast(_ message: String) {
        toastDismissTask?.cancel()
        toastMessage = message
        toastDismissTask = Task { @MainActor in
            try? await Task.sleep(for: .seconds(3))
            if !Task.isCancelled { toastMessage = nil }
        }
    }
}
