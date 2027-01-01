import XCTest
@testable import RemoteKit

final class SeekingTests: XCTestCase {
    /// 2:28:16 on an iPhone 17.
    private func pad(at position: Double = 4360) -> SeekPad {
        SeekPad(position: position, duration: 8896, width: 354, x: 100, y: 500)
    }

    func testTwoSwipesCrossAFilmAndTheSlowestStopsOnASecond() {
        let speeds = SeekPad.speeds(duration: 8896, width: 354)
        XCTAssertEqual(speeds.count, 4)
        XCTAssertEqual(speeds[0] * 354 * 2, 8896, accuracy: 0.01)
        XCTAssertEqual(speeds[3], 0.08, accuracy: 0.0001)
        XCTAssertEqual(speeds, speeds.sorted(by: >))
        XCTAssertEqual(SeekPad.speeds(duration: 1320, width: 354).count, 4, "an episode")
        XCTAssertEqual(SeekPad.speeds(duration: 30, width: 354), [30.0 / 708], "a clip has one speed")
    }

    func testAHigherFingerIsSlowerAndTheChangeItselfMovesNothing() {
        var pad = pad()
        pad.move(x: 110, y: 500, time: 1)
        XCTAssertEqual(pad.target, 4360 + 10 * pad.speeds[0], accuracy: 0.01)
        let chosen = pad.target
        for (up, speed) in [(40.0, 0), (46, 1), (92, 2), (138, 3), (135, 3), (125, 2), (0, 0)] {
            pad.move(x: 110, y: 500 - up, time: 1)
            XCTAssertEqual(pad.speed, speed, "\(up) points up")
        }
        XCTAssertEqual(pad.target, chosen)
        pad.move(x: 110, y: 350, time: 1)
        pad.move(x: 135, y: 350, time: 1)
        XCTAssertEqual(pad.target, chosen + 2, accuracy: 0.01, "25 points are two seconds")
    }

    func testTheSpeedsCountFromTheLowestPlaceOfTheFinger() {
        var pad = pad()
        pad.move(x: 100, y: 560, time: 1)
        pad.move(x: 100, y: 510, time: 1)
        XCTAssertEqual(pad.speed, 1)
    }

    func testStaysInsideTheFilm() {
        var pad = pad(at: 20)
        pad.move(x: 0, y: 500, time: 1)
        XCTAssertEqual(pad.target, 0)
        pad.move(x: 2000, y: 500, time: 2)
        XCTAssertEqual(pad.target, 8895)
    }

    func testARollOfTheLiftedFingerDoesNotCount() {
        var pad = pad()
        pad.move(x: 110, y: 500, time: 1)
        let chosen = pad.target
        pad.move(x: 112, y: 500, time: 1.5)
        pad.lift(time: 1.52)
        XCTAssertEqual(pad.target, chosen)
    }

    func testAMovementUpToTheLiftCounts() {
        var pad = pad()
        pad.move(x: 110, y: 500, time: 1)
        pad.move(x: 140, y: 500, time: 1.05)
        let chosen = pad.target
        pad.lift(time: 1.06)
        XCTAssertEqual(pad.target, chosen)
    }

    @MainActor
    func testEndsInOneSeekAndOneWayBack() {
        let draft = SeekDraft()
        XCTAssertNil(draft.finish(at: 10))
        draft.choose(99.6)
        XCTAssertEqual(draft.finish(at: 10.4), 100)
        XCTAssertNil(draft.target)
        XCTAssertNil(draft.finish(at: 10.4), "a second end sends nothing")
        XCTAssertEqual(draft.takeOrigin(), 10.4)
        XCTAssertNil(draft.takeOrigin())
        draft.choose(50)
        XCTAssertNil(draft.finish(at: 50.3), "the same place is no seek")
        draft.choose(70)
        draft.cancel()
        XCTAssertNil(draft.finish(at: 50))
        XCTAssertNil(draft.origin)
    }

    func testTheRulerHasRoomForItsMarks() {
        for scale in SeekPad.speeds(duration: 8896, width: 354) + [0.04, 250] {
            let (mark, label) = (SeekRuler.mark(scale), SeekRuler.label(scale))
            XCTAssertGreaterThanOrEqual(label, mark)
            if scale < 100 { XCTAssertGreaterThanOrEqual(mark / scale, 8) }
            XCTAssertEqual(label.truncatingRemainder(dividingBy: mark), 0, "a name needs a mark at \(scale)")
        }
        XCTAssertEqual(SeekRuler.mark(0.08), 1)
    }

    func testWords() {
        XCTAssertEqual(TimeText.jump(1285), "+21:25")
        XCTAssertEqual(TimeText.jump(-10), "−0:10")
        XCTAssertEqual([28.3, 180, 3600, 4448].map(TimeText.span), ["28 s", "3 min", "1 h", "1 h 14 min"])
    }
}
