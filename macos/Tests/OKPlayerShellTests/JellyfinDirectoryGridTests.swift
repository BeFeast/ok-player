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

    /// Lays `host` out until the page shows what `done` asks for. A busy computer may need long for
    /// that, so only a page that never shows it fails. What must not come is given a moment first.
    @MainActor
    private func render(_ host: NSView, _ what: String, file: StaticString = #filePath, line: UInt = #line,
                        seen: () -> Any? = { nil }, until done: () -> Bool) {
        let began = Date()
        var layouts = 0
        while layouts < 3 || !done() {
            guard Date().timeIntervalSince(began) < 30 else {
                let waited = "\(Int(Date().timeIntervalSince(began))) s and \(layouts) layouts"
                XCTFail("\(what): not after \(waited), but \(seen() ?? "nothing")", file: file, line: line)
                return
            }
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            layouts += 1
        }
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
            case "resume", "recent", "history", "discover", "search", "find": reply(JellyfinReply(items: []))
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


        for (width, columns) in [(1280, 4), (440, 2)] {
            window.setContentSize(CGSize(width: width, height: 720))
            render(host, "\(columns) columns", seen: { controls["directory.art:clip\(columns + 1)"]?.frame }) {
                guard let first = controls["directory.art:clip1"]?.frame,
                      let end = controls["directory.art:clip\(columns)"]?.frame,
                      let next = controls["directory.art:clip\(columns + 1)"]?.frame else { return false }
                return abs(first.minY - end.minY) <= 1 && end.maxX <= CGFloat(width) && next.minY > first.maxY
                    && abs(next.minX - first.minX) <= 1
            }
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
        render(host, "the picture") { controls["directory.image:clip1"] != nil }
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
        let atTop = {
            guard let row = controls["directory.art:clip17"]?.frame,
                  let list = controls["directory.list"]?.frame else { return false }
            return list.minY > 0 && abs(row.minY - list.minY) <= 2
        }
        let places = { (controls["directory.art:clip17"]?.frame, controls["directory.list"]?.frame) }
        try XCTUnwrap(controls["entry:clip3"]?.activate)()
        render(host, "the folder") { controls["directory.empty"] != nil && controls["directory.art:clip17"] == nil }
        XCTAssertEqual(library.directory?.node.id, "clip3")
        page.anchor = "clip17"
        library.backToParent()
        render(host, "Back shows the whole saved row, from the top of the list", seen: places, until: atTop)
        XCTAssertTrue(library.directory === page)
        let before = try XCTUnwrap(controls["directory.art:clip17"]?.frame)
        let top = try XCTUnwrap(controls["directory.list"]?.frame).minY
        XCTAssertGreaterThan(top, 0)
        XCTAssertEqual(before.minY, top, accuracy: 2, "Back shows the whole saved row, from the top of the list")
        let nested = { controls["entry:clip3"] != nil && controls["entry:clip2"] == nil
            && controls["directory.art:clip17"] == nil }
        page.filter = "Nested"
        render(host, "only the folder", until: nested)
        try XCTUnwrap(controls["entry:clip3"]?.activate)()
        render(host, "the folder again") { controls["directory.empty"] != nil && controls["entry:clip3"] == nil }
        XCTAssertEqual(library.directory?.node.id, "clip3")
        XCTAssertNotNil(controls["directory.empty"])
        library.backToParent()
        render(host, "the filtered list", until: nested)
        XCTAssertTrue(library.directory === page)
        XCTAssertEqual(page.filter, "Nested")
        XCTAssertEqual(page.anchor, "clip17")
        page.filter = "absent"
        render(host, "nothing found") { controls["directory.clearFilter"] != nil && controls["entry:clip3"] == nil }
        try XCTUnwrap(controls["directory.clearFilter"]?.activate)()
        render(host, "clearing the filter does the same", seen: places, until: atTop)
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
        func press(_ id: String, until done: () -> Bool = { true }) throws {
            try XCTUnwrap(controls[id]?.activate, id)()
            render(host, "after \(id)", seen: { controls.keys.sorted() }, until: done)
        }
        func show(list: Bool) {
            page.listMode = list
            render(host, list ? "one below another" : "side by side") {
                guard let first = controls["entry:clip1"]?.frame, let second = controls["entry:clip2"]?.frame
                else { return false }
                return list ? second.minY >= first.maxY - 1 : second.minX >= first.maxX - 1
            }
        }

        for list in [false, true] {
            show(list: list)
            XCTAssertNil(controls["directory.unpicked:clip1"])
            try press("directory.pick") { controls["directory.unpicked:clip1"] != nil }
            try press("entry:clip4") { controls["directory.picked:clip4"] != nil }
            try press("entry:clip1") { controls["directory.picked:clip1"] != nil }
            try press("entry:clip3")
            XCTAssertTrue(library.directory === page, "a folder stays closed while videos are picked")
            XCTAssertNil(library.selection, "a picked video does not open")
            XCTAssertNotNil(controls["directory.picked:clip4"])
            XCTAssertNotNil(controls["directory.addToPlaylist"])
            XCTAssertEqual(page.playlistPicks.map(\.id), ["clip1", "clip4"], "in the order of the list")
            try press("entry:clip4") { controls["directory.picked:clip4"] == nil }
            XCTAssertEqual(page.playlistPicks.map(\.id), ["clip1"])
            page.pick(rows[4], through: true, in: page.entries)
            XCTAssertEqual(page.playlistPicks.map(\.id), ["clip1", "clip4", "clip5"], "Shift takes the range")
            try press("directory.stopPicking") {
                controls["directory.picked:clip1"] == nil && controls["directory.unpicked:clip1"] == nil
                    && controls["directory.pick"] != nil
            }
            XCTAssertTrue(page.playlistPicks.isEmpty)
        }
        XCTAssertEqual(reloads, 2)
        try press("directory.pick") { controls["directory.unpicked:clip1"] != nil }
        playlists.isPrivate = true
        render(host, "nothing to pick") {
            controls["directory.pick"] == nil && controls["directory.unpicked:clip1"] == nil
        }
        XCTAssertNil(controls["directory.pick"])
        XCTAssertNil(controls["directory.addToPlaylist"])
        XCTAssertNil(controls["directory.unpicked:clip1"])
        // A control in the same place counts as unchanged and keeps its old action here.
        show(list: false)
        try press("entry:clip1") { library.selection != nil }
        XCTAssertEqual(library.selection?.id, "clip1")
    }

    @MainActor
    func testJellyfinSearchResultsUseTheSamePickAndCancelActionsAsFolders() throws {
        _ = NSApplication.shared
        let film = try XCTUnwrap(decode("""
        {"id":"hit","title":"Search Result","kind":"Movie","folder":false,
         "video":{"id":"hit","title":"Search Result","kind":"Movie","duration":120,
                  "position":0,"progress":0,"artwork":false}}
        """).video)
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(viewing: true, playlistProfile: "profile"))
            case "search": reply(JellyfinReply(items: [film]))
            default: reply(JellyfinReply(items: []))
            }
        }
        library.connect(password: "fixture")
        library.query = "Search Result"
        library.search()
        let playlists = SavedPlaylistsModel()
        playlists.isPrivate = false
        var controls: [String: HistoryControl] = [:]
        library.directoryControls = { controls = $0 }
        let host = NSHostingView(rootView: JellyfinView(library: library, close: {}, play: { _, _ in },
                                                       playlists: playlists))
        host.sizingOptions = []
        let frame = CGRect(x: 0, y: 0, width: 1000, height: 730)
        let window = NSWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        host.frame = frame
        window.contentView = host

        render(host, "search results", seen: { controls.keys.sorted() }) {
            controls["jellyfin.shelf.pick"] != nil && controls["jellyfin.shelf.video:hit"] != nil
        }
        try XCTUnwrap(controls["jellyfin.shelf.pick"]?.activate)()
        render(host, "select mode") { controls["jellyfin.shelf.stopPicking"] != nil }
        try XCTUnwrap(controls["jellyfin.shelf.video:hit"]?.activate)()
        XCTAssertEqual(playlists.jellyfinSelection.ordered(in: []).map(\.id), ["hit"])
        XCTAssertNil(library.selection)
        try XCTUnwrap(controls["jellyfin.shelf.stopPicking"]?.activate)()
        XCTAssertTrue(playlists.jellyfinSelection.picked.isEmpty)
        try XCTUnwrap(controls["jellyfin.shelf.video:hit"]?.activate)()
        XCTAssertEqual(library.selection?.id, "hit")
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
        for width in [440, 500, 600, 700, 900] {
            // Which cards the grid has made depends on where it is scrolled, and is not asked here.
            let seen = {
                "filter \(controls["directory.filter"]?.frame as Any), title \(controls["directory.title"]?.frame as Any), "
                    + "anchor \(page.filteredAnchor ?? "none"), "
                    + "\(controls.keys.filter { $0.hasPrefix("entry:") }.sorted())"
            }
            func filtered(by text: String) {
                page.filter = text
                render(host, "\(width), “\(text)”", seen: seen) {
                    controls["directory.filter"].map { $0.frame.maxX <= CGFloat(width) } ?? false
                }
            }
            window.setContentSize(CGSize(width: width, height: 720))
            filtered(by: "Shot")
            render(host, "\(width): before picking", seen: seen) { controls["directory.pick"] != nil }
            try XCTUnwrap(controls["directory.pick"]?.activate)()
            page.pick(clips[0], through: false, in: clips)
            render(host, "\(width): picking", seen: seen) { (controls["directory.title"]?.frame.width ?? 0) > 110 }
            let title = try XCTUnwrap(controls["directory.title"]?.frame)
            XCTAssertGreaterThan(title.width, 110, "\(width): the whole name of the folder")
            for text in ["Rehearsal", "", "Shot"] {
                let field = try XCTUnwrap(controls["directory.filter"]?.frame, "\(width), before “\(text)”")
                XCTAssertGreaterThanOrEqual(field.width, 80)
                XCTAssertFalse(field.intersects(title))
                XCTAssertGreaterThanOrEqual(field.minX, 0)
                XCTAssertLessThanOrEqual(field.maxX, CGFloat(width))
                filtered(by: text)
                XCTAssertNotNil(controls["directory.filter"], "\(width), “\(text)”")
                XCTAssertEqual(page.playlistPicks.map(\.id), ["clip1"], "another filter keeps the choice")
            }
            page.stopPicking()
        }
    }

    /// ok-player#1761
    @MainActor
    func testTheFilterShowsWhatIsInTheFoldersBelowAndLeavesTheNameWhole() throws {
        _ = NSApplication.shared
        let (_, clips) = try recordings()
        // Too long to fit beside a filter of the full width.
        let root = try decode(#"{"id":"root","kind":"CollectionFolder","title":"Family Recordings","folder":true}"#)
        let nested = try decode(#"{"id":"nested","title":"Nested","kind":"Folder","folder":true}"#)
        let deep = try JSONDecoder().decode(JellyfinTitle.self, from: Data(#"""
        {"id":"deep","title":"Shot below","kind":"Video","duration":60,"position":0,"progress":0,"artwork":false}
        """#.utf8))
        var asked: [String] = []
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root], viewing: true, playlistProfile: "profile"))
            case "children": reply(JellyfinReply(entries: [nested, clips[1]]))
            case "find":
                asked.append(request["query"] as? String ?? "")
                reply(JellyfinReply(items: asked.last == "Shot" ? [deep] : []))
            default: reply(JellyfinReply(items: []))
            }
        }
        library.username = "Viewer"
        library.connect(password: "fixture")
        library.openLibrary(root)
        let page = try XCTUnwrap(library.directory)
        let playlists = SavedPlaylistsModel()
        playlists.isPrivate = false
        var controls: [String: HistoryControl] = [:]
        let host = NSHostingView(rootView: Browser(library: library, playlists: playlists)
            .coordinateSpace(name: "history-surface")
            .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 })
        host.sizingOptions = []
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 900, height: 720),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        let seen = { "\(asked), \(controls.mapValues(\.frame))" }
        render(host, "a short list with a folder has a filter", seen: seen) { controls["directory.filter"] != nil }
        page.filter = "Shot"
        render(host, "the video below", seen: seen) { controls["entry:deep"] != nil }
        XCTAssertEqual(asked, ["Shot"])
        try XCTUnwrap(controls["entry:deep"]?.activate)()
        XCTAssertEqual(library.selection?.id, "deep")
        library.selection = nil
        page.filter = "absent"
        render(host, "nothing is found", seen: seen) { controls["directory.clearFilter"] != nil }
        XCTAssertEqual(asked, ["Shot", "absent"])

        // While videos are picked the name has the row to itself, so it is whole.
        page.filter = "Shot"
        for width in [440, 480, 520] {
            window.setContentSize(CGSize(width: width, height: 720))
            page.startPicking()
            render(host, "\(width): picking", seen: seen) { controls["directory.stopPicking"] != nil }
            let whole = try XCTUnwrap(controls["directory.title"]?.frame.width)
            page.stopPicking()
            render(host, "\(width): not picking", seen: seen) { controls["directory.pick"] != nil }
            let title = try XCTUnwrap(controls["directory.title"]?.frame)
            let field = try XCTUnwrap(controls["directory.filter"]?.frame)
            XCTAssertEqual(title.width, whole, accuracy: 1, "\(width): the whole name of the folder")
            XCTAssertGreaterThanOrEqual(field.width, 110, "a short text can be read")
            XCTAssertFalse(field.intersects(title))
            XCTAssertLessThanOrEqual(field.maxX, CGFloat(width))
        }
        window.setContentSize(CGSize(width: 1200, height: 720))
        render(host, "with room the filter has its width", seen: seen) {
            controls["directory.filter"].map { abs($0.frame.width - 216) <= 1 } ?? false
        }
    }

    /// ok-player#1761
    @MainActor
    func testALongNameLeavesTheFilterRoomForAShortText() throws {
        _ = NSApplication.shared
        let (_, clips) = try recordings()
        let name = "Family Recordings from the Summer Holiday 2024"
        let library = signedIn(try decode(#"{"id":"root","kind":"CollectionFolder","title":"\#(name)","folder":true}"#), clips)
        try XCTUnwrap(library.directory).filter = "Shot"
        let playlists = SavedPlaylistsModel()
        playlists.isPrivate = false
        var controls: [String: HistoryControl] = [:]
        let host = NSHostingView(rootView: Browser(library: library, playlists: playlists)
            .coordinateSpace(name: "history-surface")
            .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 })
        host.sizingOptions = []
        let window = NSWindow(contentRect: CGRect(x: 0, y: 0, width: 480, height: 720),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        for width in [480, 900] {
            window.setContentSize(CGSize(width: width, height: 720))
            render(host, "\(width): the list", seen: { controls.mapValues(\.frame) }) {
                controls["directory.pick"] != nil
                    && controls["directory.list"].map { abs($0.frame.maxX - CGFloat(width)) <= 30 } ?? false
            }
            let field = try XCTUnwrap(controls["directory.filter"]?.frame)
            XCTAssertGreaterThanOrEqual(field.width, 110, "\(width): a short text can be read")
            XCTAssertFalse(field.intersects(try XCTUnwrap(controls["directory.title"]?.frame)))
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
