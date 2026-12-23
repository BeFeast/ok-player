import XCTest
@testable import OKPlayerShell

/// Links inside library folders: shown on every tab, opened in place, and part
/// of the library only when the user adds them.
final class LinkedFoldersTests: XCTestCase {
    @MainActor
    private func wait(_ what: String, until done: () -> Bool) async throws {
        let deadline = Date().addingTimeInterval(8)
        while !done() {
            guard Date() < deadline else { return XCTFail("Timed out: " + what) }
            try await Task.sleep(nanoseconds: 10_000_000)
        }
    }

    /// Downloads holds a clip, a Finder alias and a symbolic link. Both links
    /// lead to folders outside it.
    @MainActor
    private func fixture() async throws -> LocalCatalog {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        addTeardownBlock { try? files.removeItem(at: root) }
        let downloads = root.appendingPathComponent("Downloads", isDirectory: true)
        let films = root.appendingPathComponent("Films", isDirectory: true)
        let film = films.appendingPathComponent("Beacon Cove (2024)", isDirectory: true)
        let clips = root.appendingPathComponent("Clips", isDirectory: true)
        for folder in [downloads, film, clips] {
            try files.createDirectory(at: folder, withIntermediateDirectories: true)
        }
        try Data().write(to: downloads.appendingPathComponent("Clip.mov"))
        try Data().write(to: film.appendingPathComponent("Beacon Cove (2024).mkv"))
        let alias = try films.bookmarkData(options: .suitableForBookmarkFile)
        try URL.writeBookmarkData(alias, to: downloads.appendingPathComponent("My films"))
        try files.createSymbolicLink(at: downloads.appendingPathComponent("Other clips"), withDestinationURL: clips)

        let catalog = LocalCatalog(configDirectory: root.appendingPathComponent("Profile"))
        catalog.setPrivate(false)
        catalog.add(downloads, online: false)
        try await wait("both links answer") {
            catalog.links.cards.count == 2 && catalog.links.cards.allSatisfy { $0.state == .ready }
        }
        return catalog
    }

    @MainActor
    func testAliasAndSymbolicLinkLeadToTheirFoldersFromEveryTab() async throws {
        let catalog = try await fixture()
        XCTAssertEqual(catalog.links.cards.map(\.link.name), ["My films", "Other clips"])
        XCTAssertEqual(catalog.links.cards.map(\.caption), ["On this Mac · 1 folder", "On this Mac · No videos"])
        for shelf in LocalCatalog.Shelf.allCases {
            catalog.shelf = shelf
            XCTAssertTrue(catalog.showsLinks, "No way to the linked films from \(shelf.rawValue)")
        }
        // Looking for something is about videos, not about folders.
        catalog.query = "films"
        XCTAssertFalse(catalog.showsLinks)
    }

    @MainActor
    func testBrowsingALinkPlaysItsVideosWithoutAddingThem() async throws {
        let catalog = try await fixture()
        let links = catalog.links
        catalog.shelf = .movies
        links.open(try XCTUnwrap(links.cards.first))
        try await wait("the linked folder is listed") { !links.subfolders.isEmpty }
        let folder = try XCTUnwrap(links.subfolders.first)
        XCTAssertEqual(folder.name, "Beacon Cove (2024)")
        links.open(folder)
        try await wait("the film is listed") { !links.items.isEmpty }
        let film = try XCTUnwrap(links.items.first)
        var played: MediaSource?
        links.confirm(film.path) { played = $0 }
        try await wait("the film is handed to the player") { played != nil }
        XCTAssertEqual(played, film.source)

        XCTAssertEqual(catalog.items.map(\.filename), ["Clip.mov"])
        XCTAssertTrue(catalog.visibleItems.isEmpty)
        XCTAssertTrue(catalog.matches("Beacon").isEmpty)

        links.back()
        XCTAssertEqual(links.landing, folder.path, "The list returns to the folder just left")
        links.back()
        XCTAssertFalse(catalog.browsingLink)
        XCTAssertEqual(catalog.shelf, .movies)
    }

