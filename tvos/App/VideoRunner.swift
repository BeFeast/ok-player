import AVFoundation
import AVKit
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
        case nil: break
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
            rows.append(row(names[at], at, isOn: at == chosen))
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
            keep(at.map { self.names[$0] }.map(TVSubtitleChoice.track) ?? .off)
            look()
        }
    }

    private static func isForced(_ option: AVMediaSelectionOption) -> Bool {
        option.hasMediaCharacteristic(.containsOnlyForcedSubtitles)
    }
    #endif
}

/// A text subtitle track exposed alongside a direct-play stream.
struct DirectSubtitleTrack: Decodable, Equatable, Identifiable {
    let index: Int
    let name: String
    let language: String?
    var id: Int { index }
}

private struct DirectSubtitleCue: Decodable {
    let start: Double
    let end: Double
    let text: String
}

/// Plays one video of the session: asks for its stream, feeds the player, watches over it and gives
/// the stream back. The screen shows `controller` and what is published here.
@MainActor @Observable
final class VideoRunner {
    let session: TVSession
    let request: TVPresentation
    /// Made when it is first shown: SwiftUI can make a runner that it then throws away.
    @ObservationIgnored private(set) lazy var controller = AVPlayerViewController()

    private(set) var failure: String?
    private(set) var loading = true
    private(set) var attempt = 0
    /// What to tell about the subtitles. The film goes on under it.
    private(set) var note: String?
    /// Selectable external/text subtitle tracks for a direct-play MP4/M4V/MOV stream.
    private(set) var directSubtitleTracks: [DirectSubtitleTrack] = []
    private(set) var selectedDirectSubtitle: Int?
    private(set) var directSubtitleText: String?
    @ObservationIgnored private var directBaseURL: URL?
    @ObservationIgnored private var directCues: [DirectSubtitleCue] = []
    @ObservationIgnored private var directCueTask: Task<Void, Never>?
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

    func tryAgain() {
        session.release()
        failure = nil
        safe = false
        loading = true
        attempt += 1
    }

