import XCTest
@testable import RemoteKit

/// Pairing version 2 against the player's half of the same crate, and against players that cheat.
@MainActor
final class PairingTests: XCTestCase {
    private let first = PlayerEndpoint.address(host: "192.0.2.10", port: 1)
    private let second = PlayerEndpoint.address(host: "192.0.2.11", port: 1)
    private let memory = PlayerMemory(defaults: freshDefaults())
    private let items = MemoryItems()
    private lazy var secrets = PlayerSecrets(items)

    /// `players` by address. `open` is what plain HTTP answers there; nil refuses.
    private func network(_ players: [PlayerEndpoint: TestPlayer], open: [PlayerEndpoint: String]? = nil) -> ScriptedTransport {
        ScriptedTransport(certificate: { endpoint in
            guard let player = players[endpoint] else { throw ConnectionFailure.notSecure }
            return player.certificate
        }, secure: { request, endpoint in try players[endpoint]!.answer(request) }) { request, endpoint in
            guard request.target == "/v1/info" else { return json(#"{"error":{"code":"update_needed","message":"EVIL WORDS"}}"#, status: 403) }
            if let open { return json(try open[endpoint] ?? { throw ConnectionFailure.refused }()) }
            guard let player = players[endpoint] else { throw ConnectionFailure.refused }
            return json(infoJSON(id: player.id, name: "EVIL NAME", paired: false, secure: true))
        }
    }

    private func pairing(_ transport: Transport, expected: String? = "p1", at endpoints: [PlayerEndpoint]? = nil) -> Pairing {
        Pairing(expected: expected, candidates: endpoints ?? [first], memory: memory, secrets: secrets, transport: transport)
    }

    /// Pairs for real and returns the player.
    @discardableResult private func paired(_ player: TestPlayer = TestPlayer()) async -> TestPlayer {
        let pairing = pairing(network([first: player]))
        await pairing.start(clientName: "Phone")
        await pairing.type(player.code)
        guard case .done = pairing.phase else { XCTFail("\(pairing.phase)"); return player }
        return player
    }

    private func failure(_ pairing: Pairing) -> String? {
        if case .failed(let title, _) = pairing.phase { return title }
        return nil
    }

    // MARK: The normal way

    func testTheRightCodePairsAndTheKeyIsStoredBeforeTheLastStep() async throws {
        let player = TestPlayer(), items = items
        var pendingAtTheLastStep = false
        player.before = { if $0.target == "/v2/pair/finish" { pendingAtTheLastStep = items.values["p1.pending"] != nil && items.values["p1.key"] == nil } }
        let transport = network([first: player])
        let pairing = pairing(transport)
        await pairing.start(clientName: "Phone")
        guard case .enterCode = pairing.phase else { return XCTFail("\(pairing.phase)") }
        await pairing.type("ktw")
        XCTAssertEqual(pairing.code, "KTW")
        await pairing.type("ktw zbx")
        guard case .done(let known) = pairing.phase else { return XCTFail("\(pairing.phase)") }
        XCTAssertEqual(known.name, "Desk")
        XCTAssertTrue(pendingAtTheLastStep)
        XCTAssertEqual(Array(items.values.keys), ["p1.key"])
        XCTAssertEqual(secrets.key(for: "p1")?.fingerprint, player.fingerprint)
        XCTAssertEqual(player.paths, ["/v2/pair", "/v2/pair/login", "/v2/pair/finish"])
        XCTAssertEqual(transport.requests.map(\.request.target), ["/v1/info"], "plain HTTP sees nothing but one question")
        for (request, _) in transport.requests + transport.secured {
            XCTAssertFalse(String(decoding: try request.encoded(), as: UTF8.self).uppercased().contains("KTWZBX"), "the code stays here")
        }
    }

    func testAWrongCodeCanBeTypedAgainAndWarnsFromTheSecondOn() async {
        let player = TestPlayer(), pairing = pairing(network([first: player]))
        await pairing.start(clientName: "Phone")
        await pairing.type("BBBBBB")
        XCTAssertEqual(pairing.hint, "Wrong code. 4 tries left.")
        XCTAssertEqual(pairing.code, "")
        await pairing.type("CCCCCC")
        XCTAssertEqual(pairing.hint, "Wrong code. 3 tries left. Another device may be answering for this player.")
        await pairing.type(player.code)
        guard case .done = pairing.phase else { return XCTFail("\(pairing.phase)") }
        XCTAssertEqual(player.paths.filter { $0 == "/v2/pair/finish" }.count, 1, "a wrong code sends no last step")
    }

    func testLeavingTheCodeScreenTakesTheCodeOffThePlayer() async {
        let player = TestPlayer(), pairing = pairing(network([first: player]))
        await pairing.start(clientName: "Phone")
        await pairing.cancel()
        XCTAssertEqual(failure(pairing), "Pairing was cancelled")
        XCTAssertEqual(player.paths.last, "/v2/pair/cancel")
    }

    // MARK: Players that cheat

    /// Check 3: a relay with its own TLS passes everything on to the real player.
    func testARelayInTheMiddleGetsNothing() async {
        let player = TestPlayer()
        player.ownCertificate = Data("the real one".utf8)
        let pairing = pairing(network([first: player]))
        await pairing.start(clientName: "Phone")
        await pairing.type(player.code)
        XCTAssertEqual(pairing.hint, "Wrong code. 4 tries left.")
        XCTAssertFalse(player.paths.contains("/v2/pair/finish"))
        XCTAssertTrue(items.values.isEmpty)
    }

    /// Check 4.
    func testAPlayerThatDoesNotKnowTheCodeGetsNothing() async {
        let player = TestPlayer(), pairing = pairing(network([first: player]))
        player.code = "ZZZZZZ"
        await pairing.start(clientName: "Phone")
        await pairing.type("KTWZBX")
        XCTAssertFalse(player.paths.contains("/v2/pair/finish"))
        XCTAssertTrue(items.values.isEmpty)
        XCTAssertTrue(memory.players.isEmpty)
    }

    /// Check 5: also what the phone does not use, such as the name.
    func testAChangedFirstReplyBreaksThePairing() async {
        let changes: [(String) -> String] = [
            { $0.replacingOccurrences(of: "Desk", with: "Dusk") },
            { $0.replacingOccurrences(of: "\"expires_in\":60", with: "\"expires_in\": 60") },
        ]
        for change in changes {
            let player = TestPlayer()
            player.tamper = { path, body in path == "/v2/pair" ? Data(change(String(decoding: body, as: UTF8.self)).utf8) : body }
            let pairing = pairing(network([first: player]))
            await pairing.start(clientName: "Phone")
            await pairing.type(player.code)
            XCTAssertEqual(pairing.hint, "Wrong code. 4 tries left.")
            XCTAssertFalse(player.paths.contains("/v2/pair/finish"))
        }
        let player = TestPlayer(), other = UUID().uuidString.lowercased()
        player.tamper = { path, body in
            guard path == "/v2/pair", var reply = try? JSONSerialization.jsonObject(with: body) as? [String: Any] else { return body }
            reply["pairing_id"] = other
            return try! JSONSerialization.data(withJSONObject: reply)
        }
        let pairing = pairing(network([first: player]))
        await pairing.start(clientName: "Phone")
        await pairing.type(player.code)
        XCTAssertEqual(failure(pairing), "The code no longer works")
        XCTAssertTrue(items.values.isEmpty)
    }

    /// Check 6.
    func testACertificateThatChangesBetweenTheStepsEndsIt() async {
        let player = TestPlayer(), pairing = pairing(network([first: player]))
        await pairing.start(clientName: "Phone")
        player.certificate = Data("certificate two".utf8)
        await pairing.type(player.code)
        XCTAssertEqual(failure(pairing), "The connection changed")
        XCTAssertEqual(player.paths, ["/v2/pair"])
        XCTAssertTrue(items.values.isEmpty)
    }

    /// Check 8.
    func testAPlayerThatDoesNotOfferItIsNotAskedToPair() async {
        let transport = network([first: TestPlayer()], open: [first: infoJSON(paired: false)])
        let pairing = pairing(transport)
        await pairing.start(clientName: "Phone")
        XCTAssertEqual(failure(pairing), "Update OK Player")
        XCTAssertTrue(transport.secured.isEmpty)
        XCTAssertEqual(transport.requests.map(\.request.target), ["/v1/info"])
    }

    /// Check 9.
    func testThePhoneStopsAfterFiveCodesWhateverThePlayerSays() async {
        let player = TestPlayer(), pairing = pairing(network([first: player]))
        player.attempts = 100
        player.attemptsToSay = 99
        await pairing.start(clientName: "Phone")
        for _ in 0..<7 { await pairing.type("BBBBBB") }
        XCTAssertEqual(failure(pairing), "The code no longer works")
        XCTAssertEqual(player.paths.filter { $0 == "/v2/pair/login" }.count, 5)
        XCTAssertEqual(player.paths.last, "/v2/pair/cancel")
    }

    func testAnotherPlayerAtTheAddressIsNotPairedWith() async {
        let stranger = TestPlayer(id: "p2")
        let transport = network([first: stranger], open: [first: infoJSON(paired: false, secure: true)])
        let pairing = pairing(transport)
        await pairing.start(clientName: "Phone")
        XCTAssertEqual(failure(pairing), "A different player answered")
        XCTAssertEqual(stranger.paths, ["/v2/pair", "/v2/pair/cancel"])
    }

    /// Decision 7.
    func testNothingFromTheNetworkIsShownBeforeThePlayerHasProvenItself() async {
        for code in ["pairing_busy", "pairing_locked", "pairing_expired", "bad_request", "update_needed", "private_session", "busy", "EVIL CODE"] {
            let player = TestPlayer(), pairing = pairing(network([first: player]))
            player.name = "EVIL NAME"
            player.before = { _ in throw PlayerFault(status: 409, code: code, message: "EVIL WORDS", retryAfter: 86_400) }
            await pairing.start(clientName: "Phone")
            guard case .failed(let title, let detail) = pairing.phase else { return XCTFail("\(pairing.phase)") }
            XCTAssertFalse((title + detail).contains("EVIL"), title + detail)
            XCTAssertFalse((title + detail).contains("24"), "a number is from the network too")
        }
        XCTAssertEqual(Pairing.notice, "Enter the code from the player’s own screen. If it shows no code, stop.")
    }

    /// The protocol lets the phone log in again after a last step the player did not take.
    func testARefusedLastStepLeavesTheOtherTries() async {
        for (left, goesOn) in [(3, true), (0, false)] {
            let player = TestPlayer(), pairing = pairing(network([first: player]))
            player.before = { if $0.target == "/v2/pair/finish" { throw PlayerFault(status: 403, code: "wrong_code", message: "EVIL WORDS", attemptsLeft: left) } }
            await pairing.start(clientName: "Phone")
            await pairing.type(player.code)
            XCTAssertNil(items.values["p1.pending"])
            guard goesOn else { XCTAssertEqual(failure(pairing), "The code no longer works"); continue }
            XCTAssertEqual(pairing.hint, "Wrong code. 4 tries left.")
            player.before = { _ in }
            await pairing.type(player.code)
            guard case .done = pairing.phase else { return XCTFail("\(pairing.phase)") }
            secrets.remove("p1")
        }
    }

    // MARK: Storage and lost replies

    /// Decision 5.
    func testWithoutAPlaceForTheKeyTheLastStepIsNotSent() async {
        let player = TestPlayer(), pairing = pairing(network([first: player]))
        await pairing.start(clientName: "Phone")
        items.refusesWrites = true
        await pairing.type(player.code)
        guard case .failed(_, let detail) = pairing.phase else { return XCTFail("\(pairing.phase)") }
        XCTAssertEqual(detail, "This phone could not save the key. Unlock it and try again.")
        XCTAssertEqual(player.paths, ["/v2/pair", "/v2/pair/login", "/v2/pair/cancel"])
    }

    func testALostLastReplyIsMadeUpForByAsking() async {
        let player = TestPlayer(), pairing = pairing(network([first: player]))
        player.after = { if $0.target == "/v2/pair/finish" { throw ConnectionFailure.closed } }
        await pairing.start(clientName: "Phone")
        await pairing.type(player.code)
        guard case .done = pairing.phase else { return XCTFail("\(pairing.phase)") }
        XCTAssertEqual(Array(items.values.keys), ["p1.key"])
    }

    func testAfterALostReplyAndARestartNoSecondCodeIsNeeded() async {
        let player = TestPlayer()
        items.setToken("old", for: "p1")
        var isGone = false
        player.after = { if $0.target == "/v2/pair/finish" { isGone = true } }
        player.before = { _ in if isGone { throw ConnectionFailure.closed } }
        let after = player.after
        player.after = { try after($0); if isGone { throw ConnectionFailure.closed } }
        let pairing = pairing(network([first: player]))
        await pairing.start(clientName: "Phone")
        await pairing.type(player.code)
        XCTAssertEqual(failure(pairing), "The player did not confirm")
        XCTAssertNotNil(items.values["p1"], "the old token stays until the player has confirmed")
        XCTAssertNotNil(items.values["p1.pending"])

        // The app starts again, with the same storage.
        player.before = { _ in }
        player.after = { _ in }
        let paths = player.paths.count
        let again = self.pairing(network([first: player]))
        await again.start(clientName: "Phone")
        guard case .done = again.phase else { return XCTFail("\(again.phase)") }
        XCTAssertEqual(Set(player.paths.dropFirst(paths)), ["/v1/info"])
        XCTAssertEqual(Array(items.values.keys), ["p1.key"])
    }

    func testAKeyThePlayerNeverTookIsDroppedAfterAMinute() async throws {
        let player = TestPlayer(), transport = network([first: player])
        let key = PlayerKey(key: SecretKey { $0[0] = 1 }, fingerprint: player.fingerprint, created: Date())
        try secrets.savePending(key, for: "p1")
        func settle(after seconds: TimeInterval) async throws {
            let winner = try await PendingPairing.settle("p1", at: [first], secrets: secrets, phone: "phone", transport: transport, now: Date() + seconds)
            XCTAssertNil(winner)
        }
        try await settle(after: 30)
        XCTAssertNotNil(secrets.pending(for: "p1"), "the last step may still arrive")
        player.before = { _ in throw ConnectionFailure.timedOut }
        try await settle(after: 90)
        XCTAssertNotNil(secrets.pending(for: "p1"), "no answer decides nothing")
        player.before = { _ in }
        try await settle(after: 61)
        XCTAssertNil(secrets.pending(for: "p1"))
    }

    // MARK: Players this phone already knows

    func testAPairedPlayerAtATypedAddressNeedsNoNewCode() async {
        let player = await paired(), pairing = pairing(network([first: player]), expected: nil)
        await pairing.start(clientName: "Phone")
        guard case .done = pairing.phase else { return XCTFail("\(pairing.phase)") }
        XCTAssertEqual(player.paths.filter { $0 == "/v2/pair" }.count, 1)
    }

    /// "Pair again" after the player got a new certificate, and check 12: nothing changes before the code is right.
    func testANewCertificateLeadsToANewCodeAndReplacesTheKeyOnlyThen() async {
        let player = await paired(), old = player.fingerprint
        player.certificate = Data("certificate two".utf8)
        let pairing = pairing(network([first: player]))
        await pairing.start(clientName: "Phone")
        guard case .enterCode = pairing.phase else { return XCTFail("\(pairing.phase)") }
        await pairing.type("BBBBBB")
        XCTAssertEqual(secrets.key(for: "p1")?.fingerprint, old)
        await pairing.type(player.code)
        guard case .done = pairing.phase else { return XCTFail("\(pairing.phase)") }
        XCTAssertEqual(secrets.key(for: "p1")?.fingerprint, player.fingerprint)
        XCTAssertNotEqual(player.fingerprint, old)
    }

    /// A phone of version 1 and an updated player: one pairing, and the token is not used to skip it.
    func testAVersionOneTokenIsReplacedByOnePairing() async {
        items.setToken("secret", for: "p1")
        let player = TestPlayer(), transport = network([first: player])
        let pairing = pairing(transport)
        await pairing.start(clientName: "Phone")
        guard case .enterCode = pairing.phase else { return XCTFail("\(pairing.phase)") }
        XCTAssertTrue(transport.requests.allSatisfy { $0.request.authorization == nil })
        XCTAssertNotNil(items.values["p1"])
        await pairing.type(player.code)
        XCTAssertEqual(Array(items.values.keys), ["p1.key"], "the token is gone")
        let again = self.pairing(network([first: player]))
        await again.start(clientName: "Phone")
        guard case .done = again.phase else { return XCTFail("\(again.phase)") }
    }

    // MARK: After the pairing

    private func connect(_ transport: Transport, at hosts: [String] = ["192.0.2.10"]) -> PlayerLink {
        let link = PlayerLink(memory: memory, secrets: secrets, transport: transport, sleep: { _ in try await Task.sleep(for: .milliseconds(10)) })
        link.choose(RememberedPlayer(id: "p1", name: "Desk", addresses: hosts.map { PlayerAddress(host: $0, port: 1) }))
        return link
    }

    /// Checks 1 and 2: the impostor answers first and gets nothing, the player at the other address is used.
    func testAnImpostorGetsNothingAndTheRealPlayerIsFound() async {
        let player = await paired(), impostor = TestPlayer()
        impostor.certificate = Data("another".utf8)
        player.before = { _ in Thread.sleep(forTimeInterval: 0.05) }
        let transport = network([first: impostor, second: player])
        let link = connect(transport, at: ["192.0.2.10", "192.0.2.11"])
        let connected = await eventually { link.phase == .connected }
        XCTAssertTrue(connected, "\(link.phase)")
        XCTAssertEqual(link.protection, .protected)
        XCTAssertNil(link.advice)
        XCTAssertTrue(impostor.paths.isEmpty)
        XCTAssertTrue(transport.requests.isEmpty, "no plain HTTP while the player is there")
        link.suspend()
    }

    /// Checks 1, 7 and 12, and the words of decision 8.
    func testWhatThePhoneSaysWhenThePlayerIsNotThere() async {
        let player = await paired(), stored = items.values
        let impostor = TestPlayer()
        impostor.certificate = Data("another".utf8)
        let cases: [(String, [PlayerEndpoint: TestPlayer], [PlayerEndpoint: String], RemoteProblem)] = [
            ("another certificate, same id", [first: impostor], [first: infoJSON(paired: false, secure: true)], .anotherDevice("Desk")),
            ("another certificate, no answer", [first: impostor], [:], .anotherDevice("Desk")),
            ("another certificate, another id", [first: impostor], [first: infoJSON(id: "p2", paired: false)], .wrongPlayer),
            ("no TLS, same id, no hint", [:], [first: infoJSON(paired: false)], .updatePlayer("Desk")),
            ("no TLS, same id, hint", [:], [first: infoJSON(paired: false, secure: true)], .busy("Desk")),
            ("no TLS, another id", [:], [first: infoJSON(id: "p2", paired: false)], .wrongPlayer),
            ("nothing", [:], [:], .unreachable("Desk")),
        ]
        for (what, players, open, problem) in cases {
            let transport = network(players, open: open)
            let link = connect(transport)
            let told = await eventually { link.phase == .lost(problem) }
            XCTAssertTrue(told, "\(what): \(link.phase)")
            let advice: [String: Advice] = ["Another device answers as Desk": .init(text: "Another device answers as Desk", canPair: true),
                                            "Update OK Player on Desk": .init(text: "Update OK Player on Desk", canPair: false),
                                            "Desk is busy": .init(text: "Desk is busy", canPair: false)]
            XCTAssertEqual(link.advice, advice[problem.title], what)
            link.suspend()
            XCTAssertTrue(impostor.paths.isEmpty, what)
            XCTAssertLessThanOrEqual(Set(transport.requests.map(\.endpoint)).count, 1, what)
            for (request, _) in transport.requests {
                XCTAssertEqual(request, HTTPRequest(target: "/v1/info"), "\(what): nothing signed, nothing that names this phone")
            }
            XCTAssertEqual(items.values, stored, what)
        }
        _ = player
    }

    /// One address only, and the one that says most.
    func testOnlyOneAddressIsAskedInTheClear() async {
        await paired()
        let impostor = TestPlayer()
        impostor.certificate = Data("another".utf8)
        let known = RememberedPlayer(id: "p1", name: "Desk")
        for (failures, asked, problem) in [
            ([(first, ConnectionFailure.timedOut), (second, .otherCertificate)], second, RemoteProblem.anotherDevice("Desk")),
            ([(first, .refused), (second, .notSecure)], second, .busy("Desk")),
            ([(first, .notSecure), (second, .refused)], first, .busy("Desk")),
        ] {
            let transport = ScriptedTransport { _, _ in json(infoJSON(paired: false, secure: true)) }
            let told = await Explanation.problem(.init(failures: failures.map { ($0.0, $0.1) }), player: known, transport: transport)
            XCTAssertEqual(told, problem)
            XCTAssertEqual(transport.requests.map(\.endpoint), [asked])
        }
        let full = ScriptedTransport { _, _ in json(#"{"error":{"code":"busy","message":"EVIL WORDS"}}"#, status: 503) }
        let told = await Explanation.problem(.init(failures: [(first, ConnectionFailure.notSecure)]), player: known, transport: full)
        XCTAssertEqual(told, .busy("Desk"))
    }

    /// Check 11.
    func testAPlainRefusalOrACutHandshakeIsNotCalledAnImpostor() async {
        await paired()
        for failure in [ConnectionFailure.notSecure, .closed, .timedOut] {
            let transport = ScriptedTransport(certificate: { _ in throw failure }) { _, _ in
                json(#"{"error":{"code":"private_session","message":"EVIL WORDS"}}"#, status: 503)
            }
            let link = connect(transport)
            let told = await eventually { link.phase == .lost(.privateSession("Desk")) }
            XCTAssertTrue(told, "\(link.phase)")
            link.suspend()
        }
    }

    func testARequestIsSignedForTheCertificateOfItsConnection() async throws {
        let player = await paired()
        let link = connect(network([first: player]))
        let connected = await eventually { link.phase == .connected }
        XCTAssertTrue(connected)
        // The certificate check of a broken app would let this through; the signature still would not fit.
        player.ownCertificate = Data("the real one".utf8)
        let lost = await eventually { link.phase != .connected }
        XCTAssertTrue(lost)
        link.suspend()
    }

    func testAPlayerThatNamesAnotherCertificateInsideTLSIsNotBelieved() async throws {
        let player = await paired(), transport = network([first: player])
        let client = PlayerClient(endpoint: first, channel: .secure(.only(player.fingerprint)), transport: transport)
        _ = try await client.info()
        player.tamper = { path, body in
            Data(String(decoding: body, as: UTF8.self).replacingOccurrences(of: player.fingerprint.hex, with: String(repeating: "0", count: 64)).utf8)
        }
        do {
            _ = try await client.info()
            XCTFail("expected a failure")
        } catch { XCTAssertEqual(error as? HTTPError, .malformed) }
    }

    func testAPlayerThatForgotThePhoneAsksForAPairing() async {
        let player = await paired()
        player.forget(memory.clientID)
        let link = connect(network([first: player]))
        let asked = await eventually { link.phase == .needsPairing }
        XCTAssertTrue(asked, "\(link.phase)")
    }

    /// Decision 3.
    func testAVersionOneTokenKeepsWorkingWithANote() async {
        items.setToken("secret", for: "p1")
        for secure in [true, false] {
            let transport = ScriptedTransport { request, _ in
                request.target == "/v1/info" ? json(infoJSON(paired: isSigned(request), secure: secure)) : json(stateJSON())
            }
            let link = connect(transport)
            XCTAssertEqual(link.advice, Advice(text: "Not protected", canPair: false), "before the first answer too")
            let connected = await eventually { link.phase == .connected }
            XCTAssertTrue(connected, "\(link.phase)")
            XCTAssertEqual(link.protection, .open(canPair: secure))
            XCTAssertEqual(link.advice, secure ? Advice(text: "Not protected", canPair: true)
                : Advice(text: "Not protected. Update OK Player on Desk.", canPair: false))
            transport.change { _, _ in throw ConnectionFailure.timedOut }
            let lost = await eventually { link.phase == .lost(.unreachable("Desk")) }
            XCTAssertTrue(lost)
            XCTAssertNotNil(link.advice, "it stays while the player is away")
            XCTAssertTrue(transport.secured.isEmpty)
            link.suspend()
        }
    }
}

extension MemoryItems {
    func setToken(_ token: String, for player: String) { try! write(Data(token.utf8), .token, player) }
}
