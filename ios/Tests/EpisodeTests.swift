import XCTest
@testable import RemoteKit

/// The other episodes of a show, and "Skip intro", on an Apple TV (#2052, #2053).
@MainActor
final class EpisodeTests: XCTestCase {
    private nonisolated static let button = "00ff00ff00ff00ff"

    private nonisolated static func state(_ more: String) -> String { String(stateJSON().dropLast()) + "," + more + "}" }

    private nonisolated static let all = state(#""episodes":{"node":"list","current":"e2"},"skip_intro":"\#(button)""#)

    private func link(_ capabilities: String?, state: @escaping @Sendable (HTTPRequest) -> String) async -> (PlayerLink, ScriptedTransport) {
        let transport = ScriptedTransport { request, _ in
            request.target == "/v1/info" ? json(infoJSON(paired: isSigned(request), capabilities: capabilities)) : json(state(request))
        }
        let link = PlayerLink(memory: PlayerMemory(defaults: freshDefaults()), secrets: PlayerSecrets(MemoryItems(tokens: ["p1": "secret"])),
                              transport: transport, sleep: { _ in try await Task.sleep(for: .seconds(60)) })
        link.choose(RememberedPlayer(id: "p1", name: "TV", addresses: [PlayerAddress(host: "192.0.2.10")]))
        let connected = await eventually { link.phase == .connected }
        XCTAssertTrue(connected)
        return (link, transport)
    }

    func testAnOlderPlayerHasNeither() async {
        for capabilities in [nil, #"["play","transport","tracks"]"#] {
            let (old, _) = await link(capabilities) { _ in Self.all }
            XCTAssertNil(old.show)
            XCTAssertNil(old.skipIntro)
            XCTAssertEqual(old.state?.position, 10)
            old.suspend()
        }
    }

    func testEachOneNeedsItsOwnCapability() async {
        let (first, _) = await link(#"["episodes"]"#) { _ in Self.all }
        XCTAssertEqual(first.show, PlayingShow(node: "list", current: "e2"))
        XCTAssertNil(first.skipIntro)
        first.suspend()
        let (second, _) = await link(#"["skip_intro"]"#) { _ in Self.all }
        XCTAssertNil(second.show)
        XCTAssertEqual(second.skipIntro, Self.button)
        second.suspend()
    }

    func testAFilmAndADocumentThatCannotBeReadHaveNothingOfIt() async {
        for more in [#""message":null"#, #""episodes":3,"skip_intro":{}"#, #""episodes":{"node":"list"},"skip_intro":null"#] {
            let (link, _) = await link(#"["episodes","skip_intro"]"#) { _ in Self.state(more) }
            XCTAssertNil(link.show, more)
            XCTAssertNil(link.skipIntro, more)
            XCTAssertEqual(link.state?.position, 10, more)
            link.suspend()
        }
    }

    func testAPressNamesTheButtonItWasMeantFor() async throws {
        let (link, transport) = await link(#"["skip_intro"]"#) { $0.target == "/v1/command" ? stateJSON() : Self.all }
        defer { link.suspend() }
        let button = try XCTUnwrap(link.skipIntro)
        link.send(.skipIntro(button))
        let gone = await eventually { link.skipIntro == nil }
        XCTAssertTrue(gone, "as soon as the player says so")
        let body = try XCTUnwrap(transport.requests.last { $0.request.target == "/v1/command" }?.request.body)
        let sent = try XCTUnwrap(JSONSerialization.jsonObject(with: body) as? [String: String])
        XCTAssertEqual([sent["action"], sent["value"]], ["skip_intro", Self.button])
    }

    func testAStepNamesTheEpisodeOnTheScreenAndNothingElseDoes() async throws {
        // The first answer shows the next episode already, and the second tap was made before it.
        let (link, transport) = await link(#"["episodes"]"#) {
            $0.target == "/v1/command" ? Self.state(#""episodes":{"node":"list","current":"e3"}"#) : Self.all
        }
        defer { link.suspend() }
        link.send(.next)
        link.send(.next)
        link.send(.pause)
        func sent() -> [[String: String]] {
            transport.requests.filter { $0.request.target == "/v1/command" }.compactMap {
                $0.request.body.flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: String] }
            }
        }
        let all = await eventually { sent().count == 3 }
        XCTAssertTrue(all)
        XCTAssertEqual(sent().map { $0["from"] }, ["e2", "e2", nil])
        link.send(.previous)
        let last = await eventually { sent().count == 4 }
        XCTAssertTrue(last)
        XCTAssertEqual(sent().last?["from"], "e3")
    }

    func testAStepOnAPlayerWithoutEpisodesIsAsBefore() async throws {
        let (link, transport) = await link(#"["transport"]"#) { _ in Self.all }
        defer { link.suspend() }
        link.send(.next)
        let sent = await eventually { transport.requests.contains { $0.request.target == "/v1/command" } }
        XCTAssertTrue(sent)
        let body = try XCTUnwrap(transport.requests.last { $0.request.target == "/v1/command" }?.request.body)
        XCTAssertFalse(String(decoding: body, as: UTF8.self).contains("from"))
    }

    func testSeasonsKeepTheirOrderAndSpecialsComeLast() throws {
        let text = #"{"title":"Show","layout":"videos","items":[{"id":"s","type":"video","title":"Extra","season":0},"#
            + #"{"id":"a","type":"video","title":"One","season":1},{"id":"b","type":"video","title":"Two","season":1},"#
            + #"{"id":"t","type":"video","title":"Between","season":0},{"id":"c","type":"video","title":"Three","season":2},"#
            + #"{"id":"d","type":"video","title":"Nowhere"}]}"#
        let page = try JSONDecoder().decode(BrowsePage.self, from: Data(text.utf8))
        let seasons = EpisodeSeason.all(page.items)
        XCTAssertEqual(seasons.map(\.title), ["Season 1", "Season 2", "Episodes", "Specials"])
        XCTAssertEqual(seasons.map { $0.episodes.map(\.id) }, [["a", "b"], ["c"], ["d"], ["s", "t"]])
        XCTAssertEqual(Set(seasons.map(\.id)).count, 4)
    }
}
