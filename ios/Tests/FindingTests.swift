import XCTest
@testable import RemoteKit

final class FindingTests: XCTestCase {
    private let first = PlayerEndpoint.address(host: "192.0.2.10", port: 1)
    private let second = PlayerEndpoint.address(host: "100.64.0.10", port: 2)

    func testTypedAddresses() {
        XCTAssertEqual(TypedAddress.parse(" 192.0.2.10 "), PlayerAddress(host: "192.0.2.10", port: 44650, kind: "manual"))
        XCTAssertEqual(TypedAddress.parse("http://Desk.example:5000/"), PlayerAddress(host: "desk.example", port: 5000, kind: "manual"))
        for bad in ["", "192.0.2", "192.0.2.300", "desk:0", "desk:99999", "a b", "desk/x", "https://desk", "desk..local", "1:2:3"] {
            XCTAssertNil(TypedAddress.parse(bad), bad)
        }
    }

    func testAnAdvertisementWithoutIDIsLeftOut() {
        XCTAssertNil(DiscoveredPlayer(service: "Desk", type: "t", domain: "d", txt: ["v": "1"]))
        XCTAssertEqual(DiscoveredPlayer(service: "Desk", type: "t", domain: "d", txt: ["id": "p1", "platform": "macos"])?.platform, "macos")
    }

    func testTheExpectedPlayerWinsEvenWhenAnotherAnswersFirst() async throws {
        let first = first
        let transport = ScriptedTransport { _, endpoint in
            if endpoint == first { return json(infoJSON(id: "stranger", paired: false)) }
            try await Task.sleep(for: .milliseconds(50))
            return json(infoJSON(paired: false))
        }
        let winner = try await PlayerRace.run([first, second], expected: "p1", name: "Desk", transport: transport)
        XCTAssertEqual(winner.endpoint, second)
        XCTAssertTrue(transport.requests.allSatisfy { $0.request.token == nil }, "the race must not send a token")
    }

    func testAHangingAddressDoesNotDelayTheWinner() async throws {
        let first = first
        let transport = ScriptedTransport { _, endpoint in
            if endpoint == first { try await Task.sleep(for: .seconds(30)) }
            return json(infoJSON(paired: false))
        }
        let begin = Date()
        _ = try await PlayerRace.run([first, second], expected: "p1", name: "Desk", transport: transport)
        XCTAssertLessThan(Date().timeIntervalSince(begin), 5)
    }

    func testTheMostTellingFailureIsReported() async {
        let first = first
        let transport = ScriptedTransport { _, endpoint in throw endpoint == first ? ConnectionFailure.timedOut : .refused }
        do {
            _ = try await PlayerRace.run([first, second], expected: "p1", name: "Desk", transport: transport)
            XCTFail("expected a failure")
        } catch { XCTAssertEqual(error as? RemoteProblem, .notListening("Desk")) }
    }

    func testANewerProtocolAsksForAnUpdate() async {
        let transport = ScriptedTransport { _, _ in json(infoJSON(paired: false, protocolVersion: 2)) }
        do {
            _ = try await PlayerRace.run([first], expected: "p1", name: "Desk", transport: transport)
            XCTFail("expected a failure")
        } catch { XCTAssertEqual(error as? RemoteProblem, .updateNeeded("Desk")) }
    }

    func testReportedAddressesReplaceOldOnesButTypedOnesStay() {
        let known = RememberedPlayer(id: "p1", name: "Old", addresses: [
            PlayerAddress(host: "192.0.2.1", port: 1, kind: "lan"), PlayerAddress(host: "desk.example", port: 5, kind: "manual")])
        let info = PlayerInfo(id: "p1", name: "Desk", addresses: [PlayerAddress(host: "192.0.2.2", port: 9, kind: "lan")])
        let updated = known.updated(from: info, answeredAt: PlayerAddress(host: "192.0.2.2", port: 9))
        XCTAssertEqual(updated.addresses.map(\.host), ["192.0.2.2", "desk.example"])
        XCTAssertEqual(updated.name, "Desk")
    }

    func testReconnectWaitsGrowThenStayAndReset() {
        var schedule = ReconnectSchedule()
        XCTAssertEqual((0..<7).map { _ in schedule.next() }, [1, 2, 3, 5, 10, 10, 10])
        schedule.reset()
        XCTAssertEqual(schedule.next(), 1)
    }

    func testMemoryKeepsPlayersAndForgetsTheChosenOne() {
        let defaults = freshDefaults()
        let memory = PlayerMemory(defaults: defaults)
        memory.save(RememberedPlayer(id: "a", name: "A"))
        memory.save(RememberedPlayer(id: "b", name: "B"))
        memory.save(RememberedPlayer(id: "a", name: "A2"))
        memory.chosenID = "a"
        XCTAssertEqual(PlayerMemory(defaults: defaults).players.map(\.name), ["A2", "B"])
        XCTAssertEqual(memory.clientID, PlayerMemory(defaults: defaults).clientID)
        memory.forget("a")
        XCTAssertEqual(memory.players.map(\.id), ["b"])
        XCTAssertNil(memory.chosenID)
    }
}
