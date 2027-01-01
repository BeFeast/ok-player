import XCTest
@testable import TVSession

private final class Items: TVSecretItems {
    var kept: [String: Data] = [:]
    func read(_ name: String) throws -> Data? { kept[name] }
    func write(_ data: Data, _ name: String) throws { kept[name] = data }
    func delete(_ name: String) throws { kept[name] = nil }
}

private final class Copy: TVPlaceCopy, @unchecked Sendable {
    private let lock = NSLock()
    private var documents: [String: Data]? = [:]
    func load() -> [String: Data]? { lock.withLock { documents } }
    func save(_ documents: [String: Data]?) { lock.withLock { self.documents = documents } }
}

@MainActor
private final class Player: TVTransport {
    var position = 0.0
    var duration: Double? = 5400
    var paused = false
    func setPaused(_ paused: Bool) { self.paused = paused }
    func seek(to seconds: Double) { position = seconds }
}

/// An Apple TV that one user was signed in to before the update, and another one joins (#2028).
@MainActor
final class HouseholdTests: XCTestCase {
    private let server = "a609c45521834c4792f30218c99c56e5"
    private let ids = ["Living Room": "367d08cda7cd4011b0aa63b0c2958c27", "Ada": "467d08cda7cd4011b0aa63b0c2958c27"]
    private let folder = FileManager.default.temporaryDirectory.appendingPathComponent("household-\(UUID().uuidString)")
    private let items = Items()
    private let copy = Copy()
    private var asked: [[String: Any]] = []
    private var signsIn = "Ada"
    private var pairs = true
    private var inCore: String?
    private var now = ContinuousClock.now
    /// An older core does not name the document.
    private var namesDocuments = true

    override func tearDown() { try? FileManager.default.removeItem(at: folder) }

    private func credential(_ name: String) -> String {
        let fields = ["server_id": server, "user_id": ids[name]!, "token": "token"]
        return try! JSONSerialization.data(withJSONObject: fields, options: .sortedKeys).base64EncodedString()
    }
    private func grant(_ name: String) -> TVGrant { TVGrant(server: "https://example.org", credential: credential(name)) }
    private func file(_ name: String) -> String { "jellyfin-viewing-v1-\(name.filter(\.isLetter)).json" }
    private func place(_ name: String) -> String? { try? String(contentsOf: folder.appendingPathComponent(file(name)), encoding: .utf8) }
    private func write(_ position: Double, _ name: String) {
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try? Data("{\"position\":\(position)}".utf8).write(to: folder.appendingPathComponent(file(name)))
    }
    private func actions(_ name: String) -> Int { asked.filter { $0["action"] as? String == name }.count }

    private func launch(handedOver: ((_ save: (TVGrant) throws -> Void) throws -> TVGrantSource?)? = nil) -> (TVSession, TVUsers) {
        inCore = nil
        let users = TVUsers(items: items, isShared: true, handedOver: handedOver)
        let device = TVDevice(places: TVPlaces(directory: folder, copy: copy))
        let session = TVSession(store: users, address: "https://example.org", device: device, waitForPoll: {}) { [self] request in
            asked.append(request)
            switch request["action"] as? String {
            case "connect":
                XCTAssertNil(inCore, "somebody would be signed out on the server")
                guard pairs else { return TVReply(error: "Quick Connect is off.") }
                inCore = signsIn
                return TVReply(user: inCore)
            case "restore":
                XCTAssertNil(inCore, "the core takes one at a time")
                inCore = ids.keys.first { request["credential"] as? String == credential($0) }
                return TVReply(user: inCore)
            case "disconnect", "logout":
                inCore = nil
                return TVReply()
            case "credential": return TVReply(server: "https://example.org", credential: credential(inCore ?? ""))
            case "visibility": return TVReply(libraries: [], document: namesDocuments ? file(inCore ?? "") : nil)
            case "row": return TVReply(items: [TVRow(id: "film", title: "Last Local", kind: "Movie")])
            case "tvplay": return TVReply(stream: "http://127.0.0.1:4810/test/master.m3u8", place: "key")
            case "observe":
                write(request["position"] as? Double ?? 0, inCore ?? "")
                return TVReply()
            default: return TVReply()
            }
        }
        session.clock = { [self] in now }
        return (session, users)
    }

