import Foundation

/// When the video layer serves libmpv and when it draws, as plain state.
///
/// libmpv's update callback asks for an update on the render queue. The update
/// serves libmpv (advanced control may be waiting for it) and says whether a new
/// frame is due; a due frame is drawn right there, on the render queue, in the
/// same turn. libmpv paces it: drawing a new frame blocks until the frame's
/// target time, and its video output waits for the swap the layer reports after
/// the flush. So a paused or idle player, whose libmpv announces no frames, draws
/// nothing.
///
/// Nothing on the way from libmpv's callback to the swap touches the main
/// thread. libmpv counts a frame as dropped when its predecessor's swap comes
/// later than the frame's end time, so with a 60 fps video a main thread busy
/// for 30 ms (the Statistics panel reading libmpv, a layout pass) would cost
/// frames if a frame had to wait for it (#1000).
///
/// The shell's own redraws (a resize, a new backing scale) are drawn on the
/// render queue too; requests made while one is queued share it.
struct FramePacing {
    private(set) var updateScheduled = false
    private(set) var redrawScheduled = false

    /// No update and no redraw is waiting for the render queue.
    var isIdle: Bool { !updateScheduled && !redrawScheduled }

    /// libmpv's update callback fired. True when an update has to be scheduled on
    /// the render queue; callbacks before it runs share that update.
    mutating func updateRequested() -> Bool {
        guard !updateScheduled else { return false }
        updateScheduled = true
        return true
    }

    /// The render queue starts serving the update. A callback from now on
    /// schedules another one.
    mutating func updateStarted() {
        updateScheduled = false
    }

    /// The shell wants the current frame drawn again, at a new size for instance.
    /// True when a redraw has to be scheduled on the render queue; requests before
    /// it runs share that redraw.
    mutating func redrawRequested() -> Bool {
        guard !redrawScheduled else { return false }
        redrawScheduled = true
        return true
    }

    /// The render queue starts the redraw. A request from now on schedules
    /// another one.
    mutating func redrawStarted() {
        redrawScheduled = false
    }
}

/// `FramePacing` shared between libmpv's callback thread, the render queue and the
/// main thread.
final class FramePacer {
    private let lock = NSLock()
    private var pacing = FramePacing()

    func with<Value>(_ body: (inout FramePacing) -> Value) -> Value {
        lock.lock()
        defer { lock.unlock() }
        return body(&pacing)
    }
}
