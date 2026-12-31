import XCTest
@testable import OKPlayerShell

final class VideoFrameVisibilityTests: XCTestCase {
    private func snapshot(_ status: Status) -> SessionSnapshot {
        var snapshot = SessionSnapshot()
        snapshot.status = status
        snapshot.presented = true
        snapshot.source = MediaSource(kind: .local, location: "/Users/example/Movies/next.mkv")
        // The geometry of the source before: it lingers until the new one decodes.
        snapshot.video = VideoGeometry(width: 1920, height: 1080, displayAspect: 16.0 / 9.0)
        return snapshot
    }

    func testAnOpeningSourceDoesNotShowThePreviousSourcesFrame() {
        XCTAssertFalse(snapshot(.opening).presentsVideoFrame)
    }

    /// Loaded, its size is known, and libmpv has not shown a frame of it.
    func testALoadedSourceWithoutAFrameDoesNotShowThePreviousSourcesFrame() {
        for status in [Status.playing, .paused] {
            var next = snapshot(status)
            next.presented = false
            XCTAssertFalse(next.presentsVideoFrame)
        }
    }

    /// Repeat opens a short file again and again. The layer that shows it stays, a hidden one waits.
    func testTheNextRoundOfTheSameSourceKeepsTheLayer() {
        for status in [Status.opening, .playing, .paused] {
            var round = snapshot(status)
            round.presented = false
            XCTAssertFalse(round.showsVideoLayer(shownNow: true), "the picture of another source")
            round.pictureKept = true
            XCTAssertTrue(round.showsVideoLayer(shownNow: true))
            XCTAssertFalse(round.showsVideoLayer(shownNow: false))
            round.source = nil
            XCTAssertFalse(round.showsVideoLayer(shownNow: true))
        }
    }

    func testAnOpenThatFailsTakesTheOldFrameAway() {
        for status in [Status.ended, .idle] {
            var failed = snapshot(status)
            (failed.presented, failed.pictureKept) = (false, true)
            XCTAssertFalse(failed.showsVideoLayer(shownNow: true))
        }
    }

    func testPlayingAndPausedSourcesShowTheirFrames() {
        XCTAssertTrue(snapshot(.playing).presentsVideoFrame)
        XCTAssertTrue(snapshot(.paused).presentsVideoFrame)
    }

    func testEndedOrSourcelessSnapshotsShowNoFrame() {
        XCTAssertFalse(snapshot(.ended).presentsVideoFrame)
        var empty = snapshot(.playing)
        empty.source = nil
        XCTAssertFalse(empty.presentsVideoFrame)
        empty = snapshot(.playing)
        empty.video = nil
        XCTAssertFalse(empty.presentsVideoFrame)
    }
}
