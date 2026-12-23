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
