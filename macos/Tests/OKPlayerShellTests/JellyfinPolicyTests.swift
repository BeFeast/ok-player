import AppKit
import XCTest
@testable import OKPlayerShell

private final class SavedSignIn: JellyfinSessionStore {
    func read(_ completion: @escaping (Result<JellyfinSavedSession?, Error>) -> Void) {
        completion(.success(JellyfinSavedSession(server: "https://media.example", credential: "saved")))
    }
    func save(_: JellyfinSavedSession, completion: @escaping (Bool) -> Void) { completion(true) }
    func forget(_ completion: @escaping (Bool) -> Void) { completion(true) }
}

/// #1673: a server that does not answer a new content policy costs neither the sign-in nor the film.
final class JellyfinPolicyTests: XCTestCase {
    private let away = JellyfinReply(error: "Could not reach Jellyfin.")
    private let film = MediaSource(kind: .url, location: "okpjellyfin://film/Jellyfin.mkv")
    private var actions: [String] = []
    private var policies: [[String: Any]] = []
    /// The answer to a policy, unless `held` keeps it back.
    private var policy = JellyfinReply()
    private var holds = false
    private var held: [() -> Void] = []
    private var stops = 0
    private var places: [Double] = []
    /// What the library put off, and for how long.
    private var later: [(after: TimeInterval, work: () -> Void)] = []
    private var folder: JellyfinNode!
    private lazy var there = JellyfinReply(libraries: [folder], viewing: true, writable: true, sync: false)
    private lazy var library = JellyfinLibrary(send: server)
    private lazy var server: JellyfinLibrary.Send = { [unowned self] request, reply in
        let action = request["action"] as? String ?? ""
        actions.append(action)
        switch action {
        case "login", "restore": reply(JellyfinReply(user: "Viewer"))
        case "visibility":
            policies.append(request)
            if holds { held.append { reply(self.policy) } } else { reply(policy) }
        case "search", "lookup":
            reply(JellyfinReply(items: [JellyfinTitle(
                id: "found", title: request["query"] as? String ?? "", kind: "Movie", series: nil, overview: nil, year: 2026,
                season: nil, episode: nil, duration: 7200, position: 0, progress: 0, artwork: false)]))
        case "observe":
            places.append(request["position"] as? Double ?? -1)
            reply(JellyfinReply(saved: true))
        case "playlistentries": reply(JellyfinReply(playlistEntries: []))
        default: reply(JellyfinReply(items: []))
        }
    }

