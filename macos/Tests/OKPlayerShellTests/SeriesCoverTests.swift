import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

/// An episode among films goes by the cover and the name of its series (#1716); inside the series it
/// keeps its own still. The cover is red here, a still is green, and the poster of a film is blue.
@MainActor
final class SeriesCoverTests: XCTestCase {
    private static let route = String(repeating: "a", count: 64)
    private var asked: [String] = []
    private var home: [JellyfinTitle] = []
    private var folder: [JellyfinNode] = []
    private var libraries: [JellyfinNode] = []
    private lazy var library = JellyfinLibrary { [unowned self] request, reply in
        switch request["action"] as? String {
        case "login": reply(JellyfinReply(user: "Viewer"))
        case "visibility": reply(JellyfinReply(libraries: libraries, viewing: true, writable: true))
        case "history": reply(JellyfinReply(items: home.filter { $0.remoteID != nil }, home: JellyfinHome(continuing: home, recent: [])))
        case "home": reply(JellyfinReply(home: JellyfinHome(continuing: home, recent: [])))
        case "children": reply(JellyfinReply(entries: folder))
        case "artworks":
            let ids = request["ids"] as? [String] ?? []
            asked += ids
            reply(JellyfinReply(images: Dictionary(uniqueKeysWithValues: ids.map { ($0, Self.picture($0)) })))
        default: reply(JellyfinReply(items: []))
        }
    }

    private static func picture(_ id: String) -> Data {
        let color: NSColor = id == "series" ? .red : id == "film" ? .blue : .green
        let size = id.hasPrefix("episode") ? (320, 180) : (200, 300)
        let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: size.0, pixelsHigh: size.1, bitsPerSample: 8,
                                      samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
                                      bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
        color.setFill()
        NSRect(x: 0, y: 0, width: size.0, height: size.1).fill()
        NSGraphicsContext.restoreGraphicsState()
        return bitmap.representation(using: .png, properties: [:])!
    }

    private func title(_ json: String) throws -> JellyfinTitle {
        try JSONDecoder().decode(JellyfinTitle.self, from: Data(json.utf8))
    }

