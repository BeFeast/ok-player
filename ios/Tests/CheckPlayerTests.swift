#if os(macOS)
import XCTest
@testable import RemoteKit

/// The whole phone, with its real transport, against `okp-remote-check player` (rust/crates/okp-remote-check).
/// OKP_REMOTE_CHECK names the program; without it these tests are skipped.
@MainActor
final class CheckPlayerTests: XCTestCase {
    /// One running player. It reports what it saw in lines of JSON and takes settings the same way.
    private final class Player: @unchecked Sendable {
        private let process = Process()
        private let input = Pipe()
        private let lock = NSLock()
        private var events: [[String: Any]] = []
        private var rest = Data()
        private(set) var port: UInt16 = 0
        private(set) var id = ""

        init(_ program: String, _ arguments: [String] = []) throws {
            let output = Pipe()
            process.executableURL = URL(fileURLWithPath: program)
            process.arguments = ["player", "--exit-with-stdin"] + arguments
            process.standardInput = input
            process.standardOutput = output
            output.fileHandleForReading.readabilityHandler = { [weak self] in self?.take($0.availableData) }
            try process.run()
            let first = try wait("listening")
            port = UInt16(first["port"] as? Int ?? 0)
            id = first["id"] as? String ?? ""
        }

        deinit { process.terminate() }
        func stop() { process.terminate(); process.waitUntilExit() }

        private func take(_ data: Data) {
            lock.withLock {
                rest += data
                while let end = rest.firstIndex(of: 0x0A) {
                    if let event = try? JSONSerialization.jsonObject(with: rest[..<end]) as? [String: Any] { events.append(event) }
                    rest = Data(rest[rest.index(after: end)...])
                }
            }
        }

        func all(_ kind: String, from start: Int = 0) -> [[String: Any]] {
            lock.withLock { events.dropFirst(start).filter { $0["event"] as? String == kind } }
        }
        var count: Int { lock.withLock { events.count } }

        @discardableResult func wait(_ kind: String, from start: Int = 0) throws -> [String: Any] {
            let end = Date().addingTimeInterval(5)
            while Date() < end {
                if let found = all(kind, from: start).last { return found }
                Thread.sleep(forTimeInterval: 0.01)
            }
            throw ConnectionFailure.timedOut
        }

        /// A moment in the reports: how many there were, and the last connection that the settings before it met.
        struct Mark { var events = 0, connections = 0 }

        /// Everything reported after the returned mark met the new settings.
        @discardableResult func tell(_ command: [String: Any]) throws -> Mark {
            let start = count
            try input.fileHandleForWriting.write(contentsOf: JSONSerialization.data(withJSONObject: command) + Data("\n".utf8))
            let done = try wait("done", from: start)
            return Mark(events: count, connections: done["connections"] as? Int ?? 0)
        }
        @discardableResult func set(_ settings: [String: Any]) throws -> Mark { try tell(["set": settings]) }
        /// A reply can overtake the report of its request. The answer to a command cannot.
        private func catchUp() { _ = try? set([:]) }

        var endpoint: PlayerEndpoint { .address(host: "127.0.0.1", port: port) }
        var code: String { catchUp(); return all("screen").compactMap { $0["code"] as? String }.last ?? "" }
        func targets() -> [String] { catchUp(); return all("request").compactMap { $0["target"] as? String } }
        /// Bytes that arrived inside TLS, over all connections that are done.
        func secureBytes(from mark: Mark = Mark()) -> Int {
            catchUp()
            return all("connection").filter { $0["tls"] as? Bool == true && ($0["number"] as? Int ?? 0) > mark.connections }
                .reduce(0) { $0 + ($1["bytes"] as? Int ?? 0) }
        }
    }

    private let memory = PlayerMemory(defaults: freshDefaults())
    private let items = MemoryItems()
    private lazy var secrets = PlayerSecrets(items)
    private var links: [PlayerLink] = []

    override func tearDown() async throws { links.forEach { $0.suspend() } }

    private func player(_ arguments: String...) throws -> Player {
        guard let program = ProcessInfo.processInfo.environment["OKP_REMOTE_CHECK"] else { throw XCTSkip("OKP_REMOTE_CHECK is not set") }
        return try Player(program, arguments)
    }

    private func pairing(_ player: Player, expected: String? = nil) -> Pairing {
        Pairing(expected: expected, candidates: [player.endpoint], memory: memory, secrets: secrets)
    }

    @discardableResult private func pair(_ player: Player) async throws -> RememberedPlayer {
        let pairing = pairing(player)
        await pairing.start(clientName: "Phone")
        await pairing.type(player.code)
        guard case .done(let known) = pairing.phase else { XCTFail("\(pairing.phase) \(pairing.hint ?? "")"); throw CancellationError() }
        return known
    }

