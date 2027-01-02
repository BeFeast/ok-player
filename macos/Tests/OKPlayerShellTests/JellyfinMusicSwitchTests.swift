import XCTest
@testable import OKPlayerShell

/// Keep authorization and directory lookup in the real library. The decoder
/// double lets each test choose when the serial worker acknowledges a command.
final class JellyfinMusicSwitchTests: XCTestCase {
    private final class Decoder: MusicResuming {
        var frozen: MusicSnapshot?
        var failOpen = false
        var stallOpen = false
        var openingPolls = 0
        private var opening: Int?
        var returns: [(Int, Int, Double)] = []

        func freeze() -> MusicFreeze { .reply(frozen) }

        func openPaused(_ stream: String, index: Int, count: Int, position: Double, volume: Double) {
            opening = index
            returns.append((index, count, position))
        }

        var starts: [Int] = []
        var openingLevels: [Double] = []
        var stops = 0
        var commands: [[String: Any]] = []
        var replies: [(MusicSnapshot?) -> Void] = []
        var grants: [(String, (JellyfinReply) -> Void)] = []
        var discarded: [String] = []

        func discard(_ stream: String) { discarded.append(stream) }

        func open(_ stream: String, index: Int, count: Int, silent: Bool, volume: Double) {
            starts.append(index)
            openingLevels.append(volume)
        }

        func stop(_ completion: @escaping () -> Void) {
            stops += 1
            opening = nil
            completion()
        }

        func send(_ command: [String: Any], reply: @escaping (MusicSnapshot?) -> Void) {
            if let index = opening {
                openingPolls += 1
                if stallOpen {
                    reply(MusicSnapshot(index: index, next: nil, position: nil, paused: true,
                                        failed: false, finished: false, codec: nil))
                    return
                }
                opening = nil
                reply(failOpen ? nil : MusicSnapshot(index: index, next: nil, position: returns.last?.2,
                                                      paused: true, failed: false, finished: false, codec: "flac"))
                return
            }
            commands.append(command)
            replies.append(reply)
        }

        func answer(index: Int = 0, time: Double = 37, paused: Bool = false,
                    order: [Int]? = nil, next: Int? = nil, broken: String? = nil) throws {
            let reply = try XCTUnwrap(replies.first)
            replies.removeFirst()
            reply(MusicSnapshot(index: index, next: next, position: time, paused: paused, failed: false,
                                finished: false, codec: "flac", prepared: nil, order: order, broken: broken))
        }

        func allow(_ id: String) throws {
            let pending = try XCTUnwrap(grants.first)
            XCTAssertEqual(pending.0, id)
            grants.removeFirst()
            pending.1(JellyfinReply(stream: "okpjellyfin://test/Music.flac"))
        }
    }

    private func node(_ id: String, kind: String) throws -> JellyfinNode {
        var row: [String: Any] = ["id": id, "title": id, "kind": kind, "folder": kind != "Audio"]
        if kind == "CollectionFolder" { row["collection"] = "music" }
        return try JSONDecoder().decode(JellyfinNode.self, from: JSONSerialization.data(withJSONObject: row))
    }

