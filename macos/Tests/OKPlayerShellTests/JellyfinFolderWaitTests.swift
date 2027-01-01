import AppKit
import XCTest
@testable import OKPlayerShell

/// The core answers `foldersLoading` while it cannot tell yet what a folder hides (#2025).
final class JellyfinFolderWaitTests: XCTestCase {
    private var answers: [String: [JellyfinReply]] = [:]
    private var asked: [String] = []
    private var pauses: [TimeInterval] = []
    private var later: [() -> Void] = []
    private var viewing = false
    private lazy var library: JellyfinLibrary = {
        let library = JellyfinLibrary { [unowned self] request, reply in
            let action = request["action"] as? String ?? ""
            asked.append(action)
            switch action {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(viewing ? JellyfinReply(viewing: true, writable: true, sync: false) : JellyfinReply())
            case "history": reply(JellyfinReply(items: [episode(1)]))
            case "resume": reply(JellyfinReply(items: [film("sea"), film("ground")]))
            default:
                guard let next = answers[action]?.first else { return reply(JellyfinReply(items: [])) }
                answers[action]?.removeFirst()
                reply(next)
            }
        }
        library.later = { [unowned self] in pauses.append($0); later.append($1) }
        if viewing {
            library.configureHistory(directory: FileManager.default.temporaryDirectory
                .appendingPathComponent("folder-wait-\(UUID().uuidString)"))
        }
        library.connect(password: "fixture")
        return library
    }()

    private func film(_ id: String) -> JellyfinTitle {
        JellyfinTitle(id: id, title: id, kind: "Movie", series: nil, overview: nil, year: 2026, season: nil, episode: nil,
                      duration: 60, position: 0, progress: 0, artwork: false)
    }

    private func episode(_ number: Int) -> JellyfinTitle {
        JellyfinTitle(id: "\(number)", title: "Episode \(number)", kind: "Episode", series: "Sea", overview: nil, year: nil,
                      season: 1, episode: number, duration: 1500, position: 0, progress: 0, artwork: false,
                      nextEpisode: number == 2)
    }

    private func loading(_ items: [JellyfinTitle]? = []) -> JellyfinReply {
        var reply = JellyfinReply(items: items)
        // A search with nothing checked yet is refused by the core.
        if items == nil { reply.error = "Jellyfin folders are still loading. Try again shortly." }
        reply.foldersLoading = true
        return reply
    }

    private func count(_ action: String) -> Int { asked.filter { $0 == action }.count }
    private func goOn() throws {
        let work = try XCTUnwrap(later.first, "nothing is asked again")
        later.removeFirst()
        work()
    }

    func testTheAnswerOfTheCoreIsRead() throws {
        let reply = try JSONDecoder().decode(JellyfinReply.self, from: Data(#"{"items":[],"foldersLoading":true}"#.utf8))
        XCTAssertEqual(reply.foldersLoading, true)
    }

    func testSimilarFilmsAreAskedForAgainUntilTheFoldersAreKnown() throws {
        answers["similar"] = [loading(), loading(), JellyfinReply(items: [film("sky")])]
        library.selection = film("sea")
        library.loadSimilar(film("sea"))
        XCTAssertEqual(library.similarWait, .checking)
        try goOn()
        XCTAssertEqual(library.similarWait, .checking)
        try goOn()
        XCTAssertNil(library.similarWait)
        XCTAssertEqual(library.similar.map(\.id), ["sky"])
        XCTAssertEqual(pauses, [0.25, 0.5])
        XCTAssertTrue(later.isEmpty)
    }

    func testAfterAFewTimesTheViewerAsksAndAnotherPageStartsAnew() throws {
        answers["similar"] = Array(repeating: loading(), count: 4)
        library.selection = film("sea")
        library.loadSimilar(film("sea"))
        for _ in 0..<3 { try goOn() }
        XCTAssertEqual(library.similarWait, .stalled)
        XCTAssertTrue(later.isEmpty)
        XCTAssertEqual(count("similar"), 4)

        answers["similar"] = [loading()]
        library.loadSimilar(film("sea"))
        XCTAssertEqual(library.similarWait, .checking)
        library.selection = film("ground")
        XCTAssertNil(library.similarWait)
        try goOn()
        XCTAssertEqual(count("similar"), 5, "the page is closed")
    }

    func testASearchWithNothingCheckedYetIsNoEmptySearchAndNoFailure() throws {
        _ = library
        answers["search"] = [loading(nil), loading([film("ant")]), JellyfinReply(items: [film("ant"), film("asp")])]
        library.query = "a"
        library.search()
        XCTAssertTrue(library.loading)
        XCTAssertNil(library.problem)
        XCTAssertNil(library.searchNote, "the page says that it loads")
        try goOn()
        XCTAssertFalse(library.loading)
        XCTAssertEqual(library.items.map(\.id), ["ant"])
        XCTAssertEqual(library.searchNote, .checking)
        try goOn()
        XCTAssertEqual(library.items.map(\.id), ["ant", "asp"])
        XCTAssertNil(library.searchNote)
    }

    func testASearchThatStaysWithoutItsFoldersSaysSoAndALaterOneEndsIt() throws {
        _ = library
        answers["search"] = Array(repeating: loading(nil), count: 4)
        library.query = "a"
        library.search()
        for _ in 0..<3 { try goOn() }
        XCTAssertFalse(library.loading)
        XCTAssertNil(library.problem)
        XCTAssertEqual(library.searchNote, .stalled)

        answers["search"] = [loading(nil)]
        library.search()
        answers["search"] = [JellyfinReply(items: [film("bee")])]
        library.query = "b"
        library.search()
        try goOn()
        XCTAssertEqual(count("search"), 6, "the one before it is over")
        XCTAssertEqual(library.items.map(\.id), ["bee"])
        XCTAssertNil(library.searchNote)
    }

    /// The list of the folders came while the search waited for it (#1917).
    func testAnAnswerFromBeforeAFolderWasHiddenIsNotShown() throws {
        var late: [(JellyfinReply) -> Void] = []
        var set = 0, folders: [() -> Void] = []
        let library = JellyfinLibrary { [unowned self] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply())
            case "search": late.append(reply)
            case "folders": folders.append { reply(JellyfinReply(folders: "ready", hiddenSet: set)) }
            default: reply(JellyfinReply(items: [film("sea")]))
            }
        }
        library.later = { [unowned self] in later.append($1) }
        library.asksForFolders = true
        library.connect(password: "fixture")
        library.query = "a"
        library.search()
        try XCTUnwrap(late.last)(loading([film("ant")]))
        try goOn()
        XCTAssertEqual(late.count, 2)
        set = 1
        try XCTUnwrap(folders.last)()
        XCTAssertEqual(late.count, 3)
        XCTAssertTrue(library.items.isEmpty)
        late[1](JellyfinReply(items: [film("ant"), film("hidden")]))
        XCTAssertTrue(library.items.isEmpty)
        late[2](JellyfinReply(items: [film("ant")]))
        XCTAssertEqual(library.items.map(\.id), ["ant"])
        XCTAssertNil(library.searchNote)
    }

