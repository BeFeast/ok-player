import AppKit
import XCTest
@testable import OKPlayerShell

final class JellyfinTransportArtworkTests: XCTestCase {
    private var pending: [(String, (JellyfinReply) -> Void)] = []
    private var requestedStreams: [String] = []
    private var library: JellyfinLibrary!
    private var overlay: TransportOverlay!
    private var window: NSWindow!

    override func setUpWithError() throws {
        try super.setUpWithError()
        _ = NSApplication.shared
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1280, height: 300),
                          styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        overlay = TransportOverlay(hideTimer: ManualHideTimer())
        window.contentView = overlay
        let reply = try GoldenFixtures.decode(QueryReply.self, "transport/query-reply-transport.json")
        guard case .transport(let transport) = reply.result else { return XCTFail("Expected transport") }
        overlay.query = { _ in transport }
        let movies = ["Sunset", "Blue", "Untouched", "First", "Second", "Third"].map { id in
            JellyfinTitle(id: id, title: id, kind: "Movie", series: nil, overview: nil,
                          year: nil, season: nil, episode: nil, duration: 300, position: 0,
                          progress: 0, artwork: id != "Untouched", backdrop: id != "Untouched")
        }
        library = JellyfinLibrary { [weak self] request, reply in
            let id = request["id"] as? String ?? ""
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(viewing: true, playlistProfile: "fixture"))
            case "history": reply(JellyfinReply(items: []))
            case "playlistthumbnail":
                self?.requestedStreams.append(request["stream"] as? String ?? "")
                self?.pending.append(("current", reply))
            case "resume": reply(JellyfinReply(items: movies))
            case "play": reply(JellyfinReply(stream: "okpjellyfin://\(id)/Jellyfin.mkv"))
            case "videothumbnail": self?.pending.append((id, reply))
            default: break
            }
        }
        library.playbackThumbnailChanged = { [weak self] source, image in
            self?.overlay.showArtwork(image, for: source)
        }
        library.connect(password: "fictional")
    }

    override func tearDown() {
        window?.close()
        super.tearDown()
    }

    @discardableResult
    private func open(_ id: String, artwork: Bool = true) throws -> SessionSnapshot {
        let movie = try XCTUnwrap(library.items.first(where: { $0.id == id }))
        XCTAssertEqual(movie.artwork, artwork)
        var source: MediaSource?
        library.selection = movie
        library.play(movie) { item, _ in source = item }
        let snapshot = Snapshots.media(.playing, path: try XCTUnwrap(source).location, kind: .url, title: id)
        overlay.mediaTitle = { id }
        overlay.sessionChanged(snapshot)
        window.layoutIfNeeded()
        library.updatePlaybackThumbnail(snapshot, guestQueue: false)
        return snapshot
    }

    private func deliver(_ index: Int, width: Int = 320, height: Int = 180) throws {
        let (id, reply) = pending[index]
        let bitmap = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: width, pixelsHigh: height,
            bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
            bytesPerRow: 0, bitsPerPixel: 0))
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
        let bounds = NSRect(x: 0, y: 0, width: CGFloat(width), height: CGFloat(height))
        NSColor.systemIndigo.setFill()
        bounds.fill()
        NSColor.systemOrange.setFill()
        NSBezierPath(ovalIn: bounds.insetBy(dx: bounds.width * 0.24, dy: bounds.height * 0.24)).fill()
        NSGraphicsContext.restoreGraphicsState()
        let data = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
        reply(JellyfinReply(images: [id: data]))
    }

    private func capture(_ name: String) throws {
        guard let path = ProcessInfo.processInfo.environment["OKP_THUMB_EVIDENCE"], !path.isEmpty else { return }
        let panel = overlay.panel
        XCTAssertFalse(window.isVisible)
        panel.alphaValue = 1
        let bitmap = try XCTUnwrap(panel.bitmapImageRepForCachingDisplay(in: panel.bounds))
        panel.cacheDisplay(in: panel.bounds, to: bitmap)
        let data = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
        try data.write(to: URL(fileURLWithPath: path, isDirectory: true).appendingPathComponent(name + ".png"))
    }

    func testCurrentFilmShowsWideCoverAndMissingOneRestoresTheSymbol() throws {
        let first = try open("Sunset")
        library.updatePlaybackThumbnail(first, guestQueue: false)
        XCTAssertEqual(pending.map { $0.0 }, ["Sunset"])
        guard pending.count == 1 else { return }
        try deliver(0)
        XCTAssertEqual(overlay.artwork.image?.size, NSSize(width: 320, height: 180))
        XCTAssertNil(overlay.artwork.contentTintColor)
        XCTAssertFalse(overlay.artwork.isHidden)
        try capture("wide")
        try open("Blue")
        XCTAssertNotNil(overlay.artwork.contentTintColor)
        XCTAssertEqual(pending.count, 2)
        guard pending.count == 2 else { return }
        try deliver(1, width: 160, height: 240)
        XCTAssertEqual(overlay.artwork.image?.size, NSSize(width: 160, height: 90))
        try capture("portrait")
        try open("Untouched", artwork: false)
        XCTAssertEqual(pending.count, 2)
        XCTAssertNotNil(overlay.artwork.contentTintColor)
        try capture("missing")
    }

    func testSavedVideoThumbnailFollowsCurrentMixedQueueRowAndRejectsLateReplies() throws {
        let route = "okpjellyfin://saved/Jellyfin.mkv"
        let waiting = Snapshots.media(.opening, path: route, kind: .url)
        let video = Snapshots.media(.playing, path: route, kind: .url, title: "Sunset")
        let local = Snapshots.media(.playing)
        let next = Snapshots.media(.paused, path: "okpjellyfin://second/Unavailable", kind: .url, title: "Sunset")
        let rows = try [video, local, next].map {
            PlaylistEntry(source: try XCTUnwrap($0.source), title: $0.title ?? "Local")
        }
        let panel = UpNextPanel()
        let queueWindow = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 320, height: 440),
                                   styleMask: .borderless, backing: .buffered, defer: false)
        queueWindow.isReleasedWhenClosed = false
        defer { queueWindow.close() }
        queueWindow.contentView = panel
        panel.select(.upNext)
        library.playbackThumbnailChanged = { [weak self] source, image in
            self?.overlay.showArtwork(image, for: source)
            panel.showArtwork(image, for: source)
        }
        func show(_ index: Int, _ snapshot: SessionSnapshot, guest: Bool = false) {
            panel.show(upNextView(PlaylistState(items: rows, currentIndex: index)))
            queueWindow.layoutIfNeeded()
            overlay.sessionChanged(snapshot)
            library.updatePlaybackThumbnail(snapshot, guestQueue: guest)
        }
        func rowHasImage(_ row: Int, size: NSSize) throws -> Bool {
            let cell = try XCTUnwrap(panel.tableView.view(atColumn: 0, row: row, makeIfNecessary: true) as? UpNextCellView)
            return cell.subviews.compactMap { $0 as? NSImageView }.contains { $0.image?.size == size && !$0.isHidden }
        }
        show(0, waiting)
        show(0, Snapshots.media(.playing, path: route, kind: .url, video: false))
        XCTAssertTrue(requestedStreams.isEmpty)
        show(0, video)
        show(0, video)
        XCTAssertEqual(requestedStreams, [route])
        guard pending.count == 1 else { return }
        try deliver(0, width: 160, height: 240)
        let size = NSSize(width: 160, height: 90)
        XCTAssertEqual(overlay.artwork.image?.size, size)
        XCTAssertEqual(panel.nowPlayingIcon.image?.size, size)
        XCTAssertTrue(try rowHasImage(0, size: size))
        XCTAssertFalse(try rowHasImage(1, size: size))
        XCTAssertFalse(try rowHasImage(2, size: size))
        show(1, local)
        XCTAssertNotEqual(overlay.artwork.image?.size, size)
        XCTAssertNotEqual(panel.nowPlayingIcon.image?.size, size)
        show(2, next)
        show(0, video)
        XCTAssertEqual(requestedStreams, [route, rows[2].source.location, route])
        guard pending.count == 3 else { return }
        try deliver(1)
        XCTAssertNotNil(overlay.artwork.contentTintColor)
        show(0, video, guest: true)
        try deliver(2)
        XCTAssertNotNil(overlay.artwork.contentTintColor)
        show(0, video)
        XCTAssertEqual(pending.count, 4)
        guard pending.count == 4 else { return }
        library.observePlayback(video, privateSession: true)
        show(0, video)
        try deliver(3)
        XCTAssertEqual(pending.count, 4)
        XCTAssertNotNil(overlay.artwork.contentTintColor)
    }

    func testExpiredThumbnailAfterMovingToLocalPlaybackStillEndsThatLogin() throws {
        try open("Sunset")
        library.updatePlaybackThumbnail(Snapshots.media(.playing), guestQueue: false)
        let reply = try XCTUnwrap(pending.first?.1)
        reply(JellyfinReply(error: "Expired", expired: true))
        XCTAssertNil(library.user)
        XCTAssertNil(library.playlistProfile)
    }

    func testExpiredSavedThumbnailCannotSignOutANewerLogin() throws {
        let movie = Snapshots.media(.playing, path: "okpjellyfin://saved/Jellyfin.mkv", kind: .url)
        library.updatePlaybackThumbnail(movie, guestQueue: false)
        let old = try XCTUnwrap(pending.first?.1)
        library.signOut()
        library.connect(password: "new")
        library.updatePlaybackThumbnail(movie, guestQueue: false)
        old(JellyfinReply(error: "Expired", expired: true))
        XCTAssertEqual(library.user, "Viewer")
        XCTAssertEqual(pending.count, 2)
        library.updatePlaybackThumbnail(Snapshots.media(.playing), guestQueue: false)
        let current = try XCTUnwrap(pending.last?.1)
        current(JellyfinReply(error: "Expired", expired: true))
        XCTAssertNil(library.user)
    }

    func testLateImagesCannotCrossSourceGuestOrAccountBoundaries() throws {
        try open("First")
        let second = try open("Second")
        XCTAssertEqual(pending.count, 2)
        guard pending.count == 2 else { return }
        try deliver(0)
        XCTAssertNotNil(overlay.artwork.contentTintColor)
        library.updatePlaybackThumbnail(second, guestQueue: true)
        try deliver(1)
        XCTAssertNotNil(overlay.artwork.contentTintColor)
        let third = try open("Third")
        library.observePlayback(third, privateSession: true)
        library.updatePlaybackThumbnail(third, guestQueue: false)
        XCTAssertEqual(pending.count, 3)
        guard pending.count == 3 else { return }
        try deliver(2)
        XCTAssertNotNil(overlay.artwork.contentTintColor)
        library.observePlayback(third, privateSession: false)
        library.signOut()
        library.updatePlaybackThumbnail(third, guestQueue: false)
        XCTAssertEqual(pending.count, 3)
    }
}
