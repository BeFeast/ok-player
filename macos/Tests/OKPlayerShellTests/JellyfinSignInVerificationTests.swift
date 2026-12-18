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
        // The queued release passes through AppKit's screen-to-window conversion.
        // Order the transparent window before creating either event so it has
        // the same coordinate space as the direct press, even away from (0, 0).
        window.alphaValue = 0
        window.orderFront(nil)
        window.displayIfNeeded()
        XCTAssertGreaterThan(window.windowNumber, 0)
        let point = CGPoint(x: 145, y: 77)
        try VerifyRun.clickJellyfinSignInLink(in: window, at: point)
        let press = try XCTUnwrap(window.press)
        let release = try XCTUnwrap(window.trackedRelease)
        XCTAssertEqual(press.type, .leftMouseDown)
        XCTAssertEqual(release.type, .leftMouseUp)
        for event in [press, release] {
            XCTAssertEqual(event.windowNumber, window.windowNumber)
            XCTAssertEqual(event.locationInWindow, point, "Unexpected \(event.type) position for frame \(window.frame)")
            XCTAssertEqual(event.clickCount, 1)
            XCTAssertTrue(event.modifierFlags.intersection(.deviceIndependentFlagsMask).isEmpty)
        }
        XCTAssertGreaterThanOrEqual(release.timestamp, press.timestamp)
    }
}

private final class SignInTrackingWindow: NSWindow {
    var press: NSEvent?
    var trackedRelease: NSEvent?

    override func sendEvent(_ event: NSEvent) {
        guard event.type == .leftMouseDown else {
            super.sendEvent(event)
            return
        }
        press = event
        // Bound the nested wait so a synchronous down/up loop fails without hanging XCTest.
        trackedRelease = NSApp.nextEvent(matching: .leftMouseUp, until: Date(timeIntervalSinceNow: 0.25),
                                         inMode: .eventTracking, dequeue: true)
    }
}
