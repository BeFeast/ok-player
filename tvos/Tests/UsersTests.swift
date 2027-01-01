import XCTest
@testable import TVSession

/// The secure store, which can refuse a step or lose the app in the middle of it.
private final class Items: TVSecretItems {
    struct Lost: Error {}
    var kept: [String: Data] = [:]
    /// So many changes still work. Then every one fails, as if the app had ended there.
    var changesLeft = Int.max
    var isLocked = false
    private(set) var changes = 0

    private func change() throws {
        guard changesLeft > 0 else { throw Lost() }
        changesLeft -= 1
        changes += 1
    }
    func read(_ name: String) throws -> Data? {
        if isLocked { throw Lost() }
        return kept[name]
    }
    func write(_ data: Data, _ name: String) throws { try change(); kept[name] = data }
    func delete(_ name: String) throws { try change(); kept[name] = nil }
}

/// Several people with sign-ins of their own on one device (#2028).
@MainActor
final class UsersTests: XCTestCase {
    private let server = "a609c45521834c4792f30218c99c56e5"
    private let ada = "367d08cda7cd4011b0aa63b0c2958c27"
    private let grace = "467d08cda7cd4011b0aa63b0c2958c27"
    private let items = Items()
    private var asked: [[String: Any]] = []
    /// Who signs in with the next code, by the id on the server.
    private var signsIn = ""
    private var names: [String: String] = [:]
    /// Who the core has open now.
    private var inCore: String?
    private var refusesPairing = false
    private var expired: Set<String> = []
    private var turns = 0
    private var served = 0
    private var onRestore: (String) async -> Void = { _ in }

    override func setUp() async throws { names = [ada: "Ada", grace: "Grace"] }

    private func credential(_ user: String, token: String = "token") -> String {
        let fields = ["server_id": server, "user_id": user, "token": token]
        return try! JSONSerialization.data(withJSONObject: fields, options: .sortedKeys).base64EncodedString()
    }

    private func grant(_ user: String, _ libraries: [String]? = nil) -> TVGrant {
        TVGrant(server: "https://example.org", credential: credential(user), allowedLibraries: libraries)
    }

    private func actions(_ name: String) -> [[String: Any]] { asked.filter { $0["action"] as? String == name } }
    /// What a version that knows one sign-in finds.
    private func older() -> TVGrant? { items.kept[TVUsers.single].flatMap { try? JSONDecoder().decode(TVGrant.self, from: $0) } }
    private func allowed() -> [String]? { actions("visibility").last?["allowed_libraries"] as? [String] }

    private func launch() -> (TVSession, TVUsers) {
        // Another run of the app has another core.
        inCore = nil
        let users = TVUsers(items: items)
        let device = TVDevice(name: "iPhone", own: .init(places: URL(fileURLWithPath: "/places")))
        let session = TVSession(store: users, address: "https://example.org", device: device, waitForPoll: {}) { [self] request in
            asked.append(request)
            // One request at a time, in their order.
            let turn = turns
            turns += 1
            while turn != served { await Task.yield() }
            defer { served += 1 }
            switch request["action"] as? String {
            case "connect":
                // The core ends the sign-in that is open, on the server too.
                XCTAssertNil(inCore, "somebody would be signed out on the server")
                if refusesPairing { return TVReply(error: "Quick Connect is off.") }
                inCore = signsIn
                return TVReply(user: names[signsIn])
            case "restore":
                let user = [ada, grace].first { request["credential"] as? String == credential($0) } ?? ""
                await onRestore(user)
                if expired.contains(user) { return TVReply(error: "Sign in again.", expired: true) }
                XCTAssertNil(inCore, "the core takes one at a time")
                inCore = user
                return TVReply(user: names[user])
            case "disconnect", "logout":
                inCore = nil
                return TVReply()
            case "credential": return TVReply(server: "https://example.org", credential: credential(inCore ?? ""))
            case "visibility":
                let allowed = request["allowed_libraries"] as? [String] ?? []
                return TVReply(libraries: [], choices: ["films", "lectures"].map {
                    TVLibraryChoice(id: $0, title: $0, shown: allowed.contains($0))
                })
            case "row": return TVReply(items: [TVRow(id: "film", title: "Last Local", kind: "Movie")])
            case "tvplay": return TVReply(stream: "http://127.0.0.1:4810/test/master.m3u8", place: "place of \(names[inCore ?? ""] ?? "")")
            default: return TVReply()
            }
        }
        return (session, users)
    }

