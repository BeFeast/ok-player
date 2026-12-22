import AppKit
import COKPCore
import XCTest
@testable import OKPlayerShell

final class LocalCatalogTests: XCTestCase {
    func testEditionsKeepTheirOwnMarksAndDisappearFromPrivateViewingData() {
        func movie(_ edition: String, year: Int) -> LocalCatalogItem {
            let name = "Summer.\(year).\(edition).mkv"
            return LocalCatalogItem(path: "/videos/" + name, filename: name, title: "Summer",
                                    kind: .movie, year: year, lookupTitle: nil, filmHint: "\(year) summer")
        }
        let original = movie("Theatrical", year: 2024)
        let extended = movie("Extended", year: 2024)
        let remake = movie("Remake", year: 2026)
        let catalog = LocalCatalog(send: { request, deliver in
            if request["action"] as? String == "check" {
                XCTAssertEqual(request["path"] as? String, extended.path)
                deliver(LocalCatalogReply(available: true))
            } else {
                deliver(LocalCatalogReply(folders: [], items: [original, extended, remake]))
            }
        })
        let first = LibraryMark(path: original.path, duration: 7200, progress: 3120.0 / 7200,
                                state: .progress, stateLabel: "68m left", resumeFrom: 3120)
        var second = first
        second.path = extended.path
        second.duration = 7620
        second.resumeFrom = 100
        var reads = 0
        catalog.readHistory = { paths in
            reads += 1
            XCTAssertEqual(paths, [original.path, extended.path, remake.path])
            return .history(result: .libraryMarks(privateSession: false, marks: [first, second]))
        }
        catalog.setPrivate(false)
        catalog.refresh()
        XCTAssertEqual(catalog.visibleItems, [original, extended, remake])
        XCTAssertEqual(catalog.possibleEditions(of: original), [extended])
        XCTAssertEqual(catalog.mark(for: original)?.resumeFrom, 3120)
        XCTAssertEqual(catalog.mark(for: extended)?.resumeFrom, 100)
        XCTAssertNil(catalog.mark(for: remake))
        var opened: MediaSource?
        catalog.open(extended) { opened = $0 }
        XCTAssertEqual(opened, extended.source)
        second.state = .finished
        second.resumeFrom = nil
        catalog.refreshHistory()
        XCTAssertEqual(catalog.mark(for: extended)?.state, .finished)
        XCTAssertEqual(catalog.mark(for: original)?.resumeFrom, 3120)
        catalog.setPrivate(true)
        catalog.refreshHistory()
        XCTAssertNil(catalog.mark(for: original))
        XCTAssertNil(catalog.mark(for: extended))
        XCTAssertEqual(reads, 2)
        catalog.setPrivate(false)
        catalog.readHistory = { _ in .history(result: .libraryMarks(privateSession: true, marks: [first])) }
        catalog.refreshHistory()
        XCTAssertNil(catalog.mark(for: original))
    }

    func testLocalSuggestionsDoNotSendTitlesOrMergeJellyfinProgress() {
        let film = JellyfinTitle(id: "original", title: "Summer", kind: "Movie", series: nil, overview: nil,
                                 year: 2024, season: nil, episode: nil, duration: 7200, position: 3120,
                                 progress: 3120.0 / 7200, artwork: false, filmHint: "2024 summer")
        var requests: [String] = []
        let library = JellyfinLibrary(send: { request, deliver in
            let action = request["action"] as? String ?? ""
            requests.append(action)
            switch action {
            case "login": deliver(JellyfinReply(user: "Viewer"))
            case "resume": deliver(JellyfinReply(items: [film]))
            default: deliver(JellyfinReply(items: []))
            }
        })
        library.connect(password: "fixture")
        let before = requests
        XCTAssertEqual(library.possibleEditions(of: "2024 summer"), [film])
        XCTAssertTrue(library.possibleEditions(of: "2025 summer").isEmpty)
        XCTAssertTrue(library.possibleEditions(of: nil).isEmpty)
        XCTAssertEqual(requests, before)
        library.signOut()
        XCTAssertTrue(library.possibleEditions(of: "2024 summer").isEmpty)
    }

    @MainActor
    private func waitUntilIdle(_ catalog: LocalCatalog) async throws {
        for _ in 0..<250 {
            if !catalog.busy { return }
            try await Task.sleep(nanoseconds: 20_000_000)
        }
        XCTFail("The folder worker did not return")
    }

