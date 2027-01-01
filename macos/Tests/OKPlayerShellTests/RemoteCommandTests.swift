import MediaPlayer
import XCTest
@testable import OKPlayerShell

/// Media keys, Control Center and AirPods: every remote command becomes a session
/// command, and the session's answer becomes the handler status.
final class RemoteCommandTests: XCTestCase {
    private let source = FakeRemoteCommandSource()
    private let session = SessionRecorder()
    private lazy var controller = RemoteCommandController(source: source, session: { [unowned self] in self.session.dispatch($0) })

    func testRepeatAndShuffleSetTheSessionPlaylistModesWhileMediaIsOpen() throws {
        controller.start()
        controller.mediaOpen = true
        let cases: [(RemoteCommand, Command)] = [
            (.changeRepeatMode(.all), .playlist(action: .setRepeat(mode: .all))),
            (.changeRepeatMode(.one), .playlist(action: .setRepeat(mode: .one))),
            (.changeRepeatMode(.off), .playlist(action: .setRepeat(mode: .off))),
            (.changeShuffle(enabled: true), .playlist(action: .setShuffle(enabled: true, seed: nil))),
            (.changeShuffle(enabled: false), .playlist(action: .setShuffle(enabled: false, seed: nil))),
        ]
        for (remote, _) in cases {
            XCTAssertEqual(try XCTUnwrap(source.fire(remote)), .success, "\(remote)")
        }
        XCTAssertEqual(session.commands, cases.map { $0.1 })
    }

    /// Negative control: with no media, or with the modes disconnected, nothing reaches the session.
    func testRepeatAndShuffleReachNothingWithoutMediaOrWhenDisconnected() {
        controller.start()
        XCTAssertEqual(source.fire(.changeRepeatMode(.all)), .noActionableNowPlayingItem)
        XCTAssertEqual(source.fire(.changeShuffle(enabled: true)), .noActionableNowPlayingItem)
        controller.mediaOpen = true
        controller.acceptsPlaylistModes = false
        XCTAssertEqual(source.fire(.changeRepeatMode(.all)), .commandFailed)
        XCTAssertEqual(session.commands, [])
    }

    func testRepeatAndShuffleAreOfferedWithTheSessionModesOnlyWhileMediaIsOpen() {
        let playlist = FakePlaylist()
        controller.playlist = playlist
        controller.start()
        XCTAssertEqual(source.offeredModes, [nil], "withdrawn without media")
        controller.mediaOpen = true
        playlist.modes = PlaylistModes(repeat: .all, shuffle: true)
        controller.refresh()
        XCTAssertEqual(source.offeredModes.last, PlaylistModes(repeat: .all, shuffle: true))
        let writes = source.offeredModes.count
        controller.refresh()
        XCTAssertEqual(source.offeredModes.count, writes, "an unchanged offer is not written again")
        playlist.modes.repeat = .one
        controller.refresh()
        XCTAssertEqual(source.offeredModes.last, PlaylistModes(repeat: .one, shuffle: true),
                       "the Up Next buttons and the system stay in step")
        controller.mediaOpen = false
        controller.refresh()
        XCTAssertEqual(source.offeredModes.last, .some(nil))
    }

    func testEveryRemoteCommandBecomesTheMatchingSessionCommand() throws {
        controller.start()
        let cases: [(RemoteCommand, Command)] = [
            (.play, .setPaused(paused: false)),
            (.pause, .setPaused(paused: true)),
            (.togglePlayPause, .togglePause),
            (.stop, .close),
            (.changePlaybackPosition(seconds: 42.5), .seek(seconds: 42.5, mode: .absolute, precision: .exact)),
            (.changePlaybackPosition(seconds: -3), .seek(seconds: 0, mode: .absolute, precision: .exact)),
            (.skipForward(seconds: 10), .seek(seconds: 10, mode: .relative, precision: .exact)),
            (.skipBackward(seconds: 10), .seek(seconds: -10, mode: .relative, precision: .exact)),
            (.changePlaybackRate(rate: 1.5), .setSpeed(speed: 1.5)),
        ]
        for (remote, _) in cases {
            XCTAssertEqual(try XCTUnwrap(source.fire(remote), "no handler installed"), .success, "\(remote)")
        }
        XCTAssertEqual(session.commands, cases.map { $0.1 })
    }

