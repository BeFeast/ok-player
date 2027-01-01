import AppKit
import XCTest
@testable import OKPlayerShell

/// Stands in for the video: takes keyboard focus as `VideoView` does.
private final class FocusTarget: NSView {
    override var acceptsFirstResponder: Bool { true }
}

/// The overlay over real AppKit views, in a window that is never shown: where
/// keyboard focus goes, how a press ends when the file ends under it, and what
/// the mute button asks the session for. Keys on the focused scrubber are the
/// player window's (`ShortcutWindowTests`).
final class TransportOverlayTests: XCTestCase {
    private var timer: ManualHideTimer!
    private var overlay: TransportOverlay!
    private var video: FocusTarget!
    private var window: NSWindow!
    private var dispatched: [Command] = []
    /// Every drag position the overlay asked the session's readout for.
    private var asked: [Double?] = []
    private var seekable = true
    private var reply: TransportView!

    override func setUpWithError() throws {
        try super.setUpWithError()
        _ = NSApplication.shared
        let decoded = try GoldenFixtures.decode(QueryReply.self, "transport/query-reply-transport.json")
        guard case .transport(let view) = decoded.result else { return XCTFail("not a transport reply") }
        reply = view
        timer = ManualHideTimer()
        overlay = TransportOverlay(hideTimer: timer)
        video = FocusTarget()
        let frame = NSRect(x: 0, y: 0, width: 640, height: 360)
        window = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        let root = NSView(frame: frame)
        window.contentView = root
        for view in [video!, overlay!] as [NSView] {
            view.frame = root.bounds
            root.addSubview(view)
        }
        overlay.focusReturn = video
        dispatched = []
        asked = []
        seekable = true
        overlay.dispatch = { [unowned self] command in self.dispatched.append(command) }
        overlay.query = { [unowned self] at in
            self.asked.append(at)
            var view = self.reply!
            view.seekable = self.seekable
            return view
        }
    }

    override func tearDown() {
        overlay.removeFromSuperview()
        window.close()
        super.tearDown()
    }

    private func snapshot(_ status: Status, duration: Double?) -> SessionSnapshot {
        var snapshot = SessionSnapshot()
        snapshot.status = status
        snapshot.source = MediaSource(kind: .local, location: "/Users/example/Movies/film.mkv")
        snapshot.duration = duration
        snapshot.timePos = duration.map { $0 / 4 }
        return snapshot
    }

    /// The scrubber has keyboard focus, as after a click on it.
    private func focusScrubber() {
        overlay.sessionChanged(snapshot(.playing, duration: 4000))
        XCTAssertTrue(window.makeFirstResponder(overlay.scrubber), "the shown scrubber takes focus")
        XCTAssertTrue(window.firstResponder === overlay.scrubber)
    }

    /// A pointer event over the middle of the scrubber, wherever layout put it.
    private func pointer(_ type: NSEvent.EventType) throws -> NSEvent {
        window.layoutIfNeeded()
        let bar = overlay.scrubber
        let point = bar.convert(NSPoint(x: bar.bounds.midX, y: bar.bounds.midY), to: nil)
        return try XCTUnwrap(NSEvent.mouseEvent(with: type, location: point, modifierFlags: [], timestamp: 0,
                                                windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                                clickCount: 1, pressure: 1))
    }

    func testControlsThatHideGiveTheScrubbersFocusBackToTheVideo() {
        focusScrubber()
        timer.elapse()
        XCTAssertFalse(overlay.isRevealed)
        XCTAssertTrue(window.firstResponder === video, "Left/Right would seek through hidden controls")
    }

