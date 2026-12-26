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
    private var time: TimeInterval = 1000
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
        case "observe": reply(JellyfinReply(saved: true))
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
        library.clock = { [unowned self] in time }
        if saved { library.configureSignInStore(SavedSignIn()) } else { library.connect(password: "fixture") }
        actions = []
        policies = []
        stops = 0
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

    func testEverythingAskedMeanwhileWaitsForOnePolicy() {
        owe()
        holds = true
        var found: [String] = []
        library.searchCatalogue("tide") { found = $0.map(\.title) }
        library.query = "sea"
        library.search()
        library.refresh()
        library.revisitHome()
        XCTAssertEqual(actions, ["visibility"])
        XCTAssertTrue(library.payingPolicy)
        policy = there
        held.removeFirst()()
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
        time += 1000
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

    func testAFilmThatPlaysAsksNowAndThenAndIsFollowedAgain() {
        owe()
        for position in [100.0, 101, 102] { play(at: position) }
        XCTAssertEqual(actions, [], "the server has just failed")
        time += JellyfinLibrary.policyRetry
        for position in [103.0, 104] { play(at: position) }
        XCTAssertEqual(actions, ["visibility"])
        time += JellyfinLibrary.policyRetry
        policy = there
        play(at: 105)
        XCTAssertEqual(policies.count, 2)
        XCTAssertEqual(actions.last, "observe")
        XCTAssertEqual(stops, 0)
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
    @MainActor func testASignOutAnswersWhatWaits() async {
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
        held.removeFirst()()
        XCTAssertTrue(library.policyOwed)
        library.refresh()
        XCTAssertFalse(library.policyOwed)
    }
}
