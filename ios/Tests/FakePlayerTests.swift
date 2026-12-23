#if os(macOS)
import Network
import XCTest
@testable import RemoteKit

/// The real transport against tools/fake-player.py, over loopback.
@MainActor
final class FakePlayerTests: XCTestCase {
    private var process: Process!
    private var endpoint: PlayerEndpoint!
    private let memory = PlayerMemory(defaults: freshDefaults())
    private let tokens = MemoryTokens()

    override func setUp() async throws {
        try await launch()
    }

    override func tearDown() async throws { stop() }

    private func launch(_ extra: [String] = []) async throws {
        let script = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().appending(path: "tools/fake-player.py")
        let process = Process()
        let output = Pipe()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        process.arguments = ["python3", script.path, "--port", "0", "--code", "123456", "--opening", "0"] + extra
        process.standardOutput = output
        try process.run()
        self.process = process
        var line = ""
        while !line.contains("\n") {
            let bytes = output.fileHandleForReading.availableData
            guard !bytes.isEmpty else { break }
            line += String(decoding: bytes, as: UTF8.self)
        }
        let port = try XCTUnwrap(line.firstMatch(of: #/127\.0\.0\.1:(\d+)/#).flatMap { UInt16($0.1) }, line)
        endpoint = .address(host: "127.0.0.1", port: port)
    }

    private func stop() {
        guard process.isRunning else { return }
        process.terminate()
        process.waitUntilExit()
    }

    private func pair() async throws -> RememberedPlayer {
        let pairing = Pairing(name: "Desk", expected: nil, candidates: [endpoint], memory: memory, tokens: tokens)
        await pairing.start(clientName: "Test phone")
        await pairing.type("123456")
        guard case .done(let player) = pairing.phase else { XCTFail("\(pairing.phase)"); throw CancellationError() }
        return player
    }

    private func client(_ player: RememberedPlayer) async throws -> PlayerClient {
        try await .paired(with: player, at: [endpoint], token: XCTUnwrap(tokens.token(for: player.id)), phone: memory.clientID)
    }

    func testPairBrowsePlayAndControl() async throws {
        let player = try await pair()
        XCTAssertEqual(player.addresses.map(\.host), ["127.0.0.1"])
        let link = PlayerLink(memory: memory, tokens: tokens)
        link.choose(player)
        let connected = await eventually { link.phase == .connected }
        XCTAssertTrue(connected)
        let tabs = Catalog.tabs(try await link.browse(node: nil).items)
        XCTAssertEqual(tabs.map(\.kind), [.movies, .shows, .youtube])

        let films = PagedList { try await link.browse(node: tabs[0].folders[0].id, cursor: $0) }
        await films.reload()
        await films.loadMore()
        XCTAssertEqual(films.items.count, 24)
        guard case .player(let path)? = ArtworkSource(films.items[0].artwork) else { return XCTFail("no artwork") }
        let picture = try await link.artwork(path: path)
        XCTAssertEqual(picture.prefix(3), Data([0xFF, 0xD8, 0xFF]))

        let season = try await link.browse(node: "show:0:1").items
        link.play(season[0])
        let playing = await eventually { link.state?.status == .playing }
        XCTAssertTrue(playing)
        XCTAssertEqual(link.state?.item?.title, season[0].title)
        XCTAssertEqual(link.state?.can, .init(seek: true, next: true, previous: false))
        link.send(.seek(600))
        link.send(.skip(-10))
        link.send(.pause)
        let paused = await eventually { link.state?.status == .paused }
        XCTAssertTrue(paused)
        XCTAssertEqual(link.state?.position ?? 0, 590, accuracy: 3)
        link.send(.stop)
        let stopped = await eventually { !link.hasItem }
        XCTAssertTrue(stopped)

        let found = try await link.search(source: "youtube", text: "lighthouse & lens")
        XCTAssertTrue(found.items.isEmpty)
        let lens = try await link.search(source: "youtube", text: "lens")
        XCTAssertEqual(lens.items.count, 1)

        stop()
        let lost = await eventually { link.phase == .lost(.notListening("Desk")) }
        XCTAssertTrue(lost, "\(link.phase)")
        link.suspend()
    }

    func testARepeatedCommandRunsOnce() async throws {
        let player = try await pair()
        let client = try await client(player)
        let film = try await client.browse(node: "movies").items[0]
        _ = try await client.play(PlayRequest(item: film.id, start: .beginning))
        _ = try await client.command(PlayerCommand(.pause))
        let skip = PlayerCommand(.skip(30))
        let once = try await client.command(skip)
        let twice = try await client.command(skip)
        XCTAssertEqual(once.position, twice.position)
        XCTAssertEqual(once.position, 30, accuracy: 2)
    }

    func testWrongCodesCountDownAndEndThePairing() async throws {
        let pairing = Pairing(name: "Desk", expected: nil, candidates: [endpoint], memory: memory, tokens: tokens)
        await pairing.start(clientName: "Test phone")
        await pairing.type("00")
        XCTAssertNil(pairing.hint)
        await pairing.type("000000")
        XCTAssertEqual(pairing.hint, "Wrong code. 4 tries left.")
        XCTAssertEqual(pairing.code, "")
        for _ in 0..<4 { await pairing.type("000000") }
        guard case .failed(let title, _) = pairing.phase else { return XCTFail("\(pairing.phase)") }
        XCTAssertEqual(title, "The code no longer works")
        XCTAssertTrue(memory.players.isEmpty)
    }

    func testAnotherPhoneIsToldToWait() async throws {
        _ = try await PlayerClient(endpoint: endpoint).pair(clientID: "other", clientName: "Other phone")
        let pairing = Pairing(name: "Desk", expected: nil, candidates: [endpoint], memory: memory, tokens: tokens)
        await pairing.start(clientName: "Test phone")
        guard case .failed(let title, _) = pairing.phase else { return XCTFail("\(pairing.phase)") }
        XCTAssertEqual(title, "Another phone is pairing")
    }

    func testALockedPairingSaysHowLong() async throws {
        for _ in 0..<3 {
            let other = PlayerClient(endpoint: endpoint)
            try await other.cancelPairing(try await other.pair(clientID: "other", clientName: "Other phone").pairingID)
        }
        let pairing = Pairing(name: "Desk", expected: nil, candidates: [endpoint], memory: memory, tokens: tokens)
        await pairing.start(clientName: "Test phone")
        XCTAssertEqual(pairing.phase, .failed(title: "Pairing is paused", detail: "Too many codes were not used. Try again in 1 minute."))
    }

    func testLeavingTheCodeScreenLetsAnotherPhonePair() async throws {
        let pairing = Pairing(name: "Desk", expected: nil, candidates: [endpoint], memory: memory, tokens: tokens)
        await pairing.start(clientName: "Test phone")
        await pairing.cancel()
        guard case .failed = pairing.phase else { return XCTFail("\(pairing.phase)") }
        let offer = try await PlayerClient(endpoint: endpoint).pair(clientID: "other", clientName: "Other phone")
        XCTAssertFalse(offer.pairingID.isEmpty)
    }

    func testCancellingAFinishedPairingKeepsThePhone() async throws {
        let pairing = Pairing(name: "Desk", expected: nil, candidates: [endpoint], memory: memory, tokens: tokens)
        await pairing.start(clientName: "Test phone")
        await pairing.type("123456")
        await pairing.cancel()
        guard case .done(let player) = pairing.phase else { return XCTFail("\(pairing.phase)") }
        let info = try await client(player).info().info
        XCTAssertTrue(info.paired)
    }

    func testUnpairingEndsTheToken() async throws {
        let player = try await pair()
        let client = try await client(player)
        try await client.unpair()
        let info = try await client.info().info
        XCTAssertFalse(info.paired)
        XCTAssertTrue(info.addresses.isEmpty)
    }

    func testAPlayerThatStartedAgainStillKnowsThePhone() async throws {
        stop()
        let file = FileManager.default.temporaryDirectory.appending(path: "phones-\(UUID().uuidString).json")
        defer { try? FileManager.default.removeItem(at: file) }
        try await launch(["--keep", file.path])
        let client = try await client(try await pair())
        _ = try await client.state()
        guard case .address(_, let port)? = endpoint else { return XCTFail("no port") }
        stop()
        try await launch(["--keep", file.path, "--port", "\(port)"])
        let state = try await client.state()
        XCTAssertEqual(state.status, .idle)
    }

    func testThePlayerRefusesATokenAndARepeatedSignature() async throws {
        let player = try await pair()
        let token = try XCTUnwrap(tokens.token(for: player.id))
        let transport = NetworkTransport()
        func status(_ request: HTTPRequest) async throws -> Int {
            try await transport.send(request, to: endpoint, timeout: 5, bodyLimit: 100_000).response.status
        }
        let bearer = try await status(HTTPRequest(target: "/v1/state", authorization: "Bearer \(token)"))
        XCTAssertEqual(bearer, 401)
        let info = try await PlayerClient(endpoint: endpoint).info().info
        let request = try Signer(phone: memory.clientID, token: token, player: info).sign(HTTPRequest(target: "/v1/state"))
        let first = try await status(request)
        let second = try await status(request)
        XCTAssertEqual([first, second], [200, 401])
    }

    func testAKnownPlayerAtATypedAddressNeedsNoNewCode() async throws {
        let player = try await pair()
        let again = Pairing(name: "127.0.0.1", expected: nil, candidates: [endpoint], memory: memory, tokens: tokens)
        await again.start(clientName: "Test phone")
        guard case .done(let known) = again.phase else { return XCTFail("\(again.phase)") }
        XCTAssertEqual(known.id, player.id)
    }

    func testASignedOutSourceSaysWhatToDo() async throws {
        stop()
        try await launch(["--youtube-signed-out"])
        let player = try await pair()
        let client = try await client(player)
        do {
            _ = try await client.browse(node: "subscriptions")
            XCTFail("expected a failure")
        } catch {
            XCTAssertEqual(RemoteProblem(error, player: "Desk"), .unavailable("Sign in to YouTube in OK Player on the computer."))
        }
    }

    func testASilentServerTimesOut() async throws {
        let parameters = NWParameters.tcp
        parameters.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        let listener = try NWListener(using: parameters)
        listener.newConnectionHandler = { $0.start(queue: .main) }
        listener.start(queue: .main)
        defer { listener.cancel() }
        let listening = await eventually { (listener.port?.rawValue ?? 0) != 0 }
        XCTAssertTrue(listening)
        let port = try XCTUnwrap(listener.port?.rawValue)
        do {
            _ = try await NetworkTransport().send(HTTPRequest(target: "/v1/info"), to: .address(host: "127.0.0.1", port: port), timeout: 0.5, bodyLimit: 10)
            XCTFail("expected a failure")
        } catch { XCTAssertEqual(error as? ConnectionFailure, .timedOut) }
    }
}
#endif
