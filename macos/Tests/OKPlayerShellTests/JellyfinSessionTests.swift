import XCTest
@testable import OKPlayerShell

private final class MemorySignIn: JellyfinSessionStore {
    var session: JellyfinSavedSession?
    var locked = false
    var denied = false
    var reads = 0
    var saves = 0
    var removals = 0

    init(_ session: JellyfinSavedSession? = nil) { self.session = session }

    func read(_ completion: @escaping (Result<JellyfinSavedSession?, Error>) -> Void) {
        reads += 1
        if denied { completion(.failure(JellyfinStoreError.denied)) }
        else if locked { completion(.failure(JellyfinStoreError.locked)) }
        else { completion(.success(session)) }
    }

    func save(_ session: JellyfinSavedSession, completion: @escaping (Bool) -> Void) {
        saves += 1
        if !locked { self.session = session }
        completion(!locked)
    }

    func forget(_ completion: @escaping (Bool) -> Void) {
        removals += 1
        session = nil
        completion(true)
    }
}

/// It gives the saved sign-in out, and neither removes it nor saves another one.
private final class KeychainThatRefuses: JellyfinSessionStore {
    let session: JellyfinSavedSession
    var refuses = false

    init(_ session: JellyfinSavedSession) { self.session = session }

    func read(_ completion: @escaping (Result<JellyfinSavedSession?, Error>) -> Void) { completion(.success(session)) }
    func save(_ session: JellyfinSavedSession, completion: @escaping (Bool) -> Void) { completion(!refuses) }
    func forget(_ completion: @escaping (Bool) -> Void) { completion(!refuses) }
}

final class JellyfinSessionTests: XCTestCase {
    private let saved = JellyfinSavedSession(server: "https://video.example.org/base", credential: "opaque-grant")

    func testRelaunchUsesSavedServerAndGrantBeforeVisibilityAndHome() throws {
        let store = MemorySignIn()
        var actions: [String] = []
        func launch() -> JellyfinLibrary {
            let library = JellyfinLibrary { [saved] request, reply in
                let action = request["action"] as? String ?? ""
                actions.append(action)
                if action != "login" { XCTAssertNil(request["password"]); XCTAssertNil(request["username"]) }
                if action != "restore" { XCTAssertNil(request["credential"]) }
                switch action {
                case "login":
                    XCTAssertEqual(request["password"] as? String, "fixture-password")
                    reply(JellyfinReply(user: "Viewer"))
                case "credential": reply(JellyfinReply(server: saved.server, credential: saved.credential))
                case "restore":
                    XCTAssertEqual(request["server"] as? String, saved.server)
                    XCTAssertEqual(request["credential"] as? String, saved.credential)
                    reply(JellyfinReply(user: "Viewer"))
                case "visibility":
                    XCTAssertEqual(request["libraries"] as? Bool, true)
                    XCTAssertEqual(request["show_adult"] as? Bool, false)
                    XCTAssertEqual(request["private_libraries"] as? [String], ["hidden"])
                    reply(JellyfinReply())
                case "resume", "recent": reply(JellyfinReply(items: []))
                case "logout": break // Local sign-out must work offline.
                default: XCTFail("Unexpected action: \(action)")
                }
            }
            library.lanRoute = { ["server": "https://fallback.example.org"] }
            library.useConfiguredServerIfEmpty()
            library.privateLibraries = { ["hidden"] }
            library.configureSignInStore(store)
            return library
        }
        let first = launch()
        XCTAssertTrue(actions.isEmpty)
        first.server = saved.server + "/"
        first.username = "Viewer"
        first.connect(password: "fixture-password")
        XCTAssertEqual(actions, ["login", "visibility", "credential", "resume", "recent"])
        let record = try JSONEncoder().encode(XCTUnwrap(store.session))
        XCTAssertFalse(String(decoding: record, as: UTF8.self).contains("fixture-password"))
        actions.removeAll()
        let updated = launch()
        XCTAssertEqual(actions, ["restore", "visibility", "resume", "recent"])
        XCTAssertEqual(updated.user, "Viewer")
        XCTAssertEqual(updated.server, saved.server)
        XCTAssertFalse(updated.syncEnabled)
        XCTAssertEqual(store.saves, 1)
        updated.signOut()
        XCTAssertNil(store.session)
        actions.removeAll()
        XCTAssertNil(launch().user)
        XCTAssertTrue(actions.isEmpty)
    }