    func testRatesStayInTheSupportedRangeAndNonsenseNeverReachesTheSession() {
        controller.start()
        _ = source.fire(.changePlaybackRate(rate: 16))
        _ = source.fire(.changePlaybackRate(rate: 0.1))
        XCTAssertEqual(session.commands, [.setSpeed(speed: 4), .setSpeed(speed: 0.25)])
        for nonsense: RemoteCommand in [.changePlaybackRate(rate: 0), .changePlaybackRate(rate: .nan),
                                        .changePlaybackPosition(seconds: .infinity), .skipForward(seconds: 0),
                                        .skipBackward(seconds: -.infinity)] {
            XCTAssertEqual(source.fire(nonsense), .commandFailed, "\(nonsense)")
        }
        XCTAssertEqual(session.commands.count, 2)
    }

    func testTheSessionsAnswerBecomesTheHandlerStatus() {
        controller.start()
        let answers: [(DispatchResult, MPRemoteCommandHandlerStatus)] = [
            (.clipExport(result: .previewStarted(jobId: 7)), .success),
            (.subtitles(result: .retimedSrt(text: "A line")), .success),
            (.accepted(requestId: 3), .success),
            (.noOp, .success),
            (.rejected(reason: .noActiveMedia, message: "nothing is open"), .noActionableNowPlayingItem),
            (.rejected(reason: .notFinite, message: "not finite"), .commandFailed),
            (.failed(requestId: 4, message: "libmpv refused"), .commandFailed),
            (.applied, .success),
            (.perform, .success),
            (.history(result: .done), .success),
            (.history(result: .failed(message: "disk full")), .commandFailed),
        ]
        for (reply, status) in answers {
            session.reply = reply
            XCTAssertEqual(source.fire(.togglePlayPause), status, "\(reply)")
        }
    }

    func testNextAndPreviousStepThePlaylistAndAreOfferedOnlyWhenItCanStep() {
        controller.start()
        XCTAssertEqual(source.offeredSteps.last?.next, false, "without a playlist there is nothing to step to")
        XCTAssertEqual(source.offeredSteps.last?.previous, false)
        XCTAssertEqual(source.fire(.nextTrack), .noSuchContent)

        let playlist = FakePlaylist()
        playlist.canGoPrevious = false
        controller.playlist = playlist
        controller.refresh()
        XCTAssertEqual(source.offeredSteps.last?.next, true)
        XCTAssertEqual(source.offeredSteps.last?.previous, false)
        XCTAssertEqual(source.fire(.nextTrack), .success)
        XCTAssertEqual(source.fire(.previousTrack), .noSuchContent)
        XCTAssertEqual(playlist.steps, [.next])
        XCTAssertTrue(session.commands.isEmpty, "playlist steps are not playback commands")

        let writes = source.offeredSteps.count
        controller.refresh()
        XCTAssertEqual(source.offeredSteps.count, writes, "an unchanged offer is not written again")
    }

    func testPlaylistRetryStaysOnTheFailedOccurrenceAndKeepsItsNeighbors() {
        let song = MediaSource(kind: .url, location: "https://example.org/song")
        let other = MediaSource(kind: .url, location: "https://example.org/other")
        let tracks = [song, other, song, other].map { PlaylistEntry(source: $0, title: "Track") }
        let queue = PlaylistState(items: tracks, currentIndex: 2)
        XCTAssertEqual(queue.retry(song), .playlist(action: .jump(index: 2)))
        XCTAssertNil(queue.retry(other))
        XCTAssertNil(PlaylistState().retry(song))
        // A file of a folder or of a list too.
        let files = ["a.mkv", "b.mkv"].map { MediaSource(kind: .local, location: "/m/\($0)") }
        let folder = PlaylistState(items: files.map { PlaylistEntry(source: $0, title: "") }, currentIndex: 1)
        XCTAssertEqual(folder.retry(files[1]), .playlist(action: .jump(index: 1)))
        XCTAssertNil(folder.retry(files[0]), "another one plays by now")
        XCTAssertNil(PlaylistState(items: [folder.items[0]], currentIndex: 0).retry(files[0]), "alone")
    }

