import AppKit
import XCTest
@testable import OKPlayerShell

final class PlayerWindowFrameTests: XCTestCase {
    private let suite = "PlayerWindowFrameTests.\(UUID().uuidString)"
    private let area = CGRect(x: 0, y: 30, width: 1200, height: 830)
    private let minimum = CGSize(width: 440, height: 280)
    private let chosen = CGRect(x: 120, y: 130, width: 760, height: 460)
    private var defaults: UserDefaults!

    override func setUpWithError() throws {
        _ = NSApplication.shared
        defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
    }

    override func tearDown() {
        defaults?.removePersistentDomain(forName: suite)
    }

    private func controller() -> PlayerWindowController {
        let controller = PlayerWindowController(contentRect: CGRect(x: 0, y: 0, width: 960, height: 580))
        controller.window.isReleasedWhenClosed = false
        controller.window.minSize = minimum
        controller.verificationWorkArea = area
        controller.placeWindow(using: defaults)
        return controller
    }

    func testRelaunchRestoresManualSizeAndIdleMoveWithoutRecordingAnAutomaticFit() throws {
        let first = controller()
        first.window.setFrame(chosen, display: false)
        first.windowDidEndLiveResize()
        first.window.setFrameOrigin(CGPoint(x: 180, y: 150))
        let moved = first.window.frame
        first.saveIdleWindowFrame(privateSession: false)
        first.window.close()

        defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        let second = controller()
        XCTAssertEqual(second.window.frame, moved)
        second.sessionChanged(SessionSnapshot(status: .playing, source: MediaSource(kind: .local, location: "film.mp4")))
        second.window.setFrame(CGRect(x: 100, y: 110, width: 640, height: 360), display: false)
        second.saveIdleWindowFrame(privateSession: false)
        second.window.close()

        let third = controller()
        XCTAssertEqual(third.window.frame, moved)
        third.window.close()
    }

    func testClosingVideoBeforeQuitDoesNotUndoTheLastManualResize() {
        let player = controller()
        defer { player.window.close() }
        let home = player.window.frame
        player.sessionChanged(SessionSnapshot(status: .playing, source: MediaSource(kind: .local, location: "film.mp4"),
                                               video: VideoGeometry(width: 1920, height: 1080, displayAspect: 16 / 9)))
        player.window.setFrame(chosen, display: false)
        player.windowDidEndLiveResize()
        player.sessionChanged(SessionSnapshot())
        XCTAssertEqual(player.window.frame, home)
        player.saveIdleWindowFrame(privateSession: false)
        let reopened = controller()
        XCTAssertEqual(reopened.window.frame, chosen)
        reopened.window.close()

        player.window.setFrame(home, display: false)
        player.windowDidEndLiveResize()
        player.window.setFrameOrigin(CGPoint(x: 40, y: 60))
        player.saveIdleWindowFrame(privateSession: false)
        let afterHomeResize = controller()
        XCTAssertEqual(afterHomeResize.window.frame, player.window.frame)
        afterHomeResize.window.close()
    }

    func testTransientPresentationsAndPrivateResizeDoNotReplaceNormalSize() {
        let player = controller()
        defer { player.window.close() }
        player.window.setFrame(chosen, display: false)
        player.windowDidEndLiveResize()
        player.window.setFrame(CGRect(x: 90, y: 100, width: 540, height: 340), display: false)
        player.windowDidEndLiveResize(privateSession: true)
        player.saveIdleWindowFrame(privateSession: true)
        player.window.isCompactMusic = true
        player.windowDidEndLiveResize()
        player.saveIdleWindowFrame(privateSession: false)
        player.window.isCompactMusic = false
        player.window.isMiniPlayer = true
        player.windowDidEndLiveResize()
        player.saveIdleWindowFrame(privateSession: false)
        player.window.isMiniPlayer = false
        NotificationCenter.default.post(name: NSWindow.willEnterFullScreenNotification, object: player.window)
        player.windowDidEndLiveResize()
        player.saveIdleWindowFrame(privateSession: false)

        let reopened = controller()
        XCTAssertEqual(reopened.window.frame, chosen)
        reopened.window.close()
    }

    func testPrivateResizeCannotBeSavedByQuittingAfterPrivateIsTurnedOff() {
        let player = controller()
        defer { player.window.close() }
        player.window.setFrame(chosen, display: false)
        player.windowDidEndLiveResize()
        player.window.setFrame(CGRect(x: 90, y: 100, width: 540, height: 340), display: false)
        player.windowDidEndLiveResize(privateSession: true)
        player.saveIdleWindowFrame(privateSession: false)
        let afterPrivate = controller()
        XCTAssertEqual(afterPrivate.window.frame, chosen)
        afterPrivate.window.close()

        // An ordinary playback round trip must not make the old private
        // idle frame eligible for saving, even if the movie was resized.
        player.sessionChanged(SessionSnapshot(status: .playing, source: MediaSource(kind: .local, location: "film.mp4")))
        let movie = CGRect(x: 120, y: 140, width: 800, height: 450)
        player.window.setFrame(movie, display: false)
        player.windowDidEndLiveResize()
        player.sessionChanged(SessionSnapshot())
        player.saveIdleWindowFrame(privateSession: false)
        let afterMovie = controller()
        XCTAssertEqual(afterMovie.window.frame, movie)
        afterMovie.window.close()

        player.window.setFrame(CGRect(x: 110, y: 120, width: 690, height: 420), display: false)
        player.windowDidEndLiveResize()
        player.window.setFrameOrigin(CGPoint(x: 170, y: 160))
        player.saveIdleWindowFrame(privateSession: false)
        let afterNormal = controller()
        XCTAssertEqual(afterNormal.window.frame, player.window.frame)
        afterNormal.window.close()
    }

    func testMalformedFrameLimitsAndDetachedDisplay() {
        let secondary = area.offsetBy(dx: -area.width, dy: 0)
        let maximum = CGSize(width: 900, height: 800)
        func restore(_ screens: [CGRect]) -> CGRect? {
            PlayerWindowFrame.restore(from: defaults, minimum: minimum, maximum: maximum,
                                      areas: screens, fallback: area)
        }
        XCTAssertNil(restore([area]))
        defaults.set(Data("invalid".utf8), forKey: PlayerWindowFrame.key)
        XCTAssertNil(restore([area]))
        let left = chosen.offsetBy(dx: -area.width, dy: 0)
        PlayerWindowFrame.save(left, to: defaults)
        XCTAssertEqual(restore([area, secondary]), left)
        XCTAssertEqual(restore([area]), CGRect(x: 220, y: 215, width: 760, height: 460))
        PlayerWindowFrame.save(CGRect(x: 800, y: 510, width: 40, height: 50), to: defaults)
        XCTAssertEqual(restore([area]), CGRect(x: 760, y: 510, width: 440, height: 280))
        PlayerWindowFrame.save(CGRect(x: 100, y: 200, width: 1000, height: 850), to: defaults)
        XCTAssertEqual(restore([area]), CGRect(x: 100, y: 60, width: 900, height: 800))
    }
}
