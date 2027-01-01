import AVFoundation
import AVKit
import Observation
import UIKit

@MainActor
private final class PlayerEngine: TVEngine {
    private let player: AVPlayer
    private(set) var stop: TVStop?
    private var observers: [NSObjectProtocol] = []
    #if OKP_INTRO_TEST && os(tvOS) && targetEnvironment(simulator)
    private var hearing: [NSKeyValueObservation] = []
    #endif

    init(_ player: AVPlayer) {
        self.player = player
        observers = [NotificationCenter.default.addObserver(
            forName: AVPlayer.rateDidChangeNotification, object: player, queue: .main
        ) { [weak self] note in
            let isCall = note.userInfo?[AVPlayer.rateDidChangeReasonKey] as? AVPlayer.RateDidChangeReason == .setRateCalled
            MainActor.assumeIsolated {
                guard let self else { return }
                self.stop = self.player.rate != 0 ? nil : isCall ? .call : .system
            }
        }]
        #if OKP_INTRO_TEST && os(tvOS) && targetEnvironment(simulator)
        // Every moment that can be heard, also one between two looks.
        let hear: @Sendable (AVPlayer) -> Void = { player in
            guard player.timeControlStatus == .playing, !player.isMuted else { return }
            DispatchQueue.main.async { MainActor.assumeIsolated { introSample("heard", player) } }
        }
        hearing = [player.observe(\.timeControlStatus) { player, _ in hear(player) },
                   player.observe(\.isMuted) { player, _ in hear(player) }]
        #endif
    }

    deinit { for observer in observers { NotificationCenter.default.removeObserver(observer) } }

