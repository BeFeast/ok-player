import XCTest
@testable import RemoteKit

@MainActor
final class SignerTests: XCTestCase {
    private let endpoint = PlayerEndpoint.address(host: "10.0.0.2", port: 1)
    private let desk = RememberedPlayer(id: "p1", name: "Desk", addresses: [PlayerAddress(host: "10.0.0.2", port: 1)])

    private func link(_ transport: Transport) -> PlayerLink {
        PlayerLink(memory: PlayerMemory(defaults: freshDefaults()), tokens: MemoryTokens(["p1": "secret"]), transport: transport,
                   sleep: { _ in try await Task.sleep(for: .milliseconds(10)) })
    }

    func testTheSignatureIsTheOneThePlayerExpects() throws {
        let request = HTTPRequest(method: "POST", target: "/v1/command?x=%20", body: Data(#"{"id":"a"}"#.utf8))
        let header = try signer(token: "test-token").header(for: request, session: "s1", at: 120, nonce: "nonce-nonce-0001")
        XCTAssertEqual(header, "OKPlayer phone.s1.120.nonce-nonce-0001.7dJCd3OwyIRy5MU9jgRbxWvktRrEkquJtyneuPFNrEw")
    }

    func testTheTimeIsThePlayersAndRunsOn() throws {
        let start = ContinuousClock.now
        let early = try signer(now: 100, clock: { start })
        let late = try signer(now: 100, clock: { start + .seconds(3601) })
        XCTAssertEqual(Signature(early.sign(HTTPRequest(target: "/")))?.at, 100)
        XCTAssertEqual(Signature(late.sign(HTTPRequest(target: "/")))?.at ?? 0, 3700, accuracy: 1)
    }

    func testAStaleSignatureIsMadeAgainWithANewSession() async throws {
        let transport = ScriptedTransport { request, _ in
            if request.target == "/v1/info" { return json(infoJSON(paired: false, session: "s2", now: 7)) }
            return Signature(request)?.session == "s2" ? json(stateJSON()) : json(staleJSON, status: 401)
        }
        let client = PlayerClient(endpoint: endpoint, signer: try signer(), transport: transport)
        _ = try await client.command(PlayerCommand(.pause))
        let requests = transport.requests.map(\.request)
        XCTAssertEqual(requests.map(\.target), ["/v1/command", "/v1/info", "/v1/command"])
        XCTAssertNil(requests[1].authorization)
        XCTAssertEqual(requests[0].body, requests[2].body)
        XCTAssertTrue(isSigned(requests[2]))
        XCTAssertEqual(Signature(requests[2])?.at, 7)
        XCTAssertNotEqual(Signature(requests[0])?.nonce, Signature(requests[2])?.nonce)
    }

    func testStaleIsTriedOnceMoreAndNeverAsksToPairAgain() async throws {
        let transport = ScriptedTransport { request, _ in
            request.authorization == nil ? json(infoJSON(paired: false)) : json(staleJSON, status: 401)
        }
        let client = PlayerClient(endpoint: endpoint, signer: try signer(), transport: transport)
        do {
            _ = try await client.state()
            XCTFail("expected a failure")
        } catch { XCTAssertEqual((error as? PlayerFault)?.code, "stale") }
        XCTAssertEqual(transport.requests.count, 3)

        let link = link(transport)
        link.choose(desk)
        let told = await eventually { link.phase == .lost(.other("This request is out of date. Try again.")) }
        XCTAssertTrue(told, "\(link.phase)")
        link.suspend()
    }

    func testAnotherPlayerIsNotSignedForAfterStale() async throws {
        let transport = ScriptedTransport { request, _ in
            request.target == "/v1/info" ? json(infoJSON(id: "stranger", paired: false)) : json(staleJSON, status: 401)
        }
        do {
            _ = try await PlayerClient(endpoint: endpoint, signer: try signer(), transport: transport).state()
            XCTFail("expected a failure")
        } catch { XCTAssertEqual(error as? RemoteProblem, .wrongPlayer) }
        XCTAssertEqual(transport.requests.count, 2)
    }

    func testAPlayerWithoutASessionNeedsAnUpdateAndGetsNothing() async throws {
        let transport = ScriptedTransport { request, _ in
            request.target == "/v1/info" ? json(infoJSON(paired: true, session: nil)) : json(stateJSON())
        }
        let link = link(transport)
        link.choose(desk)
        let told = await eventually { link.phase == .lost(.updateNeeded("Desk")) }
        XCTAssertTrue(told, "\(link.phase)")
        link.suspend()

        let pairing = Pairing(name: "Desk", expected: nil, candidates: [endpoint], memory: PlayerMemory(defaults: freshDefaults()),
                              tokens: MemoryTokens(["p1": "secret"]), transport: transport)
        await pairing.start(clientName: "Test phone")
        XCTAssertEqual(pairing.phase, .failed(title: RemoteProblem.updateNeeded("Desk").title, detail: RemoteProblem.updateNeeded("Desk").detail))

        // What Forget does.
        do {
            try await PlayerClient.paired(with: desk, at: [endpoint], token: "secret", phone: "phone", transport: transport).unpair()
            XCTFail("expected a failure")
        } catch { XCTAssertEqual(error as? RemoteProblem, .updateNeeded("Desk")) }
        XCTAssertTrue(transport.requests.allSatisfy { $0.request.target == "/v1/info" && $0.request.authorization == nil })
    }

    func testNoRequestCarriesTheToken() async throws {
        let transport = ScriptedTransport { request, _ in
            request.target == "/v1/info" ? json(infoJSON(paired: isSigned(request))) : json(stateJSON())
        }
        let link = link(transport)
        link.choose(desk)
        let connected = await eventually { link.phase == .connected }
        XCTAssertTrue(connected)
        link.suspend()
        let pairing = Pairing(name: "Desk", expected: nil, candidates: [endpoint], memory: PlayerMemory(defaults: freshDefaults()),
                              tokens: MemoryTokens(["p1": "secret"]), transport: transport)
        await pairing.start(clientName: "Test phone")
        guard case .done = pairing.phase else { return XCTFail("\(pairing.phase)") }
        try await PlayerClient.paired(with: desk, at: [endpoint], token: "secret", phone: "phone", transport: transport).unpair()
        for (request, _) in transport.requests {
            XCTAssertFalse(String(decoding: try request.encoded(), as: UTF8.self).contains("secret"))
            XCTAssertTrue(request.authorization == nil ? request.target == "/v1/info" : isSigned(request), request.target)
        }
    }

    func testASessionThatCouldBreakTheHeaderIsRefused() {
        for (id, now) in [("a.b", 1), (#"a\r\nX: y"#, 1), ("", 1), (String(repeating: "a", count: 65), 1), ("a", -1), ("a", Int.max)] {
            XCTAssertThrowsError(try JSONDecoder().decode(PlayerInfo.self, from: Data(infoJSON(paired: true, session: id, now: now).utf8)), id)
        }
    }

    func testAPausedPairingSaysHowLong() {
        XCTAssertEqual([1, 45, 60, 61, 3600].map(Pairing.wait),
                       ["Try again in 1 second.", "Try again in 45 seconds.", "Try again in 1 minute.", "Try again in 2 minutes.", "Try again in 60 minutes."])
        XCTAssertEqual([nil, 0, -5].map(Pairing.wait), Array(repeating: "Try again later.", count: 3))
    }
}
