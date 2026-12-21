import Foundation
import MediaPlayer

// Media keys (F7-F9), Control Center and AirPods reach the app as MPRemoteCommandCenter
// commands. Each becomes a session command, so the session validates it like any other;
// no event tap, so no Accessibility or Input Monitoring permission.

/// A command from the system's remote-command center.
enum RemoteCommand: Equatable {
    case play, pause, togglePlayPause, stop
    case nextTrack, previousTrack
    case changePlaybackPosition(seconds: Double)
    case skipForward(seconds: Double)
    case skipBackward(seconds: Double)
    case changePlaybackRate(rate: Double)
    case changeRepeatMode(RepeatMode)
    case changeShuffle(enabled: Bool)
}

/// The session playlist's repeat mode and shuffle, as the system's repeat and
/// shuffle commands show them.
struct PlaylistModes: Equatable {
    var `repeat`: RepeatMode
    var shuffle: Bool
}

enum PlaylistStep: Equatable {
    case next, previous
}

/// Next and previous item, and the current item's place, as the OS integration needs
/// them. `SessionPlaylist` implements it over the session playlist.
protocol PlaylistNavigation: AnyObject {
    var position: QueuePosition { get }
    /// The repeat mode and shuffle the Up Next buttons show.
    var modes: PlaylistModes { get }
    func canStep(_ step: PlaylistStep) -> Bool
    func step(_ step: PlaylistStep) -> DispatchResult
}

/// Where a remote command goes.
enum RemoteRoute: Equatable {
    case session(Command)
    case playlist(PlaylistStep)
    /// A value the session could not use (not finite, not positive).
    case refused
}

enum RemoteCommandMapping {
    /// The skip buttons move ten seconds.
    static let skipInterval = 10.0
    /// The speeds the system may ask for are kept in the range Linux MPRIS accepts.
    static let rates: ClosedRange<Double> = 0.25...4.0
    /// The speeds offered to the system's rate menu.
    static let offeredRates: [Double] = [0.5, 0.75, 1, 1.25, 1.5, 2]

    static func route(_ command: RemoteCommand) -> RemoteRoute {
        switch command {
        case .play: return .session(.setPaused(paused: false))
        case .pause: return .session(.setPaused(paused: true))
        case .togglePlayPause: return .session(.togglePause)
        case .stop: return .session(.close)
        case .nextTrack: return .playlist(.next)
        case .previousTrack: return .playlist(.previous)
        case .changePlaybackPosition(let seconds):
            guard seconds.isFinite else { return .refused }
            return .session(.seek(seconds: max(0, seconds), mode: .absolute, precision: .exact))
        case .skipForward(let seconds):
            guard seconds.isFinite, seconds > 0 else { return .refused }
            return .session(.seek(seconds: seconds, mode: .relative, precision: .exact))
        case .skipBackward(let seconds):
            guard seconds.isFinite, seconds > 0 else { return .refused }
            return .session(.seek(seconds: -seconds, mode: .relative, precision: .exact))
        case .changePlaybackRate(let rate):
            guard rate.isFinite, rate > 0 else { return .refused }
            return .session(.setSpeed(speed: min(max(rate, rates.lowerBound), rates.upperBound)))
        case .changeRepeatMode(let mode):
            return .session(.playlist(action: .setRepeat(mode: mode)))
        case .changeShuffle(let enabled):
            return .session(.playlist(action: .setShuffle(enabled: enabled, seed: nil)))
        }
    }

    /// The handler status for the session's answer.
    static func status(_ result: DispatchResult) -> MPRemoteCommandHandlerStatus {
        switch result {
        // `applied`: the session carried it out itself (a playlist step whose
        // folder is still being read, for instance).
        case .accepted, .noOp, .applied, .perform, .history(.done), .history(.unchanged),
             .chapters(.done), .chapters(.unchanged),
             .seekDetails(.stepped), .seekDetails(.jumped), .seekDetails(.copiedTime),
             .seekDetails(.abLoopUpdated), .seekDetails(.cleared),
             .screenshot(.started), .screenshot(.done),
             .clipExport(.configured), .clipExport(.started), .clipExport(.previewStarted), .clipExport(.cancelling),
             .clipExport(.dismissed), .subtitles(.done), .subtitles(.unchanged), .subtitles(.retimedSrt),
             .saveVideo(.prepared), .saveVideo(.started), .saveVideo(.chooseAgain), .saveVideo(.done): return .success
        case .rejected(.noActiveMedia, _): return .noActionableNowPlayingItem
        case .rejected, .failed, .history(.failed), .chapters(.suppressed), .chapters(.failed),
             .seekDetails(.invalidTimecode), .seekDetails(.unavailable),
             .screenshot(.unavailable), .clipExport(.rejected),
             .subtitles(.unavailable), .subtitles(.failed), .saveVideo(.unavailable): return .commandFailed
        }
    }
}