    @MainActor
    func testAllShowsUnclassifiedVideoWithoutSearchAndExcludesExternalSymlinks() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let downloads = root.appendingPathComponent("Downloads")
        let outside = root.appendingPathComponent("Outside")
        try files.createDirectory(at: downloads, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        try files.createDirectory(at: outside, withIntermediateDirectories: false)
        try Data().write(to: downloads.appendingPathComponent("Clip.mov"))
        let external = outside.appendingPathComponent("External.2021.mp4")
        try Data().write(to: external)
        try files.createSymbolicLink(at: downloads.appendingPathComponent("Linked.mov"), withDestinationURL: external)
        try files.createSymbolicLink(at: downloads.appendingPathComponent("LinkedFolder"), withDestinationURL: outside)

        let catalog = LocalCatalog(configDirectory: root.appendingPathComponent("profile"))
        catalog.setPrivate(false)
        catalog.add(downloads, online: false)
        try await waitUntilIdle(catalog)
        XCTAssertNil(catalog.problem)
        XCTAssertEqual(catalog.shelf, .all)
        XCTAssertTrue(catalog.query.isEmpty)
        XCTAssertEqual(catalog.visibleItems.map(\.filename), ["Clip.mov"])
        let clip = try XCTUnwrap(catalog.visibleItems.first)
        XCTAssertEqual(clip.kind, .file)
        XCTAssertTrue(catalog.matches("External").isEmpty)
        XCTAssertTrue(catalog.matches("Linked").isEmpty)
        catalog.shelf = .files
        XCTAssertTrue(catalog.visibleItems.contains(clip))
    }

