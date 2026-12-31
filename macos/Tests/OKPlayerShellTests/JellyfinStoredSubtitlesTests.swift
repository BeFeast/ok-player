import XCTest
@testable import OKPlayerShell

/// #1879: what the Mac app hands to the store of subtitles, and what it does with the files that come back. The
/// store itself is Rust and has its tests there.
@MainActor
final class JellyfinStoredSubtitlesTests: XCTestCase {
    private typealias Stored = JellyfinStoredSubtitles
    private let edition = Stored.Edition(account: "viewer", item: "film", edition: "cut")
    private let film = JellyfinSubtitleMemory.Film.film("key")
    private let copy = Stored.File(id: "a", path: "/store/a.srt", label: "English · Added", language: "en")

    private var kept: [Stored.File] = []
    private var asked: [String] = []
    private var closed: [UInt64] = []
    private var given: [String] = []
    private var chosen: [String] = []
    private var takes: Bool? = true
    private var changes = 0
    private var stored: Stored!

    override func setUp() async throws {
        stored = Stored(store: .init(
            open: { [unowned self] _, opening in asked.append("open \(opening)"); return kept },
            keep: { [unowned self] _, path, origin, language in
                asked.append("keep \(path) \(origin.rawValue) \(language)")
                return copy
            },
            close: { [unowned self] in closed.append($0) }), patience: .milliseconds(50))
    }

    private func playback(_ opening: UInt64 = 1, files: [String] = [], isPrivate: Bool = false) -> JellyfinSubtitlePlayback {
        .init(location: "okpjellyfin://film/a.mkv", opening: opening, again: false, active: true, run: 1,
              privateSession: isPrivate,
              tracks: files.enumerated().map { .init(id: Int64($0.offset + 1), language: nil, rank: 0, file: $0.element) },
              selected: nil, other: nil, carried: false, carriedSecond: false, carriedSecondId: nil, delay: 0,
              askedDelay: 0, preferred: nil)
    }

    private func follow(_ now: JellyfinSubtitlePlayback, film other: JellyfinSubtitleMemory.Film? = nil, server: Set<String> = []) {
        stored.follow(now, film: other ?? film, edition: other == nil ? edition : nil, serverFiles: server,
                      add: { [unowned self] in given.append($0.path); return takes },
                      changed: { [unowned self] in changes += 1 }, chosen: { [unowned self] in chosen.append($0) })
    }

    /// The answers of the store come in tasks of their own. It is over when nothing has come for 200 ms.
    private func settle() async {
        var (before, quiet) = (-1, 0)
        for _ in 0..<100 where quiet < 10 {
            let now = asked.count + changes + chosen.count + closed.count
            quiet = now == before ? quiet + 1 : 0
            before = now
            try? await Task.sleep(for: .milliseconds(20))
        }
    }

    func testAKeptFileComesBackAndTheChoiceWaitsUntilTheEngineHasIt() async throws {
        kept = [copy]
        XCTAssertTrue(stored.isPending(playback(), film: film))
        follow(playback())
        await settle()
        XCTAssertEqual(changes, 1)
        takes = nil // the film does not play yet
        follow(playback())
        XCTAssertTrue(stored.isPending(playback(), film: film))
        takes = true
        follow(playback())
        XCTAssertEqual(given, [copy.path, copy.path])
        XCTAssertTrue(stored.isPending(playback(), film: film), "the engine still reads it")
        follow(playback(files: [copy.path]))
        XCTAssertFalse(stored.isPending(playback(files: [copy.path]), film: film))
    }

    func testAFileThatTheEngineCannotReadHoldsNothingUpForEver() async throws {
        kept = [copy]
        follow(playback())
        await settle()
        follow(playback())
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertFalse(stored.isPending(playback(), film: film))
        XCTAssertEqual(changes, 2)
    }

    func testOnlyWhatTheViewerAddedIsKeptUnderItsOrigin() async {
        follow(playback())
        await settle()
        stored.comes(URL(fileURLWithPath: "/found.srt"), from: .found, language: "heb")
        for path in ["/mine.srt", "/found.srt", "/server.srt"] { stored.wasAdded(path, playback: playback()) }
        let files = ["/mine.srt", "/found.srt", "/server.srt", "/other.srt"]
        follow(playback(files: files), server: ["/server.srt"])
        await settle()
        XCTAssertEqual(Set(asked), ["open 1", "keep /mine.srt added ", "keep /found.srt found heb"])
        XCTAssertEqual(Set(chosen), ["/mine.srt", "/found.srt"])
        XCTAssertEqual(stored.named(playback(files: ["/mine.srt"]).tracks, film: film).map(\.file), [copy.path])
    }

    /// The film came back with the player, and its account signs in later.
    func testAFileThatWasAddedBeforeTheAccountWasKnownIsKept() async {
        stored.wasAdded("/mine.srt", playback: playback())
        follow(playback(files: ["/mine.srt"]), film: .unknown)
        XCTAssertEqual(asked, [])
        follow(playback(files: ["/mine.srt"]))
        await settle()
        follow(playback(files: ["/mine.srt"]))
        await settle()
        XCTAssertEqual(asked, ["open 1", "keep /mine.srt added "])
    }

    func testNothingOfAPrivateSessionIsKept() async {
        follow(playback())
        await settle()
        stored.wasAdded("/mine.srt", playback: playback())
        follow(playback(files: ["/mine.srt"], isPrivate: true), film: .nobody)
        XCTAssertEqual(closed, [1])
        stored.wasAdded("/private.srt", playback: playback(isPrivate: true))
        follow(playback(files: ["/mine.srt", "/private.srt"]))
        await settle()
        follow(playback(files: ["/mine.srt", "/private.srt"]))
        await settle()
        XCTAssertEqual(asked, ["open 1", "open 1"])
    }

    /// A content policy is applied, and for that moment nobody knows whose film it is.
    func testAPolicyDoesNotEndTheOpening() async {
        follow(playback())
        await settle()
        follow(playback(), film: .unknown)
        XCTAssertEqual(closed, [])
        follow(playback(2), film: .unknown)
        XCTAssertEqual(closed, [1], "that is another opening")
    }

    func testAnOpeningThatIsGoneBeforeTheDiskAnswersIsEnded() async {
        kept = [copy]
        follow(playback())
        stored.close()
        await settle()
        XCTAssertFalse(closed.isEmpty)
        XCTAssertEqual(given, [])
        XCTAssertEqual(changes, 0)
    }

    func testNothingFromBeforeAClearedHistoryIsKept() async {
        stored.wasAdded("/mine.srt", playback: playback())
        stored.forget()
        follow(playback(files: ["/mine.srt"]))
        await settle()
        follow(playback(files: ["/mine.srt"]))
        await settle()
        XCTAssertEqual(asked, ["open 1"])
    }

    /// The text of a file can be another one when it is added again.
    func testAFileThatIsAddedAgainIsReadAgain() async {
        follow(playback())
        await settle()
        for _ in 0..<2 {
            stored.wasAdded("/mine.srt", playback: playback())
            follow(playback(files: ["/mine.srt"]))
            await settle()
        }
        XCTAssertEqual(asked.filter { $0.hasPrefix("keep") }.count, 2)
    }
}
