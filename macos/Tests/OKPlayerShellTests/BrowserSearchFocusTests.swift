import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

final class BrowserSearchFocusTests: XCTestCase {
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
}
