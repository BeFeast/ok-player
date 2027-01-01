import Foundation
import XCTest
@testable import OKPlayerShell

/// The selection and persistence rules run in Rust. These tests keep the Swift wire, command,
/// server listing, and file ownership paths covered.
@MainActor
final class JellyfinSubtitleMemoryTests: XCTestCase {
    private var hebrew: JellyfinSubtitleFile!
    private var russian: JellyfinSubtitleFile!

    override func setUp() async throws {
        hebrew = try await server(4, "heb")
        russian = try await server(7, "rus")
    }

    private func server(_ index: Int32, _ language: String) async throws -> JellyfinSubtitleFile {
        let file = await JellyfinSubtitleFile.write("1\n", for: .init(index: index, language: language))
        return try XCTUnwrap(file)
    }

    private func answer(_ listing: JellyfinSubtitleListing, _ source: String) async -> JellyfinSubtitleReply? {
        for _ in 0...JellyfinSubtitleListing.attempts {
            let arrived = expectation(description: source)
            if let reply = listing.reply(for: source, arrived: { arrived.fulfill() }) {
                arrived.fulfill()
                await fulfillment(of: [arrived], timeout: 1)
                return reply
            }
            // Everything that happens meanwhile asks as well, and starts no second reading.
            XCTAssertNil(listing.reply(for: source) { XCTFail("only one waits") })
            await fulfillment(of: [arrived], timeout: 2)
        }
        return nil
    }

    func testAFilmThatCameBackHasNoOwnerUntilTheLibrarySignsIn() {
        let library = JellyfinLibrary(send: { _, _ in })
        let listing = JellyfinSubtitleReply(tracks: [], item: "film", edition: "edition")
        XCTAssertEqual(library.subtitleFilm(listing), .unknown)
        XCTAssertEqual(library.subtitleFilm(nil), .unknown)
    }

    func testTheListingIsAskedForAgainUntilTheFilmAnswersAndNoLonger() async {
        var reads: [String: Int] = [:]
        let listing = JellyfinSubtitleListing(pause: .milliseconds(1)) { source in
            reads[source, default: 0] += 1
            if source == "late", reads[source]! < 3 { return nil }
            return source == "never" ? nil : JellyfinSubtitleReply(tracks: [], chosen: .off)
        }
        for (source, count) in [("at once", 1), ("late", 3)] {
            let reply = await answer(listing, source)
            XCTAssertEqual(reply?.chosen, .off, source)
            XCTAssertNotNil(listing.reply(for: source) { XCTFail("read after the answer") })
            XCTAssertEqual(reads[source], count)
        }
        XCTAssertNil(listing.reply(for: "late", opening: 1) {}, "the same address, opened again")
        await Task.yield()
        let reply = await answer(listing, "never")
        XCTAssertNotNil(reply, "nobody waits for ever")
        XCTAssertNil(reply?.tracks, "which is not the same as no tracks")
        _ = await answer(listing, "never")
        XCTAssertEqual(reads["never"], JellyfinSubtitleListing.attempts)
    }

