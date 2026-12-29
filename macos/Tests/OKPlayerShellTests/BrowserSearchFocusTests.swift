import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

final class BrowserSearchFocusTests: XCTestCase {
    @MainActor
    func testCommandFEditsMoviesLocalFilesAndHistoryInPlace() throws {
        _ = NSApplication.shared
        let app = PlayerApp()
        // The sample catalogue shows an account the real client never signed in to.
        // Its answer to the search that follows typing is an expired sign-in, which
        // rightly clears the query, so a signed-in server has to answer here.
        var searches: [String] = []
        app.jellyfinLibrary = JellyfinLibrary { request, reply in
            guard request["action"] as? String == "search" else { return }
            searches.append(request["query"] as? String ?? "")
            reply(JellyfinReply(items: []))
        }
        let rect = NSRect(x: 0, y: 0, width: 980, height: 640)
        let controller = PlayerWindowController(contentRect: rect)
        let window = controller.window
        window.isReleasedWhenClosed = false
        defer { window.close() }
        app.window = window
        app.windowBehaviour = controller
        app.connectBrowser()
        controller.setLibraryVisible(true)
        let chrome = app.browser.chrome
        chrome.selected = .library
        let library = app.jellyfinLibrary
        library.loadVerificationCatalogue()
        library.show(.movies)
        let catalog = LocalCatalog(send: { _, reply in reply(LocalCatalogReply(folders: [], items: [])) })
        let host = NSHostingView(rootView: LibraryBrowser(library: library, catalog: catalog, chrome: chrome,
                                                         close: {}, play: { _, _ in }, enqueue: { _ in }))
        host.sizingOptions = []
        host.frame = rect
        window.contentView = host
        window.makeKeyAndOrderFront(nil)

        func settle(until ready: () -> Bool) {
            let deadline = Date().addingTimeInterval(2)
            repeat {
                window.contentView?.layoutSubtreeIfNeeded()
                window.contentView?.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while !ready() && Date() < deadline
        }
        func find() throws {
            let event = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: .command,
                                                      timestamp: 0, windowNumber: window.windowNumber, context: nil,
                                                      characters: "f", charactersIgnoringModifiers: "f",
                                                      isARepeat: false, keyCode: 3))
            XCTAssertTrue(window.performKeyEquivalent(with: event))
        }
        func edit(_ query: String, read: () -> String) throws {
            XCTAssertTrue(window.makeFirstResponder(nil))
            settle { !(window.firstResponder is NSTextView) }
            try find()
            settle { window.firstResponder is NSTextView }
            let editor = try XCTUnwrap(window.firstResponder as? NSTextView)
            editor.insertText(query, replacementRange: editor.selectedRange())
            settle { read() == query }
            XCTAssertEqual(read(), query)
            try find()
            XCTAssertTrue(window.firstResponder === editor)
            XCTAssertEqual(editor.selectedRange(), NSRange(location: 0, length: query.utf16.count))
            XCTAssertFalse(chrome.searching)
        }

        try edit("River") { library.query }
        XCTAssertEqual(library.shelf, .movies)
        chrome.local = true
        settle { catalog.loaded }
        try edit("Forest") { catalog.query }
        // The movie search starts by itself once typing pauses, often only now, behind Local Files.
        settle { !searches.isEmpty }
        XCTAssertEqual(searches, ["River"])
        XCTAssertEqual(library.searchTerm, "River")
        XCTAssertEqual(library.query, "River")

        chrome.selected = .history
        window.contentView = app.history.welcomeView
        app.history.present(.history)
        try edit("Yesterday") { app.history.page.search }
        XCTAssertEqual(catalog.query, "Forest")

