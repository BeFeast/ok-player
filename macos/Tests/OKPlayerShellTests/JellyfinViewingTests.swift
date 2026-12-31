import XCTest
@testable import OKPlayerShell

/// Answers a read of the saved sign-in only when the test says so.
private final class WaitingSignIn: JellyfinSessionStore {
    var answer: ((Result<JellyfinSavedSession?, Error>) -> Void)?

    func read(_ completion: @escaping (Result<JellyfinSavedSession?, Error>) -> Void) { answer = completion }
    func save(_: JellyfinSavedSession, completion: @escaping (Bool) -> Void) { completion(true) }
    func forget(_ completion: @escaping (Bool) -> Void) { completion(true) }
}

final class JellyfinViewingTests: XCTestCase {
    private let profile = URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true)
        .appendingPathComponent(UUID().uuidString)

    private func movie() -> JellyfinTitle {
        JellyfinTitle(id: "film", title: "The Sea", kind: "Movie", series: nil, overview: nil, year: 2026,
                      season: nil, episode: nil, duration: 7200, position: 3120, progress: 0.43, artwork: false,
                      lastPlayed: 1_780_000_000, remoteID: String(repeating: "a", count: 64), previewFrom: 180)
    }

    private func session(_ handler: @escaping JellyfinLibrary.Send) -> JellyfinLibrary {
        let library = JellyfinLibrary { [profile] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility":
                if request["private_session"] as? Bool == true {
                    XCTAssertNil(request["viewing"])
                    reply(JellyfinReply())
                } else {
                    let config = request["viewing"] as? [String: Any]
                    XCTAssertEqual(config?["directory"] as? String, profile.path)
                    reply(JellyfinReply(viewing: true, writable: true, sync: false))
                }
            case "resume", "recent": reply(JellyfinReply(items: []))
            default: handler(request, reply)
            }
        }
        library.configureHistory(directory: profile)
        library.connect(password: "fixture")
        return library
    }

    /// A core that knows the hidden folders when the test says so (#1741).
    private final class FolderCore {
        var asked: [String] = []
        var opened: [String] = []
        /// What the server lists, and what of it is hidden by the set of this number.
        var titles = ["open", "hidden"]
        var hides: Set<String> = []
        var set = 0
        var progress = "loading"
        var filledFor = 0
        var recentFails = false
        var recentExpired = false
        /// The answer about the folders is on its way until this is called.
        var holdsFolders = false
        var held: (() -> Void)?

        func know(_ hidden: Set<String>) {
            hides = hidden
            set += 1
            progress = "ready"
        }

        private func reply(_ ids: [String], _ more: String = "") -> JellyfinReply {
            let rows = ids.filter { !hides.contains($0) }.map { id in
                #"{"id":"\#(id)","title":"\#(id)","kind":"Movie","duration":7200,"position":0,"progress":0,"artwork":false}"#
            }.joined(separator: ",")
            let text = #"{"items":[\#(rows)],"home":{"continuing":[],"recent":[\#(rows)]}\#(more)}"#
            return try! JSONDecoder().decode(JellyfinReply.self, from: Data(text.utf8))
        }

        func answer(_ request: [String: Any], _ done: @escaping (JellyfinReply) -> Void) {
            let action = request["action"] as? String ?? ""
            asked.append(action)
            switch action {
            case "login": done(JellyfinReply(user: "Viewer"))
            case "visibility":
                let keeps = (request["viewing"] as? [String: Any]) != nil
                done(JellyfinReply(viewing: keeps, writable: keeps, sync: false))
            case "resume": done(JellyfinReply(items: []))
            case "recent":
                if recentExpired { done(JellyfinReply(error: "Sign in again.", expired: true)); return }
                if recentFails { done(JellyfinReply(error: "The server is not there.")); return }
                filledFor = set
                done(reply(set > 0 ? titles + ["older"] : titles))
            case "movies": done(reply(titles, #","page":{"offset":0,"first":1,"last":2,"total":2}"#))
            case "discover", "history", "search": done(reply(titles))
            case "opened": opened.append(request["id"] as? String ?? ""); done(JellyfinReply())
            case "folders":
                let gaps = set > 0 && filledFor != set
                let known = reply(titles, #","folders":"\#(progress)","hiddenSet":\#(set)"# + (gaps ? #","refill":true"# : ""))
                if holdsFolders { held = { done(known) } } else { done(known) }
            case "backdrop": done(JellyfinReply())
            case "queuerow": done(JellyfinReply(queueStream: "okpjellyfin://row/A.mkv"))
            default: XCTFail("Unexpected request: \(action)")
            }
        }

        func count(_ action: String) -> Int { asked.filter { $0 == action }.count }
    }

    private func library(_ core: FolderCore, history: Bool = false) -> JellyfinLibrary {
        let library = JellyfinLibrary { core.answer($0, $1) }
        library.asksForFolders = true
        if history { library.configureHistory(directory: profile) }
        library.connect(password: "fixture")
        return library
    }

    /// The library asks again after a quarter of a second for as long as the core does not know.
    private func wait(until what: String, _ done: @escaping () -> Bool) {
        let happened = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in done() }, object: nil)
        happened.expectationDescription = what
        wait(for: [happened], timeout: 30)
    }

    func testHomeLosesTheTitlesOfHiddenFoldersOnceTheCoreKnowsThemAndIsFilledUpOnce() {
        let core = FolderCore()
        let library = library(core)
        XCTAssertEqual(library.recent.map(\.id), ["open", "hidden"], "no shelf waits")
        XCTAssertEqual(core.asked.filter { $0 != "backdrop" }, ["login", "visibility", "folders", "resume", "recent"])
        core.know(["hidden"])
        wait(until: "the folders are known") { library.recent.map(\.id) == ["open", "older"] }
        XCTAssertEqual(core.count("recent"), 2, "filled up once")
        library.revisitHome()
        XCTAssertEqual(core.count("recent"), 3, "without a history Home reads its shelves again")
        XCTAssertEqual(library.recent.map(\.id), ["open", "older"])
    }

    func testAFolderThatIsNotHiddenAnyMoreGivesItsTitlesBack() {
        let core = FolderCore()
        let library = library(core, history: true)
        core.know(["hidden"])
        wait(until: "it is hidden") { !library.recent.map(\.id).contains("hidden") }
        core.know([])
        core.filledFor = core.set
        library.revisitHome()
        XCTAssertEqual(library.recent.map(\.id), ["open", "hidden"])
        XCTAssertEqual(library.viewingHistory.map(\.id), ["open", "hidden"])
    }

    /// Welcome, the History page and its search show `viewingHistory`.
    func testTheHistoryLosesTheTitlesOfHiddenFoldersToo() {
        let core = FolderCore()
        let library = library(core, history: true)
        var shown = 0
        library.viewingChanged = { shown += 1 }
        XCTAssertEqual(library.viewingHistory.map(\.id), ["open", "hidden"])
        core.know(["hidden"])
        wait(until: "the folders are known") { library.viewingHistory.map(\.id) == ["open"] }
        XCTAssertEqual(shown, 1)
    }

    func testMoviesOnScreenLoseTheTitlesOfHiddenFoldersAlsoWhenHomeWasNeverRead() {
        for shelf in [JellyfinLibrary.Shelf.movies, .tonight] {
            let core = FolderCore()
            core.recentFails = true
            let library = library(core)
            library.show(shelf)
            XCTAssertEqual(library.items.map(\.id), ["open", "hidden"])
            core.know(["hidden"])
            wait(until: "the folders are known in \(shelf)") { library.items.map(\.id) == ["open"] }
        }
    }

    func testAnotherPolicyInMoviesAsksForItsFolders() {
        let core = FolderCore()
        let library = library(core)
        library.show(.movies)
        core.progress = "ready"
        wait(until: "there is nothing to wait for") { core.count("folders") > 1 }
        let before = core.count("folders")
        library.refresh()
        XCTAssertEqual(core.count("visibility"), 2)
        XCTAssertEqual(core.count("folders"), before + 1)
    }

    func testSearchResultsOnScreenLoseTheTitlesOfHiddenFolders() {
        let core = FolderCore()
        let library = library(core)
        library.query = "e"
        library.search()
        XCTAssertEqual(library.items.map(\.id), ["open", "hidden"])
        core.know(["hidden"])
        wait(until: "the folders are known") { library.items.map(\.id) == ["open"] }
        XCTAssertEqual(library.query, "e")
    }

    /// Home is shown again while the answer is on its way. It says only once that there are gaps.
    func testRecentlyAddedIsFilledUpThoughHomeIsVisitedAgainMeanwhile() {
        let core = FolderCore()
        let library = library(core, history: true)
        core.know(["hidden"])
        core.holdsFolders = true
        wait(until: "the core is asked") { core.held != nil }
        let answer = core.held
        core.held = nil
        library.revisitHome()
        core.holdsFolders = false
        answer?()
        XCTAssertEqual(library.recent.map(\.id), ["open", "older"])
        XCTAssertEqual(core.count("recent"), 2)
        library.revisitHome()
        XCTAssertEqual(core.count("recent"), 2, "filled up once")
    }

    func testAnExpiredSignInWhileRecentlyAddedIsFilledUpEndsTheSession() {
        let core = FolderCore()
        let library = library(core)
        core.recentExpired = true
        core.know(["hidden"])
        wait(until: "it is signed out") { library.user == nil }
        XCTAssertEqual(library.problem, "Sign in again.")
    }

    func testAPageThatIsOpenStillQueuesItsTitleWhenAFolderHidesIt() throws {
        let core = FolderCore()
        let library = library(core)
        let title = try XCTUnwrap(library.recent.last)
        library.selection = title
        core.know(["hidden"])
        wait(until: "it is hidden") { !library.recent.contains(title) }
        XCTAssertEqual(library.selection, title)
        library.queueNext(title)
        XCTAssertEqual(core.count("queuerow"), 1)
        library.selection = nil
        library.queueNext(title)
        XCTAssertEqual(core.count("queuerow"), 1, "not from a menu of a card that is gone")
    }

    /// A folder can hide the title while its page is open.
    func testTheCoreIsToldWhichPageIsOpen() throws {
        let core = FolderCore()
        let library = library(core)
        library.selection = try XCTUnwrap(library.recent.last)
        XCTAssertEqual(core.opened, ["hidden"])
        library.selection = nil
        XCTAssertEqual(core.opened, ["hidden"])
    }

    func testHomeMovesToTheLatestSavedTitleAndUpdatesAgainWhenReturningWithSyncOff() throws {
        let old = #"{"id":"old","title":"Earlier","kind":"Movie","duration":7200,"position":900,"progress":0.125,"artwork":false}"#
        let new = #"{"id":"new","title":"Later","kind":"Movie","duration":3600,"position":720,"progress":0.2,"artwork":false,"backdrop":true}"#
        let initial = try JSONDecoder().decode(JellyfinReply.self, from: Data(
            #"{"items":[\#(old)],"home":{"continuing":[\#(old)],"recent":[\#(new)]}}"#.utf8))
        let updated = try JSONDecoder().decode(JellyfinReply.self, from: Data(
            #"{"items":[\#(new),\#(old)],"home":{"continuing":[\#(new),\#(old)],"recent":[]}}"#.utf8))
        let arrival = try JSONDecoder().decode(JellyfinTitle.self, from: Data(new.utf8))
        let source = MediaSource(kind: .url, location: "okpjellyfin://test/Jellyfin.mkv")
        var current = initial
        var backdrops: [String] = []
        var logins = 0
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": logins += 1; reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(viewing: true, writable: true, sync: false))
            case "resume": reply(JellyfinReply(items: initial.items))
            case "recent": reply(JellyfinReply(items: [arrival]))
            case "history": reply(current)
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe":
                if request["stopped"] as? Bool == true { current = updated }
                reply(JellyfinReply(saved: true))
            case "backdrop": backdrops.append(request["id"] as? String ?? ""); reply(JellyfinReply())
            case "clearviewing": reply(initial)
            default: XCTFail("Unexpected request")
            }
        }
        library.configureHistory(directory: profile)
        library.connect(password: "fixture")
        XCTAssertFalse(library.syncEnabled)
        XCTAssertEqual(library.items.first?.id, "old")
        library.selection = arrival
        library.play(arrival) { _, _ in }
        library.dismiss()
        library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: 720, duration: 3600),
                                privateSession: false)
        library.observePlayback(SessionSnapshot(status: .idle), privateSession: false)
        XCTAssertEqual(library.items.map(\.id), ["new", "old"])
        XCTAssertEqual(library.continuing.first?.localStart, 720)
        XCTAssertTrue(library.recent.isEmpty)
        XCTAssertEqual(backdrops, ["new"])
        // A newer viewing in another client changes the ordering on return.
        current = initial
        library.show(.home)
        XCTAssertEqual(library.items.map(\.id), ["old", "new"])
        XCTAssertEqual(library.recent, [arrival])
        current = updated
        // A saved checkpoint while the player is in the corner also
        // refreshes Home, without closing the active stream or reloading it.
        library.libraryVisible = { true }
        library.selection = arrival
        library.play(arrival) { _, _ in }
        library.dismiss()
        library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: 720, duration: 3600),
                                privateSession: false)
        XCTAssertEqual(library.items.first?.id, "new")
        library.clearViewingHistory()
        XCTAssertEqual(library.continuing.map(\.id), ["old"])
        XCTAssertEqual(library.recent, [arrival])
        XCTAssertEqual(logins, 1)
        XCTAssertFalse(library.syncEnabled)
    }

    func testAFilmWithSeveralEditionsGoesOnInTheOneItsPlaceWasKeptIn() throws {
        let kept = #"{"id":"kept","title":"Two cuts","kind":"Movie","duration":7200,"position":900,"progress":0.125,"artwork":false,"multiple":true,"edition":"cut-2"}"#
        let shared = #"{"id":"shared","title":"Seen elsewhere","kind":"Movie","duration":7200,"position":600,"progress":0.08,"artwork":false,"multiple":true}"#
        let home = try JSONDecoder().decode(JellyfinReply.self, from: Data(
            #"{"items":[],"home":{"continuing":[\#(kept),\#(shared)],"recent":[]}}"#.utf8))
        var plays: [[String: Any]] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(home)
            case "play":
                plays.append(request)
                reply(JellyfinReply(version: "v2", stream: "okpjellyfin://test/Jellyfin.mkv", resumeAt: 900))
            default: reply(JellyfinReply())
            }
        }
        library.refreshViewingHistory()
        XCTAssertEqual(library.continuing.map(\.id), ["kept", "shared"])
        XCTAssertEqual(library.continuing.map(\.localStart), [900, 0])
        XCTAssertEqual(library.continuing.map(\.playLabel), ["Resume", "Choose version"])
        var start: Double?
        for row in library.continuing {
            library.selection = row
            library.play(row) { _, at in start = start ?? at }
        }
        XCTAssertEqual(start, 900)
        XCTAssertEqual(plays.map { $0["edition"] as? String }, ["cut-2", nil])
        XCTAssertTrue(plays.allSatisfy { $0["version"] == nil })
        // Home, the library and the row of a related file say what the request does: only a film
        // without a known edition is asked about.
        for (row, play) in zip(library.continuing, plays) {
            let entry = HistoryEntry(
                source: MediaSource(kind: .url, location: "okpjellyfin://\(row.id)"), title: row.title, location: "",
                position: row.localStart, duration: row.duration, progress: 0, state: .progress, stateLabel: "", whenLabel: "",
                updatedAtUnix: 1, resumeFrom: row.localStart > 0 ? row.localStart : nil)
            let label = play["edition"] == nil ? "Choose version" : "Resume"
            XCTAssertEqual(WelcomeView.playbackLabel(entry, remote: row), label)
            XCTAssertEqual(row.playLabel, label)
            XCTAssertEqual(LocalEditionText.serverCaption(row).contains("Choose a version"), play["edition"] == nil)
            XCTAssertEqual(WelcomeView.playbackLabel(entry, remote: nil), entry.resumeFrom == nil ? "Play" : "Resume")
        }
    }

    func testRevisitingHomePicksUpDismissalsWithoutChangingTheViewingOrSync() {
        let title = movie()
        let data = profile.appendingPathComponent("data")
        var hidden = false
        let library = JellyfinLibrary { [profile] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility":
                if request["private_session"] as? Bool == true {
                    XCTAssertNil(request["viewing"])
                    reply(JellyfinReply())
                } else {
                    let config = request["viewing"] as? [String: Any]
                    XCTAssertEqual(config?["directory"] as? String, profile.path)
                    XCTAssertEqual(config?["data_directory"] as? String, data.path)
                    reply(JellyfinReply(viewing: true, writable: true, sync: false))
                }
            case "resume", "recent": reply(JellyfinReply(items: []))
            case "history":
                let home = JellyfinHome(continuing: hidden ? [] : [title], recent: [])
                reply(JellyfinReply(items: [title], home: home))
            default: XCTFail("Unexpected request")
            }
        }
        library.configureHistory(directory: profile, dataDirectory: data)
        library.connect(password: "fixture")
        XCTAssertEqual(library.items, [title])
        hidden = true
        library.revisitHome()
        XCTAssertTrue(library.items.isEmpty)
        XCTAssertEqual(library.viewingHistory, [title])
        XCTAssertFalse(library.syncEnabled)
        hidden = false
        library.revisitHome()
        XCTAssertEqual(library.items, [title])
        library.observePlayback(SessionSnapshot(), privateSession: true)
    }

    func testContinueRemovalUsesTheExactHistoryEventAndUndoReprojectsWithoutFetchingHistory() throws {
        let series = String(repeating: "c", count: 64)
        var episode = JellyfinTitle(id: "episode", title: "Arrival", kind: "Episode", series: "Island",
                                    overview: nil, year: nil, season: 1, episode: 2, duration: 1200,
                                    position: 240, progress: 0.2, artwork: false, lastPlayed: 1_790_000_000,
                                    remoteID: String(repeating: "b", count: 64), seriesID: series)
        var card = episode
        card.remoteID = nil
        card.seriesID = nil
        let other = movie()
        var reads = 0
        var edits: [HistoryAction] = []
        var changes = 0
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history":
                reads += 1
                reply(JellyfinReply(items: [other, episode], home: JellyfinHome(continuing: [card, other], recent: [])))
            case "home":
                reply(JellyfinReply(home: JellyfinHome(continuing: edits.count == 1 ? [other] : [card, other], recent: [])))
            default: XCTFail("Unexpected network request")
            }
        }
        library.editViewingHistory = { edits.append($0); return .history(result: .done) }
        library.viewingChanged = { changes += 1 }
        let original = card
        let target = try XCTUnwrap(library.removalTarget(card))
        library.removeFromContinue(card, target: target)
        XCTAssertEqual(library.items, [other])
        XCTAssertEqual(library.viewingHistory, [other, episode])
        XCTAssertNil(library.removalTarget(original))
        let undo = try XCTUnwrap(library.continueRemoval)
        library.undoContinueRemoval(undo)
        XCTAssertEqual(library.items.first, card)
        XCTAssertNil(library.continueRemoval)
        XCTAssertEqual(changes, 2)
        XCTAssertEqual(reads, 1)
        XCTAssertEqual(edits, [.setRemoteHidden(id: series, updatedAtUnix: 1_790_000_000, fromHistory: false, hidden: true),
                               .setRemoteHidden(id: series, updatedAtUnix: 1_790_000_000, fromHistory: false, hidden: false)])
        episode.lastPlayed = 1_790_000_020
        card.lastPlayed = episode.lastPlayed
        library.refreshViewingHistory()
        library.removeFromContinue(original, target: target)
        library.undoContinueRemoval(undo)
        XCTAssertEqual(edits.count, 2)
        XCTAssertEqual(library.items.first, card)
    }

    func testResumeOnlyRemovalSurvivesFailedHistoryAndLateActionsCannotCrossPrivacyBoundary() throws {
        let key = String(repeating: "d", count: 64)
        let row = #"{"id":"film","title":"The Sea","kind":"Movie","duration":100,"position":20,"progress":0.2,"artwork":false,"dismissalKey":"\#(key)","dismissalDate":1}"#
        let item = try JSONDecoder().decode(JellyfinTitle.self, from: Data(row.utf8))
        var edits: [HistoryAction] = []
        var delayed: ((JellyfinReply) -> Void)?
        var unavailable = true
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(viewing: true, writable: true))
            case "resume", "recent":
                let items = request["action"] as? String == "resume" ? [item] : []
                reply(JellyfinReply(items: items))
            case "history": reply(unavailable ? JellyfinReply(error: "Offline") : JellyfinReply(items: []))
            case "home": delayed = reply
            default: XCTFail("Unexpected request")
            }
        }
        library.configureHistory(directory: profile)
        library.editViewingHistory = { edits.append($0); return .history(result: .done) }
        library.connect(password: "fixture")
        XCTAssertEqual(library.viewingProblem, "Offline")
        unavailable = false
        library.refreshViewingHistory()
        XCTAssertNil(library.viewingProblem)
        let target = try XCTUnwrap(library.removalTarget(item))
        library.removeFromContinue(item, target: target)
        let undo = try XCTUnwrap(library.continueRemoval)
        library.observePlayback(SessionSnapshot(), privateSession: true)
        XCTAssertNil(library.continueRemoval)
        XCTAssertNil(library.removalTarget(item))
        library.observePlayback(SessionSnapshot(), privateSession: false)
        delayed?(JellyfinReply(home: JellyfinHome(continuing: [], recent: [])))
        library.undoContinueRemoval(undo)
        library.removeFromContinue(item, target: target)
        XCTAssertEqual(library.items, [item])
        XCTAssertEqual(edits, [.setRemoteHidden(id: key, updatedAtUnix: 1, fromHistory: false, hidden: true)])
    }

    func testHomeDetailsUseTheCurrentViewingRouteWithoutStartingPlayback() throws {
        let film = movie()
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [film]))
            case "logout": reply(JellyfinReply())
            default: XCTFail("Opening details must not start playback")
            }
        }
        var entry = try HistoryFixtures.localEntry()
        entry.remoteId = try XCTUnwrap(film.remoteID)
        let history = RecordingHistorySession()
        history.answer = { _ in .history(result: .welcomeShelf(privateSession: false, entries: [entry])) }
        let model = ContinueWatchingModel(session: history.link) { _, _ in XCTFail("Unexpected media open") }
        var visits = 0
        model.onOpenLibrary = { visits += 1 }
        model.refresh()
        XCTAssertNil(library.selection)
        model.showDetails(entry, in: library)
        XCTAssertEqual(visits, 1)
        XCTAssertEqual(library.selection, film)
        library.signOut()
        model.showDetails(entry, in: library)
        XCTAssertEqual(visits, 1)
        XCTAssertNil(library.selection)
        library.connect(password: "fixture")
        history.answer = { _ in .history(result: .welcomeShelf(privateSession: true, entries: [])) }
        model.refresh()
        model.showDetails(entry, in: library)
        model.onBrowseLibrary()
        XCTAssertEqual(visits, 1)
        XCTAssertNil(library.selection)
    }

    func testServerHistoryKeepsStableRouteAndLateRowsDoNotCrossAccounts() throws {
        let title = movie()
        var deliver: ((JellyfinReply) -> Void)?
        let library = session { request, reply in
            if request["action"] as? String == "history" { deliver = reply }
        }
        deliver?(JellyfinReply(items: [title]))
        let candidate = try XCTUnwrap(library.historyCandidates.first)
        XCTAssertEqual(candidate.title, title.title)
        XCTAssertEqual(candidate.position, 3120)
        XCTAssertEqual(candidate.previewFrom, 180)
        XCTAssertEqual(candidate.category, .movie)
        XCTAssertNil(candidate.device)
        XCTAssertEqual(library.remoteViewing(candidate.id), title)
        library.refreshViewingHistory()
        let late = deliver
        let epoch = library.consentEpoch
        library.signOut()
        library.connect(password: "fixture")
        late?(JellyfinReply(items: [title]))
        XCTAssertTrue(library.historyCandidates.isEmpty)
        XCTAssertNil(library.remoteViewing(candidate.id))
        library.setSyncEnabled(true, for: epoch)
        XCTAssertFalse(library.changingConsent)
        XCTAssertFalse(library.syncEnabled)
    }

    func testInvalidationObserversSeeTheAccountBoundaryBeforeDismissingSearch() {
        let title = movie()
        var pendingLookup: ((JellyfinReply) -> Void)?
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "lookup": pendingLookup = reply
            default: break
            }
        }
        var boundaries: [String] = []
        library.viewingChanged = { [weak library] in
            guard let library, library.viewingHistory.isEmpty else { return }
            XCTAssertTrue(library.items.isEmpty)
            XCTAssertNil(library.selection)
            if library.user == nil { boundaries.append("logout") }
            else if library.applyingVisibility { boundaries.append("visibility") }
            else { XCTFail("Old search results could still be visible") }
        }
        library.selectViewing(title)
        library.searchCatalogue("The Sea") { _ in XCTFail("Stale search result") }
        library.setShowAdult(true)
        pendingLookup?(JellyfinReply(items: [title]))
        library.selectViewing(title)
        library.signOut()
        XCTAssertEqual(boundaries, ["visibility", "logout"])
    }

    func testLateHistoryArtworkTasksCannotRequestImagesFromTheGuestCatalogue() {
        let item = JellyfinTitle(id: "visible", title: "Sea", kind: "Movie", series: nil, overview: nil,
                                 year: 2026, season: nil, episode: nil, duration: 7200, position: 55,
                                 progress: 0.01, artwork: true, backdrop: true, lastPlayed: 1_780_000_000,
                                 remoteID: String(repeating: "b", count: 64))
        var actions: [String] = []
        let library = session { request, reply in
            let action = request["action"] as? String ?? ""
            if action == "history" { reply(JellyfinReply(items: [item])) }
            else { actions.append(action) }
        }
        library.observePlayback(SessionSnapshot(), privateSession: true)
        library.posterAppeared(item)
        library.loadBackdrop(item)
        XCTAssertTrue(actions.isEmpty)
        library.observePlayback(SessionSnapshot(), privateSession: false)
        library.posterAppeared(item)
        library.loadBackdrop(item)
        XCTAssertEqual(actions, ["artworks", "backdrop"])
    }

    func testEOFRefreshesTheMountedMovieCardWithoutChangingTheYearScopeOrOrder() {
        let film = movie()
        let second = JellyfinTitle(id: "other", title: "Sky", kind: "Movie", series: nil, overview: nil, year: 2026,
                                   season: nil, episode: nil, duration: 7200, position: 12, progress: 0.002, artwork: false)
        var watched = film
        watched.played = true
        watched.lastPlayed = 1_790_000_000
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        var finished = false
        var pages = 0
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [finished ? watched : film]))
            case "movies":
                pages += 1
                let page = JellyfinPage(offset: 0, first: 1, last: 2, total: 2, previous: nil, next: nil)
                reply(JellyfinReply(items: [second, film], page: page))
            case "discover":
                let scoped = request["filter"] as? String == "started"
                let items = finished ? (scoped ? [second] : [watched, second]) : [second, film]
                reply(JellyfinReply(items: items, years: [2026]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe":
                finished = request["finished"] as? Bool == true
                reply(JellyfinReply(saved: true))
            default: XCTFail("Unexpected request")
            }
        }
        library.show(.movies)
        library.selectYear(2026)
        library.selectOrder(.shortest)
        library.selectScope(.started)
        library.selection = film
        library.play(film) { _, _ in }
        library.dismiss()
        library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: 7199, duration: 7200),
                                privateSession: false)
        library.observePlayback(SessionSnapshot(status: .ended, source: source, timePos: 7200,
                                                duration: 7200, endReason: .eof), privateSession: false)
        XCTAssertTrue(finished)
        XCTAssertEqual(library.year, 2026)
        XCTAssertEqual(library.scope, .started)
        XCTAssertEqual(library.order, .shortest)
        XCTAssertEqual(library.items.map(\.id), ["other", "film"])
        XCTAssertEqual(library.items.last?.played, true)
        library.project()
        XCTAssertEqual(library.items.map(\.id), ["other"])
        XCTAssertEqual(pages, 1)
    }

    func testFitIdentityTracksTheCurrentJellyfinEditionAcrossNewStreamGrants() throws {
        let title = movie()
        var sequence = 0
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "play":
                sequence += 1
                reply(JellyfinReply(stream: "okpjellyfin://route-\(sequence)/movie"))
            default: XCTFail("Unexpected request")
            }
        }
        var routes: [MediaSource] = []
        library.resumeViewing(title) { source, _ in routes.append(source) }
        let first = try XCTUnwrap(routes.first)
        let identity = try XCTUnwrap(library.playbackEdition(for: first))
        library.resumeViewing(title) { source, _ in routes.append(source) }
        let second = try XCTUnwrap(routes.last)
        XCTAssertNotEqual(first, second)
        XCTAssertNil(library.playbackEdition(for: first))
        XCTAssertEqual(library.playbackEdition(for: second), identity)
        library.observePlayback(SessionSnapshot(), privateSession: true)
        XCTAssertNil(library.playbackEdition(for: second))
        library.observePlayback(SessionSnapshot(), privateSession: false)
        library.resumeViewing(title) { source, _ in routes.append(source) }
        let third = try XCTUnwrap(routes.last)
        let newProfile = try XCTUnwrap(library.playbackEdition(for: third))
        XCTAssertNotEqual(newProfile, identity)
    }

    func testPlaybackUsesVerifiedPointEmitsFinalSampleAndPrivacyDisarmsOldReader() throws {
        let title = movie()
        let stream = "okpjellyfin://key/Jellyfin.mkv"
        var observations: [[String: Any]] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: stream, canResume: true, resumeAt: 3160, previewFrom: 175))
            case "observe": observations.append(request); reply(JellyfinReply(saved: true))
            default: XCTFail("Unexpected action")
            }
        }
        var starts: [Double] = []
        library.resumeViewing(title) { _, position in starts.append(position) }
        library.resumeViewing(title, preview: true) { _, position in starts.append(position) }
        XCTAssertEqual(starts, [3160, 175])
        let running = SessionSnapshot(status: .playing, source: MediaSource(kind: .url, location: stream),
                                      timePos: 180, duration: 7200)
        library.observePlayback(running, privateSession: false)
        library.observePlayback(SessionSnapshot(), privateSession: false)
        XCTAssertEqual(observations.compactMap { $0["stopped"] as? Bool }, [false, true])
        library.observePlayback(running, privateSession: true)
        XCTAssertTrue(library.viewingHistory.isEmpty)
        XCTAssertTrue(library.historyCandidates.isEmpty)
        XCTAssertFalse(library.canChangeSync)
        library.resumeViewing(title) { _, _ in XCTFail("A guest cannot resume from history") }
        library.observePlayback(running, privateSession: false)
        XCTAssertEqual(observations.count, 2)
    }

    func testQuitFlushesTheLastReadingOnceAndWaitsForTheFinalReplyOnMain() throws {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        var stops: [[String: Any]] = []
        var finish: ((JellyfinReply) -> Void)?
        var historyReads = 0
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": historyReads += 1; reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe":
                if request["stopped"] as? Bool == true { stops.append(request); finish = reply }
                else { reply(JellyfinReply()) }
            default: XCTFail("Unexpected request")
            }
        }
        XCTAssertFalse(library.flushViewingBeforeQuit { XCTFail("No playback") })
        library.resumeViewing(title) { _, _ in }
        for time in [3121.0, 3121.5] {
            library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: time, duration: 7200),
                                    privateSession: false)
        }
        let done = expectation(description: "Final store and reporting completed")
        done.expectedFulfillmentCount = 2
        var completed = 0
        for _ in 0..<2 {
            XCTAssertTrue(library.flushViewingBeforeQuit {
                XCTAssertTrue(Thread.isMainThread)
                completed += 1
                done.fulfill()
            })
        }
        XCTAssertEqual(completed, 0)
        XCTAssertEqual(stops.count, 1)
        XCTAssertEqual(stops.first?["position"] as? Double, 3121.5)
        XCTAssertEqual(stops.first?["finished"] as? Bool, false)
        let respond = try XCTUnwrap(finish)
        respond(JellyfinReply(saved: true, reported: true))
        wait(for: [done], timeout: 2)
        XCTAssertFalse(library.flushViewingBeforeQuit { XCTFail("Already saved") })
        XCTAssertEqual(historyReads, 1)
    }

    func testQuitWaitsForAnExistingStopWithoutRefreshingAnInvalidatedProfile() throws {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        var finish: ((JellyfinReply) -> Void)?
        var stops = 0
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe":
                if request["stopped"] as? Bool == true { stops += 1; finish = reply }
                else { reply(JellyfinReply()) }
            default: break
            }
        }
        library.resumeViewing(title) { _, _ in }
        library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: 3121, duration: 7200),
                                privateSession: false)
        library.observePlayback(SessionSnapshot(), privateSession: false)
        let done = expectation(description: "Stop callback delivered")
        XCTAssertTrue(library.flushViewingBeforeQuit { done.fulfill() })
        XCTAssertEqual(stops, 1)
        library.observePlayback(SessionSnapshot(), privateSession: true)
        XCTAssertFalse(library.flushViewingBeforeQuit { XCTFail("Private session") })
        let respond = try XCTUnwrap(finish)
        respond(JellyfinReply(error: "Stale error"))
        wait(for: [done], timeout: 2)
        XCTAssertNil(library.viewingProblem)
        XCTAssertTrue(library.historyCandidates.isEmpty)
    }

    /// #1827: Play Next gives the row to the queue of the session, with the choices of the page.
    func testPlayNextHandsItsRowToTheQueueAndSaysWhatIsNext() throws {
        let title = movie()
        var requests: [[String: Any]] = []
        var refuses = false
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: []))
            case "lookup": reply(JellyfinReply(items: [title]))
            case "queuerow":
                requests.append(request)
                reply(refuses ? JellyfinReply(error: "Choose another.") : JellyfinReply(queueStream: "okpjellyfin://row\(requests.count)/A.mkv"))
            default: break
            }
        }
        var rows: [MediaSource] = []
        library.playNext = { rows.append($0) }
        library.genre = "Drama"
        library.query = "Local search"
        library.searchCatalogue("The Sea") { items in
            XCTAssertEqual(items, [title])
            library.queueNext(title)
        }
        XCTAssertEqual(library.genre, "Drama")
        XCTAssertEqual(library.query, "Local search")
        XCTAssertEqual(requests.first?["id"] as? String, title.id)
        XCTAssertNil(requests.first?["stream"])
        XCTAssertEqual(rows.map(\.location), ["okpjellyfin://row1/A.mkv"])

        XCTAssertFalse(library.isUpNext(title), "the queue has not said so")
        library.queueChanged(playing: nil, next: rows[0])
        XCTAssertTrue(library.isUpNext(title))
        library.queueChanged(playing: nil, next: MediaSource(kind: .local, location: "/clip.mkv"))
        XCTAssertFalse(library.isUpNext(title), "something else is in front of it")

        refuses = true
        library.queueNext(title)
        XCTAssertEqual(rows.count, 1)
        XCTAssertEqual(library.problem, "Choose another.")
        library.queueChanged(playing: nil, next: rows[0])
        library.signOut()
        XCTAssertFalse(library.isUpNext(title))
    }

    func testTheNextEpisodeIsOfferedAfterOneThatCameFromTheQueue() {
        let episodes = (1...2).map { n in
            JellyfinTitle(id: "\(n)", title: "Episode \(n)", kind: "Episode", series: "Sea", overview: nil, year: nil,
                          season: 1, episode: n, duration: 1500, position: 0, progress: 0, artwork: false, nextEpisode: n == 2)
        }
        let row = MediaSource(kind: .url, location: "okpjellyfin://row/A.mkv")
        var asked: [String?] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [episodes[0]]))
            case "queuerow": reply(JellyfinReply(queueStream: row.location))
            case "following":
                asked.append(request["id"] as? String)
                reply(JellyfinReply(items: [episodes[1]]))
            default: break
            }
        }
        library.queueNext(episodes[0])
        let ended = SessionSnapshot(status: .ended, source: row, endReason: .eof)
        library.offerNextEpisode(for: ended)
        XCTAssertEqual(asked, [], "it has not played")
        // Another one of Play Next is behind it, or waits once this one is closed.
        library.queueChanged(playing: row, next: row)
        library.offerNextEpisode(for: ended)
        library.queueChanged(playing: nil, next: MediaSource(kind: .local, location: "/clip.mkv"))
        library.offerNextEpisode(for: ended)
        XCTAssertEqual(asked, [], "the viewer has chosen what comes next")
        library.queueChanged(playing: row, next: nil)
        XCTAssertEqual(library.playbackTitle(for: row), episodes[0])
        library.offerNextEpisode(for: ended)
        XCTAssertEqual(asked, ["1"])
        XCTAssertEqual(library.nextEpisode, episodes[1])
    }

    /// The viewer switches adult content while the row of Play Next is still on its way.
    func testAFilmThatIsAddedDuringANewPolicyStillComesIntoTheQueue() {
        let title = movie()
        var answers: [(JellyfinReply) -> Void] = []
        var added: [MediaSource] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "queuerow": answers.append(reply)
            default: break
            }
        }
        library.playNext = { added.append($0) }
        library.queueNext(title)
        library.setShowAdult(true)
        answers.first?(JellyfinReply(queueStream: "okpjellyfin://row/A.mkv"))
        XCTAssertEqual(added.map(\.location), ["okpjellyfin://row/A.mkv"])
        library.queueNext(title)
        library.signOut()
        answers.last?(JellyfinReply(queueStream: "okpjellyfin://row/B.mkv"))
        XCTAssertEqual(added.count, 1, "the account has gone")
    }

    /// Only a song of the library has a decoder of its own.
    func testAFilmThatWasAddedIsNoMusic() {
        let title = movie()
        var answers: [(JellyfinReply) -> Void] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "queuerow": answers.append(reply)
            default: break
            }
        }
        library.queueNext(title)
        XCTAssertFalse(library.musicIsOpen)
        answers.first?(JellyfinReply(queueStream: "okpjellyfin://row/A.mkv"))
        XCTAssertFalse(library.musicIsOpen)
    }
}