    private func watch(_ session: TVSession, to position: Double) async throws {
        await session.playChosen("film", from: 0, wanted: { true }) { XCTFail($0) }
        let request = try XCTUnwrap(session.presentation)
        _ = await session.stream(request)
        let player = Player()
        session.attach(player, for: request)
        session.reached(.picture, request)
        player.position = position
        session.rememberPlace(request)
        XCTAssertTrue(session.stop())
        await session.placeIsKept()
    }

    /// The Living Room from the version before, and Ada beside it. Both have watched something.
    private func both() async throws -> (TVSession, TVUsers) {
        items.kept[TVUsers.single] = try JSONEncoder().encode(grant("Living Room"))
        write(1200, "Living Room")
        let (session, users) = launch()
        await session.start()
        await session.addUser()
        await session.pair()
        try await watch(session, to: 300)
        return (session, users)
    }

    func testTheOneFromBeforeTheUpdateStaysAndAnotherJoins() async throws {
        let (session, users) = try await both()
        XCTAssertEqual(users.list.map(\.name), ["Living Room", "Ada"])
        XCTAssertEqual(session.user, "Ada")
        XCTAssertEqual(actions("logout"), 0)
        XCTAssertEqual(place("Living Room"), "{\"position\":1200.0}")
        XCTAssertEqual(place("Ada"), "{\"position\":300.0}")

        await session.use(users.list[0].id)
        XCTAssertEqual(session.user, "Living Room")
        try await watch(session, to: 1500)
        await session.use(users.list[1].id)
        XCTAssertEqual(session.user, "Ada")
        XCTAssertEqual(place("Living Room"), "{\"position\":1500.0}")
        XCTAssertEqual(place("Ada"), "{\"position\":300.0}")

        // tvOS has emptied the caches, and the app starts again.
        try FileManager.default.removeItem(at: folder)
        let (later, _) = launch()
        await later.start()
        XCTAssertEqual(later.user, "Living Room", "Ada was a guest, and a start belongs to the household")
        XCTAssertEqual(place("Living Room"), "{\"position\":1500.0}")
        XCTAssertEqual(place("Ada"), "{\"position\":300.0}")
    }

    func testTheHouseholdCanStartWithAnother() async throws {
        let (_, users) = try await both()
        XCTAssertEqual(users.primary?.name, "Living Room")
        try users.startWith(users.list[1].id)
        let (later, again) = launch()
        await later.start()
        XCTAssertEqual(later.user, "Ada")
        await later.signOut()
        XCTAssertEqual(again.primary?.name, "Living Room", "whoever is left")
    }

    /// The places of somebody who was signed out before were put back by hand. They wait for that one.
    func testADocumentThatIsPutBackWaitsForItsUser() async throws {
        items.kept[TVUsers.single] = try JSONEncoder().encode(grant("Living Room"))
        write(1200, "Living Room")
        write(4000, "Ada")
        let (session, _) = launch()
        await session.start()
        try await watch(session, to: 1300)
        // tvOS may empty the caches before Ada comes.
        try FileManager.default.removeItem(at: folder)
        await session.addUser()
        await session.pair()
        XCTAssertEqual(session.user, "Ada")
        XCTAssertEqual(place("Ada"), "{\"position\":4000.0}")
        XCTAssertEqual(place("Living Room"), "{\"position\":1300.0}")
    }

    func testSigningOutTakesThePlacesOfOneAndNotOfTheOther() async throws {
        let (session, users) = try await both()
        await session.signOut()
        XCTAssertNil(place("Ada"))
        XCTAssertEqual(place("Living Room"), "{\"position\":1200.0}")
        XCTAssertEqual(copy.load()?.keys.sorted(), [file("Living Room")])
        XCTAssertEqual(users.list.map(\.name), ["Living Room"])

        await session.use(users.list[0].id)
        XCTAssertEqual(session.user, "Living Room")
        XCTAssertNil(place("Ada"), "the copy does not bring it back")
        // The last one takes everything along, as before.
        await session.signOut()
        XCTAssertNil(place("Living Room"))
        XCTAssertEqual(copy.load(), [:])
    }

