import AVFoundation
import AVKit
#if os(tvOS)
import CoreImage
#endif
import Observation

/// What a phone reads and moves. AVKit keeps owning the picture and the Siri Remote.
@MainActor
private final class PlayerTransport: TVTransport {
    private let player: AVPlayer
    private var target: Double?
    private var seeks = 0

    init(_ player: AVPlayer, from start: Double) {
        self.player = player
        target = start > 0 ? start : nil
    }

    var position: Double {
        let now = player.currentTime().seconds
        return target ?? (now.isFinite ? max(0, now) : 0)
    }
    var duration: Double? {
        player.currentItem.map(\.duration.seconds).flatMap { $0.isFinite && $0 > 0 ? $0 : nil }
    }
    var paused: Bool { player.timeControlStatus == .paused }
    private(set) var pausedByViewer = false
    func setPaused(_ paused: Bool) {
        pausedByViewer = paused
        paused ? player.pause() : player.play()
    }
    func seek(to seconds: Double) {
        // Now, not when the task runs: the phone's reply already shows it.
        let mine = aim(at: seconds)
        Task { await move(to: seconds, mine) }
    }

    /// The stream itself opens at the resume point. Until then that is the position.
    func opened() { if seeks == 0 { target = nil } }

    private func aim(at seconds: Double) -> Int {
        target = seconds
        seeks += 1
        return seeks
    }

    private func move(to seconds: Double, _ mine: Int) async {
        let margin = CMTime(seconds: 1, preferredTimescale: 600)
        _ = await player.seek(to: CMTime(seconds: seconds, preferredTimescale: 600),
                              toleranceBefore: margin, toleranceAfter: margin)
        // A newer seek keeps its own target.
        if mine == seeks { target = nil }
    }
}

#if os(tvOS)
/// AVKit reports selections and the transport bar, but not a dismissal of
/// just its subtitle menu. Keep the native menu and refresh on user interaction.
@MainActor
private final class CaptionInteraction: NSObject, AVPlayerViewControllerDelegate {
    var requested = false
    var selected = false
    private var sawHiddenBar = false

    func playerViewController(_ playerViewController: AVPlayerViewController,
                              didSelect option: AVMediaSelectionOption?, in group: AVMediaSelectionGroup) {
        if option?.hasMediaCharacteristic(.legible) == true { selected = true }
    }

    func playerViewController(_ playerViewController: AVPlayerViewController,
                              willTransitionToVisibilityOfTransportBar visible: Bool,
                              with coordinator: AVPlayerViewControllerAnimationCoordinator) {
        if !visible { sawHiddenBar = true }
        if visible && sawHiddenBar { requested = true }
    }
}
#endif

/// The subtitles of a video that has two of one language: every track by the name of the core.
/// It stands in for the menu of AVKit, which leaves the second one out.
@MainActor
private final class CaptionMenu {
    #if os(tvOS)
    private let item: AVPlayerItem
    private let group: AVMediaSelectionGroup
    private let names: [String]
    private let controller: AVPlayerViewController
    private let isShown: () -> Bool
    private let keep: (TVSubtitleChoice) -> Void
    /// The place of the track that the viewer chose, or none for Off. Nil: the device decides.
    private var wanted: Int??
    private var marked: Int??
    private var loadingTrack: Int?
    private var changes: NSObjectProtocol?
    #endif