    @MainActor
    func testSelectedFoldersSurviveRelaunchAndOnlyExposeTheirVideos() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        let dir = root.appendingPathComponent("chosen")
        let profile = root.appendingPathComponent("profile")
        try files.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        for name in ["My.Movie.2022.mkv", "Show.S01E12.MP4", "IMG_1234.mov", "Music.mp3"] {
            try Data().write(to: dir.appendingPathComponent(name))
        }
        try Data().write(to: root.appendingPathComponent("Unselected.2021.mp4"))
        let catalog = LocalCatalog(configDirectory: profile)
        catalog.setPrivate(false)
        catalog.add(dir, online: false)
        try await waitUntilIdle(catalog)
        XCTAssertNil(catalog.problem)
        XCTAssertEqual(catalog.items.count, 3)
        XCTAssertEqual(catalog.visibleItems, catalog.items)
        XCTAssertTrue(catalog.matches("unselected").isEmpty)
        XCTAssertTrue(catalog.matches("chosen").isEmpty)
        XCTAssertEqual(catalog.matches("2022 movie").first?.title, "My Movie")
        catalog.shelf = .files
        XCTAssertEqual(catalog.visibleItems, catalog.items)
        catalog.shelf = .movies
        XCTAssertEqual(catalog.visibleItems.map(\.kind), [.movie])
        catalog.shelf = .series
        XCTAssertEqual(catalog.visibleItems.map(\.kind), [.episode])
        catalog.shelf = .all
        catalog.query = "IMG"
        XCTAssertEqual(catalog.visibleItems.map(\.filename), ["IMG_1234.mov"])
        catalog.year = 2022
        XCTAssertTrue(catalog.visibleItems.isEmpty)
        catalog.query = ""
        XCTAssertEqual(catalog.visibleItems.map(\.filename), ["My.Movie.2022.mkv"])
        let restored = LocalCatalog(configDirectory: profile)
        restored.refresh()
        try await waitUntilIdle(restored)
        XCTAssertEqual(restored.items, catalog.items)
        XCTAssertEqual(restored.visibleItems, catalog.items)
        let file = try XCTUnwrap(restored.visibleItems.first { $0.kind == .file })
        var opened: MediaSource?
        restored.open(file) { opened = $0 }
        try await waitUntilIdle(restored)
        XCTAssertEqual(opened, file.source)
        restored.setPrivate(false)
        restored.remove(try XCTUnwrap(restored.folders.first))
        try await waitUntilIdle(restored)
        XCTAssertTrue(restored.items.isEmpty)
        XCTAssertTrue(files.fileExists(atPath: file.path))
        // A stale result in another view must recheck the grant.
        catalog.open(file) { _ in XCTFail("Reopened a disconnected file") }
        try await waitUntilIdle(catalog)
        XCTAssertNotNil(catalog.problem)
    }

    func testPrivateSessionImmediatelyDropsSelectionSearchAndLateMetadata() {
        let item = LocalCatalogItem(path: "clip.mkv", filename: "clip.mkv", title: "Example",
                                    kind: .movie, year: 2024, lookupTitle: "Example")
        var reply: ((LocalCatalogReply) -> Void)?
        var actions: [String] = []
        let catalog = LocalCatalog(send: { request, deliver in
            actions.append(request["action"] as? String ?? "")
            if actions.last == "scan" { deliver(LocalCatalogReply(folders: [], items: [item])) }
            else { reply = deliver }
        })
        catalog.setPrivate(false)
        catalog.refresh()
        catalog.query = "Exam"
        catalog.select(item)
        catalog.loadDetails(for: item)
        catalog.setPrivate(true)
        reply?(LocalCatalogReply(details: LocalCatalogDetails(overview: "Test", cast: ["Actor"], poster: nil)))
        XCTAssertNil(catalog.selection)
        XCTAssertNil(catalog.details)
        XCTAssertTrue(catalog.query.isEmpty)
        catalog.manageFolders()
        XCTAssertFalse(catalog.managingFolders)
        catalog.select(item)
        catalog.loadDetails(for: item)
        catalog.add(FileManager.default.temporaryDirectory, online: true)
        XCTAssertEqual(actions, ["scan", "details"])
    }

    @MainActor
    func testFolderConsentIsCancelledWithTheSheetOrPrivateSession() {
        let folder = URL(fileURLWithPath: "/videos", isDirectory: true)
        var actions: [String] = []
        let catalog = LocalCatalog(send: { request, deliver in
            actions.append(request["action"] as? String ?? "")
            deliver(LocalCatalogReply(folders: [], items: []))
        })
        catalog.setPrivate(false)
        catalog.manageFolders()
        OpenPanelConfiguration.submit(.cancel, urls: [folder], open: catalog.selectedFolders)
        XCTAssertNil(catalog.candidateFolder)
        catalog.selectedFolders([folder, folder])
        XCTAssertNil(catalog.candidateFolder)
        OpenPanelConfiguration.submit(.OK, urls: [folder], open: catalog.selectedFolders)
        XCTAssertEqual(catalog.candidateFolder, folder)
        catalog.managingFolders = false
        XCTAssertNil(catalog.candidateFolder)
        catalog.selectedFolders([folder])
        XCTAssertNil(catalog.candidateFolder)
        catalog.manageFolders()
        catalog.selectedFolders([folder])
        catalog.setPrivate(true)
        XCTAssertFalse(catalog.managingFolders)
        XCTAssertNil(catalog.candidateFolder)
        catalog.selectedFolders([folder])
        XCTAssertNil(catalog.candidateFolder)
        XCTAssertEqual(actions, ["scan"])
    }

    func testRevokingDescriptionsDismissesLoadedDetailsAndRejectsTheOldCard() {
        let path = "/videos/Summer.2024.mkv"
        var actions: [String] = []
        let catalog = LocalCatalog(send: { request, deliver in
            let action = request["action"] as? String ?? ""
            actions.append(action)
            if action == "details" {
                deliver(LocalCatalogReply(details: LocalCatalogDetails(overview: "Summary", cast: [], poster: nil)))
                return
            }
            let online = action == "scan"
            let item = LocalCatalogItem(path: path, filename: "Summer.2024.mkv", title: "Summer",
                                        kind: .movie, year: 2024, lookupTitle: online ? "Summer" : nil)
            let folder = LocalCatalogFolder(path: "/videos", online: online, available: true)
            deliver(LocalCatalogReply(folders: [folder], items: [item]))
        })
        catalog.setPrivate(false)
        catalog.refresh()
        guard let item = catalog.items.first, let folder = catalog.folders.first else {
            return XCTFail("Missing test folder")
        }
        catalog.select(item)
        catalog.loadDetails(for: item)
        XCTAssertEqual(catalog.details?.overview, "Summary")
        catalog.setOnline(false, for: folder)
        XCTAssertNil(catalog.details)
        XCTAssertNil(catalog.selection)
        catalog.select(item)
        catalog.loadDetails(for: item)
        XCTAssertEqual(actions, ["scan", "details", "permission"])
    }
}