    /// Ada from before, and Grace beside her. Each has chosen libraries.
    private func both() async -> (TVSession, TVUsers) {
        items.kept[TVUsers.single] = try! JSONEncoder().encode(grant(ada, ["films"]))
        let (session, users) = launch()
        await session.start()
        signsIn = grace
        await session.addUser()
        await session.pair()
        await session.show(["lectures"])
        return (session, users)
    }

    // MARK: The update

    func testTheOnlySignInFromBeforeTheUpdateIsTheFirstUser() async throws {
        items.kept[TVUsers.single] = try JSONEncoder().encode(grant(ada, ["films"]))
        let (session, users) = launch()
        await session.start()
        XCTAssertEqual(session.user, "Ada")
        XCTAssertTrue(session.isOpen, "nobody has to choose the libraries again")
        XCTAssertEqual(allowed(), ["films"])
        XCTAssertEqual(users.list.map(\.name), ["Ada"], "the name comes from the server")
        XCTAssertEqual(older(), grant(ada, ["films"]))

        let (later, again) = launch()
        await later.start()
        XCTAssertEqual(later.user, "Ada")
        XCTAssertEqual(again.list, users.list)
    }

    /// Cut off after each step, the next start has the sign-in all the same.
    func testAnUpdateThatIsCutOffLosesNothing() async throws {
        let old = try JSONEncoder().encode(grant(ada, ["films"]))
        for steps in 0...4 {
            items.kept = [TVUsers.single: old]
            items.changesLeft = steps
            inCore = nil
            let (session, _) = launch()
            await session.start()
            XCTAssertEqual(session.user, "Ada", "\(steps) steps")
            XCTAssertTrue(session.isOpen)

            items.changesLeft = .max
            let (later, users) = launch()
            await later.start()
            XCTAssertEqual(later.user, "Ada", "after \(steps) steps")
            XCTAssertEqual(allowed(), ["films"])
            XCTAssertEqual(users.list.map(\.name), ["Ada"])
            XCTAssertEqual(older(), grant(ada, ["films"]))
        }
    }

    func testAnOlderVersionFindsTheOneInUseAndNobodyAfterASignOut() async {
        let (session, users) = await both()
        XCTAssertEqual(older(), grant(grace, ["lectures"]))
        await session.use(users.list[0].id)
        XCTAssertEqual(older(), grant(ada, ["films"]))
        await session.show(["films", "lectures"])
        XCTAssertEqual(older()?.allowedLibraries, ["films", "lectures"])
        // Somebody who only looks at the form has not left.
        await session.addUser()
        XCTAssertEqual(older()?.allowedLibraries, ["films", "lectures"])
        await session.cancelAdding()

        await session.signOut()
        XCTAssertNil(older(), "the other one was not in use")
        XCTAssertEqual(users.list.map(\.name), ["Grace"])

        // An older version was used in between. The list of everybody counts.
        items.kept[TVUsers.single] = try? JSONEncoder().encode(grant(ada))
        let (later, again) = launch()
        await later.start()
        XCTAssertNil(later.user)
        XCTAssertEqual(again.list.map(\.name), ["Grace"])
        XCTAssertNil(older())
    }

