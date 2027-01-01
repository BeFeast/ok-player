import AVFoundation
import AVKit

/// AVKit owns focus and the Siri Remote. The core owns the marks for this stream.
@MainActor
final class IntroAction {
    /// The button on the screen, for a phone, and its id when it has gone.
    static var onOffer: (TVSkipIntro) -> Void = { _ in }
    static var onWithdraw: (String) -> Void = { _ in }

    private let controller: AVPlayerViewController
    private let player: AVPlayer
    private let location: String
    private var offered: UUID?
    /// The id by which a phone knows it.
    private var told: String?
    private var jumps: NSObjectProtocol?

    init(_ controller: AVPlayerViewController, _ player: AVPlayer, _ stream: URL) {
        self.controller = controller
        self.player = player
        location = stream.absoluteString
        jumps = NotificationCenter.default.addObserver(
            forName: AVPlayerItem.timeJumpedNotification, object: player.currentItem, queue: .main
        ) { [weak self] _ in
            Task { @MainActor in
                #if OKP_INTRO_TEST && targetEnvironment(simulator)
                if let self { introSample("jump", self.player) }
                #endif
                self?.refresh()
            }
        }
    }

    func stop() {
        if let jumps { NotificationCenter.default.removeObserver(jumps) }
        jumps = nil
        dismiss()
    }

    private func destination(pressed: Bool) -> Double? {
        guard controller.player === player, let item = player.currentItem else { return nil }
        let length = item.duration.seconds
        let target = location.withCString {
            okp_jellyfin_skip_intro($0, player.currentTime().seconds, length.isFinite ? length : 0, pressed)
        }
        return target >= 0 ? target : nil
    }

    func refresh() {
        guard jumps != nil, destination(pressed: false) != nil else { return dismiss() }
        // Replacing the action on every clock tick would also reset its focus.
        guard offered == nil else { return }
        let id = UUID()
        #if OKP_INTRO_TEST && targetEnvironment(simulator)
        introSample("offer", player)
        #endif
        offered = id
        controller.contextualActions = [UIAction(title: "Skip intro") { [weak self] _ in _ = self?.press(id) }]
        let button = TVSkipIntro { [weak self] in self?.press(id) ?? false }
        told = button.id
        Self.onOffer(button)
    }

    /// From the Siri Remote or from a phone. Whether it was still there.
    private func press(_ id: UUID) -> Bool {
        guard offered == id else { return false }
        dismiss()
        guard let end = destination(pressed: true) else { return false }
        player.seek(to: CMTime(seconds: end, preferredTimescale: 600), toleranceBefore: .zero, toleranceAfter: .zero)
        return true
    }

    private func dismiss() {
        guard offered != nil else { return }
        offered = nil
        told.map(Self.onWithdraw)
        told = nil
        if controller.player === player { controller.contextualActions = [] }
    }
}

#if OKP_INTRO_TEST && targetEnvironment(simulator)
/// A snapshot of the UI can miss a one-frame offer. Report only the synthetic movie clock.
@MainActor
func introSample(_ event: String, _ player: AVPlayer) {
    let env = ProcessInfo.processInfo.environment
    guard let port = env["OKP_INTRO_PORT"].flatMap(UInt16.init),
          let url = URL(string: "http://127.0.0.1:\(port)/__sample/\(event)/\(player.currentTime().seconds)") else { return }
    URLSession.shared.dataTask(with: url).resume()
}
#endif