extension LocalCatalogTests {
    func testUnavailableJellyfinOffersAnIndependentLocalEditionWithoutPassingItsMark() throws {
        let film = JellyfinTitle(id: "original", title: "Summer", kind: "Movie", series: nil, overview: nil,
                                 year: 2024, season: nil, episode: nil, duration: 7200, position: 3120,
                                 progress: 3120.0 / 7200, artwork: false, filmHint: "2024 summer")
        var attempts = 0
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "resume": reply(JellyfinReply(items: [film]))
            case "play":
                attempts += 1
                if attempts == 1 { reply(JellyfinReply(error: "Offline")) }
                else { reply(JellyfinReply(stream: "okpjellyfin://fresh/Summer.mkv", resumeAt: 3120)) }
            default: reply(JellyfinReply(items: []))
            }
        }
        let cut = LocalCatalogItem(path: "/videos/Summer.2024.mkv", filename: "Summer.2024.mkv",
                                   title: "Summer", kind: .movie, year: 2024, lookupTitle: nil, filmHint: "2024 summer")
        let catalog = LocalCatalog(send: { _, reply in reply(LocalCatalogReply(folders: [], items: [cut])) })
        catalog.readHistory = { _ in
            let mark = LibraryMark(path: cut.path, duration: 7620, progress: 100.0 / 7620,
                                   state: .progress, stateLabel: "125m left", resumeFrom: 100)
            return .history(result: .libraryMarks(privateSession: false, marks: [mark]))
        }
        catalog.setPrivate(false)
        catalog.refresh()
        library.connect(password: "fixture")
        library.selection = film
        library.play(film) { _, _ in XCTFail("Never switch to an unverified file") }
        XCTAssertEqual(library.failedPlay, film.id)
        let alternative = try XCTUnwrap(catalog.possibleEditions(of: film).first)
        catalog.select(alternative)
        XCTAssertEqual(catalog.mark(for: alternative)?.resumeFrom, 100)
        XCTAssertEqual(attempts, 1)
        var retried: Double?
        library.play(film) { _, position in retried = position }
        XCTAssertNil(library.failedPlay)
        XCTAssertEqual(retried, 3120)
        catalog.setPrivate(true)
        XCTAssertTrue(catalog.possibleEditions(of: film).isEmpty)
    }
}

extension LocalCatalogTests {
    @MainActor
    func testVisiblePreviewIsSharedWithDetailsAndCanRecoverFromFailure() async throws {
        let item = LocalCatalogItem(path: "/videos/clip.mp4", filename: "clip.mp4", title: "Clip",
                                    kind: .movie, year: nil, lookupTitle: nil)
        let catalog = LocalCatalog(send: { _, reply in reply(LocalCatalogReply(folders: [], items: [item])) })
        let mark = LibraryMark(path: item.path, duration: 8, progress: 0.5, state: .progress,
                               stateLabel: "Half watched", resumeFrom: 4)
        catalog.readHistory = { _ in .history(result: .libraryMarks(privateSession: false, marks: [mark])) }
        let context = try XCTUnwrap(CGContext(data: nil, width: 16, height: 9, bitsPerComponent: 8,
                                              bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue))
        let frame = try XCTUnwrap(context.makeImage())
        var retries: [Bool] = []
        catalog.loadPreview = { path, duration, retry in
            XCTAssertEqual(path, item.path)
            XCTAssertEqual(duration, 8)
            retries.append(retry)
            return retry ? frame : nil
        }
        catalog.setPrivate(false)
        catalog.refresh()
        catalog.showPreview(item)
        let tile = try XCTUnwrap(catalog.previews[item.path])
        XCTAssertFalse(tile.failed)
        for _ in 0..<100 where !tile.failed { try await Task.sleep(nanoseconds: 2_000_000) }
        XCTAssertTrue(tile.failed)
        catalog.retryPreview(item)
        for _ in 0..<100 where tile.image == nil { try await Task.sleep(nanoseconds: 2_000_000) }
        XCTAssertTrue(tile.image === frame)
        XCTAssertFalse(tile.failed)

        catalog.select(item)
        catalog.showPreview(item)
        XCTAssertTrue(catalog.previews[item.path] === tile)
        XCTAssertTrue(catalog.previews[item.path]?.image === frame)
        catalog.hidePreview(item)
        XCTAssertTrue(tile.image === frame)
        catalog.setPrivate(true)
        XCTAssertNil(tile.image)
        catalog.hidePreview(item)
        XCTAssertTrue(catalog.previews.isEmpty)
        XCTAssertEqual(retries, [false, true])
    }

