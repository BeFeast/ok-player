import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

final class JellyfinDirectoryGridTests: XCTestCase {
    private func decode(_ json: String) throws -> JellyfinNode {
        try JSONDecoder().decode(JellyfinNode.self, from: Data(json.utf8))
    }

    func testCameraCaptionKeepsTheFilenameAndSearchesBothForms() throws {
        let name = "DJI_20240229140607_0012_D.MP4"
        let node = try decode("""
        {"id":"clip","title":"\(name)","kind":"Video","folder":false}
        """)
        let caption = DirectoryCaption(node)
        XCTAssertEqual(caption.title, "29 Feb 2024  ·  14:06:07")
        XCTAssertEqual(caption.detail, "DJI 0012")
        XCTAssertEqual(caption.original, name)
        XCTAssertTrue(caption.matches("0012_D.mp4"))
        XCTAssertTrue(caption.matches("29 feb"))
        XCTAssertTrue(caption.matches("DJI 0012"))
        let invalid = try decode("""
        {"id":"other","title":"DJI_20240230140607_0012_D.MP4","kind":"Video","folder":false}
        """)
        XCTAssertEqual(DirectoryCaption(invalid).title, invalid.title)
    }

    private struct Browser: View {
        let library: JellyfinLibrary
        var playlists: SavedPlaylistsModel? = nil
        var body: some View {
            if let page = library.directory {
                GeometryReader { geometry in
                    JellyfinDirectoryView(library: library, page: page, width: geometry.size.width, playingInCorner: false,
                                          playlists: playlists)
                }
                .id(ObjectIdentifier(page))
            }
        }
    }

