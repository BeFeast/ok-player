import AppKit
import XCTest
@testable import OKPlayerShell

final class JellyfinLibraryTests: XCTestCase {
    func testAddressHintSurvivesRelaunchAndCancelledPairingUntilSignOut() throws {
        let cache = JellyfinHintCache(directory: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
        defer { try? FileManager.default.removeItem(at: cache.directory) }
        let reply = try JSONDecoder().decode(JellyfinReply.self, from: Data(#"{"user":"Reader","hint":"YWJjZA=="}"#.utf8))
        var requests: [[String: Any]] = []
        func launch() -> JellyfinLibrary {
            let app = JellyfinLibrary { request, complete in
                requests.append(request)
                if request["action"] as? String == "login" { complete(reply) }
                if request["action"] as? String == "visibility" { complete(JellyfinReply()) }
            }
            app.hintCache = { cache }
            app.server = "https://video.example.org"
            app.username = "Reader"
            return app
        }
        launch().connect(password: "fictional")
        XCTAssertNil(requests[0]["hint"])
        XCTAssertEqual(try String(contentsOf: cache.file, encoding: .utf8), "YWJjZA==")
        let library = launch()
        library.connect()
        XCTAssertEqual(requests.last?["hint"] as? String, "YWJjZA==")
        library.dismiss()
        library.connect(password: "fictional")
        let login = requests.last(where: { $0["action"] as? String == "login" })
        XCTAssertEqual(login?["hint"] as? String, "YWJjZA==")
        library.dismiss()
        XCTAssertEqual(cache.load(), "YWJjZA==")
        library.signOut()
        XCTAssertFalse(FileManager.default.fileExists(atPath: cache.file.path))
        for request in requests where request["action"] as? String != "login" && request["action"] as? String != "connect" {
            XCTAssertNil(request["hint"])
        }
    }

    func testPrivateOrCorruptCacheCannotSupplyAHintAndPrivateLoginCannotOverwriteIt() throws {
        let cache = JellyfinHintCache(directory: FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString))
        defer { try? FileManager.default.removeItem(at: cache.directory) }
        cache.save("YWJjZA==")
        var enabled = false
        var deliver: ((JellyfinReply) -> Void)?
        let library = JellyfinLibrary { request, reply in
            XCTAssertNil(request["hint"])
            if request["action"] as? String == "login" { deliver = reply }
            if request["action"] as? String == "visibility" { reply(JellyfinReply()) }
        }
        library.hintCache = { enabled ? cache : nil }
        library.connect(password: "fictional")
        enabled = true
        deliver?(JellyfinReply(user: "Reader", hint: "bmV3"))
        enabled = false
        library.signOut()
        XCTAssertEqual(cache.load(), "YWJjZA==")
        enabled = true
        for invalid in ["", "not a hint!", String(repeating: "A", count: 260)] {
            try Data(invalid.utf8).write(to: cache.file)
            library.connect(password: "fictional")
            deliver?(JellyfinReply(user: "Reader", hint: "bmV3"))
            XCTAssertEqual(library.user, "Reader")
            XCTAssertEqual(cache.load(), "bmV3")
            library.signOut()
        }
    }

    func testLocalRouteIsOnlyGivenToTheCoreAtLoginAndRequiresVerificationForTheBadge() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let path = dir.appendingPathComponent("jellyfin-lan.json")
        let route = ["server": "https://media.example.org", "ip": "192.0.2.4", "id": UUID().uuidString]
        try JSONEncoder().encode(route).write(to: path)
        var requests: [[String: Any]] = []
        let library = JellyfinLibrary { request, reply in
            requests.append(request)
            if request["action"] as? String == "login" { reply(JellyfinReply(user: "Viewer", verifiedLAN: true)) }
            if request["action"] as? String == "visibility" { reply(JellyfinReply()) }
        }
        library.useConfiguredServerIfEmpty()
        XCTAssertEqual(library.server, "")
        XCTAssertFalse(library.isConfiguredServer)
        library.lanRoute = { JellyfinLANRoute.load(from: dir) }
        library.useConfiguredServerIfEmpty()
        XCTAssertEqual(library.server, route["server"])
        XCTAssertTrue(library.isConfiguredServer)
        XCTAssertTrue(requests.isEmpty)
        library.connect()
        XCTAssertEqual(requests.first?["route"] as? [String: String], route)
        XCTAssertFalse(library.verifiedLAN)
        library.connect(password: "fictional")
        XCTAssertEqual(requests[1]["route"] as? [String: String], route)
        XCTAssertTrue(library.verifiedLAN)
        library.signOut()
        XCTAssertFalse(library.verifiedLAN)
        XCTAssertTrue(requests.dropFirst(2).allSatisfy { $0["route"] == nil })
        library.server = "other.example.org"
        library.useConfiguredServerIfEmpty()
        XCTAssertEqual(library.server, "other.example.org")
        XCTAssertFalse(library.isConfiguredServer)
        try Data("{}".utf8).write(to: path)
        XCTAssertNil(JellyfinLANRoute.load(from: dir))
    }

    func testPlainHTTPConsentIsOnlySentWithQuickConnect() {
        var requests: [[String: Any]] = []
        let library = JellyfinLibrary { request, _ in requests.append(request) }
        library.connect()
        library.connect(allowLANHTTP: true)
        library.connect(password: "fictional", allowLANHTTP: true)
        XCTAssertNil(requests[0]["allow_lan_http"])
        XCTAssertEqual(requests[1]["allow_lan_http"] as? Bool, true)
        XCTAssertNil(requests[2]["allow_lan_http"])
    }

    func testCredentialsDoNotFollowLoginAndOldShelfCannotReplaceSearch() throws {
        var requests: [[String: Any]] = []
        var replies: [(JellyfinReply) -> Void] = []
        let library = JellyfinLibrary { request, reply in
            requests.append(request)
            replies.append(reply)
        }
        library.server = "  https://video.example.org  "
        library.username = "Reader"
        library.connect(password: "fictional")
        XCTAssertEqual(requests[0]["server"] as? String, "https://video.example.org")
        replies[0](JellyfinReply(user: "Reader"))
        XCTAssertEqual(requests[1]["action"] as? String, "visibility")
        XCTAssertEqual(requests[1]["show_adult"] as? Bool, false)
        XCTAssertEqual(requests[1]["private_libraries"] as? [String], [])
        replies[1](JellyfinReply())
        XCTAssertEqual(requests[2]["action"] as? String, "resume")
        library.query = "  ים  "
        library.search()
        XCTAssertEqual(requests[3]["query"] as? String, "ים")
        XCTAssertTrue(requests.dropFirst().allSatisfy { $0["password"] == nil && $0["server"] == nil })
        let response = try JSONDecoder().decode(JellyfinReply.self, from: Data(#"""
        {"items":[{"id":"one","title":"Evening","kind":"Episode","series":"Tide","season":1,"episode":2,
                   "duration":180.0,"position":92.5,"progress":0.51,"artwork":true}]}
        """#.utf8))
        replies[3](response)
        replies[2](JellyfinReply(items: []))
        XCTAssertEqual(library.items.first?.caption, "Tide · S1 E2")
        XCTAssertEqual(library.items.first?.localStart, 92.5)
        XCTAssertEqual(requests[4]["ids"] as? [String], ["one"])
        library.selection = library.items.first
        library.signOut()
        replies[4](JellyfinReply(error: "Expired", expired: true))
        XCTAssertEqual(requests.last?["action"] as? String, "logout")
        XCTAssertNil(library.user)
        XCTAssertNil(library.selection)
        XCTAssertNil(library.problem)
        XCTAssertTrue(library.items.isEmpty)
    }

    func testCancelledPairingIgnoresLateResponse() {
        var replies: [(JellyfinReply) -> Void] = []
        let library = JellyfinLibrary { _, reply in replies.append(reply) }
        library.connect()
        library.dismiss()
        replies[0](JellyfinReply(code: "654321"))
        XCTAssertNil(library.code)
        XCTAssertFalse(library.busy)
    }

    func testVisibilityMustSucceedBeforeBrowsingAndCannotCrossAccounts() throws {
        var changes: [Bool] = []
        var pending: ((JellyfinReply) -> Void)?
        var shelves = 0
        var name = "Reader"
        let roots = [UUID().uuidString]
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: name))
            case "visibility":
                XCTAssertEqual(request["private_libraries"] as? [String], roots)
                changes.append(request["show_adult"] as? Bool ?? true)
                pending = reply
            case "resume", "recent":
                shelves += 1
                reply(JellyfinReply(items: []))
            case "logout": break
            default: XCTFail("Unexpected request")
            }
        }
        library.privateLibraries = { roots }
        library.connect(password: "fictional")
        library.show(.movies)
        library.search()
        XCTAssertEqual(shelves, 0)
        XCTAssertNil(library.user)
        XCTAssertTrue(library.applyingVisibility)
        pending?(JellyfinReply())
        XCTAssertEqual(shelves, 2)
        library.setShowAdult(true)
        pending?(JellyfinReply())
        XCTAssertTrue(library.showAdult)
        name = "Second"
        library.connect(password: "fictional")
        XCTAssertFalse(library.showAdult)
        pending?(JellyfinReply())
        XCTAssertEqual(library.user, name)
        library.setShowAdult(true)
        let late = try XCTUnwrap(pending)
        library.signOut()
        late(JellyfinReply())
        XCTAssertFalse(library.showAdult)
        XCTAssertNil(library.user)
        XCTAssertEqual(changes, [false, true, false, true])
        XCTAssertEqual(shelves, 6)
    }

    func testTurningOffClearsTheCatalogueBeforeRequestAndIgnoresPendingPlaybackAndArtwork() throws {
        let movie = JellyfinTitle(id: "hidden", title: "Hidden movie", kind: "Movie", series: nil,
                                  overview: nil, year: nil, season: nil, episode: nil,
                                  duration: 500, position: 50, progress: 0.1, artwork: true, backdrop: true)
        var replies: [String: (JellyfinReply) -> Void] = [:]
        var enabled = false
        var stops = 0
        let library = JellyfinLibrary { request, reply in
            let action = request["action"] as? String ?? ""
            switch action {
            case "login": reply(JellyfinReply(user: "Reader"))
            case "visibility":
                let wasEnabled = enabled
                enabled = request["show_adult"] as? Bool == true
                if wasEnabled { replies[action] = reply } else { reply(JellyfinReply()) }
            case "resume": reply(JellyfinReply(items: enabled ? [movie] : []))
            case "recent": reply(JellyfinReply(items: []))
            case "artworks", "backdrop", "play", "movies": replies[action] = reply
            case "search": reply(JellyfinReply(items: [movie]))
            default: XCTFail("Unexpected request")
            }
        }
        library.stopDirectPlay = { stops += 1 }
        library.connect(password: "fictional")
        library.setShowAdult(true)
        XCTAssertEqual(library.continuing, [movie])
        let pixels = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 1, pixelsHigh: 1,
                                                    bitsPerSample: 8, samplesPerPixel: 3, hasAlpha: false,
                                                    isPlanar: false, colorSpaceName: .deviceRGB,
                                                    bytesPerRow: 0, bitsPerPixel: 0))
        let bytes = try XCTUnwrap(pixels.representation(using: .png, properties: [:]))
        try XCTUnwrap(replies["backdrop"])(JellyfinReply(images: [movie.id: bytes]))
        XCTAssertNotNil(library.backdrops[movie.id])
        library.show(.movies)
        library.query = "Hidden"
        library.search()
        library.selection = movie
        library.keep = movie.id
        library.genre = "Private"
        library.play(movie) { _, _ in XCTFail("Late play reached the player") }
        XCTAssertEqual(library.selection, movie)
        library.setShowAdult(false)
        XCTAssertEqual(stops, 1)
        XCTAssertTrue(library.applyingVisibility)
        XCTAssertNil(library.selection)
        XCTAssertNil(library.keep)
        XCTAssertTrue(library.genre.isEmpty && library.query.isEmpty && library.searchTerm.isEmpty)
        XCTAssertTrue(library.items.isEmpty && library.continuing.isEmpty)
        XCTAssertTrue(library.backdrops.isEmpty)
        let stalePage = try XCTUnwrap(replies["movies"])
        try XCTUnwrap(replies["visibility"])(JellyfinReply())
        try XCTUnwrap(replies["play"])(JellyfinReply(stream: "okpjellyfin://nonce/Jellyfin.mkv"))
        try XCTUnwrap(replies["artworks"])(JellyfinReply(images: [movie.id: bytes]))
        let page = JellyfinPage(offset: 0, first: 1, last: 1, total: 1, previous: nil, next: nil)
        stalePage(JellyfinReply(items: [movie], page: page))
        library.selection = movie
        XCTAssertNil(library.selection)
        XCTAssertNil(library.page)
        XCTAssertTrue(library.posters.isEmpty && library.backdrops.isEmpty && library.items.isEmpty)
        XCTAssertEqual(library.shelf, .movies)
        XCTAssertFalse(library.showAdult)
    }

    func testRefreshAppliesTheCurrentPolicyBeforeRepeatingTheQueryWithoutStoppingPlayback() {
        var actions: [String] = []
        var stops = 0
        let library = JellyfinLibrary { request, reply in
            let action = request["action"] as? String ?? ""
            actions.append(action)
            switch action {
            case "login": reply(JellyfinReply(user: "Reader"))
            case "visibility": reply(JellyfinReply())
            case "search":
                XCTAssertEqual(request["query"] as? String, "Sea")
                reply(JellyfinReply(items: []))
            default: reply(JellyfinReply(items: []))
            }
        }
        library.stopDirectPlay = { stops += 1 }
        library.connect(password: "fictional")
        library.setShowAdult(true)
        library.query = "Sea"
        library.search()
        actions = []
        library.refresh()
        XCTAssertEqual(actions, ["visibility", "search"])
        XCTAssertTrue(library.showAdult)
        XCTAssertEqual(stops, 0)
    }

    func testRefreshRevokesAnExistingStreamOnlyWhenAddingHiddenRoots() {
        var roots = [UUID().uuidString]
        var stops = 0
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Reader"))
            case "visibility": reply(JellyfinReply())
            default: reply(JellyfinReply(items: []))
            }
        }
        library.privateLibraries = { roots }
        library.stopDirectPlay = { stops += 1 }
        library.connect(password: "fixture")
        library.refresh()
        XCTAssertEqual(stops, 0)
        roots.append(UUID().uuidString)
        library.refresh()
        XCTAssertEqual(stops, 1)
        roots.reverse()
        library.refresh()
        roots.removeLast()
        library.refresh()
        XCTAssertEqual(stops, 1)
    }

    func testMissingPrivateLibraryFileUsesDefaultsButInvalidOrRejectedListsSignOut() throws {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }
        let file = directory.appendingPathComponent("jellyfin-private-libraries.json")
        XCTAssertEqual(try JellyfinPrivateLibraries.load(from: directory), [])
        var actions: [String] = []
        let library = JellyfinLibrary { request, reply in
            let action = request["action"] as? String ?? ""
            actions.append(action)
            switch action {
            case "login": reply(JellyfinReply(user: "Reader"))
            case "visibility": reply(JellyfinReply(error: "Could not apply filter."))
            case "logout": break
            default: XCTFail("A shelf loaded without a content filter")
            }
        }
        library.privateLibraries = { try JellyfinPrivateLibraries.load(from: directory) }
        for text in ["[", "{}", "[123]"] {
            actions = []
            try Data(text.utf8).write(to: file)
            library.connect(password: "fictional")
            XCTAssertEqual(actions, ["login", "logout"])
            XCTAssertNotNil(library.problem)
            XCTAssertNil(library.user)
        }
        actions = []
        let ids = [UUID().uuidString, UUID().uuidString.replacingOccurrences(of: "-", with: "")]
        try JSONEncoder().encode(ids).write(to: file)
        XCTAssertEqual(try JellyfinPrivateLibraries.load(from: directory), ids)
        library.connect(password: "fictional")
        XCTAssertEqual(actions, ["login", "visibility", "logout"])
        XCTAssertEqual(library.problem, "Could not apply filter.")
        XCTAssertNil(library.user)
        XCTAssertFalse(library.showAdult)
        try FileManager.default.removeItem(at: file)
        try FileManager.default.createDirectory(at: file, withIntermediateDirectories: false)
        XCTAssertThrowsError(try JellyfinPrivateLibraries.load(from: directory))
    }

    func testExpiredSessionClearsSearchAndSelection() {
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Reader"))
            case "visibility": reply(JellyfinReply())
            case "resume", "recent": reply(JellyfinReply(items: []))
            default: reply(JellyfinReply(error: "Please sign in again.", expired: true))
            }
        }
        library.connect(password: "fictional")
        XCTAssertEqual(library.user, "Reader")
        library.query = "sea"
        library.search()
        XCTAssertNil(library.user)
        XCTAssertTrue(library.query.isEmpty)
        XCTAssertEqual(library.problem, "Please sign in again.")
    }

    func testIntegrationSwitchTracksSignInMenuAndSignOutWithoutRebuildingSettings() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "settings/reply-settings.json")
        guard case .settings(let state) = reply.result else { return XCTFail("Missing settings") }
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Reader"))
            case "visibility", "logout": reply(JellyfinReply())
            default: reply(JellyfinReply(items: []))
            }
        }
        let window = SettingsWindow(state: state)
        defer { window.close() }
        window.jellyfinLibrary = library
        window.navigate(to: .integration)
        let control = try XCTUnwrap(window.jellyfinPane?.showAdultSwitch)
        let menu = try XCTUnwrap(window.sectionsButton.menu)
        let item = try XCTUnwrap(menu.item(withTitle: "Jellyfin"))
        menu.performActionForItem(at: menu.index(of: item))
        window.contentView?.layoutSubtreeIfNeeded()
        XCTAssertFalse(control.bounds.isEmpty)
        XCTAssertTrue(control.visibleRect.insetBy(dx: -1, dy: -1).contains(control.bounds))
        XCTAssertFalse(control.isEnabled)
        XCTAssertEqual(control.state, .off)
        library.connect(password: "fictional")
        XCTAssertTrue(control.isEnabled)
        control.state = .on
        XCTAssertTrue(NSApp.sendAction(try XCTUnwrap(control.action), to: control.target, from: control))
        XCTAssertTrue(library.showAdult)
        library.setShowAdult(false)
        XCTAssertEqual(control.state, .off)
        library.setShowAdult(true)
        XCTAssertEqual(control.state, .on)
        library.signOut()
        XCTAssertTrue(control === window.jellyfinPane?.showAdultSwitch)
        XCTAssertFalse(control.isEnabled)
        XCTAssertEqual(control.state, .off)
    }
}

extension JellyfinLibraryTests {
    private func playingLibrary(_ respond: @escaping ([String: Any], @escaping (JellyfinReply) -> Void) -> Void)
        -> (JellyfinLibrary, JellyfinTitle) {
        let movie = JellyfinTitle(id: "sea", title: "By the Sea", kind: "Movie",
                                  series: nil, overview: nil, year: nil, season: nil, episode: nil,
                                  duration: 180.0, position: 92.5, progress: 0.51, artwork: false)
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Reader"))
            case "visibility": reply(JellyfinReply())
            case "resume": reply(JellyfinReply(items: [movie]))
            case "play": respond(request, reply)
            default: break
            }
        }
        library.connect(password: "fictional")
        library.selection = movie
        return (library, movie)
    }

    func testDirectPlayUsesAnOpaqueSourceAndSupportsStartingOver() throws {
        let uri = "okpjellyfin://nonce/Jellyfin.mkv"
        let (library, movie) = playingLibrary { request, reply in
            XCTAssertEqual(request as? [String: String], ["action": "play", "id": "sea"])
            reply(JellyfinReply(stream: uri, canResume: true))
        }
        var opens: [(MediaSource, Double)] = []
        library.play(movie) { opens.append(($0, $1)) }
        library.play(movie, fromStart: true) { opens.append(($0, $1)) }
        XCTAssertEqual(opens.map(\.1), [92.5, 0])
        XCTAssertTrue(opens.allSatisfy { $0.0 == MediaSource(kind: .url, location: uri) })
        XCTAssertEqual(OpenNotice.displayName(for: try XCTUnwrap(opens.first?.0)), "Jellyfin")
    }

    func testDifferentCutsRequireSelectionAndDoNotShareProgress() throws {
        let (library, movie) = playingLibrary { request, reply in
            if let version = request["version"] as? String {
                XCTAssertEqual(version, "B")
                reply(JellyfinReply(stream: "okpjellyfin://nonce/Jellyfin.mkv", canResume: false))
            } else {
                reply(JellyfinReply(versions: [JellyfinVersion(id: "A", label: "MP4"),
                                               JellyfinVersion(id: "B", label: "MKV")]))
            }
        }
        library.play(movie) { _, _ in XCTFail("An edition needs to be selected") }
        XCTAssertEqual(library.versions.map(\.id), ["A", "B"])
        var start: Double?
        library.play(movie, version: try XCTUnwrap(library.versions.last)) { _, position in start = position }
        XCTAssertEqual(start, 0)
        library.selection = nil
        XCTAssertTrue(library.versions.isEmpty)
    }

    func testReturnToPlayerKeepsTheCardAndCancelsPendingPlay() {
        var deliver: ((JellyfinReply) -> Void)?
        let (library, movie) = playingLibrary { _, reply in deliver = reply }
        library.play(movie) { _, _ in XCTFail("Returning from the catalogue canceled this request") }
        XCTAssertTrue(library.busy)
        library.dismiss(keepingSelection: true)
        deliver?(JellyfinReply(stream: "okpjellyfin://nonce/Jellyfin.mkv", canResume: true))
        XCTAssertFalse(library.busy)
        XCTAssertEqual(library.selection, movie)
        XCTAssertEqual(library.user, "Reader")
        library.signOut()
        XCTAssertNil(library.selection)
    }

    func testLeavingDetailsSigningOutOrDismissingCannotLaunchLatePlayback() {
        for leave in 0...2 {
            var deliver: ((JellyfinReply) -> Void)?
            let (library, movie) = playingLibrary { _, reply in deliver = reply }
            library.play(movie) { _, _ in XCTFail("A dismissed request started playback") }
            XCTAssertTrue(library.busy)
            switch leave {
            case 0: library.selection = nil
            case 1: library.signOut()
            default: library.dismiss()
            }
            deliver?(JellyfinReply(stream: "okpjellyfin://nonce/Jellyfin.mkv", canResume: true))
            XCTAssertFalse(library.busy)
            XCTAssertNil(library.selection)
        }
    }

    func testThePlayerNeverOpensAPlaybackURLFromTheServer() {
        let (library, movie) = playingLibrary { _, reply in
            reply(JellyfinReply(stream: "https://different.example.org/stream?api_key=fictional"))
        }
        library.play(movie) { _, _ in XCTFail("An external URL reached the player") }
        XCTAssertNotNil(library.problem)
        XCTAssertFalse(library.problem?.contains("fictional") ?? true)
    }
}

extension JellyfinLibraryTests {
    func testNewestFirstAndLocalFilterActionsKeepTheChosenOrderUntilSignOut() throws {
        var projections: [[String: Any]] = []
        let counts = try JSONDecoder().decode(JellyfinReply.self, from: Data(
            #"{"items":[],"genres":["Drama"],"years":[2026,2025],"scopeCounts":{"all":3,"unseen":2},"genreCounts":{"Drama":1}}"#.utf8))
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "movies":
                let page = JellyfinPage(offset: 0, first: 0, last: 0, total: 0, previous: nil, next: nil)
                reply(JellyfinReply(items: [], page: page))
            case "discover":
                projections.append(request)
                reply(counts)
            case "logout": break
            default: XCTFail("Unexpected request")
            }
        }
        library.show(.movies)
        XCTAssertEqual(projections.first?["sort"] as? String, "year")
        XCTAssertEqual(library.scopeCounts["unseen"], 2)
        XCTAssertEqual(library.genreCounts["Drama"], 1)
        library.selectOrder(.title)
        library.selectScope(.unseen)
        library.selectGenre("Drama")
        XCTAssertEqual(projections.count, 4)
        XCTAssertEqual(library.years, [2026, 2025])
        XCTAssertNil(projections.last?["year"])
        library.selectYear(2025)
        XCTAssertEqual(projections.last?["year"] as? Int, 2025)
        XCTAssertEqual(projections.last?["filter"] as? String, "unseen")
        XCTAssertEqual(projections.last?["genre"] as? String, "Drama")
        library.selectScope(.unseen)
        XCTAssertEqual(projections.last?["filter"] as? String, "all")
        XCTAssertEqual(projections.last?["genre"] as? String, "Drama")
        XCTAssertEqual(projections.last?["year"] as? Int, 2025)
        library.show(.tonight)
        XCTAssertNil(projections.last?["year"])
        library.show(.movies)
        XCTAssertEqual(projections.last?["year"] as? Int, 2025)
        library.resetFilters()
        XCTAssertNil(projections.last?["year"])
        XCTAssertEqual(projections.last?["sort"] as? String, "title")
        XCTAssertEqual(projections.last?["genre"] as? String, "")
        library.selectYear(2026)
        library.signOut()
        XCTAssertTrue(library.years.isEmpty)
        XCTAssertNil(library.year)
        XCTAssertEqual(library.order, .year)
        XCTAssertTrue(library.genreCounts.isEmpty && library.scopeCounts.isEmpty)
    }

    func testMoviesChainOffsetsAndRetainLatePagesWithoutOverwritingSearch() {
        var requests: [[String: Any]] = []
        var replies: [(JellyfinReply) -> Void] = []
        let library = JellyfinLibrary { request, reply in
            requests.append(request)
            replies.append(reply)
        }
        let p1 = JellyfinPage(offset: 0, first: 1, last: 36, total: 38, previous: nil, next: 36)
        let p2 = JellyfinPage(offset: 36, first: 37, last: 38, total: 38, previous: 0, next: nil)
        library.show(.movies)
        XCTAssertEqual(requests[0]["action"] as? String, "movies")
        XCTAssertEqual(requests[0]["browse"] as? Bool, true)
        XCTAssertEqual(requests[0]["offset"] as? Int, 0)
        replies[0](JellyfinReply(items: [], page: p1))
        XCTAssertEqual(requests[1]["offset"] as? Int, 36)
        library.query = "Sea"
        library.search()
        replies[2](JellyfinReply(items: []))
        replies[1](JellyfinReply(items: [], page: p2))
        XCTAssertEqual(library.searchTerm, "Sea")
        XCTAssertEqual(requests.count, 3)
        library.show(.movies)
        XCTAssertEqual(requests[3]["action"] as? String, "discover")
        replies[3](JellyfinReply(items: [], genres: ["Drama"]))
        library.show(.tonight)
        XCTAssertEqual(requests[4]["minutes"] as? Int, 90)
        XCTAssertEqual(requests[4]["sort"] as? String, "shuffle")
        library.scope = .started
        library.minutes = 45
        library.genre = "Drama"
        library.project()
        XCTAssertEqual(requests[5]["filter"] as? String, "started")
        XCTAssertEqual(requests[5]["genre"] as? String, "Drama")
        XCTAssertEqual(requests[5]["minutes"] as? Int, 45)
        replies[5](JellyfinReply(items: [], genres: ["Drama"]))
        replies[4](JellyfinReply(items: [], genres: ["Wrong"]))
        XCTAssertEqual(library.genres, ["Drama"])
        library.signOut()
        XCTAssertNil(library.page)
        XCTAssertTrue(library.genres.isEmpty)
    }

    func testHomeLoadsRecentEvenAfterEmptyResumeAndAvoidsDuplicateTitles() {
        let movie = JellyfinTitle(id: "sea", title: "By the Sea", kind: "Movie",
                                  series: nil, overview: nil, year: nil, season: nil, episode: nil,
                                  duration: 3600, position: 900, progress: 0.25, artwork: false)
        for started in [false, true] {
            let library = JellyfinLibrary { request, reply in
                switch request["action"] as? String {
                case "login": reply(JellyfinReply(user: "Reader"))
                case "visibility": reply(JellyfinReply())
                case "resume": reply(JellyfinReply(items: started ? [movie] : []))
                case "recent": reply(JellyfinReply(items: [movie]))
                default: XCTFail("Unexpected request")
                }
            }
            library.connect(password: "fictional")
            XCTAssertEqual(library.items, [movie])
            XCTAssertEqual(library.items.first?.lengthLabel, "45 min left")
            XCTAssertEqual(library.recent.isEmpty, started)
        }
    }

    func testMissingMovieRowsCannotCauseUnboundedRequests() {
        var calls = 0
        let library = JellyfinLibrary { _, reply in
            calls += 1
            guard calls == 1 else { return XCTFail("Empty page must stop loading") }
            reply(JellyfinReply(items: [], page: JellyfinPage(offset: 0, first: 0, last: 0, total: 99, previous: nil, next: 36)))
        }
        library.show(.movies)
        XCTAssertFalse(library.loading)
        XCTAssertNotNil(library.problem)
    }
}

extension JellyfinLibraryTests {
    func testExpiryOfPreviousShelfInvalidatesCachedHomeButCannotSignOutANewAccount() {
        var deliver: ((JellyfinReply) -> Void)?
        var name = "First"
        let movie = JellyfinTitle(id: "a", title: "Sea", kind: "Movie", series: nil,
                                  overview: nil, year: nil, season: nil, episode: nil,
                                  duration: 600, position: 100, progress: 0.167, artwork: false)
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: name))
            case "visibility": reply(JellyfinReply())
            case "resume": reply(JellyfinReply(items: [movie]))
            case "recent": reply(JellyfinReply(items: []))
            case "movies": deliver = reply
            case "logout": reply(JellyfinReply())
            default: XCTFail("Unexpected request")
            }
        }
        library.connect(password: "fictional")
        library.show(.movies)
        library.show(.home)
        XCTAssertEqual(library.items, [movie])
        deliver?(JellyfinReply(error: "Expired", expired: true))
        XCTAssertNil(library.user)
        XCTAssertTrue(library.items.isEmpty)
        library.connect(password: "fictional")
        library.show(.movies)
        library.signOut()
        name = "Second"
        library.connect(password: "fictional")
        deliver?(JellyfinReply(error: "Expired", expired: true))
        XCTAssertEqual(library.user, "Second")
        XCTAssertEqual(library.items, [movie])
    }

    func testPinAndShuffleSendOnlyTheCurrentShortlist() {
        let movies = (0..<7).map {
            JellyfinTitle(id: String($0), title: "Film", kind: "Movie", series: nil,
                          overview: nil, year: nil, season: nil, episode: nil, duration: 3600,
                          position: 0, progress: 0, artwork: false)
        }
        var request: [String: Any] = [:]
        let library = JellyfinLibrary { payload, reply in
            request = payload
            if payload["action"] as? String == "movies" {
                reply(JellyfinReply(items: movies, page: JellyfinPage(offset: 0, first: 1, last: 7,
                                                                     total: 7, previous: nil, next: nil)))
            } else { reply(JellyfinReply(items: movies)) }
        }
        library.show(.tonight)
        XCTAssertEqual(library.items.map(\.id), ["0", "1", "2"])
        library.keep = "1"
        library.reshuffle()
        XCTAssertEqual(request["keep"] as? String, "1")
        XCTAssertEqual(request["previous"] as? [String], ["0", "1", "2"])
        library.show(.movies)
        XCTAssertNil(request["keep"])
        XCTAssertNil(request["previous"])
        library.signOut()
        XCTAssertNil(library.keep)
    }

    func testTonightShowsAllMatchesInPlaceAndReturnsToTheSamePinnedPicks() {
        let matches = (0..<7).map {
            JellyfinTitle(id: String($0), title: "Film \($0)", kind: "Movie", series: nil,
                          overview: nil, year: nil, season: nil, episode: nil, duration: 7200,
                          position: 0, progress: 0, artwork: false, genres: ["Comedy"])
        }
        var requests: [[String: Any]] = []
        var result = matches
        let library = JellyfinLibrary { request, reply in
            requests.append(request)
            switch request["action"] as? String {
            case "movies":
                let page = JellyfinPage(offset: 0, first: 1, last: 12, total: 12, previous: nil, next: nil)
                reply(JellyfinReply(items: [], page: page))
            case "discover": reply(JellyfinReply(items: result, genres: ["Comedy"]))
            case "search": reply(JellyfinReply(items: matches))
            case "logout": break
            default: XCTFail("Unexpected request")
            }
        }
        library.minutes = 150
        library.genre = "Comedy"
        library.scope = .unseen
        library.show(.tonight)
        XCTAssertEqual(requests.last?["minutes"] as? Int, 150)
        XCTAssertEqual(requests.last?["genre"] as? String, "Comedy")
        XCTAssertEqual(requests.last?["filter"] as? String, "unseen")
        XCTAssertEqual(library.tonightMatchCount, 7)
        XCTAssertTrue(library.canExpandTonight)
        XCTAssertEqual(library.items, Array(matches.prefix(3)))
        library.keep = "1"
        library.showAllTonight = true
        XCTAssertEqual(library.items, matches)
        library.selection = matches.last
        library.selection = nil
        XCTAssertEqual(library.items, matches)
        library.showAllTonight = false
        XCTAssertEqual(library.items, Array(matches.prefix(3)))
        XCTAssertEqual(library.keep, "1")
        XCTAssertEqual(requests.count, 2)

        library.showAllTonight = true
        for count in [3, 2, 1, 0] {
            result = Array(matches.prefix(count))
            library.project()
            XCTAssertEqual(library.tonightMatchCount, count)
            XCTAssertFalse(library.canExpandTonight)
            XCTAssertEqual(library.items, result)
        }
        XCTAssertNil(library.keep)
        library.showAllTonight = false
        library.query = "Film"
        library.search()
        XCTAssertEqual(library.items, matches)
        XCTAssertEqual(library.tonightMatchCount, 0)
        library.signOut()
        XCTAssertTrue(library.items.isEmpty)
    }
}

extension JellyfinLibraryTests {
    func testChangingMovieVersionsResetsBothSelectionsAndNeverCarriesProgress() throws {
        let movie = JellyfinTitle(id: "sea", title: "By the Sea", kind: "Movie", series: nil,
                                  overview: nil, year: nil, season: nil, episode: nil,
                                  duration: 180, position: 92, progress: 0.51, artwork: false)
        let details = try JSONDecoder().decode(JellyfinReply.self, from: Data(#"""
        {"details":{"key":"page","cast":[],"crew":[],"links":[],"chapters":[]},"multiple":true,
         "versions":[{"id":"a","revision":"1","label":"A"},{"id":"b","revision":"2","label":"B"}]}
        """#.utf8))
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Reader"))
            case "visibility": reply(JellyfinReply())
            case "resume": reply(JellyfinReply(items: [movie]))
            case "details": reply(details)
            case "play":
                XCTAssertEqual(request["version"] as? String, "b")
                XCTAssertEqual(request["selection"] as? [String: String], ["revision":"2"])
                reply(JellyfinReply(stream: "okpjellyfin://nonce/Jellyfin.mkv", canResume: false))
            default: break
            }
        }
        library.connect(password: "fictional")
        library.selection = movie
        library.loadDetails(movie)
        XCTAssertNil(library.chosen)
        library.selectedVersion = "a"
        library.audioIndex = 3
        library.subtitleIndex = -1
        library.selectedVersion = "b"
        XCTAssertNil(library.audioIndex)
        XCTAssertNil(library.subtitleIndex)
        var position: Double?
        library.play(movie) { _, start in position = start }
        XCTAssertEqual(position, 0)
    }
}

extension JellyfinLibraryTests {
    func testStaleMovieReloadsWithoutReplayingAndChapterOverridesResume() throws {
        let item = JellyfinTitle(id: "sea", title: "By the Sea", kind: "Movie", series: nil,
                                 overview: nil, year: nil, season: nil, episode: nil,
                                 duration: 180, position: 92, progress: 0.51, artwork: false)
        let page = try JSONDecoder().decode(JellyfinReply.self, from: Data(#"""
        {"details":{"key":"page","cast":[],"crew":[],"links":[],"chapters":[{"name":"Sea","startSeconds":14.5}]},
         "multiple":false,"versions":[{"id":"a","revision":"1","label":"A"}]}
        """#.utf8))
        var loads = 0
        var plays = 0
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Reader"))
            case "visibility": reply(JellyfinReply())
            case "resume": reply(JellyfinReply(items: [item]))
            case "details": loads += 1; reply(page)
            case "play":
                plays += 1
                if plays == 1 { reply(JellyfinReply(error: "Changed edit")) }
                else { reply(JellyfinReply(stream: "okpjellyfin://nonce/Jellyfin.mkv", canResume: true)) }
            default: break
            }
        }
        library.connect(password: "fictional")
        library.selection = item
        library.loadDetails(item)
        library.subtitleIndex = -1
        library.play(item) { _, _ in XCTFail("Stale playback") }
        XCTAssertEqual(plays, 1)
        XCTAssertEqual(loads, 2)
        XCTAssertNil(library.subtitleIndex)
        XCTAssertEqual(library.problem, "Changed edit")
        let chapter = try XCTUnwrap(library.details?.chapters.first)
        var start: Double?
        library.play(item, chapter: chapter.startSeconds) { _, position in start = position }
        XCTAssertEqual(start, 14.5)
    }
}

extension JellyfinLibraryTests {
    private func film(_ id: String) -> JellyfinTitle {
        JellyfinTitle(id: id, title: id, kind: "Movie", series: nil, overview: nil, year: nil, season: nil,
                      episode: nil, duration: 180, position: 0, progress: 0, artwork: false)
    }

    private func library(_ films: [JellyfinTitle], similar: [String: [JellyfinTitle]],
                         sent: @escaping ([String: Any]) -> Void = { _ in }) -> JellyfinLibrary {
        let library = JellyfinLibrary { request, reply in
            sent(request)
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Reader"))
            case "visibility": reply(JellyfinReply())
            case "resume": reply(JellyfinReply(items: films))
            case "similar": reply(JellyfinReply(items: similar[request["id"] as? String ?? ""] ?? []))
            default: break
            }
        }
        library.connect(password: "fictional")
        return library
    }

    func testBackWalksThroughSimilarFilmsBeforeTheShelf() {
        let sea = film("sea"), sky = film("sky"), ground = film("ground")
        let library = library([sea], similar: ["sea": [sky], "sky": [ground]])
        library.selection = sky
        XCTAssertNil(library.selection, "Not offered yet")
        library.selection = sea
        library.loadSimilar(sea)
        library.openSimilar(sky)
        XCTAssertEqual(library.selection, sky)
        XCTAssertTrue(library.similar.isEmpty)
        library.loadSimilar(sky)
        library.openSimilar(ground)
        library.closeSelection()
        XCTAssertEqual(library.selection, sky)
        library.closeSelection()
        XCTAssertEqual(library.selection, sea)
        library.closeSelection()
        XCTAssertNil(library.selection)
        library.selection = sky
        XCTAssertNil(library.selection, "The offer ends with the shelf")
    }

    func testOnlyATrailerKeepsTheFilmPageOpen() {
        let sea = film("sea")
        let library = library([sea], similar: [:])
        library.selection = sea
        library.keepPageOnce()
        library.dismiss()
        XCTAssertEqual(library.selection, sea)
        library.dismiss()
        XCTAssertNil(library.selection)
    }

    func testTheLibraryWaitsForAnyPlayback() throws {
        var asked: [Bool] = []
        let library = library([], similar: [:]) { request in
            if request["action"] as? String == "scout" { asked.append(request["library"] as? Bool ?? false) }
        }
        library.prepareScenes(during: .idle, plentiful: true)
        // A local file or an online video, which the core knows nothing about.
        library.prepareScenes(during: .opening, plentiful: true)
        library.prepareScenes(during: .playing, plentiful: true)
        XCTAssertEqual(asked, [true, false])
        library.prepareScenes(during: .paused, plentiful: true)
        XCTAssertEqual(asked, [true, false, true])
        let song = #"{"id":"song","title":"Song","kind":"Audio","folder":false}"#
        library.musicSession.track = try JSONDecoder().decode(JellyfinNode.self, from: Data(song.utf8))
        library.prepareScenes(during: .idle, plentiful: true)
        XCTAssertEqual(asked, [true, false, true, false])
        library.musicSession.paused = true
        library.prepareScenes(during: .idle, plentiful: true)
        XCTAssertEqual(asked, [true, false, true, false, true])
        library.prepareScenes(during: .idle, plentiful: false)
        XCTAssertEqual(asked, [true, false, true, false, true, false])
    }

    private func sceneDefaults() throws -> UserDefaults {
        let name = "OKPlayerTests.Scenes.\(UUID().uuidString)"
        addTeardownBlock { UserDefaults(suiteName: name)?.removePersistentDomain(forName: name) }
        return try XCTUnwrap(UserDefaults(suiteName: name))
    }

    /// #1173: off is told to the core at once, and nothing asks for the work until it is on again.
    func testTheSceneSwitchStopsTheWorkAndStartsItAgain() throws {
        var asked: [Bool] = []
        var allowed: [Bool] = []
        let library = library([], similar: [:]) { request in
            if request["action"] as? String == "scout" { asked.append(request["library"] as? Bool ?? false) }
        }
        library.allowScenes = { allowed.append($0) }
        library.useSceneStore(JellyfinSceneStore(defaults: try sceneDefaults()))
        // As the player does.
        library.namesScenesChanged = { [unowned library] in library.prepareScenes(ahead: true) }
        XCTAssertTrue(library.namesScenes, "nothing stored reads as on")
        library.prepareScenes(ahead: true)
        XCTAssertEqual(asked, [true])
        library.setNamesScenes(false)
        library.setNamesScenes(false)
        library.prepareScenes(ahead: false)
        library.prepareScenes(ahead: true)
        XCTAssertEqual(asked, [true])
        XCTAssertEqual(allowed, [true, false])
        library.setNamesScenes(true)
        XCTAssertEqual(allowed, [true, false, true])
        XCTAssertEqual(asked, [true, true], "asked again although neither the account nor the power has changed")
    }

    private final class Wire: JellyfinClient {
        private(set) var log: [String] = []
        func send(_ request: [String: Any], reply: @escaping (JellyfinReply) -> Void) {
            log.append(request["action"] as? String ?? "?")
        }
        func cancelPendingObservations() {}
        func allowScenes(_ allowed: Bool) { log.append(allowed ? "on" : "off") }
        func authorizeQueue(of session: OpaquePointer) {}
        func share(with server: OpaquePointer) {}
        func news() -> UInt64 { 0 }
        func networkChanged() {}
    }

    /// A private session leaves the account, and the saved sign-in comes back after it. That one is new to
    /// the core only when it is said to come after the last sign-out, also when it is tried again.
    func testASignInSaysAfterWhichSignOutItWasAskedFor() {
        var signOuts = JellyfinSignOuts()
        var count: UInt64 = 0
        let actions = ["restore", "visibility", "disconnect", "restore", "disconnect", "disconnect", "restore",
                       "restore", "logout", "login", "poll", "connect"]
        let after = actions.map { action in
            signOuts.passes(["action": action]) { count += 1; return count }["after"] as? UInt64
        }
        XCTAssertEqual(after, [0, nil, nil, 1, nil, nil, 3, 3, nil, 5, nil, 6])
        XCTAssertEqual(count, 6)
    }

    /// The very init of the player, with a stand-in for the core and for what this Mac remembers.
    func testThePlayerTellsTheCoreWhatThisMacRemembersBeforeTheFirstRequest() throws {
        let defaults = try sceneDefaults()
        let first = Wire()
        var library = JellyfinLibrary(connection: first, defaults: defaults)
        XCTAssertEqual(first.log, ["on"])
        library.setNamesScenes(false)
        XCTAssertEqual(first.log, ["on", "off"])

        let next = Wire()
        library = JellyfinLibrary(connection: next, defaults: defaults)
        XCTAssertFalse(library.namesScenes)
        library.server = "https://media.example"
        library.username = "Viewer"
        library.connect(password: "fixture")
        XCTAssertEqual(next.log, ["off", "login"])
    }

    func testTheSceneSwitchBelongsToThisMacAndIsKept() throws {
        let store = JellyfinSceneStore(defaults: try sceneDefaults())
        let first = library([], similar: [:])
        first.useSceneStore(store)
        first.setNamesScenes(false)
        first.signOut()
        XCTAssertFalse(first.namesScenes)
        // The next launch, before anyone has signed in.
        var allowed: [Bool] = []
        let next = JellyfinLibrary { _, _ in }
        next.allowScenes = { allowed.append($0) }
        next.useSceneStore(store)
        XCTAssertFalse(next.namesScenes)
        XCTAssertEqual(allowed, [false], "the core learns of it before any film is open")
        next.setNamesScenes(true)
        XCTAssertTrue(store.isOn)
    }

    func testScenesFollowThePowerAndAreNotAskedTwice() {
        var asked: [Bool] = []
        let library = library([], similar: [:]) { request in
            if request["action"] as? String == "scout" { asked.append(request["library"] as? Bool ?? false) }
        }
        library.prepareScenes(ahead: true)
        library.prepareScenes(ahead: true)
        library.prepareScenes(ahead: false)
        XCTAssertEqual(asked, [true, false])
        library.signOut()
        library.prepareScenes(ahead: true)
        XCTAssertEqual(asked, [true, false])
    }
}