    @MainActor
    func testPrivacyChangeDropsAnInFlightPreview() async throws {
        let item = LocalCatalogItem(path: "/videos/clip.mp4", filename: "clip.mp4", title: "Clip",
                                    kind: .movie, year: nil, lookupTitle: nil)
        let catalog = LocalCatalog(send: { _, reply in reply(LocalCatalogReply(folders: [], items: [item])) })
        catalog.setPrivate(false)
        catalog.refresh()
        var pending: CheckedContinuation<CGImage?, Never>?
        catalog.loadPreview = { _, _, _ in await withCheckedContinuation { pending = $0 } }
        catalog.showPreview(item)
        for _ in 0..<100 where pending == nil { try await Task.sleep(nanoseconds: 2_000_000) }
        let reply = try XCTUnwrap(pending)
        catalog.setPrivate(true)
        reply.resume(returning: nil)
        await Task.yield()
        let preview = try XCTUnwrap(catalog.previews[item.path])
        XCTAssertNil(preview.image)
        XCTAssertFalse(preview.failed)
        catalog.hidePreview(item)
    }

    /// A readable folder that was only partly listed is not an access refusal:
    /// the warning explains what can be skipped and offers another scan, without
    /// sending the user to Files & Folders (#1218).
    func testPartlyListedFolderExplainsTheSkipAndOffersAnotherScanWithoutBlamingAccess() throws {
        let partial = LocalCatalogFolder(path: "/Volumes/Partial", online: false, available: true, partial: true)
        var scans = 0
        let catalog = LocalCatalog(send: { request, reply in
            if request["action"] as? String == "scan" { scans += 1 }
            reply(LocalCatalogReply(folders: [partial], items: [], partial: true))
        })
        catalog.setPrivate(false)
        catalog.refresh()
        let warning = try XCTUnwrap(catalog.folderWarning)
        XCTAssertTrue(warning.contains("Incomplete scan: " + partial.path))
        XCTAssertTrue(warning.contains("Click Refresh"), "The text names the button beside it")
        XCTAssertTrue(warning.contains("subfolder OK Player cannot open"))
        XCTAssertFalse(warning.contains("Privacy & Security"),
                       "A partial scan of a readable folder must not claim a Files & Folders refusal")
        let before = scans
        catalog.refresh()
        XCTAssertEqual(scans, before + 1, "Refresh runs one more scan")
    }

    func testFolderWarningsIdentifyInaccessibleAndPartiallyScannedGrantsOnly() throws {
        let healthy = LocalCatalogFolder(path: "/Volumes/Ready", online: false, available: true)
        let offline = LocalCatalogFolder(path: "/Volumes/Offline", online: false, available: false)
        let partial = LocalCatalogFolder(path: "/Volumes/Partial", online: false, available: true, partial: true)
        let catalog = LocalCatalog(send: { _, reply in
            reply(LocalCatalogReply(folders: [healthy, offline, partial], items: [], partial: true))
        })
        catalog.refresh()
        XCTAssertEqual(catalog.affectedFolders.map(\.name), ["Offline", "Partial"])
        XCTAssertFalse(try XCTUnwrap(catalog.folderWarning).contains(offline.path))
        catalog.setPrivate(false)
        catalog.refresh()
        let warning = try XCTUnwrap(catalog.folderWarning)
        XCTAssertTrue(warning.contains("Unavailable: " + offline.path))
        XCTAssertTrue(warning.contains("Incomplete scan: " + partial.path))
        XCTAssertFalse(warning.contains(healthy.path))
        XCTAssertTrue(warning.contains("System Settings → Privacy & Security → Files & Folders"))
        XCTAssertTrue(warning.contains("Refresh"))
    }