    var isReady: Bool { player.currentItem?.status == .readyToPlay }
    var isPaused: Bool { player.timeControlStatus == .paused }
    var isPlaying: Bool { player.timeControlStatus == .playing }
    var seconds: Double { player.currentTime().seconds }
    var length: Double? { player.currentItem.map(\.duration.seconds).flatMap { $0.isFinite && $0 > 0 ? $0 : nil } }
    var isMuted: Bool {
        get { player.isMuted }
        set { player.isMuted = newValue }
    }
    var canPlay: Bool {
        isReady && player.status != .failed && player.currentItem?.error == nil
            && UIApplication.shared.applicationState == .active
            && length.map { seconds < $0 - 0.2 } ?? true
    }
    func play() {
        stop = nil
        player.play()
    }
    func pause() { player.pause() }
    func jump(to seconds: Double, within margin: Double) async {
        let margin = CMTime(seconds: margin, preferredTimescale: 600)
        _ = await player.seek(to: CMTime(seconds: seconds, preferredTimescale: 600), toleranceBefore: margin, toleranceAfter: margin)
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

/// The subtitles of a video on an Apple TV: Off and every track by the name of the core. It stands in
/// for the menu of AVKit, which opens with On and Off, keeps the languages one level below, and
/// leaves out the second track of a language.
@MainActor
private final class CaptionMenu {
    #if os(tvOS)
    private let item: AVPlayerItem
    private let group: AVMediaSelectionGroup
    private let names: [String]
    private let controller: AVPlayerViewController
    /// Subtitles that are not in the list.
    private let remark: String?
    private let show: (UIMenu) -> Void
    private let isShown: () -> Bool
    private let keep: (TVSubtitleChoice) -> Void
    /// The place of the track that the viewer chose, or none for Off. Nil: the device decides.
    private var wanted: Int??
    private var marked: Int??
    private var loadingTrack: Int?
    private var reselecting = false
    private var changes: NSObjectProtocol?
    #endif

    /// Nil on a phone, and where there is no track. `show` puts the menu on the screen. `keep` hears
    /// every choice of the viewer. `isShown`: there is a picture.
    init?(_ item: AVPlayerItem, _ group: AVMediaSelectionGroup, _ names: [String], on controller: AVPlayerViewController,
          kept: TVSubtitleChoice?, remark: String?, show: @escaping (UIMenu) -> Void,
          isShown: @escaping () -> Bool, keep: @escaping (TVSubtitleChoice) -> Void) {
        #if os(tvOS)
        guard !group.options.isEmpty else { return nil }
        // Without a language to offer AVKit takes its button away.
        controller.allowedSubtitleOptionLanguages = []
        (self.item, self.group, self.names, self.controller) = (item, group, names, controller)
        (self.remark, self.show) = (remark, show)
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
        guard !reselecting else { return }
        var on = item.currentMediaSelection.selectedMediaOption(in: group).flatMap { group.options.firstIndex(of: $0) }
        if let wanted, wanted != on {
            if isShown() { item.select(wanted.map { group.options[$0] }, in: group) }
            on = wanted
        }
        guard marked != .some(on) else { return }
        marked = .some(on)
        var rows = [row("Off", nil, isOn: on == nil)]
        for at in group.options.indices {
            let loading = at == on && at == loadingTrack
            let title = loading ? names[at] + " · Loading…" : names[at]
            rows.append(row(title, at, isOn: at == on))
        }
        if let remark { rows.append(UIAction(title: remark, attributes: .disabled) { _ in }) }
        let image = UIImage(systemName: "captions.bubble")
        show(UIMenu(title: "Subtitles", image: image, options: .singleSelection, children: rows))
        #endif
    }

    #if os(tvOS)
    private func row(_ title: String, _ at: Int?, isOn: Bool) -> UIAction {
        UIAction(title: title, state: isOn ? .on : .off) { [weak self] _ in
            guard let self else { return }
            keep(at.map { self.names[$0] }.map(TVSubtitleChoice.track) ?? .off)
            turn(to: at)
        }
    }

    private func turn(to at: Int?) {
        wanted = .some(at)
        (controller.delegate as? CaptionInteraction)?.selected = at != nil
        look()
    }
    #endif

    /// From a phone, and kept already.
    func choose(_ choice: TVSubtitleChoice) {
        #if os(tvOS)
        switch choice {
        case .off: turn(to: nil)
        case .track(let name): if let at = names.firstIndex(of: name) { turn(to: at) }
        case .picture: break
        }
        #endif
    }

    /// Re-selects the currently active option without letting the transient `select(nil)`
    /// flash "Off" in the menu or override a viewer track change that just happened.
    func reselect(_ option: AVMediaSelectionOption) {
        #if os(tvOS)
        guard item.currentMediaSelection.selectedMediaOption(in: group) == option else { return }
        reselecting = true
        defer { reselecting = false }
        item.select(nil, in: group)
        item.select(option, in: group)
        #endif
    }

    /// The system shows a track with only the foreign lines by itself, and that is no choice.
    func isAskedFor(_ at: Int) -> Bool {
        #if os(tvOS)
        return wanted == .some(at)
        #else
        return false
        #endif
    }
}

/// Plays one video of the session: asks for its stream, feeds the player, watches over it and gives
/// the stream back. The screen shows `controller` and what is published here.
@MainActor @Observable
final class VideoRunner {
    /// One for the app: another sound opens the film again, and that is the same time of playing.
    private static var playLimit = TVPlayLimit(ProcessInfo.processInfo.arguments)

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
    /// The same without another sound that the viewer chose. Nil: none was chosen.
    @ObservationIgnored private var safeBeforeSound: Bool?
    #if os(tvOS)
    /// Beside the subtitles in the transport bar.
    @ObservationIgnored private var soundMenu: UIMenu?
    @ObservationIgnored private var subtitleMenu: UIMenu?
    #endif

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
        (safe, safeBeforeSound) = (false, nil)
        loading = true
        attempt += 1
    }

    /// The app has left the screen.
    func fellAsleep() {
        guard failure == nil else { return }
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
        let mine = attempt
        // A screen that is on its way out must not take the choices for the next film.
        guard session.presentation?.id == request.id else { return }
        session.openAnew = { [weak self] in self?.openWithSound() }
        let url = await session.stream(request, safe: safe, current: { self.attempt == mine })
        guard !Task.isCancelled, attempt == mine, !session.asleep, session.presentation?.id == request.id else { return }
        guard let url else {
            if session.takeBackSound(request) {
                openEarlierSound()
                return
            }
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
        let transport = TVPlayerTransport(PlayerEngine(player), from: session.place)
        controller.player = player
        #if os(tvOS)
        listSounds()
        var intro: IntroAction?
        defer { intro?.stop() }
        #endif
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
            if Self.playLimit?.isOver(paused: transport.paused, playing: transport.playing) == true {
                transport.setPaused(true)
            }
            let visible = controller.isReadyForDisplay
            let away = isAway()
            let moves = watch.moves(to: player.currentTime().seconds, playing: transport.playing)
            if TVWatch.begins(visible: visible, away: away, moves: moves), !shown {
                shown = true
                #if os(tvOS)
                // A resume can report zero before the first picture. Start both the
                // clock checks and the jump observer only once the picture is there.
                intro = IntroAction(controller, player, url)
                #endif
                session.reached(.picture, request)
                session.checkUpdateAtPicture(request)
                player.automaticallyWaitsToMinimizeStalling = true
                if player.timeControlStatus == .paused, !transport.pausedByViewer { player.play() }
                #if os(tvOS)
                await transport.settle()
                #endif
            }
            #if os(tvOS)
            intro?.refresh()
            #endif
            session.rememberPlace(request)
            let playing = transport.playing
            #if OKP_INTRO_TEST && os(tvOS) && targetEnvironment(simulator)
            if shown && playing { introSample("playing", player) }
            #if OKP_UPDATE_TEST || OKP_TRACKS_TEST
            if shown && player.timeControlStatus == .paused { introSample("paused", player) }
            #endif
            #endif
            session.keepPlaceInTurn(request, playing: playing)
            let paused = transport.paused && (visible || away)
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
            let phase: TVPlayback.Phase = waiting ? .loading : (playing ? .playing : .paused)
            // Report the first few seconds closely, then only once per minute.
            let interval = progress.seconds < 6 ? 1.0 : 60.0
            if session.playback.phase != phase || session.playback.hasVideo != visible
                || progress.seconds - session.playback.playedSeconds >= interval {
                session.report(request, phase: phase, seconds: progress.seconds, hasVideo: visible)
            }
            // Closely until the picture is there, so that the measured times are right.
            do { try await Task.sleep(for: .milliseconds(shown ? 250 : 50)) } catch { return }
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
        guard !Task.isCancelled, session.presentation?.id == request.id else { return }
        var kept = session.subtitles(of: request)
        #if os(tvOS)
        let interaction = CaptionInteraction()
        controller.delegate = interaction
        defer { if controller.delegate === interaction { controller.delegate = nil } }
        #endif
        let menu = CaptionMenu(item, group, names, on: controller, kept: kept, remark: session.tracks?.note,
                               show: { [weak self] in self?.show(subtitles: $0) },
                               isShown: { [session] in session.opening.picture != nil },
                               keep: { [session, request] in session.keepSubtitles($0, of: request) })
        session.showSubtitles = { [weak menu] in menu?.choose($0) }
        var lastJumpPos: Double?
        var justJumpedUntil: ContinuousClock.Instant?
        let jumped = NotificationCenter.default.addObserver(
            forName: AVPlayerItem.timeJumpedNotification, object: item, queue: .main
        ) { [session, request, weak player] _ in
            MainActor.assumeIsolated {
                guard let pos = player?.currentTime().seconds, pos.isFinite, pos >= 0 else { return }
                // Ignore spurious timeJumpedNotification at startup or after network stalls.
                if let prev = lastJumpPos, abs(pos - prev) <= 1.0 { return }
                lastJumpPos = pos
                // Notify the core immediately (the core coalesces rapid seeks over 100 ms)
                // and keep the caption poll at 80 ms briefly so `late` is picked up right away.
                justJumpedUntil = .now + .milliseconds(350)
                Task { _ = await session.captions(request, at: pos) }
            }
        }
        defer { NotificationCenter.default.removeObserver(jumped) }
        var watch = TVCaptionWatch()
        var memory = TVCaptionMemory()
        var settled: [Int] = []
        while !Task.isCancelled, controller.player === player {
            var waitingForFirstLine = false
            let nowPos = player.currentTime().seconds
            if var captions = await session.captions(request, at: nowPos), !Task.isCancelled, controller.player === player {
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
                let at = on.flatMap { !isForced || memory.isAskedFor(names[$0]) || menu?.isAskedFor($0) == true ? $0 : nil }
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
                let canReselect = session.opening.picture != nil
                    && player.timeControlStatus != .waitingToPlayAtSpecifiedRate
                let (note, again) = watch.look(captions, chosen: chosen, shown: canReselect, track: at ?? 0)
                if again, let option, item.currentMediaSelection.selectedMediaOption(in: group) == option {
                    if let menu {
                        menu.reselect(option)
                    } else {
                        item.select(nil, in: group)
                        item.select(option, in: group)
                    }
                }
                // The track was chosen, or its text has come, after the picture.
                let drawn = [on ?? -1, captions.late, captions.loading ? 1 : 0]
                if session.opening.picture != nil, !captions.loading, drawn != settled {
                    settled = drawn
                    await (session.transport as? TVPlayerTransport)?.settle()
                }
                if self.note != note { self.note = note }
                let problem = !chosen ? nil
                    : captions.loading ? (watch.isSlow ? TVCaptionWatch.slow : nil)
                    : captions.failed ? "The subtitles did not load. Choose them again to retry."
                    : captions.silent == true ? "There are no lines in these subtitles." : nil
                session.shows(TVSubtitlesOn(name: on.map { names[$0] }, loading: chosen && captions.loading, problem: problem), request)
                waitingForFirstLine = chosen && captions.loading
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
            let fastPoll = waitingForFirstLine || justJumpedUntil.map { .now < $0 } == true
            do { try await Task.sleep(for: .milliseconds(fastPoll ? 80 : 250)) } catch { break }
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
        guard subtitleMenu == nil else { return }
        let image = UIImage(systemName: "captions.bubble")
        guard captions.drawable.isEmpty else {
            let chosen = session.subtitles(of: request)
            let isDrawn = captions.drawable.contains { chosen == .picture($0.index) }
            var rows = [drawing("Off", .off, isOn: !isDrawn)]
            rows += captions.drawable.map { drawing($0.name, .picture($0.index), isOn: chosen == .picture($0.index)) }
            show(subtitles: UIMenu(title: "Subtitles", image: image, options: .singleSelection, children: rows))
            return
        }
        let line = UIAction(title: absence, attributes: .disabled) { _ in }
        show(subtitles: UIMenu(title: "Subtitles", image: image, children: [line]))
        #endif
    }

    private func show(subtitles menu: UIMenu) {
        #if os(tvOS)
        subtitleMenu = menu
        showMenus()
        #endif
    }

    #if os(tvOS)
    private func showMenus() {
        controller.transportBarCustomMenuItems = [subtitleMenu, soundMenu].compactMap { $0 }
    }

    /// Another sound is another stream, and its screen gets a list of its own. AVKit has an audio button
    /// too, with a wave and the loudness of the sound, and no way to add to it or to leave it out. So
    /// this one has another name and another picture.
    private func listSounds() {
        guard let tracks = session.tracks, !tracks.audio.isEmpty else { return }
        let rows = tracks.audio.map { track in
            UIAction(title: track.name, state: track.id == tracks.audioOn ? .on : .off) { [weak self] _ in
                _ = self?.session.choose(track: track.id)
            }
        }
        soundMenu = UIMenu(title: "Audio Language", image: UIImage(systemName: "globe"), options: .singleSelection, children: rows)
        showMenus()
    }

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

    /// The viewer chose another sound. A copy can fail because of a sound, so each one is asked for as
    /// the film itself was.
    private func openWithSound() {
        safeBeforeSound = safeBeforeSound ?? safe
        safe = safeBeforeSound ?? false
        reopen()
    }

    private func openEarlierSound() {
        releasePlayer()
        session.releaseStream(request)
        safe = safeBeforeSound ?? false
        loading = true
        attempt += 1
    }

    private func releasePlayer() {
        controller.player?.pause()
        controller.player?.replaceCurrentItem(with: nil)
        #if os(tvOS)
        controller.contextualActions = []
        (subtitleMenu, soundMenu) = (nil, nil)
        #endif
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
        case .earlierSound:
            openEarlierSound()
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