/// Where remote commands come from: `MPRemoteCommandCenter` in the app, a fake in tests.
protocol RemoteCommandSource: AnyObject {
    /// Start delivering every supported command to `handler`.
    func install(_ handler: @escaping (RemoteCommand) -> MPRemoteCommandHandlerStatus)
    /// Offer or withdraw the next and previous item commands.
    func setPlaylistSteps(next: Bool, previous: Bool)
    /// Offer the repeat and shuffle commands showing `modes`, or withdraw them (`nil`).
    func setPlaylistModes(_ modes: PlaylistModes?)
    /// Stop delivering commands.
    func uninstall()
}

/// Turns remote commands into session commands and keeps Next and Previous offered
/// only while the playlist has somewhere to go, and repeat and shuffle only while
/// media is open, showing the session's modes (Linux MPRIS `LoopStatus`, `Shuffle`).
final class RemoteCommandController {
    private let source: RemoteCommandSource
    private let session: (Command) -> DispatchResult
    var playlist: PlaylistNavigation?
    weak var library: JellyfinLibrary?
    var activeAlbum: JellyfinLibrary? { library?.musicTrack == nil ? nil : library }
    /// Media is open; the app follows the session snapshot.
    var mediaOpen = false
    /// Off only for the hosted negative control.
    var acceptsPlaylistModes = true
    private var installed = false
    private var offered: (next: Bool, previous: Bool)?
    private var offeredModes: PlaylistModes??

    init(source: RemoteCommandSource, session: @escaping (Command) -> DispatchResult) {
        self.source = source
        self.session = session
    }

    func start() {
        guard !installed else { return }
        installed = true
        source.install { [weak self] command in self?.handle(command) ?? .commandFailed }
        refresh()
    }

    func handle(_ command: RemoteCommand) -> MPRemoteCommandHandlerStatus {
        if let album = activeAlbum {
            let route = RemoteCommandMapping.route(command)
            guard let result = album.runMusicTransport(route) else {
                if case .playlist = route { return .noSuchContent }
                return .commandFailed
            }
            return RemoteCommandMapping.status(result)
        }
        switch command {
        case .changeRepeatMode, .changeShuffle:
            guard acceptsPlaylistModes else { return .commandFailed }
            guard mediaOpen else { return .noActionableNowPlayingItem }
        default:
            break
        }
        switch RemoteCommandMapping.route(command) {
        case .session(let sessionCommand):
            return RemoteCommandMapping.status(session(sessionCommand))
        case .playlist(let step):
            guard let playlist, playlist.canStep(step) else { return .noSuchContent }
            return RemoteCommandMapping.status(playlist.step(step))
        case .refused:
            return .commandFailed
        }
    }

    /// Offer Next and Previous per the playlist, and repeat and shuffle with the
    /// session's modes while media is open; writes only what changed.
    func refresh() {
        guard installed else { return }
        let next = activeAlbum?.canStepMusic(.next) ?? playlist?.canStep(.next) ?? false
        let previous = activeAlbum?.canStepMusic(.previous) ?? playlist?.canStep(.previous) ?? false
        if offered?.next != next || offered?.previous != previous {
            offered = (next, previous)
            source.setPlaylistSteps(next: next, previous: previous)
        }
        let modes = mediaOpen && activeAlbum == nil ? playlist?.modes : nil
        if offeredModes != .some(modes) {
            offeredModes = .some(modes)
            source.setPlaylistModes(modes)
        }
    }

    func stop() {
        guard installed else { return }
        installed = false
        offered = nil
        offeredModes = nil
        source.uninstall()
    }
}