    /// Right after the update, without the server: nobody has said yet which document is whose.
    func testWithoutANameOnlyWhatBelongsToNobodyElseGoes() async throws {
        let (session, users) = try await both()
        write(1, "Somebody")
        let places = TVPlaces(directory: folder, copy: copy)
        await places.forget(nil, keeping: [file("Ada")])
        XCTAssertNil(place("Somebody"))
        XCTAssertNil(place("Living Room"))
        XCTAssertNotNil(place("Ada"))
        await places.forget(nil, keeping: [nil])
        XCTAssertNotNil(place("Ada"), "nothing goes on a guess")
        XCTAssertEqual(users.list.count, 2)
        XCTAssertEqual(session.user, "Ada")
    }

    func testACodeThatIsGivenUpLeavesAllPlaces() async throws {
        let (session, users) = try await both()
        pairs = false
        await session.addUser()
        await session.pair()
        await session.signOut()
        XCTAssertNotNil(place("Ada"))
        XCTAssertNotNil(place("Living Room"))
        XCTAssertEqual(users.list.count, 2)
        await session.cancelAdding()
        XCTAssertEqual(session.user, "Ada")
    }

    func testAGrantThatIsHandedOverBecomesAUserBesideTheOthers() async throws {
        items.kept[TVUsers.single] = try JSONEncoder().encode(grant("Living Room"))
        var waits = true
        let (session, users) = launch { [self] save in
            guard waits else { return nil }
            try save(grant("Ada"))
            waits = false
            return .enrollment
        }
        await session.start()
        XCTAssertEqual(session.user, "Ada")
        XCTAssertEqual(session.connectivity.source, .enrollment)
        XCTAssertEqual(users.list.count, 2)
        await session.use(users.list[0].id)
        XCTAssertEqual(session.user, "Living Room")
        XCTAssertEqual(session.connectivity.source, .keychain)
    }

    // MARK: Somebody from a phone

    private let phone = "phone-of-ada", other = "another-phone"

    private func brought() -> PhoneJoin {
        PhoneJoin(phone: phone, id: "", name: "Ada", server: "https://example.org", credential: credential("Ada"))
    }

    /// The Living Room watches, and the phone of Ada has brought her account.
    private func home() async throws -> (TVSession, TVUsers, TVHousehold, ada: String) {
        items.kept[TVUsers.single] = try JSONEncoder().encode(grant("Living Room"))
        let (session, users) = launch()
        await session.start()
        let household = TVHousehold(session: session)
        household.join(brought())
        return (session, users, household, try XCTUnwrap(users.list.last?.id))
    }

    /// A film on the screen with a picture.
    private func open(_ session: TVSession) async throws -> (TVPresentation, Player) {
        await session.playChosen("film", from: 0, wanted: { true }) { XCTFail($0) }
        let request = try XCTUnwrap(session.presentation)
        _ = await session.stream(request)
        let player = Player()
        session.attach(player, for: request)
        session.reached(.picture, request)
        session.report(request, phase: .playing, seconds: 1, hasVideo: true)
        return (request, player)
    }

    func testAnAccountThatAPhoneBringsDisturbsNobodyAndBelongsToThatPhone() async throws {
        let (session, users, _, ada) = try await home()
        XCTAssertEqual(session.user, "Living Room")
        XCTAssertEqual(actions("disconnect") + actions("logout"), 0)
        XCTAssertEqual(users.primary?.name, "Living Room")
        let told = session.remoteState().users
        XCTAssertEqual(told.map(\.name), ["Living Room", "Ada"])
        XCTAssertEqual(told.map(\.household), [true, false])
        XCTAssertEqual(told.map(\.current), [true, false])
        XCTAssertEqual(told.map(\.phones), [[], [phone]])
        XCTAssertEqual(users.phones(of: ada), [phone])
    }

    func testAfterTheirFilmTheHouseholdHasItsOwnLibraryAgain() async throws {
        write(1200, "Living Room")
        let (session, _, household, ada) = try await home()
        await household.use(ada)
        XCTAssertEqual(session.user, "Ada")
        XCTAssertEqual(session.remoteState().users.map(\.current), [false, true])
        let (request, player) = try await open(session)
        await household.look()
        player.position = 700
        session.rememberPlace(request)
        now += .seconds(3600)
        await household.look()
        XCTAssertEqual(session.user, "Ada", "a film lasts as long as it does")

        session.closeVideo(request, phase: .ended)
        await household.look()
        now += .seconds(2)
        await household.look()
        XCTAssertEqual(session.user, "Ada", "another one may follow")
        now += .seconds(3)
        await household.look()
        XCTAssertEqual(session.user, "Living Room")
        XCTAssertNil(household.guest)
        XCTAssertNotNil(place("Ada"), "her place is hers")
        XCTAssertEqual(place("Living Room"), "{\"position\":1200.0}")
    }

