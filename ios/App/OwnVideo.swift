import AVFoundation
import AVKit
import Observation
import RemoteKit
import UIKit

extension TVSession {
    /// Play, also when the stream was given back meanwhile. It opens again at its place then.
    func playAgain() {
        release()
        setAsleep(false)
        _ = pause(false)
    }
}

/// The video that plays on this phone: on the screen, in Picture in Picture and behind the locked screen.
/// `VideoRunner` plays it, as on an Apple TV. Here is what only a phone has.
@MainActor @Observable
final class OwnVideo: NSObject {
    private(set) var failure: String?

    @ObservationIgnored private let session: TVSession
    @ObservationIgnored private let lockScreen: LockScreen
    @ObservationIgnored private var runner: VideoRunner?
    @ObservationIgnored private var tasks: [Task<Void, Never>] = []
    @ObservationIgnored private var presence = VideoPresence()
    @ObservationIgnored private var rest = VideoRest()
    @ObservationIgnored private var turns = VideoTurns()
    @ObservationIgnored private var isFloating = false
    @ObservationIgnored private var isComing = false
    @ObservationIgnored private var wasPlaying = false
    @ObservationIgnored private var keptAt = Date.distantPast
    @ObservationIgnored private var time = UIBackgroundTaskIdentifier.invalid
    @ObservationIgnored private var note: UILabel?
    /// Subtitles that are loading or did not load.
    @ObservationIgnored private var captionNote: UILabel?
    /// Active subtitle line and track picker for direct-play streams with external text subtitles.
    @ObservationIgnored private var directCaptionLabel: UILabel?
    @ObservationIgnored private var directCaptionButton: UIButton?
    @ObservationIgnored private var directCaptionMenuSignature: String?