    /// Nil: the menu of AVKit has them all. `keep` hears every choice of the viewer. `isShown`: there
    /// is a picture.
    init?(_ item: AVPlayerItem, _ group: AVMediaSelectionGroup, _ names: [String], on controller: AVPlayerViewController,
          kept: TVSubtitleChoice?, isShown: @escaping () -> Bool, keep: @escaping (TVSubtitleChoice) -> Void) {
        #if os(tvOS)
        let isOwn = TVCaptionMenu.isOwn(group.options.map { ($0.extendedLanguageTag, Self.isForced($0)) })
        // Without a language to offer AVKit takes its button away.
        controller.allowedSubtitleOptionLanguages = isOwn ? [] : nil
        guard isOwn else { return nil }
        (self.item, self.group, self.names, self.controller) = (item, group, names, controller)
        (self.isShown, self.keep) = (isShown, keep)
        switch kept {
        case .off: wanted = .some(nil)
        case .track(let name): wanted = names.firstIndex(of: name).map { .some($0) }
        // Pictures are offered only where the film has no text, and then this menu is not made.
        case .picture, nil: break
        }
        let changed = AVPlayerItem.mediaSelectionDidChangeNotification
        changes = NotificationCenter.default.addObserver(forName: changed, object: item, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.look() }
        }
        look()
        #else
        return nil
        #endif
    }

    #if os(tvOS)
    deinit { changes.map(NotificationCenter.default.removeObserver) }
    #endif

    func showLoading(on track: Int?) {
        #if os(tvOS)
        guard track != loadingTrack else { return }
        loadingTrack = track
        marked = nil
        look()
        #endif
    }

    /// AVKit chooses by the settings of the device just after a video has opened, also over a choice
    /// of the viewer. That one comes back at once, but not before the picture: AVPlayer would begin
    /// again some segments earlier, and with a slow encoder the picture comes seconds later.
    func look() {
        #if os(tvOS)
        var on = item.currentMediaSelection.selectedMediaOption(in: group).flatMap { group.options.firstIndex(of: $0) }
        if let wanted, wanted != on {
            if isShown() { item.select(wanted.map { group.options[$0] }, in: group) }
            on = wanted
        }
        let chosen = on.flatMap { Self.isForced(group.options[$0]) ? nil : $0 }
        guard marked != .some(chosen) else { return }
        marked = .some(chosen)
        var rows = [row("Off", nil, isOn: chosen == nil)]
        for (at, option) in group.options.enumerated() where !Self.isForced(option) {
            let loading = at == chosen && at == loadingTrack
            let title = loading ? names[at] + " · Loading…" : names[at]
            rows.append(row(title, at, isOn: at == chosen))
        }
        let image = UIImage(systemName: "captions.bubble")
        controller.transportBarCustomMenuItems = [UIMenu(title: "Subtitles", image: image, options: .singleSelection, children: rows)]
        #endif
    }

    #if os(tvOS)
    private func row(_ title: String, _ at: Int?, isOn: Bool) -> UIAction {
        UIAction(title: title, state: isOn ? .on : .off) { [weak self] _ in
            guard let self else { return }
            wanted = .some(at)
            (controller.delegate as? CaptionInteraction)?.selected = at != nil
            keep(at.map { self.names[$0] }.map(TVSubtitleChoice.track) ?? .off)
            look()
        }
    }

    private static func isForced(_ option: AVMediaSelectionOption) -> Bool {
        option.hasMediaCharacteristic(.containsOnlyForcedSubtitles)
    }
    #endif
}

/// Plays one video of the session: asks for its stream, feeds the player, watches over it and gives
/// the stream back. The screen shows `controller` and what is published here.
@MainActor @Observable
final class VideoRunner {
    let session: TVSession
    let request: TVPresentation
    /// Made when it is first shown: SwiftUI can make a runner that it then throws away.
    @ObservationIgnored private(set) lazy var controller = AVPlayerViewController()
    /// Another number, another `controller`.
    private(set) var screen = 0
    @ObservationIgnored private var screenIsUsed = false

    private(set) var failure: String?
    private(set) var loading = true
    private(set) var attempt = 0
    /// What to tell about the subtitles. The film goes on under it.
    private(set) var note: String?
    /// The subtitles to choose from on a phone. Nil: there are none, or it is not known yet.
    private(set) var captionRows: TVCaptionRows?
    /// From the menu of the phone, until `watchCaptions` takes it.
    @ObservationIgnored private var asked: TVSubtitleChoice?
    @ObservationIgnored private var audioActive = false
    /// Copying this video has failed. The server encodes it instead.
    @ObservationIgnored private var safe = false

    // What a phone does differently. An Apple TV leaves all three as they are.

