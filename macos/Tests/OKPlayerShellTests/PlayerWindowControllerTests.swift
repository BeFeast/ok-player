import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

/// A player window that is in fullscreen when the test flags it, so routing can
/// be checked without moving a window to a new Space.
private final class FlaggedWindow: PlayerWindow {
    var flagged = false
    override var isInFullscreen: Bool { flagged }
}

/// Record the releases sent by the window and supply a fit once per open.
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

    var releases: [Int] = []
    func releaseVideoClick(count: Int) -> Bool {
        releases.append(count)
        return count == 2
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
    private var fullscreenToggles = 0
    private var pauses: Int { rules.releases.filter { $0 == 1 }.count }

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
        controller.connect(rules)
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

    func testLibraryTracksChangesToTabOrderAndRestoresThePlayerSetting() {
        for original in [false, true] {
            window.autorecalculatesKeyViewLoop = original
            controller.setLibraryVisible(true)
            controller.setLibraryVisible(true)
            XCTAssertTrue(window.autorecalculatesKeyViewLoop)
            controller.setLibraryVisible(false)
            XCTAssertEqual(window.autorecalculatesKeyViewLoop, original)
        }
    }

    func testLibraryKeepsWindowControlsVisibleAndOwnsInputUntilDismissal() throws {
        controller.sessionChanged(playing(wide))
        controller.oscVisibilityChanged(false, animated: false)
        var playerEvents = 0
        var pastes = 0
        window.onPlayerInput = { _ in playerEvents += 1; return false }
        window.onPasteURL = { pastes += 1 }
        controller.setLibraryVisible(true)
        controller.sessionChanged(playing(wide))
        XCTAssertEqual(window.title, "Jellyfin Library — OK Player")
        XCTAssertEqual(window.titleVisibility, .hidden)
        XCTAssertTrue(controller.titleChrome.label.isHidden)
        XCTAssertTrue(window.titlebarAppearsTransparent)
        XCTAssertTrue(controller.trafficLights.allSatisfy { !$0.isHidden })
        XCTAssertFalse(controller.canChangePresentation)
        window.sendEvent(try key("f", keyCode: 3))
        window.paste(nil)
        XCTAssertEqual(playerEvents, 0)
        XCTAssertEqual(fullscreenToggles, 0)
        XCTAssertEqual(pastes, 0)
        controller.setLibraryVisible(false)
        XCTAssertEqual(window.title, "clip.mp4 — OK Player")
        XCTAssertEqual(window.titleVisibility, .hidden)
        XCTAssertTrue(controller.trafficLights.allSatisfy(\.isHidden))
        XCTAssertTrue(controller.canChangePresentation)
        XCTAssertTrue(window.makeFirstResponder(video))
        window.sendEvent(try key("f", keyCode: 3))
        window.paste(nil)
        XCTAssertEqual(playerEvents, 1)
        XCTAssertEqual(fullscreenToggles, 1)
        XCTAssertEqual(pastes, 1)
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

    func testSingleClickDispatchesBeforeMouseUpReturns() throws {
        controller.sessionChanged(playing(wide))
        try release(clickCount: 1)
        XCTAssertEqual(pauses, 1)
    }

    func testWindowDispatchesFirstVideoClickSynchronouslyAndSecondTogglesFullscreen() throws {
        controller.sessionChanged(playing(wide))
        video.hasVideo = true
        window.contentView?.layoutSubtreeIfNeeded()
        let center = video.convert(NSPoint(x: video.bounds.midX, y: video.bounds.midY), to: nil)

        // Exercise AppKit hit testing and both halves of the click. Do not
        // pump the run loop between mouseUp and the session assertion (#1204).
        XCTAssertTrue(window.contentView?.hitTest(center) === video)
        try drag(from: center, through: [], clickCount: 1)
        XCTAssertEqual(rules.releases, [1])
        XCTAssertEqual(fullscreenToggles, 0)
        try drag(from: center, through: [], clickCount: 2)
        XCTAssertEqual(rules.releases, [1, 2])
        XCTAssertEqual(fullscreenToggles, 1)
    }

    func testDoubleClickAndThirdReleaseReachTheSessionInOrder() throws {
        for count in 1...3 { try release(clickCount: count) }
        XCTAssertEqual(rules.releases, [1, 2, 3])
        XCTAssertEqual(fullscreenToggles, 1)
    }

    func testCompactClicksUseTheSameSession() {
        controller.compactVideoClick(count: 1)
        controller.cancelVideoClick()
        controller.compactVideoClick(count: 2)
        XCTAssertEqual(rules.releases, [1, 0, 2])
    }

    // MARK: Window drag (#1012)

    /// Press at `start`, drag through `path` (screen offsets in points) and release.
    private func drag(from start: NSPoint, through path: [CGVector], dispatchThroughWindow: Bool = false,
                      to target: NSView? = nil, clickCount: Int = 1) throws {
        let screenStart = window.convertPoint(toScreen: start)
        func event(_ type: NSEvent.EventType, _ offset: CGVector) throws -> NSEvent {
            let screen = CGPoint(x: screenStart.x + offset.dx, y: screenStart.y + offset.dy)
            return try XCTUnwrap(NSEvent.mouseEvent(with: type, location: window.convertPoint(fromScreen: screen),
                                                    modifierFlags: [], timestamp: 0,
                                                    windowNumber: window.windowNumber, context: nil, eventNumber: 0,
                                                    clickCount: clickCount, pressure: type == .leftMouseUp ? 0 : 1))
        }
        let down = try event(.leftMouseDown, .zero)
        if dispatchThroughWindow {
            window.sendEvent(down)
            for offset in path { window.sendEvent(try event(.leftMouseDragged, offset)) }
            window.sendEvent(try event(.leftMouseUp, path.last ?? .zero))
        } else {
            let view: NSView = target ?? video
            view.mouseDown(with: down)
            for offset in path { view.mouseDragged(with: try event(.leftMouseDragged, offset)) }
            view.mouseUp(with: try event(.leftMouseUp, path.last ?? .zero))
        }
    }

    private func checkBackgroundDrag(_ view: NSView, x: CGFloat = 12,
                                     file: StaticString = #filePath, line: UInt = #line) throws {
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        let limit = Date().addingTimeInterval(0.15)
        repeat {
            window.contentView?.layoutSubtreeIfNeeded()
            window.contentView?.displayIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        } while Date() < limit
        XCTAssertFalse(view.isHiddenOrHasHiddenAncestor, file: file, line: line)
        XCTAssertFalse(view.bounds.isEmpty, file: file, line: line)
        let margin = view.convert(NSPoint(x: x, y: view.bounds.midY), to: nil)
        try checkBackgroundDrag(at: margin, file: file, line: line)
    }

    private func checkBackgroundDrag(at margin: NSPoint, file: StaticString = #filePath, line: UInt = #line) throws {
        let before = window.frame
        try drag(from: margin, through: [CGVector(dx: 2, dy: 1)], dispatchThroughWindow: true)
        XCTAssertEqual(window.frame, before, file: file, line: line)
        try drag(from: margin, through: [CGVector(dx: 10, dy: -8), CGVector(dx: 30, dy: -20)], dispatchThroughWindow: true)
        XCTAssertEqual(window.frame, before.offsetBy(dx: 30, dy: -20), file: file, line: line)
        XCTAssertEqual(pauses, 0, file: file, line: line)
        XCTAssertEqual(fullscreenToggles, 0, file: file, line: line)
    }

    func testFirstRunHomeBackgroundMovesTheWindow() throws {
        let root = try XCTUnwrap(window.contentView)
        let welcome = WelcomeFirstRun()
        welcome.frame = root.bounds
        root.addSubview(welcome)
        welcome.openButton.onOpen = { XCTFail("A drag triggered Open") }
        try checkBackgroundDrag(welcome)
    }

    func testPopulatedHomeBackgroundMovesTheWindowWithoutOpeningMedia() throws {
        let reply = try HistoryFixtures.shelfReply()
        let history = HistoryIntegration(session: HistorySessionLink(query: { _ in reply }, dispatch: { _ in .noOp }),
            open: { _, _ in XCTFail("A window drag opened a poster") }, openFile: { XCTFail("Unexpected Open") })
        history.install(in: try XCTUnwrap(window.contentView))
        history.present(.home)
        XCTAssertFalse(history.welcome.entries.isEmpty)
        try checkBackgroundDrag(history.shelfView)
    }

    /// The picture of the latest entry is taller than its place. The part that is cut off reaches
    /// down behind the History heading, and must not take the presses there.
    @MainActor
    func testSpaceBesideHomeHistoryMovesTheWindow() async throws {
        let picture = try XCTUnwrap(CGContext(data: nil, width: 16, height: 9, bitsPerComponent: 8, bytesPerRow: 0,
                                              space: CGColorSpaceCreateDeviceRGB(),
                                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)?.makeImage())
        let first = try HistoryFixtures.localEntry()
        var second = first
        second.source.location = "Encore.mkv"
        let link = HistorySessionLink(query: { _ in
            .history(result: .welcomeShelf(privateSession: false, entries: [first, second]))
        }, dispatch: { _ in .noOp })
        let model = ContinueWatchingModel(session: link) { _, _ in XCTFail("Unexpected playback") }
        model.onShowHistory = { XCTFail("Drag opened History") }
        model.refresh()
        let suite = "DragHome-" + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(true, forKey: Riviera.key)
        var heading: CGRect?
        var artwork: CGRect?
        let posters = HistoryPosters(decoder: { _, _ in picture }, fingerprint: { _ in "film" })
        let home = WelcomeView(model: model, posters: posters) {
            heading = $0["home-history"]?.frame
            artwork = $0["poster:" + first.id]?.frame
        }
        let root = try XCTUnwrap(window.contentView)
        let host = FirstClickHostingView(rootView: home.defaultAppStorage(defaults))
        host.sizingOptions = []
        host.safeAreaRegions = []
        host.frame = root.bounds
        root.addSubview(host)
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        let deadline = Date().addingTimeInterval(2)
        repeat {
            root.layoutSubtreeIfNeeded()
            root.displayIfNeeded()
            try await Task.sleep(for: .milliseconds(10))
        } while (heading == nil || artwork == nil) && Date() < deadline
        XCTAssertNotNil(artwork)
        let button = try XCTUnwrap(heading)
        let y = host.isFlipped ? button.midY : host.bounds.height - button.midY
        XCTAssertFalse(controller.isDraggableBackground(at: host.convert(NSPoint(x: button.midX, y: y), to: nil)))
        try checkBackgroundDrag(at: host.convert(NSPoint(x: host.bounds.midX, y: y), to: nil))
        // The space between the picture and the heading as well.
        let above = button.minY - 5
        let gap = host.isFlipped ? above : host.bounds.height - above
        try checkBackgroundDrag(at: host.convert(NSPoint(x: host.bounds.midX, y: gap), to: nil))
    }

    @MainActor
    func testSpaceBelowMusicInTheLibrarySidebarMovesTheWindow() throws {
        let root = try XCTUnwrap(window.contentView)
        let library = JellyfinLibrary()
        let data = """
        {"id":"music","title":"Music","kind":"CollectionFolder","folder":true,"collection":"music"}
        """
        library.navigator.setLibraries([try JSONDecoder().decode(JellyfinNode.self, from: Data(data.utf8))])
        let layout = JellyfinSidebarLayout(width: root.bounds.width, height: root.bounds.height, count: 1)
        let sidebar = JellyfinSidebar(library: library, layout: layout, close: { XCTFail("Drag chose a library") })
        var controls: [String: HistoryControl] = [:]
        let host = FirstClickHostingView(rootView: sidebar.coordinateSpace(name: "history-surface")
            .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 })
        host.sizingOptions = []
        host.safeAreaRegions = []
        host.frame = NSRect(x: 0, y: 0, width: layout.sidebarWidth, height: layout.height)
        root.addSubview(host)
        controller.setLibraryVisible(true)
        try checkBackgroundDrag(host, x: host.bounds.midX)
        for id in ["library.find", "root:music"] {
            let frame = try XCTUnwrap(controls[id]?.frame)
            XCTAssertLessThan(frame.maxY, host.bounds.midY)
            let y = host.isFlipped ? frame.midY : host.bounds.height - frame.midY
            XCTAssertFalse(controller.isDraggableBackground(at: host.convert(NSPoint(x: frame.midX, y: y), to: nil)))
        }
    }

    func testHistoryMarginMovesTheWindowWhileBrowsing() throws {
        let reply = try HistoryFixtures.pageReply()
        let history = HistoryIntegration(session: HistorySessionLink(query: { _ in reply }, dispatch: { _ in .noOp }),
            open: { _, _ in XCTFail("A window drag opened History media") }, openFile: { XCTFail("Unexpected Open") })
        history.install(in: try XCTUnwrap(window.contentView))
        history.present(.history)
        controller.setLibraryVisible(true, title: "History")
        try checkBackgroundDrag(history.historyPane)
    }

    func testBrowserToolbarBackgroundMovesTheWindowWhileBrowsing() throws {
        let browser = BrowserLayout()
        browser.install(in: try XCTUnwrap(window.contentView), video: video, full: [])
        controller.setLibraryVisible(true)
        let bar = try XCTUnwrap(browser.tabs)
        bar.superview?.layoutSubtreeIfNeeded()
        try checkBackgroundDrag(bar, x: bar.bounds.midX)
    }

    func testDraggingThePictureMovesTheWindowAndOnlyAClickOpensIt() throws {
        let root = try XCTUnwrap(window.contentView)
        let picture = WindowDragArea.Surface(frame: root.bounds)
        var opened = 0
        picture.click = { opened += 1 }
        root.addSubview(picture)
        controller.setLibraryVisible(true)
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        let before = window.frame
        let middle = picture.convert(NSPoint(x: picture.bounds.midX, y: picture.bounds.midY), to: nil)
        // AppKit routes no mouse events to the views of a window that was never shown.
        XCTAssertFalse(controller.isDraggableBackground(at: middle))
        XCTAssertTrue(root.hitTest(try XCTUnwrap(root.superview).convert(middle, from: nil)) === picture)
        try drag(from: middle, through: [CGVector(dx: 10, dy: -8), CGVector(dx: 30, dy: -20)], to: picture)
        XCTAssertEqual(window.frame, before.offsetBy(dx: 30, dy: -20))
        XCTAssertEqual(opened, 0)
        try drag(from: middle, through: [CGVector(dx: 2, dy: 1)], to: picture)
        XCTAssertEqual(opened, 1)
    }

    func testCommandKSearchesWithTheRowHiddenAndOnEveryPage() throws {
        let browser = BrowserLayout()
        browser.install(in: try XCTUnwrap(window.contentView), video: video, full: [])
        browser.tabs.isHidden = true
        var searches = 0
        window.onSearch = { searches += 1 }
        func press(repeating: Bool = false) throws {
            window.sendEvent(try XCTUnwrap(NSEvent.keyEvent(
                with: .keyDown, location: .zero, modifierFlags: .command, timestamp: 0, windowNumber: window.windowNumber,
                context: nil, characters: "k", charactersIgnoringModifiers: "k", isARepeat: repeating, keyCode: 40)))
        }
        try press()
        controller.setLibraryVisible(true)
        try press()
        try press(repeating: true)
        XCTAssertEqual(searches, 2)
    }

    func testReplacedWindowButtonsReturnToTheTopRow() throws {
        window.styleMask = [.borderless, .resizable]
        window.styleMask = PlayerWindow.style
        controller.presentationChanged()
        let close = try XCTUnwrap(window.standardWindowButton(.closeButton))
        close.setFrameOrigin(NSPoint(x: 3, y: 1))
        let center = close.convert(NSPoint(x: close.bounds.midX, y: close.bounds.midY), to: nil)
        XCTAssertEqual(window.frame.height - center.y, BrowserToolbar.height / 2, accuracy: 1)
    }

    func testTrafficLightsReturnToTheRowEachTimeTheChromeReappears() throws {
        controller.sessionChanged(playing(wide))
        for animated in [false, true, false] {
            controller.oscVisibilityChanged(false, animated: animated)
            RunLoop.main.run(until: Date().addingTimeInterval(0.4))
            controller.oscVisibilityChanged(true, animated: animated)
            RunLoop.main.run(until: Date().addingTimeInterval(0.4))
            window.contentView?.superview?.layoutSubtreeIfNeeded()
            for light in controller.trafficLights {
                let center = light.convert(NSPoint(x: light.bounds.midX, y: light.bounds.midY), to: nil)
                XCTAssertEqual(window.frame.height - center.y, BrowserToolbar.height / 2, accuracy: 1)
            }
        }
    }

    func testTrafficLightsStayInTheRowWhenTheTitleChanges() throws {
        controller.presentationChanged()
        for title in ["A film", "Another film"] {
            window.title = title
            RunLoop.main.run(until: Date().addingTimeInterval(0.1))
            for light in controller.trafficLights {
                let center = light.convert(NSPoint(x: light.bounds.midX, y: light.bounds.midY), to: nil)
                XCTAssertEqual(window.frame.height - center.y, BrowserToolbar.height / 2, accuracy: 1)
            }
        }
    }

    func testControlClickOnThePictureAsksForItsMenu() throws {
        final class Page: NSView {
            var menus = 0
            override func rightMouseDown(with event: NSEvent) { menus += 1 }
        }
        let page = Page(frame: try XCTUnwrap(window.contentView).bounds)
        let picture = WindowDragArea.Surface(frame: page.bounds)
        picture.click = { XCTFail("A Control-click opened the picture") }
        page.addSubview(picture)
        window.contentView?.addSubview(page)
        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            let event = try XCTUnwrap(NSEvent.mouseEvent(with: type, location: NSPoint(x: 90, y: 90), modifierFlags: .control,
                                                         timestamp: 0, windowNumber: window.windowNumber, context: nil,
                                                         eventNumber: 0, clickCount: 1, pressure: 1))
            if type == .leftMouseDown { picture.mouseDown(with: event) } else { picture.mouseUp(with: event) }
        }
        XCTAssertEqual(page.menus, 1)
    }

    func testOneEscapeLeavesAnEmptySearchOpenedOverAFilm() {
        let chrome = BrowserChrome()
        var returns = 0
        chrome.searching = true
        XCTAssertFalse(chrome.cancelEmptySearch(), "a search opened from a page only closes")
        chrome.searchReturn = { returns += 1 }
        chrome.searchText = "alien"
        XCTAssertFalse(chrome.cancelEmptySearch())
        chrome.searchText = ""
        XCTAssertTrue(chrome.cancelEmptySearch())
        XCTAssertFalse(chrome.searching)
        XCTAssertEqual(returns, 1)
    }

    func testTrafficLightsSitInTheTopRowAndKeepTheirClicks() throws {
        let browser = BrowserLayout()
        browser.install(in: try XCTUnwrap(window.contentView), video: video, full: [])
        controller.setLibraryVisible(true)
        browser.tabs.superview?.layoutSubtreeIfNeeded()
        for light in controller.trafficLights {
            let center = light.convert(NSPoint(x: light.bounds.midX, y: light.bounds.midY), to: nil)
            XCTAssertEqual(window.frame.height - center.y, BrowserToolbar.height / 2, accuracy: 1)
            XCTAssertFalse(controller.isDraggableBackground(at: center))
        }
    }

    @MainActor func testJellyfinMarginInsideScrollViewMovesTheWindowWhileBrowsing() throws {
        let root = try XCTUnwrap(window.contentView)
        let page = FirstClickHostingView(rootView: JellyfinView(library: JellyfinLibrary(), close: {},
                                                               play: { _, _ in XCTFail("Unexpected Play") }))
        page.sizingOptions = []
        page.frame = root.bounds
        root.addSubview(page)
        controller.setLibraryVisible(true)
        try checkBackgroundDrag(page)
    }

    func testBackgroundDoesNotMoveTheWindowInFullscreenOrWhenDisabled() throws {
        let root = try XCTUnwrap(window.contentView)
        let welcome = WelcomeFirstRun()
        welcome.frame = root.bounds
        root.addSubview(welcome)
        root.layoutSubtreeIfNeeded()
        let before = window.frame
        let margin = welcome.convert(NSPoint(x: 12, y: welcome.bounds.midY), to: nil)
        window.flagged = true
        try drag(from: margin, through: [CGVector(dx: 30, dy: -20)], dispatchThroughWindow: true)
        XCTAssertEqual(window.frame, before)
        window.flagged = false
        controller.allowWindowDrag = false
        try drag(from: margin, through: [CGVector(dx: 30, dy: -20)], dispatchThroughWindow: true)
        XCTAssertEqual(window.frame, before)
    }

    func testADragOnTheVideoMovesTheWindowAndIsNotAClick() throws {
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        let before = window.frame
        try drag(from: NSPoint(x: 300, y: 200), through: [CGVector(dx: 3, dy: 0), CGVector(dx: 30, dy: -20)])
        XCTAssertEqual(window.frame.minX - before.minX, 30, accuracy: 0.5)
        XCTAssertEqual(window.frame.minY - before.minY, -20, accuracy: 0.5)
        XCTAssertEqual(window.frame.size, before.size)
        XCTAssertEqual(rules.releases, [0])
        XCTAssertEqual(pauses, 0)
    }

    func testAPressThatStaysUnderTheThresholdIsStillAClick() throws {
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        let before = window.frame
        try drag(from: NSPoint(x: 300, y: 200), through: [CGVector(dx: 3, dy: 2)])
        XCTAssertEqual(window.frame, before)
        XCTAssertEqual(pauses, 1)
    }

    func testADragCancelsThePairAndKeepsTheCommittedSingleClick() throws {
        try release(clickCount: 1)
        try drag(from: NSPoint(x: 300, y: 200), through: [CGVector(dx: 40, dy: 0)])
        XCTAssertEqual(rules.releases, [1, 0])
        XCTAssertEqual(pauses, 1)
    }

    func testADragInFullscreenDoesNotMoveTheWindow() throws {
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        window.flagged = true
        let before = window.frame
        try drag(from: NSPoint(x: 300, y: 200), through: [CGVector(dx: 40, dy: -30)])
        XCTAssertEqual(window.frame, before)
        XCTAssertFalse(controller.canDragWindow)
        XCTAssertEqual(rules.releases, [0])
    }

    func testTheNegativeControlKeepsTheWindowInPlace() throws {
        window.setFrameOrigin(NSPoint(x: 100, y: 100))
        controller.allowWindowDrag = false
        let before = window.frame
        try drag(from: NSPoint(x: 300, y: 200), through: [CGVector(dx: 40, dy: -30)])
        XCTAssertEqual(window.frame, before)
    }

    // MARK: Fit and aspect

    func testBrowserReopenConsumesTheSameVideosFitWithoutResizing() {
        controller.verificationWorkArea = CGRect(x: 0, y: 0, width: 1200, height: 900)
        let fit = CGRect(x: 200, y: 150, width: 640, height: 408)
        rules.fits = [fit]
        controller.sessionChanged(playing(wide))
        window.setFrame(CGRect(x: 90, y: 100, width: 800, height: 498), display: false)
        controller.windowDidEndLiveResize()
        let chosen = window.frame

        controller.setLibraryVisible(true, title: "Home")
        controller.setLibraryVisible(true, title: "History")
        controller.sessionChanged(playing(wide))
        controller.setLibraryVisible(false)
        controller.sessionChanged(playing(nil))
        rules.fits = [fit]
        controller.sessionChanged(playing(wide))
        XCTAssertTrue(rules.fits.isEmpty)
        XCTAssertEqual(window.frame, chosen)
        controller.sessionChanged(playing(wide))
        XCTAssertEqual(window.frame, chosen)

        rules.manualFit = fit
        controller.fitWindow(to: wide)
        XCTAssertEqual(contentFrame, fit)
    }

    func testBrowserResizeKeepsSeparateVideoAndHomeFrames() {
        controller.verificationWorkArea = CGRect(x: 0, y: 0, width: 1200, height: 900)
        controller.sessionChanged(playing(wide))
        let movie = CGRect(x: 90, y: 100, width: 640, height: 408)
        window.setFrame(movie, display: false)
        controller.windowDidEndLiveResize()
        controller.setLibraryVisible(true, title: "Continue")
        XCTAssertEqual(window.frame, movie)

        let browser = CGRect(x: 40, y: 50, width: 980, height: 720)
        window.setFrame(browser, display: false)
        controller.windowDidEndLiveResize()
        for page in ["History", "Library"] {
            controller.setLibraryVisible(true, title: page)
            controller.sessionChanged(playing(wide))
            XCTAssertEqual(window.frame, browser)
        }
        controller.setLibraryVisible(false)
        XCTAssertEqual(window.frame, movie)
        controller.sessionChanged(playing(nil))
        rules.fits = [CGRect(x: 80, y: 90, width: 800, height: 498)]
        controller.sessionChanged(playing(wide))
        XCTAssertTrue(rules.fits.isEmpty)
        XCTAssertEqual(window.frame, movie)
        controller.sessionChanged(SessionSnapshot())
        XCTAssertEqual(window.frame, browser)
    }

    func testSameEditionHasNewJellyfinRoutesButOnlyChangingEditionOrAccountRefits() {
        controller.verificationWorkArea = CGRect(x: 0, y: 0, width: 1200, height: 900)
        let fit = CGRect(x: 200, y: 150, width: 640, height: 408)
        let chosen = CGRect(x: 90, y: 100, width: 800, height: 498)
        func open(_ id: String, account: Int, version: String) {
            var state = playing(wide)
            state.source = MediaSource(kind: .url, location: "okpjellyfin://" + id)
            rules.fits = [fit]
            controller.setLibraryVisible(false)
            controller.sessionChanged(state, edition: .init(account: account, item: "film", version: version))
            XCTAssertTrue(rules.fits.isEmpty)
        }
        open("first", account: 1, version: "theatrical")
        window.setFrame(chosen, display: false)
        controller.setLibraryVisible(true)
        open("second", account: 1, version: "theatrical")
        XCTAssertEqual(window.frame, chosen)
        controller.setLibraryVisible(true)
        open("third", account: 1, version: "extended")
        XCTAssertEqual(contentFrame, fit)
        window.setFrame(chosen, display: false)
        controller.setLibraryVisible(true)
        open("fourth", account: 2, version: "extended")
        XCTAssertEqual(contentFrame, fit)
    }

    func testBrowserSelectionOfAnotherVideoStillFitsAndPreservesBrowserResizeOnClose() {
        controller.verificationWorkArea = CGRect(x: 0, y: 0, width: 1200, height: 900)
        controller.sessionChanged(playing(wide))
        controller.setLibraryVisible(true)
        window.setFrame(CGRect(x: 90, y: 100, width: 790, height: 530), display: false)
        controller.windowDidEndLiveResize()
        let chosen = window.frame
        controller.setLibraryVisible(false)

        var next = playing(wide)
        next.source = MediaSource(kind: .local, location: "another.mp4")
        let fit = CGRect(x: 200, y: 150, width: 640, height: 408)
        rules.fits = [fit]
        controller.sessionChanged(next)
        XCTAssertEqual(contentFrame, fit)
        controller.sessionChanged(SessionSnapshot())
        XCTAssertEqual(window.frame, chosen)
    }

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