    func testTimelineAndCenteredPlaybackStayReachableAcrossOverflowWidths() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("okp-osc-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }
        let client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path,
            configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path,
            hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")]))
        defer { overlay.queryLayout = nil; client.close() }
        overlay.queryLayout = { client.oscLayout(width: $0, slots: $1) }
        for id in ["subtitles", "audio", "chapters", "screenshot"] {
            overlay.addTrailingControl(NSButton(), id: id)
        }
        let state = snapshot(.playing, duration: 4000)
        let playlist = SessionPlaylist { _ in .noOp }
        let movie = PlaylistEntry(source: try XCTUnwrap(state.source), title: "Film")
        playlist.state = PlaylistState(items: [movie, movie], currentIndex: 0, nextIndex: 1, previousIndex: 1)
        overlay.playlist = playlist
        overlay.mediaTitle = { String(repeating: "A long title ", count: 18) }
        overlay.sessionChanged(state)
        for width: CGFloat in [440, 476, 580, 636, 728, 831, 832, 960, 1091, 1092, 1120, 1440, 440] {
            window.setContentSize(NSSize(width: width, height: 280))
            let host = try XCTUnwrap(window.contentView)
            overlay.frame = host.bounds
            host.layoutSubtreeIfNeeded()
            let panel = overlay.panel
            let play = overlay.playButton.frame
            let seek = overlay.scrubber.frame
            XCTAssertEqual(play.midX, panel.bounds.midX, accuracy: 0.5)
            XCTAssertGreaterThan(seek.minY, play.maxY)
            XCTAssertGreaterThan(seek.width, panel.bounds.width * 0.55)
            let extras: [NSView] = [overlay.artwork, overlay.titleLabel, overlay.detailLabel, overlay.volumeCapsule,
                                    overlay.chaptersButton, overlay.queueButton]
            let live = (overlay.slots.map(\.view) + extras).filter { !$0.isHidden }
            for (index, control) in live.enumerated() {
                XCTAssertFalse(control.frame.isEmpty)
                XCTAssertTrue(panel.bounds.contains(control.frame))
                for other in live.dropFirst(index + 1) {
                    XCTAssertFalse(control.frame.intersects(other.frame), "\(width) · \(control) and \(other)")
                }
            }
            XCTAssertEqual(overlay.playButton.convert(overlay.playButton.bounds, to: host).midX, host.bounds.midX, accuracy: 0.5)
            XCTAssertLessThan(overlay.titleLabel.frame.midX, play.midX)
            XCTAssertGreaterThan(overlay.muteButton.frame.midX, play.midX)
            XCTAssertEqual(overlay.queueButton.title, width >= 1092 ? "Up Next" : "")
            for button in [overlay.playButton, overlay.muteButton, overlay.moreButton, overlay.chaptersButton,
                           overlay.queueButton, overlay.queuePreviousButton, overlay.queueNextButton] {
                let point = button.convert(NSPoint(x: button.bounds.midX, y: button.bounds.midY), to: panel.superview)
                let hit = try XCTUnwrap(panel.hitTest(point))
                XCTAssertTrue(hit === button || hit.isDescendant(of: button))
            }
            if width == 440 { XCTAssertFalse(overlay.collapsed.isEmpty) }
            if width == 1120 { XCTAssertTrue(overlay.collapsed.isEmpty) }
        }
        overlay.playButton.performClick(nil)
        overlay.muteButton.performClick(nil)
        XCTAssertEqual(dispatched, [.togglePause, .toggleMute])
    }

