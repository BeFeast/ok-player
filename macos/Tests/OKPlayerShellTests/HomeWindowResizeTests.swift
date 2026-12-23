import AppKit
import XCTest
@testable import OKPlayerShell

/// Browsing back to Home normally brings the app forward. Exercise that same
/// navigation without showing, activating or focusing a test window.
private final class HomeResizeWindow: PlayerWindow {
    override func makeKeyAndOrderFront(_ sender: Any?) {}
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

final class HomeWindowResizeTests: XCTestCase {
    @MainActor
    func testHomeGrowsFromLaunchSizeAndAfterClosingVideo() throws {
        _ = NSApplication.shared
        let initial = NSSize(width: 960, height: 580)
        let minimum = NSSize(width: 440, height: 280)
        let window = HomeResizeWindow(contentRect: NSRect(origin: .zero, size: initial),
                                      styleMask: PlayerWindow.style, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.delegate = nil; window.close() }
        let controller = PlayerWindowController(window: window)
        controller.verificationWorkArea = CGRect(x: 0, y: 0, width: 1920, height: 1080)
        let app = PlayerApp()
        app.window = window
        app.windowBehaviour = controller
        window.delegate = app
        window.minSize = minimum
        let shelf = try HistoryFixtures.shelfReply()
        app.history = HistoryIntegration(
            session: HistorySessionLink(query: { _ in shelf }, dispatch: { _ in .noOp }),
            open: { _, _ in XCTFail("Unexpected playback") }, openFile: { XCTFail("Unexpected Open") },
            posters: HistoryPosters(canDecode: false))
        let root = PlayerCanvas()
        let drop = app.makeDropTarget(content: root)
        window.contentView = drop
        let video = VideoView(surface: try XCTUnwrap(GLSurface.make()))
        app.video = video
        defer { video.shutdown() }

        // Keep the hidden panels in the constraint system, just as at launch.
        app.history.install(in: root)
        func fill(_ view: NSView) -> [NSLayoutConstraint] {
            view.translatesAutoresizingMaskIntoConstraints = false
            root.addSubview(view)
            let edges = [view.topAnchor.constraint(equalTo: root.topAnchor),
                         view.bottomAnchor.constraint(equalTo: root.bottomAnchor),
                         view.leadingAnchor.constraint(equalTo: root.leadingAnchor),
                         view.trailingAnchor.constraint(equalTo: root.trailingAnchor)]
            NSLayoutConstraint.activate(edges)
            return edges
        }
        let full = fill(video)
        _ = fill(app.osc)
        app.prompt.addArrangedSubview(AccentButton(label: "Open…", target: nil, action: nil))
        app.prompt.addArrangedSubview(app.status)
        app.prompt.orientation = .vertical
        app.prompt.alignment = .centerX
        app.prompt.spacing = 10
        app.prompt.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(app.prompt)
        NSLayoutConstraint.activate([
            app.prompt.centerXAnchor.constraint(equalTo: root.centerXAnchor),
            app.prompt.centerYAnchor.constraint(equalTo: root.centerYAnchor),
            app.prompt.leadingAnchor.constraint(greaterThanOrEqualTo: root.leadingAnchor, constant: 12),
        ])
        controller.install(in: root, videoArea: video)
        app.browser.install(in: root, video: video, full: full)
        app.connectBrowser()
        app.upNext.install(in: root, below: app.browser.tabs, above: app.osc.panel)
        app.lyrics.install(in: root, above: video, below: app.osc)
        app.tracks.install(in: app.osc, over: root)
        app.osc.addTrailingControl(app.screenshots.button, id: "screenshot")
        app.miniPlayer.install(in: root, video: video, above: app.osc, status: app.statusLayer, controller: controller)
        app.music.install(in: root, video: video, controller: controller)
        app.statusLayer.install(in: root, above: app.music.view, belowNavigation: app.browser.tabs)
        app.installCommandPopover(in: root, behaviour: controller)
        app.tracks.window = window
        window.inputRouter = app.inputRouter
        window.acceptsMouseMovedEvents = true
        var playerEvents: [NSEvent.EventType] = []
        window.onPlayerInput = { [weak app] event in
            playerEvents.append(event.type)
            guard let app, !app.commandPopover.isShown else { return false }
            if app.miniPlayer.isActive { return app.miniPlayer.handle(event) }
            if app.music.isActive { return app.music.handle(event) }
            let trackInput = event.type != .keyDown && app.tracks.handleWindowInput(event)
            return trackInput || app.osc.handleWindowInput(event)
        }

        func project(_ state: SessionSnapshot) {
            controller.sessionChanged(state)
            video.hasVideo = state.video != nil
            app.osc.sessionChanged(state)
            app.updateWelcome(state)
            drop.layoutSubtreeIfNeeded()
        }
        func verifyHome(_ size: NSSize, line: UInt = #line) {
            window.layoutIfNeeded()
            drop.layoutSubtreeIfNeeded()
            print("HOME requested=\(size) actual=\(window.frame.size) min=\(window.minSize) max=\(window.maxSize) " +
                  "content=\(drop.bounds.size) fitting=\(drop.fittingSize) canvas=\(root.bounds.size) " +
                  "shelf=\(app.history.shelfView.frame.size) zoom=\(window.isZoomed) resizable=\(window.styleMask.contains(.resizable))")
            XCTAssertFalse(window.isVisible, line: line)
            XCTAssertTrue(window.styleMask.contains(.resizable), line: line)
            XCTAssertEqual(window.minSize, minimum, line: line)
            XCTAssertGreaterThanOrEqual(window.maxSize.width, size.width, line: line)
            XCTAssertGreaterThanOrEqual(window.maxSize.height, size.height, line: line)
            XCTAssertEqual(window.frame.size, size, line: line)
            XCTAssertEqual(drop.bounds.size, size, line: line)
            XCTAssertEqual(root.bounds.size, size, line: line)
            XCTAssertEqual(app.osc.bounds.size, size, line: line)
            XCTAssertEqual(app.statusLayer.overlay.bounds.size, size, line: line)
            XCTAssertEqual(app.browser.tabs.frame.width, size.width, accuracy: 1, line: line)
            XCTAssertTrue(app.history.showsWelcome, line: line)
            XCTAssertFalse(app.history.shelfView.isHiddenOrHasHiddenAncestor, line: line)
            XCTAssertEqual(app.history.shelfView.frame.width, size.width, accuracy: 1, line: line)
            XCTAssertTrue(app.history.historyPane.isHidden, line: line)
            XCTAssertTrue(app.statusLayer.overlay.cardPanel.isHidden, line: line)
            XCTAssertFalse(app.upNext.isShown, line: line)
            XCTAssertFalse(app.lyrics.isShown, line: line)
            for x in [CGFloat(2), size.width - 2] {
                XCTAssertFalse(controller.isDraggableBackground(at: NSPoint(x: x, y: size.height / 2)), line: line)
            }
        }
        func resize(_ size: NSSize, line: UInt = #line) {
            let allowed = app.windowWillResize(window, to: size)
            XCTAssertEqual(allowed, size, line: line)
            window.setFrame(NSRect(origin: .zero, size: allowed), display: false)
            app.windowDidEndLiveResize(Notification(name: NSWindow.didEndLiveResizeNotification, object: window))
            verifyHome(size, line: line)
        }
        func checkHomeEdges() throws {
            let launch = NSRect(x: 320, y: 140, width: 1280, height: 800)
            let background = try XCTUnwrap(window.onBackgroundInput)
            var handled: [Bool] = []
            // Observe the real handler's decision. Swallow any unclaimed press
            // so a failing test cannot enter AppKit's blocking tracking loop.
            window.onBackgroundInput = { event in
                handled.append(background(event))
                return true
            }
            defer { window.onBackgroundInput = background }
            XCTAssertTrue(window.inputRouter === app.inputRouter)
            XCTAssertFalse(window.isBrowsingLibrary)
            for right in [true, false] {
                window.setFrame(launch, display: false)
                drop.layoutSubtreeIfNeeded()
                root.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.2))
                verifyHome(launch.size)
                let point = NSPoint(x: right ? launch.width - 6 : 6, y: launch.height / 2)
                let start = window.convertPoint(toScreen: point)
                let hit = root.hitTest(drop.convert(point, from: nil))
                let hitType = hit.map { String(describing: type(of: $0)) } ?? "nil"
                let dx: CGFloat = right ? 40 : -40
                print("HOME edge x=\(point.x) dx=\(dx) hit=\(hitType) control=\(hit is NSControl) " +
                      "scroll=\(hit?.enclosingScrollView != nil)")
                XCTAssertFalse(controller.isDraggableBackground(at: point))
                playerEvents.removeAll()
                handled.removeAll()
                func send(_ type: NSEvent.EventType, _ delta: CGFloat) throws {
                    let screenPoint = NSPoint(x: start.x + delta, y: start.y)
                    let event = try XCTUnwrap(NSEvent.mouseEvent(with: type,
                        location: window.convertPoint(fromScreen: screenPoint), modifierFlags: [],
                        timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                        context: nil, eventNumber: 0, clickCount: 1, pressure: type == .leftMouseUp ? 0 : 1))
                    window.sendEvent(event)
                }
                try send(.leftMouseDown, 0)
                try send(.leftMouseDragged, dx / 2)
                try send(.leftMouseDragged, dx)
                try send(.leftMouseUp, dx)
                let expected = NSRect(x: right ? launch.minX : launch.minX + dx, y: launch.minY,
                                      width: launch.width + 40, height: launch.height)
                print("HOME edge hit=\(hitType) routed=\(playerEvents.count) handled=\(handled) frame=\(window.frame)")
                XCTAssertEqual(playerEvents, [.leftMouseDown, .leftMouseDragged, .leftMouseDragged, .leftMouseUp])
                XCTAssertEqual(handled, [true, true, true, true], "Hit \(hitType)")
                XCTAssertEqual(window.frame, expected, "The opposite edge must stay fixed")
                verifyHome(expected.size)

                // The same border must still pass wheel input to the Home scroll view.
                let screen = try XCTUnwrap(NSScreen.screens.first)
                let wheel = try XCTUnwrap(CGEvent(scrollWheelEvent2Source: nil, units: .line,
                                                   wheelCount: 1, wheel1: -1, wheel2: 0, wheel3: 0))
                wheel.location = CGPoint(x: start.x + dx, y: screen.frame.maxY - start.y)
                handled.removeAll()
                window.sendEvent(try XCTUnwrap(NSEvent(cgEvent: wheel)))
                XCTAssertEqual(handled, [false], "Home wheel input was intercepted")
                XCTAssertEqual(window.frame, expected)
            }
        }
        project(SessionSnapshot())
        XCTAssertNotNil(window.standardWindowButton(.zoomButton))
        verifyHome(initial)
        resize(NSSize(width: 1280, height: 580))
        resize(NSSize(width: 1280, height: 800))
        try checkHomeEdges()
        resize(minimum)
        let expanded = NSSize(width: 1440, height: 860)
        resize(expanded)
        project(SessionSnapshot(status: .playing, source: MediaSource(kind: .local, location: "/media/movie.mp4"),
                                video: VideoGeometry(width: 1920, height: 1080, displayAspect: 16 / 9)))
        XCTAssertFalse(app.history.showsWelcome)
        window.setFrame(NSRect(x: 0, y: 0, width: 800, height: 450), display: false)
        project(SessionSnapshot())
        verifyHome(expanded)
        resize(initial)
        resize(NSSize(width: 1350, height: 810))
        try verifyScreenshotShowsHome(app, root: root)