    /// The app has left the screen.
    func fellAsleep() {
        guard failure == nil else { return }
        releasePlayer()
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
        let isDirect = url.lastPathComponent != "master.m3u8"
        directBaseURL = isDirect ? url.deletingLastPathComponent() : nil
        directSubtitleTracks = []
        selectedDirectSubtitle = nil
        directSubtitleText = nil
        directCues = []
        // Show the first picture as soon as there is one. The loopback proxy reads ahead of
        // a server in the same house, so waiting for a large buffer only costs time.
        player.automaticallyWaitsToMinimizeStalling = false
        if isDirect, session.place > 0 {
            let target = CMTime(seconds: session.place, preferredTimescale: 600)
            let margin = CMTime(seconds: 1, preferredTimescale: 600)
            player.seek(to: target, toleranceBefore: margin, toleranceAfter: margin)
        }
        prepare(player)
        let transport = PlayerTransport(player, from: session.place)
        controller.player = player
        session.attach(transport, for: request)
        let captions = Task {
            if isDirect {
                await watchDirectCaptions(of: player, base: url.deletingLastPathComponent())
            } else {
                await watchCaptions(of: player)
            }
        }
        defer {
            captions.cancel()
            directCueTask?.cancel()
            directCueTask = nil
        }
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

    func selectDirectSubtitle(_ index: Int?) {
        selectedDirectSubtitle = index
        directSubtitleText = nil
        directCues = []
        directCueTask?.cancel()
        directCueTask = nil
        if let index, let track = directSubtitleTracks.first(where: { $0.index == index }) {
            session.keepSubtitles(.track(track.name), of: request)
            guard let base = directBaseURL else { return }
            let url = base.appending(path: "subtitles-\(index).json")
            directCueTask = Task { [weak self] in
                guard let (data, response) = try? await URLSession.shared.data(from: url),
                      let http = response as? HTTPURLResponse, http.statusCode == 200,
                      let cues = try? JSONDecoder().decode([DirectSubtitleCue].self, from: data),
                      !Task.isCancelled else { return }
                await MainActor.run {
                    guard let self, self.selectedDirectSubtitle == index else { return }
                    self.directCues = cues
                }
            }
        } else {
            session.keepSubtitles(.off, of: request)
        }
        updateDirectSubtitleMenu()
    }

    private func watchDirectCaptions(of player: AVPlayer, base: URL) async {
        let url = base.appending(path: "subtitles.json")
        if let (data, response) = try? await URLSession.shared.data(from: url),
           let http = response as? HTTPURLResponse, http.statusCode == 200,
           let tracks = try? JSONDecoder().decode([DirectSubtitleTrack].self, from: data),
           !Task.isCancelled, controller.player === player {
            directSubtitleTracks = tracks
            if case .track(let name) = session.subtitles(of: request),
               let match = tracks.first(where: { $0.name == name }) {
                selectDirectSubtitle(match.index)
            } else {
                updateDirectSubtitleMenu()
            }
        }
        while !Task.isCancelled, controller.player === player {
            if !directCues.isEmpty {
                let now = player.currentTime().seconds
                let line = now.isFinite ? Self.cueText(at: now, in: directCues) : nil
                if directSubtitleText != line { directSubtitleText = line }
            } else if directSubtitleText != nil {
                directSubtitleText = nil
            }
            do { try await Task.sleep(for: .milliseconds(100)) } catch { break }
        }
    }

    private func updateDirectSubtitleMenu() {
        #if os(tvOS)
        guard !directSubtitleTracks.isEmpty else { return }
        var rows: [UIAction] = [
            UIAction(title: "Off", state: selectedDirectSubtitle == nil ? .on : .off) { [weak self] _ in
                self?.selectDirectSubtitle(nil)
            }
        ]
        for track in directSubtitleTracks {
            rows.append(UIAction(title: track.name, state: selectedDirectSubtitle == track.index ? .on : .off) { [weak self] _ in
                self?.selectDirectSubtitle(track.index)
            })
        }
        let image = UIImage(systemName: "captions.bubble")
        controller.transportBarCustomMenuItems = [UIMenu(title: "Subtitles", image: image, options: .singleSelection, children: rows)]
        #endif
    }

    private static func cueText(at seconds: Double, in cues: [DirectSubtitleCue]) -> String? {
        var lines: [String] = []
        for cue in cues {
            if cue.start > seconds { break }
            if cue.end >= seconds { lines.append(cue.text) }
        }
        return lines.isEmpty ? nil : lines.joined(separator: "\n")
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
        let menu = CaptionMenu(item, group, names, on: controller, kept: kept,
                               isShown: { [session] in session.opening.picture != nil },
                               keep: { [session, request] in session.keepSubtitles($0, of: request) })
        var watch = TVCaptionWatch()
        while !Task.isCancelled, controller.player === player {
            if let captions = await session.captions(request), !Task.isCancelled, controller.player === player {
                tellAbsence(captions)
                menu?.look()
                if menu == nil, session.opening.picture != nil {
                    // Not before the picture, see `CaptionMenu.look`.
                    if case .track(let name) = kept, let at = names.firstIndex(of: name) { item.select(group.options[at], in: group) }
                    kept = nil
                }
                let option = item.currentMediaSelection.selectedMediaOption(in: group)
                let chosen = option.map { !$0.hasMediaCharacteristic(.containsOnlyForcedSubtitles) } ?? false
                let at = chosen ? option.flatMap { group.options.firstIndex(of: $0) } : nil
                // The menu of AVKit also changes the settings of the device, so there Off needs no memory.
                if menu == nil, session.opening.picture != nil { session.keepSubtitles(at.map { .track(names[$0]) }, of: request) }
                let (note, again) = watch.look(captions, chosen: chosen, shown: session.opening.picture != nil)
                if again, let option {
                    item.select(nil, in: group)
                    item.select(option, in: group)
                }
                if self.note != note { self.note = note }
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
        let line = UIAction(title: absence, attributes: .disabled) { _ in }
        let image = UIImage(systemName: "captions.bubble")
        controller.transportBarCustomMenuItems = [UIMenu(title: "Subtitles", image: image, children: [line])]
        #endif
    }

    /// The core's server is gone, because the app was suspended. The core starts another one.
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
        directSubtitleTracks = []
        selectedDirectSubtitle = nil
        directSubtitleText = nil
        directCues = []
        directBaseURL = nil
        directCueTask?.cancel()
        directCueTask = nil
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