    /// The picture is out of sight on purpose, and the video goes on.
    @ObservationIgnored var isAway: () -> Bool = { false }
    /// A new player, before it plays.
    @ObservationIgnored var prepare: (AVPlayer) -> Void = { _ in }
    /// Whether the address still answers after a pause in which the app may have been suspended.
    @ObservationIgnored var answers: ((URL) -> Bool)?

    init(session: TVSession, request: TVPresentation) {
        self.session = session
        self.request = request
    }

    /// The menu of a phone. Choosing the track that is on asks for its text again.
    func choose(_ choice: TVSubtitleChoice) {
        guard captionRows != nil else { return }
        asked = choice
        if case .track(let name) = choice { captionRows?.chosen = name } else { captionRows?.chosen = nil }
        captionRows?.loading = false
        captionRows?.failed = false
        captionRows?.silent = false
    }

    func tryAgain() {
        session.release()
        failure = nil
        safe = false
        loading = true
        attempt += 1
    }

    #if os(tvOS)
    @ObservationIgnored private var sample: Task<Void, Never>?
    @ObservationIgnored private var sampledAt: Double?
    private var still: (image: CGImage, policy: Int, position: Double)?
    private var restoring = false

    var returnFrame: (image: CGImage, position: Double)? {
        guard restoring, let still, session.allowsReturnFrame(request, policy: still.policy) else { return nil }
        return (still.image, still.position)
    }

    func forgetFrame() {
        sample?.cancel()
        sample = nil
        sampledAt = nil
        still = nil
        restoring = false
    }

    /// Take one sample on pause or while leaving. Never leave a video output attached during play.
    func sampleFrame(leaving: Bool) {
        guard !restoring, controller.isReadyForDisplay, let player = controller.player,
              let item = player.currentItem, item.status == .readyToPlay,
              session.allowsReturnFrame(request, policy: session.policies) else { return }
        let position = player.currentTime().seconds
        guard position.isFinite, position >= 0,
              sampledAt.map({ abs($0 - position) > 0.1 }) ?? true else { return }
        forgetFrame()
        sampledAt = position
        let policy = session.policies
        sample = Task { [weak self] in
            guard !Task.isCancelled else { return }
            let output = AVPlayerItemVideoOutput(pixelBufferAttributes: nil)
            item.add(output)
            var source: CIImage?
            // Bound the wait for a paused decoder. Backgrounding never waits on this task.
            for _ in 0..<10 {
                let time = player.currentTime()
                guard !Task.isCancelled, player.currentItem === item,
                      leaving || player.timeControlStatus == .paused else { break }
                if output.hasNewPixelBuffer(forItemTime: time),
                   let pixel = output.copyPixelBuffer(forItemTime: time, itemTimeForDisplay: nil) {
                    source = CIImage(cvPixelBuffer: pixel)
                    break
                }
                try? await Task.sleep(for: .milliseconds(12))
            }
            item.remove(output)
            guard let source, !Task.isCancelled else { return }
            let frame = await Task.detached(priority: .userInitiated) {
                // The core never direct-plays Dolby Vision profile 5. Render the decoded
                // SDR picture or HDR base layer without changing the display mode.
                let scale = min(1, 1920 / source.extent.width, 1080 / source.extent.height)
                let image = source.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
                return CIContext().createCGImage(image, from: image.extent.integral,
                                                format: .RGBA8, colorSpace: CGColorSpace(name: CGColorSpace.sRGB))
            }.value
            guard let self, !Task.isCancelled, let frame,
                  session.allowsReturnFrame(request, policy: policy) else { return }
            still = (frame, policy, position)
        }
    }
    #endif

    /// The app has left the screen.
    func fellAsleep() {
        guard failure == nil else { return }
        #if os(tvOS)
        restoring = true
        #endif
        releasePlayer()
        // Now, while nobody looks. Made after the sleep, it would hold the picture back a little.
        renewScreen()
        loading = true
    }

    func playedToEnd(_ item: AVPlayerItem?) {
        guard let item, item === controller.player?.currentItem else { return }
        finish(.ended)
    }

