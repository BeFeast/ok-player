import Foundation
import XCTest
@testable import OKPlayerShell

final class SavedPlaylistQueueTests: XCTestCase {
    private let page = "https://www.youtube.com/playlist?list=PLmix"
    private let video = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=fixture0001")
    private let profile = String(repeating: "ab", count: 32)

    private func pin(_ name: String) -> SavedPlaylistEntry {
        SavedPlaylistEntry(label: name, source: .jellyfin(profile: profile, item: UUID(), edition: "original"))
    }

    func testEditedQueueKeepsRepeatedRowsAndSeparateJellyfinTailWithoutSavingGrants() throws {
        let file = MediaSource(kind: .local, location: "/Music/Song.flac")
        let clip = PlaylistEntry(source: video, title: "Opening")
        let transient = MediaSource(kind: .url, location: "okpjellyfin://ephemeral/Jellyfin.mkv")
        var current = PlaylistState(originalUrl: page, items: [
            clip, PlaylistEntry(source: file, title: "Song"), PlaylistEntry(source: transient, title: "Jellyfin"),
            clip, PlaylistEntry(source: MediaSource(kind: .url, location: "okpjellyfin://added/Jellyfin.mkv"), title: "Finale")
        ], currentIndex: 2, shuffle: true)
        let concert = pin("Concert"), tail = pin("Finale")
        let captured = try SavedPlaylistQueue(playlist: current, jellyfin: [concert, tail])
        current.items.removeAll()
        XCTAssertEqual(captured.originalURL, page)
        XCTAssertEqual(captured.entries.map(\.label), ["Opening", "Song", "Concert", "Opening", "Finale"])
        XCTAssertEqual(captured.entries[2], concert)
        XCTAssertEqual(captured.entries[4], tail)
        XCTAssertEqual(captured.entries[0], captured.entries[3])
        let copy = SavedPlaylist(id: UUID(), label: "Set", content: .snapshot(entries: captured.entries))
        let saved = String(decoding: try JSONEncoder().encode(copy), as: UTF8.self)
        XCTAssertFalse(saved.contains("ephemeral"))
        let fresh = ["okpjellyfin://new/Jellyfin.mkv", "okpjellyfin://another/Jellyfin.mov"]
        let command = try SavedPlaylistQueue.command(copy, at: 3, streams: fresh)
        XCTAssertEqual(command, .playlist(action: .openSaved(sources: [
            video, file, MediaSource(kind: .url, location: fresh[0]), video, MediaSource(kind: .url, location: fresh[1])
        ], index: 3, youtubeTitles: ["Opening", nil, nil, "Opening", nil])))
        let original = SavedPlaylist(id: UUID(), label: "Original", content: .original(url: page))
        XCTAssertEqual(try SavedPlaylistQueue.command(original, at: 0, streams: []),
                       .open(source: MediaSource(kind: .url, location: page)))
        XCTAssertThrowsError(try SavedPlaylistQueue.command(original, at: 1, streams: []))
    }

    func testOmittedJellyfinStreamKeepsLaterPinInOrder() throws {
        let omitted = PlaylistEntry(source: MediaSource(kind: .url, location: "okpjellyfin://pending/Unavailable"),
                                    title: "Pending")
        let file = PlaylistEntry(source: MediaSource(kind: .local, location: "/Music/Song.flac"), title: "Song")
        let kept = PlaylistEntry(source: MediaSource(kind: .url, location: "okpjellyfin://kept/Music.flac"),
                                 title: "Concert")
        let queue = PlaylistState(items: [omitted, file, kept])
        let concert = pin("Concert")
        let captured = try SavedPlaylistQueue(playlist: queue, jellyfin: [concert], omitted: [0])
        XCTAssertEqual(captured.entries.map(\.label), ["Song", "Concert"])
        XCTAssertEqual(captured.entries.last, concert)
        XCTAssertEqual(captured.saveNotice, "Saved to Playlists. 1 song omitted because Jellyfin has not checked it yet.")
        XCTAssertThrowsError(try SavedPlaylistQueue(playlist: queue, jellyfin: [concert], omitted: [2]))
    }

    func testQueueOfUncheckedSongsCannotBeSaved() {
        let song = PlaylistEntry(source: MediaSource(kind: .url, location: "okpjellyfin://pending/Unavailable"),
                                 title: "Pending")
        XCTAssertThrowsError(try SavedPlaylistQueue(playlist: PlaylistState(items: [song]), jellyfin: [], omitted: [0])) {
            XCTAssertEqual($0.localizedDescription, "No songs can be saved from this queue because Jellyfin has not checked them yet.")
        }
    }

