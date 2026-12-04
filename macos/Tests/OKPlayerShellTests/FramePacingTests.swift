import XCTest
@testable import OKPlayerShell

/// The video layer's pacing: libmpv's callback leads to one update on the render
/// queue, which draws a due frame in the same turn, and the shell's redraws share
/// one queued draw. No step waits for the main thread or a display-link tick
/// (#1000).
final class FramePacingTests: XCTestCase {
    func testCallbacksBeforeTheUpdateRunsShareOneUpdate() {
        var pacing = FramePacing()
        XCTAssertTrue(pacing.updateRequested())
        XCTAssertFalse(pacing.updateRequested())
        XCTAssertFalse(pacing.updateRequested())
        pacing.updateStarted()
        XCTAssertTrue(pacing.updateRequested(), "a callback during the update schedules the next one")
    }

    func testRedrawRequestsBeforeTheRedrawRunsShareOneRedraw() {
        var pacing = FramePacing()
        XCTAssertTrue(pacing.redrawRequested())
        XCTAssertFalse(pacing.redrawRequested(), "a live resize queues one redraw, not one per size")
        pacing.redrawStarted()
        XCTAssertTrue(pacing.redrawRequested(), "a request during the redraw schedules the next one")
    }

    func testThePacerIsIdleOnlyWithNothingQueued() {
        var pacing = FramePacing()
        XCTAssertTrue(pacing.isIdle)
        _ = pacing.updateRequested()
        XCTAssertFalse(pacing.isIdle)
        pacing.updateStarted()
        XCTAssertTrue(pacing.isIdle)
        _ = pacing.redrawRequested()
        XCTAssertFalse(pacing.isIdle)
        pacing.redrawStarted()
        XCTAssertTrue(pacing.isIdle)
    }

    /// A due frame is drawn and its swap reported on the render queue while the
    /// main thread is blocked: the layer's frame path never waits for it.
    @MainActor
    func testADueFrameIsDrawnWhileTheMainThreadIsBlocked() throws {
        guard let surface = GLSurface.make() else { throw XCTSkip("No OpenGL pixel format on this host") }
        let layer = VideoLayer(surface: surface)
        layer.bounds = CGRect(x: 0, y: 0, width: 64, height: 36)
        let drawn = DispatchSemaphore(value: 0)
        // The render queue is serial: work queued behind a redraw runs after it.
        layer.scheduleRedraw()
        layer.renderQueue.async { drawn.signal() }
        // The main thread stays blocked for the whole wait.
        XCTAssertEqual(drawn.wait(timeout: .now() + 2), .success,
                       "the render queue finished without the main thread")
        XCTAssertTrue(layer.pacer.with { $0.isIdle })
    }
}
