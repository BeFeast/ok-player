import AppKit
import XCTest
@testable import OKPlayerShell

/// A player window that is in fullscreen when the test flags it, so routing can
/// be checked without moving a window to a new Space.
private final class FlaggedWindow: PlayerWindow {
    var flagged = false
    override var isInFullscreen: Bool { flagged }
}

/// The session's window rules as the test answers them: the fits it hands out
/// once each, and core's click rules.
private final class StandInRules: WindowRules {
    struct FitRequest {
        var minSize: CGSize
        var chrome: CGSize
    }

    var fits: [CGRect] = []
    var manualFit: CGRect?
    private(set) var fitRequests: [FitRequest] = []

    func windowFit(video: VideoGeometry, backingScale: CGFloat, visibleFrame: CGRect,
                   minSize: CGSize, chrome: CGSize) -> CGRect? { manualFit }

    func initialWindowFit(backingScale: CGFloat, visibleFrame: CGRect, minSize: CGSize, chrome: CGSize) -> CGRect? {
        fitRequests.append(FitRequest(minSize: minSize, chrome: chrome))
        return fits.isEmpty ? nil : fits.removeFirst()
    }

    func videoClickIntent(clickCount: Int) -> VideoClickIntent { WindowBehaviourTests.coreRules(clickCount) }
}

/// A held single click the test releases by hand, at most once.
private final class HeldClick: ClickTimer {
    private var body: (() -> Void)?

    init(body: @escaping () -> Void) { self.body = body }

    func cancel() { body = nil }

    func fire() {
        let body = self.body
        self.body = nil
        body?()
    }
}

/// The window behaviour of #881 on a real `PlayerWindow` and video view, laid
/// out like the app's (the control bar 48 points under the video): keys pressed
/// on the video, clicks on it, the session's fit, the resize rule and the
/// chrome that follows the OSC.
final class PlayerWindowControllerTests: XCTestCase {
    private var window: FlaggedWindow!
    private var controller: PlayerWindowController!
    private var video: VideoView!
    private var rules: StandInRules!
    private var held: [HeldClick] = []
    private var fullscreenToggles = 0
    private var pauses = 0

    private let wide = VideoGeometry(width: 640, height: 360, displayAspect: 16 / 9)

    override func setUpWithError() throws {
        _ = NSApplication.shared
        window = FlaggedWindow(contentRect: NSRect(x: 0, y: 0, width: 960, height: 580), styleMask: PlayerWindow.style,
                               backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.minSize = NSSize(width: 420, height: 280)
        controller = PlayerWindowController(window: window)
        controller.toggleFullscreen = { [unowned self] in self.fullscreenToggles += 1 }
        let surface = try XCTUnwrap(GLSurface.make(), "no OpenGL pixel format for the video view")
        video = VideoView(surface: surface)
        let root = NSView()
        window.contentView = root
        video.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(video)
        NSLayoutConstraint.activate([
            video.topAnchor.constraint(equalTo: root.topAnchor),
            video.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            video.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            video.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -48),
        ])
        controller.install(in: root, videoArea: video)
        rules = StandInRules()
        controller.connect(rules, togglePause: { [unowned self] in self.pauses += 1 }) { [unowned self] _, body in
            let click = HeldClick(body: body)
            self.held.append(click)
            return click
        }
    }

    override func tearDown() {
        video?.shutdown()
        window?.close()
        controller = nil
        window = nil
        video = nil
    }