    func testTheReplyOfTheCoreIsUnderstood() throws {
        func read(_ json: String) throws -> JellyfinSubtitleReply { try JSONDecoder().decode(JellyfinSubtitleReply.self, from: Data(json.utf8)) }
        XCTAssertEqual(try read(#"{"tracks":[],"chosen":{"off":{}}}"#).chosen, .off)
        XCTAssertEqual(try read(#"{"tracks":[],"chosen":{"track":{"id":2}}}"#).chosen, .track(id: 2))
        XCTAssertEqual(try read(#"{"tracks":[],"chosen":{"file":{"path":"/a","index":3,"language":"rus"}}}"#).chosen,
                       .file(path: "/a", index: 3, language: "rus"))
        let tracks = try read(#"{"tracks":[{"index":1,"language":"rus","forced":true},{"index":2,"language":"rus","hearingImpaired":true},{"index":3,"language":"rus"}]}"#).tracks
        XCTAssertEqual(tracks?.map(\.rank), [2, 1, 0])
    }

    func testAnotherAccountAndAnotherEditionHaveTheirOwnChoices() {
        let keys = [("anna", "a1", nil), ("boris", "a1", nil), ("anna", "a1", "4K"), ("anna", "a2", nil)]
            .map { JellyfinSubtitleMemory.digest(account: $0.0, item: $0.1, version: $0.2) }
        XCTAssertEqual(Set(keys).count, keys.count)
    }

    func testTheHistoryIsClearedBeforeAnyFilmWasOpenedAndAFailureIsTold() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer {
            try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: folder.path)
            try? FileManager.default.removeItem(at: folder)
        }
        // The app as it starts: no film, only its folders.
        let app = PlayerApp()
        app.connectViewing(SessionConfig(app: AppIdentity(name: "OK Player", platform: .macos), dataDir: folder.path,
                                         configDir: folder.path, cacheDir: folder.path))
        let file = folder.appendingPathComponent("jellyfin-subtitles.json")
        try Data("{}".utf8).write(to: file)
        XCTAssertTrue(app.jellyfinSubtitleMemory.clear())
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        try Data("{}".utf8).write(to: file)
        try FileManager.default.setAttributes([.posixPermissions: 0o400], ofItemAtPath: file.path)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: folder.path)
        XCTAssertFalse(app.jellyfinSubtitleMemory.clear())
    }

    func testDownloadedFilesAreNoTracksOfTheServer() async throws {
        let files = JellyfinSubtitleFiles()
        let downloaded = try await server(files.newTrack(language: "rus").index, "rus")
        for file in [russian!, downloaded, hebrew!] { files.keep(file, index: file.index, at: "film") }
        XCTAssertEqual(files.sidecars(at: "film").map(\.index), [4, 7])
        XCTAssertTrue(files.sidecars(at: "another").isEmpty)
    }

    func testTheAnswerOfThePlayerIsUnderstood() throws {
        func answer(_ text: String) throws -> QueryResult {
            try SessionJSON.makeDecoder().decode(QueryReply.self, from: Data(text.utf8)).result
        }
        let now = #"{"source_generation":4,"track_id":2,"path":"/a.srt","delay":-0.5}"#
        XCTAssertEqual(try answer(#"{"schema_version":1,"result":{"subtitle_now":{"answer":\#(now)}}}"#),
                       .subtitleNow(answer: SubtitleNow(sourceGeneration: 4, trackId: 2, path: "/a.srt", delay: -0.5)))
        XCTAssertEqual(try answer(#"{"schema_version":1,"result":{"subtitle_now":{"answer":null}}}"#), .subtitleNow(answer: nil))
        let report = #"{"location":"okpjellyfin://fixture/film.mkv","opening":4,"again":true,"active":true,"run":2,"private_session":false,"tracks":[{"id":2,"language":"rus","rank":0,"file":"/a.srt"}],"selected":null,"other":null,"carried":false,"carried_second":true,"carried_second_id":2,"delay":0.0,"asked_delay":-0.5,"preferred":"heb,rus"}"#
        guard case .jellyfinSubtitlePlayback(let playback?) =
                try answer(#"{"schema_version":1,"result":{"jellyfin_subtitle_playback":{"playback":\#(report)}}}"#) else {
            return XCTFail("missing server subtitle playback")
        }
        XCTAssertTrue(playback.again)
        XCTAssertEqual(playback.tracks.first?.file, "/a.srt")
        XCTAssertEqual(playback.carriedSecondId, 2)
        XCTAssertEqual(playback.askedDelay, -0.5)
        XCTAssertEqual(playback.preferred, "heb,rus")
    }

    func testEveryCommandForSubtitlesOrTheirDelayIsKnown() {
        let context = SubtitleCueContext(sourceGeneration: 1, trackId: 1)
        XCTAssertEqual(Command.selectTrack(kind: .subtitle, id: nil).subtitleRequest, .track(nil))
        XCTAssertEqual(Command.addSubtitle(path: "/a").subtitleRequest, .file("/a"))
        for command: Command in [.setSubtitleDelay(seconds: 1), .invokeCommand(id: "subtitle-delay-forward"),
                                 .invokeCommand(id: "subtitle-delay-back"), .subtitles(action: .syncCue(cueIndex: 1, context: context)),
                                 .subtitles(action: .undoCueSync(context: context))] {
            XCTAssertEqual(command.subtitleRequest, .delay, "\(command)")
        }
        for command: Command in [.selectTrack(kind: .audio, id: 1), .invokeCommand(id: "subtitle-size-up"), .togglePause] {
            XCTAssertNil(command.subtitleRequest, "\(command)")
        }
    }

    func testGetSubtitlesBeginsWithThePreferredLanguage() {
        for (setting, code) in [("ru,rus", "rus"), ("he,heb", "heb"), ("fr,fre,fra", "fre"), ("de,ger,deu", "ger"),
                                ("RUS", "rus"), ("en,eng", "eng"), ("uk,ukr", "eng"), ("", "eng")] {
            XCTAssertEqual(SubtitleServicesModel.language(preferred: setting), code, setting)
        }
        XCTAssertEqual(SubtitleServicesModel.language(preferred: nil), "eng")
    }

    func testTheBridgeUsesAnUnselectedTrackPathAndSendsTheSessionCommand() async throws {
        let memory = JellyfinSubtitleMemory()
        let track = try await server(7, "rus")
        let source = "okpjellyfin://fixture/film.mkv"
        let playback = JellyfinSubtitlePlayback(
            location: source, opening: 3, again: false, active: true, run: 1, privateSession: false,
            tracks: [.init(id: 9, language: "rus", rank: 0, file: track.url.path)],
            selected: nil, other: nil, carried: false, carriedSecond: false, carriedSecondId: nil,
            delay: 0, askedDelay: 0, preferred: "ru,rus"
        )
        let empty = JellyfinSubtitleMemory.Playing(
            playback: playback, sidecars: [], listing: .init(tracks: [.init(index: 7, language: "rus")]),
            loads: "yes", failed: [], film: .film("fixture")
        )
        var commands: [Command] = []
        memory.observe(empty) { commands.append($0); return true }
        XCTAssertTrue(commands.isEmpty)
        let ready = JellyfinSubtitleMemory.Playing(
            playback: playback, sidecars: [track], listing: empty.listing,
            loads: "yes", failed: [], film: .film("fixture")
        )
        memory.observe(ready) { commands.append($0); return true }
        XCTAssertEqual(commands, [.subtitles(action: .restore(id: 9))])
    }

    func testThePausedDelayIsSavedByTimedSamples() async throws {
        let memory = JellyfinSubtitleMemory()
        let playback = JellyfinSubtitlePlayback(
            location: "okpjellyfin://fixture/film.mkv", opening: 1, again: false, active: true, run: 1, privateSession: false,
            tracks: [], selected: nil, other: nil, carried: false, carriedSecond: false, carriedSecondId: nil,
            delay: -1.5, askedDelay: -1.5, preferred: nil
        )
        let now = JellyfinSubtitleMemory.Playing(playback: playback, sidecars: [], listing: .init(tracks: []),
                                                loads: "yes", failed: [], film: .film("fixture"))
        XCTAssertTrue(memory.observe(now, after: .delay) { XCTFail("unexpected command \($0)"); return false })
        XCTAssertNil(memory.choice(for: "fixture"))
        let saved = expectation(description: "paused delay was saved")
        memory.sampleDelay(restart: false) {
            let pending = memory.observe(now, timed: true) { XCTFail("unexpected command \($0)"); return false }
            if !pending { saved.fulfill() }
            return pending
        }
        await fulfillment(of: [saved], timeout: 5)
        XCTAssertEqual(memory.choice(for: "fixture")?.delay, -1.5)
    }

    func testAStepAlongTheQueueTakesOverTheLanguageOrOffAndNeverTheDelay() {
        let listing = JellyfinSubtitleReply(tracks: [
            .init(index: hebrew.index, language: hebrew.language),
            .init(index: russian.index, language: russian.language),
        ])
        let tracks: [JellyfinSubtitlePlayback.OpenTrack] = [
            .init(id: 1, language: "eng", rank: 0, file: nil),
            .init(id: 2, language: "rus", rank: 0, file: russian.url.path),
            .init(id: 3, language: "heb", rank: 0, file: hebrew.url.path),
        ]
        func playing(_ opening: UInt64, selected: Int64?, delay: Double) -> JellyfinSubtitleMemory.Playing {
            let playback = JellyfinSubtitlePlayback(
                location: "okpjellyfin://\(opening)/film.mkv", opening: opening, again: false,
                active: true, run: 7, privateSession: false, tracks: tracks, selected: selected,
                other: nil, carried: false, carriedSecond: false, carriedSecondId: nil,
                delay: delay, askedDelay: delay, preferred: "ru,rus"
            )
            return .init(playback: playback, sidecars: [russian, hebrew], listing: listing,
                         loads: "yes", failed: [], film: .film("film-\(opening)"))
        }
        let choices: [Int64?] = [3, nil]
        for choice in choices {
            let memory = JellyfinSubtitleMemory()
            // The delay is that of the subtitle that is on, so it is moved after the choice.
            let chosen = playing(1, selected: choice, delay: 0)
            let before = playing(1, selected: choice, delay: -2)
            var commands: [Command] = []
            memory.observe(chosen, after: .track(choice)) { commands.append($0); return true }
            memory.observe(before, after: .delay) { commands.append($0); return true }
            memory.settle { before }
            XCTAssertEqual(memory.choice(for: "film-1")?.delay, -2)
            XCTAssertTrue(commands.isEmpty)
            memory.observe(playing(2, selected: 1, delay: 0)) { commands.append($0); return true }
            XCTAssertEqual(commands, [.subtitles(action: .restore(id: choice, remembered: choice == nil))])
            XCTAssertNil(memory.choice(for: "film-2"))
        }
    }

    func testLeavingAsksTheEngineOnlyToSettleAnOutstandingPick() {
        let memory = JellyfinSubtitleMemory()
        func playing(_ selected: Int64?) -> JellyfinSubtitleMemory.Playing {
            let playback = JellyfinSubtitlePlayback(
                location: "okpjellyfin://fixture/film.mkv", opening: 1, again: false, active: true, run: 1, privateSession: false,
                tracks: [.init(id: 2, language: "rus", rank: 0, file: nil)],
                selected: selected, other: nil, carried: false, carriedSecond: false, carriedSecondId: nil,
                delay: 0, askedDelay: 0, preferred: nil
            )
            return .init(playback: playback, sidecars: [], listing: .init(tracks: []),
                         loads: "yes", failed: [], film: .film("fixture"))
        }
        memory.observe(playing(nil)) { XCTFail("unexpected command \($0)"); return false }
        memory.settle(before: .close) { XCTFail("no choice to settle"); return nil }
        memory.observe(playing(nil), after: .track(2)) { XCTFail("unexpected command \($0)"); return false }
        var queries = 0
        memory.settle(before: .close) { queries += 1; return playing(2) }
        XCTAssertEqual(queries, 1)
        XCTAssertEqual(memory.choice(for: "fixture")?.pick, .embedded(id: 2, language: "rus"))
    }
}
