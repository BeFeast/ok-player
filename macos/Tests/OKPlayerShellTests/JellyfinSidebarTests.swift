import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

final class JellyfinSidebarTests: XCTestCase {
    private func roots() throws -> [JellyfinNode] {
        let names = ["Movies", "Music", "TV Shows", "4K HDR", "Animation", "Anime", "Classics", "Comedy",
                     "Documentaries", "Family", "Short Films", "Acoustic", "Classical", "Electronic", "Jazz",
                     "Live Albums", "Soundtracks", "Vinyl", "Photos", "Travel"]
        return try names.enumerated().map { index, title in
            let data = """
            {"id":"r\(index)","title":"\(title)","kind":"CollectionFolder","folder":true,"collection":"movies"}
            """
            return try JSONDecoder().decode(JellyfinNode.self, from: Data(data.utf8))
        }
    }

    func testPinsAndFilterUseCurrentProfileObjectsOnly() throws {
        let navigator = JellyfinNavigator()
        let nodes = try roots()
        navigator.setLibraries(nodes)
        navigator.toggle(nodes[19])
        navigator.toggle(nodes[4])
        navigator.query = " TRaV "
        XCTAssertTrue(navigator.firstMatch === nodes.last)
        XCTAssertEqual(navigator.pinned.map(\.title), ["Travel"])
        XCTAssertTrue(navigator.others.isEmpty)
        navigator.query = "zzzzz"
        XCTAssertNil(navigator.firstMatch)
        navigator.query = ""
        XCTAssertEqual(navigator.pinned.map(\.title), ["Travel", "Animation"])
        XCTAssertEqual(navigator.others.count, 18)
        navigator.toggle(nodes[4])
        XCTAssertTrue(navigator.others[4] === nodes[4])
        navigator.setLibraries(Array(nodes.prefix(3)))
        XCTAssertTrue(navigator.pinned.isEmpty)
        navigator.toggle(nodes[1])
        navigator.reset()
        let next = try roots()
        navigator.setLibraries(next)
        navigator.toggle(nodes[1])
        XCTAssertTrue(navigator.favorites.isEmpty)
        XCTAssertTrue(navigator.others[1] === next[1])
    }

    @MainActor
    func testMountedSidebarFindsLastLibraryWithoutScrollingAndRestoresIt() throws {
        _ = NSApplication.shared
        let nodes = try roots()
        let photo = try JSONDecoder().decode(JellyfinNode.self, from: Data("""
        {"id":"memory","kind":"Photo","title":"Lake","folder":false,"artwork":true}
        """.utf8))
        var loads = [String]()
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: nodes))
            case "children":
                loads.append(request["root"] as? String ?? "")
                reply(JellyfinReply(entries: loads.last == "r19" ? [photo] : []))
            case "artworks":
                XCTAssertEqual(request["ids"] as? [String], ["memory"])
                reply(JellyfinReply(images: [:]))
            case "resume", "recent", "history", "discover", "search": reply(JellyfinReply(items: []))
            case "logout": reply(JellyfinReply())
            default: XCTFail("Unexpected library request")
            }
        }
        library.connect(password: "fixture")
        var controls: [String: HistoryControl] = [:]
        library.directoryControls = { controls = $0 }
        defer { library.directoryControls = nil }
        let view = JellyfinView(library: library, close: {}, play: { _, _ in })
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1280, height: 660),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        window.contentView = host
        func settle() {
            let deadline = Date().addingTimeInterval(0.22)
            repeat {
                host.layoutSubtreeIfNeeded()
                host.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < deadline
            XCTAssertFalse(window.isVisible)
        }
        func activate(_ key: String) throws {
            try XCTUnwrap(controls[key]?.activate, key)()
            settle()
        }
        settle()
        let frames = try nodes.map { try XCTUnwrap(controls["root:" + $0.id]?.frame, $0.title) }
        XCTAssertTrue(frames.allSatisfy { host.bounds.contains($0) && $0.height >= 24 })
        XCTAssertTrue(zip(frames, frames.dropFirst()).allSatisfy { $0.maxY <= $1.minY + 0.5 })
        XCTAssertTrue(loads.isEmpty)
        try activate("favorite:r19")
        let travelY = try XCTUnwrap(controls["root:r19"]?.frame.minY)
        XCTAssertLessThan(travelY, frames[1].minY)
        try activate("root:r19")
        let first = try XCTUnwrap(library.directory)
        XCTAssertTrue(first.node === nodes.last)
        try activate("directory.layout")
        XCTAssertTrue(first.listMode)
        try activate("entry:memory")
        XCTAssertTrue(first.photo === photo)
        try activate("jellyfin.back")
        XCTAssertNil(first.photo)
        XCTAssertTrue(first === library.directory)
        try activate("entry:memory")
        try activate("photo.close")
        XCTAssertNil(first.photo)
        try activate("root:r0")
        try activate("library.overview")
        XCTAssertNil(library.directory)
        window.setContentSize(CGSize(width: 440, height: 560))
        settle()
        try activate("jellyfin.libraries")
        library.navigator.query = "traV"
        settle()
        XCTAssertNil(controls["root:r0"])
        try activate("root:r19")
        XCTAssertTrue(first === library.directory)
        XCTAssertTrue(first.listMode)
        XCTAssertEqual(library.navigator.query, "")
        XCTAssertEqual(loads, ["r19", "r0"])
        library.signOut()
        XCTAssertTrue(library.navigator.favorites.isEmpty)
        XCTAssertNil(library.navigator.firstMatch)
    }
}