    func testPanelActionsAndPlaylistStepsStayIndependentOfChapterSteps() throws {
        var commands: [Command] = []
        let playlist = SessionPlaylist { commands.append($0); return .noOp }
        overlay.playlist = playlist
        let state = snapshot(.paused, duration: 4000)
        let movie = PlaylistEntry(source: try XCTUnwrap(state.source), title: "Film")
        let blocked = PlaylistEntry(source: MediaSource(kind: .url, location: "okpjellyfin://hidden/Unavailable"),
                                    title: "Jellyfin item unavailable")
        playlist.state = PlaylistState(items: [movie, blocked], currentIndex: 0)
        overlay.sessionChanged(state)
        window.contentView?.layoutSubtreeIfNeeded()
        let center = overlay.playButton.frame.midX
        XCTAssertTrue(overlay.queuePreviousButton.isHidden)
        XCTAssertTrue(overlay.queueNextButton.isHidden)
        XCTAssertFalse(overlay.chaptersButton.isHidden)
        var tabs: [UpNextPanel.Tab] = []
        overlay.onChapters = { tabs.append(.chapters) }
        overlay.onQueue = { tabs.append(.upNext) }
        overlay.chaptersButton.performClick(nil)
        overlay.showPanel(.chapters)
        XCTAssertEqual(overlay.chaptersButton.state, .on)
        XCTAssertEqual(overlay.queueButton.state, .off)
        overlay.queueButton.performClick(nil)
        overlay.showPanel(.upNext)
        XCTAssertEqual(tabs, [.chapters, .upNext])
        XCTAssertEqual(overlay.chaptersButton.state, .off)
        XCTAssertEqual(overlay.queueButton.state, .on)
        playlist.state.items.append(movie)
        playlist.state.nextIndex = 2
        playlist.state.previousIndex = 2
        reply.chapterTicks = []
        overlay.sessionChanged(state)
        window.contentView?.layoutSubtreeIfNeeded()
        XCTAssertTrue(overlay.chaptersButton.isHidden)
        XCTAssertFalse(overlay.queueNextButton.isHidden)
        XCTAssertFalse(overlay.queuePreviousButton.isHidden)
        XCTAssertEqual(overlay.playButton.frame.midX, center)
        overlay.queueNextButton.performClick(nil)
        overlay.queuePreviousButton.performClick(nil)
        XCTAssertEqual(commands, [.playlist(action: .next), .playlist(action: .previous)])
        XCTAssertTrue(dispatched.isEmpty)
    }

    func testAScrubberThatCanNoLongerSeekGivesItsFocusBack() {
        focusScrubber()
        seekable = false
        overlay.sessionChanged(snapshot(.ended, duration: nil))
        XCTAssertFalse(overlay.scrubber.isEnabled)
        XCTAssertTrue(window.firstResponder === video)
    }

    /// A film that went on by itself after an update can be stopped before it plays. Only the registry says so.
    func testThePlayButtonFollowsTheRegistryWhileSomethingOpens() {
        for enabled in [true, false] {
            overlay.playPauseEnabled = { enabled }
            overlay.sessionChanged(snapshot(.opening, duration: nil))
            XCTAssertEqual(overlay.playButton.isEnabled, enabled)
            XCTAssertEqual(overlay.playButton.accessibilityLabel(), enabled ? "Pause" : "Play")
            XCTAssertEqual(overlay.elapsedLabel.stringValue, "--:--")
            overlay.playButton.performClick(nil)
            XCTAssertEqual(dispatched, enabled ? [.togglePause] : [])
            dispatched = []
        }
        overlay.playPauseEnabled = { true }
        var failed = snapshot(.ended, duration: 4000)
        failed.endReason = .error
        overlay.sessionChanged(failed)
        XCTAssertFalse(overlay.playButton.isEnabled, "what failed to open has its own Retry")
    }

    func testOpeningAndFailedLoadsCannotExposeThePreviousClockOrSeek() {
        // The query can still carry the previous duration, even for the same source.
        focusScrubber()
        XCTAssertEqual(overlay.elapsedLabel.stringValue, reply.elapsed)
        for status in [Status.opening, .ended] {
            var state = snapshot(status, duration: 4000)
            if status == .ended { state.endReason = .error }
            overlay.sessionChanged(state)
            XCTAssertEqual(overlay.transport, reply, "Only the displayed controls should change")
            XCTAssertEqual(overlay.elapsedLabel.stringValue, "--:--")
            XCTAssertEqual(overlay.trailingLabel.title, "--:--")
            overlay.trailingLabel.performClick(nil)
            XCTAssertEqual(overlay.trailingLabel.title, "--:--")
            XCTAssertFalse(overlay.playButton.isEnabled)
            XCTAssertFalse(overlay.scrubber.isEnabled)
            XCTAssertFalse(overlay.scrubber.accessibilityPerformIncrement())
            XCTAssertEqual(overlay.scrubber.progress, 0)
            XCTAssertEqual(overlay.scrubber.buffered, 0)
            XCTAssertTrue(overlay.scrubber.ticks.isEmpty)
            XCTAssertTrue(window.firstResponder === video)
            XCTAssertTrue(overlay.fullscreenButton.isEnabled)
        }
        XCTAssertTrue(dispatched.isEmpty)

        for status in [Status.playing, .paused, .ended] {
            var state = snapshot(status, duration: 4000)
            state.buffering = status != .ended
            if status == .ended { state.endReason = .eof }
            overlay.sessionChanged(state)
            XCTAssertEqual(overlay.elapsedLabel.stringValue, reply.elapsed)
            XCTAssertEqual(overlay.trailingLabel.title, reply.total)
            XCTAssertTrue(overlay.playButton.isEnabled)
            XCTAssertTrue(overlay.scrubber.isEnabled)
        }
    }

