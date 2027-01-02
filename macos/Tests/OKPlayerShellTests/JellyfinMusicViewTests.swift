import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

/// Mount the production Music view in an unordered window so the visible desktop,
/// keyboard focus and any playing window are left alone.
@MainActor
final class MusicEvidence {
    let window: NSWindow
    private(set) var controls: [String: HistoryControl] = [:]

    init(_ library: JellyfinLibrary, size: CGSize, dark: Bool = true) throws {
        _ = NSApplication.shared
        let page = try XCTUnwrap(library.folders.first)
        let rect = CGRect(origin: .zero, size: size)
        window = NSWindow(contentRect: rect, styleMask: .borderless, backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        window.isReleasedWhenClosed = false
        let view = GeometryReader { geometry in
            JellyfinMusicView(library: library, page: page, width: geometry.size.width, playingInCorner: false)
        }
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self) { [weak self] bounds in self?.controls = bounds }
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        host.frame = rect
        window.contentView = host
    }

    func settle() {
        let deadline = Date().addingTimeInterval(0.2)
        repeat {
            window.contentView?.layoutSubtreeIfNeeded()
            window.contentView?.displayIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        } while Date() < deadline
        XCTAssertFalse(window.isVisible)
    }

    func capture(to destination: URL) throws {
        let root = try XCTUnwrap(window.contentView)
        let bitmap = try XCTUnwrap(root.bitmapImageRepForCachingDisplay(in: root.bounds))
        root.effectiveAppearance.performAsCurrentDrawingAppearance {
            root.cacheDisplay(in: root.bounds, to: bitmap)
        }
        try XCTUnwrap(bitmap.representation(using: .png, properties: [:])).write(to: destination)
    }

    @discardableResult
    static func render(_ library: JellyfinLibrary, to destination: URL, size: CGSize,
                       dark: Bool = true) throws -> [String: HistoryControl] {
        let session = try MusicEvidence(library, size: size, dark: dark)
        defer { session.window.close() }
        session.settle()
        try session.capture(to: destination)
        return session.controls
    }
}

final class JellyfinMusicViewTests: XCTestCase {
    func testCollectionUsesWholeWindowUntilAnAlbumOpens() {
        for width: CGFloat in [360, 560, 629, 630, 760, 1180, 1500] {
            let browsing = JellyfinMusicLayout(width: width, hasAlbum: false)
            XCTAssertEqual(browsing.gridWidth, width)
            XCTAssertEqual(browsing.detailWidth, 0)
            XCTAssertFalse(browsing.hideGrid)
            let selected = JellyfinMusicLayout(width: width, hasAlbum: true)
            XCTAssertGreaterThanOrEqual(selected.columns, 2)
            if width < 630 {
                XCTAssertTrue(selected.hideGrid)
                XCTAssertEqual(selected.detailWidth, width)
                XCTAssertEqual(selected.gridWidth, browsing.gridWidth)
            } else {
                XCTAssertFalse(selected.hideGrid)
                XCTAssertEqual(selected.gridWidth + selected.detailWidth, width)
                XCTAssertGreaterThan(selected.detailWidth, selected.gridWidth)
                XCTAssertGreaterThanOrEqual(selected.detailWidth, 365)
            }
        }
    }

    private func node(_ json: String) throws -> JellyfinNode {
        try JSONDecoder().decode(JellyfinNode.self, from: Data(json.utf8))
    }

    func testAlbumFilterLooksThroughAllCreditedArtistsAndTitle() throws {
        let album = try node("""
        {"id":"one","title":"Sea Change","artists":["Blue","Café Trio"],"kind":"MusicAlbum","folder":true}
        """)
        XCTAssertTrue(album.matchesMusicSearch("  SEA "))
        XCTAssertTrue(album.matchesMusicSearch("cafe"))
        XCTAssertTrue(album.matchesMusicSearch("blue"))
        XCTAssertTrue(album.matchesMusicSearch(""))
        XCTAssertFalse(album.matchesMusicSearch("none"))
    }

