import XCTest
@testable import OKPlayerShell

/// The video's display link ticks on a thread of its own, so the frame path never
/// waits for the main thread (#1000).
final class DisplayLinkThreadTests: XCTestCase {
    func testBlocksRunOffTheMainThreadInPostingOrderWhileMainIsBlocked() {
        let thread = DisplayLinkThread()
        defer { thread.stop() }
        let done = DispatchSemaphore(value: 0)
        let lock = NSLock()
        var order: [Int] = []
        var onMain = false
        for index in 0..<50 {
            thread.perform {
                lock.lock()
                order.append(index)
                onMain = onMain || Thread.isMainThread
                lock.unlock()
                if index == 49 { done.signal() }
            }
        }
        // The main thread stays blocked for the whole wait, as it is while
        // Statistics reads libmpv.
        XCTAssertEqual(done.wait(timeout: .now() + 2), .success)
        lock.lock()
        defer { lock.unlock() }
        XCTAssertEqual(order, Array(0..<50))
        XCTAssertFalse(onMain)
    }

    func testResumeBeforeAttachAndAfterStopIsHarmless() {
        let thread = DisplayLinkThread()
        thread.resume()
        thread.stop()
        thread.resume()
        let done = DispatchSemaphore(value: 0)
        let other = DisplayLinkThread()
        other.perform { done.signal() }
        XCTAssertEqual(done.wait(timeout: .now() + 2), .success)
        other.stop()
    }
}
