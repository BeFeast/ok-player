import XCTest
@testable import OKPlayerShell

final class PictureSearchTests: XCTestCase {
    func testLocalSearchKeepsTheTimeBoundaryAndTheReferenceOutOfMatches() throws {
        let times = try PictureScanner.times(through: 600, recent: true)
        XCTAssertEqual(times.first, 599.5)
        XCTAssertEqual(times.last, 480.5)
        XCTAssertEqual(try PictureScanner.times(through: 0, recent: false), [])
        let frames = [
            PictureObservation(time: 1, text: "Platform 4", labels: "train", distance: 0.4),
            PictureObservation(time: 8, text: "Platform 6", labels: "bus", distance: 0),
            PictureObservation(time: 15, text: "Platform 4", labels: "train", distance: 0.1),
        ]
        XCTAssertEqual(PictureQuery(through: 9, query: "TRAIN 4", similar: false, frames: frames).results(), [0])
        XCTAssertEqual(PictureQuery(through: 9, query: "", similar: true, frames: frames).results(), [0])
    }

    @MainActor
    func testVisionReadsLocalDepartureBoardWithoutReturningFutureFrames() async throws {
        guard let path = ProcessInfo.processInfo.environment["OKP_PICTURE_TEST_MOVIE"] else {
            throw XCTSkip("Requires the local synthetic Midnight movie")
        }
        var observations: [PictureObservation] = []
        try await PictureScanner.scan(file: URL(fileURLWithPath: path), through: 9, recent: true) { frame, _, _ in
            if let frame { observations.append(frame.observation) }
        }
        XCTAssertTrue(observations.allSatisfy { $0.time <= 9 })
        let matches = PictureQuery(through: 9, query: "station", similar: false, frames: observations).results()
        let first = try XCTUnwrap(matches.first)
        XCTAssertTrue((4..<8).contains(observations[first].time))
        XCTAssertFalse(observations.contains { $0.text.lowercased().contains("harbor") })
    }
}