    private func episode(_ more: String = "", cover: String? = #","seriesPoster":{"id":"series","artworkTag":"one"}"#) throws -> JellyfinTitle {
        try title(#"{"id":"episode","title":"Arrival","kind":"Episode","series":"Tides","season":2,"episode":1,"year":2022,"#
            + #""duration":5160,"position":0,"progress":0,"artwork":true,"artworkTag":"still""# + more + (cover ?? "") + "}")
    }

    private func film() throws -> JellyfinTitle {
        try title(#"{"id":"film","title":"Night Local","kind":"Movie","year":2023,"duration":5820,"position":0,"progress":0,"artwork":true,"artworkTag":"poster"}"#)
    }

    func testAmongFilmsAnEpisodeGoesByItsSeries() throws {
        let episode = try episode()
        XCTAssertEqual(episode.shelfCover.id, "series")
        XCTAssertEqual(episode.shelfCover.tag, "one")
        XCTAssertEqual(episode.shelfTitle, "Tides")
        XCTAssertEqual(episode.shelfLine, "S2 E1 · 1h 26m")
        XCTAssertEqual(episode.shelfCredit, "S2 E1   ·   Arrival   ·   1h 26m")
        XCTAssertEqual(episode.shelfHelp, "Tides · S2 E1 · Arrival")
        // Without a cover of the series its own still is better than nothing.
        let bare = try self.episode(cover: nil)
        XCTAssertEqual(bare.shelfCover.id, "episode")
        XCTAssertEqual(bare.shelfCover.tag, "still")
        XCTAssertEqual(bare.shelfTitle, "Tides")
        let nameless = try title(#"{"id":"e","title":"Arrival","kind":"Episode","duration":0,"position":0,"progress":0,"artwork":false}"#)
        XCTAssertEqual(nameless.shelfTitle, "Arrival")
        XCTAssertFalse(nameless.shelfCover.artwork)
        let film = try film()
        XCTAssertEqual(film.shelfCover.id, "film")
        XCTAssertEqual([film.shelfTitle, film.shelfLine, film.shelfHelp], ["Night Local", film.compactLine, "Night Local"])
        XCTAssertEqual(film.shelfCredit, film.creditLine)
    }

    func testTheShelvesOfTheLibraryShowTheCoverOfTheSeries() throws {
        home = [try film(), try episode()]
        library.connect(password: "fixture")
        let shown = try colors(JellyfinView(library: library, close: {}, play: { _, _ in }), width: 1100, height: 700) {
            self.asked.contains("series")
        }
        XCTAssertGreaterThan(shown.red, 1000)
        XCTAssertEqual(shown.green, 0)
        XCTAssertFalse(asked.contains("episode"), "the still is not even asked for")
        // The first card of Home is the large one.
        asked = []
        home = [try episode()]
        library.revisitHome()
        library.refreshViewingHistory()
        XCTAssertEqual(library.items.first?.id, "episode")
        let first = try colors(JellyfinView(library: library, close: {}, play: { _, _ in }), width: 1100, height: 700) { true }
        XCTAssertGreaterThan(first.red, 1000)
        XCTAssertEqual(first.green, 0)
    }

    func testTheOwnPageOfAnEpisodeKeepsItsStill() throws {
        let episode = try episode()
        home = [episode]
        library.connect(password: "fixture")
        library.selection = episode
        let shown = try colors(JellyfinView(library: library, close: {}, play: { _, _ in }), width: 1100, height: 700) {
            self.asked.contains("episode")
        }
        XCTAssertGreaterThan(shown.green, 1000)
        XCTAssertEqual(shown.red, 0)
    }

    func testInsideItsSeriesAnEpisodeKeepsItsStill() throws {
        func node(_ json: String) throws -> JellyfinNode { try JSONDecoder().decode(JellyfinNode.self, from: Data(json.utf8)) }
        libraries = [try node(#"{"id":"shows","title":"Shows","kind":"CollectionFolder","collection":"tvshows","folder":true}"#)]
        let inner = #"{"id":"episode","title":"Arrival","kind":"Episode","series":"Tides","season":2,"episode":1,"duration":5160,"position":0,"progress":0,"artwork":true,"artworkTag":"still","seriesPoster":{"id":"series","artworkTag":"one"}}"#
        folder = [try node(#"{"id":"episode","title":"Arrival","kind":"Episode","folder":false,"artwork":true,"video":"# + inner + "}")]
        library.connect(password: "fixture")
        library.openFolder(libraries[0])
        let entry = try XCTUnwrap(library.directory?.entries.first)
        XCTAssertNotNil(entry.video?.seriesPoster)
        library.directoryArtworkAppeared(entry)
        XCTAssertEqual(asked, ["episode"])
        XCTAssertNotNil(library.posters["episode"])
    }

    func testACardOfHomeShowsTheWholeCoverOfTheSeries() throws {
        home = [try episode(#","remoteID":"\#(Self.route)","lastPlayed":1790000000"#)]
        library.connect(password: "fixture")
        XCTAssertNotNil(library.remoteViewing(Self.route)?.seriesPoster)
        let entry = HistoryEntry(source: MediaSource(kind: .url, location: "jellyfin:" + Self.route), title: "Tides · S2 E1 · Arrival",
                                 location: "", position: 0, duration: 5160, progress: 0, state: .finished, stateLabel: "", whenLabel: "",
                                 updatedAtUnix: 1_790_000_000, remoteId: Self.route)
        let posters = HistoryPosters(canDecode: false)
        posters.library = library
        for spotlight in [false, true] {
            let card = HistoryPoster(entry: entry, posters: posters, privateSession: false, width: 320, height: 180, spotlight: spotlight)
            let shown = try colors(card, width: 320, height: 180) { self.library.posters["series"] != nil }
            XCTAssertEqual(shown.green, 0)
            XCTAssertGreaterThan(shown.red, 1000)
            // 180 points high, the whole cover is 120 wide: 320 would be a strip of it.
            if !spotlight { XCTAssertEqual(Double(shown.red), 120 * 180, accuracy: 120 * 180 * 0.1) }
        }
        XCTAssertFalse(asked.contains("episode"))
        let hidden = HistoryPoster(entry: entry, posters: posters, privateSession: true, width: 320, height: 180)
        XCTAssertEqual(try colors(hidden, width: 320, height: 180) { true }.red, 0)
    }

    /// The points of `view` that are plainly red or green once `ready` and settled.
    private func colors<Content: View>(_ view: Content, width: CGFloat, height: CGFloat,
                                       _ ready: () -> Bool) throws -> (red: Int, green: Int) {
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: width, height: height), styleMask: .borderless,
                              backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.appearance = NSAppearance(named: .darkAqua)
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        window.contentView = host
        let deadline = Date().addingTimeInterval(3)
        var settled = 0
        while settled < 15, Date() < deadline {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.02))
            if ready() { settled += 1 }
        }
        XCTAssertFalse(window.isVisible)
        let bitmap = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(width), pixelsHigh: Int(height), bitsPerSample: 8,
                                                    samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
                                                    bytesPerRow: 0, bitsPerPixel: 0))
        bitmap.size = host.bounds.size
        host.effectiveAppearance.performAsCurrentDrawingAppearance { host.cacheDisplay(in: host.bounds, to: bitmap) }
        var red = 0, green = 0
        let bytes = try XCTUnwrap(bitmap.bitmapData)
        for y in 0..<bitmap.pixelsHigh {
            for x in 0..<bitmap.pixelsWide {
                let p = bytes + y * bitmap.bytesPerRow + x * 4
                if p[0] > 200, p[1] < 80, p[2] < 80 { red += 1 }
                if p[1] > 200, p[0] < 140, p[2] < 100 { green += 1 }
            }
        }
        return (red, green)
    }
}