    override func setUpWithError() throws {
        folder = try JSONDecoder().decode(JellyfinNode.self, from: Data(
            #"{"id":"films","title":"Films","kind":"CollectionFolder","folder":true}"#.utf8))
        policy = there
    }

    private func signIn(saved: Bool = false) {
        library.configureHistory(directory: URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true))
        library.stopDirectPlay = { [unowned self] in stops += 1 }
        library.later = { [unowned self] in later.append(($0, $1)) }
        if saved { library.configureSignInStore(SavedSignIn()) } else { library.connect(password: "fixture") }
        actions = []
        policies = []
        later = []
        stops = 0
    }

    /// The server answers the first policy it keeps back.
    private func answerHeld() throws {
        let answer = try XCTUnwrap(held.first, "no policy is on its way")
        held.removeFirst()
        answer()
    }

    private func passTime() throws {
        let next = try XCTUnwrap(later.first, "nothing was put off")
        later.removeFirst()
        next.work()
    }

    private func play(_ status: Status = .playing, at position: Double, isPrivate: Bool = false) {
        library.observePlayback(SessionSnapshot(status: status, source: film, timePos: position, duration: 7200),
                                privateSession: isPrivate)
    }

    /// Signed in, and the server was away for the last policy.
    private func owe(saved: Bool = false) {
        signIn(saved: saved)
        policy = away
        library.setShowAdult(true)
        XCTAssertTrue(library.policyOwed)
        actions = []
        policies = []
    }

    func testAServerThatIsAwayCostsNeitherTheSignInNorTheFilm() {
        for saved in [false, true] {
            for refreshes in [false, true] {
                library = JellyfinLibrary(send: server)
                policy = there
                signIn(saved: saved)
                XCTAssertEqual(library.libraries.map(\.id), ["films"])
                if !refreshes { play(at: 100) }
                actions = []
                var told = 0
                library.visibilityChanged = { told += 1 }
                policy = away
                if refreshes { library.refresh() } else { library.setShowAdult(true) }
                XCTAssertEqual(library.user, "Viewer")
                XCTAssertEqual(actions, ["visibility"], "neither a sign-out nor a disconnect")
                XCTAssertEqual(stops, 0)
                XCTAssertTrue(library.libraries.isEmpty && library.items.isEmpty)
                XCTAssertFalse(library.applyingVisibility || library.busy)
                XCTAssertEqual(library.policyProblem, "Could not reach Jellyfin. You are still signed in to Jellyfin.")
                XCTAssertEqual(library.reportingSummary, "Progress sharing waits for your Jellyfin server.")
                XCTAssertEqual(library.showAdult, !refreshes, "what the viewer chose")
                XCTAssertEqual(told, 2, "that it is applied, and that it failed")
            }
        }
    }

    func testOnlyAnExpiredSignInEndsTheAccount() {
        signIn()
        policy = JellyfinReply(error: "Sign in to Jellyfin again.", expired: true)
        library.setShowAdult(true)
        XCTAssertNil(library.user)
        XCTAssertFalse(library.policyOwed)

        library = JellyfinLibrary(send: server)
        policy = there
        owe()
        policy = JellyfinReply(error: "Sign in to Jellyfin again.", expired: true)
        library.refresh()
        XCTAssertNil(library.user)
        XCTAssertFalse(library.policyOwed)
        XCTAssertEqual(library.problem, "Sign in to Jellyfin again.")
    }

    func testTheFirstPolicyOfASignInStillGoesBackToIt() {
        policy = away
        signIn()
        XCTAssertNil(library.user)
        XCTAssertFalse(library.policyOwed)
        XCTAssertEqual(library.problem, "Could not reach Jellyfin.")
    }

    func testTheRequestThatFindsTheServerBackIsAnswered() {
        owe()
        policy = there
        library.query = "tide"
        library.search()
        XCTAssertEqual(Array(actions.prefix(2)), ["visibility", "search"])
        XCTAssertEqual(actions.filter { $0 == "search" }.count, 1)
        XCTAssertEqual(library.items.map(\.title), ["tide"])
        XCTAssertFalse(library.policyOwed || library.loading)
        XCTAssertNil(library.policyProblem)
        XCTAssertNil(library.problem)
        XCTAssertEqual(policies.first?["show_adult"] as? Bool, true)
        XCTAssertEqual(library.libraries.map(\.id), ["films"])
    }

    func testEverythingAskedMeanwhileWaitsForOnePolicy() throws {
        owe()
        holds = true
        var found: [String] = []
        library.searchCatalogue("tide") { found = $0.map(\.title) }
        library.query = "sea"
        library.search()
        library.revisitHome()
        XCTAssertEqual(actions, ["visibility"])
        XCTAssertTrue(library.payingPolicy)
        policy = there
        try answerHeld()
        XCTAssertEqual(policies.count, 1)
        XCTAssertEqual(found, ["tide"])
        XCTAssertEqual(library.items.map(\.title), ["sea"])
    }

    func testEveryFailureIsShownAndAnswersWhatWaited() {
        owe()
        var told = 0
        library.visibilityChanged = { told += 1 }
        policy = JellyfinReply(error: "This account is outside its access hours.")
        var found: [JellyfinTitle]?
        library.searchCatalogue("tide") { found = $0 }
        XCTAssertEqual(found, [])
        XCTAssertEqual(told, 1)
        XCTAssertEqual(library.policyProblem, "This account is outside its access hours. You are still signed in to Jellyfin.")
        XCTAssertTrue(library.policyOwed)
        XCTAssertFalse(library.payingPolicy)
        XCTAssertEqual(library.user, "Viewer")
        XCTAssertEqual(actions, ["visibility"])
        // The page comes back to where it was, with its search.
        library.query = "sea"
        library.search()
        policy = there
        library.refresh()
        XCTAssertEqual(library.items.map(\.title), ["sea"])
    }

    func testNothingIsAskedInAPrivateSession() {
        owe()
        play(at: 100, isPrivate: true)
        XCTAssertEqual(policies.map { $0["private_session"] as? Bool }, [true], "as before, without a saved sign-in")
        XCTAssertTrue(library.policyOwed)
        actions = []
        var found: [JellyfinTitle]?
        library.searchCatalogue("tide") { found = $0 }
        XCTAssertEqual(found, [], "it is answered all the same")
        library.query = "sea"
        library.search()
        XCTAssertFalse(library.loading)
        library.revisitHome()
        library.refreshViewingHistory()
        play(at: 200, isPrivate: true)
        later.forEach { $0.work() }
        XCTAssertEqual(actions, [])
        policy = there
        play(at: 300)
        XCTAssertEqual(actions.first, "visibility")
        XCTAssertFalse(library.policyOwed)

        // A saved sign-in is detached.
        library = JellyfinLibrary(send: server)
        policy = there
        owe(saved: true)
        play(at: 100, isPrivate: true)
        XCTAssertEqual(actions, ["disconnect"])
        XCTAssertFalse(library.policyOwed)
    }

    func testTheServerIsAskedAgainNowAndThenAndTheFilmIsFollowedAgain() throws {
        owe()
        for position in [100.0, 101] { play(at: position) }
        library.refreshViewingHistory()
        library.prepareScenes(ahead: true)
        XCTAssertEqual(actions, [], "nobody asked for anything")
        XCTAssertEqual(later.map(\.after), [JellyfinLibrary.policyRetry])
        try passTime()
        XCTAssertEqual(actions, ["visibility"])
        XCTAssertEqual(later.count, 1)
        // The viewer was faster. What was put off before that is void.
        library.refresh()
        XCTAssertEqual(policies.count, 2)
        try passTime()
        XCTAssertEqual(policies.count, 2)
        policy = there
        try passTime()
        XCTAssertEqual(policies.count, 3)
        XCTAssertFalse(library.policyOwed)
        play(at: 105)
        XCTAssertEqual(actions.last, "observe")
        library.prepareScenes(ahead: true)
        library.prepareScenes(ahead: true)
        XCTAssertEqual(actions.filter { $0 == "scout" }.count, 1)
        XCTAssertEqual(stops, 0)
        XCTAssertTrue(later.isEmpty)
    }

    func testOpeningTheLibraryAsksTheServer() {
        owe()
        policy = there
        library.revisitHome()
        XCTAssertEqual(actions.first, "visibility")
        XCTAssertFalse(library.policyOwed)
    }

    /// Only that answer may be shown: a library was hidden while the one before was on its way.
    func testARefreshWhileThePolicyIsOnItsWaySendsItOnceMoreBeforeAnythingIsListed() throws {
        owe()
        holds = true
        library.query = "sea"
        library.search()
        library.privateLibraries = { ["films"] }
        library.refresh()
        library.refresh()
        XCTAssertEqual(policies.count, 1)
        policy = there
        try answerHeld()
        XCTAssertEqual(policies.count, 2)
        XCTAssertTrue(library.libraries.isEmpty && library.items.isEmpty && library.policyOwed)
        XCTAssertEqual(policies.last?["private_libraries"] as? [String], ["films"])
        policy.libraries = []
        try answerHeld()
        XCTAssertEqual(policies.count, 2)
        XCTAssertFalse(library.policyOwed)
        XCTAssertEqual(library.items.map(\.title), ["sea"])
    }

    /// #1667: the core gives Play Next back with one answer, and drops it when the policy is sent again.
    func testTryAgainWhileThePolicyIsOnItsWayKeepsPlayNext() throws {
        let title = JellyfinTitle(id: "next", title: "Next", kind: "Movie", series: nil, overview: nil, year: 2026,
                                  season: nil, episode: nil, duration: 7200, position: 0, progress: 0, artwork: false)
        for hides in [false, true] {
            library = JellyfinLibrary(send: server)
            policy = there
            owe()
            holds = true
            library.query = "sea"
            library.search()
            library.refresh()
            if hides { library.privateLibraries = { ["films"] } }
            library.refresh()
            policy = there
            policy.queued = [title]
            try answerHeld()
            if hides {
                // A title of the library that was hidden meanwhile may be among them.
                XCTAssertEqual(library.queued, [])
                XCTAssertTrue(library.policyOwed)
                policy.queued = nil
                try answerHeld()
                XCTAssertEqual(library.queued, [])
            } else {
                XCTAssertEqual(library.queued, [title])
            }
            XCTAssertEqual(policies.count, hides ? 2 : 1)
            XCTAssertTrue(held.isEmpty)
            XCTAssertFalse(library.policyOwed || library.payingPolicy)
            XCTAssertEqual(library.items.map(\.title), ["sea"], "Try Again lists what was asked for")
            holds = false
            library.refreshViewingHistory()
            XCTAssertEqual(policies.count, hides ? 2 : 1)
        }
    }

    func testTryAgainAfterAFailureOnItsWayAsksAtOnce() throws {
        owe()
        holds = true
        library.refresh()
        library.refresh()
        try answerHeld() // the server is still away
        XCTAssertEqual(policies.count, 2, "not in 30 s")
        policy = there
        try answerHeld()
        XCTAssertFalse(library.policyOwed)
        XCTAssertEqual(policies.count, 2)
    }

    /// The film ends at once, whatever the answer on its way will be, and the new list goes out behind it.
    func testALibraryHiddenWhileThePolicyIsOnItsWayStopsTheFilmBeforeTheAnswer() throws {
        owe()
        library.setShowAdult(false)
        XCTAssertEqual(stops, 0)
        holds = true
        policies = []
        later.removeFirst(later.count - 1)
        try passTime()
        XCTAssertEqual(policies.count, 1)
        library.refresh()
        XCTAssertEqual(stops, 0)
        library.privateLibraries = { ["films"] }
        library.refresh()
        XCTAssertEqual(stops, 1)
        XCTAssertEqual(policies.count, 1)
        try answerHeld() // the server is still away
        XCTAssertEqual(policies.count, 2, "at once, not in 30 s")
        XCTAssertEqual(policies.last?["private_libraries"] as? [String], ["films"])
        XCTAssertTrue(later.isEmpty)
        try answerHeld()
        XCTAssertEqual(policies.count, 2)
        XCTAssertEqual(later.count, 1)
    }

    func testAFilmPausedBeforeItsPolicyGotThroughKeepsItsPlace() throws {
        signIn()
        play(at: 100)
        policy = away
        library.setShowAdult(true)
        play(at: 200)
        play(.paused, at: 210)
        XCTAssertEqual(places, [100])
        policy = there
        try passTime()
        XCTAssertEqual(places, [100, 210], "also when the player says nothing more while it is paused")
        library.observePlayback(SessionSnapshot(), privateSession: false)
        XCTAssertEqual(places, [100, 210, 210])

        // One that is over by then, or that nobody has started, is not followed.
        for never in [false, true] {
            library = JellyfinLibrary(send: server)
            policy = there
            signIn()
            if never { play(.paused, at: 50) } else { play(at: 100) }
            policy = away
            library.setShowAdult(true)
            if never { play(.paused, at: 50) } else { library.observePlayback(SessionSnapshot(), privateSession: false) }
            places = []
            policy = there
            try passTime()
            play(.paused, at: 60)
            XCTAssertEqual(places, [], "never: \(never)")
        }

        // A local file plays by now. Its place is not that of the film.
        library = JellyfinLibrary(send: server)
        policy = there
        signIn()
        play(at: 100)
        policy = away
        library.setShowAdult(true)
        places = []
        let file = MediaSource(kind: .local, location: "/m/film.mkv")
        library.observePlayback(SessionSnapshot(status: .playing, source: file, timePos: 300, duration: 400), privateSession: false)
        policy = there
        try passTime()
        XCTAssertEqual(places, [])
    }

    func testTryAgainInAPrivateSessionAsksAlsoWhileAFilmIsOpen() {
        signIn()
        play(at: 100, isPrivate: true)
        library.hasPlaylistStreams = { true }
        policy = away
        library.setShowAdult(true)
        XCTAssertTrue(library.policyOwed)
        actions = []
        policy = there
        library.refresh()
        XCTAssertEqual(actions.first, "visibility")
        XCTAssertFalse(library.policyOwed)
        XCTAssertEqual(stops, 0)
        // Under a policy that holds a refresh still waits for the end of the film.
        actions = []
        library.refresh()
        XCTAssertEqual(actions, [])
        XCTAssertNotNil(library.problem)
    }

    func testAFolderHiddenBetweenTwoSwitchesStopsTheFilm() {
        owe()
        library.privateLibraries = { ["films"] }
        policy = there
        library.setShowAdult(false)
        XCTAssertEqual(stops, 1)
    }

    @MainActor func testSettingsSaysWhy() {
        signIn()
        let pane = JellyfinSettingsPane(library: library)
        func texts(_ view: NSView) -> [String] {
            view.subviews.flatMap { texts($0) } + [(view as? NSTextField)?.stringValue].compactMap { $0 }
        }
        policy = away
        library.setShowAdult(true)
        XCTAssertTrue(texts(pane).contains("Could not reach Jellyfin. You are still signed in to Jellyfin."), "\(texts(pane))")
    }

    func testOnlyAPolicyThatShowedAdultContentStopsTheFilmWhenItIsSwitchedOff() {
        owe()
        library.setShowAdult(false)
        XCTAssertEqual(stops, 0, "it began under the policy before")
        XCTAssertFalse(library.showAdult)
        policy = there
        library.refresh()
        XCTAssertEqual(policies.last?["show_adult"] as? Bool, false)
        library.setShowAdult(true)
        policy = away
        library.setShowAdult(false)
        XCTAssertEqual(stops, 1)
        XCTAssertEqual(library.user, "Viewer")
    }

    func testAFolderHiddenMeanwhileStopsTheFilm() {
        signIn()
        policy = away
        library.refresh()
        library.privateLibraries = { ["films"] }
        policy = there
        library.refresh()
        XCTAssertEqual(stops, 1)
        XCTAssertEqual(policies.last?["private_libraries"] as? [String], ["films"])
    }

    func testAnUnreadableListOfPrivateLibrariesKeepsThePolicyOwed() {
        owe()
        library.privateLibraries = { throw CocoaError(.fileReadCorruptFile) }
        library.searchCatalogue("tide") { XCTAssertEqual($0, []) }
        XCTAssertEqual(actions, [])
        XCTAssertTrue(library.policyOwed)
        XCTAssertEqual(library.user, "Viewer")
    }

    /// A saved playlist waits for its answer in a task, which has to go on whatever happens to the account.
    @MainActor func testASignOutAnswersWhatWaits() async throws {
        owe()
        holds = true
        let asked = expectation(description: "asked")
        let library = library
        let ended = expectation(description: "answered with an error")
        Task { @MainActor in
            asked.fulfill()
            do { _ = try await library.playlistRequest(["action": "playlistentries"]) } catch { ended.fulfill() }
        }
        await fulfillment(of: [asked], timeout: 5)
        for _ in 0..<100 where held.isEmpty { await Task.yield() }
        XCTAssertEqual(actions, ["visibility"])
        library.signOut()
        await fulfillment(of: [ended], timeout: 5)
        // The next account does not get the late answer.
        holds = false
        policy = there
        library.connect(password: "fixture")
        policy = away
        library.setShowAdult(true)
        policy = there
        try answerHeld()
        XCTAssertTrue(library.policyOwed)
        library.refresh()
        XCTAssertFalse(library.policyOwed)
    }
}