    @MainActor
    func testFolderErrorsNameTheMissingGrantWhenItDisappearsAfterScanning() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? files.removeItem(at: root) }
        let folder = root.appendingPathComponent("Movies", isDirectory: true)
        let nested = folder.appendingPathComponent("Clips", isDirectory: true)
        try files.createDirectory(at: nested, withIntermediateDirectories: true)
        try Data().write(to: nested.appendingPathComponent("Sample.mov"))
        let catalog = LocalCatalog(configDirectory: root.appendingPathComponent("profile"))
        catalog.setPrivate(false)
        catalog.add(folder, online: false)
        try await waitUntilIdle(catalog)
        let grant = try XCTUnwrap(catalog.folders.first)
        let item = try XCTUnwrap(catalog.items.first)
        try files.moveItem(at: folder, to: root.appendingPathComponent("Disconnected"))

        catalog.open(item) { _ in XCTFail("Opened a disconnected file") }
        try await waitUntilIdle(catalog)
        XCTAssertTrue(try XCTUnwrap(catalog.problem).contains(grant.path))
        XCTAssertFalse(try XCTUnwrap(catalog.problem).contains(item.filename))
        XCTAssertTrue(try XCTUnwrap(catalog.problem).contains("Files & Folders"))
        catalog.setOnline(true, for: grant)
        try await waitUntilIdle(catalog)
        XCTAssertTrue(try XCTUnwrap(catalog.problem).contains(grant.path))
        catalog.add(folder, online: false)
        try await waitUntilIdle(catalog)
        XCTAssertTrue(try XCTUnwrap(catalog.problem).contains(folder.path))

        catalog.setPrivate(true)
        XCTAssertNil(catalog.problem)
        catalog.open(item) { _ in XCTFail("Opened a disconnected file in Private") }
        try await waitUntilIdle(catalog)
        XCTAssertFalse(try XCTUnwrap(catalog.problem).contains(grant.path))
    }
}