    func testNextAndPreviousTrackSendTheSessionPlaylistCommands() {
        controller.start()
        let playlist = SessionPlaylist { [unowned self] in self.session.dispatch($0) }
        controller.playlist = playlist
        controller.refresh()
        XCTAssertEqual(source.offeredSteps.last?.next, false, "an empty playlist has nothing to step to")
        XCTAssertEqual(playlist.position, .single)

        let item = { (name: String) in PlaylistEntry(source: MediaSource(kind: .local, location: "/m/\(name)"), title: name) }
        playlist.state = PlaylistState(items: [item("a.mkv")], currentIndex: 0)
        controller.refresh()
        XCTAssertEqual(source.offeredSteps.last?.next, false, "the session answers no_op with fewer than two items")
        XCTAssertEqual(source.offeredSteps.last?.previous, false)
        XCTAssertEqual(source.fire(.nextTrack), .noSuchContent)
        XCTAssertTrue(session.commands.isEmpty)

        playlist.state = PlaylistState(items: [item("a.mkv"), item("b.mkv"), item("c.mkv")],
                                       currentIndex: 2, nextIndex: 0, previousIndex: 1)
        controller.refresh()
        XCTAssertEqual(playlist.position, QueuePosition(index: 2, count: 3))
        XCTAssertEqual(source.offeredSteps.last?.next, true, "the session wraps at the end whatever the repeat mode")
        XCTAssertEqual(source.offeredSteps.last?.previous, true)
        XCTAssertEqual(source.fire(.nextTrack), .success)
        session.reply = .applied
        XCTAssertEqual(source.fire(.previousTrack), .success)
        XCTAssertEqual(session.commands, [.playlist(action: .next), .playlist(action: .previous)])

        playlist.state = PlaylistState(items: [item("a.mkv"), item("b.mkv")], currentIndex: nil)
        XCTAssertEqual(playlist.position, .single, "no current item is shown as a lone item")
    }

    func testStoppingRemovesTheHandler() {
        controller.start()
        controller.start()
        controller.stop()
        XCTAssertNil(source.fire(.play))
        XCTAssertEqual(source.uninstalls, 1)
        controller.stop()
        XCTAssertEqual(source.uninstalls, 1)
    }
}

/// The registration with the system's `MPRemoteCommandCenter` that media keys, Control
/// Center and AirPods depend on: which commands it offers, and which handler each one
/// runs.
final class SystemRemoteCommandSourceTests: XCTestCase {
    private let center = MPRemoteCommandCenter.shared()
    private let source = SystemRemoteCommandSource()
    private let session = SessionRecorder()
    private lazy var controller = RemoteCommandController(source: source, session: { [unowned self] in self.session.dispatch($0) })

    private let alwaysOffered = ["play", "pause", "togglePlayPause", "stop",
                                 "skipForward", "skipBackward", "changePlaybackPosition", "changePlaybackRate"]
    private let rates = [0.5, 0.75, 1, 1.25, 1.5, 2]

    override func tearDown() {
        controller.stop()
        super.tearDown()
    }

    private func offer(_ enabled: [String]) -> RemoteCommandOffer {
        RemoteCommandOffer(enabled: enabled, skipForwardIntervals: [10], skipBackwardIntervals: [10], playbackRates: rates)
    }

