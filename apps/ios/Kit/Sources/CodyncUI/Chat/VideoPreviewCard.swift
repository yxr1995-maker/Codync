import AVFoundation
import CodyncKit
import SwiftUI
import UIKit

/// A small video a bot shared: the user loads it with a tap, then AVFoundation plays a local copy with
/// the app's own controls. The bytes are fetched only for that tap, never when a chat opens.
struct VideoPreviewCard: View {
    let entry: Entry
    let file: SharedFile
    let menu: MessageMenu

    @Environment(BotStore.self) private var model
    @State private var player = VideoPlayer()
    @State private var loaded = false

    var body: some View {
        let downloadState = model.fileDownloads.states[file.id]
        let caption = FileDownloadCard.detail(downloadState, size: file.size)
        VStack(alignment: .leading, spacing: 12) {
            if loaded {
                VideoPlayerView(player: player.avPlayer)
                    .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .frame(height: 200)
                HStack(spacing: 12) {
                    Button { player.play() } label: {
                        Image(systemName: "play.circle").font(.system(size: 26))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(Text(verbatim: L10n.tr("Play")))
                    Button { player.pause() } label: {
                        Image(systemName: "pause.circle").font(.system(size: 26))
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(Text(verbatim: L10n.tr("Pause")))
                    // Both a tap and a swipe move the playhead; VoiceOver reads it as an adjustable control.
                    GeometryReader { proxy in
                        Capsule().fill(Palette.tertiary).overlay(alignment: .leading) {
                            Capsule().fill(Palette.text).frame(width: proxy.size.width * player.fraction)
                        }
                        .frame(height: 4).frame(maxHeight: .infinity)
                        .contentShape(Rectangle())
                        .gesture(DragGesture(minimumDistance: 0).onChanged { drag in
                            player.seek(to: Double(drag.location.x / max(proxy.size.width, 1)))
                        })
                    }
                    .frame(height: 32)
                    .accessibilityLabel(Text(verbatim: L10n.tr("Time")))
                    .accessibilityAdjustableAction { direction in
                        player.seek(to: Double(player.fraction) + (direction == .increment ? 0.05 : -0.05))
                    }
                }
            } else {
                ZStack {
                    RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Palette.bubbleUser)
                    if player.loading {
                        ProgressView().controlSize(.small)
                    } else {
                        Button { Task { await load() } } label: {
                            Image(systemName: "play.circle.fill").font(.system(size: 40)).foregroundStyle(Palette.text)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(Text(verbatim: L10n.tr("Play")))
                    }
                }
                .frame(height: 160)
            }
            HStack(spacing: 12) {
                Image(systemName: "film").font(.system(size: 24)).foregroundStyle(Palette.secondary).frame(width: 24)
                VStack(alignment: .leading, spacing: 3) {
                    Text(file.name).font(.subheadline.weight(.semibold)).foregroundStyle(Palette.text).lineLimit(2)
                    Text(player.failed ? L10n.tr("Couldn't play. Tap to retry.") : caption)
                        .font(.caption2).foregroundStyle(player.failed ? Palette.danger : Palette.secondary)
                }
                Spacer(minLength: 0)
                Button(action: self.download) {
                    Image(systemName: FileDownloadCard.symbol(downloadState)).font(.system(size: 20)).frame(width: 44, height: 44).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(Text(verbatim: L10n.tr(FileDownloadCard.action(downloadState)) + " " + file.name))
            }
        }
        .padding(14)
        .background(Palette.bubbleAgent, in: RoundedRectangle(cornerRadius: 16))
        .contextActions(reactions: menu.reactions) { menu.items(copy: menu.textCopy) }
        .onDisappear { player.stop(); loaded = false }
    }

    private func download() {
        Motion.animate { model.fileDownloads.toggle(client: model.client, entryId: entry.id, botId: entry.botId, file: file) }
    }

    /// One tap fetches the whole verified file; an old fetch finishing after this card went away is discarded.
    private func load() async {
        guard !player.loading else { return }
        let started = player.generation
        player.begin()
        guard let data = await model.sharedFileData(file, entryId: entry.id) else {
            guard player.generation == started else { return }
            player.fail()
            Analytics.shared.capture(.chatVideoPreviewPlayed(.load))
            return
        }
        guard player.generation == started else { return }
        do {
            try player.load(data, name: file.name)
            loaded = true
        } catch {
            player.fail()
            Analytics.shared.capture(.chatVideoPreviewPlayed(.load))
        }
    }
}

/// One card's player: it owns the AVPlayer, its temporary file and its playback observers, and reports the
/// played event on the first real playback observation, not on the tap or the download.
@MainActor
@Observable
final class VideoPlayer {
    private(set) var avPlayer = AVPlayer()
    private(set) var loading = false
    private(set) var failed = false
    private(set) var generation = 0
    private(set) var fraction: CGFloat = 0
    private var temporary: URL?
    private var status: NSKeyValueObservation?
    private var playing: NSKeyValueObservation?
    private var timeObserver: Any?
    private var endObserver: (any NSObjectProtocol)?
    private var reported = false

    func begin() {
        loading = true
        failed = false
    }

    func fail() {
        loading = false
        failed = true
    }

    func load(_ data: Data, name: String) throws {
        stop()
        let ext = (name as NSString).pathExtension
        let url = FileManager.default.temporaryDirectory
            .appending(path: "\(UUID().uuidString)\(ext.isEmpty ? "" : "." + ext)")
        try data.write(to: url, options: .atomic)
        temporary = url
        let item = AVPlayerItem(url: url)
        avPlayer.replaceCurrentItem(with: item)
        reported = false
        loading = false
        observe(item)
    }

    /// The app owns play/pause/seek controls; nothing starts on load, and leaving the card tears the player down.
    func pause() { avPlayer.pause() }
    func play() { avPlayer.play() }
    func seek(to fraction: Double) {
        let item = avPlayer.currentItem
        guard let item, item.duration.isValid, item.duration.seconds > 0 else { return }
        let seconds = min(max(fraction, 0), 1) * item.duration.seconds
        avPlayer.seek(to: CMTime(seconds: seconds, preferredTimescale: item.duration.timescale))
        self.fraction = CGFloat(fraction)
    }

    func stop() {
        generation += 1
        playing?.invalidate()
        status?.invalidate()
        if let timeObserver { avPlayer.removeTimeObserver(timeObserver) }
        if let endObserver { NotificationCenter.default.removeObserver(endObserver) }
        playing = nil
        status = nil
        timeObserver = nil
        endObserver = nil
        avPlayer.pause()
        avPlayer.replaceCurrentItem(with: nil)
        if let temporary { try? FileManager.default.removeItem(at: temporary) }
        temporary = nil
        loading = false
        fraction = 0
    }

    private func observe(_ item: AVPlayerItem) {
        let observedGeneration = generation
        playing = avPlayer.observe(\.timeControlStatus, options: [.new]) { [weak self] _, _ in
            Task { @MainActor [weak self] in
                guard let self, self.generation == observedGeneration,
                      self.avPlayer.timeControlStatus == .playing, !self.reported else { return }
                self.reported = true
                Analytics.shared.capture(.chatVideoPreviewPlayed(nil))
            }
        }
        status = item.observe(\.status, options: [.new]) { [weak self] _, _ in
            Task { @MainActor [weak self] in
                guard let self, self.generation == observedGeneration,
                      self.avPlayer.currentItem?.status == .failed else { return }
                self.failed = true
                Analytics.shared.capture(.chatVideoPreviewPlayed(.playback))
            }
        }
        timeObserver = avPlayer.addPeriodicTimeObserver(forInterval: CMTime(seconds: 0.25, preferredTimescale: 600),
                                                       queue: .main) { [weak self] time in
            Task { @MainActor [weak self] in
                guard let self, self.generation == observedGeneration,
                      let duration = self.avPlayer.currentItem?.duration,
                      duration.seconds.isFinite, duration.seconds > 0, time.seconds.isFinite else { return }
                self.fraction = CGFloat(min(max(time.seconds / duration.seconds, 0), 1))
            }
        }
        endObserver = NotificationCenter.default.addObserver(forName: .AVPlayerItemDidPlayToEndTime, object: item, queue: .main) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, self.generation == observedGeneration else { return }
                self.avPlayer.seek(to: .zero)
                self.fraction = 0
            }
        }
    }

    isolated deinit {
        playing?.invalidate()
        status?.invalidate()
        if let timeObserver { avPlayer.removeTimeObserver(timeObserver) }
        if let endObserver { NotificationCenter.default.removeObserver(endObserver) }
        avPlayer.pause()
        avPlayer.replaceCurrentItem(with: nil)
        if let temporary { try? FileManager.default.removeItem(at: temporary) }
    }
}

/// AVFoundation's layer: the view shows frames; `VideoPreviewCard` supplies SwiftUI play/pause/seek controls.
struct VideoPlayerView: UIViewRepresentable {
    let player: AVPlayer

    func makeUIView(context: Context) -> PlayerView { PlayerView(player: player) }
    func updateUIView(_ view: PlayerView, context: Context) {}

    final class PlayerView: UIView {
        override static var layerClass: AnyClass { AVPlayerLayer.self }
        init(player: AVPlayer) {
            super.init(frame: .zero)
            guard let layer = layer as? AVPlayerLayer else { return }
            layer.player = player
            layer.videoGravity = .resizeAspect
        }
        @available(*, unavailable) required init?(coder: NSCoder) { fatalError("made in code") }
    }

    static func dismantleUIView(_ view: PlayerView, coordinator: ()) {
        (view.layer as? AVPlayerLayer)?.player = nil
    }
}