extension LocalCatalogTests {
    @MainActor
    func testLibraryAndHistoryReuseExistingPostersAndForgetThemIndependently() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? files.removeItem(at: root) }
        let context = try XCTUnwrap(CGContext(data: nil, width: 16, height: 9, bitsPerComponent: 8,
                                              bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue))
        let bitmap = NSBitmapImageRep(cgImage: try XCTUnwrap(context.makeImage()))
        let png = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
        for fromLibrary in [true, false] {
            let cache = root.appendingPathComponent(UUID().uuidString, isDirectory: true)
            let local = cache.appendingPathComponent("local-posters-v1", isDirectory: true)
            let history = cache.appendingPathComponent("history-posters-v1", isDirectory: true)
            let origin = fromLibrary ? local : history
            let target = fromLibrary ? history : local
            try files.createDirectory(at: origin, withIntermediateDirectories: true)
            let clip = cache.appendingPathComponent("clip.mp4")
            try Data("No decodable frame".utf8).write(to: clip)
            var key = [CChar](repeating: 0, count: 17)
            XCTAssertTrue(clip.path.withCString { okp_history_poster_key($0, &key, 17) })
            let name = String(cString: key) + ".png"
            let seed = origin.appendingPathComponent(name)
            let reused = target.appendingPathComponent(name)
            let consumer = HistoryPosters(directory: target)
            let outside = cache.appendingPathComponent("external.png")
            try png.write(to: outside)
            try files.createSymbolicLink(at: seed, withDestinationURL: outside)
            let redirected = await consumer.cachedPreview(path: clip.path, mounted: nil)
            XCTAssertNil(redirected?.image)
            try files.removeItem(at: seed)
            try png.write(to: seed)
            consumer.setPrivate(true)
            let hidden = await consumer.cachedPreview(path: clip.path, mounted: nil)
            XCTAssertNil(hidden)
            consumer.setPrivate(false)
            let isolated = HistoryPosters(directory: root.appendingPathComponent("other/local-posters-v1"))
            let other = await isolated.cachedPreview(path: clip.path, mounted: nil)
            XCTAssertNil(other?.image)
            XCTAssertFalse(files.fileExists(atPath: reused.path))

            let hit = await consumer.cachedPreview(path: clip.path, mounted: nil)
            XCTAssertEqual(hit?.image?.width, 16)
            let first = try files.attributesOfItem(atPath: seed.path)
            let second = try files.attributesOfItem(atPath: reused.path)
            let inode = try XCTUnwrap(first[.systemFileNumber] as? NSNumber)
            XCTAssertEqual(second[.systemFileNumber] as? NSNumber, inode)
            let owner = HistoryPosters(directory: origin)
            if fromLibrary { owner.clear() } else { owner.evict(path: clip.path) }
            for _ in 0..<100 where files.fileExists(atPath: seed.path) { try await Task.sleep(nanoseconds: 5_000_000) }
            XCTAssertFalse(files.fileExists(atPath: seed.path))
            XCTAssertTrue(files.fileExists(atPath: reused.path))

            let relaunched = HistoryPosters(directory: target)
            let restored = await relaunched.image(path: clip.path, duration: 30, privateSession: false)
            XCTAssertEqual(restored?.width, 16)
            let privateImage = await relaunched.image(path: clip.path, duration: 30, privateSession: true)
            XCTAssertNil(privateImage)
            let disabled = HistoryPosters(directory: target, canDecode: false)
            let blocked = await disabled.cachedPreview(path: clip.path, mounted: nil)
            XCTAssertNil(blocked?.image)
            try Data("Changed content at the same location".utf8).write(to: clip)
            let changed = await relaunched.cachedPreview(path: clip.path, mounted: nil)
            XCTAssertNil(changed?.image)
        }
    }

    @MainActor
    func testMountedPreviewSurvivesCacheEvictionAndRemovingAnotherFolder() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try files.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        let file = root.appendingPathComponent("Clip.mov")
        try Data("original".utf8).write(to: file)
        let item = LocalCatalogItem(path: file.path, filename: file.lastPathComponent, title: "Clip",
                                    kind: .file, year: nil, lookupTitle: nil)
        let kept = LocalCatalogFolder(path: root.path, online: false, available: true)
        let other = LocalCatalogFolder(path: root.path + "-other", online: false, available: true)
        let posters = HistoryPosters(diskLimit: 256)
        var folders = [kept, other]
        let catalog = LocalCatalog(send: { request, reply in
            if let path = request["path"] as? String { folders.removeAll { $0.path == path } }
            reply(LocalCatalogReply(folders: folders, items: folders.contains(kept) ? [item] : []))
        }, posters: posters)
        let context = try XCTUnwrap(CGContext(data: nil, width: 16, height: 9, bitsPerComponent: 8,
                                              bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue))
        let frame = try XCTUnwrap(context.makeImage())
        var calls = 0
        // Neither memory nor disk can supply this still after decoding.
        catalog.loadPreview = { _, _, _ in
            calls += 1
            return calls == 1 ? frame : nil
        }
        catalog.setPrivate(false)
        catalog.refresh()
        catalog.showPreview(item)
        defer { catalog.hidePreview(item) }
        let tile = try XCTUnwrap(catalog.previews[item.path])
        for _ in 0..<100 where tile.image == nil { try await Task.sleep(nanoseconds: 5_000_000) }
        XCTAssertTrue(tile.image === frame)
        catalog.remove(other)
        XCTAssertTrue(tile.image === frame)
        catalog.refresh()
        for _ in 0..<50 where calls == 1 { try await Task.sleep(nanoseconds: 5_000_000) }
        XCTAssertEqual(calls, 1, "An unchanged mounted frame must not return to the decoder queue")
        XCTAssertTrue(tile.image === frame)
        try Data("a replacement file".utf8).write(to: file)
        catalog.refresh()
        for _ in 0..<100 where !tile.failed { try await Task.sleep(nanoseconds: 5_000_000) }
        XCTAssertNil(tile.image)
        XCTAssertTrue(tile.failed)
        XCTAssertEqual(calls, 2)
        catalog.remove(kept)
        XCTAssertFalse(tile.failed)
    }

    @MainActor
    func testLocalPosterCacheSurvivesRefreshAndRelaunchButStaysHiddenInPrivate() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? files.removeItem(at: root) }
        let cache = root.appendingPathComponent("cache", isDirectory: true)
        let folder = cache.appendingPathComponent("local-posters-v1", isDirectory: true)
        try files.createDirectory(at: folder, withIntermediateDirectories: true)
        let file = root.appendingPathComponent("clip.mp4")
        try Data("test file without decodable frames".utf8).write(to: file)
        var key = [CChar](repeating: 0, count: 17)
        let length = UInt(key.count)
        XCTAssertTrue(file.path.withCString { okp_history_poster_key($0, &key, length) })
        let cached = folder.appendingPathComponent(String(cString: key) + ".png")
        let context = try XCTUnwrap(CGContext(data: nil, width: 16, height: 9, bitsPerComponent: 8,
                                              bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue))
        let bitmap = NSBitmapImageRep(cgImage: try XCTUnwrap(context.makeImage()))
        try XCTUnwrap(bitmap.representation(using: .png, properties: [:])).write(to: cached)

        let item = LocalCatalogItem(path: file.path, filename: "clip.mp4", title: "Clip",
                                    kind: .movie, year: nil, lookupTitle: nil)
        for _ in 0..<2 {
            let posters = HistoryPosters(directory: folder, diskLimit: 256)
            let catalog = LocalCatalog(send: { _, reply in
                reply(LocalCatalogReply(folders: [], items: [item]))
            }, posters: posters)
            catalog.setPrivate(false)
            catalog.refresh()
            catalog.showPreview(item)
            let tile = try XCTUnwrap(catalog.previews[item.path])
            for _ in 0..<2 {
                for _ in 0..<100 where tile.image == nil { try await Task.sleep(nanoseconds: 5_000_000) }
                XCTAssertEqual(tile.image?.width, 16)
                let frame = tile.image
                catalog.refresh()
                XCTAssertTrue(tile.image === frame, "Refreshing must not blank the mounted tile or Details")
            }
            catalog.setPrivate(true)
            let hidden = await posters.image(path: file.path, duration: 0, privateSession: true)
            XCTAssertNil(hidden)
            XCTAssertNil(tile.image)
            XCTAssertTrue(files.fileExists(atPath: cached.path))
            catalog.hidePreview(item)
        }

        // A slow clip may occupy libmpv. Cache hits and invalidations must
        // stay responsive until that decode completes.
        let queue = DispatchQueue(label: "local-preview-test")
        queue.suspend()
        defer { queue.resume() }
        let posters = HistoryPosters(directory: folder, diskLimit: 256, queue: queue)
        let grant = LocalCatalogFolder(path: root.path, online: false, available: true)
        let catalog = LocalCatalog(send: { request, reply in
            let removed = request["action"] as? String == "remove"
            reply(LocalCatalogReply(folders: removed ? [] : [grant], items: removed ? [] : [item]))
        }, posters: posters)
        catalog.setPrivate(false)
        catalog.refresh()
        catalog.showPreview(item)
        let tile = try XCTUnwrap(catalog.previews[item.path])
        for _ in 0..<100 where tile.image == nil { try await Task.sleep(nanoseconds: 5_000_000) }
        XCTAssertEqual(tile.image?.width, 16)
        let frame = tile.image
        catalog.refresh()
        XCTAssertTrue(tile.image === frame)
        try Data("new version".utf8).write(to: file)
        catalog.refresh()
        for _ in 0..<100 where tile.image != nil { try await Task.sleep(nanoseconds: 5_000_000) }
        XCTAssertNil(tile.image, "An edited file must lose the stale still before decoding")
        XCTAssertFalse(tile.failed)
        catalog.remove(grant)
        XCTAssertNil(tile.image)
        catalog.hidePreview(item)
    }
}