    func testFailureCardAtEOFKeepsPlaybackUnavailableUntilTheCardClears() throws {
        let root = try XCTUnwrap(window.contentView)
        let status = StatusOverlay(frame: root.bounds)
        root.addSubview(status)
        var ended = snapshot(.ended, duration: 4000)
        ended.endReason = .eof
        status.show(.failure(StatusTests.card))
        overlay.sessionChanged(ended)
        XCTAssertEqual(overlay.elapsedLabel.stringValue, "--:--")
        XCTAssertFalse(overlay.playButton.isEnabled)
        XCTAssertFalse(overlay.scrubber.isEnabled)
        XCTAssertFalse(status.cardPanel.isHidden)
        status.show(.clear)
        overlay.sessionChanged(ended)
        XCTAssertEqual(overlay.elapsedLabel.stringValue, reply.elapsed)
        XCTAssertTrue(overlay.playButton.isEnabled)
    }

    /// `Player.fail` shows a shell failure through the status layer and sends no
    /// session snapshot. The transport must still follow the card at EOF, and
    /// recover when an accepted open clears it (#1155).
    func testShellFailureWithoutASessionEventFreezesAndRestoresTheTransportAtEOF() throws {
        let root = try XCTUnwrap(window.contentView)
        let status = StatusOverlay(frame: root.bounds)
        root.addSubview(status)
        var ended = snapshot(.ended, duration: 4000)
        ended.endReason = .eof
        overlay.sessionChanged(ended)
        XCTAssertTrue(overlay.playButton.isEnabled, "An ordinary EOF can replay")
        XCTAssertEqual(overlay.elapsedLabel.stringValue, reply.elapsed)

        status.show(.shellFailure("The playback engine quit."))
        XCTAssertFalse(status.cardPanel.isHidden)
        XCTAssertEqual(overlay.elapsedLabel.stringValue, "--:--")
        XCTAssertFalse(overlay.playButton.isEnabled)
        XCTAssertFalse(overlay.scrubber.isEnabled)

        status.show(.clear)
        XCTAssertEqual(overlay.elapsedLabel.stringValue, reply.elapsed)
        XCTAssertTrue(overlay.playButton.isEnabled)
        XCTAssertTrue(overlay.scrubber.isEnabled)
    }

    /// A card in another window's status layer does not touch this transport.
    func testAnotherWindowsFailureCardLeavesThisTransportAlone() throws {
        var ended = snapshot(.ended, duration: 4000)
        ended.endReason = .eof
        overlay.sessionChanged(ended)
        let elsewhere = StatusOverlay(frame: NSRect(x: 0, y: 0, width: 300, height: 200))
        let other = NSView(frame: elsewhere.frame)
        other.addSubview(elsewhere)
        elsewhere.show(.shellFailure("Another window failed."))
        XCTAssertTrue(overlay.playButton.isEnabled)
        XCTAssertEqual(overlay.elapsedLabel.stringValue, reply.elapsed)
    }