    func testAlbumCopyPreservesEditedMusicQueueAndRejectsBrokenOrIncompleteMappings() throws {
        let end = pin("End"), first = pin("First")
        let album = try SavedPlaylistQueue(album: "Encore", tracks: [end, first, end])
        XCTAssertEqual(album.entries, [end, first, end])
        XCTAssertEqual(album.suggestedName, "Encore")
        XCTAssertNil(album.originalURL)
        let copy = SavedPlaylist(id: UUID(), label: "Copy", content: .snapshot(entries: album.entries))
        for invalid in [[], ["okpjellyfin://a"], ["https://example.org/invalid", "okpjellyfin://b", "okpjellyfin://a"]] {
            XCTAssertThrowsError(try SavedPlaylistQueue.command(copy, at: 0, streams: invalid))
        }
        let ready = ["okpjellyfin://a", "okpjellyfin://b", "okpjellyfin://a"]
        XCTAssertThrowsError(try SavedPlaylistQueue.command(copy, at: 3, streams: ready))
        XCTAssertThrowsError(try SavedPlaylistQueue.command(copy, at: 1, streams: ready + ready))
    }

    func testTemporaryURLsMissingPinsAndUnfinishedScansCannotCreatePartialCopies() throws {
        let clip = PlaylistEntry(source: video, title: "Opening")
        for url in ["https://cdn.example.org/video?sig=private", "okpjellyfin://expired/Jellyfin.mkv",
                    "https://youtube.com.example.org/watch?v=fixture0001", "https://guest@youtube.com/watch?v=fixture0001"] {
            let row = PlaylistEntry(source: MediaSource(kind: .url, location: url), title: "Unsupported")
            XCTAssertThrowsError(try SavedPlaylistQueue(playlist: PlaylistState(items: [clip, row]), jellyfin: []))
        }
        XCTAssertThrowsError(try SavedPlaylistQueue(playlist: PlaylistState(items: [clip], scanning: true), jellyfin: []))
        XCTAssertThrowsError(try SavedPlaylistQueue(playlist: PlaylistState(), jellyfin: []))
    }

    @MainActor
    func testSavedPlaylistShowsTheAccountRefusal() async throws {
        let reason = "Outside the allowed hours."
        let library = JellyfinLibrary { [profile] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(viewing: true, playlistProfile: profile))
            case "prepareplaylist": reply(JellyfinReply(error: reason, policyRefusal: true))
            default: break
            }
        }
        library.connect(password: "fixture")
        do {
            _ = try await library.playlistRequest(["action": "prepareplaylist"])
            XCTFail("The account is outside its hours")
        } catch {
            XCTAssertEqual(error.localizedDescription, reason)
        }
    }

    @MainActor
    func testTitleOfAnotherProfileRefusesTheSaveWithItsReason() async throws {
        let library = JellyfinLibrary { [profile] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(viewing: true, playlistProfile: profile))
            case "captureplaylist": reply(JellyfinReply(error: "Refused", otherProfile: true))
            default: break
            }
        }
        library.connect(password: "fixture")
        do {
            _ = try await library.playlistRequest(["action": "captureplaylist", "streams": [String]()])
            XCTFail("Another profile's title was saved")
        } catch {
            XCTAssertEqual(error as? SavedPlaylistQueue.Failure, .otherProfile)
        }
    }

    @MainActor
    func testChangingProfileWhileCapturingRejectsLateReplyAndBlocksPrivateRequests() async throws {
        var pending: ((JellyfinReply) -> Void)?
        var captures = 0
        let library = JellyfinLibrary { [profile] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(viewing: true, playlistProfile: profile))
            case "captureplaylist": captures += 1; pending = reply
            default: break
            }
        }
        library.connect(password: "fixture")
        XCTAssertEqual(library.playlistProfile, profile)
        let task = Task { @MainActor in
            try await library.playlistRequest(["action": "captureplaylist", "streams": [String]()])
        }
        for _ in 0..<100 where pending == nil { await Task.yield() }
        let complete = try XCTUnwrap(pending)
        library.signOut()
        XCTAssertNil(library.playlistProfile)
        complete(JellyfinReply(playlistEntries: [pin("Earlier profile")]))
        do {
            _ = try await task.value
            XCTFail("A previous profile supplied a playlist")
        } catch is CancellationError {}
        library.observePlayback(SessionSnapshot(), privateSession: true)
        do {
            _ = try await library.playlistRequest(["action": "captureplaylist", "streams": [String]()])
            XCTFail("Private Session attempted a capture")
        } catch {
            XCTAssertEqual(error as? SavedPlaylistQueue.Failure, .jellyfin)
        }
        XCTAssertEqual(captures, 1)
    }
}