    @MainActor
    func testAddingALinkedFolderListsItsVideosAndCancellingReturnsToIt() async throws {
        let catalog = try await fixture()
        let links = catalog.links
        links.open(try XCTUnwrap(links.cards.first))
        try await wait("the linked folder is listed") { !links.subfolders.isEmpty }
        let level = try XCTUnwrap(links.levels.last)

        catalog.addLinked(level.path, name: level.name)
        XCTAssertTrue(catalog.managingFolders)
        XCTAssertEqual(catalog.candidateName, "My films")
        catalog.cancelCandidate()
        XCTAssertFalse(catalog.managingFolders, "Cancel must not leave the folder list open")
        XCTAssertEqual(links.levels, [level])
        XCTAssertEqual(catalog.folders.count, 1)

        catalog.addLinked(level.path, name: level.name)
        catalog.add(try XCTUnwrap(catalog.candidateFolder), online: false)
        try await wait("the added folder is scanned") { catalog.folders.count == 2 }
        XCTAssertFalse(catalog.managingFolders)
        XCTAssertTrue(links.inLibrary(level.path))
        XCTAssertEqual(catalog.matches("Beacon").map(\.filename), ["Beacon Cove (2024).mkv"])
        try await wait("the card says so") { links.cards.first?.inLibrary == true }
    }

    @MainActor
    func testAServerThatIsAwayIsNamedAndCanAnswerLater() async throws {
        let link = LocalLink(path: "/Users/viewer/Downloads/Films", name: "Films", target: "/Volumes/Media/Films")
        var answer: ((LocalCatalogReply) -> Void)?
        let links = LinkedFolders { _, reply in answer = reply }
        links.patience = 60 // Only the mount table may give this answer.
        links.mounts = { [] }
        links.update([link], grants: ["/Users/viewer/Downloads"])
        try await wait("an unmounted volume is offline") { links.cards.first?.state == .offline }
        XCTAssertEqual(links.cards.first?.caption, "Not connected · Media")

        // The server comes back and answers the question already asked.
        links.mounts = { [LinkPlace.Mount(point: "/Volumes/Media", source: "server:/mnt/tank/media", type: "nfs")] }
        try await wait("the folder was asked for") { answer != nil }
        XCTAssertEqual(links.cards.first?.state, .offline)
        answer?(LocalCatalogReply(target: "/Volumes/Media/Films", directory: true,
                                  subfolders: [LocalSubfolder(path: "/Volumes/Media/Films/A", name: "A")]))
        XCTAssertEqual(links.cards.first?.state, .ready)
        XCTAssertEqual(links.cards.first?.caption, "tank · NFS · 1 folder")
    }

    @MainActor
    func testAMountedServerThatStaysSilentIsShownAsNotConnected() async throws {
        let link = LocalLink(path: "/Users/viewer/Downloads/Films", name: "Films", target: "/Volumes/Media/Films")
        let links = LinkedFolders { _, _ in }
        links.patience = 0.1
        links.mounts = { [LinkPlace.Mount(point: "/Volumes/Media", source: "server:/mnt/tank/media", type: "nfs")] }
        links.update([link], grants: ["/Users/viewer/Downloads"])
        XCTAssertEqual(links.cards.first?.state, .checking)
        try await wait("a silent server is offline") { links.cards.first?.state == .offline }
        XCTAssertEqual(links.cards.first?.caption, "Not connected · tank · NFS")
    }

    private static let media = LinkPlace.Mount(point: "/Volumes/Media", source: "server:/mnt/tank/media", type: "nfs")

    private func link(_ target: String?, stamp: UInt64 = 1) -> LocalLink {
        LocalLink(path: "/Users/viewer/Downloads/Films", name: "Films", target: target, stamp: stamp)
    }

    /// Every call that could reach the server blocks. The main thread goes on.
    @MainActor
    func testTheMainThreadNeverWaitsForASilentServer() async throws {
        let held = DispatchSemaphore(value: 0)
        defer { for _ in 0..<4 { held.signal() } }
        let links = LinkedFolders { _, _ in XCTFail("Nothing was resolved yet") }
        links.patience = 0.1
        links.mounts = { [Self.media] }
        links.recorded = { _ in _ = held.wait(timeout: .now() + 3); return nil }
        links.resolve = { _ in _ = held.wait(timeout: .now() + 3); return nil }
        let start = Date()
        links.update([link(nil)], grants: ["/Users/viewer/Downloads"])
        XCTAssertLessThan(Date().timeIntervalSince(start), 1)
        try await wait("the silent alias is offline") { links.cards.first?.state == .offline }
        links.check(link(nil), asked: true)
        XCTAssertEqual(links.cards.first?.state, .checking, "Retry must be seen to do something")
        try await wait("Retry ends") { links.cards.first?.state == .offline }
    }

