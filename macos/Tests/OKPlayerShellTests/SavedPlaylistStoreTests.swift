import Foundation
import XCTest
@testable import OKPlayerShell

final class SavedPlaylistStoreTests: XCTestCase {
    private func fixture() throws -> URL {
        let files = FileManager.default
        let folder = try files.url(for: .itemReplacementDirectory, in: .userDomainMask,
                                   appropriateFor: files.temporaryDirectory, create: true)
        addTeardownBlock { try FileManager.default.removeItem(at: folder) }
        return folder
    }

    private func expect(_ failure: SavedPlaylistStore.Failure, _ operation: () async throws -> Void) async {
        do {
            try await operation()
            XCTFail("The library accepted a rejected operation")
        } catch {
            XCTAssertEqual(error as? SavedPlaylistStore.Failure, failure)
        }
    }

    func testOriginalAndEditedQueueSurviveRelaunchAsDifferentPlaylists() async throws {
        let root = try fixture()
        let profile = root.appendingPathComponent("Profile")
        let library = SavedPlaylistStore(configDirectory: profile)
        let empty = try await library.load()
        XCTAssertTrue(empty.isEmpty)
        XCTAssertFalse(FileManager.default.fileExists(atPath: profile.path))

        let link = try await library.saveOriginal(label: "Live",
            url: "https://music.youtube.com/playlist?list=PLmix&si=discard")
        let track = SavedPlaylistEntry(label: "Été", source: .local(path: root.appendingPathComponent("Été.flac").path))
        let video = SavedPlaylistEntry(label: "Video", source: .youtube(url: "https://www.youtube.com/watch?v=fixture0001"))
        let concert = SavedPlaylistEntry(label: "Concert", source: .jellyfin(
            profile: String(repeating: "ab", count: 32), item: UUID(), edition: "concert-v2"))
        var queue = [video, track, concert, video]
        let copy = try await library.saveSnapshot(label: "Live", entries: queue)
        XCTAssertNotEqual(copy, link)
        queue.removeFirst()

        let reopened = SavedPlaylistStore(configDirectory: profile)
        let saved = try await reopened.load()
        XCTAssertEqual(saved, [
            SavedPlaylist(id: link, label: "Live", content: .original(url: "https://www.youtube.com/playlist?list=PLmix")),
            SavedPlaylist(id: copy, label: "Live", content: .snapshot(entries: [video, track, concert, video]))
        ])
        let other = try await SavedPlaylistStore(configDirectory: root.appendingPathComponent("Another")).load()
        XCTAssertTrue(other.isEmpty)

        await expect(.invalidInput) { try await reopened.replaceSnapshot(id: link, entries: queue) }
        try await reopened.replaceSnapshot(id: copy, entries: queue)
        let edited = try await library.load()
        XCTAssertEqual(edited, [saved[0], SavedPlaylist(id: copy, label: "Live", content: .snapshot(entries: queue))])

        try await library.remove(id: link)
        await expect(.missing) { try await reopened.remove(id: link) }
        let remaining = try await reopened.load()
        XCTAssertEqual(remaining.map(\.id), [copy])
    }

    func testInvalidSourcesOrCorruptFileCannotReplaceTheLibrary() async throws {
        let directory = try fixture()
        let store = SavedPlaylistStore(configDirectory: directory)
        let file = directory.appendingPathComponent("playlists.json")
        let link = try await store.saveOriginal(label: "Original", url: "https://www.youtube.com/playlist?list=PLmix")
        let before = try Data(contentsOf: file)
        await expect(.invalidInput) {
            try await store.saveSnapshot(label: "Unsafe", entries: [
                SavedPlaylistEntry(label: "Movie", source: .youtube(url: "https://cdn.example/segment?sig=private"))
            ])
        }
        XCTAssertEqual(try Data(contentsOf: file), before)
        let damaged = Data("{".utf8)
        try damaged.write(to: file)
        await expect(.invalidData) { _ = try await store.load() }
        await expect(.invalidData) { try await store.remove(id: link) }
        XCTAssertEqual(try Data(contentsOf: file), damaged)
    }

    func testPreviewRejectsNonPlaylistPagesWithoutConsultingTheResolver() async throws {
        let root = try fixture()
        await expect(.invalidInput) {
            _ = try await SavedPlaylistStore.previewOriginal(
                url: "https://www.youtube.com/watch?v=fixture0001&list=PLmix", dataDirectory: root)
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: root.appendingPathComponent("playlists.json").path))
    }
}
