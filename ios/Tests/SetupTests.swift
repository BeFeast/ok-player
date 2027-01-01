import XCTest
@testable import RemoteKit

/// What a launch may ask for. Pairing itself is in PairingTests.
final class SetupTests: XCTestCase {
    @MainActor func testALaunchWithoutTheVariablesAsksForNothing() {
        XCTAssertNil(RemoteSetup(environment: [:]))
        XCTAssertNil(RemoteSetup(environment: ["OKP_PAIR_ADDRESS": "not an address", "OKP_REMOTE_CHECK": "stop"]))
        XCTAssertEqual(RemoteSetup(environment: ["OKP_PAIR_ADDRESS": "192.0.2.10:1"])?.address?.port, 1)
        XCTAssertEqual(RemoteSetup(environment: ["OKP_REMOTE_CHECK": "pause"])?.check, .pause)
    }

    @MainActor func testTheCheckSendsOneCommandAndSaysWhatCameBack() async {
        var sent: [PlayerAction] = [], lines: [String] = []
        for error in [ConnectionFailure.refused, PlayerFault(status: 409, code: "nothing_open", message: "")] as [Error] {
            await RemoteSetup.run(.pause, report: { lines.append($0) }) { command in
                sent.append(command.action)
                throw error
            }
        }
        XCTAssertEqual(sent, [.pause, .pause])
        XCTAssertEqual(lines, ["pause: no answer", "pause: refused, nothing_open"])
    }
}