    /// Going back to an older version must not leave the library of a guest open to everybody.
    func testAnOlderVersionFindsTheHouseholdAndNeverAGuest() async throws {
        let older = { [self] in items.kept[TVUsers.single].flatMap { try? JSONDecoder().decode(TVGrant.self, from: $0) } }
        let (session, users, household, ada) = try await home()
        XCTAssertEqual(older(), grant("Living Room"))
        await household.use(ada)
        XCTAssertEqual(session.user, "Ada")
        XCTAssertEqual(older(), grant("Living Room"))
        household.viewerChose()
        await session.use(users.list[0].id)
        await session.signOut()
        XCTAssertNil(older(), "Ada came with a phone")
    }

    func testStopAndAFailureEndTheVisitToo() async throws {
        let (session, _, household, ada) = try await home()
        await household.use(ada)
        _ = try await open(session)
        await household.look()
        XCTAssertTrue(session.stop())
        await household.look()
        now += .seconds(5)
        await household.look()
        XCTAssertEqual(session.user, "Living Room")

        await household.use(ada)
        let (request, _) = try await open(session)
        session.reportFailure(request, at: .player)
        await household.look()
        now += .seconds(20)
        await household.look()
        XCTAssertEqual(session.user, "Ada", "somebody may press Try Again")
        now += .seconds(20)
        await household.look()
        XCTAssertEqual(session.user, "Living Room")
        XCTAssertNil(session.presentation)
    }

    func testAGuestWhoChoosesNothingDoesNotStay() async throws {
        let (session, _, household, ada) = try await home()
        await household.use(ada)
        now += .seconds(500)
        await household.look()
        XCTAssertEqual(session.user, "Ada")
        now += .seconds(110)
        await household.look()
        XCTAssertEqual(session.user, "Living Room")
    }

    func testAChoiceOnTheTVItselfIsNoVisit() async throws {
        let (session, users, household, ada) = try await home()
        household.viewerChose()
        await session.use(ada)
        now += .seconds(600)
        await household.look()
        XCTAssertEqual(session.user, "Ada")
        // The next start belongs to the household all the same.
        let (later, _) = launch()
        await later.start()
        XCTAssertEqual(later.user, "Living Room")
        XCTAssertEqual(users.list.count, 2)
    }

    func testAnAccountGoesWithTheLastOfItsPhones() async throws {
        let (session, users, household, ada) = try await home()
        var second = brought()
        second.phone = other
        household.join(second)
        XCTAssertEqual(users.list.count, 2, "it is the same account")
        await household.forget(phone: phone)
        XCTAssertEqual(users.phones(of: ada), [other])
        await household.use(ada)
        _ = try await open(session)
        await household.forget(phone: other)
        XCTAssertEqual(session.user, "Living Room")
        XCTAssertEqual(users.list.map(\.name), ["Living Room"])
    }

    /// An account that was added on the TV itself stays when a phone goes that has it too.
    func testAnAccountOfTheTVOutlivesAPhone() async throws {
        let (_, users) = try await both()
        try users.join(grant("Ada"), name: "Ada", phone: phone)
        XCTAssertEqual(try users.forget(phone: phone), [])
        XCTAssertEqual(users.list.map(\.name), ["Living Room", "Ada"])
    }

    /// The app was updated under a film of Ada.
    func testTheFilmOfAGuestComesBackAfterAnUpdateAndThenTheHousehold() async throws {
        _ = try await home()
        let (session, users) = launch()
        await session.start()
        XCTAssertEqual(session.user, "Living Room")
        let household = TVHousehold(session: session)
        await household.comesBack(try XCTUnwrap(users.list.last?.id))
        XCTAssertEqual(session.user, "Ada")
        let (request, _) = try await open(session)
        await household.look()
        session.closeVideo(request)
        await household.look()
        now += .seconds(5)
        await household.look()
        XCTAssertEqual(session.user, "Living Room")
    }
}
