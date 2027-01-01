import XCTest
@testable import TVSession

@MainActor
private final class FakeTransport: TVTransport {
    var position = 0.0
    var duration: Double? = 5400
    var paused = false
    func setPaused(_ paused: Bool) { self.paused = paused }
    func seek(to seconds: Double) { position = seconds }
}

private final class MemoryStore: TVStore {
    var grant: TVGrant?
    let source = TVGrantSource.quickConnect
    func save(_ grant: TVGrant?) throws { self.grant = grant }
    func load() throws -> TVGrant? { grant }
}

private final class MemoryCopy: TVPlaceCopy, @unchecked Sendable {
    private let lock = NSLock()
    private var documents: [String: Data]? = [:]
    private var count = 0
    var saves: Int { lock.withLock { count } }
    func load() -> [String: Data]? { lock.withLock { documents } }
    func save(_ documents: [String: Data]?) {
        lock.withLock { (self.documents, count) = (documents, count + 1) }
    }
}

/// The places of an Apple TV, whose files tvOS may take away.
@MainActor
final class PlaceTests: XCTestCase {
    private let folder = FileManager.default.temporaryDirectory.appendingPathComponent("places-\(UUID().uuidString)")
    private let copy = MemoryCopy()
    private var asked: [[String: Any]] = []
    /// Whether the document was there when the core was told of the folder.
    private var found: [String?] = []
    /// Where the core says that the film goes on.
    private var start: Double?
    private var account = "ada"
    private let store = MemoryStore()
    private var now = ContinuousClock.now

    override func tearDown() { try? FileManager.default.removeItem(at: folder) }

    private func document(_ account: String) -> URL { folder.appendingPathComponent("jellyfin-viewing-v1-\(account).json") }
    private func text(_ account: String) -> String? { try? String(contentsOf: document(account), encoding: .utf8) }
    private func write(_ text: String, _ account: String) throws {
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try Data(text.utf8).write(to: document(account))
    }
    private func places() -> TVPlaces { TVPlaces(directory: folder, copy: copy) }
    private func actions(_ name: String) -> [[String: Any]] { asked.filter { $0["action"] as? String == name } }

    /// The core writes the place into the document of the account.
    private func makeSession() -> TVSession {
        let session = TVSession(store: store, address: "https://example.org", device: TVDevice(places: places()), waitForPoll: {}) { [self] request in
            asked.append(request)
            switch request["action"] as? String {
            case "connect", "restore": return TVReply(user: account)
            case "credential": return TVReply(server: "https://example.org", credential: "opaque")
            case "visibility":
                found.append(text(account))
                return TVReply(libraries: [])
            case "row": return TVReply(items: [TVRow(id: "film", title: "Last Local", kind: "Movie")])
            case "tvplay":
                return TVReply(stream: "http://127.0.0.1:4810/test/master.m3u8", copied: true,
                               place: "key\(actions("tvplay").count)", start: start ?? request["start"] as? Double)
            case "observe":
                try? write("{\"position\":\(request["position"] ?? 0)}", account)
                return TVReply()
            default: return TVReply()
            }
        }
        session.clock = { [self] in now }
        return session
    }

    private func film(_ session: TVSession, from listed: Double = 0, resumes: Bool = true) async throws -> (TVPresentation, FakeTransport) {
        await session.playChosen("film", from: listed, resumes: resumes, wanted: { true }) { XCTFail($0) }
        let request = try XCTUnwrap(session.presentation)
        let url = await session.stream(request)
        XCTAssertNotNil(url)
        let player = FakeTransport()
        player.position = session.place
        session.attach(player, for: request)
        session.reached(.picture, request)
        return (request, player)
    }

    func testAPlaceIsKeptAndComesBackAfterTheCachesWereEmptied() async throws {
        let session = makeSession()
        await session.pair()
        XCTAssertEqual((actions("visibility")[0]["viewing"] as? [String: String])?["directory"], folder.path)
        XCTAssertNil(actions("visibility")[0]["allowed_libraries"], "it shows every library")
        let (request, player) = try await film(session)
        player.position = 2000
        session.rememberPlace(request)
        XCTAssertTrue(session.stop())
        await session.placeIsKept()
        XCTAssertEqual(actions("observe").last?["position"] as? Double, 2000)
        XCTAssertEqual(actions("observe").last?["stopped"] as? Bool, true)

        try FileManager.default.removeItem(at: folder)
        let later = makeSession()
        await later.start()
        XCTAssertEqual(found.last, "{\"position\":2000.0}", "before the core reads the folder")
    }

    func testADocumentThatIsThereIsNotReplacedByTheCopy() async throws {
        try write("{\"position\":10}", "ada")
        await places().keep()
        for other in ["{\"position\":5}", "not a document"] {
            try write(other, "ada")
            await places().restore()
            XCTAssertEqual(text("ada"), other)
        }
        await places().keep()
        XCTAssertEqual(copy.load()?.values.map { String(decoding: $0, as: UTF8.self) }, ["{\"position\":10}"],
                       "one that cannot be read does not replace a good one")
    }

    func testADocumentThatCannotBeReadKeepsItsCopyWhileAnotherIsKept() async throws {
        try write("{\"position\":10}", "ada")
        try write("{\"position\":20}", "bea")
        await places().keep()
        try write("not a document", "ada")
        try write("{\"position\":30}", "bea")
        await places().keep()
        let kept = copy.load()?.mapValues { String(decoding: $0, as: UTF8.self) }
        XCTAssertEqual(kept, ["jellyfin-viewing-v1-ada.json": "{\"position\":10}",
                              "jellyfin-viewing-v1-bea.json": "{\"position\":30}"])

        await places().forget()
        await places().keep()
        await places().restore()
        XCTAssertEqual(copy.load(), [:])
        XCTAssertNil(text("ada"))
        XCTAssertNil(text("bea"))
    }

