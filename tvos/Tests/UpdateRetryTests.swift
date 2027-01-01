import XCTest
@testable import TVSession

private final class UpdateStore: TVStore {
    let source = TVGrantSource.quickConnect
    var grant: TVGrant? = TVGrant(server: "https://example.org", credential: "fixture")
    func load() throws -> TVGrant? { grant }
    func save(_ grant: TVGrant?) throws { self.grant = grant }
}

@MainActor
final class UpdateRetryTests: XCTestCase {
    private var signIns = 0
    private var lookups = 0
    private var loginFails = false
    private var first: () async -> TVReply = { TVReply(error: "Temporary") }
    private var valid = true
    private var session: TVSession!

    private func launch() async {
        session = TVSession(store: UpdateStore()) { [unowned self] request in
            switch request["action"] as? String {
            case "restore":
                signIns += 1
                if loginFails && signIns == 1 { return TVReply(error: "Temporary") }
                return TVReply(user: "Viewer")
            case "visibility": return TVReply(libraries: [])
            case "tvrestore":
                lookups += 1
                if lookups == 1 { return await first() }
                return TVReply(items: [TVRow(id: "old", title: "Second", kind: "Movie")])
            default: return TVReply()
            }
        }
        session.retryPause = .milliseconds(5)
        await session.start()
    }

    private func restore() async {
        let end = ContinuousClock.now + .seconds(2)
        await session.restoreUpdate(item: "old", position: 77, wanted: { self.valid && ContinuousClock.now < end }) { _, _, _ in true }
    }

    func testRetryAfterNetworkError() async {
        await launch()
        await restore()
        XCTAssertEqual(lookups, 2)
        XCTAssertEqual(session.presentation?.start, 77)
    }

    func testLoginSucceedsOnSecondAttempt() async {
        loginFails = true
        await launch()
        await restore()
        XCTAssertEqual(signIns, 2)
        XCTAssertEqual(session.presentation?.start, 77)
    }

    func testPolicyChangeRequiresFreshLookup() async {
        await launch()
        first = { [unowned self] in
            await session.retry()
            return TVReply(items: [TVRow(id: "old", title: "First", kind: "Movie")])
        }
        await restore()
        XCTAssertEqual(lookups, 2)
        XCTAssertEqual(session.presentation?.item.title, "Second")
    }

    func testViewerChoiceDuringWaitWins() async {
        await launch()
        session.retryPause = .milliseconds(100)
        var done = false
        let task = Task { await restore(); done = true }
        for _ in 0..<200 where lookups == 0 { await Task.yield() }
        try? await Task.sleep(for: .milliseconds(10))
        XCTAssertFalse(done)
        session.present(TVRow(id: "new", title: "New", kind: "Movie").item)
        await task.value
        XCTAssertEqual(session.presentation?.item.id, "new")
        XCTAssertEqual(lookups, 1)
    }

    func testExpiryWhileWaitingStopsRetrieval() async {
        await launch()
        session.retryPause = .milliseconds(100)
        var done = false
        let task = Task { await restore(); done = true }
        for _ in 0..<200 where lookups == 0 { await Task.yield() }
        try? await Task.sleep(for: .milliseconds(10))
        XCTAssertFalse(done)
        valid = false
        await task.value
        XCTAssertNil(session.presentation)
        XCTAssertEqual(lookups, 1)
    }

    func testOpeningDetailsDuringRetryWins() async {
        await launch()
        session.retryPause = .milliseconds(100)
        let task = Task { await restore() }
        for _ in 0..<200 where lookups == 0 { await Task.yield() }
        try? await Task.sleep(for: .milliseconds(10))
        session.cancelUpdateRestore()
        await task.value
        XCTAssertEqual(lookups, 1)
        XCTAssertNil(session.presentation)
    }

    func testOpeningDetailsDuringLookupWins() async {
        await launch()
        first = { [unowned self] in
            session.cancelUpdateRestore()
            return TVReply(items: [TVRow(id: "old", title: "First", kind: "Movie")])
        }
        await restore()
        XCTAssertEqual(lookups, 1)
        XCTAssertNil(session.presentation)
    }

    func testFocusAloneAllowsRestore() async {
        await launch()
        first = { [unowned self] in
            session.didFocusEntry("other")
            return TVReply(items: [TVRow(id: "old", title: "First", kind: "Movie")])
        }
        await restore()
        XCTAssertEqual(session.presentation?.start, 77)
    }

    func testRefusedTitleIsNeverRetried() async {
        await launch()
        first = { TVReply(error: "Not listed", policyRefusal: true) }
        await restore()
        XCTAssertEqual(lookups, 1)
        XCTAssertNil(session.presentation)
    }
}