    init(session: TVSession, artwork: @escaping (String) async -> Data?) {
        self.session = session
        lockScreen = LockScreen(session: session, artwork: artwork)
        super.init()
        lockScreen.play = { [weak self] in self?.playAgain() }
        session.onPlaybackChange = { [weak self] in self?.follow() }
        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(playedToEnd), name: .AVPlayerItemDidPlayToEndTime, object: nil)
        center.addObserver(self, selector: #selector(failedToEnd), name: .AVPlayerItemFailedToPlayToEndTime, object: nil)
        center.addObserver(self, selector: #selector(interrupted), name: AVAudioSession.interruptionNotification, object: nil)
    }

    /// What the viewer will look for in vain in this video.
    var missing: String? { session.lacks.sentence }

    private var isInBackground: Bool { UIApplication.shared.applicationState == .background }

    /// Play, also when the stream was given back meanwhile. Opening it can take longer than iOS
    /// lets an app run for a button of the lock screen.
    func playAgain() {
        if isInBackground { takeTime() }
        session.playAgain()
    }

    // MARK: One video after another

    private func follow() {
        guard session.presentation?.id != runner?.request.id else { return }
        if let old = runner {
            runner = nil
            end(old)
        }
        if let request = session.presentation { begin(request) }
    }

    private func begin(_ request: TVPresentation) {
        let runner = VideoRunner(session: session, request: request)
        runner.isAway = { [weak self] in self.map { $0.isFloating || $0.isInBackground } ?? false }
        runner.answers = Loopback.answers
        runner.prepare = { player in
            // Behind the locked screen the sound goes on.
            player.audiovisualBackgroundPlaybackPolicy = .continuesIfPossible
            // An AirPlay screen would ask for the address itself, and it is good on this phone only.
            player.allowsExternalPlayback = false
        }
        let controller = runner.controller
        controller.delegate = self
        controller.canStartPictureInPictureAutomaticallyFromInline = true
        controller.updatesNowPlayingInfoCenter = false
        self.runner = runner
        failure = nil
        presence = VideoPresence()
        rest = VideoRest()
        turns = VideoTurns()
        isFloating = false
        tasks = [Task { [weak self] in await self?.play(runner) }, Task { [weak self] in await self?.watch(runner) }]
        show(controller)
    }

    private func end(_ old: VideoRunner) {
        tasks.forEach { $0.cancel() }
        tasks = []
        old.finish(.stopped)
        failure = nil
        isFloating = false
        note = nil
        captionNote = nil
        directCaptionLabel?.removeFromSuperview()
        directCaptionLabel = nil
        directCaptionButton?.removeFromSuperview()
        directCaptionButton = nil
        directCaptionMenuSignature = nil
        lockScreen.clear()
        // Nothing sounds any more, and the last place and the end of the stream are still on their way.
        if isInBackground { takeTime() }
        Task {
            await session.settled()
            if runner == nil || !isInBackground { giveTimeBack() }
        }
        takeDown(old.controller)
    }

    /// UIKit ignores a dismissal while the player is still on its way to the screen.
    private func takeDown(_ controller: UIViewController) {
        Task {
            for _ in 0..<60 where controller.isBeingPresented { try? await Task.sleep(for: .milliseconds(50)) }
            if controller.presentingViewController != nil, !controller.isBeingDismissed { controller.dismiss(animated: true) }
        }
    }

    /// Opens the stream, and opens it again after a failure, a rest or the loss of its address.
    private func play(_ runner: VideoRunner) async {
        while !Task.isCancelled, self.runner === runner {
            if turns.isDue(attempt: runner.attempt, isAsleep: session.asleep) {
                await runner.run()
            } else {
                try? await Task.sleep(for: .milliseconds(100))
            }
        }
    }

    private func watch(_ runner: VideoRunner) async {
        while !Task.isCancelled, self.runner === runner {
            look(at: runner)
            try? await Task.sleep(for: .milliseconds(250))
        }
    }

    private func look(at runner: VideoRunner) {
        let controller = runner.controller
        guard runner.failure == nil else {
            lockScreen.clear()
            // The message is below the player. So the player has to arrive first and then to go.
            guard !isComing, !controller.isBeingPresented else { return }
            guard controller.presentingViewController == nil else {
                if !controller.isBeingDismissed { controller.dismiss(animated: true) }
                return
            }
            if failure == nil {
                failure = runner.failure
                Task {
                    await session.settled()
                    if self.runner === runner, runner.failure != nil { giveTimeBack() }
                }
            }
            return
        }
        let shown = controller.presentingViewController != nil && !controller.isBeingDismissed
        let moving = isComing || controller.isBeingPresented || controller.isBeingDismissed
        if presence.isClosed(isShown: shown, isMoving: moving, isFloating: isFloating) {
            runner.finish(.stopped)
            return
        }
        let now = session.standing
        let playing = now.status == .playing
        if playing != wasPlaying || (playing && -keptAt.timeIntervalSinceNow > 5) {
            keptAt = Date()
            session.keepPlace(playing: playing)
        }
        wasPlaying = playing
        rests(runner, isPaused: now.status == .paused, isOpening: now.status == .opening)
        lockScreen.show(now, session.presentation?.item)
        tellWhatIsMissing(controller)
        tellAboutCaptions(runner.note, controller)
        showDirectCaptions(runner, controller)
    }

    // MARK: Out of sight

    func enterBackground() {
        // Without this the app stops at once when the video is paused. One that failed needs nothing.
        if let runner, runner.failure == nil { takeTime() }
    }

    func enterForeground() {
        giveTimeBack()
        rest = VideoRest()
        session.setAsleep(false)
    }

    private func rests(_ runner: VideoRunner, isPaused: Bool, isOpening: Bool) {
        guard isInBackground else { return }
        switch VideoErrand(isPaused: isPaused, isOpening: isOpening, isAsleep: session.asleep) {
        case .takesTime: takeTime()
        case .givesItBack: giveTimeBack()
        case .finishes: break
        }
        guard rest.isDue(inBackground: true, isFloating: isFloating, isPaused: isPaused) else { return }
        session.setAsleep(true)
        turns.rested()
        runner.fellAsleep()
        Task {
            // The place and the end of the stream are on their way to the core. Play can come meanwhile,
            // and then the time is for that.
            await session.settled()
            if session.asleep { giveTimeBack() }
        }
    }

    private func takeTime() {
        guard time == .invalid else { return }
        time = UIApplication.shared.beginBackgroundTask(withName: "Video") { [weak self] in self?.giveTimeBack() }
    }

    private func giveTimeBack() {
        guard time != .invalid else { return }
        UIApplication.shared.endBackgroundTask(time)
        time = .invalid
    }

    @objc private func interrupted(_ note: Notification) {
        let info = note.userInfo
        let kind = (info?[AVAudioSessionInterruptionTypeKey] as? UInt).flatMap(AVAudioSession.InterruptionType.init(rawValue:))
        let options = AVAudioSession.InterruptionOptions(rawValue: info?[AVAudioSessionInterruptionOptionKey] as? UInt ?? 0)
        // It is paused by the system when a call comes. What it did before that decides.
        guard kind == .ended, options.contains(.shouldResume), pausedByCall else {
            if kind == .began { pausedByCall = wasPlaying }
            return
        }
        pausedByCall = false
        playAgain()
    }
    @ObservationIgnored private var pausedByCall = false

    @objc private func playedToEnd(_ note: Notification) { runner?.playedToEnd(note.object as? AVPlayerItem) }

    @objc private func failedToEnd(_ note: Notification) {
        runner?.failedToPlayToEnd(note.object as? AVPlayerItem, note.userInfo?[AVPlayerItemFailedToPlayToEndTimeErrorKey] as? Error)
    }

    // MARK: On the screen

    /// `done` hears whether the player is on the screen.
    private func show(_ controller: AVPlayerViewController, then done: @escaping (Bool) -> Void = { _ in }) {
        isComing = true
        Task {
            defer {
                isComing = false
                done(runner?.controller === controller && controller.presentingViewController != nil && !controller.isBeingDismissed)
            }
            var looks = 0
            while looks < 100 {
                guard let runner, runner.controller === controller, runner.failure == nil else { return }
                if controller.presentingViewController != nil {
                    if !controller.isBeingPresented { return }
                } else if let top = Self.top, !(top is AVPlayerViewController), !top.isBeingPresented, !top.isBeingDismissed,
                          top.transitionCoordinator == nil {
                    // A sheet that is just closing cannot present anything, nor can the player of the film before.
                    top.present(controller, animated: true)
                }
                if !isInBackground { looks += 1 }
                try? await Task.sleep(for: .milliseconds(50))
            }
            // It would play on where nobody can see or close it.
            if controller.presentingViewController == nil, !isFloating, let runner, runner.controller === controller { runner.finish(.stopped) }
        }
    }

    private static var top: UIViewController? {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        var top = scenes.flatMap(\.windows).first(where: \.isKeyWindow)?.rootViewController
        while let next = top?.presentedViewController { top = next }
        return top
    }

    private func tellWhatIsMissing(_ controller: AVPlayerViewController) {
        guard note == nil, session.opening.picture != nil, let missing, let overlay = controller.contentOverlayView else { return }
        let label = Self.label(over: overlay)
        label.text = missing
        label.bottomAnchor.constraint(equalTo: overlay.safeAreaLayoutGuide.bottomAnchor, constant: -90).isActive = true
        note = label
        UIAccessibility.post(notification: .announcement, argument: missing)
        UIView.animate(withDuration: 0.4, delay: 6, options: []) { label.alpha = 0 }
    }

    /// Below the buttons at the top: the lines themselves come at the bottom.
    private func tellAboutCaptions(_ text: String?, _ controller: AVPlayerViewController) {
        guard captionNote?.text != text, let overlay = controller.contentOverlayView else { return }
        let label = captionNote ?? Self.label(over: overlay)
        if captionNote == nil {
            label.topAnchor.constraint(equalTo: overlay.safeAreaLayoutGuide.topAnchor, constant: 70).isActive = true
            captionNote = label
        }
        label.text = text
        if let text { UIAccessibility.post(notification: .announcement, argument: text) }
    }

    private func showDirectCaptions(_ runner: VideoRunner, _ controller: AVPlayerViewController) {
        let tracks = runner.directSubtitleTracks
        if tracks.isEmpty || isFloating || runner.failure != nil {
            directCaptionButton?.removeFromSuperview()
            directCaptionButton = nil
            directCaptionMenuSignature = nil
        } else {
            let signature = "\(runner.selectedDirectSubtitle ?? -1):" + tracks.map(\.name).joined(separator: "|")
            if directCaptionButton == nil || directCaptionMenuSignature != signature {
                directCaptionMenuSignature = signature
                let button = directCaptionButton ?? {
                    var config = UIButton.Configuration.filled()
                    config.baseBackgroundColor = UIColor.black.withAlphaComponent(0.55)
                    config.baseForegroundColor = .white
                    config.image = UIImage(systemName: "captions.bubble")
                    config.cornerStyle = .capsule
                    config.contentInsets = NSDirectionalEdgeInsets(top: 8, leading: 10, bottom: 8, trailing: 10)
                    let btn = UIButton(configuration: config)
                    btn.showsMenuAsPrimaryAction = true
                    btn.accessibilityLabel = "Subtitles"
                    btn.translatesAutoresizingMaskIntoConstraints = false
                    controller.view.addSubview(btn)
                    NSLayoutConstraint.activate([
                        btn.topAnchor.constraint(equalTo: controller.view.safeAreaLayoutGuide.topAnchor, constant: 56),
                        btn.trailingAnchor.constraint(equalTo: controller.view.safeAreaLayoutGuide.trailingAnchor, constant: -16),
                    ])
                    return btn
                }()
                var rows: [UIAction] = [
                    UIAction(title: "Off", state: runner.selectedDirectSubtitle == nil ? .on : .off) { [weak runner] _ in
                        runner?.selectDirectSubtitle(nil)
                    }
                ]
                for track in tracks {
                    rows.append(UIAction(title: track.name, state: runner.selectedDirectSubtitle == track.index ? .on : .off) { [weak runner] _ in
                        runner?.selectDirectSubtitle(track.index)
                    })
                }
                button.menu = UIMenu(title: "Subtitles", options: .singleSelection, children: rows)
                directCaptionButton = button
            }
        }
        guard let overlay = controller.contentOverlayView else { return }
        let text = isFloating ? nil : runner.directSubtitleText
        if let text, !text.isEmpty {
            let label = directCaptionLabel ?? {
                let lbl = UILabel()
                lbl.font = .preferredFont(forTextStyle: .title3)
                lbl.adjustsFontForContentSizeCategory = true
                lbl.textColor = .white
                lbl.backgroundColor = UIColor.black.withAlphaComponent(0.65)
                lbl.layer.cornerRadius = 6
                lbl.layer.masksToBounds = true
                lbl.textAlignment = .center
                lbl.numberOfLines = 0
                lbl.translatesAutoresizingMaskIntoConstraints = false
                overlay.addSubview(lbl)
                NSLayoutConstraint.activate([
                    lbl.centerXAnchor.constraint(equalTo: overlay.centerXAnchor),
                    lbl.bottomAnchor.constraint(equalTo: overlay.safeAreaLayoutGuide.bottomAnchor, constant: -40),
                    lbl.widthAnchor.constraint(lessThanOrEqualTo: overlay.widthAnchor, multiplier: 0.88),
                ])
                return lbl
            }()
            if label.text != text { label.text = " \(text) " }
            label.isHidden = false
            directCaptionLabel = label
        } else {
            directCaptionLabel?.isHidden = true
        }
    }

    private static func label(over overlay: UIView) -> UILabel {
        let label = UILabel()
        label.font = .preferredFont(forTextStyle: .footnote)
        label.textColor = .white
        label.textAlignment = .center
        label.numberOfLines = 0
        label.shadowColor = .black
        label.shadowOffset = CGSize(width: 0, height: 1)
        label.translatesAutoresizingMaskIntoConstraints = false
        overlay.addSubview(label)
        NSLayoutConstraint.activate([
            label.centerXAnchor.constraint(equalTo: overlay.centerXAnchor),
            label.widthAnchor.constraint(lessThanOrEqualTo: overlay.widthAnchor, multiplier: 0.8),
        ])
        return label
    }

    func tryAgain() {
        guard let runner else { return }
        failure = nil
        presence = VideoPresence()
        runner.tryAgain()
        show(runner.controller)
    }

    func giveUp() { runner?.finish(.stopped) }
}

extension OwnVideo: AVPlayerViewControllerDelegate {
    func playerViewControllerWillStartPictureInPicture(_ controller: AVPlayerViewController) {
        if controller === runner?.controller { isFloating = true }
    }

    func playerViewController(_ controller: AVPlayerViewController, failedToStartPictureInPictureWithError error: Error) {
        if controller === runner?.controller { isFloating = false }
    }

    func playerViewControllerDidStopPictureInPicture(_ controller: AVPlayerViewController) {
        if controller === runner?.controller { isFloating = false }
    }

    func playerViewController(_ controller: AVPlayerViewController,
                              restoreUserInterfaceForPictureInPictureStopWithCompletionHandler done: @escaping (Bool) -> Void) {
        guard controller === runner?.controller else { done(false); return }
        show(controller, then: done)
    }
}

/// Whether the core's server on this phone still listens. iOS can take its socket while the app is suspended.
enum Loopback {
    static func answers(_ url: URL) -> Bool {
        guard let port = url.port.flatMap(UInt16.init(exactly:)) else { return false }
        let file = socket(AF_INET, SOCK_STREAM, 0)
        guard file >= 0 else { return false }
        defer { close(file) }
        var address = sockaddr_in()
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = port.bigEndian
        address.sin_addr.s_addr = inet_addr("127.0.0.1")
        return withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(file, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) == 0 }
        }
    }
}