    func testAfterASignOutNothingComesBack() async throws {
        let session = makeSession()
        await session.pair()
        let (request, player) = try await film(session)
        player.position = 2000
        session.rememberPlace(request)
        await session.signOut()
        XCTAssertNil(text("ada"))
        XCTAssertEqual(copy.load(), [:])
        XCTAssertEqual(asked.last?["action"] as? String, "logout")

        account = "bea"
        let later = makeSession()
        await later.pair()
        XCTAssertEqual(found.last, .some(nil))
        XCTAssertTrue(try FileManager.default.contentsOfDirectory(atPath: folder.path).isEmpty)
    }

    func testASignOutThatWasCutShortIsFinishedAtTheNextLaunch() async throws {
        try write("{\"position\":10}", "ada")
        await places().keep()
        // The app ended after the copy went and before the file did.
        copy.save(nil)
        await places().keep()
        XCTAssertNil(copy.load(), "a late place does not bring the copy back")
        await places().restore()
        XCTAssertNil(text("ada"))
        XCTAssertEqual(copy.load(), [:])
    }

    func testTheDocumentsStayBelowWhatTheSettingsHoldAndTheLastOneComesFirst() async throws {
        let long = "{\"marks\":\"" + String(repeating: "x", count: 200_000) + "\"}"
        try write(long, "old")
        try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSince1970: 1)], ofItemAtPath: document("old").path)
        try write(long, "new")
        await places().keep()
        XCTAssertEqual(copy.load()?.keys.sorted(), ["jellyfin-viewing-v1-new.json"])
        let saves = copy.saves
        await places().keep()
        XCTAssertEqual(copy.saves, saves, "nothing has changed")
    }

    func testTheSettingsHoldTheCopyAndTheMark() throws {
        let name = "places-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let copy = TVDefaultsPlaceCopy(defaults: defaults)
        XCTAssertEqual(copy.load(), [:])
        copy.save(["a": Data([1])])
        XCTAssertEqual(copy.load(), ["a": Data([1])])
        copy.save(nil)
        XCTAssertNil(copy.load())
        copy.save([:])
        XCTAssertEqual(copy.load(), [:])
    }

    /// #1799: the list can be old, on a phone and on the screen.
    func testAFilmThatGoesOnAsksForTheLastPlaceOnceAndOpensThere() async throws {
        let session = makeSession()
        await session.pair()
        start = 2400
        await session.playChosen("film", from: 1200, resumes: true, edition: "cut", wanted: { true }) { XCTFail($0) }
        let request = try XCTUnwrap(session.presentation)
        _ = await session.stream(request)
        let listed = try XCTUnwrap(actions("tvplay")[0]["phoneResume"] as? [String: Any])
        XCTAssertEqual(listed["position"] as? Double, 1200)
        XCTAssertEqual(listed["edition"] as? String, "cut")
        XCTAssertEqual(session.place, 2400)

        // The same film again, after its address was lost: where it was, and nobody is asked.
        start = nil
        session.lostStream(request)
        _ = await session.stream(request)
        XCTAssertNil(actions("tvplay")[1]["phoneResume"])
        XCTAssertEqual(actions("tvplay")[1]["start"] as? Double, 2400)
    }

    /// It was begun again elsewhere: the last place is nearer than the one in the list.
    func testAFilmGoesOnAtALaterPlaceThatIsNearer() async throws {
        let session = makeSession()
        await session.pair()
        start = 1200
        let (request, player) = try await film(session, from: 2400)
        XCTAssertEqual((actions("tvplay")[0]["phoneResume"] as? [String: Any])?["position"] as? Double, 2400)
        XCTAssertEqual(session.place, 1200)
        XCTAssertEqual(player.position, 1200)
        session.rememberPlace(request)
        XCTAssertTrue(session.stop())
        await session.placeIsKept()
        XCTAssertEqual(actions("observe").last?["position"] as? Double, 1200, "and that one is kept")
    }

    func testAFilmFromItsBeginningAsksForNoPlace() async throws {
        let session = makeSession()
        await session.pair()
        _ = try await film(session, resumes: false)
        XCTAssertNil(actions("tvplay")[0]["phoneResume"])
        XCTAssertEqual(session.place, 0)
    }

    func testTheCoreHearsOfEveryPauseAndEveryFewSecondsAndTheCopyIsRare() async throws {
        let session = makeSession()
        await session.pair()
        let (request, player) = try await film(session)
        func look(_ playing: Bool) {
            player.position += 0.25
            session.rememberPlace(request)
            session.keepPlaceInTurn(request, playing: playing)
        }
        look(true)
        await session.placeIsKept()
        let first = copy.saves
        for _ in 0..<160 {
            now += .milliseconds(250)
            look(true)
        }
        await session.placeIsKept()
        XCTAssertEqual(actions("observe").count, 9, "at once and then every 5 s of 40")
        XCTAssertEqual(copy.saves, first, "less than a minute")
        look(false)
        look(false)
        await session.placeIsKept()
        XCTAssertEqual(actions("observe").count, 10)
        XCTAssertEqual(actions("observe").last?["playing"] as? Bool, false)
        XCTAssertEqual(copy.saves, first + 1)
    }

    func testBeforeSleepTheLastPlaceIsInTheCopyToo() async throws {
        let session = makeSession()
        await session.pair()
        let (request, player) = try await film(session)
        player.position = 3000
        session.rememberPlace(request)
        session.setAsleep(true)
        await session.settled()
        let kept = try XCTUnwrap(copy.load()?["jellyfin-viewing-v1-ada.json"])
        XCTAssertEqual(String(decoding: kept, as: UTF8.self), "{\"position\":3000.0}")
    }
}
