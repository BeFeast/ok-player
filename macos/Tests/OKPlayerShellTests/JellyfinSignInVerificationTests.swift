import AppKit
import XCTest
@testable import OKPlayerShell

final class JellyfinSignInVerificationTests: XCTestCase {
    @MainActor
    func testSignInLinkCanTrackTheReleaseDuringMouseDown() throws {
        _ = NSApplication.shared
        let window = SignInTrackingWindow(contentRect: NSRect(x: 100, y: 100, width: 300, height: 200),
                                          styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.alphaValue = 0
        window.orderFront(nil)
        window.displayIfNeeded()
        XCTAssertGreaterThan(window.windowNumber, 0)
        let point = CGPoint(x: 145, y: 77)
        var postedRelease: NSEvent?
        try VerifyRun.clickJellyfinSignInLink(in: window, at: point) { release in
            window.events.append("postRelease")
            postedRelease = release
            NSApp.postEvent(release, atStart: true)
        }
        let press = try XCTUnwrap(window.press)
        let queuedRelease = try XCTUnwrap(postedRelease)
        let trackedRelease = try XCTUnwrap(window.trackedRelease)
        XCTAssertEqual(window.events, ["postRelease", "sendEvent"])
        XCTAssertEqual(press.type, .leftMouseDown)
        XCTAssertEqual(queuedRelease.type, .leftMouseUp)
        XCTAssertEqual(trackedRelease.type, .leftMouseUp)
        for event in [press, queuedRelease] {
            XCTAssertEqual(event.windowNumber, window.windowNumber)
            XCTAssertEqual(event.locationInWindow, point, "Unexpected \(event.type) position for frame \(window.frame)")
            XCTAssertEqual(event.clickCount, 1)
            XCTAssertTrue(event.modifierFlags.intersection(.deviceIndependentFlagsMask).isEmpty)
        }
        // In headless XCTest the window origin is not mapped in WindowServer,
        // so NSApp.nextEvent shifts trackedRelease.locationInWindow during
        // screen-to-window conversion. Exact coordinates are verified on the
        // queued release above; verify the round-tripped metadata here.
        XCTAssertEqual(trackedRelease.windowNumber, window.windowNumber)
        XCTAssertEqual(trackedRelease.clickCount, 1)
        XCTAssertTrue(trackedRelease.modifierFlags.intersection(.deviceIndependentFlagsMask).isEmpty)
        XCTAssertGreaterThanOrEqual(queuedRelease.timestamp, press.timestamp)
        XCTAssertGreaterThanOrEqual(trackedRelease.timestamp, press.timestamp - 0.001)

        // Also verify the default postRelease path delivers the release to the tracking loop.
        window.events.removeAll()
        window.press = nil
        window.trackedRelease = nil
        try VerifyRun.clickJellyfinSignInLink(in: window, at: point)
        let defaultPress = try XCTUnwrap(window.press)
        let defaultRelease = try XCTUnwrap(window.trackedRelease)
        XCTAssertEqual(defaultPress.type, .leftMouseDown)
        XCTAssertEqual(defaultPress.windowNumber, window.windowNumber)
        XCTAssertEqual(defaultPress.locationInWindow, point)
        XCTAssertEqual(defaultRelease.type, .leftMouseUp)
        XCTAssertEqual(defaultRelease.windowNumber, window.windowNumber)
    }
}

private final class SignInTrackingWindow: NSWindow {
    var events: [String] = []
    var press: NSEvent?
    var trackedRelease: NSEvent?

    override func sendEvent(_ event: NSEvent) {
        guard event.type == .leftMouseDown else {
            super.sendEvent(event)
            return
        }
        events.append("sendEvent")
        press = event
        // Bound the nested wait so a synchronous down/up loop fails without hanging XCTest.
        trackedRelease = NSApp.nextEvent(matching: .leftMouseUp, until: Date(timeIntervalSinceNow: 0.25),
                                         inMode: .eventTracking, dequeue: true)
    }
}