    @MainActor
    func testOpeningACoverLeavesPlaySeparateAndResizingKeepsTheSameCollection() throws {
        let root = try node("""
        {"id":"root","title":"Studio","kind":"CollectionFolder","collection":"music","folder":true}
        """)
        let album = try node("""
        {"id":"album","title":"Sea Change","kind":"MusicAlbum","artists":["Blue"],"folder":true}
        """)
        let track = try node("""
        {"id":"song","title":"Promise","kind":"Audio","folder":false,"number":1,"duration":123}
        """)
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root]))
            case "children":
                reply(JellyfinReply(entries: request["parent"] as? String == root.id ? [album] : [track]))
            case "resume", "recent", "history", "discover", "search": reply(JellyfinReply(items: []))
            case "wide": reply(JellyfinReply(images: [:]))
            default: XCTFail("Unexpected request while browsing albums")
            }
        }
        library.username = "Viewer"
        library.connect(password: "fixture")
        library.openLibrary(root)
        let grid = try XCTUnwrap(library.directory)
        let session = try MusicEvidence(library, size: CGSize(width: 1180, height: 720))
        defer { session.window.close() }
        session.settle()
        let cover = try XCTUnwrap(session.controls["entry:album"])
        let play = try XCTUnwrap(session.controls["music.play:album"])
        XCTAssertTrue(cover.frame.contains(play.frame))
        XCTAssertGreaterThanOrEqual(play.frame.width, 30)
        XCTAssertNotNil(play.activate)
        let open = try XCTUnwrap(cover.activate)
        open()
        session.settle()
        let smallerCover = try XCTUnwrap(session.controls["entry:album"]?.frame)
        let song = try XCTUnwrap(session.controls["music.track:song"]?.frame)
        XCTAssertGreaterThan(song.minX, smallerCover.maxX)
        XCTAssertGreaterThan(song.width, 520)
        XCTAssertNotNil(session.controls["music.album:album"]?.activate)
        XCTAssertNil(library.musicTrack)
        session.window.setContentSize(CGSize(width: 560, height: 665))
        session.settle()
        let fullWidthSong = try XCTUnwrap(session.controls["music.track:song"]?.frame)
        XCTAssertLessThan(fullWidthSong.minX, 24)
        XCTAssertGreaterThan(fullWidthSong.width, 510)
        let back = try XCTUnwrap(session.controls["music.back"]?.activate)
        back()
        session.settle()
        XCTAssertTrue(library.directory === grid)
        XCTAssertNotNil(session.controls["entry:album"]?.activate)
        XCTAssertNil(session.controls["music.track:song"])
        XCTAssertNil(library.musicTrack)

        // Mount the surrounding library as well. The album needs just one
        // way back to the grid, even when the sidebar changes presentation.
        var visible: [String: HistoryControl] = [:]
        library.directoryControls = { visible = $0 }
        defer { library.directoryControls = nil }
        let host = NSHostingView(rootView: JellyfinView(library: library, close: {}, play: { _, _ in }))
        host.sizingOptions = []
        session.window.contentView = host
        library.openAlbum(album)
        session.settle()
        XCTAssertNotNil(visible["music.back"]?.activate)
        XCTAssertNil(visible["jellyfin.back"])
        session.window.setContentSize(CGSize(width: 1280, height: 720))
        session.settle()
        XCTAssertNil(visible["music.back"])
        // Both looks show the open album beside the list, and one click leads from one to the other.
        XCTAssertEqual(library.cinema.music, .cinema)
        try XCTUnwrap(visible["music.look:collection"]?.activate)()
        session.settle()
        XCTAssertEqual(library.cinema.music, .collection)
        XCTAssertNotNil(visible["music.track:song"]?.activate)
        try XCTUnwrap(visible["music.look:cinema"]?.activate)()
        session.settle()
        XCTAssertNotNil(visible["music.track:song"]?.activate)
        try XCTUnwrap(visible["jellyfin.back"]?.activate)()
        XCTAssertTrue(library.directory === grid)
    }
}
