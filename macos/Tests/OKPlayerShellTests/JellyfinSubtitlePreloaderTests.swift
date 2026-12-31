import Foundation
import XCTest
@testable import OKPlayerShell

final class JellyfinSubtitlePreloaderTests: XCTestCase {
    @MainActor
    func testPreloadRegistersEveryReadableTrackOnceWithoutSelectingOne() async throws {
        let files = JellyfinSubtitleFiles()
        let source = "okpjellyfin://first/movie.mkv"
        let tracks = [JellyfinSubtitleTrack(index: 1, language: "rus"),
                      JellyfinSubtitleTrack(index: 2, language: "und"),
                      JellyfinSubtitleTrack(index: 3, language: "heb", name: "עברית · SDH")]
        var requests: [Int32] = []
        let loader = JellyfinSubtitlePreloader { location, index in
            XCTAssertEqual(location, source)
            requests.append(index)
            if index == -1 { return JellyfinSubtitleReply(tracks: tracks) }
            return index == 2 ? nil : JellyfinSubtitleReply(srt: "1\n00:00:00,100 --> 00:00:02,100\nHello\n")
        }
        var commands: [Command] = []
        var changes = 0
        loader.onChange = { changes += 1 }
        for _ in 0..<2 {
            loader.start(source, generation: 12, files: files) { commands.append($0); return true }
            await loader.pending?.value
        }
        XCTAssertEqual(requests, [-1, 1, 2, 3])
        XCTAssertEqual(loader.failed, [2])
        XCTAssertEqual(changes, 3, "the rules see both registrations and the failed track")
        let paths = try [Int32(1), 3].map { try XCTUnwrap(files.file(for: $0, at: source)?.url.path) }
        XCTAssertEqual(commands, [
            .subtitles(action: .preloadJellyfin(path: paths[0], language: "rus", sourceGeneration: 12, location: source)),
            .subtitles(action: .preloadJellyfin(path: paths[1], language: "heb", name: "עברית · SDH", sourceGeneration: 12, location: source))
        ])
        let bytes = try SessionJSON.makeEncoder().encode(CommandEnvelope(command: commands[0]))
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: bytes) as? NSDictionary)
        XCTAssertEqual(json.value(forKeyPath: "command.subtitles.action.preload_jellyfin.source_generation") as? Int, 12)
        XCTAssertTrue(paths.allSatisfy { FileManager.default.fileExists(atPath: $0) })
        files.clearUnlessPlaying(nil)
        XCTAssertFalse(paths.contains { FileManager.default.fileExists(atPath: $0) })
        // A row that opens again at the same address has none of them.
        loader.start(source, generation: 13, files: files) { commands.append($0); return true }
        await loader.pending?.value
        XCTAssertEqual(requests, [-1, 1, 2, 3, -1, 1, 2, 3])
        XCTAssertEqual(commands.count, 4)
    }

    @MainActor
    func testAStyledFileKeepsItsKindAndEverythingElseComesAsBefore() async throws {
        let files = JellyfinSubtitleFiles(), source = "okpjellyfin://styled/movie.mkv"
        let script = "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\an8}Hello\n"
        let text = "1\n00:00:01,000 --> 00:00:02,000\nHello\n"
        let replies: [Int32: JellyfinSubtitleReply] = [
            -1: .init(tracks: [1, 2, 3].map { .init(index: $0, language: "eng") }),
            1: .init(ass: script), 2: .init(srt: text), 3: .init(srt: "", ass: "")
        ]
        let loader = JellyfinSubtitlePreloader { _, index in replies[index] }
        var paths: [String] = []
        loader.start(source, generation: 1, files: files) { command in
            if case .subtitles(.preloadJellyfin(let path, _, _, _, _, _)) = command { paths.append(path) }
            return true
        }
        await loader.pending?.value
        XCTAssertEqual(paths.map { ($0 as NSString).pathExtension }, ["ass", "srt"])
        XCTAssertEqual(try paths.map { try String(contentsOfFile: $0, encoding: .utf8) }, [script, text])
        XCTAssertEqual(loader.failed, [3])
        // What is remembered is the number and the language, so a choice made when this track
        // still came as SRT finds it.
        let choice = JellyfinSubtitleMemory.Pick.sidecar(index: 1, language: "eng")
        XCTAssertTrue(files.sidecars(at: source).contains { .sidecar(index: $0.index, language: $0.language) == choice })
    }

    @MainActor
    func testAFilmThatOpensAgainGetsBackOnlyTheFilesItHadWhenNothingIsLoadedByItself() async throws {
        let files = JellyfinSubtitleFiles(), loader = JellyfinSubtitlePreloader()
        let source = "okpjellyfin://third/movie.mkv"
        var commands: [Command] = [], plays = true
        func opens(_ generation: UInt64) {
            loader.giveBack(at: source, generation: generation, files: files) { commands.append($0); return plays }
        }
        opens(5)
        for (index, language) in [(Int32(4), "heb"), (7, "rus")] {
            let track = JellyfinSubtitleTrack(index: index, language: language)
            let file = await JellyfinSubtitleFile.write("1\n", for: track)
            files.keep(try XCTUnwrap(file), index: index, at: source)
        }
        opens(5)
        XCTAssertEqual(commands, [], "the player has them")
        let path = try XCTUnwrap(files.file(for: 7, at: source)?.url.path)
        try FileManager.default.removeItem(at: try XCTUnwrap(files.file(for: 4, at: source)?.url))
        plays = false
        opens(6)
        plays = true
        for _ in 0..<3 { opens(6) }
        let back = Command.subtitles(action: .preloadJellyfin(path: path, language: "rus", sourceGeneration: 6, kept: true, location: source))
        XCTAssertEqual(commands, [back, back], "again after a refusal, and no more once it is taken")
        XCTAssertNil(files.file(for: 4, at: source), "nobody waits for a file that is gone")
        files.clearUnlessPlaying("another")
        opens(7)
        XCTAssertEqual(commands.count, 2)
    }

    @MainActor
    func testCancellationAndConcurrentManualSelectionNeverAttachAnotherCopy() async throws {
        let files = JellyfinSubtitleFiles()
        let track = JellyfinSubtitleTrack(index: 8, language: "eng")
        let source = "okpjellyfin://second/movie.mkv"
        let srt = "1\n00:00:00,200 --> 00:00:02,200\nHi\n"
        for cancel in [true, false] {
            let copy = await JellyfinSubtitleFile.write(srt, for: track)
            let selected = try XCTUnwrap(copy)
            var stop: (() -> Void)?
            let loader = JellyfinSubtitlePreloader { _, index in
                if index == -1 { return JellyfinSubtitleReply(tracks: [track]) }
                if cancel { stop?() } else { files.keep(selected, index: track.index, at: source) }
                return JellyfinSubtitleReply(srt: srt)
            }
            stop = { [weak loader] in loader?.stop() }
            loader.start(source, generation: 14, files: files) { _ in XCTFail("Stale track"); return false }
            await loader.pending?.value
            XCTAssertEqual(files.file(for: track.index, at: source)?.url, cancel ? nil : selected.url)
        }
    }
}
