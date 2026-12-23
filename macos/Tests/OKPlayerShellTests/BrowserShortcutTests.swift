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
    func testMountedHomeFitsTheDestinationsAndTheReturnAction() throws {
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
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 440, height: BrowserToolbar.height),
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
            let frames = try (ids + ["actions"]).map { id in
                try XCTUnwrap(controls["browser." + id]?.frame, id)
            }
            for frame in frames {
                XCTAssertGreaterThanOrEqual(frame.width, 26)
                XCTAssertTrue(host.bounds.insetBy(dx: -1, dy: -1).contains(frame))
            }
            for (left, right) in zip(frames, frames.dropFirst()) {
                XCTAssertLessThanOrEqual(left.maxX, right.minX)
            }
        }
        chrome.playing = true
        chrome.videoTitle = "A movie with a long title to resume at the same position"
        let tabs = ["home", "youtube", "movies", "music", "photos", "history", "library"]
        for width: CGFloat in [440, 700, 1280] {
            window.setContentSize(CGSize(width: width, height: BrowserToolbar.height))
            let places = width < BrowserToolbar.tabsWidth ? ["source"] : tabs
            library.musicSession.canReturn = false
            try check(places)
            XCTAssertNil(controls["browser.return"])
            library.musicSession.canReturn = true
            try check(places + ["return"])
        }
        library.musicSession.canReturn = false
        settle()
        try XCTUnwrap(controls["browser.photos"]?.activate)()
        XCTAssertEqual(opened, ["photos"])
        XCTAssertEqual(chrome.destination, .jellyfin)
        chrome.navigate(to: .home)
        settle()
        try XCTUnwrap(controls["browser.library"]?.activate)()
        XCTAssertEqual(chrome.destination, .jellyfin)
        XCTAssertNil(library.directory)
    }

    @MainActor
    private func mount(_ chrome: BrowserChrome, _ body: (NSWindow, NSView, () -> Void, () -> [String: HistoryControl]) throws -> Void) rethrows {
        _ = NSApplication.shared
        var controls: [String: HistoryControl] = [:]
        let host = NSHostingView(rootView: BrowserToolbar(model: chrome)
            .coordinateSpace(name: "history-surface")
            .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 })
        host.sizingOptions = []
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 440, height: BrowserToolbar.height),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        try body(window, host, {
            let deadline = Date().addingTimeInterval(0.12)
            repeat {
                host.layoutSubtreeIfNeeded()
                host.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < deadline
        }, { controls })
    }

    private func sourceMenu(in view: NSView) -> BrowserSourceButton? {
        (view as? BrowserSourceButton) ?? view.subviews.lazy.compactMap { self.sourceMenu(in: $0) }.first
    }

    private func threeCollections() throws -> [JellyfinNode] {
        try [folder("films", "Movies", "movies"), folder("records", "Music", "music"), folder("photos", "Photos", "photos")]
    }

    @MainActor
    func testTheRowNeverRunsUnderTheWindowButtonsOrPastTheEdge() throws {
        roots = try threeCollections()
        let chrome = connect()
        chrome.playing = true
        chrome.videoTitle = "A song with a long title to resume at the same position"
        try mount(chrome) { window, host, settle, controls in
            for (section, source) in [(PlayerSection?.some(.home), BrowserDestination.jellyfin), (.library, .local),
                                      (.library, .playlists), (nil, .jellyfin)] {
                chrome.selected = section
                chrome.librarySource = source
                for (returns, pinned, isPrivate) in [(false, false, false), (true, false, false), (true, true, true)] {
                    library.musicSession.canReturn = returns
                    chrome.pinned = pinned
                    chrome.isPrivate = isPrivate
                    for width: CGFloat in [440, 700, 860, 950, 980, 1070, 1100, 1140, 1170, 1197, 1280] {
                        window.setContentSize(CGSize(width: width, height: BrowserToolbar.height))
                        settle()
                        let place = "\(section?.rawValue ?? "Video") \(source) \(returns) \(pinned) \(isPrivate) \(width)"
                        let shown = controls().filter { !["browser.search", "browser.menu"].contains($0.key) }
                        XCTAssertNotNil(shown["browser.actions"], place)
                        XCTAssertEqual(shown["browser.return"] != nil, returns, place)
                        XCTAssertEqual(shown["browser.pin"] != nil, pinned, place)
                        let frames = shown.values.map(\.frame).sorted { $0.minX < $1.minX }
                        XCTAssertGreaterThanOrEqual(try XCTUnwrap(frames.first).minX, 84, place)
                        XCTAssertLessThanOrEqual(try XCTUnwrap(frames.last).maxX, width, place)
                        for (left, right) in zip(frames, frames.dropFirst()) {
                            XCTAssertLessThanOrEqual(left.maxX, right.minX + 0.5, place)
                        }
                    }
                }
            }
        }
    }

    @MainActor
    func testTheNarrowMenuOpensEachCollectionAndReadsWhiteOverVideo() throws {
        roots = try threeCollections()
        let chrome = connect()
        try mount(chrome) { window, host, settle, _ in
            window.appearance = NSAppearance(named: .aqua)
            for width: CGFloat in [440, 700] {
                window.setContentSize(CGSize(width: width, height: BrowserToolbar.height))
                for root in roots {
                    chrome.navigate(to: .home)
                    settle()
                    let menu = try XCTUnwrap(sourceMenu(in: host)?.menu)
                    let item = try XCTUnwrap(menu.item(withTitle: root.title))
                    menu.performActionForItem(at: menu.index(of: item))
                    XCTAssertTrue(library.directory?.node === root)
                }
                chrome.selected = nil
                settle()
                let button = try XCTUnwrap(sourceMenu(in: host))
                let bitmap = try XCTUnwrap(button.bitmapImageRepForCachingDisplay(in: button.bounds))
                button.cacheDisplay(in: button.bounds, to: bitmap)
                var ink = 0, dark = 0
                for x in 0..<bitmap.pixelsWide {
                    for y in 0..<bitmap.pixelsHigh {
                        guard let color = bitmap.colorAt(x: x, y: y)?.usingColorSpace(.sRGB), color.alphaComponent > 0.6 else { continue }
                        ink += 1
                        if color.brightnessComponent < 0.6 { dark += 1 }
                    }
                }
                XCTAssertGreaterThan(ink, 40)
                XCTAssertLessThan(Double(dark), Double(ink) * 0.1)
            }
        }
    }

    @MainActor
    func testAPrivateSessionStillReachesJellyfinFromTheLibrary() throws {
        roots = try threeCollections()
        let chrome = connect()
        chrome.isPrivate = true
        chrome.openLibrarySection()
        XCTAssertEqual(chrome.destination, .jellyfin)
        chrome.navigate(to: .local)
        try mount(chrome) { window, _, settle, controls in
            window.setContentSize(CGSize(width: 1280, height: BrowserToolbar.height))
            settle()
            try XCTUnwrap(controls()["browser.source.Jellyfin"]?.activate)()
        }
        XCTAssertEqual(chrome.destination, .jellyfin)
    }

    @MainActor
    func testFullscreenHidesThePinItCannotUse() throws {
        let chrome = BrowserChrome()
        chrome.pinned = true
        try mount(chrome) { window, _, settle, controls in
            window.setContentSize(CGSize(width: 1280, height: BrowserToolbar.height))
            settle()
            XCTAssertNotNil(controls()["browser.pin"])
            chrome.fullscreen = true
            settle()
            XCTAssertNil(controls()["browser.pin"])
        }
    }
}