    func testTheSearchOfThePopoverGivesEveryPart() throws {
        _ = library
        answers["lookup"] = [loading(nil), loading([film("ant")]), JellyfinReply(items: [film("ant"), film("asp")])]
        var given: [[String]] = []
        library.searchCatalogue("a") { given.append($0.map(\.id)) }
        XCTAssertEqual(library.lookupWait, .checking)
        try goOn()
        XCTAssertEqual(library.lookupWait, .checking)
        try goOn()
        XCTAssertNil(library.lookupWait)
        XCTAssertEqual(given, [[], ["ant"], ["ant", "asp"]])
    }

    func testTheNextEpisodeComesWhenTheFoldersAreKnownUnlessTheViewerWentOn() throws {
        viewing = true
        let row = MediaSource(kind: .url, location: "okpjellyfin://row/A.mkv")
        let ended = SessionSnapshot(status: .ended, source: row, endReason: .eof)
        answers["queuerow"] = [JellyfinReply(queueStream: row.location)]
        answers["following"] = [loading(), JellyfinReply(items: [episode(2)])]
        library.queueNext(episode(1))
        library.queueChanged(playing: row, next: nil)
        library.offerNextEpisode(for: ended)
        XCTAssertNil(library.nextEpisode)
        try goOn()
        XCTAssertEqual(library.nextEpisode?.id, "2")

        library.skipNextEpisode()
        answers["following"] = [loading(), JellyfinReply(items: [episode(2)])]
        library.offerNextEpisode(for: ended)
        library.skipNextEpisode()
        try goOn()
        XCTAssertNil(library.nextEpisode)
        XCTAssertEqual(count("following"), 3)
    }

    @MainActor
    func testTheOtherFilmsOfAnActorAreNotSaidToBeMissing() async {
        let credits = Data(#"{"title":"Lights","cast":[{"name":"Ada"}],"chapters":[],"otherMovies":[]}"#.utf8)
        let found = Data(#"{"title":"Lights","cast":[{"name":"Ada"}],"chapters":[],"otherMovies":[{"title":"Calling"}]}"#.utf8)
        let waits = Data(#"{"foldersLoading":true}"#.utf8)
        var replies: [Data] = [waits, found], paused: [TimeInterval] = []
        let overlay = FocusOverlay(), root = NSView(frame: NSRect(x: 0, y: 0, width: 1000, height: 600))
        overlay.pause = { paused.append($0) }
        overlay.show(in: root, positionSeconds: 0, load: { index in
            index == nil ? credits : replies.isEmpty ? waits : replies.removeFirst()
        }, seek: { _ in })
        defer { overlay.dismiss() }
        await overlay.work?.value
        overlay.selectActor(0)
        await overlay.work?.value
        XCTAssertEqual(overlay.otherMovies.map(\.title), ["Calling"])
        XCTAssertFalse(overlay.failed)
        XCTAssertEqual(paused, [0.25])

        overlay.showCast()
        overlay.selectActor(0)
        await overlay.work?.value
        XCTAssertTrue(overlay.failed)
        XCTAssertTrue(overlay.foldersLoading)
        replies = [found]
        overlay.retry()
        await overlay.work?.value
        XCTAssertFalse(overlay.foldersLoading)
        XCTAssertEqual(overlay.otherMovies.map(\.title), ["Calling"])
    }
}