        // setFrame can force a size that the Auto Layout solver would reject
        // during a live drag. Keep the same, fully mounted canvas and ask the
        // solver independently at AppKit's normal window sizing priority.
        let host = NSView()
        window.contentView = host
        drop.translatesAutoresizingMaskIntoConstraints = false
        host.addSubview(drop)
        let width = drop.widthAnchor.constraint(equalToConstant: initial.width)
        let height = drop.heightAnchor.constraint(equalToConstant: initial.height)
        width.priority = .windowSizeStayPut
        height.priority = .windowSizeStayPut
        NSLayoutConstraint.activate([drop.leadingAnchor.constraint(equalTo: host.leadingAnchor),
                                     drop.bottomAnchor.constraint(equalTo: host.bottomAnchor), width, height])
        for requested in [initial, NSSize(width: 1280, height: 580), NSSize(width: 1280, height: 800),
                          minimum, expanded, initial] {
            width.constant = requested.width
            height.constant = requested.height
            host.layoutSubtreeIfNeeded()
            print("HOME solver=\(requested) actual=\(root.bounds.size) shelf=\(app.history.shelfView.bounds.size)")
            XCTAssertEqual(root.bounds.size, requested)
            XCTAssertEqual(app.history.shelfView.bounds.width, requested.width, accuracy: 1)
            XCTAssertEqual(video.bounds.size, requested)
            XCTAssertTrue(full.allSatisfy(\.isActive))
            XCTAssertFalse(window.isVisible)
        }
    }
}