/// `MPRemoteCommandCenter`. Handlers run on the main thread.
final class SystemRemoteCommandSource: RemoteCommandSource {
    private let center = MPRemoteCommandCenter.shared()
    private var targets: [(command: MPRemoteCommand, target: Any)] = []
    /// The handler registered with each command, so the smoke and the tests can send a
    /// command through the same closure the system calls.
    private var handlers: [ObjectIdentifier: (MPRemoteCommandEvent?) -> MPRemoteCommandHandlerStatus] = [:]

    func install(_ handler: @escaping (RemoteCommand) -> MPRemoteCommandHandlerStatus) {
        uninstall()
        let onMain: (RemoteCommand) -> MPRemoteCommandHandlerStatus = { command in
            if Thread.isMainThread { return handler(command) }
            return DispatchQueue.main.sync { handler(command) }
        }
        add(center.playCommand) { _ in onMain(.play) }
        add(center.pauseCommand) { _ in onMain(.pause) }
        add(center.togglePlayPauseCommand) { _ in onMain(.togglePlayPause) }
        add(center.stopCommand) { _ in onMain(.stop) }
        add(center.nextTrackCommand) { _ in onMain(.nextTrack) }
        add(center.previousTrackCommand) { _ in onMain(.previousTrack) }
        let interval = [NSNumber(value: RemoteCommandMapping.skipInterval)]
        center.skipForwardCommand.preferredIntervals = interval
        center.skipBackwardCommand.preferredIntervals = interval
        add(center.skipForwardCommand) { event in
            let seconds = (event as? MPSkipIntervalCommandEvent)?.interval ?? RemoteCommandMapping.skipInterval
            return onMain(.skipForward(seconds: seconds))
        }
        add(center.skipBackwardCommand) { event in
            let seconds = (event as? MPSkipIntervalCommandEvent)?.interval ?? RemoteCommandMapping.skipInterval
            return onMain(.skipBackward(seconds: seconds))
        }
        add(center.changePlaybackPositionCommand) { event in
            guard let event = event as? MPChangePlaybackPositionCommandEvent else { return .commandFailed }
            return onMain(.changePlaybackPosition(seconds: event.positionTime))
        }
        center.changePlaybackRateCommand.supportedPlaybackRates = RemoteCommandMapping.offeredRates.map { NSNumber(value: $0) }
        add(center.changePlaybackRateCommand) { event in
            guard let event = event as? MPChangePlaybackRateCommandEvent else { return .commandFailed }
            return onMain(.changePlaybackRate(rate: Double(event.playbackRate)))
        }
        add(center.changeRepeatModeCommand, enabled: false) { event in
            guard let event = event as? MPChangeRepeatModeCommandEvent else { return .commandFailed }
            return onMain(.changeRepeatMode(Self.repeatMode(event.repeatType)))
        }
        add(center.changeShuffleModeCommand, enabled: false) { event in
            guard let event = event as? MPChangeShuffleModeCommandEvent else { return .commandFailed }
            return onMain(.changeShuffle(enabled: event.shuffleType != .off))
        }
    }

    static func repeatMode(_ type: MPRepeatType) -> RepeatMode {
        switch type {
        case .one: return .one
        case .all: return .all
        default: return .off
        }
    }

    static func repeatType(_ mode: RepeatMode) -> MPRepeatType {
        switch mode {
        case .off: return .off
        case .one: return .one
        case .all: return .all
        }
    }

    /// Offered only while media is open, like Next and Previous.
    func setPlaylistModes(_ modes: PlaylistModes?) {
        center.changeRepeatModeCommand.isEnabled = modes != nil
        center.changeShuffleModeCommand.isEnabled = modes != nil
        guard let modes else { return }
        center.changeRepeatModeCommand.currentRepeatType = Self.repeatType(modes.repeat)
        center.changeShuffleModeCommand.currentShuffleType = modes.shuffle ? .items : .off
    }

    private func add(_ command: MPRemoteCommand, enabled: Bool = true,
                     _ handler: @escaping (MPRemoteCommandEvent?) -> MPRemoteCommandHandlerStatus) {
        command.isEnabled = enabled
        handlers[ObjectIdentifier(command)] = handler
        targets.append((command, command.addTarget(handler: { event in handler(event) })))
    }