    @MainActor
    func testVideoCardsWrapKeepTheirAspectAndOpenTheOriginalItem() throws {
        _ = NSApplication.shared
        let root = try decode("""
        {"id":"root","kind":"CollectionFolder","title":"Recordings","folder":true}
        """)
        let clips = try (1...40).map { index -> JellyfinNode in
            if index == 3 {
                return try decode(#"{"id":"clip3","title":"Nested","kind":"Folder","folder":true}"#)
            }
            if index == 4 {
                return try decode(#"{"id":"clip4","title":"Book","kind":"Book","folder":false}"#)
            }
            let title = index == 1 ? "DJI_20240229140607_0012_D.MP4" : "Shot \(index)"
            return try decode("""
            {"id":"clip\(index)","title":"\(title)","kind":"Video","folder":false,
             "video":{"id":"clip\(index)","title":"\(title)","kind":"Video","duration":120,
                      "position":30,"progress":0.25,"artwork":\(index == 1)}}
            """)
        }
        let image = try XCTUnwrap(NSImage(systemSymbolName: "film", accessibilityDescription: nil)?.tiffRepresentation)
        var requested: [String] = []
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root]))
            case "children":
                reply(JellyfinReply(entries: request["parent"] as? String == "root" ? clips : []))
            case "artworks":
                requested += request["ids"] as? [String] ?? []
                reply(JellyfinReply(images: ["clip1": image]))
            case "resume", "recent", "history", "discover", "search": reply(JellyfinReply(items: []))
            default: XCTFail("Unexpected request while opening a directory")
            }
        }
        library.username = "Viewer"
        library.connect(password: "fixture")
        library.openLibrary(root)
        let page = try XCTUnwrap(library.directory)
        var controls: [String: HistoryControl] = [:]
        let view = Browser(library: library)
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

        func render() {
            let deadline = Date().addingTimeInterval(0.3)
            repeat {
                host.layoutSubtreeIfNeeded()
                host.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < deadline
        }

        for (width, columns) in [(1280, 4), (440, 2)] {
            window.setContentSize(CGSize(width: width, height: 720))
            render()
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
        XCTAssertEqual(requested, ["clip1"])
        XCTAssertNotNil(controls["directory.image:clip1"])
        XCTAssertNotNil(controls["directory.original:clip1"])
        XCTAssertNotNil(controls["directory.placeholder:clip2"])
        XCTAssertNotNil(controls["directory.unavailable:clip4"])
        XCTAssertNil(controls["entry:clip4"])
        try XCTUnwrap(controls["entry:clip2"]?.activate)()
        XCTAssertEqual(library.selection?.id, "clip2")
        library.selection = nil
        XCTAssertTrue(library.directory === page)

        // Back builds the list anew with its position already set, as in the app.
        // SwiftUI may ignore a position written into a list that is on screen.
        try XCTUnwrap(controls["entry:clip3"]?.activate)()
        render()
        XCTAssertEqual(library.directory?.node.id, "clip3")
        page.anchor = "clip17"
        library.backToParent()
        render()
        XCTAssertTrue(library.directory === page)
        let before = try XCTUnwrap(controls["directory.art:clip17"]?.frame)
        let top = try XCTUnwrap(controls["directory.list"]?.frame).minY
        XCTAssertGreaterThan(top, 0)
        XCTAssertEqual(before.minY, top, accuracy: 2, "Back shows the whole saved row, from the top of the list")
        page.filter = "Nested"
        render()
        try XCTUnwrap(controls["entry:clip3"]?.activate)()
        render()
        XCTAssertEqual(library.directory?.node.id, "clip3")
        XCTAssertNotNil(controls["directory.empty"])
        library.backToParent()
        render()
        XCTAssertTrue(library.directory === page)
        XCTAssertEqual(page.filter, "Nested")
        XCTAssertEqual(page.anchor, "clip17")
        page.filter = "absent"
        render()
        try XCTUnwrap(controls["directory.clearFilter"]?.activate)()
        render()
        let restored = try XCTUnwrap(controls["directory.art:clip17"]?.frame)
        let restoredTop = try XCTUnwrap(controls["directory.list"]?.frame).minY
        XCTAssertEqual(restored.minY, restoredTop, accuracy: 2, "clearing the filter does the same")
        XCTAssertEqual(restored.minY, before.minY, accuracy: 2)
    }

    /// ok-player#1746
    @MainActor
    func testVideosArePickedInGridAndListAndFoldersAreNot() throws {
        _ = NSApplication.shared
        let root = try decode(#"{"id":"root","kind":"CollectionFolder","title":"Recordings","folder":true}"#)
        let rows = try (1...8).map { index -> JellyfinNode in
            if index == 3 { return try decode(#"{"id":"clip3","title":"Nested","kind":"Folder","folder":true}"#) }
            return try decode("""
            {"id":"clip\(index)","title":"Shot \(index)","kind":"Video","folder":false,
             "video":{"id":"clip\(index)","title":"Shot \(index)","kind":"Video","duration":120,
                      "position":0,"progress":0,"artwork":false}}
            """)
        }
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root], viewing: true, playlistProfile: "profile"))
            case "children": reply(JellyfinReply(entries: rows))
            default: reply(JellyfinReply(items: []))
            }
        }
        library.username = "Viewer"
        library.connect(password: "fixture")
        library.openLibrary(root)
        XCTAssertNotNil(library.playlistProfile)
        let page = try XCTUnwrap(library.directory)
        let playlists = SavedPlaylistsModel()
        playlists.isPrivate = false
        var reloads = 0
        playlists.reload = { reloads += 1 }
        var controls: [String: HistoryControl] = [:]
        let view = Browser(library: library, playlists: playlists)
            .coordinateSpace(name: "history-surface")
            .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 }
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 1280, height: 900),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        host.frame = CGRect(x: 0, y: 0, width: 1280, height: 900)
        window.contentView = host
        func render() {
            let deadline = Date().addingTimeInterval(0.3)
            repeat {
                host.layoutSubtreeIfNeeded()
                host.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < deadline
        }
        func press(_ id: String) throws {
            try XCTUnwrap(controls[id]?.activate, id)()
            render()
        }

        for list in [false, true] {
            page.listMode = list
            render()
            XCTAssertNil(controls["directory.unpicked:clip1"])
            try press("directory.pick")
            XCTAssertNotNil(controls["directory.unpicked:clip1"])
            try press("entry:clip4")
            try press("entry:clip1")
            try press("entry:clip3")
            XCTAssertTrue(library.directory === page, "a folder stays closed while videos are picked")
            XCTAssertNil(library.selection, "a picked video does not open")
            XCTAssertNotNil(controls["directory.picked:clip4"])
            XCTAssertNotNil(controls["directory.addToPlaylist"])
            XCTAssertEqual(page.pickedVideos.map(\.id), ["clip1", "clip4"], "in the order of the list")
            try press("entry:clip4")
            XCTAssertEqual(page.pickedVideos.map(\.id), ["clip1"])
            page.pick(rows[4], through: true, in: page.entries)
            XCTAssertEqual(page.pickedVideos.map(\.id), ["clip1", "clip4", "clip5"], "Shift takes the range")
            try press("directory.stopPicking")
            XCTAssertTrue(page.pickedVideos.isEmpty)
        }
        XCTAssertEqual(reloads, 2)
        try press("directory.pick")
        playlists.isPrivate = true
        render()
        XCTAssertNil(controls["directory.pick"])
        XCTAssertNil(controls["directory.addToPlaylist"])
        XCTAssertNil(controls["directory.unpicked:clip1"])
        // A control in the same place counts as unchanged and keeps its old action here.
        page.listMode = false
        render()
        try press("entry:clip1")
        XCTAssertEqual(library.selection?.id, "clip1")
    }

    private func recordings() throws -> (root: JellyfinNode, clips: [JellyfinNode]) {
        let clips = try (1...8).map { index in
            try decode("""
            {"id":"clip\(index)","title":"\(index == 2 ? "Rehearsal" : "Shot \(index)")","kind":"Video","folder":false,
             "video":{"id":"clip\(index)","title":"Clip","kind":"Video","duration":120,
                      "position":0,"progress":0,"artwork":false}}
            """)
        }
        return (try decode(#"{"id":"root","kind":"CollectionFolder","title":"Recordings","folder":true}"#), clips)
    }

    private func signedIn(_ root: JellyfinNode, _ rows: [JellyfinNode]) -> JellyfinLibrary {
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root], viewing: true, playlistProfile: "profile"))
            case "children": reply(JellyfinReply(entries: rows))
            default: reply(JellyfinReply(items: []))
            }
        }
        library.username = "Viewer"
        library.connect(password: "fixture")
        library.openLibrary(root)
        return library
    }

    /// ok-player#1746
    @MainActor
    func testTheFilterStaysInANarrowWindowWhileVideosArePicked() throws {
        _ = NSApplication.shared
        let (root, clips) = try recordings()
        let library = signedIn(root, clips)
        let page = try XCTUnwrap(library.directory)
        let playlists = SavedPlaylistsModel()
        playlists.isPrivate = false
        var controls: [String: HistoryControl] = [:]
        let host = NSHostingView(rootView: Browser(library: library, playlists: playlists)
            .coordinateSpace(name: "history-surface")
            .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 })
        host.sizingOptions = []
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 600, height: 720),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        func render() {
            let deadline = Date().addingTimeInterval(0.3)
            repeat {
                host.layoutSubtreeIfNeeded()
                host.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while Date() < deadline
        }
        for width in [440, 500, 600, 700, 900] {
            window.setContentSize(CGSize(width: width, height: 720))
            page.filter = "Shot"
            render()
            try XCTUnwrap(controls["directory.pick"]?.activate)()
            page.pick(clips[0], through: false, in: clips)
            render()
            let title = try XCTUnwrap(controls["directory.title"]?.frame)
            XCTAssertGreaterThan(title.width, 110, "\(width): the whole name of the folder")
            for text in ["Rehearsal", "", "Shot"] {
                let field = try XCTUnwrap(controls["directory.filter"]?.frame, "\(width), before “\(text)”")
                XCTAssertGreaterThanOrEqual(field.width, 80)
                XCTAssertFalse(field.intersects(title))
                XCTAssertGreaterThanOrEqual(field.minX, 0)
                XCTAssertLessThanOrEqual(field.maxX, CGFloat(width))
                page.filter = text
                render()
                XCTAssertNotNil(controls["directory.filter"], "\(width), “\(text)”")
                XCTAssertEqual(page.pickedVideos.map(\.id), ["clip1"], "another filter keeps the choice")
            }
            page.stopPicking()
        }
    }

    /// ok-player#1746
    @MainActor
    func testEscapeEndsTheChoiceBeforeItLeavesTheFolder() throws {
        _ = NSApplication.shared
        let (root, clips) = try recordings()
        let nested = try decode(#"{"id":"nested","title":"Nested","kind":"Folder","folder":true}"#)
        let app = PlayerApp()
        let library = signedIn(root, clips + [nested])
        app.jellyfinLibrary = library
        let controller = PlayerWindowController(contentRect: NSRect(x: 0, y: 0, width: 980, height: 640))
        let window = controller.window
        window.isReleasedWhenClosed = false
        defer { window.close() }
        app.window = window
        app.windowBehaviour = controller
        app.connectBrowser()
        controller.setLibraryVisible(true)
        app.browser.chrome.selected = .library
        XCTAssertEqual(app.browser.chrome.destination, .jellyfin)
        library.openFolder(nested)
        let page = try XCTUnwrap(library.directory)
        XCTAssertEqual(page.node.id, "nested")
        func escape() throws {
            window.sendEvent(try XCTUnwrap(NSEvent.keyEvent(
                with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: window.windowNumber,
                context: nil, characters: "\u{1b}", charactersIgnoringModifiers: "\u{1b}", isARepeat: false,
                keyCode: WindowKeys.escapeKeyCode)))
        }
        page.startPicking(clips[0])
        try escape()
        XCTAssertTrue(library.directory === page, "the folder stays open")
        XCTAssertFalse(page.picking)
        XCTAssertTrue(page.picked.isEmpty)
        try escape()
        XCTAssertEqual(library.directory?.node.id, "root", "the next Escape leaves, as before")
        XCTAssertFalse(window.isVisible)
    }
}
