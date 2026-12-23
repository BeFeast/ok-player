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

private final class NoStore: TVStore {
    let source = TVGrantSource.quickConnect
    func load() throws -> TVGrant? { nil }
    func save(_ grant: TVGrant?) throws {}
}

private final class MemoryVault: TVRemoteStore {
    var data: Data?
    var saves = 0
    func load() -> Data? { data }
    func save(_ data: Data) { self.data = data; saves += 1 }
}

/// What a phone does to the TV, without the server and without AVFoundation.
@MainActor
final class RemoteTests: XCTestCase {
    private var actions: [String] = []
    private var rows: [String: TVRow] = [
        "film": TVRow(id: "film", title: "Last Local", kind: "Movie", year: 2025),
        "episode": TVRow(id: "episode", title: "Arrival", kind: "Episode", series: "Space", season: 1, episode: 3),
    ]

    private func makeSession() async -> TVSession {
        let session = TVSession(store: NoStore(), address: "https://example.org", waitForPoll: {}) { [self] request in
            let action = request["action"] as? String ?? ""
            actions.append(action)
            switch action {
            case "connect": return TVReply(user: "Ada")
            case "visibility": return TVReply(libraries: [])
            case "credential": return TVReply(server: "https://example.org", credential: "opaque")
            case "row":
                guard let row = rows[request["id"] as? String ?? ""] else { return TVReply(error: "Unknown") }
                return TVReply(items: [row])
            case "tvplay": return TVReply(stream: "http://127.0.0.1:4810/test/master.m3u8")
            default: return TVReply()
            }
        }
        await session.pair()
        return session
    }

    private func choose(_ session: TVSession, _ id: String, from start: Double = 0,
                        wanted: () -> Bool = { true }) async -> String? {
        var failure: String?
        await session.playChosen(id, from: start, wanted: wanted) { failure = $0 }
        return failure
    }

    func testAPhonesChoiceOpensTheRowItWasGivenAtItsResumePoint() async throws {
        let session = await makeSession()
        let refused = await choose(session, "film", from: 1500)
        XCTAssertNil(refused)
        let shown = try XCTUnwrap(session.presentation)
        XCTAssertEqual(shown.item.title, "Last Local")
        XCTAssertEqual(shown.start, 1500)
        XCTAssertEqual(session.remoteState().status, .opening)
        XCTAssertEqual(session.remoteState().item, "film")
        let url = await session.stream(shown)
        XCTAssertNotNil(url)
        XCTAssertEqual(actions.last, "tvplay")

        let transport = FakeTransport()
        transport.position = 1500
        session.attach(transport, for: shown)
        XCTAssertEqual(session.remoteState().status, .opening, "no picture yet")
        session.report(shown, phase: .playing, seconds: 1, hasVideo: true)
        XCTAssertEqual(session.remoteState(), RemoteHostState(status: .playing, title: "Last Local", item: "film",
                                                              position: 1500, duration: 5400, canSeek: true))
        session.report(shown, phase: .loading, seconds: 2, hasVideo: true)
        XCTAssertEqual(session.remoteState().status, .playing, "loading more is not opening")
    }

    func testAnotherChoiceReplacesWhatPlaysAndTheOldScreenCannotCloseIt() async throws {
        let session = await makeSession()
        _ = await choose(session, "film")
        let first = try XCTUnwrap(session.presentation)
        _ = await session.stream(first)
        let opens = session.opens
        let refused = await choose(session, "episode")
        XCTAssertNil(refused)
        let second = try XCTUnwrap(session.presentation)
        XCTAssertGreaterThan(session.opens, opens, "a new source for the phone")
        let url = await session.stream(second)
        XCTAssertNotNil(url, "the first stream was given back")
        XCTAssertEqual(Array(actions.suffix(3)), ["row", "tvstop", "tvplay"])
        session.attach(FakeTransport(), for: first)
        XCTAssertNil(session.transport, "a late player of the old video controls nothing")
        session.closeVideo(first)
        XCTAssertEqual(session.presentation?.id, second.id)
        XCTAssertEqual(session.remoteState().title, "Arrival")
    }

