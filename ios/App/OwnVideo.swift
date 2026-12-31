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
    @ObservationIgnored private var notes: UIStackView?
    @ObservationIgnored private var subtitles: SubtitleButton?
    /// Shown while the first frame is loading so the screen never sits blank.
    @ObservationIgnored private var loadingOverlay: UIView?
    @ObservationIgnored private var loadingIsCompact = false
    /// The room at the top of the player, which the panel and the notes stand below.
    @ObservationIgnored private var bar: (room: UILayoutGuide, height: NSLayoutConstraint)?
    @ObservationIgnored private var topBar = VideoTopBar()
    /// Once the current runner has shown a picture, a small spinner stands for a film that waits.
    @ObservationIgnored private var hadPicture = false
    @ObservationIgnored private var wait = VideoWait()
    @ObservationIgnored private var waitSpinner: UIActivityIndicatorView?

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
        if let runner, session.presentation?.id == runner.request.id {
            tellLoading(runner, runner.controller)
            return
        }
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
        hadPicture = false
        presence = VideoPresence()
        rest = VideoRest()
        wait = VideoWait()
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
        notes = nil
        bar = nil
        subtitles?.removeFromSuperview()
        subtitles = nil
        loadingOverlay?.removeFromSuperview()
        loadingOverlay = nil
        endWaiting()
        lockScreen.clear()
        // Nothing sounds any more, and the last place and the end of the stream are still on their way.
        if isInBackground { takeTime() }
        giveTimeBackWhenSettled()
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
            loadingOverlay?.removeFromSuperview()
            loadingOverlay = nil
            endWaiting()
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
        if let overlay = controller.contentOverlayView { keepTopFree(in: overlay, controller) }
        tellLoading(runner, controller)
        tellWaiting(runner, controller)
        tellWhatIsMissing(controller)
        tellAboutCaptions(runner.note, controller)
        offerSubtitles(runner, controller)
        // As long as the player is the first responder, every menu over it brings the keyboard up.
        if controller.isFirstResponder { controller.resignFirstResponder() }
    }

    // MARK: Out of sight

    func enterBackground() {
        // Without this the app stops at once when the video is paused.
        takeTime()
        // One that was closed or failed a moment ago: the server still copies it until it hears of that.
        if runner?.failure != nil || runner == nil { giveTimeBackWhenSettled() }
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

    private func giveTimeBackWhenSettled() {
        Task {
            await session.settled()
            if runner == nil || runner?.failure != nil || !isInBackground { giveTimeBack() }
        }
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
                    // The keyboard of the search would stay over the film.
                    top.view.window?.endEditing(true)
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

    private func tellLoading(_ runner: VideoRunner, _ controller: AVPlayerViewController) {
        if !runner.loading, session.presentation?.id == runner.request.id, session.opening.picture != nil {
            hadPicture = true
        }
        let show = runner.loading && !hadPicture && runner.failure == nil && !isFloating
        guard show else {
            if let existing = loadingOverlay {
                loadingOverlay = nil
                UIView.animate(withDuration: 0.15, animations: { existing.alpha = 0 }) { _ in
                    existing.removeFromSuperview()
                }
            }
            return
        }
        guard let overlay = controller.contentOverlayView else { return }
        let compact = Self.isOnItsSide(controller)
        // The player can turn after the note was made, and the upright one has no room for its text then.
        guard loadingOverlay == nil || loadingIsCompact != compact else { return }
        let isTurned = loadingOverlay != nil
        loadingOverlay?.removeFromSuperview()
        loadingIsCompact = compact
        let pill = UIView()
        pill.backgroundColor = UIColor.black.withAlphaComponent(0.72)
        pill.layer.cornerRadius = compact ? 12 : 16
        pill.isUserInteractionEnabled = false
        pill.translatesAutoresizingMaskIntoConstraints = false

        let spinner = UIActivityIndicatorView(style: compact ? .medium : .large)
        spinner.color = .white
        spinner.startAnimating()

        let title = UILabel()
        title.text = compact ? "Opening \(runner.request.item.title)…" : runner.request.item.title
        title.font = .preferredFont(forTextStyle: compact ? .footnote : .headline)
        title.adjustsFontForContentSizeCategory = true
        title.textColor = .white
        title.textAlignment = .center
        title.numberOfLines = compact ? 1 : 2

        let stack: UIStackView
        if compact {
            stack = UIStackView(arrangedSubviews: [spinner, title])
            stack.axis = .horizontal
            stack.alignment = .center
            stack.spacing = 8
        } else {
            let subtitle = UILabel()
            subtitle.text = "Opening video…"
            subtitle.font = .preferredFont(forTextStyle: .subheadline)
            subtitle.adjustsFontForContentSizeCategory = true
            subtitle.textColor = UIColor.white.withAlphaComponent(0.78)
            subtitle.textAlignment = .center
            subtitle.numberOfLines = 0
            stack = UIStackView(arrangedSubviews: [spinner, title, subtitle])
            stack.axis = .vertical
            stack.alignment = .center
            stack.spacing = 10
        }
        stack.translatesAutoresizingMaskIntoConstraints = false
        pill.addSubview(stack)
        overlay.addSubview(pill)
        let padV: CGFloat = compact ? 10 : 20
        let padH: CGFloat = compact ? 16 : 24
        let topOffset: CGFloat = compact ? 16 : 88
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: pill.topAnchor, constant: padV),
            stack.bottomAnchor.constraint(equalTo: pill.bottomAnchor, constant: -padV),
            stack.leadingAnchor.constraint(equalTo: pill.leadingAnchor, constant: padH),
            stack.trailingAnchor.constraint(equalTo: pill.trailingAnchor, constant: -padH),
            pill.centerXAnchor.constraint(equalTo: overlay.centerXAnchor),
            pill.topAnchor.constraint(equalTo: keepTopFree(in: overlay, controller).bottomAnchor, constant: topOffset),
            pill.bottomAnchor.constraint(lessThanOrEqualTo: overlay.centerYAnchor, constant: -48),
            pill.widthAnchor.constraint(lessThanOrEqualTo: overlay.widthAnchor, multiplier: 0.8),
        ])
        loadingOverlay = pill
        if !isTurned { UIAccessibility.post(notification: .announcement, argument: "Opening \(runner.request.item.title)") }
    }

    /// AVKit hides the status bar with its buttons, and says so on its side too, where there is no bar.
    private static func showsControls(_ controller: AVPlayerViewController) -> Bool { !controller.prefersStatusBarHidden }

    /// After a jump on a slow server the old picture stands still, and without a sign the app looks frozen.
    private func tellWaiting(_ runner: VideoRunner, _ controller: AVPlayerViewController) {
        let told = wait.isTold(isWaiting: runner.loading, hadPicture: hadPicture, isOutOfSight: isFloating || isInBackground || session.asleep,
                               controlsShown: Self.showsControls(controller))
        guard told else { endWaiting(); return }
        guard waitSpinner == nil, let overlay = controller.contentOverlayView else { return }
        let spinner = UIActivityIndicatorView(style: .large)
        spinner.color = .white
        spinner.layer.shadowOpacity = 0.6
        spinner.layer.shadowRadius = 4
        spinner.layer.shadowOffset = .zero
        spinner.isUserInteractionEnabled = false
        // VoiceOver would name it at every jump.
        spinner.isAccessibilityElement = false
        spinner.translatesAutoresizingMaskIntoConstraints = false
        overlay.addSubview(spinner)
        NSLayoutConstraint.activate([
            spinner.centerXAnchor.constraint(equalTo: overlay.centerXAnchor),
            spinner.centerYAnchor.constraint(equalTo: overlay.centerYAnchor),
        ])
        spinner.startAnimating()
        waitSpinner = spinner
    }

    private func endWaiting() {
        waitSpinner?.removeFromSuperview()
        waitSpinner = nil
    }

    private func tellWhatIsMissing(_ controller: AVPlayerViewController) {
        guard note == nil, session.opening.picture != nil, let missing, let overlay = controller.contentOverlayView else { return }
        let label = addNote(over: overlay, controller)
        label.text = missing
        note = label
        UIAccessibility.post(notification: .announcement, argument: missing)
        UIView.animate(withDuration: 0.4, delay: 6, options: []) { label.alpha = 0 } completion: { _ in label.isHidden = true }
    }

    private func offerSubtitles(_ runner: VideoRunner, _ controller: AVPlayerViewController) {
        guard let rows = runner.captionRows else {
            subtitles?.isHidden = true
            return
        }
        let button = subtitles ?? SubtitleButton(over: controller.view) { [weak runner] in runner?.choose($0) }
        subtitles = button
        button.isHidden = false
        button.show(rows)
        button.follow(controlsShown: Self.showsControls(controller))
    }

    private func tellAboutCaptions(_ text: String?, _ controller: AVPlayerViewController) {
        guard captionNote?.text != text, let overlay = controller.contentOverlayView else { return }
        let label = captionNote ?? addNote(over: overlay, controller)
        captionNote = label
        label.text = text
        label.isHidden = text == nil
        if let text { UIAccessibility.post(notification: .announcement, argument: text) }
    }

    private static func isOnItsSide(_ controller: AVPlayerViewController) -> Bool {
        controller.traitCollection.verticalSizeClass == .compact || controller.view.bounds.height < 500
    }

    /// AVKit gives its overlay no safe area, and a note would stand under the Dynamic Island. That of the
    /// player is not known yet when a film begins to open. The window under it has the same.
    @discardableResult
    private func keepTopFree(in overlay: UIView, _ controller: AVPlayerViewController) -> UILayoutGuide {
        let window = controller.view.window ?? Self.top?.viewIfLoaded?.window
        let height = CGFloat(topBar.height(inset: window.map { Double($0.safeAreaInsets.top) }, isOnItsSide: Self.isOnItsSide(controller)))
        if let bar, bar.room.owningView === overlay {
            if bar.height.constant != height { bar.height.constant = height }
            return bar.room
        }
        let room = UILayoutGuide()
        overlay.addLayoutGuide(room)
        let constraint = room.heightAnchor.constraint(equalToConstant: height)
        NSLayoutConstraint.activate([room.topAnchor.constraint(equalTo: overlay.topAnchor), constraint])
        bar = (room, constraint)
        return room
    }

    /// Between the buttons at the top and those in the middle, one note under the other. The buttons at
    /// the bottom would cover them there, and so would the lines of the subtitles.
    private func addNote(over overlay: UIView, _ controller: AVPlayerViewController) -> UILabel {
        let label = UILabel()
        // Larger ones would cover the middle of the film on a small phone.
        label.font = .preferredFont(forTextStyle: .footnote, compatibleWith: UITraitCollection(
            preferredContentSizeCategory: min(overlay.traitCollection.preferredContentSizeCategory, .accessibilityMedium)))
        label.textColor = .white
        label.textAlignment = .center
        label.numberOfLines = 0
        label.shadowColor = .black
        label.shadowOffset = CGSize(width: 0, height: 1)
        let stack = notes ?? UIStackView()
        stack.addArrangedSubview(label)
        guard notes == nil else { return label }
        notes = stack
        stack.axis = .vertical
        stack.alignment = .center
        stack.spacing = 6
        stack.isUserInteractionEnabled = false
        stack.translatesAutoresizingMaskIntoConstraints = false
        overlay.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: keepTopFree(in: overlay, controller).bottomAnchor, constant: 70),
            stack.centerXAnchor.constraint(equalTo: overlay.centerXAnchor),
            stack.widthAnchor.constraint(lessThanOrEqualTo: overlay.widthAnchor, multiplier: 0.8),
        ])
        return label
    }

    func tryAgain() {
        guard let runner else { return }
        failure = nil
        hadPicture = false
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