    /// Runs the handler registered with `command`, as the system does when the command
    /// arrives without event details (no skip interval, position or rate); `nil` when
    /// no handler is registered.
    func deliver(_ command: MPRemoteCommand) -> MPRemoteCommandHandlerStatus? {
        handlers[ObjectIdentifier(command)]?(nil)
    }

    func setPlaylistSteps(next: Bool, previous: Bool) {
        center.nextTrackCommand.isEnabled = next
        center.previousTrackCommand.isEnabled = previous
    }

    func uninstall() {
        for (command, target) in targets {
            command.removeTarget(target)
            command.isEnabled = false
        }
        targets = []
        handlers = [:]
    }
}

/// What `MPRemoteCommandCenter` offers, read back from it: the smoke and the tests
/// check the registration itself, not only the controller behind it.
struct RemoteCommandOffer: Equatable {
    /// The enabled commands by name, in the order of `read`.
    var enabled: [String]
    var skipForwardIntervals: [Double]
    var skipBackwardIntervals: [Double]
    var playbackRates: [Double]

    static func read(_ center: MPRemoteCommandCenter = .shared()) -> RemoteCommandOffer {
        let commands: [(name: String, command: MPRemoteCommand)] = [
            ("play", center.playCommand), ("pause", center.pauseCommand),
            ("togglePlayPause", center.togglePlayPauseCommand), ("stop", center.stopCommand),
            ("nextTrack", center.nextTrackCommand), ("previousTrack", center.previousTrackCommand),
            ("skipForward", center.skipForwardCommand), ("skipBackward", center.skipBackwardCommand),
            ("changePlaybackPosition", center.changePlaybackPositionCommand),
            ("changePlaybackRate", center.changePlaybackRateCommand),
            ("changeRepeatMode", center.changeRepeatModeCommand),
            ("changeShuffleMode", center.changeShuffleModeCommand),
        ]
        return RemoteCommandOffer(
            enabled: commands.filter { $0.command.isEnabled }.map { $0.name },
            skipForwardIntervals: center.skipForwardCommand.preferredIntervals.map(\.doubleValue),
            skipBackwardIntervals: center.skipBackwardCommand.preferredIntervals.map(\.doubleValue),
            playbackRates: center.changePlaybackRateCommand.supportedPlaybackRates.map(\.doubleValue))
    }

    /// The offer while the shell's handlers are installed; `modes` while media is open.
    static func installed(next: Bool, previous: Bool, modes: Bool = false) -> RemoteCommandOffer {
        let steps = [("nextTrack", next), ("previousTrack", previous)].filter { $0.1 }.map { $0.0 }
        let interval = [RemoteCommandMapping.skipInterval]
        return RemoteCommandOffer(
            enabled: ["play", "pause", "togglePlayPause", "stop"] + steps
                + ["skipForward", "skipBackward", "changePlaybackPosition", "changePlaybackRate"]
                + (modes ? ["changeRepeatMode", "changeShuffleMode"] : []),
            skipForwardIntervals: interval, skipBackwardIntervals: interval,
            playbackRates: RemoteCommandMapping.offeredRates)
    }
}

extension JellyfinLibrary {
    func canStepMusic(_ step: PlaylistStep) -> Bool {
        guard let track = musicTrack, let index = musicQueue.firstIndex(where: { $0 === track }) else { return false }
        // Previous restarts the first song.
        return step == .previous || musicQueue.indices.contains(index + 1)
    }

    /// Once the album owns playback, unsupported actions must not reach the paused movie.
    func runMusicTransport(_ route: RemoteRoute) -> DispatchResult? {
        guard let track = musicTrack else { return nil }
        switch route {
        case .session(.togglePause): toggleMusic()
        case .session(.setPaused(let paused)):
            musicSession.command(["op": "pause", "paused": paused], library: self)
        case .session(.seek(let seconds, let mode, _)):
            let target = (mode == .relative ? musicPosition : 0) + seconds
            guard target.isFinite else { return nil }
            seekMusic(max(0, min(target, track.duration ?? target)))
        case .playlist(let step):
            guard canStepMusic(step) else { return nil }
            stepMusic(step == .next ? 1 : -1)
        case .session(.close): musicSession.stop(keepingReturn: true)
        default: return nil
        }
        return .applied
    }
}
