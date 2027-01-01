import XCTest
@testable import RemoteKit

@MainActor
final class LinkTests: XCTestCase {
    private let desk = RememberedPlayer(id: "p1", name: "Desk", addresses: [PlayerAddress(host: "192.0.2.10")])

    private func link(_ transport: Transport, token: String? = "secret", pace: Double = 0.01) -> PlayerLink {
        PlayerLink(memory: PlayerMemory(defaults: freshDefaults()), secrets: PlayerSecrets(MemoryItems(tokens: token.map { ["p1": $0] } ?? [:])),
                   transport: transport, sleep: { _ in try await Task.sleep(for: .seconds(pace)) })
    }

    private nonisolated static func healthy(_ request: HTTPRequest) -> HTTPReply {
        request.target == "/v1/info" ? json(infoJSON(paired: isSigned(request))) : json(stateJSON())
    }

    func testConnectsAndReadsInfoAndStateAgainAfterTheForeground() async {
        let transport = ScriptedTransport { request, _ in Self.healthy(request) }
        let link = link(transport, pace: 60)
        link.choose(desk)
        let connected = await eventually { link.phase == .connected }
        XCTAssertTrue(connected)
        XCTAssertEqual(link.state?.status, .playing)
        link.suspend()
        XCTAssertEqual(link.phase, .connecting)
        XCTAssertNotNil(link.state, "the last state stays on screen")
        let before = transport.requests.count
        link.resume()
        let again = await eventually { link.connections == 2 }
        XCTAssertTrue(again)
        XCTAssertEqual(transport.requests.dropFirst(before).prefix(3).map(\.request.target), ["/v1/info", "/v1/info", "/v1/state"])
        link.suspend()
    }

    func testComesBackByItselfAfterALoss() async {
        let transport = ScriptedTransport { request, _ in Self.healthy(request) }
        let link = link(transport)
        link.choose(desk)
        _ = await eventually { link.phase == .connected }
        transport.change { _, _ in throw ConnectionFailure.refused }
        let lost = await eventually { link.phase == .lost(.notListening("Desk")) }
        XCTAssertTrue(lost)
        XCTAssertEqual(link.position(at: Date().addingTimeInterval(60)), 10, "the position must not run on without the player")
        transport.change { request, _ in Self.healthy(request) }
        let back = await eventually { link.phase == .connected }
        XCTAssertTrue(back)
        XCTAssertGreaterThan(link.position(at: Date().addingTimeInterval(60)), 60)
        link.suspend()
    }

    func testALostPlayerIsDialledAtOnceWhenItIsSeen() async {
        let service = PlayerEndpoint.service(name: "Desk", type: "t", domain: "d")
        let transport = ScriptedTransport { request, endpoint in
            guard endpoint == service else { throw ConnectionFailure.timedOut }
            return Self.healthy(request)
        }
        let link = link(transport, pace: 60)
        link.choose(desk)
        _ = await eventually { link.phase == .lost(.unreachable("Desk")) }
        link.setDiscovered([DiscoveredPlayer(id: "p1", name: "Desk", endpoint: service)])
        let connected = await eventually { link.phase == .connected }
        XCTAssertTrue(connected)
        link.suspend()
    }

    func testAnUnknownTokenAsksToPairAgainAndStopsTrying() async {
        let transport = ScriptedTransport { request, _ in Self.healthy(request) }
        let link = link(transport, token: "old")
        link.choose(desk)
        let asked = await eventually { link.phase == .needsPairing }
        XCTAssertTrue(asked)
        let count = transport.requests.count
        try? await Task.sleep(for: .milliseconds(100))
        XCTAssertEqual(transport.requests.count, count)
    }

