import XCTest
@testable import OKPlayerShell

/// #1011: Settings and About open on the player's display, whatever frame the
/// window last had.
final class SettingsPlacementTests: XCTestCase {
    // Two 1920×1080 displays side by side, as on the reporting Mac.
    private let left = CGRect(x: 0, y: 0, width: 1920, height: 1050)
    private let right = CGRect(x: 1920, y: 0, width: 1920, height: 1050)

    func testAFrameSavedOnTheOtherDisplayMovesToThePlayersDisplay() throws {
        let saved = CGRect(x: 760, y: 237, width: 940, height: 730)
        let placed = try XCTUnwrap(SettingsPlacement.frame(for: saved, on: right))
        XCTAssertTrue(right.contains(placed))
        XCTAssertEqual(placed.size, saved.size)
        XCTAssertEqual(placed.midX, right.midX, accuracy: 1)
        XCTAssertEqual(placed.midY, right.midY, accuracy: 1)
    }

    func testAFrameMostlyOnThePlayersDisplayStaysWhereTheUserPutIt() {
        XCTAssertNil(SettingsPlacement.frame(for: CGRect(x: 2100, y: 200, width: 940, height: 730), on: right))
        // Straddling the edge with most of it on the player's display.
        XCTAssertNil(SettingsPlacement.frame(for: CGRect(x: 1700, y: 200, width: 940, height: 730), on: right))
    }

    func testAFrameMostlyOnTheOtherDisplayMoves() {
        XCTAssertNotNil(SettingsPlacement.frame(for: CGRect(x: 1300, y: 200, width: 940, height: 730), on: right))
    }

    func testAFrameOnNoDisplayComesBackAndFitsASmallDisplay() throws {
        let small = CGRect(x: 0, y: 0, width: 800, height: 600)
        let placed = try XCTUnwrap(SettingsPlacement.frame(for: CGRect(x: 5000, y: 5000, width: 940, height: 730),
                                                           on: small))
        XCTAssertEqual(placed, small)
    }
}