    func testCommandsMoveThePlayerAndWhatATVLacksDoesNothing() async throws {
        let session = await makeSession()
        XCTAssertFalse(session.run(.pause))
        _ = await choose(session, "film")
        let shown = try XCTUnwrap(session.presentation)
        let transport = FakeTransport()
        session.attach(transport, for: shown)
        session.report(shown, phase: .playing, seconds: 1, hasVideo: true)
        XCTAssertTrue(session.run(.pause))
        XCTAssertEqual(session.remoteState().status, .paused)
        XCTAssertTrue(session.run(.toggle))
        XCTAssertFalse(transport.paused)
        XCTAssertTrue(session.run(.seek(600)))
        XCTAssertTrue(session.run(.skip(-1000)))
        XCTAssertEqual(transport.position, 0)
        XCTAssertTrue(session.run(.seek(99_999)))
        XCTAssertEqual(transport.position, 5400)
        for command in [PhoneCommand.volume(20), .mute(true), .fullscreen(false), .next, .previous, .seek(.nan)] {
            XCTAssertFalse(session.run(command))
        }
        XCTAssertEqual(session.remoteState().volume, 100)
        XCTAssertTrue(session.run(.stop))
        XCTAssertNil(session.presentation)
        XCTAssertEqual(session.remoteState(), RemoteHostState())
    }

    func testARefusedOrReplacedChoiceLeavesTheScreenAlone() async throws {
        let session = await makeSession()
        _ = await choose(session, "film")
        let shown = try XCTUnwrap(session.presentation)
        let unknown = await choose(session, "gone")
        XCTAssertEqual(unknown, "This list is out of date. Open it again.")
        let late = await choose(session, "episode", wanted: { false })
        XCTAssertEqual(late, TVSession.replaced)
        XCTAssertEqual(session.presentation?.id, shown.id)
        await session.signOut()
        let signedOut = await choose(session, "film")
        XCTAssertEqual(signedOut, "Sign in to Jellyfin on the Apple TV.")
        XCTAssertNil(session.presentation)
    }

    func testAFailureIsOneSentenceWithoutTheServersText() async throws {
        let session = await makeSession()
        _ = await choose(session, "film")
        let shown = try XCTUnwrap(session.presentation)
        session.reportFailure(shown, at: .timeout, error: NSError(domain: "https://example.org/secret", code: 1))
        XCTAssertEqual(session.remoteState().status, .error)
        XCTAssertEqual(session.remoteState().message, "The video took too long to load.")
        XCTAssertFalse(session.run(.play))
    }

    func testPhonesAndTheSwitchSurviveEmptiedCaches() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let store = MemoryVault()
        var vault = TVRemoteVault(directory: root, store: store)
        vault.keep()
        XCTAssertEqual(store.saves, 0, "nothing to keep yet")
        let phones = root.appendingPathComponent("remote/phones.json")
        try FileManager.default.createDirectory(at: phones.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("list".utf8).write(to: phones)
        try Data("switch".utf8).write(to: root.appendingPathComponent("settings.json"))
        vault.keep()
        vault.keep()
        XCTAssertEqual(store.saves, 1)
        try FileManager.default.removeItem(at: root)
        vault = TVRemoteVault(directory: root, store: store)
        XCTAssertEqual(try Data(contentsOf: phones), Data("list".utf8))
        XCTAssertEqual(try Data(contentsOf: root.appendingPathComponent("settings.json")), Data("switch".utf8))
        // A list that is there is newer than the copy.
        try Data("newer".utf8).write(to: phones)
        _ = TVRemoteVault(directory: root, store: store)
        XCTAssertEqual(try Data(contentsOf: phones), Data("newer".utf8))
    }
}