    private func key(_ characters: String, keyCode: UInt16, modifiers: NSEvent.ModifierFlags = []) throws -> NSEvent {
        try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers, timestamp: 0,
                                       windowNumber: window.windowNumber, context: nil, characters: characters,
                                       charactersIgnoringModifiers: characters, isARepeat: false, keyCode: keyCode))
    }

    private func release(clickCount: Int) throws {
        let event = try XCTUnwrap(NSEvent.mouseEvent(with: .leftMouseUp, location: NSPoint(x: 100, y: 200),
                                                     modifierFlags: [], timestamp: 0,
                                                     windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                                     clickCount: clickCount, pressure: 0))
        video.mouseUp(with: event)
    }

    private func playing(_ video: VideoGeometry?) -> SessionSnapshot {
        SessionSnapshot(status: video == nil ? .opening : .playing,
                        source: MediaSource(kind: .local, location: "/media/clip.mp4"), title: "clip.mp4", video: video)
    }

    private var contentFrame: CGRect { window.contentRect(forFrameRect: window.frame) }

    func testResizeCueFollowsNativeEdgesWithoutTakingClicks() throws {
        let root = try XCTUnwrap(window.contentView)
        root.layoutSubtreeIfNeeded()
        let cue = try XCTUnwrap(root.subviews.compactMap { $0 as? WindowResizeHighlight }.first)
        XCTAssertTrue(root.trackingAreas.contains { ($0.owner as? NSView) === cue })
        let shadow = window.hasShadow
        func hover(_ x: CGFloat, _ y: CGFloat) throws {
            let event = try XCTUnwrap(NSEvent.mouseEvent(with: .mouseMoved, location: NSPoint(x: x, y: y),
                modifierFlags: [], timestamp: 0, windowNumber: window.windowNumber,
                context: nil, eventNumber: 0, clickCount: 0, pressure: 0))
            cue.mouseMoved(with: event)
        }
        let w = root.bounds.width, h = root.bounds.height
        XCTAssertTrue(cue.isHidden)
        for x in [2, w / 2, w - 2] {
            for y in [2, h / 2, h - 2] {
                try hover(x, y)
                if x == w / 2 && y == h / 2 {
                    XCTAssertTrue(cue.isHidden)
                } else {
                    XCTAssertFalse(cue.isHidden)
                    XCTAssertTrue(cue.segment.contains(NSPoint(x: x, y: y)))
                    XCTAssertNil(cue.hitTest(NSPoint(x: x, y: y)))
                }
            }
        }
        try hover(16, h - 15)
        XCTAssertTrue(cue.isHidden)
        try hover(3, h - 3)
        XCTAssertEqual(cue.segment, NSRect(x: 0, y: h - 26, width: 26, height: 26))
        NotificationCenter.default.post(name: NSWindow.didResignKeyNotification, object: window)
        XCTAssertTrue(cue.isHidden)
        window.flagged = true
        try hover(1, h / 2)
        XCTAssertTrue(cue.isHidden)
        window.flagged = false
        window.isMiniPlayer = true
        try hover(1, h / 2)
        XCTAssertTrue(cue.isHidden)
        XCTAssertEqual(window.hasShadow, shadow)
    }

    func testWebSourceUsesARealTitleOrTheAppNameOnly() {
        let source = MediaSource(kind: .url, location: "https:///watch?clip=1")
        // The opening path assigns the native window title before the first snapshot.
        window.title = OpenNotice.windowTitle(loaded: source)
        XCTAssertEqual(window.title, "OK Player")
        var state = SessionSnapshot(status: .opening, source: source)
        controller.sessionChanged(state)
        XCTAssertEqual(controller.titleChrome.title, "OK Player")
        state.status = .ended
        state.endReason = .error
        for title in ["Untitled media", "  ", source.location, "https:///alternate"] {
            state.title = title
            controller.sessionChanged(state)
            XCTAssertEqual(controller.titleChrome.title, "OK Player")
            XCTAssertEqual(window.title, "OK Player")
        }
        state.title = "Winter tide"
        controller.sessionChanged(state)
        XCTAssertEqual(controller.titleChrome.title, "Winter tide")
        XCTAssertEqual(window.title, "Winter tide — OK Player")
        state.title = "https:///watch Live performance"
        controller.sessionChanged(state)
        XCTAssertEqual(controller.titleChrome.title, "https:///watch Live performance")
        XCTAssertEqual(window.title, "https:///watch Live performance — OK Player")

        controller.sessionChanged(SessionSnapshot(status: .opening,
                                                  source: MediaSource(kind: .local, location: "film.mkv")))
        XCTAssertEqual(window.title, "film.mkv — OK Player")
    }

    func testExplicitFitSizesActualVideoAreaFromRotatedDimensions() {
        let workArea = CGRect(x: 0, y: 0, width: 1200, height: 950)
        controller.verificationWorkArea = workArea
        controller.sessionChanged(playing(wide))
        let original = window.frame
        let rotated = VideoGeometry(width: 360, height: 640, displayAspect: 9 / 16)
        rules.manualFit = CGRect(x: 352, y: 60, width: 440, height: 830)
        controller.fitWindow(to: rotated)
        window.contentView?.layoutSubtreeIfNeeded()
        XCTAssertNotEqual(window.frame.size, original.size)
        XCTAssertTrue(workArea.contains(window.frame))
        XCTAssertEqual(video.bounds.width / video.bounds.height, 9 / 16, accuracy: 0.025)
    }

    // MARK: Fullscreen command routing

    func testFPressedOnTheVideoTogglesFullscreenInAWindowAndInFullscreen() throws {
        XCTAssertTrue(window.makeFirstResponder(video))
        window.sendEvent(try key("f", keyCode: 3))
        XCTAssertEqual(fullscreenToggles, 1)
        window.flagged = true
        window.sendEvent(try key("f", keyCode: 3))
        XCTAssertEqual(fullscreenToggles, 2, "F leaves fullscreen too")
    }

    func testEscapePressedOnTheVideoLeavesFullscreenAndNeverEntersIt() throws {
        XCTAssertTrue(window.makeFirstResponder(video))
        window.sendEvent(try key("\u{1b}", keyCode: WindowKeys.escapeKeyCode))
        XCTAssertEqual(fullscreenToggles, 0, "Escape in a window must not enter fullscreen")
        window.flagged = true
        window.sendEvent(try key("\u{1b}", keyCode: WindowKeys.escapeKeyCode))
        XCTAssertEqual(fullscreenToggles, 1)
    }

    func testEveryKeyPressTheWindowReceivesIsReportedBeforeItIsHandled() throws {
        var reported: [Int] = []
        window.onKeyDown = { [unowned self] in reported.append(self.fullscreenToggles) }
        XCTAssertTrue(window.makeFirstResponder(video))
        window.sendEvent(try key("f", keyCode: 3))
        // Space and X run nothing here (no shortcut table): both are still reported.
        window.sendEvent(try key(" ", keyCode: 49))
        window.sendEvent(try key("x", keyCode: 7))
        XCTAssertEqual(reported, [0, 1, 1], "each press is reported once, before F toggles fullscreen")
        let release = try XCTUnwrap(NSEvent.keyEvent(with: .keyUp, location: .zero, modifierFlags: [], timestamp: 0,
                                                     windowNumber: window.windowNumber, context: nil, characters: "f",
                                                     charactersIgnoringModifiers: "f", isARepeat: false, keyCode: 3))
        window.sendEvent(release)
        XCTAssertEqual(reported.count, 3, "a key release is not a press")
    }

    func testControlCommandFIsTheWindowsFullScreenKeyEquivalent() throws {
        XCTAssertTrue(window.makeFirstResponder(video))
        XCTAssertTrue(window.performKeyEquivalent(with: try key("f", keyCode: 3, modifiers: [.command, .control])))
        XCTAssertEqual(fullscreenToggles, 1)
        XCTAssertFalse(window.performKeyEquivalent(with: try key("f", keyCode: 3, modifiers: [.command])),
                       "Command-F is Find")
        XCTAssertEqual(fullscreenToggles, 1)
    }

    func testFullscreenRestoresTheRequestedFrameAfterNativeGeometryChanges() {
        controller.verificationWorkArea = CGRect(x: 0, y: 0, width: 1200, height: 950)
        window.setFrame(CGRect(x: 192, y: 218, width: 640, height: 360), display: false)
        let standard = window.frame
        let nativeFrame = CGRect(x: 32, y: 172, width: 960, height: 540)
        let center = NotificationCenter.default
        controller.toggleFullscreen = { [unowned self] in
            self.window.setFrame(nativeFrame, display: false)
            center.post(name: NSWindow.willEnterFullScreenNotification, object: self.window)
            self.window.flagged = true
            center.post(name: NSWindow.didEnterFullScreenNotification, object: self.window)
        }
        XCTAssertTrue(controller.perform(.toggleFullscreen))

        let restored = expectation(description: "Restored standard frame after AppKit exits fullscreen")
        controller.onFullscreenChanged = { [unowned self] entered in
            XCTAssertFalse(entered)
            XCTAssertEqual(self.window.frame, standard)
            restored.fulfill()
        }
        center.post(name: NSWindow.willExitFullScreenNotification, object: window)
        window.flagged = false
        center.post(name: NSWindow.didExitFullScreenNotification, object: window)
        window.setFrame(nativeFrame, display: false)
        wait(for: [restored], timeout: 2)
        XCTAssertEqual(window.frame, standard)
    }

    func testFailedNativeFullscreenRestoresThePinnedWindowLevel() {
        controller.togglePin()
        XCTAssertTrue(controller.isPinned)
        XCTAssertEqual(window.level, .floating)

        NotificationCenter.default.post(name: NSWindow.willEnterFullScreenNotification, object: window)
        XCTAssertTrue(controller.isPinned)
        XCTAssertEqual(window.level, .normal)
        XCTAssertFalse(controller.canTogglePin)
        controller.togglePin()
        XCTAssertTrue(controller.isPinned, "ignore a pin action delivered during the native transition")

        controller.fullscreenFailed()
        XCTAssertTrue(controller.isPinned)
        XCTAssertEqual(window.level, .floating)
        XCTAssertTrue(controller.canTogglePin)
    }

    func testNativeFullscreenDisablesPinEvenBeforeTheChromeUpdates() {
        window.flagged = true
        XCTAssertFalse(controller.canTogglePin)
        controller.togglePin()
        XCTAssertFalse(controller.isPinned)
    }

    // MARK: Clicks on the video

    func testASingleClickPausesAfterTheIntervalAndADoubleClickOnlyTogglesFullscreen() throws {
        try release(clickCount: 1)
        XCTAssertEqual(pauses, 0, "the pause waits for a possible second click")
        XCTAssertEqual(held.count, 1)
        try XCTUnwrap(held.first, "the click reached no arbiter").fire()
        XCTAssertEqual(pauses, 1)

        try release(clickCount: 1)
        try release(clickCount: 2)
        XCTAssertEqual(fullscreenToggles, 1)
        for click in held { click.fire() }
        XCTAssertEqual(pauses, 1, "the double click's first click does not pause")
    }

    // MARK: Window drag (#1012)

    /// Press at `start` on the video, drag through `path` (offsets in points) and release.
    private func drag(from start: NSPoint, through path: [CGVector], dispatchThroughWindow: Bool = false) throws {
        let screenStart = window.convertPoint(toScreen: start)
        func event(_ type: NSEvent.EventType, _ offset: CGVector) throws -> NSEvent {
            let screen = CGPoint(x: screenStart.x + offset.dx, y: screenStart.y + offset.dy)
            return try XCTUnwrap(NSEvent.mouseEvent(with: type, location: window.convertPoint(fromScreen: screen),
                                                    modifierFlags: [], timestamp: 0,
                                                    windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                                    clickCount: 1, pressure: type == .leftMouseUp ? 0 : 1))
        }
        let down = try event(.leftMouseDown, CGVector(dx: 0, dy: 0))
        let up = { try event(.leftMouseUp, path.last ?? CGVector(dx: 0, dy: 0)) }
        if dispatchThroughWindow {
            window.sendEvent(down)
            for offset in path { window.sendEvent(try event(.leftMouseDragged, offset)) }
            window.sendEvent(try up())
        } else {
            video.mouseDown(with: down)
            for offset in path { video.mouseDragged(with: try event(.leftMouseDragged, offset)) }
            video.mouseUp(with: try up())
        }
    }

    func testWelcomeBackgroundMovesTheWindowWithoutPlayingOrOpeningMedia() throws {
        let root = try XCTUnwrap(window.contentView)
        let welcome = WelcomeFirstRun()
        welcome.frame = root.bounds
        root.addSubview(welcome)
        controller.welcomeBackground = welcome
        root.layoutSubtreeIfNeeded()
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        let before = window.frame
        let background = welcome.convert(NSPoint(x: 50, y: welcome.bounds.midY), to: nil)
        let open = welcome.openButton
        let button = open.convert(NSPoint(x: open.bounds.midX, y: open.bounds.midY), to: nil)

        XCTAssertTrue(controller.isDraggableBackground(at: background))
        XCTAssertFalse(controller.isDraggableBackground(at: button))
        try drag(from: background, through: [CGVector(dx: 2, dy: 1)], dispatchThroughWindow: true)
        XCTAssertEqual(window.frame, before)
        try drag(from: background, through: [CGVector(dx: 30, dy: -20)], dispatchThroughWindow: true)
        XCTAssertEqual(window.frame, before.offsetBy(dx: 30, dy: -20))
        XCTAssertTrue(held.isEmpty)
        XCTAssertEqual(fullscreenToggles, 0)
    }

    func testCanvasHitTestingLeavesInteractiveControlsInCharge() throws {
        let root = try XCTUnwrap(window.contentView)
        let scrubber = ScrubberView()
        let volume = VolumeSliderView()
        let menu = NSPopUpButton(frame: .zero, pullsDown: false)
        let field = NSTextField(string: "Search")
        let controls: [NSView] = [scrubber, volume, menu, field]
        for (index, control) in controls.enumerated() {
            control.frame = NSRect(x: CGFloat(100 + index * 130), y: 12, width: 120, height: 24)
            root.addSubview(control)
        }
        root.layoutSubtreeIfNeeded()

        let blank = root.convert(NSPoint(x: 50, y: 24), to: nil)
        XCTAssertTrue(controller.isDraggableBackground(at: blank))
        for control in controls {
            let point = control.convert(NSPoint(x: control.bounds.midX, y: control.bounds.midY), to: nil)
            XCTAssertFalse(controller.isDraggableBackground(at: point), "\(type(of: control)) owns the press")
        }
    }

    func testADragOnTheVideoMovesTheWindowAndIsNotAClick() throws {
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        let before = window.frame
        try drag(from: NSPoint(x: 300, y: 200), through: [CGVector(dx: 3, dy: 0), CGVector(dx: 30, dy: -20)])
        XCTAssertEqual(window.frame.minX - before.minX, 30, accuracy: 0.5)
        XCTAssertEqual(window.frame.minY - before.minY, -20, accuracy: 0.5)
        XCTAssertEqual(window.frame.size, before.size)
        XCTAssertTrue(held.isEmpty, "the release after a drag is not a click")
        XCTAssertEqual(pauses, 0)
    }

    func testAPressThatStaysUnderTheThresholdIsStillAClick() throws {
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        let before = window.frame
        try drag(from: NSPoint(x: 300, y: 200), through: [CGVector(dx: 3, dy: 2)])
        XCTAssertEqual(window.frame, before)
        XCTAssertEqual(held.count, 1, "a jittery click still pauses")
        try XCTUnwrap(held.first).fire()
        XCTAssertEqual(pauses, 1)
    }

    func testADragCancelsTheSingleClickBeforeIt() throws {
        try release(clickCount: 1)
        try drag(from: NSPoint(x: 300, y: 200), through: [CGVector(dx: 40, dy: 0)])
        for click in held { click.fire() }
        XCTAssertEqual(pauses, 0, "a click followed by a drag is not a pause")
    }

    func testADragInFullscreenDoesNotMoveTheWindow() throws {
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        window.flagged = true
        let before = window.frame
        try drag(from: NSPoint(x: 300, y: 200), through: [CGVector(dx: 40, dy: -30)])
        XCTAssertEqual(window.frame, before)
        XCTAssertFalse(controller.canDragWindow)
    }

    func testTheNegativeControlKeepsTheWindowInPlace() throws {
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        controller.allowWindowDrag = false
        let before = window.frame
        try drag(from: NSPoint(x: 300, y: 200), through: [CGVector(dx: 40, dy: -30)])
        XCTAssertEqual(window.frame, before)
    }

    // MARK: Fit and aspect

    func testTheWindowTakesTheFitTheSessionOwesWithTheControlBarsRoom() {
        let fit = CGRect(x: 200, y: 150, width: 640, height: 408)
        rules.fits = [fit]
        controller.sessionChanged(playing(nil))
        XCTAssertTrue(rules.fitRequests.isEmpty, "nothing is asked before the video size is known")

        controller.sessionChanged(playing(wide))
        XCTAssertEqual(rules.fitRequests.count, 1)
        XCTAssertEqual(rules.fitRequests.first?.chrome, CGSize(width: 0, height: 48), "the bar under the video")
        XCTAssertEqual(rules.fitRequests.first?.minSize,
                       window.contentRect(forFrameRect: NSRect(origin: .zero, size: window.minSize)).size)
        XCTAssertEqual(contentFrame, fit)
        XCTAssertEqual(controller.lastFit, fit)
        window.contentView?.layoutSubtreeIfNeeded()
        XCTAssertEqual(video.bounds.size, CGSize(width: 640, height: 360), "the video view has the video's size")
        XCTAssertEqual(controller.titleChrome.title, "clip.mp4")

        // Every batch with video asks; the session has no second fit for the source.
        controller.sessionChanged(playing(wide))
        XCTAssertEqual(rules.fitRequests.count, 2)
        XCTAssertEqual(contentFrame, fit)
    }

    func testPortraitFitCanUseTheDesktopReserveToKeepItsAspect() {
        rules.fits = [CGRect(x: 200, y: 110, width: 425, height: 593)]
        controller.sessionChanged(playing(VideoGeometry(width: 1080, height: 1440, displayAspect: 0.75)))
        window.contentView?.layoutSubtreeIfNeeded()
        XCTAssertEqual(video.bounds.width, video.bounds.height * 0.75, accuracy: 1)
    }

    func testAFitOwedInFullscreenIsSpentWithoutResizing() {
        window.flagged = true
        let before = window.frame
        rules.fits = [CGRect(x: 200, y: 150, width: 640, height: 408)]
        controller.sessionChanged(playing(wide))
        XCTAssertEqual(rules.fitRequests.count, 1)
        XCTAssertTrue(rules.fits.isEmpty, "the fit is taken")
        XCTAssertEqual(window.frame, before)
        XCTAssertNil(controller.lastFit)
    }

    func testAResizeKeepsTheVideoViewAtTheVideosAspectWhileVideoShows() {
        rules.fits = [CGRect(x: 200, y: 150, width: 640, height: 408)]
        controller.sessionChanged(playing(wide))
        for proposed in [NSSize(width: 1000, height: 500), NSSize(width: 700, height: 650)] {
            let size = controller.windowWillResize(to: proposed)
            window.setFrame(NSRect(origin: window.frame.origin, size: size), display: false)
            window.contentView?.layoutSubtreeIfNeeded()
            XCTAssertEqual(video.bounds.width, video.bounds.height * 16 / 9, accuracy: 1, "\(video.bounds.size)")
        }

        window.flagged = true
        XCTAssertEqual(controller.windowWillResize(to: NSSize(width: 777, height: 333)),
                       NSSize(width: 777, height: 333), "fullscreen sizes are the system's")
        window.flagged = false
        controller.sessionChanged(playing(nil))
        XCTAssertEqual(controller.windowWillResize(to: NSSize(width: 777, height: 333)),
                       NSSize(width: 777, height: 333), "without video a resize is free")
    }

    // MARK: Chrome

    private var trafficLights: [NSButton] {
        [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton]
            .compactMap { window.standardWindowButton($0) }
    }

    func testTrafficLightsAndTitleHiddenWithTheOSCAreHiddenNotOnlyTransparent() {
        controller.sessionChanged(playing(nil))
        XCTAssertEqual(trafficLights.count, 3)
        XCTAssertFalse(trafficLights.contains { $0.isHidden })
        controller.oscVisibilityChanged(false, animated: false)
        for button in trafficLights {
            XCTAssertTrue(button.isHidden, "a transparent button would still take the click")
            XCTAssertEqual(button.alphaValue, 0)
        }
        XCTAssertTrue(controller.titleChrome.isHidden)

        controller.oscVisibilityChanged(true, animated: false)
        for button in trafficLights {
            XCTAssertFalse(button.isHidden)
            XCTAssertEqual(button.alphaValue, 1)
        }
        XCTAssertFalse(controller.titleChrome.isHidden)
    }

    func testAFadeOutHidesTheLightsWhenItEndsUnlessTheOSCCameBack() throws {
        controller.sessionChanged(playing(nil))
        let close = try XCTUnwrap(window.standardWindowButton(.closeButton))
        controller.oscVisibilityChanged(false, animated: true)
        wait(for: [XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in close.isHidden }, object: nil)],
             timeout: 3)

        controller.oscVisibilityChanged(true, animated: true)
        XCTAssertFalse(close.isHidden, "a fade-in unhides first")
        controller.oscVisibilityChanged(false, animated: true)
        controller.oscVisibilityChanged(true, animated: true)
        let settled = expectation(description: "both fades have ended")
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { settled.fulfill() }
        wait(for: [settled], timeout: 3)
        XCTAssertFalse(close.isHidden, "the fade-out that ended after the OSC came back leaves the lights")
        XCTAssertFalse(controller.titleChrome.isHidden)
    }
}
