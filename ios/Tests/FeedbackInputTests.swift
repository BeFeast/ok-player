@testable import RemoteKit
import XCTest

final class FeedbackInputTests: XCTestCase {
    func testEveryChangeOfTheFormWouldBeLost() {
        let opened = FeedbackInput(text: "It stops.", kind: "bug", name: "Ada", picture: 1)
        XCTAssertEqual(opened, FeedbackInput(text: "It stops.", kind: "bug", name: "Ada", picture: 1))
        let changes: [(inout FeedbackInput<String, Int>) -> Void] = [
            { $0.text = "It stops again." }, { $0.kind = "feature" }, { $0.name = "" }, { $0.picture = nil }, { $0.picture = 2 },
            { $0.includesDiagnostics = false },
        ]
        for change in changes {
            var input = opened
            change(&input)
            XCTAssertNotEqual(input, opened)
        }
    }

    func testOnlyTheLastChosenPictureIsTaken() {
        var load = PictureLoad()
        let first = load.begin()
        let second = load.begin()
        XCTAssertFalse(load.end(first), "another one was chosen")
        XCTAssertTrue(load.isLoading)
        XCTAssertTrue(load.end(second))
        XCTAssertFalse(load.isLoading)
        XCTAssertFalse(load.end(second), "only once")

        let third = load.begin()
        load.forget()
        XCTAssertFalse(load.isLoading)
        XCTAssertFalse(load.end(third), "it was removed, or the report is on its way")
    }
}