    func testFailedLoadCancelsAnActiveScrubEvenWithoutANewTransportReply() throws {
        overlay.sessionChanged(snapshot(.playing, duration: 4000))
        overlay.scrubber.mouseDown(with: try pointer(.leftMouseDown))
        XCTAssertEqual(overlay.autoHide.pins, 1)
        dispatched.removeAll()
        overlay.query = { _ in nil }
        var failed = snapshot(.ended, duration: 4000)
        failed.endReason = .error
        overlay.sessionChanged(failed)
        XCTAssertEqual(overlay.autoHide.pins, 0)
        XCTAssertFalse(overlay.playButton.isEnabled)
        XCTAssertEqual(overlay.elapsedLabel.stringValue, "--:--")
        overlay.scrubber.mouseUp(with: try pointer(.leftMouseUp))
        XCTAssertTrue(dispatched.isEmpty)

        overlay.sessionChanged(snapshot(.playing, duration: 4000))
        overlay.trailingLabel.performClick(nil)
        XCTAssertEqual(overlay.trailingLabel.title, "--:--")
        XCTAssertFalse(overlay.scrubber.isEnabled)
        overlay.query = { [unowned self] _ in self.reply }
        overlay.sessionChanged(snapshot(.playing, duration: 4000))
        XCTAssertEqual(overlay.elapsedLabel.stringValue, reply.elapsed)
        XCTAssertEqual(overlay.trailingLabel.title, reply.remaining)
        XCTAssertTrue(overlay.scrubber.isEnabled)
    }

    func testTheFileEndingUnderAPressEndsTheDragAndReleasesItsHold() throws {
        overlay.sessionChanged(snapshot(.playing, duration: 4000))
        overlay.scrubber.mouseDown(with: try pointer(.leftMouseDown))
        XCTAssertEqual(overlay.autoHide.pins, 1, "the drag holds the controls up")
        guard case .seek(seconds: _, mode: .absolute, precision: .keyframe)? = dispatched.last else {
            return XCTFail("the press did not seek: \(dispatched)")
        }

        // The file ends under the held pointer: libmpv unloads it, so there is no
        // duration and nothing to seek.
        seekable = false
        overlay.sessionChanged(snapshot(.ended, duration: nil))
        XCTAssertFalse(overlay.scrubber.isEnabled)
        XCTAssertEqual(overlay.autoHide.pins, 0, "the ended drag no longer holds the controls")

        // The pointer is over the bar when the press is let go, which holds the
        // controls on its own; the late release must not take that hold away.
        overlay.autoHide.pin()
        overlay.scrubber.mouseUp(with: try pointer(.leftMouseUp))
        XCTAssertFalse(overlay.scrubber.isPressed, "the release reached the disabled bar")
        XCTAssertEqual(overlay.autoHide.pins, 1)
        XCTAssertEqual(dispatched.count, 1, "nothing to seek in a file that is gone")
        overlay.autoHide.unpin()

        // The next file shows its own playhead, not the old drag position.
        seekable = true
        asked = []
        overlay.sessionChanged(snapshot(.playing, duration: 600))
        XCTAssertEqual(asked, [nil])
    }

    func testPreviousAndNextFollowChaptersAndRunTheirActions() {
        var steps: [String] = []
        overlay.sessionChanged(snapshot(.playing, duration: 600))
        XCTAssertEqual(overlay.previousButton.toolTip, "Previous chapter")
        XCTAssertEqual(overlay.nextButton.toolTip, "Next chapter")
        XCTAssertFalse(overlay.previousButton.isEnabled, "no action, no chapters")
        XCTAssertFalse(overlay.nextButton.isEnabled)
        overlay.onPrevious = { steps.append("previous") }
        overlay.onNext = { steps.append("next") }
        XCTAssertFalse(overlay.previousButton.isEnabled, "a chapterless clip has nothing to step to")
        XCTAssertFalse(overlay.nextButton.isEnabled)

        overlay.chapterSteps = (previous: true, next: true)
        XCTAssertTrue(overlay.previousButton.isEnabled)
        XCTAssertTrue(overlay.nextButton.isEnabled)
        overlay.nextButton.performClick(nil)
        overlay.previousButton.performClick(nil)
        XCTAssertEqual(steps, ["next", "previous"])
        XCTAssertTrue(dispatched.isEmpty, "stepping runs through the chapter action handler")

        overlay.chapterSteps = (previous: false, next: false)
        XCTAssertFalse(overlay.previousButton.isEnabled)
        XCTAssertFalse(overlay.nextButton.isEnabled)
        overlay.chapterSteps = (previous: true, next: true)
        overlay.onNext = nil
        XCTAssertTrue(overlay.previousButton.isEnabled)
        XCTAssertFalse(overlay.nextButton.isEnabled, "no action, no button")
    }