    /// "/" exists on this Mac, so an answer that looked there again would differ.
    @MainActor
    func testTheCoreSaysWhyALinkDidNotOpen() async throws {
        for (reason, state) in [("denied", LinkCard.State.denied), ("missing", .missing), ("offline", .offline)] {
            let links = LinkedFolders { _, reply in
                reply(LocalCatalogReply(error: "Refused", target: nil, reason: reason))
            }
            links.mounts = { [] }
            links.update([link("/")], grants: ["/Users/viewer/Downloads"])
            try await wait(reason) { links.cards.first?.state == state }
        }
        let links = LinkedFolders { _, reply in reply(LocalCatalogReply(error: "Refused", reason: "unsupported")) }
        links.update([link("/")], grants: ["/Users/viewer/Downloads"])
        try await wait("a link to something else is not shown") { links.cards.isEmpty }
    }

    @MainActor
    func testALinkThatNowLeadsElsewhereIsAskedAgain() async throws {
        let links = LinkedFolders { path, reply in
            if path.hasSuffix("New") { reply(LocalCatalogReply(target: path, directory: true)) }
        }
        links.patience = 60
        links.mounts = { [Self.media] }
        links.update([link("/Volumes/Media/Old")], grants: ["/Users/viewer/Downloads"])
        links.update([link("/Volumes/Media/New")], grants: ["/Users/viewer/Downloads"])
        try await wait("the new target answers") { links.cards.first?.state == .ready }
        XCTAssertEqual(links.cards.first?.target, "/Volumes/Media/New")
        // An alias carries no target. Its own change is what tells.
        XCTAssertNotEqual(link(nil, stamp: 1), link(nil, stamp: 2))
    }

    @MainActor
    private func openFolder(_ links: LinkedFolders, _ answers: @escaping () -> Int) async throws {
        links.mounts = { [Self.media] }
        links.update([link("/Volumes/Media/Films")], grants: ["/Users/viewer/Downloads"])
        try await wait("the card is ready") { links.cards.first?.state == .ready }
        links.open(try XCTUnwrap(links.cards.first))
        XCTAssertEqual(answers(), 1)
    }

    @MainActor
    func testASilentFolderOrVideoIsAskedOnceAndALateAnswerStartsNothing() async throws {
        var asked: [(path: String, reply: (LocalCatalogReply) -> Void)] = []
        var first = true
        let links = LinkedFolders { path, reply in
            if first { first = false; return reply(LocalCatalogReply(target: path, directory: true)) }
            asked.append((path, reply))
        }
        links.patience = 0.1
        try await openFolder(links) { asked.count }
        try await wait("the folder is not connected") { links.problem != nil }
        links.reload()
        links.reload()
        XCTAssertEqual(asked.count, 1, "Retry must not pile up calls that never return")
        let film = "/Volumes/Media/Films/Film.mkv"
        asked[0].reply(LocalCatalogReply(partial: true, target: "/Volumes/Media/Films", directory: true))
        XCTAssertFalse(links.loading)
        XCTAssertTrue(links.partial, "An unread folder must not look empty")

        links.confirm(film) { _ in XCTFail("The user has stopped waiting") }
        links.confirm(film) { _ in XCTFail("The user has stopped waiting") }
        XCTAssertEqual(asked.count, 2)
        try await wait("the film is not connected") { links.problem == LinkedFolders.offlineHelp }
        asked[1].reply(LocalCatalogReply(target: film, directory: false))
    }

    @MainActor
    func testADeletedVideoIsNotCalledDisconnected() async throws {
        let links = LinkedFolders { _, reply in reply(LocalCatalogReply(error: "Gone", reason: "missing")) }
        links.mounts = { [Self.media] }
        links.confirm("/Volumes/Media/Film.mkv") { _ in XCTFail("There is nothing to play") }
        XCTAssertEqual(links.problem, "Gone")
        links.confirm("/Volumes/Elsewhere/Film.mkv") { _ in XCTFail("There is nothing to play") }
        XCTAssertEqual(links.problem, LinkedFolders.offlineHelp)
    }

