import XCTest
@testable import TVSession

final class ReplayPolicyTests: XCTestCase {
    func testEnrollmentAddressMatchesTheCanonicalAddressAfterRelaunch() {
        let account = TVReplayAccount.key(address: " Jellyfin.Example:443/ ", user: "alex")
        XCTAssertEqual(account, "https://jellyfin.example|alex")
        XCTAssertEqual(account, TVReplayAccount.canonical("https://jellyfin.example/|alex"))
        XCTAssertNotEqual(account, TVReplayAccount.canonical("https://jellyfin.example/|another"))
    }

    func testFinishedCopyRestartsButAnOrdinaryPlaceSurvivesSleep() {
        XCTAssertEqual(TVReplayPosition.resume(70, duration: 100), 70)
        XCTAssertEqual(TVReplayPosition.resume(99, duration: 100), 0)
        XCTAssertEqual(TVReplayPosition.resume(1, duration: 2), 1)
        XCTAssertEqual(TVReplayPosition.resume(.infinity, duration: 100), 0)
    }

    func testReturningFromHomeKeepsPlayingOrPausedIntent() {
        XCTAssertTrue(TVReplayResume.shouldPlay(wasPlaying: true, elapsed: .seconds(120), awake: .seconds(120)))
        XCTAssertFalse(TVReplayResume.shouldPlay(wasPlaying: false, elapsed: .seconds(2), awake: .seconds(2)))
        XCTAssertTrue(TVReplayResume.shouldPlay(wasPlaying: true, elapsed: .seconds(2), awake: .milliseconds(1998)))
    }

    func testTimeSpentWithSystemClockSuspendedCountsAsDeviceSleep() {
        XCTAssertFalse(TVReplayResume.shouldPlay(wasPlaying: true, elapsed: .seconds(120), awake: .seconds(2)))
    }
}
