import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

final class BrowserShortcutTests: XCTestCase {
    private var roots: [JellyfinNode] = []
    private var opened: [String] = []
    private var holdVisibility = false
    private lazy var library = JellyfinLibrary { [unowned self] request, reply in
        switch request["action"] as? String {
        case "login": reply(JellyfinReply(user: "Viewer"))
        case "visibility":
            if !holdVisibility { reply(JellyfinReply(libraries: roots)) }
        case "resume", "recent", "history", "search": reply(JellyfinReply(items: []))
        case "children":
            let root = request["root"] as? String
            XCTAssertEqual(request["parent"] as? String, root)
            opened.append(root ?? "")
            reply(JellyfinReply(entries: []))
        case "logout": reply(JellyfinReply())
        default: XCTFail("Unexpected library request")
        }
    }

    private func folder(_ id: String, _ title: String, _ collection: String) throws -> JellyfinNode {
        let row: [String: Any] = ["id": id, "title": title, "kind": "CollectionFolder",
                                  "collection": collection, "folder": true]
        return try JSONDecoder().decode(JellyfinNode.self, from: JSONSerialization.data(withJSONObject: row))
    }

    private func connect() -> BrowserChrome {
        library.connect(password: "fixture")
        let chrome = BrowserChrome()
        chrome.library = library
        chrome.select = { [weak chrome] in chrome?.selected = $0 }
        return chrome
    }

    func testShortcutsUseCollectionTypeAndOpenTheChosenLibraryWithoutReplacingPlayback() throws {
        roots = try [folder("a", "Music", "movies"), folder("b", "Vinyl", "Music"),
                     folder("c", "Vinyl", "music"), folder("d", "Photos", "mixed")]
        let chrome = connect()
        XCTAssertEqual(chrome.shortcutRoots(.movies).map(\.id), ["a"])
        XCTAssertEqual(chrome.shortcutRoots(.music).map(\.id), ["b", "c"])
        XCTAssertTrue(chrome.shortcutRoots(.photos).isEmpty)

        let navigation = PlayerNavigation()
        navigation.browse(.history)
        navigation.opening()
        let generation = navigation.openCount
        chrome.local = true
        chrome.select = { [weak chrome] in
            navigation.browse($0)
            chrome?.selected = $0
        }
        library.navigator.query = "something else"
        library.query = "old search"
        library.search()
        chrome.openLibrary(roots[2])
        XCTAssertEqual(chrome.destination, .jellyfin)
        XCTAssertTrue(library.directory?.node === roots[2])
        XCTAssertTrue(library.navigator.query.isEmpty)
        XCTAssertTrue(library.searchTerm.isEmpty)
        chrome.openLibraries()
        XCTAssertNil(library.directory)
        XCTAssertEqual(library.shelf, .home)
        XCTAssertEqual(opened, ["c"])
        XCTAssertEqual(navigation.openCount, generation)
        XCTAssertTrue(navigation.inCorner)
        navigation.ended()
        XCTAssertEqual(navigation.section, .history)
    }

    func testAnOldMenuCannotNavigateAcrossAccountsOrDuringPrivacyChanges() throws {
        let old = try folder("same", "Travel", "photos")
        roots = [old]
        let chrome = connect()
        let current = try folder(old.id, old.title, "photos")
        roots = [current]
        library.signOut()
        library.connect(password: "fixture")
        chrome.openLibrary(old)
        XCTAssertTrue(chrome.shortcutRoots(.photos).first === current)
        chrome.isPrivate = true
        XCTAssertTrue(chrome.shortcutRoots(.photos).isEmpty)
        chrome.openLibrary(current)
        chrome.openLibraries()
        chrome.isPrivate = false
        library.observePlayback(SessionSnapshot(), privateSession: true)
        XCTAssertTrue(chrome.shortcutRoots(.photos).isEmpty)
        chrome.openLibrary(current)
        holdVisibility = true
        library.observePlayback(SessionSnapshot(), privateSession: false)
        XCTAssertTrue(library.applyingVisibility)
        chrome.openLibraries()
        XCTAssertEqual(chrome.destination, .home)
        XCTAssertTrue(opened.isEmpty)
    }

    @MainActor
    func testMountedHomeFitsThreeShortcutsOrTheReturnActionAndAlwaysReachesLibraries() throws {
        _ = NSApplication.shared
        roots = try [folder("films", "A very long server name for a movie collection", "movies"),
                     folder("records", "Studio recordings and live performances", "music"),
                     folder("photos", "Travel and family photographs", "photos")]
        let chrome = connect()
        var controls: [String: HistoryControl] = [:]
        let bar = BrowserToolbar(model: chrome)
            .coordinateSpace(name: "history-surface")
            .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 }
        let host = NSHostingView(rootView: bar)
        host.sizingOptions = []
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 440, height: 40),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        func settle() {
            let deadline = Date().addingTimeInterval(0.15)
            repeat {
                host.layoutSubtreeIfNeeded()
                host.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < deadline
        }
        func check(_ ids: [String]) throws {
            settle()
            let frames = try (["source"] + ids + ["actions"]).map { id in
                try XCTUnwrap(controls["browser." + id]?.frame, id)
            }
            for frame in frames {
                XCTAssertGreaterThanOrEqual(frame.width, 26)
                XCTAssertTrue(host.bounds.insetBy(dx: -1, dy: -1).contains(frame))
            }
            for (left, right) in zip(frames, frames.dropFirst()) {
                XCTAssertLessThanOrEqual(left.maxX, right.minX)
            }
            XCTAssertNotNil(controls["browser.libraries"]?.activate)
        }
        chrome.playing = true
        chrome.videoTitle = "A movie with a long title to resume at the same position"
        for width: CGFloat in [440, 700, 1280] {
            window.setContentSize(CGSize(width: width, height: 40))
            library.musicSession.canReturn = false
            try check(["movies", "music", "photos"])
            XCTAssertNil(controls["browser.return"])
            library.musicSession.canReturn = true
            try check(["return"])
            for kind in ["movies", "music", "photos"] { XCTAssertNil(controls["browser." + kind]) }
        }
        library.musicSession.canReturn = false
        settle()
        try XCTUnwrap(controls["browser.photos"]?.activate)()
        XCTAssertEqual(opened, ["photos"])
        XCTAssertEqual(chrome.destination, .jellyfin)
        chrome.navigate(to: .home)
        settle()
        try XCTUnwrap(controls["browser.libraries"]?.activate)()
        XCTAssertEqual(chrome.destination, .jellyfin)
        XCTAssertNil(library.directory)
    }
}