    func testTheControlsNeverHoldTheWindowToTheirOwnWidth() {
        // A window keeps the size it is given at the window-size-stay-put priority;
        // anything stronger inside it wins, so the content stands in for a window here.
        let container = NSView(frame: NSRect(x: 0, y: 0, width: 2000, height: 1000))
        let content = NSView()
        let controls = TransportOverlay(hideTimer: ManualHideTimer())
        for view in [content, controls] { view.translatesAutoresizingMaskIntoConstraints = false }
        container.addSubview(content)
        content.addSubview(controls)
        let width = content.widthAnchor.constraint(equalToConstant: 1500)
        let height = content.heightAnchor.constraint(equalToConstant: 600)
        for size in [width, height] { size.priority = .windowSizeStayPut }
        NSLayoutConstraint.activate([
            content.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            content.topAnchor.constraint(equalTo: container.topAnchor),
            width, height,
            controls.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            controls.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            controls.topAnchor.constraint(equalTo: content.topAnchor),
            controls.bottomAnchor.constraint(equalTo: content.bottomAnchor),
        ])
        container.layoutSubtreeIfNeeded()
        XCTAssertEqual(content.frame.width, 1500, accuracy: 0.5, "the window keeps the width it was given")
        XCTAssertEqual(controls.panel.frame.width, 1280, accuracy: 0.5, "the bar stops at its widest")

        width.constant = 700
        container.layoutSubtreeIfNeeded()
        XCTAssertEqual(content.frame.width, 700, accuracy: 0.5)
        XCTAssertEqual(controls.panel.frame.width, 668, accuracy: 0.5, "a narrower window keeps 16 points each side")
    }

    /// #1004: VoiceOver or an AX client stepping the Seek slider seeks by the
    /// same registry step as the arrow keys and Playback ▸ Seek Forward/Back.
    func testAccessibilityIncrementAndDecrementRunTheSeekStepCommands() {
        overlay.sessionChanged(snapshot(.paused, duration: 4000))
        XCTAssertEqual(overlay.scrubber.accessibilityRole(), .slider)
        XCTAssertTrue(overlay.scrubber.accessibilityPerformIncrement())
        XCTAssertTrue(overlay.scrubber.accessibilityPerformDecrement())
        XCTAssertEqual(dispatched, [.invokeCommand(id: "seek-forward"), .invokeCommand(id: "seek-back")])

        // Nothing to seek: the action reports failure and sends nothing.
        seekable = false
        overlay.sessionChanged(snapshot(.ended, duration: nil))
        dispatched = []
        XCTAssertFalse(overlay.scrubber.accessibilityPerformIncrement())
        XCTAssertTrue(dispatched.isEmpty)
    }

    /// VoiceOver on the Seek slider says the time and the length beside it, follows a
    /// drag, and says nothing of the file before while the next one opens.
    func testTheSeekSliderTellsVoiceOverTheTime() throws {
        let bar = overlay.scrubber
        overlay.query = { [unowned self] at in
            var view = self.reply!
            if at != nil { view.elapsed = "33:20" }
            return view
        }
        overlay.sessionChanged(snapshot(.playing, duration: 4000))
        XCTAssertEqual(bar.accessibilityValueDescription(), "16:40 of 01:06:40")
        XCTAssertEqual((bar.accessibilityValue() as? NSNumber)?.doubleValue, reply.progress)
        bar.mouseDown(with: try pointer(.leftMouseDown))
        XCTAssertEqual(bar.accessibilityValueDescription(), "33:20 of 01:06:40")
        bar.mouseUp(with: try pointer(.leftMouseUp))
        XCTAssertEqual(bar.accessibilityValueDescription(), "16:40 of 01:06:40")

        overlay.sessionChanged(snapshot(.opening, duration: nil))
        XCTAssertNil(bar.accessibilityValueDescription())
        XCTAssertNil(bar.accessibilityValue())

        reply.total = "--:--"
        overlay.sessionChanged(snapshot(.playing, duration: nil))
        XCTAssertEqual(bar.accessibilityValueDescription(), "16:40", "a stream without a known length")
    }