    func testTheSystemOffersTheHandledCommandsUntilTheyAreUninstalled() {
        controller.start()
        XCTAssertEqual(RemoteCommandOffer.read(center), offer(alwaysOffered),
                       "next and previous stay off without a playlist; skips move ten seconds")
        XCTAssertFalse(center.nextTrackCommand.isEnabled)
        XCTAssertFalse(center.previousTrackCommand.isEnabled)

        let playlist = FakePlaylist()
        playlist.canGoPrevious = false
        controller.playlist = playlist
        controller.refresh()
        XCTAssertTrue(center.nextTrackCommand.isEnabled)
        XCTAssertFalse(center.previousTrackCommand.isEnabled)
        playlist.canGoNext = false
        playlist.canGoPrevious = true
        controller.refresh()
        XCTAssertFalse(center.nextTrackCommand.isEnabled)
        XCTAssertTrue(center.previousTrackCommand.isEnabled)

        controller.stop()
        XCTAssertEqual(RemoteCommandOffer.read(center).enabled, [], "uninstalling withdraws every command")
        for command: MPRemoteCommand in [center.playCommand, center.pauseCommand, center.nextTrackCommand,
                                         center.changePlaybackRateCommand] {
            XCTAssertNil(source.deliver(command), "\(command) still has a handler")
        }

        controller.playlist = nil
        controller.start()
        XCTAssertEqual(RemoteCommandOffer.read(center), offer(alwaysOffered), "installing again offers them again")
    }

    func testTheSystemRepeatAndShuffleCommandsShowTheSessionModes() throws {
        let playlist = FakePlaylist()
        playlist.canGoNext = false
        playlist.canGoPrevious = false
        controller.playlist = playlist
        controller.start()
        XCTAssertFalse(center.changeRepeatModeCommand.isEnabled, "no media, no repeat")
        XCTAssertFalse(center.changeShuffleModeCommand.isEnabled)
        controller.mediaOpen = true
        playlist.modes = PlaylistModes(repeat: .all, shuffle: true)
        controller.refresh()
        XCTAssertEqual(RemoteCommandOffer.read(center), offer(alwaysOffered + ["changeRepeatMode", "changeShuffleMode"]))
        XCTAssertEqual(RemoteCommandOffer.read(center),
                       RemoteCommandOffer.installed(next: false, previous: false, modes: true))
        XCTAssertEqual(center.changeRepeatModeCommand.currentRepeatType, .all)
        XCTAssertEqual(center.changeShuffleModeCommand.currentShuffleType, .items)
        XCTAssertEqual(SystemRemoteCommandSource.repeatMode(.one), .one)
        XCTAssertEqual(SystemRemoteCommandSource.repeatMode(.off), .off)
        // Without event details there is no mode to pass on.
        XCTAssertEqual(source.deliver(center.changeRepeatModeCommand), .commandFailed)
        XCTAssertEqual(source.deliver(center.changeShuffleModeCommand), .commandFailed)
        XCTAssertEqual(session.commands, [])
        controller.stop()
        XCTAssertFalse(center.changeRepeatModeCommand.isEnabled)
    }

    func testEachSystemCommandRunsItsOwnHandler() {
        controller.start()
        let sent: [(MPRemoteCommand, MPRemoteCommandHandlerStatus)] = [
            (center.pauseCommand, .success),
            (center.playCommand, .success),
            (center.togglePlayPauseCommand, .success),
            (center.stopCommand, .success),
            (center.skipForwardCommand, .success),
            (center.skipBackwardCommand, .success),
            // Without event details there is no position or rate to pass on.
            (center.changePlaybackPositionCommand, .commandFailed),
            (center.changePlaybackRateCommand, .commandFailed),
            // Without a playlist there is nothing to step to.
            (center.nextTrackCommand, .noSuchContent),
            (center.previousTrackCommand, .noSuchContent),
        ]
        for (command, status) in sent {
            XCTAssertEqual(source.deliver(command), status, "\(command)")
        }
        XCTAssertEqual(session.commands, [
            .setPaused(paused: true),
            .setPaused(paused: false),
            .togglePause,
            .close,
            .seek(seconds: 10, mode: .relative, precision: .exact),
            .seek(seconds: -10, mode: .relative, precision: .exact),
        ])

        let playlist = FakePlaylist()
        controller.playlist = playlist
        controller.refresh()
        XCTAssertEqual(source.deliver(center.nextTrackCommand), .success)
        XCTAssertEqual(source.deliver(center.previousTrackCommand), .success)
        XCTAssertEqual(playlist.steps, [.next, .previous])
    }
}
