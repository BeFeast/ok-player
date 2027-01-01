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

    /// Lost requests use up tries, but they say nothing about who answers.
    func testLostRequestsAreNotCalledAnotherDevice() async {
        let player = TestPlayer(), pairing = pairing(network([first: player]))
        await pairing.start(clientName: "Phone")
        player.before = { if $0.target == "/v2/pair/login" { throw ConnectionFailure.timedOut } }
        await pairing.type("BBBBBB")
        await pairing.type("BBBBBB")
        XCTAssertEqual(pairing.hint, "No answer. 3 tries left.")
        player.before = { _ in }
        await pairing.type("BBBBBB")
        XCTAssertEqual(pairing.hint, "Wrong code. 2 tries left.")
        await pairing.type("BBBBBB")
        XCTAssertEqual(pairing.hint, "Wrong code. 1 try left. Another device may be answering for this player.")
    }

    func testACodeThatRanOutDuringTheCheckIsNotOfferedAgain() async {
        let player = TestPlayer()
        let pairing = Pairing(expected: "p1", candidates: [first], memory: memory, secrets: secrets, transport: network([first: player]), life: 0.2)
        await pairing.start(clientName: "Phone")
        player.before = { _ in Thread.sleep(forTimeInterval: 0.3) }
        await pairing.type("BBBBBB")
        XCTAssertEqual(failure(pairing), "The code expired")
    }

    func testLeavingBeforeTheCodeIsAskedForTakesItOffThePlayer() async {
        let player = TestPlayer(), pairing = pairing(network([first: player])), asked = Counter()
        player.before = { if $0.target == "/v2/pair" { _ = asked.next(); Thread.sleep(forTimeInterval: 0.2) } }
        let screen = Task { await pairing.start(clientName: "Phone") }
        _ = await eventually { asked.value == 1 }
        screen.cancel()
        await pairing.cancel()
        await screen.value
        XCTAssertEqual(player.paths, ["/v2/pair", "/v2/pair/cancel"])
    }

    func testLeavingDuringTheCheckSendsNoLastStep() async {
        let player = TestPlayer(), pairing = pairing(network([first: player])), asked = Counter()
        await pairing.start(clientName: "Phone")
        player.before = { if $0.target == "/v2/pair/login" { _ = asked.next(); Thread.sleep(forTimeInterval: 0.2) } }
        let typing = Task { await pairing.type(player.code) }
        _ = await eventually { asked.value == 1 }
        await pairing.cancel()
        await typing.value
        XCTAssertFalse(player.paths.contains("/v2/pair/finish"))
        XCTAssertTrue(items.values.isEmpty)
        XCTAssertEqual(failure(pairing), "Pairing was cancelled")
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

    /// The same after the code, when the key is stored already: nothing was sent, so nothing has to stay.
    func testACertificateThatChangesBeforeTheLastStepLeavesNoKey() async {
        let player = TestPlayer(), pairing = pairing(network([first: player]))
        player.after = { [unowned player] in if $0.target == "/v2/pair/login" { player.certificate = Data("certificate two".utf8) } }
        await pairing.start(clientName: "Phone")
        await pairing.type(player.code)
        XCTAssertEqual(failure(pairing), "The connection changed")
        XCTAssertEqual(player.paths, ["/v2/pair", "/v2/pair/login"])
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
        // Also when the very first question is refused, over plain HTTP.
        for code in ["unavailable", "EVIL CODE", "private_session", "busy"] {
            let transport = ScriptedTransport { _, _ in json(#"{"error":{"code":"\#(code)","message":"EVIL WORDS"}}"#, status: 503) }
            let pairing = pairing(transport)
            await pairing.start(clientName: "Phone")
            guard case .failed(let title, let detail) = pairing.phase else { return XCTFail("\(pairing.phase)") }
            XCTAssertFalse((title + detail).contains("EVIL"), title + detail)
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

    /// The player knows the code but cannot write its list of phones.
    func testAFullDiskOnThePlayerIsSaidInThePhonesOwnWords() async throws {
        let player = TestPlayer(), items = MemoryItems(tokens: ["p1": "token"]), secrets = PlayerSecrets(items)
        let pairing = Pairing(expected: "p1", candidates: [first], memory: memory, secrets: secrets, transport: network([first: player]))
        player.before = { if $0.target == "/v2/pair/finish" { throw PlayerFault(status: 503, code: "unavailable", message: "EVIL WORDS") } }
        await pairing.start(clientName: "Phone")
        await pairing.type(player.code)
        XCTAssertEqual(pairing.phase, .failed(title: "The player could not save this phone",
                                              detail: "Its disk may be full. Free some space there, then pair again."))
        XCTAssertNil(items.values["p1.pending"])
        XCTAssertEqual(secrets.token(for: "p1"), "token", "the older pairing goes on")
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

    func testAKeyThatWasNotReallyKeptStopsThePairingToo() async {
        let player = TestPlayer(), pairing = pairing(network([first: player]))
        await pairing.start(clientName: "Phone")
        items.losesWrites = true
        await pairing.type(player.code)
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
        for opensALink in [false, true] { await restartAfterALostReply(opensALink) }
    }

    /// The app then either goes to the code screen again or simply connects.
    private func restartAfterALostReply(_ opensALink: Bool) async {
        SecretKind.allCases.forEach { items.delete($0, "p1") }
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
        if opensALink {
            let link = connect(network([first: player]))
            let connected = await eventually { link.phase == .connected }
            XCTAssertTrue(connected, "\(link.phase)")
            XCTAssertEqual(link.protection, .protected)
            XCTAssertEqual(Array(items.values.keys), ["p1.key"])
            link.suspend()
            return
        }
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
        // Another pairing stores its key while the player is asked about the old one.
        let newer = PlayerKey(key: SecretKey { $0[0] = 2 }, fingerprint: player.fingerprint, created: Date() + 50), store = secrets
        player.before = { _ in try store.savePending(newer, for: "p1") }
        try await settle(after: 61)
        XCTAssertEqual(secrets.pending(for: "p1")?.created.timeIntervalSince1970, newer.created.timeIntervalSince1970.rounded(.down))
        player.before = { _ in }
        try await settle(after: 111)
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
                                            "Desk is busy": .init(text: "Desk is busy", canPair: false),
                                            "A different player answered": .init(text: "A different player answered", canPair: false)]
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
            // An old player keeps silent, and the overlay network is off.
            ([(first, .unreachable), (second, .timedOut)], second, .busy("Desk")),
            ([(first, .timedOut), (second, .timedOut)], first, .busy("Desk")),
        ] {
            let transport = ScriptedTransport { _, _ in json(infoJSON(paired: false, secure: true)) }
            let told = await Explanation.problem(.init(failures: failures.map { ($0.0, $0.1) }), player: known, transport: transport)
            XCTAssertEqual(told, problem)
            XCTAssertEqual(transport.requests.map(\.endpoint), [asked])
            XCTAssertEqual(transport.patience, [1.5], "the user waits")
        }
        let nobody = ScriptedTransport { _, _ in json(infoJSON(paired: false)) }
        let away = await Explanation.problem(.init(failures: [(first, ConnectionFailure.refused), (second, .unreachable)]), player: known, transport: nobody)
        XCTAssertEqual(away, .notListening("Desk"))
        XCTAssertTrue(nobody.requests.isEmpty, "nothing to ask where nobody is")
        // The right certificate with another id says it all, whatever the other addresses did.
        let renamed = await Explanation.problem(.init(failures: [(first, RemoteProblem.wrongPlayer), (second, ConnectionFailure.timedOut)]), player: known, transport: nobody)
        XCTAssertEqual(renamed, .wrongPlayer)
        XCTAssertTrue(nobody.requests.isEmpty)
        let impostorToo = await Explanation.problem(.init(failures: [(first, RemoteProblem.wrongPlayer), (second, ConnectionFailure.otherCertificate)]), player: known, transport: nobody)
        XCTAssertEqual(impostorToo, .anotherDevice("Desk"))
        // Ties follow the order of the addresses, not of their failures.
        let slow = first
        let late = ScriptedTransport(certificate: { endpoint in
            if endpoint == slow { Thread.sleep(forTimeInterval: 0.05) }
            throw ConnectionFailure.timedOut
        }) { _, _ in json(infoJSON(paired: false)) }
        do {
            _ = try await PlayerRace.all([first, second], expected: "p1", channel: .secure(.first), transport: late)
            XCTFail("expected a failure")
        } catch { XCTAssertEqual((error as? PlayerRace.AllFailed)?.failures.map(\.endpoint), [first, second]) }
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

    /// The two are equal as long as the check of the transport works. If it ever fails, the signature must not fit.
    func testTheSignatureNamesTheConnectionsCertificateAndNotTheStoredOne() async throws {
        struct Broken: Transport {
            let shown: Fingerprint, sent: @Sendable (HTTPRequest) -> Void
            func send(_ request: HTTPRequest, to endpoint: PlayerEndpoint, timeout: TimeInterval, bodyLimit: Int) async throws -> HTTPReply {
                throw ConnectionFailure.refused
            }
            func sendSecurely(to endpoint: PlayerEndpoint, trust: Trust, timeout: TimeInterval, bodyLimit: Int,
                              request: @escaping @Sendable (Fingerprint) throws -> HTTPRequest) async throws -> HTTPReply {
                sent(try request(shown))
                return json(stateJSON())
            }
        }
        let known = try XCTUnwrap(Fingerprint(certificate: Data([1]))), shown = try XCTUnwrap(Fingerprint(certificate: Data([2])))
        let key = SecretKey { $0[0] = 7 }, log = MemoryItems()
        let signer = try Signer(phone: "phone", key: key, player: PlayerInfo(id: "p1", name: "", session: .init(id: "s1", now: 5)))
        let transport = Broken(shown: shown) { try? log.write(Data(($0.authorization ?? "").utf8), .token, "header") }
        _ = try await PlayerClient(endpoint: first, channel: .secure(.only(known)), signer: signer, transport: transport).state()
        let header = String(decoding: log.values["header"] ?? Data(), as: UTF8.self), parts = header.split(separator: ".").map(String.init)
        XCTAssertEqual(parts.count, 5)
        func mac(_ fingerprint: Fingerprint) throws -> String {
            try pairingMAC(key: key, player: "p1", fingerprint: fingerprint, session: "s1", at: XCTUnwrap(UInt64(parts[2])), nonce: parts[3],
                           method: "GET", target: "/v1/state", body: Data())
        }
        XCTAssertEqual(parts[4], try mac(shown))
        XCTAssertNotEqual(parts[4], try mac(known))
    }

    func testAPlayerWithAnotherCertificateThanItShowsIsLeft() async throws {
        let player = await paired()
        let link = connect(network([first: player]))
        let connected = await eventually { link.phase == .connected }
        XCTAssertTrue(connected)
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

    /// One link from before the pairing to after it, with a player that is gone by then.
    func testTheNoteEndsWithThePairingAndNotWithTheNextConnection() async throws {
        items.setToken("secret", for: "p1")
        let transport = ScriptedTransport { request, _ in
            request.target == "/v1/info" ? json(infoJSON(paired: isSigned(request), secure: true)) : json(stateJSON())
        }
        let link = connect(transport)
        let connected = await eventually { link.phase == .connected }
        XCTAssertTrue(connected)
        XCTAssertEqual(link.advice?.canPair, true)
        transport.change { _, _ in throw ConnectionFailure.refused }
        let key = PlayerKey(key: SecretKey { $0[0] = 1 }, fingerprint: try XCTUnwrap(Fingerprint(certificate: Data([1]))), created: Date())
        try secrets.savePending(key, for: "p1")
        try secrets.confirmPending(for: "p1")
        link.choose(try XCTUnwrap(link.player))
        XCTAssertNil(link.advice)
        let lost = await eventually { if case .lost = link.phase { true } else { false } }
        XCTAssertTrue(lost)
        XCTAssertNil(link.advice)
        XCTAssertEqual(link.protection, .protected)
        link.suspend()
    }

    func testAnotherChoiceDoesNotInheritTheAlarm() async {
        await paired()
        let impostor = TestPlayer()
        impostor.certificate = Data("another".utf8)
        let link = connect(network([first: impostor]))
        let alarmed = await eventually { link.phase == .lost(.anotherDevice("Desk")) }
        XCTAssertTrue(alarmed)
        items.setToken("secret", for: "tv")
        link.choose(RememberedPlayer(id: "tv", name: "TV", addresses: [PlayerAddress(host: "192.0.2.99", port: 1)]))
        XCTAssertEqual(link.phase, .connecting)
        XCTAssertEqual(link.advice, Advice(text: "Not protected", canPair: false))
        link.suspend()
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
            // The hint is not remembered.
            transport.change { request, _ in request.target == "/v1/info" ? json(infoJSON(paired: isSigned(request))) : json(stateJSON()) }
            let back = await eventually { link.phase == .connected }
            XCTAssertTrue(back)
            XCTAssertEqual(link.protection, .open(canPair: false))
            XCTAssertTrue(transport.secured.isEmpty)
            link.suspend()
        }
    }
}

extension MemoryItems {
    func setToken(_ token: String, for player: String) { try! write(Data(token.utf8), .token, player) }
}

/// Pairing from the environment of a launch.
extension PairingTests {
    /// `code` is asked again and again, as the computer would write the file.
    private func launch(_ player: TestPlayer, life: TimeInterval = 60, early: String? = nil, code: @escaping () -> String?) async throws -> (RememberedPlayer?, [String], SetupFiles) {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let files = SetupFiles(directory: folder, run: "run")
        if let early { try Data(early.utf8).write(to: files.code) }
        let address = PlayerAddress(host: "192.0.2.10", port: 1, kind: "manual")
        let pairing = Pairing(expected: nil, candidates: [PlayerEndpoint(address)], typed: address, memory: memory, secrets: secrets,
                              transport: network([first: player]), life: life)
        let known = await RemoteSetup.pair(pairing, clientName: "Phone", files: files, pause: {
            if let text = code() { try Data(text.utf8).write(to: files.code) }
            await Task.yield()
        })
        let lines = try String(contentsOf: files.result, encoding: .utf8).split(separator: "\n").map { String($0.drop { $0 != " " }.dropFirst()) }
        return (known, lines, files)
    }

    func testTheCodeThatComesLaterPairsAndTheNextLaunchStillKnowsThePlayer() async throws {
        let player = TestPlayer()
        let (known, lines, files) = try await launch(player) { player.code }
        XCTAssertEqual(known?.id, "p1")
        XCTAssertEqual(lines, ["run connecting", "run waiting for the code", "run paired"])
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.code.path))
        XCTAssertNotNil(PlayerSecrets(items).key(for: "p1"))
        XCTAssertEqual(memory.players.map(\.id), ["p1"])
    }

    func testAWrongCodeStoresNothingAndIsNotTriedAgain() async throws {
        for (code, logins) in [("BBBBBB", 1), ("KTWZBX\n", 0), ("KTWZB", 0)] {
            let player = TestPlayer()
            let (known, lines, files) = try await launch(player) { code }
            XCTAssertNil(known)
            XCTAssertEqual(lines.last, "run wrong code")
            XCTAssertFalse(FileManager.default.fileExists(atPath: files.code.path))
            XCTAssertTrue(items.values.isEmpty)
            XCTAssertTrue(memory.players.isEmpty)
            XCTAssertEqual(player.paths.filter { $0 == "/v2/pair/login" }.count, logins)
        }
    }

    func testACodeFromBeforeTheQuestionIsNotTakenAndAfterTheTimeTheQuestionEnds() async throws {
        let player = TestPlayer()
        let (known, lines, files) = try await launch(player, life: 0.2, early: player.code) { nil }
        XCTAssertNil(known)
        XCTAssertEqual(lines.last, "run no code in time")
        XCTAssertFalse(FileManager.default.fileExists(atPath: files.code.path))
        XCTAssertTrue(items.values.isEmpty)
        XCTAssertEqual(player.paths.filter { $0 == "/v2/pair" }.count, 1, "no new code is asked for")
        XCTAssertFalse(player.paths.contains("/v2/pair/login"))
    }
}