extension LocalCatalogTests {
    func testSlowDecodeDoesNotBlockAnotherClipAndUnmountedFrameSurvivesRelaunch() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try files.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: root) }
        let slow = root.appendingPathComponent("slow.mov").path
        let fast = root.appendingPathComponent("fast.mov").path
        for path in [slow, fast] { try Data("clip".utf8).write(to: URL(fileURLWithPath: path)) }
        let context = try XCTUnwrap(CGContext(data: nil, width: 16, height: 9, bitsPerComponent: 8,
                                              bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue))
        let frame = try XCTUnwrap(context.makeImage())
        let cache = root.appendingPathComponent("local-posters-v1", isDirectory: true)
        let started = expectation(description: "First decoder is busy")
        let ready = expectation(description: "Second clip is visible before the first finishes")
        let release = DispatchSemaphore(value: 0)
        let posters = HistoryPosters(directory: cache, decoder: { path, _ in
            if path == slow {
                started.fulfill()
                XCTAssertEqual(release.wait(timeout: .now() + 10), .success)
            }
            return frame
        })
        let first = Task { await posters.image(path: slow, duration: 0, privateSession: false) }
        await fulfillment(of: [started], timeout: 3)
        let second = Task {
            let result = await posters.image(path: fast, duration: 0, privateSession: false)
            XCTAssertEqual(result?.width, 16)
            ready.fulfill()
        }
        await fulfillment(of: [ready], timeout: 3)
        first.cancel()
        release.signal()
        let discarded = await first.value
        XCTAssertNil(discarded)
        await second.value

        let reopened = HistoryPosters(directory: cache)
        for path in [slow, fast] {
            let hit = await reopened.cachedPreview(path: path, mounted: nil)
            XCTAssertEqual(hit?.image?.width, 16)
        }
    }
}
