import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

final class HomeLibraryRailsTests: XCTestCase {
    private final class Decoder: MusicDecoding {
        var starts = 0
        var answer: ((MusicSnapshot?) -> Void)?

        func open(_ stream: String, index: Int, count: Int, silent: Bool, volume: Double) { starts += 1 }
        func stop(_ completion: @escaping () -> Void) { completion() }
        func send(_ command: [String: Any], reply: @escaping (MusicSnapshot?) -> Void) { answer = reply }

        func advance(to seconds: Double, failed: Bool = false) throws {
            let reply = try XCTUnwrap(answer)
            answer = nil
            reply(MusicSnapshot(index: 0, next: nil, position: seconds, paused: false,
                                failed: failed, finished: false, codec: nil))
        }
    }

    private let decoder = Decoder()
    private var roots: [JellyfinNode] = []
    private var folders: [String: [JellyfinNode]] = [:]
    private var image = Data()
    private var requests: [String] = []
    private lazy var library = JellyfinLibrary { [unowned self] request, reply in
        let action = request["action"] as? String ?? ""
        requests.append(action)
        switch action {
        case "login": reply(JellyfinReply(user: "Viewer"))
        case "visibility": reply(JellyfinReply(libraries: roots))
        case "resume", "history", "search": reply(JellyfinReply(items: []))
        case "recent": reply(JellyfinReply(items: [movie("hero"), movie("film"), movie("show", kind: "Episode")]))
        case "children": reply(JellyfinReply(entries: folders[request["parent"] as? String ?? ""] ?? []))
        case "playmusic": reply(JellyfinReply(stream: "okpjellyfin://fixture/Music.flac"))
        case "artworks":
            XCTAssertEqual(request["ids"] as? [String], ["lake"])
            reply(JellyfinReply(images: ["lake": image]))
        case "logout": reply(JellyfinReply())
        default: XCTFail("Unexpected request: " + action)
        }
    }

    private func movie(_ id: String, kind: String = "Movie", artwork: Bool = false) -> JellyfinTitle {
        JellyfinTitle(id: id, title: id, kind: kind, series: nil, overview: nil, year: 2025,
                      season: nil, episode: nil, duration: 5400, position: 0, progress: 0, artwork: artwork)
    }

    private func node(_ id: String, _ kind: String, collection: String? = nil) throws -> JellyfinNode {
        var row: [String: Any] = ["id": id, "title": id, "kind": kind, "artwork": kind == "Photo",
                                  "folder": !["Audio", "Photo"].contains(kind)]
        row["collection"] = collection
        return try JSONDecoder().decode(JellyfinNode.self, from: JSONSerialization.data(withJSONObject: row))
    }

    private func connect() throws {
        roots = try [node("studio", "CollectionFolder", collection: "music"),
                     node("live", "CollectionFolder", collection: "music"),
                     node("travel", "CollectionFolder", collection: "photos")]
        folders = try ["studio": [node("a", "MusicAlbum")], "live": [node("b", "MusicAlbum")],
                       "a": [node("one", "Audio")], "b": [node("two", "Audio")],
                       "travel": [node("trip", "PhotoAlbum")],
                       "trip": [node("lake", "Photo"), node("unseen", "Photo")]]
        library.libraryVisible = { true }
        library.musicSession.decoder = decoder
        library.connect(password: "fixture")
    }

    private func start(_ index: Int) throws {
        library.openLibrary(roots[index])
        library.playMusic(try XCTUnwrap(library.musicGrid?.entries.first), from: nil)
    }

    func testRecentlyPlayedRequiresPlaybackAndRetainsTheOriginalAlbumRouteAfterSwitchingLibraries() throws {
        try connect()
        try start(0)
        XCTAssertTrue(library.musicSession.recentAlbums.isEmpty)
        try decoder.advance(to: 0, failed: true)
        XCTAssertTrue(library.musicSession.recentAlbums.isEmpty)
        try start(0)
        try decoder.advance(to: 1)
        let first = try XCTUnwrap(library.musicSession.recentAlbums.first)
        try start(1)
        try decoder.advance(to: 2)
        let playing = library.musicTrack
        XCTAssertEqual(library.musicSession.recentAlbums.map(\.node.id), ["b", "a"])
        XCTAssertTrue(library.selectHomeItem(first))
        XCTAssertTrue(library.musicGrid?.node === roots[0])
        XCTAssertTrue(library.directory?.node === first.node)
        XCTAssertTrue(library.musicTrack === playing)
        XCTAssertEqual(decoder.starts, 3)
        try start(0)
        try decoder.advance(to: 3)
        XCTAssertEqual(library.musicSession.recentAlbums.map(\.node.id), ["a", "b"])
        library.clearViewingHistory()
        library.musicSession.command(["op": "state"], library: library)
        try decoder.advance(to: 4)
        XCTAssertTrue(library.musicSession.recentAlbums.isEmpty)
        XCTAssertFalse(library.selectHomeItem(first))
        XCTAssertEqual(library.musicPosition, 4)
    }