    func testALockedOrUnreadableStoreIsLeftAsItIs() async throws {
        let old = try JSONEncoder().encode(grant(ada))
        items.kept[TVUsers.single] = old
        items.isLocked = true
        let (session, _) = launch()
        await session.start()
        XCTAssertNotNil(session.error)
        XCTAssertEqual(items.changes, 0)
        items.isLocked = false
        await session.retry()
        XCTAssertEqual(session.user, "Ada")

        let strange = Data("{\"version\":2,\"users\":[]}".utf8)
        items.kept = [TVUsers.all: strange]
        let (other, _) = launch()
        await other.start()
        XCTAssertNotNil(other.error)
        await other.signOut()
        XCTAssertEqual(items.kept[TVUsers.all], strange)
    }

    // MARK: Two of them

    func testASecondUserComesBesideTheFirstAndEachKeepsTheirLibraries() async {
        let (session, users) = await both()
        XCTAssertEqual(users.list.map(\.name), ["Ada", "Grace"])
        XCTAssertEqual(users.current?.name, "Grace")
        XCTAssertTrue(actions("logout").isEmpty, "the server is not told that Ada has left")

        await session.use(users.list[0].id)
        XCTAssertEqual(session.user, "Ada")
        XCTAssertEqual(inCore, ada)
        XCTAssertEqual(allowed(), ["films"])
        await session.use(users.list[1].id)
        XCTAssertEqual(session.user, "Grace")
        XCTAssertEqual(allowed(), ["lectures"])

        let (later, _) = launch()
        await later.start()
        XCTAssertEqual(later.user, "Grace", "the last one is there after a start")
        XCTAssertEqual(allowed(), ["lectures"])
    }

    func testTheLibrariesOfANewUserAreChosenFirst() async throws {
        items.kept[TVUsers.single] = try JSONEncoder().encode(grant(ada, ["films"]))
        let (session, users) = launch()
        await session.start()
        signsIn = grace
        await session.addUser()
        XCTAssertFalse(session.isOpen)
        XCTAssertNil(session.user)
        await session.pair()
        XCTAssertEqual(session.user, "Grace")
        XCTAssertFalse(session.isOpen, "nobody has asked Grace yet")
        XCTAssertEqual(allowed(), [])
        XCTAssertEqual(users.list.count, 2)
    }

    func testAnAttemptThatIsGivenUpChangesNothing() async throws {
        items.kept[TVUsers.single] = try JSONEncoder().encode(grant(ada, ["films"]))
        let (session, users) = launch()
        await session.start()
        refusesPairing = true
        await session.addUser()
        await session.pair()
        XCTAssertNotNil(session.error)
        // The screen with the code ends this way.
        await session.signOut()
        XCTAssertEqual(users.list.map(\.name), ["Ada"])
        XCTAssertTrue(users.isAdding)
        await session.cancelAdding()
        XCTAssertEqual(session.user, "Ada")
        XCTAssertEqual(allowed(), ["films"])

        // Or the app is closed over the form.
        await session.addUser()
        let (later, _) = launch()
        await later.start()
        XCTAssertEqual(later.user, "Ada")
    }

    /// A sign-in over an unencrypted address is not kept. What its viewer chooses says nothing about others.
    func testAUserWhoIsNotKeptChangesNothingOfTheOneBefore() async throws {
        items.kept[TVUsers.single] = try JSONEncoder().encode(grant(ada, ["films"]))
        let (session, users) = launch()
        await session.start()
        await session.addUser()
        session.address = "http://192.0.2.1:8096"
        signsIn = grace
        await session.pair()
        await session.show(["lectures"])
        XCTAssertEqual(session.user, "Grace")
        XCTAssertEqual(allowed(), ["lectures"])
        XCTAssertEqual(users.list.map(\.name), ["Ada"])
        await session.use(users.list[0].id)
        XCTAssertEqual(session.user, "Ada")
        XCTAssertEqual(allowed(), ["films"])
    }

    func testSigningInOnceMoreIsNoOtherUser() async {
        let (session, users) = await both()
        signsIn = ada
        await session.addUser()
        await session.pair()
        XCTAssertEqual(users.list.map(\.name), ["Ada", "Grace"])
        XCTAssertEqual(users.current?.name, "Ada")
    }