    func failedToPlayToEnd(_ item: AVPlayerItem?, _ error: Error?) {
        guard let item, item === controller.player?.currentItem else { return }
        failed(.playToEnd, error ?? item.error)
    }

    func run() async {
        guard !session.asleep, failure == nil else { return }
        renewScreen()
        let url = await session.stream(request, safe: safe)
        guard !Task.isCancelled, !session.asleep, session.presentation?.id == request.id else { return }
        guard let url else {
            failure = session.streamRefusal ?? TVPlayback.FailureStage.openStream.message(on: session.device.name)
            session.releaseStream(request)
            return
        }
        do {
            let audio = AVAudioSession.sharedInstance()
            try audio.setCategory(.playback, mode: .moviePlayback)
            try audio.setActive(true)
            audioActive = true
        } catch {
            failed(.audioSession, error)
            return
        }
        let player = AVPlayer(url: url)
        // Show the first picture as soon as there is one. The loopback proxy reads ahead of
        // a server in the same house, so waiting for a large buffer only costs time.
        player.automaticallyWaitsToMinimizeStalling = false
        prepare(player)
        let transport = PlayerTransport(player, from: session.place)
        controller.player = player
        screenIsUsed = true
        session.attach(transport, for: request)
        let captions = Task { await watchCaptions(of: player) }
        defer { captions.cancel() }
        var shown = false
        var progress = TVVideoProgress()
        var waited = TVWaiting()
        var watch = TVWatch()
        var looked = ContinuousClock.now
        while !Task.isCancelled, controller.player === player, let item = player.currentItem {
            let gap = looked.duration(to: .now)
            looked = .now
            if gap > .seconds(3), let answers, !answers(url) {
                reopen()
                return
            }
            if player.status == .failed || item.status == .failed {
                failed(.player, item.error ?? player.error)
                return
            }
            if item.status == .readyToPlay {
                transport.opened()
                session.reached(.ready, request)
            }
            let visible = controller.isReadyForDisplay
            let away = isAway()
            let moves = watch.moves(to: player.currentTime().seconds, playing: player.timeControlStatus == .playing)
            if TVWatch.begins(visible: visible, away: away, moves: moves), !shown {
                shown = true
                session.reached(.picture, request)
                player.automaticallyWaitsToMinimizeStalling = true
                if player.timeControlStatus == .paused, !transport.pausedByViewer { player.play() }
            }
            session.rememberPlace(request)
            let playing = player.timeControlStatus == .playing
            session.keepPlaceInTurn(request, playing: playing)
            let paused = player.timeControlStatus == .paused && (visible || away)
            progress.observe(position: player.currentTime().seconds, playing: playing, displaying: visible)
            let waiting = TVWatch.waits(visible: visible, playing: playing, paused: paused, away: away, moves: moves)
            waited.observe(waiting)
            // An encoder can take long. A copied stream that shows nothing will not.
            let patience: Duration = session.opening.copied && !shown ? .seconds(20) : .seconds(45)
            if waited.time > patience {
                failed(.timeout, nil)
                return
            }
            if loading != waiting { loading = waiting }
            #if os(tvOS)
            // A decoded picture can precede playback. Keep the return frame until
            // the loading overlay is gone, even if sound starts before the picture.
            if restoring {
                if !loading { forgetFrame() }
            } else if playing && sampledAt != nil {
                forgetFrame()
            }
            if paused && visible { sampleFrame(leaving: false) }
            #endif
            let phase: TVPlayback.Phase = waiting ? .loading : (playing ? .playing : .paused)
            // Report the first few seconds closely, then only once per minute.
            let interval = progress.seconds < 6 ? 1.0 : 60.0
            if session.playback.phase != phase || session.playback.hasVideo != visible
                || progress.seconds - session.playback.playedSeconds >= interval {
                session.report(request, phase: phase, seconds: progress.seconds, hasVideo: visible)
            }
            // Closely until the picture is there, so that the measured times are right.
            var lookClosely = !shown
            #if os(tvOS)
            lookClosely = lookClosely || restoring
            #endif
            do { try await Task.sleep(for: .milliseconds(lookClosely ? 50 : 250)) } catch { return }
        }
    }

