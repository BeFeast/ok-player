import XCTest
@testable import RemoteKit

/// The documents, without a connection.
final class TrackDocumentTests: XCTestCase {
    private func state(_ tracks: String) throws -> PlayerState {
        let text = #"{"status":"paused","item":{"title":"Film"},"position":10,"tracks":\#(tracks)}"#
        return try JSONDecoder().decode(PlayerState.self, from: Data(text.utf8))
    }

    func testTheListsOfThePlayerAreRead() throws {
        let tracks = try XCTUnwrap(state(#"{"audio":[{"id":"a1","name":"Russian"},{"id":"a2","name":"English"}],"#
            + #""subtitles":[{"id":"s0","name":"Off"}],"audio_on":"a1","subtitles_on":"s0","pending":"a2","note":"None","problem":"No."}"#).tracks)
        XCTAssertEqual(tracks.audioList, PlayerTracks.List(rows: tracks.audio, on: "a1", pending: "a2", note: nil))
        XCTAssertEqual(tracks.audioList.current, "Russian", "what is on, not what was chosen")
        XCTAssertEqual(tracks.subtitleList, PlayerTracks.List(rows: tracks.subtitles, on: "s0", pending: nil, note: "None"))
        XCTAssertEqual(tracks.problem, "No.")
    }

    func testAStateWithoutListsOrWithStrangeOnesIsStillAState() throws {
        for strange in ["null", "3", #"{"audio":[{"id":1}]}"#] {
            let state = try state(strange)
            XCTAssertNil(state.tracks, strange)
            XCTAssertEqual(state.position, 10)
        }
        let old = try JSONDecoder().decode(PlayerState.self, from: Data(#"{"status":"idle"}"#.utf8))
        XCTAssertNil(old.tracks)
        XCTAssertNil(try state("{}").tracks?.audioList.current)
    }

    func testTheCommandNamesTheRow() throws {
        let sent = try JSONSerialization.jsonObject(with: JSONEncoder().encode(PlayerCommand(.track("a2"), id: "c"))) as? [String: String]
        XCTAssertEqual(sent, ["id": "c", "action": "track", "value": "a2"])
    }
}

/// The sounds and the subtitles of what plays on the other player.
@MainActor
final class TrackTests: XCTestCase {
    private nonisolated static let lists = #"{"audio":[{"id":"a1","name":"Russian"},{"id":"a2","name":"English"}],"#
        + #""subtitles":[{"id":"s0","name":"Off"},{"id":"s1","name":"Hebrew · עברית"}],"audio_on":"a1","subtitles_on":"s0","#
        + #""pending":PENDING,"note":"1 more is pictures","problem":null}"#

    private nonisolated static func state(pending: String? = nil, tracks: String = lists) -> String {
        let tracks = tracks.replacingOccurrences(of: "PENDING", with: pending.map { "\"\($0)\"" } ?? "null")
        return String(stateJSON().dropLast()) + #","tracks":\#(tracks)}"#
    }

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

    func testBothListsSayWhatIsOn() async throws {
        let (link, _) = await link(#"["play","tracks"]"#) { _ in Self.state() }
        defer { link.suspend() }
        let tracks = try XCTUnwrap(link.tracks)
        XCTAssertEqual(tracks.audioList.current, "Russian")
        XCTAssertEqual(tracks.subtitleList.rows.map(\.name), ["Off", "Hebrew · עברית"])
        XCTAssertEqual(tracks.subtitleList.current, "Off")
        XCTAssertEqual(tracks.subtitleList.note, "1 more is pictures")
        XCTAssertNil(tracks.audioList.note)
    }

    func testAnOlderPlayerHasNoLists() async {
        for capabilities in [nil, #"["play","transport"]"#] {
            let (old, _) = await link(capabilities) { _ in stateJSON() }
            XCTAssertNil(old.tracks)
            XCTAssertNotNil(old.state)
            old.suspend()
            // Nor one that has them in the state by mistake.
            let (odd, _) = await link(capabilities) { _ in Self.state() }
            XCTAssertNil(odd.tracks)
            odd.suspend()
        }
    }

    func testListsThatCannotBeReadLeaveTheOtherControls() async {
        for broken in ["3", #"{"audio":[{"id":1}]}"#, "null"] {
            let (link, _) = await link(#"["tracks"]"#) { _ in Self.state(tracks: broken) }
            XCTAssertNil(link.tracks, broken)
            XCTAssertEqual(link.state?.position, 10, broken)
            link.suspend()
        }
    }

    func testATapSendsTheIdAndMarksNothingBeforeThePlayerDoes() async throws {
        let (link, transport) = await link(#"["tracks"]"#) { Self.state(pending: $0.target == "/v1/command" ? "a2" : nil) }
        defer { link.suspend() }
        link.send(.track("a2"))
        XCTAssertEqual(link.tracks?.audioOn, "a1")
        let answered = await eventually { link.tracks?.pending == "a2" }
        XCTAssertTrue(answered)
        XCTAssertEqual(link.tracks?.audioList.current, "Russian", "what is on, not what was tapped")
        XCTAssertEqual(link.tracks?.audioList.pending, "a2")
        XCTAssertNil(link.tracks?.subtitleList.pending)
        let body = try XCTUnwrap(transport.requests.last { $0.request.target == "/v1/command" }?.request.body)
        let sent = try XCTUnwrap(JSONSerialization.jsonObject(with: body) as? [String: String])
        XCTAssertEqual(sent["action"], "track")
        XCTAssertEqual(sent["value"], "a2")
    }

    func testNothingPlaysAndNothingIsOffered() async {
        let (link, _) = await link(#"["tracks"]"#) { _ in #"{"status":"idle","item":null,"tracks":\#(Self.lists.replacingOccurrences(of: "PENDING", with: "null"))}"# }
        XCTAssertNil(link.tracks)
        link.suspend()
    }
}