    @MainActor
    func testSearchAndYearShowResultsOverAnOpenFolder() async throws {
        let catalog = try await fixture()
        catalog.links.open(try XCTUnwrap(catalog.links.cards.first))
        XCTAssertTrue(catalog.browsingLink)
        catalog.query = "clip"
        XCTAssertFalse(catalog.browsingLink)
        XCTAssertEqual(catalog.visibleItems.map(\.filename), ["Clip.mov"])
        catalog.query = ""
        XCTAssertTrue(catalog.browsingLink, "The folder is still open behind the search")
        catalog.year = 2024
        XCTAssertFalse(catalog.browsingLink)
    }

    /// A disk that needs longer than the core waits is listed when it answers,
    /// and the video asked for meanwhile opens, unless the user moved on.
    @MainActor
    func testADiskThatWakesUpLateIsListedAndOpensTheVideoAskedFor() async throws {
        let film = LocalCatalogItem(path: "/Volumes/Disk/Film.mkv", filename: "Film.mkv", title: "Film",
                                    kind: .file, year: nil, lookupTitle: nil)
        var awake = false
        var settled: [() -> Void] = []
        var scans = 0
        let catalog = LocalCatalog(send: { request, reply in
            if request["action"] as? String == "check" {
                return reply(awake ? LocalCatalogReply(available: true) : LocalCatalogReply(error: "Silent", pending: true))
            }
            scans += 1
            var row = film
            row.available = awake
            reply(LocalCatalogReply(folders: [LocalCatalogFolder(path: "/Volumes/Disk", online: false, available: awake,
                                                                 pending: !awake)], items: [row]))
        }, settle: { path, reply in
            XCTAssertEqual(path, "/Volumes/Disk")
            settled.append(reply)
        })
        catalog.setPrivate(false)
        catalog.refresh()
        XCTAssertTrue(try XCTUnwrap(catalog.folderWarning).contains("Waiting for: /Volumes/Disk"))
        catalog.select(catalog.items.first)
        var opened = 0
        catalog.open(try XCTUnwrap(catalog.items.first)) { _ in opened += 1 }
        XCTAssertEqual(opened, 0)
        XCTAssertEqual(settled.count, 1, "One wait per folder")
        awake = true
        settled.removeFirst()()
        XCTAssertEqual(opened, 1)
        try await wait("the folder is listed without Refresh") { catalog.folders.first?.available == true }
        XCTAssertEqual(scans, 2)
        XCTAssertNil(catalog.folderWarning)
        XCTAssertEqual(catalog.selection?.available, true, "The open card stays and follows its disk")

        awake = false
        catalog.open(try XCTUnwrap(catalog.items.first)) { _ in XCTFail("The user moved on") }
        catalog.shelf = .movies
        awake = true
        settled.removeFirst()()
    }

    func testPlacesComeFromTheMountTable() {
        let mounts = [
            LinkPlace.Mount(point: "/", source: "/dev/disk3s1", type: "apfs"),
            LinkPlace.Mount(point: "/Volumes/Films", source: "server:/mnt/tank/films", type: "nfs"),
            LinkPlace.Mount(point: "/Volumes/Share", source: "//viewer@server/share", type: "smbfs"),
            LinkPlace.Mount(point: "/Volumes/USB", source: "/dev/disk5s1", type: "exfat"),
        ]
        func place(_ path: String) -> String {
            let place = LinkPlace.describe(path, mounts: mounts)
            return place.label + (place.connected ? "" : " (away)")
        }
        XCTAssertEqual(place("/Volumes/Films/A"), "tank · NFS")
        XCTAssertEqual(place("/Volumes/Share/A"), "Share · SMB")
        XCTAssertEqual(place("/Volumes/USB"), "USB")
        XCTAssertEqual(place("/Volumes/FilmsBackup/A"), "FilmsBackup (away)")
        XCTAssertEqual(place("/Users/viewer/Films"), "On this Mac")
    }
}