    func testTheMuteButtonAsksTheSessionToToggleMute() {
        overlay.sessionChanged(snapshot(.playing, duration: 4000))
        overlay.muteButton.performClick(nil)
        XCTAssertEqual(dispatched, [.toggleMute])
    }

    /// A left press over `view` at `fraction` of its width, offered to the overlay
    /// first, as the player window does before AppKit's own dispatch.
    private func press(_ view: NSView, at fraction: CGFloat = 0.5,
                       modifiers: NSEvent.ModifierFlags = [.option]) throws -> Bool {
        window.layoutIfNeeded()
        let point = view.convert(NSPoint(x: view.bounds.width * fraction, y: view.bounds.midY), to: nil)
        return try press(atWindowPoint: point, modifiers: modifiers)
    }

    private func press(atWindowPoint point: NSPoint, modifiers: NSEvent.ModifierFlags = [.option]) throws -> Bool {
        func press(at location: NSPoint) throws -> NSEvent {
            try XCTUnwrap(NSEvent.mouseEvent(with: .leftMouseDown, location: location, modifierFlags: modifiers,
                                             timestamp: 0, windowNumber: window.windowNumber, context: nil,
                                             eventNumber: 0, clickCount: 1, pressure: 1))
        }
        var event = try press(at: point)
        // The window is never shown, so AppKit may not resolve the event's window;
        // the overlay then reads the location in screen coordinates, as for a CGEvent.
        if event.window == nil { event = try press(at: window.convertPoint(toScreen: point)) }
        return overlay.handleWindowInput(event)
    }

    /// Inline volume is available as soon as the controls are revealed.
    private func showControls() {
        overlay.sessionChanged(snapshot(.playing, duration: 4000))
        window.contentView?.layoutSubtreeIfNeeded()
        dispatched = []
    }

    func testOptionClickOnTheSpeakerSetsExactlyUnityInsteadOfMuting() throws {
        showControls()
        XCTAssertTrue(try press(overlay.muteButton), "the overlay takes the press before the button")
        XCTAssertEqual(dispatched, [.setVolume(volume: 100)])
        XCTAssertFalse(overlay.volumeCapsule.isHidden, "the capsule shows the new level")
    }

    func testOptionClickOnTheOpenSliderSetsExactlyUnityInsteadOfItsPosition() throws {
        showControls()
        XCTAssertTrue(try press(overlay.volumeSlider, at: 0.25))
        XCTAssertEqual(dispatched, [.setVolume(volume: 100)])
    }

    /// Negative control: without Option the press is the control's own, so the
    /// speaker still mutes and the slider still follows the pointer.
    func testAPlainPressStaysWithTheSpeakerAndTheSlider() throws {
        showControls()
        XCTAssertFalse(try press(overlay.muteButton, modifiers: []))
        XCTAssertFalse(try press(overlay.muteButton, modifiers: [.command]))
        XCTAssertTrue(dispatched.isEmpty)
        overlay.muteButton.performClick(nil)
        XCTAssertEqual(dispatched, [.toggleMute])
        XCTAssertFalse(try press(overlay.volumeSlider, at: 0.25, modifiers: []))
        XCTAssertEqual(dispatched, [.toggleMute])
    }