    func testSigningOutTakesOnlyTheOneInUse() async {
        let (session, users) = await both()
        await session.signOut()
        XCTAssertEqual(users.list.map(\.name), ["Ada"])
        XCTAssertNil(session.user)
        XCTAssertEqual(actions("logout").count, 1)
        await session.use(users.list[0].id)
        XCTAssertEqual(session.user, "Ada")
        await session.signOut()
        let (later, nobody) = launch()
        await later.start()
        XCTAssertNil(later.user)
        XCTAssertTrue(nobody.list.isEmpty)
        XCTAssertFalse(String(decoding: items.kept[TVUsers.all] ?? Data(), as: UTF8.self).contains("credential"))
    }

    func testASignInThatTheServerEndedLeavesTheOthers() async {
        let (session, users) = await both()
        expired = [ada]
        await session.use(users.list[0].id)
        XCTAssertNil(session.user)
        XCTAssertEqual(users.list.map(\.name), ["Grace"])
        await session.use(users.list[0].id)
        XCTAssertEqual(session.user, "Grace")
    }

    func testAnswersOfTheOneBeforeCountNoMore() async {
        let (session, users) = await both()
        let (first, second) = (users.list[0].id, users.list[1].id)
        // Jellyfin is slow for Ada, and the viewer changes their mind meanwhile.
        onRestore = { user in
            while user == self.ada, users.currentID != second { await Task.yield() }
        }
        let before = session.policies
        let asks = actions("restore").count
        async let slow: Void = session.use(first)
        while actions("restore").count == asks { await Task.yield() }
        XCTAssertGreaterThan(session.policies, before, "what was asked for Grace is void at once")
        XCTAssertFalse(session.isOpen)
        await session.use(second)
        await slow
        XCTAssertEqual(session.user, "Grace")
        XCTAssertEqual(users.current?.name, "Grace")
        XCTAssertEqual(allowed(), ["lectures"])
    }

    func testAFilmEndsAndItsPlaceIsKeptBeforeSomebodyElseComes() async throws {
        let (session, users) = await both()
        await session.playChosen("film", from: 0, resumes: true, wanted: { true }) { XCTFail($0) }
        let request = try XCTUnwrap(session.presentation)
        _ = await session.stream(request)
        let player = Player()
        session.attach(player, for: request)
        session.reached(.picture, request)
        session.report(request, phase: .playing, seconds: 1, hasVideo: true)
        player.position = 600
        session.rememberPlace(request)
        asked = []
        await session.use(users.list[0].id)
        XCTAssertNil(session.presentation)
        let order = asked.compactMap { $0["action"] as? String }
        let kept = try XCTUnwrap(order.firstIndex(of: "observe"))
        XCTAssertLessThan(kept, try XCTUnwrap(order.firstIndex(of: "disconnect")))
        XCTAssertEqual(asked[kept]["stream"] as? String, "place of Grace")
        XCTAssertEqual(asked[kept]["position"] as? Double, 600)
    }

    func testAPrivateSessionGoesOnWithTheNextUser() async {
        let (session, users) = await both()
        await session.setPrivate(true)
        await session.use(users.list[0].id)
        XCTAssertTrue(session.privateSession)
        XCTAssertEqual(actions("visibility").last?["private_session"] as? Bool, true)
    }

    func testAChoiceThatCouldNotBeKeptIsSaidAndStillCounts() async {
        let (session, users) = await both()
        items.changesLeft = 0
        await session.use(users.list[0].id)
        XCTAssertEqual(session.user, "Ada")
        XCTAssertNotNil(session.warning)
    }
}

@MainActor
private final class Player: TVTransport {
    var position = 0.0
    var duration: Double? = 5400
    var paused = false
    func setPaused(_ paused: Bool) { self.paused = paused }
    func seek(to seconds: Double) { position = seconds }
}
