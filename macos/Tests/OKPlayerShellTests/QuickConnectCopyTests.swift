import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

final class QuickConnectCopyTests: XCTestCase {
    private func pairing(_ digits: String, page: String) throws -> JellyfinReply {
        let json = """
        {"code":"\(digits)","quickConnectURL":"https://media.example.org:8920/jf/web/index.html?okp=\(page)#/quickconnect?code=\(digits)"}
        """
        return try JSONDecoder().decode(JellyfinReply.self, from: Data(json.utf8))
    }

    @MainActor
    func testDisplayingAPairingCodeDoesNotOpenABrowserOrReplaceTheClipboard() throws {
        _ = NSApplication.shared
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        board.clearContents()
        XCTAssertTrue(board.setString("existing text", forType: .string))
        let original = board.changeCount
        let response = try pairing("012345", page: "first")
        let library = JellyfinLibrary { _, reply in reply(response) }
        var opened: [URL] = []
        library.openQuickConnectURL = { opened.append($0); return true }
        library.connect()
        XCTAssertEqual(library.code, "012345")
        var controls: [String: HistoryControl] = [:]
        let view = JellyfinView(library: library, close: {}, play: { _, _ in }, quickConnectPasteboard: board)
            .coordinateSpace(name: "history-surface")
            .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 }
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        host.frame = CGRect(x: 0, y: 0, width: 640, height: 400)
        let window = NSWindow(contentRect: host.frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        window.alphaValue = 0
        window.orderFront(nil)
        let deadline = Date().addingTimeInterval(2)
        repeat {
            host.layoutSubtreeIfNeeded()
            window.displayIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        } while controls["jellyfin.quickConnect.open"] == nil && Date() < deadline
        let open = try XCTUnwrap(controls["jellyfin.quickConnect.open"]?.activate)
        let copy = try XCTUnwrap(controls["jellyfin.quickConnect.copy"]?.activate)
        let cancel = try XCTUnwrap(controls["jellyfin.quickConnect.cancel"]?.activate)
        XCTAssertTrue(opened.isEmpty)
        library.server = "other.example.org"
        open()
        XCTAssertEqual(opened.map(\.absoluteString), [
            "https://media.example.org:8920/jf/web/index.html?okp=first#/quickconnect?code=012345"
        ])
        XCTAssertEqual(board.changeCount, original)
        XCTAssertEqual(board.string(forType: .string), "existing text")
        copy()
        XCTAssertTrue(library.quickConnectCopy.copied)
        XCTAssertEqual(board.string(forType: .string), "012345")
        cancel()
        XCTAssertNil(library.pairing)
        open()
        copy()
        XCTAssertNil(board.string(forType: .string))
        XCTAssertEqual(opened.count, 1)
    }

    @MainActor
    func testBrowserFailureRetryReplacementAndCancellationRespectPairingAndPasteboardOwnership() throws {
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        var replies: [(JellyfinReply) -> Void] = []
        let library = JellyfinLibrary { _, reply in replies.append(reply) }
        var opened: [URL] = []
        library.openQuickConnectURL = { opened.append($0); return opened.count > 1 }
        library.connect()
        replies[0](try pairing("012345", page: "first"))
        let first = try XCTUnwrap(library.pairing)
        library.openQuickConnect(first)
        XCTAssertTrue(library.browserFailed)
        XCTAssertEqual(library.pairing, first)
        library.quickConnectCopy.copy(first.code, to: board)
        library.openQuickConnect(first)
        XCTAssertFalse(library.browserFailed)
        XCTAssertEqual(board.string(forType: .string), first.code)
        XCTAssertEqual(opened.count, 2)

        library.connect()
        XCTAssertNil(library.pairing)
        XCTAssertNil(board.string(forType: .string))
        library.openQuickConnect(first)
        replies[1](try pairing("000932", page: "second"))
        let second = try XCTUnwrap(library.pairing)
        library.openQuickConnect(first)
        XCTAssertEqual(opened.count, 2)
        library.openQuickConnect(second)
        XCTAssertEqual(opened.last?.fragment, "/quickconnect?code=000932")
        library.quickConnectCopy.copy(second.code, to: board)
        library.signOut()
        library.openQuickConnect(second)
        XCTAssertNil(library.pairing)
        XCTAssertNil(board.string(forType: .string))
        XCTAssertEqual(opened.count, 3)
    }

    @MainActor
    func testMissingAndNonWebLinksKeepManualPairingAvailable() throws {
        for url in [nil, URL(string: "file:///document"), URL(string: "https://user@media.example.org")] {
            let library = JellyfinLibrary { request, reply in
                guard request["action"] as? String == "connect" else { return }
                reply(JellyfinReply(code: "012345", quickConnectURL: url))
            }
            library.openQuickConnectURL = { _ in XCTFail("Unexpected browser launch"); return false }
            library.connect()
            let displayed = try XCTUnwrap(library.pairing)
            XCTAssertEqual(displayed.code, "012345")
            XCTAssertNil(displayed.browserURL)
            library.openQuickConnect(displayed)
            library.signOut()
        }
    }

    func testOnlyThePairingCodeIsCopiedAndOutlivesTheBriefConfirmation() {
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let confirmation = ManualHideTimer()
        let expiry = ManualHideTimer()
        let action = QuickConnectCopy(confirmation: confirmation, expiry: expiry)
        action.copy("012345", to: board)

        XCTAssertTrue(action.copied)
        XCTAssertEqual(board.pasteboardItems?.count, 1)
        XCTAssertEqual(board.string(forType: .string), "012345")
        XCTAssertTrue(board.types?.contains(.init("org.nspasteboard.TransientType")) == true)
        XCTAssertTrue(board.types?.contains(.init("org.nspasteboard.ConcealedType")) == true)
        XCTAssertEqual(confirmation.delay, 2)
        confirmation.elapse()
        XCTAssertFalse(action.copied)
        XCTAssertEqual(board.string(forType: .string), "012345")
        XCTAssertEqual(expiry.delay, 60)
        expiry.elapse()
        XCTAssertNil(board.string(forType: .string))
    }

    func testLeavingQuickConnectClearsAnOwnedCopyImmediately() {
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let action = QuickConnectCopy()
        action.copy("012345", to: board)
        action.dismiss()
        XCTAssertFalse(action.copied)
        XCTAssertNil(board.string(forType: .string))
    }

    func testExpiryAndDismissalLeaveANewerCopyOfTheSameTextAlone() {
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let expiry = ManualHideTimer()
        let action = QuickConnectCopy(expiry: expiry)
        action.copy("012345", to: board)
        board.clearContents()
        XCTAssertTrue(board.setString("012345", forType: .string))
        let newer = board.changeCount
        expiry.elapse()
        action.dismiss()
        XCTAssertEqual(board.changeCount, newer)
        XCTAssertEqual(board.string(forType: .string), "012345")
    }
}