    /// The text of a track can come long after the track was chosen. AVPlayer holds the film for a
    /// part that is late, so the core answers without the text, and the track is chosen again here
    /// when it has come.
    private func watchCaptions(of player: AVPlayer) async {
        guard let item = player.currentItem,
              let group = try? await item.asset.loadMediaSelectionGroup(for: .legible) else {
            if let captions = await session.captions(request), !Task.isCancelled { tellAbsence(captions) }
            return
        }
        var names: [String] = []
        for option in group.options { names.append(await Self.name(of: option)) }
        guard !Task.isCancelled else { return }
        var kept = session.subtitles(of: request)
        #if os(tvOS)
        let interaction = CaptionInteraction()
        controller.delegate = interaction
        defer { if controller.delegate === interaction { controller.delegate = nil } }
        #endif
        let menu = CaptionMenu(item, group, names, on: controller, kept: kept,
                               isShown: { [session] in session.opening.picture != nil },
                               keep: { [session, request] in session.keepSubtitles($0, of: request) })
        var watch = TVCaptionWatch()
        var memory = TVCaptionMemory()
        while !Task.isCancelled, controller.player === player {
            if var captions = await session.captions(request), !Task.isCancelled, controller.player === player {
                tellAbsence(captions)
                menu?.look()
                if menu == nil, session.opening.picture != nil {
                    // Not before the picture, see `CaptionMenu.look`.
                    if asked != nil {
                        watch.retrySelection()
                        await session.askAgainForCaptions(request)
                        guard !Task.isCancelled, controller.player === player else { break }
                        // What failed was the choice before.
                        (captions.failed, captions.silent) = (false, false)
                        item.select(nil, in: group)
                    }
                    if let choice = asked ?? kept {
                        memory.applied(choice)
                        switch choice {
                        case .off: item.select(nil, in: group)
                        case .track(let name): if let at = names.firstIndex(of: name) { item.select(group.options[at], in: group) }
                        // The server draws it into the film.
                        case .picture: break
                        }
                    }
                    (asked, kept) = (nil, nil)
                }
                let option = item.currentMediaSelection.selectedMediaOption(in: group)
                let on = option.flatMap { group.options.firstIndex(of: $0) }
                let isForced = option?.hasMediaCharacteristic(.containsOnlyForcedSubtitles) ?? false
                let at = on.flatMap { !isForced || memory.isAskedFor(names[$0]) ? $0 : nil }
                let chosen = at != nil
                menu?.showLoading(on: captions.loading ? at : nil)
                if menu == nil, session.opening.picture != nil { session.keepSubtitles(memory.keep(at.map { names[$0] }), of: request) }
                #if os(tvOS)
                if interaction.selected {
                    interaction.selected = false
                    watch.retrySelection()
                    if captions.failed, let option {
                        // The report still describes the previous request.
                        await session.askAgainForCaptions(request)
                        guard !Task.isCancelled, controller.player === player else { break }
                        guard item.currentMediaSelection.selectedMediaOption(in: group) == option else { continue }
                        captions.failed = false
                        item.select(nil, in: group)
                        item.select(option, in: group)
                    }
                }
                if interaction.requested {
                    interaction.requested = false
                    watch.showLoadingAgain()
                }
                #endif
                let (note, again) = watch.look(captions, chosen: chosen, shown: session.opening.picture != nil, track: at ?? 0)
                if again, let option {
                    item.select(nil, in: group)
                    item.select(option, in: group)
                }
                if self.note != note { self.note = note }
                #if !os(tvOS)
                // A choice that came meanwhile is already in the menu, and the next round takes it.
                if asked == nil, session.opening.picture != nil {
                    // Also a track with only the foreign lines, and the check mark is on it when the system shows it.
                    let rows = names.isEmpty ? nil : TVCaptionRows(names: names, chosen: on.map { names[$0] },
                                                                   loading: captions.loading, failed: captions.failed, silent: captions.silent ?? false,
                                                                   pictures: captions.pictures)
                    if captionRows != rows { captionRows = rows }
                }
                #endif
            }
            do { try await Task.sleep(for: .milliseconds(250)) } catch { break }
        }
    }

