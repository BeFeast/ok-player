import AppKit
import XCTest
@testable import OKPlayerShell

/// Drive the fullscreen notifications without switching Spaces or stealing focus.
private final class SearchMovieWindow: PlayerWindow {
    override var isInFullscreen: Bool { true }
    override func makeKeyAndOrderFront(_ sender: Any?) {}
}

final class SearchFullscreenLayoutTests: XCTestCase {
    @MainActor
    func testFindAndReturnKeepTheFullscreenCanvasForAcademyAndScopeMovies() throws {
        _ = NSApplication.shared
        let profile = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: profile) }
        let client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: profile.appendingPathComponent("data").path,
            configDir: profile.appendingPathComponent("config").path,
            cacheDir: profile.appendingPathComponent("cache").path,
            hwdec: "no", mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")]))
        defer { client.close() }
        let screen = CGRect(x: 0, y: 0, width: 1920, height: 1080)
        let window = SearchMovieWindow(contentRect: screen, styleMask: PlayerWindow.style, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let controller = PlayerWindowController(window: window)
        let app = PlayerApp()
        app.window = window
        app.windowBehaviour = controller
        app.client = client
        app.localCatalog = LocalCatalog(send: { _, reply in reply(LocalCatalogReply(folders: [], items: [])) })
        let host = NSView()
        window.contentView = app.makeDropTarget(content: host)
        // Reproduce the window's sizing pressure even while it is offscreen.
        // On a real fullscreen display AppKit keeps the screen frame separate
        // from the content that Auto Layout can squeeze against its left edge.
        let canvas = NSView()
        canvas.translatesAutoresizingMaskIntoConstraints = false
        host.addSubview(canvas)
        let width = canvas.widthAnchor.constraint(equalToConstant: screen.width)
        let height = canvas.heightAnchor.constraint(equalToConstant: screen.height)
        width.priority = .windowSizeStayPut
        height.priority = .windowSizeStayPut
        NSLayoutConstraint.activate([canvas.leadingAnchor.constraint(equalTo: host.leadingAnchor),
                                     canvas.bottomAnchor.constraint(equalTo: host.bottomAnchor), width, height])
        app.history.install(in: canvas)
        let video = VideoView(surface: try XCTUnwrap(GLSurface.make()))
        app.video = video
        defer { video.shutdown() }
        func fillCanvas(_ view: NSView) -> [NSLayoutConstraint] {
            view.translatesAutoresizingMaskIntoConstraints = false
            canvas.addSubview(view)
            let edges = [view.leadingAnchor.constraint(equalTo: canvas.leadingAnchor),
                         view.trailingAnchor.constraint(equalTo: canvas.trailingAnchor),
                         view.topAnchor.constraint(equalTo: canvas.topAnchor),
                         view.bottomAnchor.constraint(equalTo: canvas.bottomAnchor)]
            NSLayoutConstraint.activate(edges)
            return edges
        }
        let full = fillCanvas(video)
        _ = fillCanvas(app.osc)
        controller.install(in: canvas, videoArea: video)
        app.browser.install(in: canvas, video: video, full: full)
        app.connectBrowser()
        NotificationCenter.default.post(name: NSWindow.willEnterFullScreenNotification, object: window)
        NotificationCenter.default.post(name: NSWindow.didEnterFullScreenNotification, object: window)
        for geometry in [VideoGeometry(width: 1440, height: 1080, displayAspect: 4.0 / 3),
                         VideoGeometry(width: 1920, height: 804, displayAspect: 1920.0 / 804)] {
            let snapshot = SessionSnapshot(status: .paused, source: MediaSource(kind: .local, location: "/media/movie.mp4"),
                                           video: geometry)
            client.store.replace(with: snapshot)
            controller.sessionChanged(snapshot)
            app.navigation.opening()
            video.hasVideo = true
            app.syncBrowserChrome()
            host.layoutSubtreeIfNeeded()
            let opening = app.navigation.openCount
            let originalAspect = controller.aspect
            XCTAssertEqual(video.frame, screen)
            app.browser.chrome.find()
            XCTAssertTrue(app.browser.chrome.searching)
            XCTAssertTrue(app.browser.docked)
            app.browser.chrome.dismissSearch()
            host.layoutSubtreeIfNeeded()
            XCTAssertEqual(canvas.frame, screen, "Find must never resize the fullscreen playback canvas")
            XCTAssertEqual(video.frame.width, 320, accuracy: 1)
            app.browser.onExpand()
            host.layoutSubtreeIfNeeded()
            XCTAssertFalse(app.browser.docked)
            XCTAssertFalse(app.isBrowsingLibrary)
            XCTAssertEqual(app.navigation.openCount, opening)
            XCTAssertEqual(controller.aspect, originalAspect)
            XCTAssertEqual(video.frame, screen)
            XCTAssertEqual(app.osc.frame, screen)
            XCTAssertTrue(full.allSatisfy(\.isActive))
            XCTAssertFalse(video.isHidden)
            XCTAssertFalse(video.layer?.masksToBounds == true)
            XCTAssertFalse(window.isVisible)
        }
    }
}
