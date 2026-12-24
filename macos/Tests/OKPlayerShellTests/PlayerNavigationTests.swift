import XCTest
@testable import OKPlayerShell

final class PlayerNavigationTests: XCTestCase {
    func testWindowReturnsToTheListThatOpenedTheMovie() {
        for section in PlayerSection.allCases {
            let window = PlayerNavigation()
            XCTAssertEqual(window.section, .home)
            window.browse(section)
            window.opening()
            XCTAssertNil(window.section)
            window.browse(.library)
            XCTAssertTrue(window.inCorner)
            window.browse(.history)
            window.expand()
            XCTAssertFalse(window.inCorner)
            XCTAssertTrue(window.hasPlayback)
            window.ended()
            XCTAssertFalse(window.hasPlayback)
            XCTAssertEqual(window.section, section)
        }
    }

    func testGuestLeavesNoLibraryOrQueueCallbackWhenTheWindowReturns() {
        let window = PlayerNavigation()
        window.browse(.library)
        window.opening()
        let firstOpen = window.openCount
        window.ended(privateSession: true)
        XCTAssertEqual(window.section, .home)
        XCTAssertFalse(window.inCorner)
        XCTAssertNotEqual(window.openCount, firstOpen)
        window.browse(.history)
        window.opening()
        XCTAssertNotEqual(window.openCount, firstOpen)
    }

    func testNewChoiceReplacesTheReturnDestinationAndFinderLaunchFlag() {
        let window = PlayerNavigation()
        window.finderLaunchPending = true
        window.opening()
        XCTAssertTrue(window.externalLaunch)
        window.browse(.history)
        window.opening()
        XCTAssertFalse(window.externalLaunch)
        window.ended()
        XCTAssertEqual(window.section, .history)
        window.clear()
        XCTAssertEqual(window.section, .home)
    }

    /// Closing the window quits the app, but Settings stops the quit to ask about an
    /// unsaved edit: the window would go away under the question.
    func testTheWindowOfAFinderFileStaysAtTheEndWhileSettingsHoldsAnUnsavedEdit() {
        let window = PlayerNavigation()
        window.opening()
        XCTAssertFalse(window.closesWindowAtEnd(unsavedEdit: false), "opened from the player's own pages")
        window.ended()
        window.finderLaunchPending = true
        window.opening()
        XCTAssertTrue(window.closesWindowAtEnd(unsavedEdit: false))
        XCTAssertFalse(window.closesWindowAtEnd(unsavedEdit: true))
        window.browse(.library)
        XCTAssertFalse(window.closesWindowAtEnd(unsavedEdit: false), "the viewer is on another page")
    }
}