extension HomeWindowResizeTests {
    /// A list that is not on screen must never reach a picture for a public report.
    @MainActor
    func testCaptureSkipsListsInHiddenOrTransparentViews() throws {
        let frame = NSRect(x: 0, y: 0, width: 200, height: 100)
        let backdrop = NSView(frame: frame)
        backdrop.layer = try XCTUnwrap(NSClassFromString("CABackdropLayer") as? CALayer.Type).init()
        backdrop.wantsLayer = true
        let scroll = NSScrollView(frame: frame)
        scroll.addSubview(backdrop)
        let page = NSView(frame: frame)
        page.wantsLayer = true
        page.addSubview(scroll)
        let root = NSView(frame: frame)
        root.addSubview(page)
        XCTAssertEqual(PlayerApp.listsBehindTitleBar(in: root), [scroll.contentView])

        page.alphaValue = 0
        XCTAssertEqual(PlayerApp.listsBehindTitleBar(in: root), [], "a transparent page")
        page.alphaValue = 1
        page.isHidden = true
        XCTAssertEqual(PlayerApp.listsBehindTitleBar(in: root), [], "a hidden page")
        page.isHidden = false
        scroll.alphaValue = 0
        XCTAssertEqual(PlayerApp.listsBehindTitleBar(in: root), [], "a transparent list")
        scroll.alphaValue = 1
        XCTAssertEqual(PlayerApp.listsBehindTitleBar(in: root), [scroll.contentView])
        backdrop.isHidden = true
        XCTAssertEqual(PlayerApp.listsBehindTitleBar(in: root), [], "a list that already draws")
    }

