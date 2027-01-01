import XCTest
@testable import RemoteKit

/// An Apple TV with the account of the household, which a phone can bring another one to.
private final class FakePlayer: UserCalls, @unchecked Sendable {
    var list = [PlayerUser(id: "house", name: "House", household: true, current: true)]
    var asked: [String] = []
    /// So often the server has not told it yet.
    var lateness = 0
    var changes = true
    var approved = false

    func users() async throws -> PlayerUsers { PlayerUsers(server: "https://example.org", users: list) }
    func approve(code: String) async throws { asked.append("approve") }
    func join() async throws -> String { asked.append("join"); return "123456" }
    func finishJoin() async throws {
        asked.append("finish")
        guard approved, lateness == 0 else {
            lateness -= 1
            throw PlayerFault(status: 409, code: "not_approved", message: "")
        }
        list.append(PlayerUser(id: "ada", name: "Ada"))
    }
    func use(_ user: String) async throws {
        asked.append("use \(user)")
        guard changes else { return }
        for index in list.indices { list[index].current = list[index].id == user }
    }
}

@MainActor
final class PlayerUsersTests: XCTestCase {
    private let player = FakePlayer()
    private var codes: [String] = []

    private func open(_ user: String, approves: Bool = true, valid: () -> Bool = { true }) async throws {
        try await UserVisit.open(user, on: player, valid: valid, approve: { code in
            codes.append(code)
            player.approved = approves
            return approves
        }, wait: {})
    }

    func testAnAccountThatThePlayerDoesNotHaveIsBroughtOnce() async throws {
        player.lateness = 2
        try await open("ada")
        XCTAssertEqual(codes, ["123456"])
        XCTAssertEqual(player.asked, ["join", "finish", "finish", "finish", "use ada"])
        player.asked = []
        try await open("ada")
        XCTAssertEqual(player.asked, [], "it is there and open")
        try await open("house")
        try await open("ada")
        XCTAssertEqual(player.asked, ["use house", "use ada"])
        XCTAssertEqual(codes.count, 1)
    }

    func testARefusalOrSilenceIsSaidAndNothingIsOpened() async {
        do { try await open("ada", approves: false); XCTFail("it was refused") } catch { XCTAssertEqual(error as? UserVisit.Failure, .refused) }
        XCTAssertEqual(player.asked, ["join"])
        player.changes = false
        do { try await open("ada"); XCTFail("it stayed as it was") } catch { XCTAssertEqual(error as? UserVisit.Failure, .silent) }
    }

    /// The film was given up, or somebody else is signed in on the phone by now.
    func testWhatIsGivenUpGoesNoFurther() async {
        var asks = 0
        do {
            try await open("ada", valid: { asks += 1; return asks < 2 })
            XCTFail("it was given up")
        } catch { XCTAssertTrue(error is CancellationError) }
        XCTAssertEqual(codes, [], "no code is approved for it")
    }

    func testTheHouseholdIsOfferedToAPhoneThatDoesNotHaveIt() {
        let users = PlayerUsers(server: "https://example.org", users: player.list + [PlayerUser(id: "ada", name: "Ada")])
        XCTAssertEqual(users.offered(known: ["ada"])?.id, "house")
        XCTAssertNil(users.offered(known: ["house"]))
        XCTAssertNil(PlayerUsers(users: player.list).offered(known: []), "without a server there is nothing to sign in to")
    }

    func testTheListOfThePlayerIsRead() throws {
        let text = #"{"server":"https://example.org","users":[{"id":"a","name":"Ada","household":true,"current":false}],"busy":true}"#
        let users = try JSONDecoder().decode(PlayerUsers.self, from: Data(text.utf8))
        XCTAssertEqual(users, PlayerUsers(server: "https://example.org", users: [PlayerUser(id: "a", name: "Ada", household: true)], busy: true))
    }
}