    private func connect(_ player: Player, at players: [Player]? = nil) -> PlayerLink {
        let link = PlayerLink(memory: memory, secrets: secrets, sleep: { _ in try await Task.sleep(for: .milliseconds(50)) })
        link.choose(RememberedPlayer(id: player.id, name: "Desk", addresses: (players ?? [player]).map { PlayerAddress(host: "127.0.0.1", port: $0.port, kind: "manual") }))
        links.append(link)
        return link
    }

    private func failure(_ pairing: Pairing) -> String? {
        if case .failed(let title, _) = pairing.phase { return title }
        return nil
    }

    private func reaches(_ link: PlayerLink, _ phase: LinkPhase, _ what: String = "", file: StaticString = #filePath, line: UInt = #line) async {
        let reached = await eventually(12) { link.phase == phase }
        XCTAssertTrue(reached, "\(what) \(link.phase)", file: file, line: line)
    }

    func testPairPlayAndControl() async throws {
        let player = try player()
        let wrong = pairing(player)
        await wrong.start(clientName: "Phone")
        XCTAssertTrue(player.code.allSatisfy(\.isLetter))
        await wrong.type(player.code == "BBBBBB" ? "CCCCCC" : "BBBBBB")
        XCTAssertEqual(wrong.hint, "Wrong code. 4 tries left.")
        await wrong.type(player.code.lowercased())
        guard case .done = wrong.phase else { return XCTFail("\(wrong.phase)") }
        let link = connect(player)
        await reaches(link, .connected)
        XCTAssertEqual(link.protection, .protected)
        let top = try await link.browse(node: nil)
        let movies = try await link.browse(node: XCTUnwrap(top.items.first { $0.role == "movies" }).id)
        let film = try XCTUnwrap(movies.items.first { $0.kind == .video })
        link.play(film)
        let playing = await eventually(8) { link.state?.status == .playing }
        XCTAssertTrue(playing)
        XCTAssertEqual(link.state?.item?.title, film.title)
        link.send(.pause)
        let paused = await eventually { link.state?.status == .paused }
        XCTAssertTrue(paused)
        XCTAssertTrue(player.all("request").filter { $0["tls"] as? Bool == false }.allSatisfy { $0["target"] as? String == "/v1/info" && $0["signature"] as? String == "none" })
        XCTAssertTrue(player.all("connection").allSatisfy { $0["resumed"] as? Bool != true })
    }

    /// Checks 1, 7, 11 and 12: whatever stands there, it gets no signature and no byte through TLS.
    func testAPlayerThatIsNotTheRightOneGetsNothing() async throws {
        let player = try player()
        let known = try await pair(player), stored = items.values, name = "Desk"
        let cases: [(String, [String: Any], RemoteProblem)] = [
            ("another certificate", ["another_certificate": true], .anotherDevice(name)),
            ("another certificate, no plain answer", ["another_certificate": true, "plain": "closed"], .anotherDevice(name)),
            ("another certificate and id", ["another_certificate": true, "id": UUID().uuidString.lowercased()], .wrongPlayer),
            ("too busy for TLS", ["tls": "busy"], .busy(name)),
            ("handshake cut", ["tls": "closed"], .busy(name)),
            ("rubbish instead of TLS", ["tls": "garbage"], .busy(name)),
            ("TLS silent", ["tls": "silent"], .busy(name)),
            ("an old player", ["tls": "closed", "secure": false], .updatePlayer(name)),
            ("too busy altogether", ["tls": "busy", "plain": "busy"], .busy(name)),
        ]
        for (what, settings, problem) in cases {
            try player.tell(["reset": true])
            let mark = try player.set(settings), link = connect(player)
            await reaches(link, .lost(problem), what)
            link.suspend()
            XCTAssertEqual(player.secureBytes(from: mark), 0, what)
            for request in player.all("request", from: mark.events) {
                XCTAssertEqual(request["target"] as? String, "/v1/info", what)
                XCTAssertEqual(request["signature"] as? String, "none", what)
            }
            XCTAssertEqual(items.values, stored, what)
        }
        try player.tell(["reset": true])
        await reaches(connect(player), .connected, "and back")
        XCTAssertEqual(known.id, player.id)
    }

    /// Check 2.
    func testTheRealPlayerAtTheSecondAddressIsUsed() async throws {
        let player = try player()
        try await pair(player)
        let impostor = try self.player("--id", player.id)
        let link = connect(player, at: [impostor, player])
        await reaches(link, .connected)
        XCTAssertEqual(impostor.secureBytes(), 0)
        XCTAssertTrue(impostor.targets().isEmpty)
    }