    /// Capture Player Window in Feedback draws Home, not only the row and the footer.
    /// On macOS 26 the list behind the title bar was missing from the picture.
    @MainActor
    private func verifyScreenshotShowsHome(_ app: PlayerApp, root: NSView) throws {
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        root.layoutSubtreeIfNeeded()
        root.displayIfNeeded()
        let entry = try XCTUnwrap(app.history.welcome.entries.first)
        let play = try XCTUnwrap(app.history.shelfBounds["play:\(entry.id)"]?.frame)
        let shot = try XCTUnwrap(app.feedbackScreenshot())
        let image = try XCTUnwrap(NSBitmapImageRep(data: shot.png))
        let scale = CGFloat(image.pixelsWide) / root.bounds.width
        let shelf = app.history.shelfView.convert(app.history.shelfView.bounds, to: root)
        let top = root.bounds.height - shelf.maxY
        var shades: [CGFloat] = []
        for x in stride(from: play.minX, to: play.maxX, by: 1) {
            let color = image.colorAt(x: Int((shelf.minX + x) * scale), y: Int((top + play.midY) * scale))
            if let gray = color?.usingColorSpace(.genericGray) { shades.append(gray.whiteComponent) }
        }
        print("HOME screenshot lists=\(PlayerApp.listsBehindTitleBar(in: app.history.welcomeView).count) " +
              "play=\(play) shades=\(shades.min() ?? -1)...\(shades.max() ?? -1)")
        // The label and its button stand out from each other; a bare canvas is one shade.
        XCTAssertGreaterThan(try XCTUnwrap(shades.max()) - XCTUnwrap(shades.min()), 0.3)
    }