    func testPrivatePlaybackAndOldProfileCardsStayOutOfHomeEvenWhenIdentifiersMatch() throws {
        try connect()
        try start(0)
        try decoder.advance(to: 1)
        let album = try XCTUnwrap(library.musicSession.recentAlbums.first)
        let epoch = library.consentEpoch
        library.observePlayback(SessionSnapshot(), privateSession: true)
        XCTAssertFalse(library.homeAvailable)
        try start(0)
        try decoder.advance(to: 2)
        XCTAssertTrue(library.musicSession.recentAlbums.isEmpty)
        library.signOut()
        library.observePlayback(SessionSnapshot(), privateSession: false)
        try connect()
        XCTAssertTrue(library.homeAvailable)
        XCTAssertFalse(library.selectHomeItem(album))
        XCTAssertFalse(library.selectHomeMovie(movie("film"), for: epoch))
        XCTAssertNil(library.directory)
        XCTAssertNil(library.selection)
    }

    @MainActor
    func testHomeLoadsVisibleMoviePostersBeyondContinueAndRetriesOnlyTheFailedCard() throws {
        _ = NSApplication.shared
        let root = try node("cinema", "CollectionFolder", collection: "movies")
        let continuing = (0..<6).map { movie("resume-\($0)") }
        let sample = CatalogueSamples.data
        var films = Array(sample.movies.prefix(6))
        var images: [String: Data] = [:]
        for film in films {
            let tiff = try XCTUnwrap(sample.posters[film.id]?.tiffRepresentation)
            let bitmap = try XCTUnwrap(NSBitmapImageRep(data: tiff))
            images[film.id] = try XCTUnwrap(bitmap.representation(using: .jpeg, properties: [:]))
        }
        let excluded = [movie("hero", artwork: true), movie("episode", kind: "Episode", artwork: true)]
        let ids = films.map(\.id)
        let failed = ids[2]
        var requested: [String] = []
        let catalogue = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root]))
            case "history": reply(JellyfinReply(items: []))
            case "resume": reply(JellyfinReply(items: continuing))
            case "recent": reply(JellyfinReply(items: excluded + films))
            case "artworks":
                let batch = request["ids"] as? [String] ?? []
                var result = images.filter { batch.contains($0.key) }
                if !requested.contains(failed) { result.removeValue(forKey: failed) }
                requested.append(contentsOf: batch)
                let answer = JellyfinReply(images: result)
                DispatchQueue.main.async { reply(answer) }
            case "logout": reply(JellyfinReply())
            default: XCTFail("Unexpected request")
            }
        }
        catalogue.connect(password: "fixture")
        XCTAssertTrue(requested.isEmpty)
        XCTAssertTrue(catalogue.posters.isEmpty)

        var controls: [String: HistoryControl] = [:]
        let frame = NSRect(x: 0, y: 0, width: 1178, height: 380)
        let view = HomeLibraryRails(library: catalogue, width: frame.width,
                                    openLibrary: { XCTFail("Loading a poster must not open the library") },
                                    excluding: "hero")
            .coordinateSpace(name: "history-surface")
            .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 }
        let window = NSWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.appearance = NSAppearance(named: .darkAqua)
        let surface = PaletteSurface(fill: .canvas)
        surface.frame = frame
        window.contentView = surface
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        host.frame = frame
        surface.addSubview(host)
        func settle(_ ready: () -> Bool) -> Bool {
            let deadline = Date().addingTimeInterval(2)
            repeat {
                surface.layoutSubtreeIfNeeded()
                surface.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while !ready() && Date() < deadline
            return ready()
        }
        let retryID = "home.retryPoster:" + failed
        XCTAssertTrue(settle {
            controls[retryID] != nil && ids.allSatisfy { $0 == failed || controls["home.poster:" + $0] != nil }
        })
        XCTAssertEqual(requested.sorted(), ids.sorted())
        XCTAssertNil(catalogue.posters[failed])
        let retry = try XCTUnwrap(controls[retryID]?.activate)
        let card = try XCTUnwrap(controls["home.movie:" + failed]?.frame)
        retry()
        XCTAssertTrue(settle { controls[retryID] == nil && controls["home.poster:" + failed] != nil })
        XCTAssertEqual(requested.count, 7)
        XCTAssertEqual(requested.last, failed)
        XCTAssertEqual(controls["home.movie:" + failed]?.frame, card)
        XCTAssertEqual(Set(catalogue.posters.keys), Set(ids))
        XCTAssertNil(catalogue.selection)
        XCTAssertFalse(window.isVisible)
        if let directory = ProcessInfo.processInfo.environment["OKP_HOME_POSTER_EVIDENCE"] {
            let url = URL(fileURLWithPath: directory, isDirectory: true)
            try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
            let bitmap = try XCTUnwrap(surface.bitmapImageRepForCachingDisplay(in: surface.bounds))
            surface.effectiveAppearance.performAsCurrentDrawingAppearance {
                surface.cacheDisplay(in: surface.bounds, to: bitmap)
            }
            let data = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
            try data.write(to: url.appendingPathComponent("home-movie-posters.png"), options: .atomic)
        }

        // Refresh the same IDs in place. An absent poster should neither keep
        // the old image nor issue another request. A new tag fetches once.
        films[0] = movie(ids[0])
        films[1].artworkTag = "replacement"
        catalogue.revisitHome()
        XCTAssertTrue(settle {
            controls["home.movieFallback:" + ids[0]] != nil && catalogue.posters[ids[0]] == nil &&
                requested.count == 8 && catalogue.posters[ids[1]] != nil
        })
        XCTAssertEqual(requested.last, ids[1])
        XCTAssertNil(controls["home.retryPoster:" + ids[0]])
        catalogue.signOut()
        catalogue.connect(password: "fixture")
        retry()
        XCTAssertEqual(requested.count, 8, "A retry from another account must not start a request")
    }

    @MainActor
    func testMusicKeepsPlayingCoverAndReusesRecentlyViewedAlbumsUnderPressure() throws {
        _ = NSApplication.shared
        let root = try node("music", "CollectionFolder", collection: "music")
        let albums = try (0..<200).map { number in
            try JSONDecoder().decode(JellyfinNode.self, from: Data("""
            {"id":"a\(number)","kind":"MusicAlbum","title":"Album \(number)","folder":true,"artwork":true,"artworkTag":"v1"}
            """.utf8))
        }
        let song = try node("track", "Audio")
        let bytes = try XCTUnwrap(CatalogueSamples.data.posters.values.first?.tiffRepresentation)
        var counts: [String: Int] = [:]
        let catalogue = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root]))
            case "resume", "history", "recent": reply(JellyfinReply(items: []))
            case "children": reply(JellyfinReply(entries: request["parent"] as? String == root.id ? albums : [song]))
            case "playmusic": reply(JellyfinReply(stream: "okpjellyfin://fixture/Track.flac"))
            case "artworks":
                var images: [String: Data] = [:]
                for id in request["ids"] as? [String] ?? [] {
                    counts[id, default: 0] += 1
                    images[id] = bytes
                }
                reply(JellyfinReply(images: images))
            case "logout": reply(JellyfinReply())
            default: XCTFail("Unexpected request")
            }
        }
        catalogue.musicSession.decoder = decoder
        catalogue.connect(password: "fixture")
        catalogue.openLibrary(root)
        catalogue.albumAppeared(albums[0])
        catalogue.playMusic(albums[0], from: nil)
        try decoder.advance(to: 1)
        XCTAssertTrue(catalogue.musicAlbum === albums[0])
        let playing = try XCTUnwrap(catalogue.posters["a0"])
        for album in albums[1...95] { catalogue.albumAppeared(album) }
        let revisited = try XCTUnwrap(catalogue.posters["a1"])
        catalogue.albumAppeared(albums[1])
        for album in albums[96...98] { catalogue.albumAppeared(album) }
        XCTAssertTrue(catalogue.posters["a0"] === playing)
        XCTAssertTrue(catalogue.posters["a1"] === revisited)
        XCTAssertNil(catalogue.posters["a2"])
        XCTAssertEqual(counts["a1"], 1)
        for album in albums[99...] { catalogue.albumAppeared(album) }
        XCTAssertEqual(catalogue.posters.count, 96)
        XCTAssertTrue(catalogue.posters["a0"] === playing)
        XCTAssertEqual(counts["a0"], 1)
        catalogue.musicSession.stop()
        catalogue.albumAppeared(albums[1])
        XCTAssertNil(catalogue.posters["a0"])
        XCTAssertEqual(counts["a1"], 2)
        catalogue.signOut()
        catalogue.albumAppeared(albums[0])
        XCTAssertTrue(catalogue.posters.isEmpty)
        XCTAssertEqual(counts["a0"], 1)
    }

    @MainActor
    func testMissingVisibleArtRetriesOnceButReleasedCardsDoNotReload() throws {
        let root = try node("music", "CollectionFolder", collection: "music")
        let data = try XCTUnwrap(CatalogueSamples.data.posters.values.first?.tiffRepresentation)
        var counts: [String: Int] = [:]
        let catalogue = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root]))
            case "resume", "history", "recent": reply(JellyfinReply(items: []))
            case "artworks":
                var images: [String: Data] = [:]
                for id in request["ids"] as? [String] ?? [] {
                    counts[id, default: 0] += 1
                    if id == "transient", counts[id] == 2 { images[id] = data }
                }
                reply(JellyfinReply(images: images))
            default: XCTFail("Unexpected request")
            }
        }
        catalogue.connect(password: "fixture")
        for id in ["transient", "permanent", "gone"] {
            let owner = UUID()
            catalogue.setPresentedPoster(id, owner: owner)
            catalogue.posterAppeared(movie(id, artwork: true))
            if id == "gone" { catalogue.setPresentedPoster(nil, owner: owner) }
        }
        RunLoop.main.run(until: Date().addingTimeInterval(1.2))
        XCTAssertEqual(counts, ["transient": 2, "permanent": 2, "gone": 1])
        XCTAssertNotNil(catalogue.posters["transient"])
        XCTAssertNil(catalogue.posters["permanent"])
    }

    @MainActor
    func testHiddenHomeDoesNotThrashOnEvictionAndReloadsWhenShownAgain() throws {
        _ = NSApplication.shared
        let root = try node("cinema", "CollectionFolder", collection: "movies")
        let continuing = (0..<6).map { movie("resume-\($0)") }
        let sample = CatalogueSamples.data
        let films = Array(sample.movies.prefix(6))
        var images: [String: Data] = [:]
        for film in films {
            let tiff = try XCTUnwrap(sample.posters[film.id]?.tiffRepresentation)
            let bitmap = try XCTUnwrap(NSBitmapImageRep(data: tiff))
            images[film.id] = try XCTUnwrap(bitmap.representation(using: .jpeg, properties: [:]))
        }
        let fillerData = try XCTUnwrap(images[films[0].id])
        let ids = films.map(\.id)
        var requestCounts: [String: Int] = [:]
        let catalogue = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root]))
            case "history": reply(JellyfinReply(items: []))
            case "resume": reply(JellyfinReply(items: continuing))
            case "recent": reply(JellyfinReply(items: films))
            case "artworks":
                let batch = request["ids"] as? [String] ?? []
                var result: [String: Data] = [:]
                for id in batch {
                    requestCounts[id, default: 0] += 1
                    if let data = images[id] {
                        result[id] = data
                    } else if id.hasPrefix("evict-") {
                        result[id] = fillerData
                    }
                }
                let answer = JellyfinReply(images: result)
                DispatchQueue.main.async { reply(answer) }
            case "logout": reply(JellyfinReply())
            default: XCTFail("Unexpected request")
            }
        }
        catalogue.connect(password: "fixture")

        var controls: [String: HistoryControl] = [:]
        let frame = NSRect(x: 0, y: 0, width: 1178, height: 380)
        func makeView(active: Bool) -> AnyView {
            AnyView(
                HomeLibraryRails(library: catalogue, width: frame.width,
                                 openLibrary: { XCTFail("Loading a poster must not open the library") },
                                 active: active)
                    .coordinateSpace(name: "history-surface")
                    .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 }
            )
        }
        let window = NSWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let surface = PaletteSurface(fill: .canvas)
        surface.frame = frame
        window.contentView = surface
        let host = NSHostingView(rootView: makeView(active: true))
        host.sizingOptions = []
        host.frame = frame
        surface.addSubview(host)
        func settle(_ ready: () -> Bool) -> Bool {
            let deadline = Date().addingTimeInterval(4)
            repeat {
                surface.layoutSubtreeIfNeeded()
                surface.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while !ready() && Date() < deadline
            return ready()
        }

        // Initial load while Home is visible.
        XCTAssertTrue(settle { ids.allSatisfy { controls["home.poster:" + $0] != nil } })
        XCTAssertTrue(ids.allSatisfy { requestCounts[$0] == 1 })

        // Other surfaces can fill the cache while these cards stay on screen.
        for index in 0..<110 {
            catalogue.posterAppeared(movie("evict-live-\(index)", artwork: true))
        }
        XCTAssertTrue(settle { catalogue.posters["evict-live-109"] != nil })
        XCTAssertEqual(catalogue.posters.count, 96)
        XCTAssertTrue(ids.allSatisfy { catalogue.posters[$0] != nil && requestCounts[$0] == 1 })

        // Hide Home (simulating HistoryIntegration.shelfView.isHidden = true while browsing Movies).
        host.rootView = makeView(active: false)
        surface.layoutSubtreeIfNeeded()
        surface.displayIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))

        // Evict all 6 Home movie posters past the 96-poster memory limit.
        for index in 0..<97 {
            catalogue.posterAppeared(movie("evict-\(index)", artwork: true))
        }
        XCTAssertTrue(settle { (requestCounts["evict-96"] ?? 0) == 1 && ids.allSatisfy { catalogue.posters[$0] == nil } })
        // While Home is hidden, zero background re-fetches of Home movies should occur.
        XCTAssertTrue(ids.allSatisfy { requestCounts[$0] == 1 })

        // Return to Home without unmounting HomeLibraryRails.
        host.rootView = makeView(active: true)
        XCTAssertTrue(settle { ids.allSatisfy { controls["home.poster:" + $0] != nil && controls["home.movieFallback:" + $0] == nil } })
        XCTAssertTrue(ids.allSatisfy { requestCounts[$0] == 2 })
        XCTAssertTrue(ids.allSatisfy { catalogue.posters[$0] != nil })
    }

    @MainActor
    func testMountedHomeUsesOnlySeenPhotosAndOpensDetailsWithoutStartingPlayback() throws {
        _ = NSApplication.shared
        try connect()
        try start(0)
        try decoder.advance(to: 2)
        library.musicSession.stop()
        let pixels = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 1, pixelsHigh: 1,
                                                    bitsPerSample: 8, samplesPerPixel: 3, hasAlpha: false,
                                                    isPlanar: false, colorSpaceName: .deviceRGB,
                                                    bytesPerRow: 0, bitsPerPixel: 0))
        image = try XCTUnwrap(pixels.representation(using: .png, properties: [:]))
        library.openLibrary(roots[2])
        library.openFolder(try XCTUnwrap(library.directory?.entries.first))
        let trip = try XCTUnwrap(library.directory)
        XCTAssertTrue(library.homePhotos.isEmpty)
        library.directoryArtworkAppeared(try XCTUnwrap(trip.entries.first))
        library.openLibrary(roots[1])
        library.libraryVisible = { false }
        let before = requests
        var controls: [String: HistoryControl] = [:]
        var visits = 0
        let view = HomeLibraryRails(library: library, width: 400, openLibrary: { visits += 1 }, excluding: "hero")
            .coordinateSpace(name: "history-surface")
            .onPreferenceChange(HistoryBoundsKey.self) { controls = $0 }
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 400, height: 860),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        let deadline = Date().addingTimeInterval(0.2)
        repeat {
            host.layoutSubtreeIfNeeded()
            host.displayIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        } while Date() < deadline
        XCTAssertEqual(requests, before)
        XCTAssertNil(controls["home.photo:unseen"])
        XCTAssertNil(controls["home.movie:hero"])
        XCTAssertNil(controls["home.movie:show"])
        let photo = try XCTUnwrap(controls["home.photo:lake"]?.activate)
        photo()
        XCTAssertTrue(library.directory === trip)
        XCTAssertTrue(trip.photo === trip.entries.first)
        try XCTUnwrap(controls["home.album:a"]?.activate)()
        XCTAssertEqual(library.directory?.node.id, "a")
        try XCTUnwrap(controls["home.movie:film"]?.activate)()
        XCTAssertEqual(library.selection?.id, "film")
        XCTAssertNil(library.directory)
        XCTAssertEqual(visits, 3)
        XCTAssertEqual(decoder.starts, 1)
        library.clearViewingHistory()
        photo()
        XCTAssertTrue(library.homePhotos.isEmpty)
        XCTAssertEqual(visits, 3)
    }

    func testColdHomeRequestsAVisibleMoviePosterAfterTheRecentRowChanges() throws {
        let root = try node("cinema", "CollectionFolder", collection: "movies")
        let continuing = (0..<6).map { movie("resume-\($0)", artwork: true) }
        var films = (0..<6).map { movie("film-\($0)", artwork: true) }
        var artworkRequests: [[String]] = []
        var failNextFilm = false
        let pixels = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 1, pixelsHigh: 1,
                                                    bitsPerSample: 8, samplesPerPixel: 3, hasAlpha: false,
                                                    isPlanar: false, colorSpaceName: .deviceRGB,
                                                    bytesPerRow: 0, bitsPerPixel: 0))
        let image = try XCTUnwrap(pixels.representation(using: .png, properties: [:]))
        let catalogue = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(libraries: [root]))
            case "history": reply(JellyfinReply(items: []))
            case "resume": reply(JellyfinReply(items: continuing))
            case "recent": reply(JellyfinReply(items: films))
            case "artworks":
                let batch = request["ids"] as? [String] ?? []
                artworkRequests.append(batch)
                var images: [String: Data] = [:]
                for id in batch where !(failNextFilm && id == "film-1") {
                    images[id] = image
                }
                failNextFilm = false
                reply(JellyfinReply(images: images))
            case "logout": reply(JellyfinReply())
            default: XCTFail("Unexpected request")
            }
        }
        catalogue.connect(password: "fixture")
        XCTAssertEqual(Set(artworkRequests.flatMap { $0 }), Set(continuing.map(\.id)))
        XCTAssertTrue(films.allSatisfy { catalogue.posters[$0.id] == nil })

        let live = try XCTUnwrap(catalogue.recent.first { $0.id == "film-0" })
        let stale = JellyfinTitle(id: live.id, title: live.title, kind: live.kind, series: live.series,
                                  overview: live.overview, year: live.year, season: live.season,
                                  episode: live.episode, duration: live.duration, position: live.position + 12,
                                  progress: 0.1, artwork: live.artwork)
        XCTAssertFalse(catalogue.recent.contains(stale))
        catalogue.requestHomePoster(stale, for: catalogue.consentEpoch)
        XCTAssertEqual(artworkRequests.last, ["film-0"])
        XCTAssertNotNil(catalogue.posters["film-0"])

        let loaded = artworkRequests.count
        catalogue.requestHomePoster(live, for: catalogue.consentEpoch)
        XCTAssertEqual(artworkRequests.count, loaded, "A cached poster must show without another fetch")
        XCTAssertNotNil(catalogue.posters["film-0"])

        failNextFilm = true
        let missed = try XCTUnwrap(catalogue.recent.first { $0.id == "film-1" })
        catalogue.requestHomePoster(missed, for: catalogue.consentEpoch)
        XCTAssertNil(catalogue.posters["film-1"])
        XCTAssertTrue(catalogue.failedHomePosters.contains("film-1"))
        catalogue.requestHomePoster(missed, for: catalogue.consentEpoch)
        XCTAssertEqual(artworkRequests.last, ["film-1"])
        XCTAssertNotNil(catalogue.posters["film-1"])
        XCTAssertFalse(catalogue.failedHomePosters.contains("film-1"))

        catalogue.requestHomePoster(stale, for: catalogue.consentEpoch &- 1)
        catalogue.observePlayback(SessionSnapshot(), privateSession: true)
        catalogue.requestHomePoster(try XCTUnwrap(films.first { $0.id == "film-2" }), for: catalogue.consentEpoch)
        XCTAssertFalse(artworkRequests.flatMap { $0 }.contains("film-2"))
        XCTAssertFalse(catalogue.selectHomeMovie(stale, for: catalogue.consentEpoch))
    }
}