    func testOptionClickIsLeftAloneAwayFromTheVolumeHiddenOrDisconnected() throws {
        showControls()
        // Over the video, well above the controls.
        let video = overlay.convert(NSPoint(x: overlay.bounds.midX, y: overlay.bounds.maxY - 12), to: nil)
        XCTAssertFalse(try press(atWindowPoint: video), "Option-click over the video is not a volume reset")
        overlay.acceptsUnityReset = false
        XCTAssertFalse(try press(overlay.muteButton))
        overlay.acceptsUnityReset = true
        // The session projects controls that take no clicks.
        reply.osc.revealed.hitTestable = false
        reply.osc.hidden.hitTestable = false
        overlay.sessionChanged(snapshot(.paused, duration: 4000))
        XCTAssertFalse(try press(overlay.muteButton), "controls without hit-testing take no clicks")
        XCTAssertTrue(dispatched.isEmpty)
    }

    func testTheExactVolumeFieldHoldsOnlyTheNumberAndTheUnitSitsBesideIt() throws {
        showControls()
        let field = overlay.volumeReadout
        let shown = VolumeEntry.display(reply.volume.readout)
        XCTAssertEqual(field.stringValue, shown.number)
        XCTAssertFalse(field.stringValue.hasSuffix("%"))
        XCTAssertEqual(field.unit.stringValue, shown.unit)
        XCTAssertTrue(field.unit.isDescendant(of: overlay.volumeCapsule))
        XCTAssertEqual(field.frame.maxX, field.unit.frame.minX, "the unit starts where the number ends")
        let widest = ("130.0" as NSString).size(withAttributes: [.font: field.font!]).width
        XCTAssertLessThanOrEqual(widest, field.frame.width - 4, "the widest value fits beside the unit")
    }

    func testEnteringTheExactVolumeSelectsItAndTypingIsFilteredToANumber() throws {
        showControls()
        let field = overlay.volumeReadout
        field.beginEntry()
        let editor = try XCTUnwrap(field.currentEditor() as? NSTextView)
        XCTAssertEqual(editor.selectedRange(), NSRange(location: 0, length: (editor.string as NSString).length),
                       "the whole value is selected")
        editor.insertText("4x2,5", replacementRange: editor.selectedRange())
        XCTAssertEqual(editor.string, "42.5")
        window.makeFirstResponder(video)
        XCTAssertEqual(dispatched, [.setVolume(volume: 42.5)])
    }

    /// Negative control: an entry with no digits commits nothing.
    func testAnEntryWithoutDigitsCommitsNothing() throws {
        showControls()
        let field = overlay.volumeReadout
        field.beginEntry()
        let editor = try XCTUnwrap(field.currentEditor() as? NSTextView)
        editor.insertText("loud", replacementRange: editor.selectedRange())
        XCTAssertEqual(editor.string, "")
        window.makeFirstResponder(video)
        XCTAssertTrue(dispatched.isEmpty)
    }

    func testTheSpeakerTooltipNamesTheGestureAndTheLabelStaysPlain() {
        showControls()
        XCTAssertEqual(overlay.muteButton.toolTip, "Mute (M) · Option-click: 100%")
        XCTAssertEqual(overlay.muteButton.accessibilityLabel(), "Mute")
    }

    func testSpeakerShowsGainChangesAndKeepsMuteActionDistinct() throws {
        reply.volume.level = 15
        showControls()
        let low = try XCTUnwrap(overlay.muteButton.image)
        reply.volume.level = 90
        overlay.sessionChanged(snapshot(.playing, duration: 4000))
        let high = try XCTUnwrap(overlay.muteButton.image)
        XCTAssertFalse(low === high)
        XCTAssertEqual(overlay.muteButton.accessibilityLabel(), "Mute")
        reply.volume.muted = true
        overlay.sessionChanged(snapshot(.playing, duration: 4000))
        XCTAssertFalse(overlay.muteButton.image === high)
        XCTAssertEqual(overlay.muteButton.accessibilityLabel(), "Unmute")
        XCTAssertNil(overlay.speedButton.image)
        XCTAssertEqual(overlay.speedButton.alignment, .center)
    }
}