extension JellyfinViewingTests {
    /// #1787: the name of the place can be a former one, so the core says which file it is in.
    func testThePageChoosesTheFileThatTheKeptPlaceIsIn() throws {
        let row = #"{"id":"film","title":"Two cuts","kind":"Movie","duration":7200,"position":900,"progress":0.125,"artwork":false,"multiple":true,"edition":"former"}"#
        let item = try JSONDecoder().decode(JellyfinTitle.self, from: Data(row.utf8))
        let versions = try JSONDecoder().decode([JellyfinVersion].self, from: Data(#"""
        [{"id":"a","label":"MP4","revision":"one"},{"id":"b","label":"MKV","revision":"two","kept":true}]
        """#.utf8))
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [item]))
            case "details":
                let page = MovieDetails(key: "film", director: nil, certificate: nil, community: nil, critic: nil,
                                        links: [], cast: [], crew: [], chapters: [])
                reply(JellyfinReply(details: page, multiple: true, versions: versions))
            default: break
            }
        }
        library.selectViewing(item)
        library.loadDetails(item)
        XCTAssertEqual(library.chosen?.id, "b")
    }

    func testVerifiedCopyUsesChosenFileAndCancelsWhenPrivacyChanges() {
        let item = movie()
        let file = profile.appendingPathComponent("selected.mkv")
        var finish: ((JellyfinReply) -> Void)?
        var localSamples = 0
        var begins: [String] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [item]))
            case "details":
                let page = MovieDetails(key: "id", director: nil, certificate: nil, community: nil, critic: nil,
                                        links: [], cast: [], crew: [], chapters: [])
                reply(JellyfinReply(details: page, multiple: false,
                                    versions: [JellyfinVersion(id: "cut", label: "MKV", revision: "edition")]))
            case "verify":
                XCTAssertEqual(request["path"] as? String, file.path)
                XCTAssertEqual(request["report"] as? Bool, false)
                XCTAssertEqual(request["revision"] as? String, "edition")
                reply(JellyfinReply(ticket: "ticket", checked: 0, total: 4))
            case "compare": finish = reply
            case "observe":
                XCTAssertEqual(request["stream"] as? String, "okpverified://proof")
                XCTAssertNil(request["path"])
                localSamples += 1
                reply(JellyfinReply(saved: true))
            default: break
            }
        }
        library.filmEvent = { event in
            if event["event"] as? String == "begins" { begins.append(event["stream"] as? String ?? "") }
            return true
        }
        library.selectViewing(item)
        library.loadDetails(item)
        var opened: MediaSource?
        library.verifyLocal(file, for: item, report: true) { source, start in
            opened = source
            XCTAssertEqual(start, 3120)
        }
        finish?(JellyfinReply(stream: "okpverified://proof", resumeAt: 3120, identical: true))
        XCTAssertEqual(opened, MediaSource(kind: .local, location: file.path))
        library.observePlayback(SessionSnapshot(status: .playing, source: opened, timePos: 3130, duration: 7200),
                                privateSession: false)
        XCTAssertEqual(localSamples, 1)
        XCTAssertEqual(begins, ["okpverified://proof"])
        library.verifyLocal(file, for: item, report: false) { _, _ in XCTFail("Stale result") }
        library.observePlayback(SessionSnapshot(), privateSession: true)
        finish?(JellyfinReply(stream: "okpverified://late", resumeAt: 3120, identical: true))
        XCTAssertNil(library.comparisonProgress)
        XCTAssertEqual(localSamples, 1)
        XCTAssertFalse(library.canChangeSync)
    }

    /// A library whose requests are written down. `policy` holds back the answer to a change of the
    /// setting, and `answer` is that of the core to a sample.
    private final class Followed {
        var library: JellyfinLibrary!
        var actions: [String] = []
        var samples: [(stream: String, position: Double, stopped: Bool)] = []
        var answer = JellyfinReply(saved: true)
        var holdsPolicy = false
        var policy: (() -> Void)?
        var holdsStop = false
        var stop: (() -> Void)?
        var compared: ((JellyfinReply) -> Void)?
        let stream = MediaSource(kind: .url, location: "okpjellyfin://film/Jellyfin.mkv")

        func show(_ status: Status, _ source: MediaSource?, _ time: Double, isPrivate: Bool = false) {
            library.observePlayback(SessionSnapshot(status: status, source: source, timePos: time, duration: 7200,
                                                    endReason: status == .ended ? .eof : nil), privateSession: isPrivate)
        }
    }

    private func followed() -> Followed {
        let it = Followed()
        let title = movie()
        it.library = JellyfinLibrary { [unowned it] request, reply in
            let action = request["action"] as? String ?? ""
            it.actions.append(action)
            switch action {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility":
                let isPrivate = request["private_session"] as? Bool == true
                let settled = { reply(isPrivate ? JellyfinReply() : JellyfinReply(viewing: true, writable: true, sync: false)) }
                if it.holdsPolicy { it.policy = settled } else { settled() }
            case "history", "clearviewing": reply(JellyfinReply(items: [title]))
            case "resume", "recent": reply(JellyfinReply(items: []))
            case "details":
                let page = MovieDetails(key: "id", director: nil, certificate: nil, community: nil, critic: nil,
                                        links: [], cast: [], crew: [], chapters: [])
                reply(JellyfinReply(details: page, multiple: false,
                                    versions: [JellyfinVersion(id: "cut", label: "MKV", revision: "edition")]))
            case "verify": reply(JellyfinReply(ticket: "ticket", checked: 0, total: 4))
            case "compare": it.compared = reply
            case "observe":
                let stopped = request["stopped"] as? Bool == true
                it.samples.append((request["stream"] as? String ?? "", request["position"] as? Double ?? -1, stopped))
                if stopped, it.holdsStop { it.stop = { reply(it.answer) } } else { reply(it.answer) }
            default: break
            }
        }
        it.library.configureHistory(directory: profile)
        it.library.connect(password: "fixture")
        return it
    }

    /// The film plays from a local copy that was just verified, up to 3130.
    private func followedCopy() throws -> (Followed, MediaSource) {
        let it = followed()
        let title = movie()
        it.library.selectViewing(title)
        it.library.loadDetails(title)
        var opened: MediaSource?
        it.library.verifyLocal(profile.appendingPathComponent("copy.mkv"), for: title, report: true) { source, _ in
            opened = source
        }
        try XCTUnwrap(it.compared)(JellyfinReply(stream: "okpverified://proof", resumeAt: 3120, identical: true))
        let file = try XCTUnwrap(opened)
        it.show(.playing, file, 3130)
        XCTAssertEqual(it.samples.map(\.position), [3130])
        return (it, file)
    }

    func testAVerifiedCopyIsFollowedToItsEndOverChangesOfTheAdultSetting() throws {
        let (it, file) = try followedCopy()
        it.library.setShowAdult(true)
        it.show(.playing, file, 4000)
        it.library.setShowAdult(false)
        it.show(.playing, file, 4500)
        it.show(.ended, file, 4600)
        XCTAssertEqual(it.samples.map(\.position), [3130, 4000, 4500, 4600])
        XCTAssertEqual(it.samples.map(\.stopped), [false, false, false, true])
        XCTAssertEqual(Set(it.samples.map(\.stream)), ["okpverified://proof"])
        XCTAssertNil(it.library.viewingProblem)
    }

    func testACopyThatTheNewPolicyHidesIsAskedAboutOnce() throws {
        let (it, file) = try followedCopy()
        it.library.setShowAdult(true)
        it.answer = JellyfinReply(error: "Your place in this film is not kept from here on.")
        for time in [4000.0, 4001, 4002] { it.show(.playing, file, time) }
        XCTAssertEqual(it.samples.map(\.position), [3130, 4000])
        XCTAssertNotNil(it.library.viewingProblem)
    }

    func testACopyIsNotFollowedInAPrivateSessionNorAfterIt() throws {
        let (it, file) = try followedCopy()
        it.show(.playing, file, 4000, isPrivate: true)
        it.show(.playing, file, 4500)
        it.show(.ended, file, 4600)
        XCTAssertEqual(it.samples.map(\.position), [3130])
    }

    func testACopyClearedWhileThePolicyIsOnItsWayIsNotFollowedAgain() throws {
        let (it, file) = try followedCopy()
        it.holdsPolicy = true
        it.library.setShowAdult(true)
        it.library.clearViewingHistory()
        try XCTUnwrap(it.policy)()
        it.show(.playing, file, 4000)
        it.show(.ended, file, 4600)
        XCTAssertEqual(it.samples.map(\.position), [3130])
    }

    func testTheFilmThatAChangeOfThePolicyClosesKeepsItsLastPlace() {
        for byRefresh in [false, true] {
            let it = followed()
            if !byRefresh { it.library.setShowAdult(true) }
            it.show(.playing, it.stream, 500)
            it.show(.playing, it.stream, 512) // too soon after the one before to be sent
            it.actions = []
            if byRefresh {
                it.library.privateLibraries = { ["newly hidden"] }
                it.library.refresh()
            } else {
                it.library.setShowAdult(false)
            }
            XCTAssertEqual(it.actions.prefix(2), ["observe", "visibility"], "by refresh: \(byRefresh)")
            XCTAssertEqual(it.samples.map(\.position), [500, 512])
            XCTAssertEqual(it.samples.last?.stopped, true)
            it.show(.idle, nil, 0)
            XCTAssertEqual(it.samples.count, 2)
        }
        // It plays on when the setting is switched on: nothing is stopped.
        let it = followed()
        it.show(.playing, it.stream, 500)
        it.library.setShowAdult(true)
        XCTAssertEqual(it.samples.map(\.stopped), [false])
    }

    func testASignOutDuringAFilmKeepsItsLastPlaceAndAQuitWaitsForIt() throws {
        let it = followed()
        it.show(.playing, it.stream, 500)
        it.show(.playing, it.stream, 512)
        it.actions = []
        it.holdsStop = true
        it.library.signOut()
        XCTAssertEqual(it.actions, ["observe", "logout"])
        XCTAssertEqual(it.samples.last?.position, 512)
        XCTAssertEqual(it.samples.last?.stopped, true)
        let done = expectation(description: "The place is written")
        XCTAssertTrue(it.library.flushViewingBeforeQuit { done.fulfill() })
        // The login is over: its late answer changes nothing here.
        it.answer = JellyfinReply(error: "Sign in again.", expired: true)
        try XCTUnwrap(it.stop)()
        wait(for: [done], timeout: 2)
        XCTAssertNil(it.library.problem)
        XCTAssertNil(it.library.viewingProblem)
        XCTAssertEqual(it.actions, ["observe", "logout"])
    }

    func testNothingClearedOrPrivateIsSentWhenThePolicyClosesTheFilm() {
        let cleared = followed()
        cleared.library.setShowAdult(true)
        cleared.show(.playing, cleared.stream, 500)
        cleared.library.clearViewingHistory()
        cleared.show(.playing, cleared.stream, 512)
        cleared.library.setShowAdult(false)
        cleared.library.signOut()
        XCTAssertEqual(cleared.samples.map(\.position), [500])

        let guest = followed()
        guest.library.setShowAdult(true)
        guest.show(.playing, guest.stream, 500)
        guest.show(.playing, guest.stream, 512, isPrivate: true) // it switches the setting off, too
        guest.show(.playing, guest.stream, 520, isPrivate: true)
        guest.library.signOut()
        XCTAssertEqual(guest.samples.map(\.position), [500])
    }

    func testNextEpisodeDoesNotAutoplayAndAnUnrelatedOpenCancelsIt() {
        let episode = { (n: Int) in
            JellyfinTitle(id: String(n), title: "Episode \(n)", kind: "Episode", series: "Train",
                          overview: nil, year: nil, season: 1, episode: n, duration: 1500,
                          position: n == 4 ? 810 : 0, progress: 0, artwork: false,
                          lastPlayed: 12345, remoteID: String(repeating: String(n), count: 64), nextEpisode: n == 5)
        }
        var plays = 0
        let source = MediaSource(kind: .url, location: "okpjellyfin://episode/movie.mp4")
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [episode(4)]))
            case "play":
                plays += 1
                reply(JellyfinReply(stream: source.location, canResume: true))
            case "following": reply(JellyfinReply(items: [episode(5)]))
            default: break
            }
        }
        library.resumeViewing(episode(4)) { _, _ in }
        library.offerNextEpisode(for: SessionSnapshot(status: .ended, source: source, endReason: .eof))
        XCTAssertEqual(library.nextEpisode, episode(5))
        XCTAssertEqual(plays, 1)
        library.observePlayback(SessionSnapshot(status: .opening, source: MediaSource(kind: .local, location: "clip")),
                                privateSession: false)
        XCTAssertNil(library.nextEpisode)
        XCTAssertEqual(plays, 1)
    }
}

extension JellyfinViewingTests {
    func testTheOfferedEpisodeWithSeveralVersionsIsStillTheNextOneUnlessTheViewerLeavesItsPage() throws {
        let titles = (4...6).map { n in
            JellyfinTitle(id: String(n), title: "Episode \(n)", kind: "Episode", series: "Train", overview: nil, year: nil,
                          season: 1, episode: n, duration: 1500, position: 0, progress: 0, artwork: false, nextEpisode: n == 5)
        }
        func opened(_ meanwhile: (JellyfinLibrary) -> Void) throws -> (followed: [MediaSource], opened: MediaSource?) {
            let library = session { request, reply in
                switch request["action"] as? String {
                case "history": reply(JellyfinReply(items: titles))
                case "following": reply(JellyfinReply(items: [titles[1]]))
                case "play" where request["id"] as? String == "5" && request["version"] == nil:
                    reply(JellyfinReply(versions: ["A", "B"].map { JellyfinVersion(id: $0, label: $0) }))
                case "play": reply(JellyfinReply(stream: "okpjellyfin://" + (request["id"] as? String ?? "") + "/movie.mp4", canResume: false))
                default: break
                }
            }
            var followed: [MediaSource] = [], last: MediaSource?
            library.nextEpisodeOpens = { followed.append($0) }
            library.resumeViewing(titles[0]) { source, _ in last = source }
            library.offerNextEpisode(for: SessionSnapshot(status: .ended, source: last, endReason: .eof))
            library.playNextEpisode { _, _ in XCTFail("A version needs to be chosen") }
            XCTAssertEqual(followed, [])
            meanwhile(library)
            if library.selection != titles[1] || library.versions.isEmpty {
                library.selection = titles[1]
                library.play(titles[1]) { _, _ in }
            }
            library.play(titles[1], version: try XCTUnwrap(library.versions.last)) { source, _ in last = source }
            // The same page again is no next episode any more.
            library.play(titles[1], version: try XCTUnwrap(library.versions.last)) { _, _ in }
            return (followed, last)
        }
        let next = try opened { _ in }
        XCTAssertEqual(next.followed.map(\.location), ["okpjellyfin://5/movie.mp4"])
        XCTAssertEqual(next.followed.first, next.opened)
        let left = try opened { $0.selection = nil }
        XCTAssertEqual(left.followed, [], "the viewer left the page")
        let another = try opened { library in
            library.selection = titles[2]
            library.play(titles[2]) { _, _ in }
        }
        XCTAssertEqual(another.followed, [], "the viewer opened another episode")
        for other in [MediaSource(kind: .url, location: "okpjellyfin://playlist/movie.mp4"), MediaSource(kind: .local, location: "/clip.mkv")] {
            let elsewhere = try opened { library in
                library.observePlayback(SessionSnapshot(status: .opening, source: other), privateSession: false)
            }
            XCTAssertEqual(elsewhere.followed, [], "\(other.location) came from elsewhere")
        }
        let closed = try opened { $0.observePlayback(SessionSnapshot(), privateSession: false) }
        XCTAssertEqual(closed.followed.count, 1, "the film before only closed")
    }

    func testRefreshDoesNotForgetTheQueueOrCurrentPlaybackOrPendingStop() throws {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        var stop: ((JellyfinReply) -> Void)?
        var samples: [Double] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe":
                samples.append(request["position"] as? Double ?? -1)
                if request["stopped"] as? Bool == true { stop = reply }
                else { reply(JellyfinReply()) }
            default: break
            }
        }
        let epoch = library.consentEpoch
        library.hasPlaylistStreams = { true }
        library.refresh()
        XCTAssertNotNil(library.problem, "a film of the library is in the queue")
        library.hasPlaylistStreams = { false }
        library.resumeViewing(title) { _, _ in }
        library.refresh()
        library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: 3121, duration: 7200),
                                privateSession: false)
        library.refresh()
        library.observePlayback(SessionSnapshot(status: .ended, source: source, timePos: 3130, duration: 7200),
                                privateSession: false)
        library.refresh()
        XCTAssertEqual(samples, [3121, 3130])
        XCTAssertEqual(epoch, library.consentEpoch)
        try XCTUnwrap(stop)(JellyfinReply(saved: true))
        library.refresh()
        XCTAssertNotEqual(epoch, library.consentEpoch)
    }
}

extension JellyfinViewingTests {
    func testTheClockWaitsForASilentServerButAPauseDoesNot() {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        var samples: [Double] = []
        var answers: [(JellyfinReply) -> Void] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe": samples.append(request["position"] as? Double ?? -1); answers.append(reply)
            default: break
            }
        }
        func show(_ status: Status, at time: Double) {
            library.observePlayback(SessionSnapshot(status: status, source: source, timePos: time, duration: 7200),
                                    privateSession: false)
        }
        library.resumeViewing(title) { _, _ in }
        show(.playing, at: 3150)
        Thread.sleep(forTimeInterval: 1.1) // the next checkpoint is due
        show(.playing, at: 3151)
        XCTAssertEqual(samples, [3150])
        show(.paused, at: 3152)
        XCTAssertEqual(samples, [3150, 3152])
        show(.playing, at: 3153) // two are on their way
        XCTAssertEqual(samples, [3150, 3152])
        answers[0](JellyfinReply(error: "Jellyfin is unavailable.", watching: true))
        XCTAssertEqual(samples, [3150, 3152, 3153])
        answers[1](JellyfinReply(saved: true))
        answers[2](JellyfinReply(saved: true))
        Thread.sleep(forTimeInterval: 1.1)
        show(.playing, at: 3154)
        XCTAssertEqual(samples, [3150, 3152, 3153, 3154])
    }

    func testAFilmThatBuffersFirstIsFollowedWithoutAProblem() {
        var playing: [Bool] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: []))
            case "observe":
                let plays = request["playing"] as? Bool == true
                playing.append(plays)
                reply(plays ? JellyfinReply(saved: true) : JellyfinReply(watching: true)) // as the core answers
            default: break
            }
        }
        let source = MediaSource(kind: .url, location: "okpjellyfin://back/Jellyfin.mkv")
        for buffering in [true, false] {
            library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: 60, duration: 7200,
                                                    buffering: buffering), privateSession: false)
        }
        XCTAssertEqual(playing, [false, true])
        XCTAssertNil(library.viewingProblem)
    }

    func testAFilmFromAPrivateSessionIsFollowedOnceItIsOpenedAgain() {
        var samples: [Double] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: []))
            case "observe": samples.append(request["position"] as? Double ?? -1); reply(JellyfinReply(saved: true))
            default: break
            }
        }
        let source = MediaSource(kind: .url, location: "okpjellyfin://back/Jellyfin.mkv")
        func show(_ time: Double, isPrivate: Bool) {
            library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: time, duration: 7200),
                                    privateSession: isPrivate)
        }
        show(60, isPrivate: true)
        show(90, isPrivate: false)
        show(91, isPrivate: false)
        XCTAssertEqual(samples, [])
        library.observePlayback(SessionSnapshot(), privateSession: false) // the player closed it
        show(60, isPrivate: false)
        XCTAssertEqual(samples, [60])
    }

    func testAFilmThatOpensWhileTheHistoryIsClearedStartsOver() throws {
        let title = movie()
        var opened: ((JellyfinReply) -> Void)?
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history", "clearviewing": reply(JellyfinReply(items: [title]))
            case "play": opened = reply
            default: break
            }
        }
        var starts: [Double] = []
        library.resumeViewing(title) { _, start in starts.append(start) }
        library.clearViewingHistory()
        try XCTUnwrap(opened)(JellyfinReply(stream: "okpjellyfin://key/Jellyfin.mkv", canResume: true, resumeAt: 3160))
        XCTAssertEqual(starts, [0])
    }

    func testClearingTellsTheCoreOfTheOpenFilmAtOnceAndANewSourceBeginsAlsoPaused() {
        let library = session { request, reply in
            if ["history", "observe", "clearviewing"].contains(request["action"] as? String) { reply(JellyfinReply()) }
        }
        var told: [[String: Any]] = []
        library.filmEvent = { told.append($0); return true }
        func show(_ status: Status, _ stream: String) {
            library.observePlayback(SessionSnapshot(status: status, source: MediaSource(kind: .url, location: stream),
                                                    timePos: 60, duration: 7200), privateSession: false)
        }
        // The last launch's film is back, paused. The viewer clears the history and presses Play.
        show(.opening, "okpjellyfin://back/Jellyfin.mkv")
        show(.paused, "okpjellyfin://back/Jellyfin.mkv")
        XCTAssertEqual(told.map { $0["event"] as? String }, ["begins"])
        told = []
        library.clearViewingHistory()
        XCTAssertEqual(told.count, 1)
        XCTAssertEqual(told.first?["event"] as? String, "cleared")
        XCTAssertEqual(told.first?["directory"] as? String, profile.path)
        XCTAssertEqual(told.first?["streams"] as? [String], ["okpjellyfin://back/Jellyfin.mkv"])
        XCTAssertEqual(told.first?["signed_in"] as? Bool, true)
        show(.playing, "okpjellyfin://back/Jellyfin.mkv")
        XCTAssertEqual(told.count, 1)
        // The next one of the queue, and the first one again while the player is paused.
        for (stream, status) in [("okpjellyfin://next/Jellyfin.mkv", Status.playing),
                                 ("okpjellyfin://back/Jellyfin.mkv", .paused)] {
            show(.opening, stream)
            show(status, stream)
            XCTAssertEqual(told.last?["event"] as? String, "begins")
            XCTAssertEqual(told.last?["stream"] as? String, stream)
        }
    }

    func testClearingKeepsTheSavedSignInThatIsOnlyAway() throws {
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "restore": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply(viewing: true, writable: true, sync: false))
            case "resume", "recent", "history", "clearviewing": reply(JellyfinReply(items: []))
            default: break
            }
        }
        library.configureHistory(directory: profile)
        var signedIn: [Bool?] = []
        library.filmEvent = { event in
            if event["event"] as? String == "cleared" { signedIn.append(event["signed_in"] as? Bool) }
            return true
        }
        let store = WaitingSignIn()
        library.configureSignInStore(store)
        XCTAssertTrue(library.restoring)
        library.clearViewingHistory()
        XCTAssertEqual(signedIn, [true], "the sign-in is still being read")

        try XCTUnwrap(store.answer)(.failure(JellyfinStoreError.locked))
        XCTAssertTrue(library.canRetryRestore)
        library.clearViewingHistory()
        XCTAssertEqual(signedIn, [true, true], "the sign-in could not be read yet")

        library.retryRestore()
        try XCTUnwrap(store.answer)(.success(JellyfinSavedSession(server: "https://jellyfin.example.invalid",
                                                                  credential: "fixture")))
        XCTAssertEqual(library.user, "Viewer")
        library.observePlayback(SessionSnapshot(status: .idle), privateSession: true)
        XCTAssertNil(library.user)
        library.clearViewingHistory()
        XCTAssertEqual(signedIn, [true, true, true], "a private session only detaches the sign-in")
    }

    func testClearingAfterASignOutSaysThatNobodyIsSignedIn() {
        let library = session { request, reply in
            if request["action"] as? String == "history" { reply(JellyfinReply(items: [])) }
        }
        var told: [[String: Any]] = []
        library.filmEvent = { told.append($0); return true }
        XCTAssertEqual(library.user, "Viewer")
        library.signOut()
        library.clearViewingHistory()
        XCTAssertEqual(told.map { $0["event"] as? String }, ["cleared"])
        XCTAssertEqual(told.first?["signed_in"] as? Bool, false)
    }

    func testAFilmTheCoreNoLongerKnowsIsNoProblemOfTheHistory() {
        var samples = 0
        var answer = JellyfinReply(error: "Not available.", expired: false, unknown: true)
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: []))
            case "observe": samples += 1; reply(answer)
            default: break
            }
        }
        func show(_ stream: String) {
            library.observePlayback(SessionSnapshot(status: .playing, source: MediaSource(kind: .url, location: stream),
                                                    timePos: 60, duration: 7200), privateSession: false)
        }
        show("okpjellyfin://one/Jellyfin.mkv")
        show("okpjellyfin://one/Jellyfin.mkv")
        XCTAssertEqual(samples, 1)
        XCTAssertNil(library.viewingProblem)
        answer = JellyfinReply(error: "Could not save the place.")
        show("okpjellyfin://two/Unavailable") // Retry opened it
        XCTAssertEqual(samples, 2)
        XCTAssertNotNil(library.viewingProblem)
    }

    /// #1760: the film goes on in the same stream, and each round was watched. Not in a private session.
    func testAFilmThatRepeatsIsWatchedEachRoundAndFollowedOn() {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        var samples: [[String: Any]] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe": samples.append(request); reply(JellyfinReply(saved: true))
            default: break
            }
        }
        let again = EventBatch(schemaVersion: 1, events: [.filmRepeated])
        func show(_ place: Double, guest: Bool = false, batch: EventBatch? = nil) {
            library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: place, duration: 7200),
                                    privateSession: guest, batch: batch)
        }
        library.resumeViewing(title) { _, _ in }
        show(7199)
        for _ in 0..<2 { show(0, batch: again) }
        let ends = samples.filter { $0["finished"] as? Bool == true }
        XCTAssertEqual(ends.count, 2)
        XCTAssertTrue(ends.allSatisfy { $0["stopped"] as? Bool == false && $0["position"] as? Double == 7200 })
        XCTAssertFalse(samples.contains { $0["stopped"] as? Bool == true })
        show(0, guest: true, batch: again)
        XCTAssertEqual(samples.filter { $0["finished"] as? Bool == true }.count, 2)
    }

    /// Two rounds and a start that failed can come in one batch: each round was watched, and then it stopped.
    func testRoundsAreToldInOrderBeforeTheFailureOfTheNext() {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        var samples: [[String: Any]] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe": samples.append(request); reply(JellyfinReply(saved: true))
            default: break
            }
        }
        library.resumeViewing(title) { _, _ in }
        library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: 7199, duration: 7200),
                                privateSession: false)
        samples = []
        let batch = EventBatch(schemaVersion: 1, events: [
            .filmRepeated, .filmRepeated, .error(kind: .loadFailed, message: "Gone", requestId: nil),
        ])
        library.observePlayback(SessionSnapshot(status: .ended, source: source, timePos: 0, duration: 7200,
                                                endReason: .error), privateSession: false, batch: batch)
        XCTAssertEqual(samples.map { $0["finished"] as? Bool }, [true, true, false])
        XCTAssertEqual(samples.map { $0["stopped"] as? Bool }, [false, false, true])
    }

    /// #1762: the player was last seen at the target of a seek that never arrived.
    func testAFilmThatIsCutShortKeepsThePlaceThatWasPlayed() {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        var stops: [[String: Any]] = []
        var lists = 0
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": lists += 1; reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe":
                if request["stopped"] as? Bool == true { stops.append(request) }
                reply(JellyfinReply())
            default: break
            }
        }
        library.resumeViewing(title) { _, _ in }
        library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: 5000, duration: 7200),
                                privateSession: false)
        lists = 0
        let batch = EventBatch(schemaVersion: 1, events: [
            .filmCutShort(place: 3150), .error(kind: .loadFailed, message: "Lost", requestId: nil),
        ])
        library.observePlayback(SessionSnapshot(status: .ended, source: source, timePos: 7200, duration: 7200,
                                                endReason: .error), privateSession: false, batch: batch)
        XCTAssertEqual(stops.map { $0["position"] as? Double }, [3150])
        XCTAssertEqual(stops.map { $0["finished"] as? Bool }, [false])
        XCTAssertEqual(lists, 1, "the shelves are read again, also when nothing new was written")
    }

    func testLeavingDuringASeekKeepsOnlyARecentTarget() {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        for leave in ["close", "stop", "switch", "quit", "late", "another seek"] {
            var stops: [Double] = []
            let library = session { request, reply in
                switch request["action"] as? String {
                case "history": reply(JellyfinReply(items: [title]))
                case "play": reply(JellyfinReply(stream: source.location))
                case "observe":
                    if request["stopped"] as? Bool == true, let place = request["position"] as? Double {
                        stops.append(place)
                    }
                    reply(JellyfinReply(saved: true))
                default: break
                }
            }
            var now = 10.0
            library.seekClock = { now }
            library.resumeViewing(title) { _, _ in }
            var film = SessionSnapshot(status: .playing, source: source, timePos: 400, duration: 7200)
            library.observePlayback(film, privateSession: false)
            film.status = .paused
            library.observePlayback(film, privateSession: false)
            film.seeking = true
            film.timePos = 1900
            library.observePlayback(film, privateSession: false)
            if leave == "late" || leave == "another seek" {
                now += 10
                if leave == "another seek" { film.timePos = 2000 }
                library.observePlayback(film, privateSession: false)
            }
            XCTAssertTrue(stops.isEmpty)
            switch leave {
            case "quit": XCTAssertTrue(library.flushViewingBeforeQuit {})
            case "stop":
                film.status = .ended
                film.endReason = .stopped
                library.observePlayback(film, privateSession: false)
            case "switch":
                let other = MediaSource(kind: .local, location: "other.mkv")
                library.observePlayback(SessionSnapshot(status: .opening, source: other), privateSession: false)
            default: library.observePlayback(SessionSnapshot(), privateSession: false)
            }
            XCTAssertEqual(stops, [leave == "late" ? 400 : leave == "another seek" ? 2000 : 1900], leave)
        }
    }

    /// The server hangs while the viewer seeks. Buffering looks like a pause then, which is told at once.
    func testNothingIsToldOfAPlaceThatASeekHasNotReached() {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        let next = MediaSource(kind: .url, location: "okpjellyfin://two/Jellyfin.mkv")
        var places: [Double?] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe": places.append(request["position"] as? Double); reply(JellyfinReply(saved: true))
            default: break
            }
        }
        func shows(_ position: Double, seeking: Bool = false, buffering: Bool = false, of source: MediaSource? = nil, _ events: [Event] = []) {
            var snapshot = SessionSnapshot(status: .playing, source: source, timePos: position, duration: 7200)
            (snapshot.seeking, snapshot.buffering) = (seeking, buffering)
            library.observePlayback(snapshot, privateSession: false, batch: EventBatch(schemaVersion: 1, events: events))
        }
        library.resumeViewing(title) { _, _ in }
        shows(3150, of: source)
        shows(5000, seeking: true, of: source)
        shows(5000, seeking: true, buffering: true, of: source)
        XCTAssertEqual(places, [3150])
        // It broke, and the viewer has opened another film by the time that is told.
        shows(1, of: next, [.filmCutShort(place: 3151)])
        XCTAssertEqual(places.prefix(2), [3150, 3151])
    }

    /// #1815: the queue opens the next film at once, and the snapshot is of that one already.
    func testAnEndIsToldOnceForTheFilmItNames() {
        let title = movie()
        let first = MediaSource(kind: .url, location: "okpjellyfin://one/Jellyfin.mkv")
        let next = MediaSource(kind: .url, location: "okpjellyfin://two/Jellyfin.mkv")
        let third = MediaSource(kind: .url, location: "okpjellyfin://three/Jellyfin.mkv")
        let song = MediaSource(kind: .url, location: "okpjellyfin://song/Music.flac")
        let file = MediaSource(kind: .local, location: "/films/other.mkv")
        let web = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=0123456789a")
        func end(of source: MediaSource, _ duration: Double? = 7200) -> Event { .filmEnded(source: source, duration: duration) }
        let lost = Event.error(kind: .loadFailed, message: "Lost", requestId: nil)
        let one = "okpjellyfin://one/Jellyfin.mkv", two = "okpjellyfin://two/Jellyfin.mkv"
        let cases: [(String, Status, MediaSource, EndReason?, [Event], [String], [String])] = [
            // What the player shows next, the batch, whose end is told, and who is left without one.
            ("the queue goes on", .opening, next, nil, [end(of: first)], [one], []),
            ("the last row", .ended, first, .eof, [end(of: first)], [one], []),
            ("left with Next", .opening, next, nil, [], [], [one]),
            ("a short one follows and ends too", .opening, third, nil, [end(of: first), end(of: next, 4)], [one, two], []),
            ("left, and the next one ends", .ended, next, .eof, [end(of: next, 4)], [two], [one]),
            ("the next one fails", .ended, next, .error, [end(of: first), lost], [one], []),
            ("it breaks off", .ended, first, .error, [.filmCutShort(place: 3150), lost], [], [one]),
            ("a song, a file and a page end", .opening, next, nil, [end(of: song), end(of: file), end(of: web)], [], [one]),
            ("no length is known of the short one", .opening, third, nil, [end(of: first), end(of: next, nil)], [one], []),
        ]
        for (name, status, source, reason, events, ended, left) in cases {
            for guest in [false, true] {
                var samples: [[String: Any]] = []
                let library = session { request, reply in
                    switch request["action"] as? String {
                    case "history": reply(JellyfinReply(items: [title]))
                    case "play": reply(JellyfinReply(stream: first.location))
                    case "observe": samples.append(request); reply(JellyfinReply(saved: true))
                    default: break
                    }
                }
                library.resumeViewing(title) { _, _ in }
                library.observePlayback(SessionSnapshot(status: .playing, source: first, timePos: 7195, duration: 7200),
                                        privateSession: false)
                samples = []
                library.observePlayback(SessionSnapshot(status: status, source: source, endReason: reason),
                                        privateSession: guest, batch: EventBatch(schemaVersion: 1, events: events))
                let stops = samples.filter { $0["stopped"] as? Bool == true }
                let finished = stops.filter { $0["finished"] as? Bool == true }
                if guest {
                    XCTAssertTrue(finished.isEmpty, "\(name), private")
                    continue
                }
                XCTAssertEqual(finished.map { $0["stream"] as? String }, ended, name)
                XCTAssertTrue(finished.allSatisfy { $0["position"] as? Double == $0["duration"] as? Double }, name)
                XCTAssertEqual(stops.filter { $0["finished"] as? Bool == false }.map { $0["stream"] as? String }, left, name)
            }
        }
    }

    /// The only one that repeats and has to be opened again is followed on, as in its open stream.
    func testAFilmThatEndsAndOpensAgainIsFollowedOn() {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        var samples: [[String: Any]] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe": samples.append(request); reply(JellyfinReply(saved: true))
            default: break
            }
        }
        library.resumeViewing(title) { _, _ in }
        library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: 7195, duration: 7200),
                                privateSession: false)
        samples = []
        library.observePlayback(SessionSnapshot(status: .opening, source: source), privateSession: false,
                                batch: EventBatch(schemaVersion: 1, events: [.filmEnded(source: source, duration: 7200)]))
        XCTAssertEqual(samples.map { $0["finished"] as? Bool }, [true])
        XCTAssertEqual(samples.map { $0["stopped"] as? Bool }, [false])
        library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: 1, duration: 7200),
                                privateSession: false)
        XCTAssertEqual(samples.last?["position"] as? Double, 1)
        XCTAssertEqual(samples.last?["finished"] as? Bool, false)
    }

    /// A round and the step to the next film can come in one batch.
    func testTheLastRoundOfAFilmIsNotGivenToTheNext() {
        let title = movie()
        let first = MediaSource(kind: .url, location: "okpjellyfin://one/Jellyfin.mkv")
        let next = MediaSource(kind: .url, location: "okpjellyfin://two/Jellyfin.mkv")
        var ends: [String?] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: first.location))
            case "observe":
                if request["finished"] as? Bool == true { ends.append(request["stream"] as? String) }
                reply(JellyfinReply(saved: true))
            default: break
            }
        }
        library.resumeViewing(title) { _, _ in }
        library.observePlayback(SessionSnapshot(status: .playing, source: first, timePos: 7199, duration: 7200),
                                privateSession: false)
        library.observePlayback(SessionSnapshot(status: .playing, source: next, timePos: 1, duration: 5400),
                                privateSession: false, batch: EventBatch(schemaVersion: 1, events: [.filmRepeated]))
        XCTAssertEqual(ends, [first.location])
    }

    /// #1760: a round that ends while a new content policy is on its way is told once the policy is there.
    func testARoundThatEndsUnderANewPolicyIsNotLost() {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        var samples: [[String: Any]] = []
        var policies: [(JellyfinReply) -> Void] = []
        var holds = false
        let library = JellyfinLibrary { [profile] request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility":
                XCTAssertNotNil(profile)
                if holds { policies.append(reply) } else { reply(JellyfinReply(viewing: true, writable: true)) }
            case "resume", "recent": reply(JellyfinReply(items: []))
            case "history": reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe": samples.append(request); reply(JellyfinReply(saved: true))
            default: break
            }
        }
        library.configureHistory(directory: profile)
        library.connect(password: "fixture")
        func show(_ place: Double, batch: EventBatch? = nil) {
            library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: place, duration: 7200),
                                    privateSession: false, batch: batch)
        }
        library.resumeViewing(title) { _, _ in }
        show(7199)
        holds = true
        library.setShowAdult(true)
        XCTAssertEqual(policies.count, 1)
        samples = []
        show(0, batch: EventBatch(schemaVersion: 1, events: [.filmRepeated]))
        show(3)
        XCTAssertTrue(samples.isEmpty)
        policies.first?(JellyfinReply(viewing: true, writable: true))
        XCTAssertEqual(samples.map { $0["finished"] as? Bool }, [true, false])
    }

    func testDecoderFailureReportedAtEOFStopsAtTheLastActualSample() {
        let title = movie()
        let source = MediaSource(kind: .url, location: "okpjellyfin://key/Jellyfin.mkv")
        var stops: [[String: Any]] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: [title]))
            case "play": reply(JellyfinReply(stream: source.location))
            case "observe":
                if request["stopped"] as? Bool == true { stops.append(request) }
                reply(JellyfinReply(saved: true))
            default: break
            }
        }
        library.resumeViewing(title) { _, _ in }
        library.observePlayback(SessionSnapshot(status: .playing, source: source, timePos: 3150, duration: 7200),
                                privateSession: false)
        let failure = EventBatch(schemaVersion: 1, events: [
            .error(kind: .loadFailed, message: "Unavailable decoder", requestId: nil),
        ])
        let end = SessionSnapshot(status: .ended, source: source, timePos: 7200, duration: 7200, endReason: .eof)
        library.observePlayback(end, privateSession: false, batch: failure)
        library.observePlayback(end, privateSession: false)
        XCTAssertEqual(stops.count, 1)
        XCTAssertEqual(stops.first?["finished"] as? Bool, false)
        XCTAssertEqual(stops.first?["position"] as? Double, 3150)
    }

    func testFailedRevokeRemainsVisibleAndRetriableWithoutEnablingSync() {
        var requests: [Bool] = []
        let library = session { request, reply in
            switch request["action"] as? String {
            case "history": reply(JellyfinReply(items: []))
            case "consent":
                requests.append(request["enabled"] as? Bool == true)
                switch requests.count {
                case 1: reply(JellyfinReply(sync: true))
                case 2: reply(JellyfinReply(error: "Could not save"))
                default: reply(JellyfinReply(sync: false))
                }
            default: break
            }
        }
        let epoch = library.consentEpoch
        library.setSyncEnabled(true, for: epoch)
        XCTAssertTrue(library.syncEnabled)
        library.setSyncEnabled(false, for: epoch)
        XCTAssertFalse(library.syncEnabled)
        XCTAssertTrue(library.revokePending)
        XCTAssertNotNil(library.problem)
        library.setSyncEnabled(true, for: epoch)
        library.setSyncEnabled(false, for: epoch)
        XCTAssertEqual(requests, [true, false, false])
        XCTAssertFalse(library.syncEnabled)
        XCTAssertFalse(library.revokePending)
        XCTAssertNil(library.problem)
    }
}