        var unifiedRequests = 0
        chrome.find = { unifiedRequests += 1 }
        chrome.selected = .library
        chrome.librarySource = .playlists
        window.contentView = host
        // Empty playlists have no filter. Neither retained grid should accept Find.
        settle { !(window.firstResponder is NSTextView) }
        try find()
        XCTAssertEqual(unifiedRequests, 1)
        chrome.selected = .home
        app.history.present(.home)
        try find()
        XCTAssertEqual(unifiedRequests, 2)
    }

    @MainActor
    func testRepeatedFindReturnsToTheSameEditorAndSelectsTheExistingQuery() throws {
        _ = NSApplication.shared
        let chrome = BrowserChrome()
        chrome.queueShown = true
        chrome.selected = .library
        let link = HistorySessionLink(query: { _ in nil }, dispatch: { _ in .noOp })
        let history = HistoryPageModel(session: link, open: { _, _ in }, reveal: { _ in })
        let catalog = LocalCatalog(send: { _, reply in reply(LocalCatalogReply(folders: [], items: [])) })
        let library = JellyfinLibrary { _, _ in XCTFail("A signed-out server must not be contacted") }
        var builds = 0
        func find() {
            chrome.presentSearch {
                builds += 1
                return AnyView(LibrarySearch(chrome: chrome, library: library, catalog: catalog, history: history,
                                             posters: HistoryPosters(canDecode: false), select: { _ in }, local: { _ in }))
            }
        }
        find()
        XCTAssertFalse(chrome.queueShown)
        let host = NSHostingView(rootView: try XCTUnwrap(chrome.searchView))
        host.sizingOptions = []
        host.frame = NSRect(x: 0, y: 0, width: 406, height: 310)
        let window = NSWindow(contentRect: host.frame, styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        let deadline = Date().addingTimeInterval(2)
        repeat {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        } while chrome.searchField?.window == nil && Date() < deadline
        let field = try XCTUnwrap(chrome.searchField)
        XCTAssertTrue(field.window === window)
        find()
        let editor = try XCTUnwrap(field.currentEditor() as? NSTextView)
        XCTAssertTrue(window.firstResponder === editor)
        editor.insertText("River Walk", replacementRange: editor.selectedRange())
        XCTAssertEqual(chrome.searchText, "River Walk")
        XCTAssertTrue(window.makeFirstResponder(nil))
        find()
        let refocused = try XCTUnwrap(field.currentEditor() as? NSTextView)
        XCTAssertTrue(window.firstResponder === refocused)
        XCTAssertEqual(refocused.string, "River Walk")
        XCTAssertEqual(refocused.selectedRange(), NSRange(location: 0, length: 10))
        XCTAssertEqual(builds, 1)
        XCTAssertEqual(chrome.destination, .jellyfin)
        chrome.dismissSearch()
        XCTAssertNil(chrome.searchField)
        XCTAssertNil(chrome.searchView)
        XCTAssertFalse(chrome.searching)
        XCTAssertEqual(chrome.searchText, "")
    }

    /// The search popover has results of its own (#1741).
    @MainActor
    func testTheOpenSearchIsSentAgainWhenOtherFoldersAreHidden() throws {
        _ = NSApplication.shared
        let chrome = BrowserChrome()
        let link = HistorySessionLink(query: { _ in nil }, dispatch: { _ in .noOp })
        let history = HistoryPageModel(session: link, open: { _, _ in }, reveal: { _ in })
        let catalog = LocalCatalog(send: { _, reply in reply(LocalCatalogReply(folders: [], items: [])) })
        var lookups: [String] = []
        var hiddenSet = 0
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "resume", "recent": reply(JellyfinReply(items: []))
            case "lookup":
                lookups.append(request["query"] as? String ?? "")
                reply(JellyfinReply(items: []))
            case "folders":
                reply(JellyfinReply(folders: hiddenSet == 0 ? "loading" : "ready", hiddenSet: hiddenSet))
            default: reply(JellyfinReply())
            }
        }
        library.asksForFolders = true
        library.connect(password: "fixture")
        chrome.presentSearch {
            AnyView(LibrarySearch(chrome: chrome, library: library, catalog: catalog, history: history,
                                  posters: HistoryPosters(canDecode: false), select: { _ in }, local: { _ in }))
        }
        chrome.searchText = "River"
        let host = NSHostingView(rootView: try XCTUnwrap(chrome.searchView))
        host.sizingOptions = []
        host.frame = NSRect(x: 0, y: 0, width: 406, height: 310)
        let window = NSWindow(contentRect: host.frame, styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        func run(until done: () -> Bool, for seconds: TimeInterval = 30) {
            let deadline = Date().addingTimeInterval(seconds)
            while !done() && Date() < deadline {
                host.layoutSubtreeIfNeeded()
                host.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            }
        }
        run(until: { !lookups.isEmpty })
        XCTAssertEqual(lookups, ["River"])
        hiddenSet = 1
        run(until: { lookups.count > 1 })
        run(until: { false }, for: 1)
        XCTAssertEqual(lookups, ["River", "River"])
        chrome.dismissSearch()
    }
}