    func testQuickConnectSavesOnlyAfterPollAndQuitWaitsForGrant() throws {
        let store = MemorySignIn()
        let requested = expectation(description: "Exported after pairing")
        var export: ((JellyfinReply) -> Void)?
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "connect": reply(JellyfinReply(code: "012345"))
            case "poll": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply())
            case "credential": export = reply; requested.fulfill()
            case "resume", "recent": reply(JellyfinReply(items: []))
            default: XCTFail("Unexpected action")
            }
        }
        library.server = saved.server
        library.quickConnectPollInterval = 0
        library.configureSignInStore(store)
        library.connect()
        XCTAssertEqual(library.code, "012345")
        XCTAssertNil(store.session)
        wait(for: [requested], timeout: 2)
        XCTAssertEqual(library.user, "Viewer")
        XCTAssertNil(library.code)
        let done = expectation(description: "Sign-in saved before quitting")
        XCTAssertTrue(library.flushViewingBeforeQuit {
            XCTAssertNotNil(store.session)
            done.fulfill()
        })
        let respond = try XCTUnwrap(export)
        respond(JellyfinReply(server: saved.server, credential: saved.credential))
        wait(for: [done], timeout: 2)
        XCTAssertFalse(library.flushViewingBeforeQuit { XCTFail("Already saved") })

        var online = false
        let next = JellyfinLibrary { [saved] request, reply in
            switch request["action"] as? String {
            case "restore":
                XCTAssertEqual(request["credential"] as? String, saved.credential)
                XCTAssertEqual(request["server"] as? String, saved.server)
                reply(online ? JellyfinReply(user: "Viewer") : JellyfinReply(error: "Unavailable"))
            case "visibility": reply(JellyfinReply())
            case "resume", "recent": reply(JellyfinReply(items: []))
            default: XCTFail("Unexpected action")
            }
        }
        next.configureSignInStore(store)
        XCTAssertNil(next.user)
        XCTAssertTrue(next.canRetryRestore)
        XCTAssertEqual(store.session?.credential, saved.credential)
        online = true
        next.retryRestore()
        XCTAssertEqual(next.user, "Viewer")
        XCTAssertFalse(next.canRetryRestore)
        XCTAssertEqual(store.saves, 1)
    }

    func testRestoredQueueIsAuthorizedOnlyOnceTheSignInIsSettled() {
        func launch(_ store: MemorySignIn, restore: JellyfinReply, profile: String? = nil) -> Int {
            var settled = 0
            let library = JellyfinLibrary { request, reply in
                switch request["action"] as? String {
                case "restore": reply(restore)
                case "visibility": reply(JellyfinReply(viewing: true, playlistProfile: profile))
                default: reply(JellyfinReply(items: []))
                }
            }
            library.signInSettled = { settled += 1 }
            library.configureSignInStore(store)
            return settled
        }
        let user = JellyfinReply(user: "Viewer")
        XCTAssertEqual(launch(MemorySignIn(saved), restore: user, profile: "profile"), 1)
        XCTAssertEqual(launch(MemorySignIn(), restore: user), 1, "Nothing to wait for")
        XCTAssertEqual(launch(MemorySignIn(saved), restore: JellyfinReply(error: "Expired", expired: true)), 1)
        // The saved queue keeps waiting for a server that is only unreachable.
        XCTAssertEqual(launch(MemorySignIn(saved), restore: JellyfinReply(error: "Unavailable")), 0)
        let locked = MemorySignIn(saved)
        locked.locked = true
        XCTAssertEqual(launch(locked, restore: user), 0)
    }

    /// A server that comes and goes, with the clock of the test.
    private final class Away {
        let store: MemorySignIn
        var library: JellyfinLibrary!
        /// What it says to a restore. None: it is silent, and the reply waits.
        var answer: JellyfinReply?
        var silent: [(JellyfinReply) -> Void] = []
        var actions: [String] = []
        private(set) var waits: [(delay: TimeInterval, work: () -> Void)] = []
        var home = JellyfinHome(continuing: [], recent: [])
        var login = JellyfinReply(user: "Guest")
        var policy = JellyfinReply()

        init(_ store: MemorySignIn, answer: JellyfinReply = JellyfinReply(error: "Unavailable")) {
            self.store = store
            self.answer = answer
            library = JellyfinLibrary { [unowned self] request, reply in
                let action = request["action"] as? String ?? ""
                actions.append(action)
                switch action {
                case "restore": if let answer = self.answer { reply(answer) } else { silent.append(reply) }
                case "login": reply(login)
                case "connect": reply(JellyfinReply(code: "012345"))
                case "visibility": reply(policy)
                case "recent": reply(JellyfinReply(home: home))
                default: reply(JellyfinReply(items: []))
                }
            }
            library.later = { [unowned self] in waits.append(($0, $1)) }
            library.configureSignInStore(store)
        }

        var tries: Int { actions.filter { $0 == "restore" }.count }

        /// All the waits that are on end. Returns the last one that was asked for: it has replaced those before it.
        @discardableResult func pass() -> TimeInterval {
            let ended = waits
            waits = []
            ended.forEach { $0.work() }
            return ended.last?.delay ?? 0
        }
    }

    func testHomeComesBackByItselfWhenTheServerDoes() {
        let away = Away(MemorySignIn(saved))
        XCTAssertNil(away.library.user)
        XCTAssertLessThanOrEqual(away.pass(), 2, "Home is to be there within 3 s")
        XCTAssertEqual(away.tries, 2)
        away.library.username = "typed meanwhile"
        away.pass()
        XCTAssertEqual(away.library.username, "typed meanwhile")
        XCTAssertNotNil(away.library.sessionNotice)
        XCTAssertTrue(away.library.canRetryRestore, "The button stays")
        away.answer = JellyfinReply(user: "Viewer")
        away.pass()
        XCTAssertEqual(away.library.user, "Viewer")
        XCTAssertEqual(away.library.server, saved.server)
        XCTAssertNil(away.library.sessionNotice)
        XCTAssertEqual(away.store.reads, 1, "Keychain is asked once")
        XCTAssertEqual(away.actions.suffix(3), ["visibility", "resume", "recent"])
        let tries = away.tries
        away.pass()
        XCTAssertEqual(away.tries, tries, "That was all")
    }

    func testTheTriesGrowRareAndTheNetworkBringsThemBack() {
        let away = Away(MemorySignIn(saved))
        var pauses: [TimeInterval] = []
        for _ in 0..<200 { pauses.append(away.pass()) }
        XCTAssertEqual(pauses.first, 2)
        XCTAssertEqual(pauses.last, 30)
        XCTAssertEqual(pauses, pauses.sorted())
        let tries = away.tries
        // Several addresses at once are one change.
        for _ in 0..<5 { away.library.networkChanged() }
        XCTAssertLessThan(away.pass(), 1)
        XCTAssertEqual(away.tries, tries + 1)
        XCTAssertEqual(away.pass(), 2)
    }

    /// Play was pressed on a film that waits for this server.
    func testAPressOfPlayAsksAtOnceAndOnlyAServerThatCanBeAsked() {
        let away = Away(MemorySignIn(saved))
        for _ in 0..<200 { away.pass() }
        let tries = away.tries
        XCTAssertTrue(away.library.mayAnswer)
        away.answer = JellyfinReply(user: "Viewer")
        away.library.askNow()
        XCTAssertEqual(away.waits.last?.delay, 0)
        away.pass()
        XCTAssertEqual(away.tries, tries + 1)
        XCTAssertEqual(away.library.user, "Viewer")
        XCTAssertTrue(away.library.mayAnswer)

        away.library.signOut()
        let after = away.tries
        XCTAssertFalse(away.library.mayAnswer)
        away.library.askNow()
        for _ in 0..<5 { away.pass() }
        XCTAssertEqual(away.tries, after)
    }

    /// Home shows a film that waits for the server, and its queue says nothing of a refusal.
    func testHomeHearsThatTheServerIsNotAskedAnyMore() {
        let away = Away(MemorySignIn(saved))
        var heard: [Bool] = []
        away.library.mayAnswerChanged = { [unowned away] in heard.append(away.library.mayAnswer) }
        away.pass()
        XCTAssertEqual(heard, [], "It is still asked")

        // A sign-in elsewhere fails, and the saved one is waited for again.
        away.login = JellyfinReply(error: "Wrong password")
        away.library.connect(password: "fixture")
        XCTAssertNotEqual(heard.last, false)
        XCTAssertTrue(away.library.mayAnswer)

        away.answer = JellyfinReply(error: "Expired", expired: true)
        away.pass()
        XCTAssertEqual(heard.last, false)
        away.login = JellyfinReply(user: "Viewer")
        away.library.connect(password: "fixture")
        XCTAssertEqual(away.library.user, "Viewer")
        XCTAssertEqual(heard.last, true, "A press of Play from before counts again")

        let moved = Away(MemorySignIn(saved))
        moved.library.mayAnswerChanged = { [unowned moved] in heard.append(moved.library.mayAnswer) }
        heard = []
        moved.answer = JellyfinReply(error: "Another server", serverChanged: true)
        moved.pass()
        XCTAssertEqual(heard.last, false, "Another server is at the address")
    }

    func testASilentServerIsAskedOnceAndHoldsNobodyUp() {
        let away = Away(MemorySignIn(saved))
        away.answer = nil
        away.pass()
        XCTAssertEqual(away.silent.count, 1)
        XCTAssertFalse(away.library.busy, "The form can be used")
        for _ in 0..<5 {
            away.library.networkChanged()
            away.pass()
        }
        XCTAssertEqual(away.silent.count, 1, "One at a time")
        // The viewer signs in somewhere else. The late answer changes nothing.
        away.library.server = "https://other.example.org"
        away.library.connect(password: "fixture")
        XCTAssertEqual(away.library.user, "Guest")
        away.silent[0](JellyfinReply(user: "Viewer"))
        away.pass()
        XCTAssertEqual(away.library.user, "Guest")
        XCTAssertEqual(away.library.server, "https://other.example.org")
    }

    /// The try that hangs gives way in the core, and nobody signs the saved account out on its server.
    func testWhatTheViewerDoesEndsATryThatHangs() {
        let signsIn = { (library: JellyfinLibrary) in library.connect(password: "fixture") }
        for (act, then) in [(signsIn, "login"), ({ $0.connect() }, "connect"), ({ $0.retryRestore() }, "restore")] {
            let away = Away(MemorySignIn(saved))
            away.answer = nil
            away.pass()
            XCTAssertEqual(away.silent.count, 1)
            let before = away.actions.count
            act(away.library)
            XCTAssertEqual(Array(away.actions[before...].prefix(2)), ["disconnect", then])
            // It comes through all the same.
            away.silent[0](JellyfinReply(user: "Viewer"))
            XCTAssertNotEqual(away.library.user, "Viewer", then)
            XCTAssertFalse(away.actions.contains("logout"))
        }
        // Nothing hangs: nothing is ended.
        let away = Away(MemorySignIn(saved))
        away.pass()
        signsIn(away.library)
        XCTAssertFalse(away.actions.contains("disconnect"))
    }

    func testASignInElsewhereThatFailsLeavesTheSavedOneWaiting() {
        let wrong = JellyfinReply(error: "Wrong password")
        let ways: [(String, (Away) -> Void)] = [
            ("password", { $0.login = wrong; $0.library.connect(password: "fixture") }),
            ("expired", { $0.login = JellyfinReply(error: "Over", expired: true); $0.library.connect(password: "fixture") }),
            ("policy", { $0.policy = wrong; $0.library.connect(password: "fixture") }),
            ("code", { $0.library.connect(); $0.library.signOut() }),
        ]
        for (name, act) in ways {
            let store = MemorySignIn(saved)
            let away = Away(store)
            away.answer = nil
            away.pass()
            act(away)
            XCTAssertNil(away.library.user, name)
            XCTAssertNotNil(store.session, "\(name): Keychain is left alone")
            XCTAssertTrue(away.library.canRetryRestore, name)
            away.silent[0](JellyfinReply(error: "Unavailable"))
            (away.answer, away.policy) = (JellyfinReply(user: "Viewer"), JellyfinReply())
            away.library.server = "https://typo.example.org"
            for _ in 0..<3 { away.pass() }
            XCTAssertEqual(away.library.user, "Viewer", name)
            XCTAssertEqual(away.library.server, saved.server, name)
        }
    }

    func testTheSavedSignInIsNotTriedOnceTheViewerIsInElsewhere() {
        let away = Away(MemorySignIn(saved))
        away.library.connect(password: "fixture")
        XCTAssertEqual(away.library.user, "Guest")
        let tries = away.tries
        away.answer = JellyfinReply(user: "Viewer")
        away.library.networkChanged()
        for _ in 0..<5 { away.pass() }
        XCTAssertEqual(away.tries, tries)
        XCTAssertEqual(away.library.user, "Guest")
    }

    func testNothingIsTriedWhereTheViewerHasToDecide() {
        let refused: [(String, JellyfinReply)] = [
            ("401", JellyfinReply(error: "Expired", expired: true)),
            ("another server", JellyfinReply(error: "Changed", serverChanged: true)),
        ]
        for (name, answer) in refused {
            for later in [false, true] {
                let away = later ? Away(MemorySignIn(saved)) : Away(MemorySignIn(saved), answer: answer)
                away.answer = answer
                if later { away.pass() }
                XCTAssertEqual(away.tries, later ? 2 : 1)
                let tries = away.tries
                away.library.networkChanged()
                for _ in 0..<5 { away.pass() }
                XCTAssertEqual(away.tries, tries, "\(name) \(later)")
                XCTAssertNil(away.library.user)
            }
        }
        for leave in [{ (library: JellyfinLibrary) in library.signOut() },
                      { $0.observePlayback(SessionSnapshot(), privateSession: true) }] {
            let away = Away(MemorySignIn(saved))
            away.answer = JellyfinReply(user: "Viewer")
            leave(away.library)
            let tries = away.tries
            away.library.networkChanged()
            for _ in 0..<5 { away.pass() }
            XCTAssertEqual(away.tries, tries)
            XCTAssertNil(away.library.user)
        }
        let denied = MemorySignIn(saved)
        denied.denied = true
        let away = Away(denied)
        away.library.networkChanged()
        for _ in 0..<5 { away.pass() }
        XCTAssertEqual(away.tries, 0)
        XCTAssertEqual(denied.reads, 1)
    }

    func testAnOpenHomeIsReadAgainInItsPlaceWhenTheNetworkIsBack() throws {
        let away = Away(MemorySignIn(saved))
        away.answer = JellyfinReply(user: "Viewer")
        away.pass()
        let film = try JSONDecoder().decode(JellyfinTitle.self, from: Data(
            #"{"id":"1","title":"New","kind":"Movie","duration":60,"position":0,"progress":0,"artwork":false}"#.utf8))
        away.home = JellyfinHome(continuing: [], recent: [film])
        let before = away.actions.count
        let account = away.library.libraries.map(\.id)
        away.library.networkChanged()
        away.pass()
        XCTAssertEqual(Array(away.actions[before...]), ["recent"], "No new sign-in and no new policy")
        XCTAssertEqual(away.library.recent.map(\.id), ["1"])
        XCTAssertEqual(away.library.libraries.map(\.id), account)
        XCTAssertEqual(away.library.user, "Viewer")
    }

    /// #1879: the files that are kept for an account go when the viewer signs out, also from an account that
    /// could not be reached in this launch. A sign-in that has only expired costs nothing.
    func testOnlyTheViewerSignsAnAccountOut() throws {
        let name = "stored-subtitles-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        var left: [String] = []
        var removes = true
        func library(_ account: String, expires: Bool = false, away: Bool = false) -> JellyfinLibrary {
            var policies = 0
            let library = JellyfinLibrary { [saved] request, reply in
                switch request["action"] as? String {
                case "login", "restore": reply(away ? JellyfinReply(error: "Unavailable") : JellyfinReply(user: "Viewer"))
                case "credential": reply(JellyfinReply(server: saved.server, credential: saved.credential))
                case "visibility":
                    policies += 1
                    reply(expires && policies > 1 ? JellyfinReply(error: "Expired", expired: true)
                        : JellyfinReply(preferenceProfile: account))
                default: reply(JellyfinReply(items: []))
                }
            }
            library.sortStore = JellyfinSortStore(defaults: defaults)
            library.accountSignedOut = { left.append($0); return removes }
            return library
        }
        func signIn(_ library: JellyfinLibrary) {
            library.server = saved.server
            library.username = "Viewer"
            library.connect(password: "fixture-password")
            XCTAssertEqual(library.user, "Viewer")
        }

        let expired = library("anna", expires: true)
        signIn(expired)
        expired.setShowAdult(true)
        XCTAssertNil(expired.user, "it has ended")
        XCTAssertEqual(left, [])

        // The Keychain has the sign-in of Anna, and is locked when Boris signs in. His is not saved.
        let keychain = MemorySignIn(saved)
        library("anna").configureSignInStore(keychain)
        let locked = KeychainThatRefuses(saved)
        let boris = library("boris")
        boris.configureSignInStore(locked)
        locked.refuses = true
        boris.signOut()
        left = []
        JellyfinSortStore(defaults: defaults).savedProfile = "anna"
        signIn(boris)
        XCTAssertEqual(JellyfinSortStore(defaults: defaults).savedProfile, "anna")

        let away = library("anna", away: true)
        away.configureSignInStore(locked)
        XCTAssertNil(away.user)
        away.signOut()
        XCTAssertEqual(left, ["anna"], "that sign-in was forgotten, and not the one of the last account")

        // The disk is full. The next launch tries again.
        left = []
        removes = false
        let full = library("carla")
        signIn(full)
        full.signOut()
        XCTAssertNotNil(full.sessionNotice)
        XCTAssertEqual(JellyfinSortStore(defaults: defaults).leftProfiles, ["carla"])

        // She signs in again, and the disk is still full. A file that is kept now would be removed with the old ones.
        let again = library("carla")
        signIn(again)
        let listing = JellyfinSubtitleReply(tracks: [], item: "film", edition: "edition")
        XCTAssertEqual(left, ["carla", "carla"], "tried again")
        XCTAssertNil(again.subtitleEdition(listing))
        removes = true
        library("nobody").removeLeftAccounts()
        XCTAssertEqual(left, ["carla", "carla", "carla"])
        XCTAssertEqual(JellyfinSortStore(defaults: defaults).leftProfiles, [])
        XCTAssertNotNil(again.subtitleEdition(listing))
    }

    func testLockedStoreAndOfflineServerRetainGrantButRevocationForgetsIt() {
        let store = MemorySignIn(saved)
        store.locked = true
        var revoked = false
        let library = JellyfinLibrary { request, reply in
            XCTAssertEqual(request["action"] as? String, "restore")
            reply(JellyfinReply(error: "Unavailable", expired: revoked))
        }
        library.configureSignInStore(store)
        XCTAssertTrue(library.canRetryRestore)
        XCTAssertNotNil(library.sessionNotice)
        store.locked = false
        library.retryRestore()
        XCTAssertTrue(library.canRetryRestore)
        XCTAssertEqual(store.removals, 0)
        revoked = true
        library.retryRestore()
        XCTAssertNil(library.user)
        XCTAssertNil(store.session)
        XCTAssertFalse(library.canRetryRestore)
        XCTAssertNotNil(library.sessionNotice)
    }

    func testChangedServerIdentityShowsCoreWarningAndRetainsGrant() {
        let store = MemorySignIn(saved)
        let warning = "The server identity changed. Check the address and sign in again."
        let library = JellyfinLibrary { request, reply in
            XCTAssertEqual(request["action"] as? String, "restore")
            reply(JellyfinReply(error: warning, expired: false, serverChanged: true))
        }
        library.configureSignInStore(store)
        XCTAssertTrue(library.sessionNotice?.contains(warning) == true)
        XCTAssertFalse(library.canRetryRestore)
        XCTAssertTrue(library.canForgetSignIn)
        XCTAssertEqual(store.removals, 0)
        XCTAssertEqual(store.session?.credential, saved.credential)
        XCTAssertNil(library.user)
    }

    func testDeniedKeychainAccessOffersANewSignInWithoutRetryLoop() {
        let store = MemorySignIn(saved)
        store.denied = true
        let library = JellyfinLibrary { _, _ in XCTFail("No server contact") }
        library.configureSignInStore(store)
        XCTAssertFalse(library.canRetryRestore)
        XCTAssertTrue(library.canForgetSignIn)
        XCTAssertTrue(library.sessionNotice?.contains("Sign in again") == true)
        XCTAssertEqual(store.removals, 0)
    }

    func testOfflineSignOutAlsoForgetsSavedSession() {
        let store = MemorySignIn(saved)
        let library = JellyfinLibrary { request, reply in
            if request["action"] as? String == "restore" { reply(JellyfinReply(error: "Offline")) }
        }
        library.configureSignInStore(store)
        library.signOut()
        XCTAssertNil(store.session)
        XCTAssertFalse(library.canRetryRestore)
    }

    func testPrivateDetachesRestoredAccountAndReverifiesOnlyOnReturn() {
        let store = MemorySignIn(saved)
        var policies: [Bool] = []
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "disconnect": reply(JellyfinReply())
            case "restore": reply(JellyfinReply(user: "Viewer"))
            case "visibility":
                let guest = request["private_session"] as? Bool == true
                policies.append(guest)
                if guest { XCTAssertNil(request["viewing"]) }
                reply(JellyfinReply(viewing: !guest, writable: !guest, sync: !guest))
            case "resume", "recent", "history": reply(JellyfinReply(items: []))
            default: XCTFail("Unexpected action")
            }
        }
        library.configureSignInStore(store)
        XCTAssertTrue(library.syncEnabled)
        library.observePlayback(SessionSnapshot(), privateSession: true)
        XCTAssertNil(library.user)
        XCTAssertEqual(library.server, "")
        XCTAssertEqual(store.reads, 1)
        XCTAssertEqual(store.session?.credential, saved.credential)
        XCTAssertFalse(library.syncEnabled)
        XCTAssertFalse(library.viewingAvailable)
        library.observePlayback(SessionSnapshot(), privateSession: false)
        XCTAssertEqual(library.user, "Viewer")
        XCTAssertTrue(library.syncEnabled)
        XCTAssertEqual(policies, [false, false])
        XCTAssertEqual(store.reads, 2)
        XCTAssertEqual(store.saves, 0)
        XCTAssertEqual(store.removals, 0)
    }

    func testPrivateSignInNeverReadsReplacesOrErasesNormalGrant() {
        let store = MemorySignIn(saved)
        var actions: [String] = []
        let library = JellyfinLibrary { request, reply in
            let action = request["action"] as? String ?? ""
            actions.append(action)
            switch action {
            case "login": reply(JellyfinReply(user: "Guest"))
            case "restore": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply())
            case "resume", "recent": reply(JellyfinReply(items: []))
            case "logout", "disconnect": break
            default: XCTFail("Unexpected action: \(action)")
            }
        }
        library.observePlayback(SessionSnapshot(), privateSession: true)
        library.configureSignInStore(store)
        XCTAssertEqual(store.reads, 0)
        library.connect(password: "fixture")
        XCTAssertEqual(library.user, "Guest")
        library.signOut()
        XCTAssertEqual(store.removals, 0)
        XCTAssertEqual(store.saves, 0)
        library.observePlayback(SessionSnapshot(), privateSession: false)
        XCTAssertEqual(store.reads, 1)
        XCTAssertEqual(library.user, "Viewer")
        XCTAssertEqual(library.server, saved.server)
        XCTAssertEqual(Array(actions.suffix(5)), ["disconnect", "restore", "visibility", "resume", "recent"])
    }

    func testDismissDoesNotRevokeAndPrivateTransitionDropsLateRestore() {
        let store = MemorySignIn(saved)
        var delayed: ((JellyfinReply) -> Void)?
        var actions: [String] = []
        let library = JellyfinLibrary { request, reply in
            let action = request["action"] as? String ?? ""
            actions.append(action)
            if action == "restore" { delayed = reply }
        }
        library.configureSignInStore(store)
        library.dismiss()
        XCTAssertTrue(library.restoring)
        library.observePlayback(SessionSnapshot(), privateSession: true)
        delayed?(JellyfinReply(user: "Viewer"))
        XCTAssertEqual(actions, ["restore", "disconnect"])
        XCTAssertNil(library.user)
        XCTAssertFalse(library.restoring)
        XCTAssertEqual(store.removals, 0)
        XCTAssertEqual(library.server, "")
    }

    func testFailureApplyingVisibilityDoesNotExposeOrRevokeRestoredProfile() {
        let store = MemorySignIn(saved)
        var actions: [String] = []
        let library = JellyfinLibrary { request, reply in
            let action = request["action"] as? String ?? ""
            actions.append(action)
            if action == "restore" { reply(JellyfinReply(user: "Viewer")) }
            if action == "visibility" { reply(JellyfinReply(error: "Offline")) }
        }
        library.configureSignInStore(store)
        XCTAssertEqual(actions, ["restore", "visibility", "disconnect"])
        XCTAssertTrue(library.canRetryRestore)
        XCTAssertNil(library.user)
        XCTAssertEqual(store.removals, 0)
    }

    func testOptOutAndHTTPNeverRequestGrant() {
        for (http, password) in [(false, false), (false, true), (true, false)] {
            let store = MemorySignIn()
            let library = JellyfinLibrary { request, reply in
                switch request["action"] as? String {
                case "connect", "login": reply(JellyfinReply(user: "Viewer"))
                case "visibility": reply(JellyfinReply())
                case "resume", "recent": reply(JellyfinReply(items: []))
                default: XCTFail("Unexpected action")
                }
            }
            library.configureSignInStore(store)
            library.keepSignedIn = http
            library.server = http ? "http://video.example.org" : saved.server
            library.connect(password: password ? "fixture" : nil, allowLANHTTP: http)
            XCTAssertEqual(library.user, "Viewer")
            XCTAssertEqual(store.saves, 0)
            let next = JellyfinLibrary { _, _ in XCTFail("Unexpected restore") }
            next.configureSignInStore(store)
            XCTAssertNil(next.user)
        }
        for url in ["http://video.example.org", "https://user@example.org", "https://example.org/?secret"] {
            XCTAssertFalse(JellyfinSavedSession(server: url, credential: "fixture").valid)
        }
    }

    func testFailedSaveLeavesLoginUsableAndLateExportCannotUndoSignOut() {
        let store = MemorySignIn()
        var export: ((JellyfinReply) -> Void)?
        let library = JellyfinLibrary { request, reply in
            switch request["action"] as? String {
            case "login": reply(JellyfinReply(user: "Viewer"))
            case "visibility": reply(JellyfinReply())
            case "credential": export = reply
            case "resume", "recent": reply(JellyfinReply(items: []))
            case "logout": break
            default: XCTFail("Unexpected action")
            }
        }
        library.configureSignInStore(store)
        let grant = JellyfinReply(server: saved.server, credential: saved.credential)
        store.locked = true
        library.connect(password: "fixture")
        export?(grant)
        XCTAssertEqual(library.user, "Viewer")
        XCTAssertNotNil(library.sessionNotice)
        library.signOut()
        store.locked = false
        library.connect(password: "fixture")
        library.signOut()
        export?(grant)
        XCTAssertNil(store.session)
        XCTAssertEqual(store.saves, 1)
    }
}