    /// Check 3.
    func testARelayWithItsOwnTLSCannotPair() async throws {
        let player = try player()
        let relay = try self.player("--id", player.id, "--set", #"{"relay":"127.0.0.1:\#(player.port)"}"#)
        let pairing = pairing(relay)
        await pairing.start(clientName: "Phone")
        guard case .enterCode = pairing.phase else { return XCTFail("\(pairing.phase)") }
        await pairing.type(player.code)
        XCTAssertEqual(pairing.hint, "Wrong code. 4 tries left.")
        XCTAssertTrue(player.targets().contains("/v2/pair/login"), "the relay did pass it on")
        XCTAssertFalse(player.targets().contains("/v2/pair/finish"))
        XCTAssertTrue(items.values.isEmpty)
    }

    /// Checks 4, 5, 6, 8 and 9.
    func testPairingsThatMustNotHappen() async throws {
        let cases: [(String, [String: Any], String?, String?)] = [
            ("does not know the code", ["knows_code": false], nil, "Wrong code. 4 tries left."),
            ("another name", ["pair_reply": ["name": "Dusk"]], nil, "Wrong code. 4 tries left."),
            ("another pairing id", ["pair_reply": ["pairing_id": "other"]], nil, "Wrong code. 4 tries left."),
            ("another player id", ["pair_reply": ["player_id": UUID().uuidString.lowercased()]], "A different player answered", nil),
            ("another certificate half way", ["change_certificate_after": "/v2/pair"], "The connection changed", nil),
            ("no hint", ["secure": false], "Update OK Player", nil),
            ("refuses", ["refuse": ["/v2/pair": ["status": 429, "code": "pairing_locked", "message": "EVIL WORDS"]]], "Pairing is paused", nil),
        ]
        for (what, settings, title, hint) in cases {
            let player = try player()
            try player.set(settings)
            let pairing = pairing(player)
            await pairing.start(clientName: "Phone")
            await pairing.type(player.code)
            XCTAssertEqual(failure(pairing), title, what)
            XCTAssertEqual(pairing.hint, hint, what)
            XCTAssertFalse(player.targets().contains("/v2/pair/finish"), what)
            if what == "no hint" { XCTAssertEqual(player.targets(), ["/v1/info"], what) }
            XCTAssertTrue(items.values.isEmpty, what)
            XCTAssertTrue(player.all("paired").isEmpty, what)
        }
        let generous = try player()
        try generous.set(["knows_code": false, "attempts": 50, "attempts_left": 40])
        let pairing = pairing(generous)
        await pairing.start(clientName: "Phone")
        for _ in 0..<8 { await pairing.type("BCDFGH") }
        XCTAssertEqual(failure(pairing), "The code no longer works")
        XCTAssertEqual(generous.targets().filter { $0 == "/v2/pair/login" }.count, 5)
        XCTAssertEqual(generous.targets().last, "/v2/pair/cancel")
    }

    /// Check 10, with a player that does offer to resume.
    func testNoConnectionIsResumed() async throws {
        let player = try player()
        try player.set(["tickets": true])
        try await pair(player)
        let link = connect(player)
        await reaches(link, .connected)
        let several = await eventually { player.all("connection").filter { $0["tls"] as? Bool == true }.count >= 6 }
        XCTAssertTrue(several)
        XCTAssertTrue(player.all("connection").allSatisfy { $0["resumed"] as? Bool != true })
    }

    func testALostLastReplyNeedsNoSecondCode() async throws {
        let player = try player()
        try player.set(["lose_reply_to": "/v2/pair/finish"])
        try await pair(player)
        XCTAssertEqual(player.all("paired").count, 1)
        XCTAssertEqual(items.values.count, 1)
        await reaches(connect(player), .connected)
    }

    func testAPhoneOfVersionOneAndAnUpdatedPlayerPairOnce() async throws {
        let player = try player()
        let token = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFG"
        items.setToken(token, for: player.id)
        try player.tell(["add_token": ["client_id": memory.clientID, "token": token]])
        let link = connect(player)
        await reaches(link, .connected)
        XCTAssertEqual(link.advice, Advice(text: "Not protected", canPair: true))
        link.suspend()
        let pairing = pairing(player, expected: player.id)
        await pairing.start(clientName: "Phone")
        guard case .enterCode = pairing.phase else { return XCTFail("\(pairing.phase)") }
        await pairing.type(player.code)
        guard case .done = pairing.phase else { return XCTFail("\(pairing.phase)") }
        let after = connect(player)
        await reaches(after, .connected)
        XCTAssertNil(after.advice)
        XCTAssertNil(secrets.token(for: player.id))
        XCTAssertEqual(player.targets().filter { $0 == "/v2/pair" }.count, 1)
    }

    func testANewCertificateAsksForANewCode() async throws {
        let player = try player()
        try await pair(player)
        try player.set(["another_certificate": true])
        let pairing = pairing(player, expected: player.id)
        await pairing.start(clientName: "Phone")
        guard case .enterCode = pairing.phase else { return XCTFail("\(pairing.phase)") }
        await pairing.type(player.code)
        guard case .done = pairing.phase else { return XCTFail("\(pairing.phase)") }
        await reaches(connect(player), .connected)
    }
}
#endif