    private func playing(_ decoder: Decoder, pause: MusicPrimaryPause = .paused) throws -> JellyfinLibrary {
        let grid = try node("studio", kind: "CollectionFolder")
        let album = try node("record", kind: "MusicAlbum")
        let songs = try ["one", "two", "three"].map { try node($0, kind: "Audio") }
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Listener"))
            case "visibility": reply(JellyfinReply(libraries: [grid]))
            case "resume", "recent", "history": reply(JellyfinReply(items: []))
            case "children":
                reply(JellyfinReply(entries: request["parent"] as? String == grid.id ? [album] : songs))
            case "playmusic": decoder.grants.append((request["id"] as? String ?? "", reply))
            case "logout": reply(JellyfinReply())
            default: XCTFail("Unexpected album request")
            }
        }
        library.musicSession.decoder = decoder
        library.musicSession.suspendPlayer = { pause }
        library.username = "Listener"
        library.connect(password: "fixture")
        library.openLibrary(grid)
        library.openAlbum(album)
        library.playMusic(album, from: songs[0])
        try decoder.allow("one")
        return library
    }

    @MainActor
    func testPrivateMusicRestoresTheDecodersEditedOrderAndPositionTwice() throws {
        try musicReturn(relaunch: false)
    }

    @MainActor
    func testMusicReturnsAfterQuittingInPrivateWithFreshLibraryGrants() throws {
        try musicReturn(relaunch: true)
    }

    @MainActor
    func testClearHistoryDuringAlbumAuthorizationRejectsTheLateGrant() throws {
        try musicReturn(relaunch: false, clear: true)
    }

    @MainActor
    func testPrivateEntryPreservesTheLastEditedQueueWhileDecoderIsBusyForThreeSeconds() throws {
        try musicReturn(relaunch: false, busy: true)
    }

    @MainActor
    func testNormalQuitRestoresTheAlbumPaused() throws {
        try musicReturn(relaunch: true, normalQuit: true)
    }

    @MainActor
    func testPrivateReturnSkipsMissingPredecessorAndPreservesSongOrderAndPosition() throws {
        try musicReturn(relaunch: false, missing: .predecessor)
    }

    @MainActor
    func testNormalQuitMissingCurrentSongClearsResumeWithoutRequestingAnotherStream() throws {
        try musicReturn(relaunch: true, normalQuit: true, missing: .current)
    }

    @MainActor
    func testAlbumRecoveryProblemSurvivesListRefreshAfterAlbumReply() throws {
        try musicReturn(relaunch: true, normalQuit: true, missing: .current)
    }

    @MainActor
    func testAlbumRecoveryProblemAppearsWhenAlbumRepliesAfterListRefresh() throws {
        try musicReturn(relaunch: true, normalQuit: true, missing: .current, delayAlbumReply: true)
    }

    @MainActor
    func testUserSearchClearsAlbumRecoveryProblem() throws {
        try musicReturn(relaunch: true, normalQuit: true, missing: .current, userSearch: true)
    }

    private enum MissingSong { case predecessor, current }

    @MainActor
    private func recoveryLibrary(_ client: SessionClient, folder: URL, ids: [String], decoder: Decoder,
                                 profile: @escaping () -> String?, removedID: @escaping () -> String? = { nil },
                                 replyToAlbum: @escaping (@escaping () -> Void) -> Void = { $0() },
                                 onListRequest: @escaping () -> Void = {}) throws -> JellyfinLibrary {
        let root = try node(ids[0], kind: "CollectionFolder")
        let album = try node(ids[1], kind: "MusicAlbum")
        let otherAlbum = try node(String(repeating: "6", count: 32), kind: "MusicAlbum")
        let otherSong = try node(String(repeating: "7", count: 32), kind: "Audio")
        let songs = try ids.dropFirst(2).map { try node($0, kind: "Audio") }
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(profile() == nil ? JellyfinReply(error: "Denied") : JellyfinReply(user: "Listener"))
            case "visibility":
                let guest = request["private_session"] as? Bool == true
                reply(JellyfinReply(libraries: [root], viewing: !guest, playlistProfile: guest ? nil : profile()))
            case "children":
                switch request["parent"] as? String {
                case root.id: reply(JellyfinReply(entries: [album, otherAlbum]))
                case otherAlbum.id: reply(JellyfinReply(entries: [otherSong]))
                default:
                    let removed = removedID()
                    let available = songs.filter { $0.id != removed }
                    replyToAlbum { reply(JellyfinReply(entries: available)) }
                }
            case "resume", "search":
                onListRequest()
                reply(JellyfinReply(items: []))
            case "playmusic": decoder.grants.append((request["id"] as? String ?? "", reply))
            default: reply(JellyfinReply(items: []))
            }
        }
        library.musicSession.decoder = decoder
        library.connectMusicRecovery(client)
        library.configureHistory(directory: folder)
        library.username = "Listener"
        return library
    }

    private enum RecoveryCase {
        case openBeforeLogin, closeAndRelaunch, parkedVideo, expired, switched, failedFront, failedParked, timedOut
    }

    @MainActor
    func testFilmBeforeSignInForgetsFrontAlbum() throws { try recover(.openBeforeLogin) }

    @MainActor
    func testFilmClosedBeforeRelaunchLeavesNoFrontAlbum() throws { try recover(.closeAndRelaunch) }

    @MainActor
    func testWaitingVideoAndParkedAlbumReturnTogether() throws { try recover(.parkedVideo) }

    @MainActor
    func testExpiredSignInAndFailedLoginKeepAlbumForSameProfile() throws { try recover(.expired) }

    @MainActor
    func testSuccessfulProfileSwitchDeletesAlbumBeforeReturningToFirstProfile() throws { try recover(.switched) }

    @MainActor
    func testFailedOpenPausedKeepsFrontAlbum() throws { try recover(.failedFront) }

    @MainActor
    func testFailedOpenPausedKeepsParkedAlbum() throws { try recover(.failedParked) }

    @MainActor
    func testUnreadyAlbumTimesOutWithoutLosingItsCheckpointOrBlockingAnotherStart() throws {
        try recover(.timedOut)
    }

    @MainActor
    private func recover(_ scenario: RecoveryCase) throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let config = SessionConfig(app: AppIdentity(name: "OK Player", platform: .macos),
                                   dataDir: folder.appendingPathComponent("data").path, configDir: folder.path,
                                   cacheDir: folder.appendingPathComponent("cache").path, hwdec: "no",
                                   mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")])
        let decoder = Decoder()
        let ids = (1...5).map { String(repeating: String($0), count: 32) }
        let first = String(repeating: "a", count: 64)
        var profile: String? = first
        let parked = scenario == .parkedVideo || scenario == .failedParked
        let album = AlbumReturn(profile: first, path: Array(ids.prefix(2)), songs: Array(ids.suffix(3)),
                                index: 1, position: 37, parked: parked, canReturn: false)
        let file = folder.appendingPathComponent("album-resume.json")
        try JSONEncoder().encode(album).write(to: file)
        if scenario == .parkedVideo {
            let video = #"{"version":2,"paths":[{"youtube_id":"SameVideo01"}],"index":0,"position":37,"playback":{"repeat":"off","auto_advance":true,"order":[]}}"#
            try Data(video.utf8).write(to: folder.appendingPathComponent("queue-resume-youtube.json"))
        }
        var client = try SessionClient(config: config)
        defer { client.close() }
        func makeLibrary() throws -> JellyfinLibrary {
            try recoveryLibrary(client, folder: folder, ids: ids, decoder: decoder, profile: { profile })
        }
        var library = try makeLibrary()
        if scenario == .openBeforeLogin || scenario == .closeAndRelaunch {
            library.leaveFrontAlbum()
            if scenario == .closeAndRelaunch {
                library.leaveFrontAlbum()
                client.dispatch(.close)
                client.dispatch(.closeForQuit())
                client.close()
                client = try SessionClient(config: config)
                library = try makeLibrary()
            }
            library.connect(password: "fixture")
            XCTAssertTrue(decoder.grants.isEmpty)
            XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
            return
        }
        if scenario == .parkedVideo {
            client.dispatch(.restoreQueue)
            let deadline = Date().addingTimeInterval(3)
            while client.store.playlist.waiting == nil && Date() < deadline {
                client.drainEvents()
                Thread.sleep(forTimeInterval: 0.01)
            }
            XCTAssertNotNil(client.store.playlist.waiting)
        }
        library.connect(password: "fixture")
        if scenario == .expired || scenario == .switched {
            let grant = try XCTUnwrap(decoder.grants.first)
            decoder.grants.removeFirst()
            grant.1(JellyfinReply(error: "Unauthorized", expired: true))
            XCTAssertNil(library.user)
            XCTAssertTrue(FileManager.default.fileExists(atPath: file.path))
            profile = nil
            library.connect(password: "wrong")
            XCTAssertTrue(FileManager.default.fileExists(atPath: file.path))
            if scenario == .switched {
                profile = String(repeating: "b", count: 64)
                library.connect(password: "fixture")
                XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
            }
            profile = first
            library.connect(password: "fixture")
            if scenario == .switched {
                XCTAssertNil(library.pendingAlbum())
                XCTAssertTrue(decoder.grants.isEmpty)
                return
            }
        }
        if parked {
            library.leaveFrontAlbum()
            library.dismiss()
        }
        decoder.failOpen = scenario == .failedFront || scenario == .failedParked
        var expireOpen: (() -> Void)?
        if scenario == .timedOut {
            decoder.stallOpen = true
            library.musicSession.scheduleOpenTimeout = { expireOpen = $0 }
        }
        try decoder.allow(ids[3])
        XCTAssertEqual(decoder.returns.count, 1)
        if scenario == .timedOut {
            XCTAssertEqual(decoder.openingPolls, 1)
            XCTAssertNil(library.musicTrack)
            try XCTUnwrap(expireOpen)()
            XCTAssertEqual(decoder.stops, 1)
            XCTAssertNil(library.musicSession.playing)
            XCTAssertEqual(library.pendingAlbum(), album)
            XCTAssertEqual(try JSONDecoder().decode(AlbumReturn.self, from: Data(contentsOf: file)), album)

            library.openLibrary(try XCTUnwrap(library.libraries.first))
            let next = try XCTUnwrap(library.musicGrid?.entries.first { $0.id != ids[1] })
            library.playMusic(next, from: nil)
            try decoder.allow(String(repeating: "7", count: 32))
            XCTAssertEqual(decoder.starts, [0])
            XCTAssertEqual(library.musicAlbum?.id, next.id)

            // Give the old retry time to run without issuing another state request.
            let commands = decoder.commands.count
            RunLoop.main.run(until: Date().addingTimeInterval(0.25))
            XCTAssertEqual(decoder.openingPolls, 1)
            XCTAssertEqual(decoder.commands.count, commands)
        } else if decoder.failOpen {
            XCTAssertNil(library.musicTrack)
            XCTAssertNil(library.parkedMusicTrack)
            XCTAssertEqual(try JSONDecoder().decode(AlbumReturn.self, from: Data(contentsOf: file)), album)
        } else {
            if parked { library.leaveFrontAlbum() }
            XCTAssertEqual((parked ? library.parkedMusicTrack : library.musicTrack)?.id, ids[3])
            XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        }
    }

    @MainActor
    private func musicReturn(relaunch: Bool, clear: Bool = false, busy: Bool = false,
                             normalQuit: Bool = false, missing: MissingSong? = nil,
                             delayAlbumReply: Bool = false, userSearch: Bool = false) throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let config = SessionConfig(app: AppIdentity(name: "OK Player", platform: .macos),
                                   dataDir: folder.appendingPathComponent("data").path, configDir: folder.path,
                                   cacheDir: folder.appendingPathComponent("cache").path, hwdec: "no",
                                   mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")])
        let decoder = Decoder()
        let ids = (1...5).map { String(repeating: String($0), count: 32) }
        let profile = String(repeating: "a", count: 64)
        var removedID: String?
        var pendingAlbumReply: (() -> Void)?
        var listRequests = 0
        var told: [String] = []
        func signedIn(_ client: SessionClient) throws -> JellyfinLibrary {
            let library = try recoveryLibrary(client, folder: folder, ids: ids, decoder: decoder,
                                              profile: { profile }, removedID: { removedID },
                                              replyToAlbum: { answer in
                if delayAlbumReply && removedID != nil {
                    pendingAlbumReply = answer
                } else {
                    answer()
                }
            }, onListRequest: { listRequests += 1 })
            library.queueChanged = { told.append($0) }
            library.connect(password: "fixture")
            return library
        }
        var client = try SessionClient(config: config)
        defer { client.close() }
        var library = try signedIn(client)
        library.openLibrary(try XCTUnwrap(library.libraries.first))
        let album = try XCTUnwrap(library.musicGrid?.entries.first)
        library.playMusic(album, from: nil)
        try decoder.allow(ids[2])
        XCTAssertEqual(library.musicTrack?.id, ids[2])
        for round in 0..<2 {
            // The worker advanced and edited the queue since the last UI poll.
            decoder.frozen = MusicSnapshot(index: round == 0 ? 2 : 1, next: nil, position: 17.25,
                                           paused: true, failed: false, finished: false, codec: "flac",
                                           order: round == 0 ? [1, 2, 0] : [0, 1, 2])
            if normalQuit {
                XCTAssertTrue(library.parkMusic())
            } else {
                if busy && round == 0 {
                    // The last poll acknowledged an edit and a track change before the stall.
                    try decoder.answer(index: 2, time: 17.25, order: [1, 2, 0])
                    let worker = DispatchQueue(label: "test.busy.album")
                    let started = DispatchSemaphore(value: 0)
                    worker.async {
                        started.signal()
                        Thread.sleep(forTimeInterval: 3)
                    }
                    XCTAssertEqual(started.wait(timeout: .now() + 1), .success)
                    library.musicSession.decoder = MusicDecoder(worker: worker)
                }
                let start = ProcessInfo.processInfo.systemUptime
                client.dispatch(.history(action: .setPrivate(enabled: true)))
                library.observePlayback(client.store.snapshot, privateSession: true)
                if busy && round == 0 {
                    XCTAssertLessThan(ProcessInfo.processInfo.systemUptime - start, 0.5)
                    library.musicSession.decoder = decoder
                }
                XCTAssertTrue(library.musicQueue.isEmpty)
                XCTAssertNil(library.musicTrack)
                XCTAssertNil(library.pendingAlbum())
            }
            if let missing { removedID = missing == .current ? ids[4] : ids[3] }
            let listRequestsBeforeReturn = listRequests
            if relaunch {
                client.dispatch(.closeForQuit())
                client.close()
                client = try SessionClient(config: config)
                library = try signedIn(client)
            } else {
                client.dispatch(.history(action: .setPrivate(enabled: false)))
                library.observePlayback(client.store.snapshot, privateSession: false)
            }
            if missing == .current {
                XCTAssertGreaterThan(listRequests, listRequestsBeforeReturn)
                if delayAlbumReply {
                    XCTAssertNil(library.problem)
                    try XCTUnwrap(pendingAlbumReply)()
                    pendingAlbumReply = nil
                }
                XCTAssertTrue(decoder.grants.isEmpty)
                XCTAssertTrue(decoder.returns.isEmpty)
                XCTAssertTrue(library.musicQueue.isEmpty)
                XCTAssertNil(library.musicTrack)
                XCTAssertNil(library.pendingAlbum())
                XCTAssertEqual(library.problem, "The saved song is no longer available in this album.")
                XCTAssertEqual(told, ["The saved song is no longer available in this album."], "said on any page")
                if userSearch {
                    let listRequestsBeforeSearch = listRequests
                    library.query = "another album"
                    library.search()
                    XCTAssertGreaterThan(listRequests, listRequestsBeforeSearch)
                    XCTAssertEqual(library.searchTerm, "another album")
                    XCTAssertNil(library.problem)
                }
                return
            }
            if clear {
                client.dispatch(.history(action: .clear))
                try decoder.allow(ids[4])
                XCTAssertNil(library.musicTrack)
                XCTAssertTrue(decoder.returns.isEmpty)
                XCTAssertEqual(decoder.discarded.count, 1)
                return
            }
            try decoder.allow(ids[4])
            let expected = missing == .predecessor ? [ids[4], ids[2]] : [ids[3], ids[4], ids[2]]
            XCTAssertEqual(library.musicQueue.map(\.id), expected)
            XCTAssertEqual(library.musicTrack?.id, ids[4])
            XCTAssertTrue(library.musicPaused)
            XCTAssertEqual(library.musicPosition, 17.25)
            XCTAssertEqual(decoder.returns.last?.0, missing == .predecessor ? 0 : 1)
            XCTAssertEqual(decoder.returns.last?.1, expected.count)
            XCTAssertEqual(decoder.returns.last?.2, 17.25)
            XCTAssertNil(library.pendingAlbum())
            XCTAssertEqual(told.count, missing == nil ? 0 : 1, "a queue that came back shorter says so")
            if missing != nil { return }
        }
    }

    /// #1762: the connection is lost in the middle of a song.
    func testASongThatBrokeOffStaysAndGoesOnWithANewStream() throws {
        let decoder = Decoder()
        let library = try playing(decoder)
        let reason = "The connection was lost before the end of the song."
        try decoder.answer(time: 41, next: 1)
        XCTAssertNil(library.musicBreak)
        // The next song cannot be prepared any more either, and one message is enough.
        XCTAssertEqual(decoder.grants.first?.0, "two")
        decoder.grants.removeFirst().1(JellyfinReply(error: "Could not reach Jellyfin."))
        XCTAssertNotNil(library.musicError)
        func breaks() throws {
            library.musicSession.command(["op": "state"], library: library)
            while decoder.replies.count > 1 { decoder.replies.removeFirst() }
            try decoder.answer(time: 42, paused: true, broken: reason)
        }
        try breaks()
        XCTAssertEqual(library.musicBreak, reason)
        XCTAssertNil(library.musicError)
        XCTAssertEqual(library.musicTrack?.id, "one")
        XCTAssertEqual(library.musicPosition, 42)
        XCTAssertTrue(library.musicPaused)

        // The server is still away: it says so, and Retry stays.
        library.retryMusic()
        library.retryMusic()
        XCTAssertEqual(decoder.grants.map(\.0), ["one"], "asked once")
        XCTAssertTrue(library.musicSession.retrying)
        decoder.grants.removeFirst().1(JellyfinReply(error: "Could not reach Jellyfin."))
        XCTAssertEqual(library.musicBreak, "Could not reach Jellyfin.")
        XCTAssertFalse(library.musicSession.retrying)
        try breaks()
        XCTAssertEqual(library.musicBreak, "Could not reach Jellyfin.")

        // Play is Retry now, whoever presses it, and Pause has nothing to pause.
        let sent = decoder.commands.count
        XCTAssertEqual(library.runMusicTransport(.session(.setPaused(paused: true))), .applied)
        XCTAssertTrue(decoder.grants.isEmpty)
        for play in [Command.togglePause, .setPaused(paused: false)] {
            XCTAssertEqual(library.runMusicTransport(.session(play)), .applied)
            XCTAssertEqual(decoder.grants.map(\.0), ["one"])
            decoder.grants.removeFirst().1(JellyfinReply(error: "Could not reach Jellyfin."))
        }
        XCTAssertEqual(decoder.commands.count, sent, "nothing was sent to a song that is not open")
        library.toggleMusic()
        try decoder.allow("one")
        XCTAssertEqual(decoder.commands.last?["op"] as? String, "retry")
        XCTAssertEqual(decoder.commands.last?["stream"] as? String, "okpjellyfin://test/Music.flac")
        try decoder.answer(time: 42, next: 1)
        XCTAssertNil(library.musicBreak)
        XCTAssertFalse(library.musicPaused)
        XCTAssertEqual(decoder.starts, [0], "the album was not opened anew")
        // The next song is asked for once more.
        XCTAssertEqual(decoder.grants.map(\.0), ["two"])
    }

    /// The listener goes to the film while Retry waits for the server, and comes back.
    func testRetryWorksAgainAfterAVisitToTheFilm() throws {
        for late in [false, true] {
            let decoder = Decoder()
            let library = try playing(decoder)
            try decoder.answer(time: 42, paused: true, broken: "Lost.")
            library.retryMusic()
            XCTAssertTrue(library.musicSession.retrying)
            library.returnToPlaylist()
            try decoder.answer(time: 42, paused: true, broken: "Lost.")
            XCTAssertNil(library.musicTrack)
            XCTAssertNotNil(library.parkedMusicTrack)
            let answer = decoder.grants.removeFirst().1
            let grant = JellyfinReply(stream: "okpjellyfin://late/Music.flac")
            if !late { answer(grant) }
            library.resumeMusic()
            try decoder.answer(time: 42, paused: true, broken: "Lost.")
            XCTAssertEqual(library.musicBreak, "Lost.")
            XCTAssertFalse(library.musicSession.retrying)
            library.toggleMusic()
            XCTAssertEqual(decoder.grants.map(\.0), ["one"])
            if late {
                answer(grant)
                XCTAssertTrue(library.musicSession.retrying, "the second one still waits")
            }
            XCTAssertEqual(decoder.discarded, ["okpjellyfin://late/Music.flac"])
            XCTAssertFalse(decoder.commands.contains { $0["op"] as? String == "retry" })
            try decoder.allow("one")
            XCTAssertEqual(decoder.commands.last?["op"] as? String, "retry")
            XCTAssertEqual(decoder.commands.last?["stream"] as? String, "okpjellyfin://test/Music.flac")
        }
    }

    /// The server refuses another song while the reason of the break is shown.
    func testTheRefusalOfAnotherSongStaysBesideTheBreak() throws {
        let decoder = Decoder()
        let library = try playing(decoder)
        try decoder.answer(time: 42, paused: true, broken: "Lost.")
        library.stepMusic(1)
        decoder.grants.removeFirst().1(JellyfinReply(error: "Refused."))
        XCTAssertEqual(library.musicError, "Refused.")
        for _ in 0..<3 {
            library.musicSession.command(["op": "state"], library: library)
            try decoder.answer(time: 42, paused: true, broken: "Lost.")
            XCTAssertEqual(library.musicError, "Refused.")
            XCTAssertEqual(library.musicBreak, "Lost.")
        }
    }

    func testAStreamThatWaitsForTheVideoIsGivenBack() throws {
        let decoder = Decoder()
        let library = try playing(decoder, pause: .waiting(MediaSource(kind: .local, location: "/film.mkv")))
        XCTAssertTrue(decoder.starts.isEmpty)
        library.musicSession.cancelStart()
        XCTAssertEqual(decoder.discarded, ["okpjellyfin://test/Music.flac"])
        library.musicSession.cancelStart()
        XCTAssertEqual(decoder.discarded.count, 1)
    }

    func testAnotherSongLeavesTheOneThatBrokeOff() throws {
        let decoder = Decoder()
        let library = try playing(decoder)
        try decoder.answer(time: 42, paused: true, broken: "Lost.")
        library.retryMusic()
        library.stepMusic(1)
        XCTAssertEqual(decoder.grants.map(\.0), ["one", "two"])
        let late = decoder.grants.removeFirst()
        try decoder.allow("two")
        XCTAssertNil(library.musicBreak)
        XCTAssertEqual(library.musicTrack?.id, "two")
        let sent = decoder.commands.count
        late.1(JellyfinReply(stream: "okpjellyfin://late/Music.flac"))
        XCTAssertEqual(decoder.commands.count, sent)
        XCTAssertEqual(decoder.discarded, ["okpjellyfin://late/Music.flac"])
        XCTAssertEqual(decoder.starts, [0, 1])
        XCTAssertFalse(library.musicSession.retrying)
        library.musicSession.stop()
        XCTAssertNil(library.musicBreak)
    }

    func testMusicGainFollowsPrimaryMuteWithoutSeekingOrRestarting() throws {
        let decoder = Decoder()
        let library = try playing(decoder)
        try decoder.answer(time: 41)
        let chrome = BrowserChrome()
        var primary = SessionSnapshot(volume: 100)
        var commands: [Command] = []
        let session = library.musicSession
        session.bindVolume(to: chrome, snapshot: { primary }) { [weak library, weak chrome] command in
            commands.append(command)
            switch command {
            case .setVolume(let level): primary.volume = level
            case .setMute(let muted): primary.mute = muted
            default: XCTFail("Unexpected transport command"); return false
            }
            chrome?.updatePlayback(primary, title: nil)
            library?.syncMusicVolume()
            return true
        }

        session.updateVolume?(37)
        try decoder.answer(time: 42)
        chrome.toggleMute()
        try decoder.answer(time: 43)
        XCTAssertTrue(chrome.muted)
        XCTAssertEqual(chrome.level, 37)
        XCTAssertFalse(library.musicPaused)
        chrome.toggleMute()
        try decoder.answer(time: 44)
        XCTAssertFalse(chrome.muted)
        XCTAssertEqual(library.musicPosition, 44)
        XCTAssertEqual(decoder.commands.compactMap { $0["op"] as? String }, ["state", "volume", "volume", "volume"])
        XCTAssertEqual(decoder.commands.compactMap { $0["volume"] as? Double }, [37, 0, 37])
        XCTAssertEqual(decoder.starts, [0])
        XCTAssertEqual(decoder.stops, 0)

        chrome.toggleMute()
        try decoder.answer(time: 45)
        library.stepMusic(1)
        try decoder.allow("two")
        try decoder.answer(index: 1, time: 1)
        XCTAssertEqual(decoder.openingLevels, [100, 0])
        XCTAssertTrue(chrome.muted)
        XCTAssertEqual(chrome.level, 37)
        session.updateVolume?(0)
        XCTAssertEqual(Array(commands.suffix(2)), [.setVolume(volume: 0), .setMute(muted: false)])
        XCTAssertFalse(chrome.muted)
        XCTAssertEqual(chrome.level, 0)
        chrome.toggleMute()
        chrome.toggleMute()
        XCTAssertEqual(session.volume(), 0)
        XCTAssertFalse(chrome.muted)
        XCTAssertEqual(decoder.commands.last?["op"] as? String, "state")

        primary.volume = 63
        chrome.updatePlayback(primary, title: nil)
        library.syncMusicVolume()
        XCTAssertEqual(decoder.commands.last?["volume"] as? Double, 63)
        XCTAssertEqual(chrome.level, 63)
        XCTAssertEqual(decoder.starts, [0, 1])
    }

    func testReturnWaitsForPauseAndRestoresTheSameDecoderWithItsEditedQueue() throws {
        let decoder = Decoder()
        let library = try playing(decoder)
        try decoder.answer()
        XCTAssertTrue(library.musicIsOpen)
        var handoffs: [String] = []
        library.musicSession.restorePlayer = { handoffs.append("movie") }
        library.musicSession.suspendPlayer = { handoffs.append("album"); return .paused }
        let song = try XCTUnwrap(library.musicQueue.last)
        library.editMusicQueue(song, .playNext)
        XCTAssertEqual(decoder.commands.last?["target"] as? Int, 2)
        XCTAssertEqual(decoder.commands.last?["action"] as? String, "playNext")
        try decoder.answer(order: [0, 2, 1])
        XCTAssertEqual(library.musicQueue.map(\.id), ["one", "three", "two"])
        XCTAssertEqual(library.directory?.entries.map(\.id), ["one", "two", "three"])
        library.returnToPlaylist()
        library.returnToPlaylist()
        XCTAssertTrue(handoffs.isEmpty)
        XCTAssertEqual(decoder.commands.last?["paused"] as? Bool, true)
        try decoder.answer(index: 2, time: 1.25, paused: true, order: [0, 2, 1])
        XCTAssertEqual(handoffs, ["movie"])
        XCTAssertNil(library.musicTrack)
        XCTAssertTrue(library.musicIsOpen, "the album stands paused beside the film")
        XCTAssertTrue(library.musicQueue.isEmpty)
        XCTAssertTrue(library.parkedMusicTrack === song)
        XCTAssertEqual(library.parkedMusicAlbum?.id, "record")
        XCTAssertEqual(library.musicPosition, 1.25)
        library.musicSession.volume = { 37 }
        library.resumeMusic()
        library.resumeMusic()
        XCTAssertEqual(handoffs, ["movie", "album"])
        XCTAssertEqual(decoder.commands.suffix(2).compactMap { $0["op"] as? String }, ["volume", "pause"])
        XCTAssertEqual(decoder.commands.last?["paused"] as? Bool, false)
        try decoder.answer(index: 2, time: 1.25, paused: true)
        try decoder.answer(index: 2, time: 1.3, order: [0, 2, 1])
        XCTAssertTrue(library.musicTrack === song)
        XCTAssertFalse(library.musicPaused)
        XCTAssertTrue(library.musicCanReturn)
        XCTAssertNil(library.parkedMusicTrack)
        XCTAssertEqual(library.musicQueue.map(\.id), ["one", "three", "two"])
        XCTAssertEqual(decoder.starts, [0])
        XCTAssertEqual(decoder.stops, 0)
        library.stepMusic(1)
        try decoder.allow("two")
        XCTAssertEqual(decoder.starts, [0, 2])
        XCTAssertEqual(library.musicQueue.map(\.id), ["one", "three", "two"])
        XCTAssertEqual(library.directory?.entries.map(\.id), ["one", "two", "three"])
        XCTAssertEqual(library.musicTrack?.id, "two")
    }

    func testChangingSuccessorRejectsAnOldGrantAndAStaleMenuRow() throws {
        let decoder = Decoder()
        let library = try playing(decoder)
        try decoder.answer(next: 1)
        library.editMusicQueue(try node("two", kind: "Audio"), .remove)
        library.editMusicQueue(try XCTUnwrap(library.musicTrack), .remove)
        XCTAssertEqual(decoder.commands.count, 1)
        library.editMusicQueue(try XCTUnwrap(library.musicQueue.dropFirst().first), .remove)
        try decoder.answer(order: [0, 2], next: 2)
        try decoder.allow("two")
        XCTAssertEqual(decoder.commands.count, 2)
        try decoder.allow("three")
        XCTAssertEqual(decoder.commands.last?["op"] as? String, "append")
        XCTAssertEqual(decoder.commands.last?["index"] as? Int, 2)
        XCTAssertEqual(library.musicQueue.map(\.id), ["one", "three"])
    }

    func testBothAlbumStartsWaitForTheOriginalMovieToPause() throws {
        let movie = MediaSource(kind: .local, location: "film.mkv")
        let decoder = Decoder()
        let library = try playing(decoder, pause: .waiting(movie))
        XCTAssertTrue(library.musicLoading)
        XCTAssertTrue(decoder.starts.isEmpty)
        library.musicSession.primaryChanged(SessionSnapshot(status: .playing, source: movie))
        XCTAssertTrue(decoder.starts.isEmpty)
        library.musicSession.primaryChanged(SessionSnapshot(status: .paused, source: movie))
        XCTAssertEqual(decoder.starts, [0])
        try decoder.answer()
        library.returnToPlaylist()
        try decoder.answer(paused: true)
        var presented = false
        library.resumeMusic { presented = true }
        XCTAssertFalse(presented)
        XCTAssertNil(library.musicTrack)
        XCTAssertEqual(decoder.commands.last?["paused"] as? Bool, true)
        library.musicSession.primaryChanged(SessionSnapshot(status: .paused, source: movie))
        XCTAssertTrue(presented)
        XCTAssertEqual(library.musicTrack?.id, "one")
        XCTAssertEqual(decoder.commands.last?["paused"] as? Bool, false)
        XCTAssertEqual(decoder.starts, [0])
    }

    func testRapidReturnDoesNotMistakeTheOldPauseForANewAcknowledgement() throws {
        let movie = MediaSource(kind: .local, location: "film.mkv")
        let decoder = Decoder()
        let library = try playing(decoder)
        try decoder.answer()
        library.returnToPlaylist()
        try decoder.answer(paused: true)
        let session = library.musicSession
        session.primaryWillResume(movie)
        library.resumeMusic()
        session.primaryChanged(SessionSnapshot(status: .paused, source: movie))
        XCTAssertNil(library.musicTrack)
        XCTAssertTrue(library.musicLoading)
        var pauses = 0
        session.suspendPlayer = { pauses += 1; return .waiting(movie) }
        session.primaryChanged(SessionSnapshot(status: .playing, source: movie))
        XCTAssertEqual(pauses, 1)
        XCTAssertNil(library.musicTrack)
        session.primaryChanged(SessionSnapshot(status: .paused, source: movie))
        XCTAssertEqual(library.musicTrack?.id, "one")
        XCTAssertEqual(decoder.starts, [0])
        XCTAssertEqual(decoder.stops, 0)
    }

    func testWrongSourceTimeoutAndFailedPauseCannotStartMusic() throws {
        let movie = MediaSource(kind: .local, location: "film.mkv")
        let replacement = MediaSource(kind: .local, location: "new.mkv")
        let decoder = Decoder()
        let library = try playing(decoder, pause: .waiting(movie))
        let album = try XCTUnwrap(library.directory?.node)
        library.musicSession.primaryChanged(SessionSnapshot(status: .paused, source: replacement))
        XCTAssertFalse(library.musicLoading)
        XCTAssertNotNil(library.musicError)
        var timeout: (() -> Void)?
        library.musicSession.schedulePauseTimeout = { timeout = $0 }
        library.playMusic(album, from: nil)
        try decoder.allow("one")
        try XCTUnwrap(timeout)()
        library.musicSession.primaryChanged(SessionSnapshot(status: .paused, source: movie))
        XCTAssertFalse(library.musicLoading)
        XCTAssertNotNil(library.musicError)
        library.musicSession.suspendPlayer = { .unavailable }
        library.playMusic(album, from: nil)
        try decoder.allow("one")
        XCTAssertNotNil(library.musicError)
        XCTAssertTrue(decoder.starts.isEmpty)
        XCTAssertNil(library.musicTrack)
    }

    func testSigningOutCancelsPendingHandoffAndClearsParkedRecordings() throws {
        for parked in [false, true] {
            let decoder = Decoder()
            let library = try playing(decoder)
            try decoder.answer()
            var returns = 0
            library.musicSession.restorePlayer = { returns += 1 }
            library.returnToPlaylist()
            if parked { try decoder.answer(paused: true) }
            library.signOut()
            if !parked { try decoder.answer(paused: true) }
            library.resumeMusic()
            XCTAssertEqual(returns, parked ? 1 : 0)
            XCTAssertNil(library.musicTrack)
            XCTAssertNil(library.parkedMusicTrack)
            XCTAssertNil(library.parkedMusicAlbum)
            XCTAssertFalse(library.musicCanReturn)
            XCTAssertEqual(decoder.stops, 1)
            XCTAssertEqual(decoder.starts, [0])
        }
    }
}
