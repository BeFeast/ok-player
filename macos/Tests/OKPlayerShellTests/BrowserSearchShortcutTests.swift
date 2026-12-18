import AppKit
import XCTest
@testable import OKPlayerShell

final class BrowserSearchShortcutTests: XCTestCase {
    @MainActor
    func testCommandFReachesFindBeforeTheFieldEditorOnEveryPage() throws {
        _ = NSApplication.shared
        let controller = PlayerWindowController(contentRect: NSRect(x: 0, y: 0, width: 800, height: 500))
        let window = controller.window
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let other = NSTextField(string: "Current filter")
        other.frame = NSRect(x: 20, y: 50, width: 220, height: 24)
        window.contentView?.addSubview(other)
        var calls = 0
        window.onFind = { calls += 1 }
        func find(repeating: Bool = false) throws -> NSEvent {
            try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: .command,
                                           timestamp: 0, windowNumber: window.windowNumber, context: nil,
                                           characters: "f", charactersIgnoringModifiers: "f",
                                           isARepeat: repeating, keyCode: 3))
        }
        for page in PlayerSection.allCases {
            controller.setLibraryVisible(page != .home, title: page.rawValue)
            XCTAssertTrue(window.makeFirstResponder(other))
            let before = calls
            XCTAssertTrue(window.performKeyEquivalent(with: try find()))
            XCTAssertEqual(calls, before + 1)
            XCTAssertTrue(window.performKeyEquivalent(with: try find(repeating: true)))
            XCTAssertEqual(calls, before + 1, "Holding the shortcut must not reopen the popover")
            window.sendEvent(try find())
            XCTAssertEqual(calls, before + 2, "A separate press can refocus the query")
            XCTAssertEqual(other.stringValue, "Current filter")
        }
    }
}