    /// The name that the core gave the track. No two of a film are equal. `displayName` is made of
    /// the language alone, so it is the same for two English tracks, and other in another language
    /// of the device.
    private static func name(of option: AVMediaSelectionOption) async -> String {
        let titles = AVMetadataItem.metadataItems(from: option.commonMetadata, filteredByIdentifier: .commonIdentifierTitle)
        let title = try? await titles.first?.load(.stringValue)
        return title ?? option.displayName
    }

    /// AVKit has no menu for a video without subtitles. The viewer who looks for it finds why.
    private func tellAbsence(_ captions: TVCaptions) {
        #if os(tvOS)
        guard let absence = captions.absence else { return }
        guard controller.transportBarCustomMenuItems.isEmpty else { return }
        let image = UIImage(systemName: "captions.bubble")
        guard captions.drawable.isEmpty else {
            let chosen = session.subtitles(of: request)
            let isDrawn = captions.drawable.contains { chosen == .picture($0.index) }
            var rows = [drawing("Off", .off, isOn: !isDrawn)]
            rows += captions.drawable.map { drawing($0.name, .picture($0.index), isOn: chosen == .picture($0.index)) }
            controller.transportBarCustomMenuItems = [UIMenu(title: "Subtitles", image: image, options: .singleSelection, children: rows)]
            return
        }
        let line = UIAction(title: absence, attributes: .disabled) { _ in }
        controller.transportBarCustomMenuItems = [UIMenu(title: "Subtitles", image: image, children: [line])]
        #endif
    }

    #if os(tvOS)
    /// The server draws the subtitles into the film, so another choice is another stream. It opens
    /// at the same place.
    private func drawing(_ title: String, _ choice: TVSubtitleChoice, isOn: Bool) -> UIAction {
        UIAction(title: title, state: isOn ? .on : .off) { [weak self] _ in
            guard let self, !isOn, controller.player != nil else { return }
            session.keepSubtitles(choice, of: request)
            reopen()
        }
    }
    #endif

    /// A player screen remembers how much of it the transport bar covered. A film that opens again
    /// paused has no bar, and its subtitles would stay above the place of the last one. A phone
    /// presents its screen, so it keeps the one it has.
    private func renewScreen() {
        #if os(tvOS)
        guard screenIsUsed else { return }
        screenIsUsed = false
        controller = AVPlayerViewController()
        screen += 1
        #endif
    }

    /// The core's server is gone, because the app was suspended, or the film is to come with other
    /// subtitles in its picture. The core starts another one.
    private func reopen() {
        session.lostStream(request)
        releasePlayer()
        loading = true
        attempt += 1
    }

    private func releasePlayer() {
        controller.player?.pause()
        controller.player?.replaceCurrentItem(with: nil)
        controller.player = nil
        note = nil
        (captionRows, asked) = (nil, nil)
        session.attach(nil, for: request)
        // The next video already needs the audio when this one was replaced.
        if audioActive, session.presentation == nil || session.presentation?.id == request.id {
            try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
            audioActive = false
        }
    }

    private func failed(_ stage: TVPlayback.FailureStage, _ error: Error?) {
        switch session.answer(stage, request, safe: safe) {
        case .ignore: return
        case .encode:
            releasePlayer()
            session.releaseStream(request)
            safe = true
            loading = true
            attempt += 1
            return
        case .tell: break
        }
        let code = controller.player?.currentItem?.errorLog()?.events.last?.errorStatusCode
        session.reportFailure(request, at: stage, error: error, streamCode: code)
        releasePlayer()
        session.releaseStream(request)
        failure = stage.message(on: session.device.name)
    }

    func finish(_ phase: TVPlayback.Phase) {
        releasePlayer()
        session.closeVideo(request, phase: phase)
    }
}
