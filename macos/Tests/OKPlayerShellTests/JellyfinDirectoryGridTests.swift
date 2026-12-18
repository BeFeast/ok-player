import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

final class JellyfinDirectoryGridTests: XCTestCase {
    private func decode(_ json: String) throws -> JellyfinNode {
        try JSONDecoder().decode(JellyfinNode.self, from: Data(json.utf8))
    }

    @MainActor
    func testVideoCardsWrapKeepTheirAspectAndOpenTheOriginalItem() throws {
        _ = NSApplication.shared
        let root = try decode("""
        {"id":"root","kind":"CollectionFolder","title":"Recordings","folder":true}
        """)
        let clips = try (1...8).map { index in
            try decode("""
            {"id":"clip\(index)","title":"Shot \(index)","kind":"Video","folder":false,
             "video":{"id":"clip\(index)","title":"Shot \(index)","kind":"Video","duration":120,
                      "position":30,"progress":0.25,"artwork":false}}
            """)
        }
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root]))
            case "children": reply(JellyfinReply(entries: clips))
            case "resume", "recent", "history", "discover", "search": reply(JellyfinReply(items: []))
            default: XCTFail("Unexpected request while opening a directory")
            }
        }
        library.username = "Viewer"
        library.connect(password: "fixture")
        library.openLibrary(root)
        let page = try XCTUnwrap(library.directory)
        var controls: [String: HistoryControl] = [:]
        let view = GeometryReader { geometry in
            JellyfinDirectoryView(library: library, page: page, width: geometry.size.width, playingInCorner: false)
        }
        .coordinateSpace(name: "history-surface")
        .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 }
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 1280, height: 720),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        host.frame = window.contentRect(forFrameRect: window.frame)
        window.contentView = host

        for (width, columns) in [(1280, 4), (440, 2)] {
            window.setContentSize(CGSize(width: width, height: 720))
            let deadline = Date().addingTimeInterval(0.3)
            repeat {
                host.layoutSubtreeIfNeeded()
                host.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < deadline
            XCTAssertFalse(window.isVisible)
            let first = try XCTUnwrap(controls["directory.art:clip1"]?.frame)
            let end = try XCTUnwrap(controls["directory.art:clip\(columns)"]?.frame)
            let next = try XCTUnwrap(controls["directory.art:clip\(columns + 1)"]?.frame)
            XCTAssertEqual(first.width / first.height, 16.0 / 9.0, accuracy: 0.02)
            XCTAssertEqual(first.minY, end.minY, accuracy: 1)
            XCTAssertGreaterThan(end.minX, first.maxX)
            XCTAssertLessThanOrEqual(end.maxX, CGFloat(width))
            XCTAssertGreaterThan(next.minY, first.maxY)
            XCTAssertEqual(next.minX, first.minX, accuracy: 1)
        }
        try XCTUnwrap(controls["entry:clip2"]?.activate)()
        XCTAssertEqual(library.selection?.id, "clip2")
        library.selection = nil
        XCTAssertTrue(library.directory === page)
    }
}