    func testA401WhileBrowsingAsksToPairAgain() async {
        let transport = ScriptedTransport { request, _ in
            request.target.hasPrefix("/v1/browse")
                ? json(#"{"error":{"code":"unpaired","message":"Pair this phone again."}}"#, status: 401) : Self.healthy(request)
        }
        let link = link(transport, pace: 60)
        link.choose(desk)
        _ = await eventually { link.phase == .connected }
        _ = try? await link.browse(node: nil)
        XCTAssertEqual(link.phase, .needsPairing)
        XCTAssertEqual(link.advice?.canPair, true, "the lists from before stay, so the line below them leads to the code")
    }

    func testALostReplyIsRetriedWithTheSameID() async throws {
        let commands = Counter()
        let transport = ScriptedTransport { request, _ in
            if request.target == "/v1/command", commands.next() == 1 { throw ConnectionFailure.closed }
            return json(stateJSON("paused"))
        }
        let client = PlayerClient(endpoint: .address(host: "192.0.2.10", port: 1), signer: try signer(), transport: transport)
        let state = try await client.command(PlayerCommand(.pause))
        XCTAssertEqual(state.status, .paused)
        let bodies = transport.requests.map(\.request.body)
        XCTAssertEqual(bodies.count, 2)
        XCTAssertEqual(bodies[0], bodies[1])
        XCTAssertTrue(transport.requests.allSatisfy { isSigned($0.request) })
        XCTAssertEqual(Set(transport.requests.compactMap { Signature($0.request)?.nonce }).count, 2, "each attempt needs its own nonce")
    }

    func testAPollThatOverlapsACommandIsIgnored() async {
        let states = Counter()
        let transport = ScriptedTransport { request, _ in
            switch request.target {
            case "/v1/command": return json(stateJSON("paused"))
            case "/v1/state":
                guard states.next() == 2 else { return json(stateJSON("playing")) }
                try await Task.sleep(for: .milliseconds(200))
                return json(stateJSON("playing", position: 77))
            default: return Self.healthy(request)
            }
        }
        // The second poll must not come, so only the overlapping one could overwrite the reply.
        let sleeps = Counter()
        let link = PlayerLink(memory: PlayerMemory(defaults: freshDefaults()), secrets: PlayerSecrets(MemoryItems(tokens: ["p1": "secret"])), transport: transport,
                              sleep: { _ in try await Task.sleep(for: .seconds(sleeps.next() == 1 ? 0.01 : 60)) })
        link.choose(desk)
        _ = await eventually { states.value == 2 }
        link.send(.pause)
        let paused = await eventually { link.state?.status == .paused }
        XCTAssertTrue(paused)
        _ = await eventually { sleeps.value == 2 }
        XCTAssertEqual(link.state?.status, .paused)
        link.suspend()
    }

    func testAChosenPlaceStaysWhileAnEarlierCommandIsAnswered() async {
        let transport = ScriptedTransport { request, _ in
            guard request.target == "/v1/command" else { return Self.healthy(request) }
            if let body = request.body, String(decoding: body, as: UTF8.self).contains("seek") { return json(stateJSON(position: 80)) }
            try await Task.sleep(for: .milliseconds(150))
            return json(stateJSON(position: 20))
        }
        let link = link(transport)
        link.choose(desk)
        _ = await eventually { link.phase == .connected }
        link.send(.skip(10))
        link.send(.seek(80))
        var lowest = link.position(at: Date())
        for _ in 0..<60 {
            try? await Task.sleep(for: .milliseconds(5))
            if transport.requests.filter({ $0.request.target == "/v1/command" }).count == 2 { break }
            lowest = min(lowest, link.position(at: Date()))
        }
        XCTAssertGreaterThanOrEqual(lowest, 80, "the place must not jump back to the one before the seek")
        XCTAssertEqual(transport.requests.filter { $0.request.target == "/v1/command" }.count, 2)
        link.suspend()
    }

    func testVolumeSendsTheLastValueWithoutEveryStep() async {
        let transport = ScriptedTransport { request, _ in
            guard request.target == "/v1/command" else { return Self.healthy(request) }
            try await Task.sleep(for: .milliseconds(50))
            return json(stateJSON(volume: 30))
        }
        let link = link(transport, pace: 60)
        link.choose(desk)
        _ = await eventually { link.phase == .connected }
        for level in stride(from: 79, through: 30, by: -1) { link.setVolume(level) }
        XCTAssertEqual(link.volume, 30)
        _ = await eventually { transport.requests.contains { $0.request.target == "/v1/command" } }
        try? await Task.sleep(for: .milliseconds(200))
        let sent = transport.requests.filter { $0.request.target == "/v1/command" }.compactMap { $0.request.body }
        XCTAssertLessThanOrEqual(sent.count, 2)
        XCTAssertTrue(String(decoding: sent.last ?? Data(), as: UTF8.self).contains(#""value":30"#))
        link.suspend()
    }

    /// Whether volume and full screen are offered for a player with these capabilities.
    private func controls(_ capabilities: String?) async -> [Bool] {
        let link = link(ScriptedTransport { request, _ in
            request.target == "/v1/info" ? json(infoJSON(paired: isSigned(request), capabilities: capabilities)) : json(stateJSON())
        }, pace: 60)
        link.choose(desk)
        let connected = await eventually { link.phase == .connected }
        XCTAssertTrue(connected)
        link.suspend()
        return [link.controlsVolume, link.controlsFullscreen]
    }

    func testAPlayerWithoutVolumeOffersNoSliderAndNoMute() async {
        let offered = await controls(#"["play","transport","fullscreen"]"#)
        XCTAssertEqual(offered, [false, true])
    }

    func testAPlayerWithoutFullscreenOffersNoFullscreenButton() async {
        let offered = await controls(#"["play","transport","volume"]"#)
        XCTAssertEqual(offered, [true, false])
    }

    func testAPlayerThatReportsNoCapabilitiesKeepsAllControls() async {
        let offered = await controls(nil)
        XCTAssertEqual(offered, [true, true])
        let none = await controls("[]")
        XCTAssertEqual(none, [false, false], "an empty list is an answer")
    }

    func testARefusedActionBecomesANotice() async {
        let transport = ScriptedTransport { request, _ in
            request.target == "/v1/command" ? json(#"{"error":{"code":"idle","message":"Nothing is playing."}}"#, status: 409) : Self.healthy(request)
        }
        let link = link(transport, pace: 60)
        link.choose(desk)
        _ = await eventually { link.phase == .connected }
        link.send(.pause)
        let told = await eventually { link.notice == "Nothing is playing." }
        XCTAssertTrue(told)
        XCTAssertEqual(link.phase, .connected)
        link.suspend()
    }

    func testPositionMovesOnlyWhilePlayingAndStopsAtTheEnd() {
        let now = Date()
        func position(_ status: PlaybackStatus, _ start: Double, after: Double) -> Double {
            PlaybackClock(state: PlayerState(status: status, position: start, duration: 100), receivedAt: now).position(at: now + after)
        }
        XCTAssertEqual(position(.playing, 10, after: 2.5), 12.5, accuracy: 0.001)
        XCTAssertEqual(position(.paused, 10, after: 2.5), 10)
        XCTAssertEqual(position(.playing, 99, after: 5), 100)
        XCTAssertEqual(position(.playing, 10, after: -5), 10)
    }
}
