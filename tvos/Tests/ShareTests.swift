import XCTest
@testable import TVSession

private final class OneGrant: TVStore {
    var grant: TVGrant?
    let source = TVGrantSource.quickConnect
    func load() throws -> TVGrant? { grant }
    func save(_ grant: TVGrant?) throws { self.grant = grant }
}

private final class Copy: TVPlaceCopy, @unchecked Sendable {
    private let lock = NSLock()
    private var documents: [String: Data]? = [:]
    func load() -> [String: Data]? { lock.withLock { documents } }
    func save(_ documents: [String: Data]?) { lock.withLock { self.documents = documents } }
}

/// Whether Jellyfin hears of the places in films (#2046). The core keeps the answer and the rules.
@MainActor
final class ShareTests: XCTestCase {
    private var asked: [[String: Any]] = []
    /// The answers of the core, by user.
    private var agreed: [String: Bool] = [:]
    private var user = "First"
    private var isWritable = true
    private var fails = false
    private let copy = Copy()
    private var folder = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent(UUID().uuidString)

    override func tearDown() async throws { try? FileManager.default.removeItem(at: folder) }

    private func document() -> URL { folder.appendingPathComponent("jellyfin-viewing-v1-first.json") }

    private func makeSession(places: Bool = true) -> TVSession {
        let device = places ? TVDevice(places: TVPlaces(directory: folder, copy: copy)) : TVDevice()
        return TVSession(store: OneGrant(), address: "https://example.org", device: device, waitForPoll: {}) { [self] request in
            asked.append(request)
            switch request["action"] as? String {
            case "connect", "restore": return TVReply(user: user)
            case "credential": return TVReply(server: "https://example.org", credential: "opaque")
            case "visibility": return TVReply(libraries: [], sync: agreed[user] ?? false, writable: isWritable)
            case "consent":
                if fails { return TVReply(error: "The viewing history could not be saved.", sync: false, revokePending: request["enabled"] as? Bool == false) }
                agreed[user] = request["enabled"] as? Bool
                try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
                try? Data("{\"sync\":\(agreed[user]!)}".utf8).write(to: document())
                return TVReply(sync: agreed[user])
            default: return TVReply()
            }
        }
    }

    private func actions(_ name: String) -> [[String: Any]] { asked.filter { $0["action"] as? String == name } }

    func testItIsOffUntilAUserWantsItAndEachUserHasAnAnswerOfTheirOwn() async {
        let session = makeSession()
        XCTAssertNil(session.sharesPlaces, "nobody is there yet")
        await session.pair()
        XCTAssertEqual(session.sharesPlaces, false)
        XCTAssertTrue(actions("consent").isEmpty)
        await session.setSharesPlaces(true)
        XCTAssertEqual(session.sharesPlaces, true)
        XCTAssertEqual(actions("consent").map { $0["enabled"] as? Bool }, [true])
        await session.setSharesPlaces(true)
        XCTAssertEqual(actions("consent").count, 1)

        user = "Second"
        await session.signOut()
        XCTAssertNil(session.sharesPlaces)
        await session.pair()
        XCTAssertEqual(session.sharesPlaces, false)
        user = "First"
        await session.refresh()
        XCTAssertEqual(session.sharesPlaces, true, "the core knows it")
    }

    func testTheAnswerIsInTheCopyThatOutlivesTheCaches() async throws {
        let session = makeSession()
        await session.pair()
        for on in [true, false] {
            await session.setSharesPlaces(on)
            let name = document().lastPathComponent
            XCTAssertEqual(copy.load()?[name].map { String(decoding: $0, as: UTF8.self) }, "{\"sync\":\(on)}")
        }
    }

    func testAnAnswerThatCannotBeKeptIsTold() async {
        let session = makeSession()
        await session.pair()
        fails = true
        await session.setSharesPlaces(true)
        XCTAssertEqual(session.sharesPlaces, false)
        XCTAssertNotNil(session.warning)
        fails = false
        await session.setSharesPlaces(true)
        XCTAssertNil(session.warning)
        fails = true
        await session.setSharesPlaces(false)
        XCTAssertEqual(session.sharesPlaces, false, "the core tells no server any more")
        XCTAssertNotNil(session.warning)
    }

    func testThereIsNoChoiceWithoutAPlaceToKeepTheAnswer() async {
        let without = makeSession(places: false)
        await without.pair()
        XCTAssertNil(without.sharesPlaces)
        isWritable = false
        let session = makeSession()
        await session.pair()
        XCTAssertNil(session.sharesPlaces)
        await session.setSharesPlaces(true)
        XCTAssertTrue(actions("consent").isEmpty)
    }

    func testWhatDidNotGetThroughIsToldWhenTheAppIsBack() async {
        let session = makeSession()
        await session.pair()
        func wake() async {
            session.setAsleep(true)
            session.setAsleep(false)
            for _ in 0..<50 { await Task.yield() }
        }
        await wake()
        XCTAssertTrue(actions("shareplaces").isEmpty)
        await session.setSharesPlaces(true)
        await wake()
        XCTAssertEqual(actions("shareplaces").count, 1)
    }
}