    @MainActor
    func testHomeEdgeDragsResizeInsteadOfMovingTheWindow() throws {
        _ = NSApplication.shared
        let initial = NSRect(x: 180, y: 190, width: 960, height: 580)
        let window = HomeResizeWindow(contentRect: initial, styleMask: PlayerWindow.style, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.minSize = NSSize(width: 440, height: 280)
        let controller = PlayerWindowController(window: window)
        controller.verificationWorkArea = NSRect(x: 0, y: 0, width: 1920, height: 1080)
        let root = try XCTUnwrap(window.contentView)
        controller.install(in: root, videoArea: NSView())
        let shelf = try HistoryFixtures.shelfReply()
        let history = HistoryIntegration(
            session: HistorySessionLink(query: { _ in shelf }, dispatch: { _ in .noOp }),
            open: { _, _ in XCTFail("Resize opened media") }, openFile: { XCTFail("Unexpected Open") },
            posters: HistoryPosters(canDecode: false))
        history.install(in: root)
        history.present(.home)
        root.layoutSubtreeIfNeeded()
        root.displayIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        XCTAssertFalse(history.welcome.entries.isEmpty)

        func drag(_ x: CGFloat, _ y: CGFloat, _ dx: CGFloat, _ dy: CGFloat) throws {
            let start = window.convertPoint(toScreen: NSPoint(x: x, y: y))
            func send(_ type: NSEvent.EventType, _ scale: CGFloat) throws {
                let point = NSPoint(x: start.x + scale * dx, y: start.y + scale * dy)
                let event = try XCTUnwrap(NSEvent.mouseEvent(with: type, location: window.convertPoint(fromScreen: point),
                    modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                    context: nil, eventNumber: 0, clickCount: 1, pressure: type == .leftMouseUp ? 0 : 1))
                window.sendEvent(event)
            }
            try send(.leftMouseDown, 0)
            try send(.leftMouseDragged, 0.5)
            try send(.leftMouseDragged, 1)
            try send(.leftMouseUp, 1)
            window.layoutIfNeeded()
            root.layoutSubtreeIfNeeded()
            print("HOME drag=\(x),\(y) delta=\(dx),\(dy) frame=\(window.frame)")
            XCTAssertFalse(window.isVisible)
            XCTAssertEqual(history.shelfView.frame.width, window.frame.width, accuracy: 1)
        }

        for (sx, sy) in [(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)] {
            window.setFrame(initial, display: false)
            let x: CGFloat = sx == 0 ? 480 : (sx < 0 ? 6 : 954)
            let y: CGFloat = sy == 0 ? 290 : (sy < 0 ? 6 : 574)
            try drag(x, y, CGFloat(sx) * 80, CGFloat(sy) * 60)
            let expected = NSRect(x: sx < 0 ? 100 : 180, y: sy < 0 ? 130 : 190,
                                  width: sx == 0 ? 960 : 1040, height: sy == 0 ? 580 : 640)
            XCTAssertEqual(window.frame, expected)
            guard window.frame == expected else { return }
        }
        window.setFrame(initial, display: false)
        try drag(954, 6, -700, 450)
        XCTAssertEqual(window.frame, NSRect(x: 180, y: 490, width: 440, height: 280))
    }

    @MainActor
    func testLaunchGrowsTheOldDefaultOnceAndRespectsLaterChoices() throws {
        _ = NSApplication.shared
        let suite = "HomeWindowResize.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let old = NSRect(x: 480, y: 250, width: 960, height: 580)
        let controller = PlayerWindowController(contentRect: old)
        controller.window.isReleasedWhenClosed = false
        defer { controller.window.close() }
        controller.verificationWorkArea = NSRect(x: 0, y: 0, width: 1920, height: 1080)
        controller.placeWindow(using: defaults)
        XCTAssertEqual(controller.window.frame.size, NSSize(width: 1280, height: 800))
        defaults.set(try JSONEncoder().encode(old), forKey: PlayerWindowFrame.key)
        controller.placeWindow(using: defaults)
        XCTAssertEqual(controller.window.frame, NSRect(x: 320, y: 140, width: 1280, height: 800))
        controller.window.setFrame(old, display: false)
        controller.windowDidEndLiveResize()
        controller.placeWindow(using: defaults)
        XCTAssertEqual(controller.window.frame, old)
    }
}
