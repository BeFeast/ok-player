import AppKit
import XCTest
@testable import OKPlayerShell

/// Reproduce browsing Music with a video playing, then hidden behind a song.
final class BrowserResizeTests: XCTestCase {
    @MainActor
    func testVideoCornerYieldsToTheLibrarySizeEvenWhenTheSongHidesIt() throws {
        _ = NSApplication.shared
        let controller = PlayerWindowController(contentRect: CGRect(x: 0, y: 0, width: 1400, height: 900))
        let window = controller.window
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let host = try XCTUnwrap(window.contentView)
        // Let AppKit solve the canvas dimensions at its normal window priority.
        // Directly assigning the view's frame would bypass the competing constraints.
        let root = NSView()
        root.translatesAutoresizingMaskIntoConstraints = false
        host.addSubview(root)
        let width = root.widthAnchor.constraint(equalToConstant: 792)
        let height = root.heightAnchor.constraint(equalToConstant: 842)
        width.priority = .windowSizeStayPut
        height.priority = .windowSizeStayPut
        NSLayoutConstraint.activate([root.leadingAnchor.constraint(equalTo: host.leadingAnchor),
                                     root.bottomAnchor.constraint(equalTo: host.bottomAnchor), width, height])
        let video = NSView()
        video.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(video)
        let full = [video.leadingAnchor.constraint(equalTo: root.leadingAnchor),
                    video.trailingAnchor.constraint(equalTo: root.trailingAnchor),
                    video.topAnchor.constraint(equalTo: root.topAnchor),
                    video.bottomAnchor.constraint(equalTo: root.bottomAnchor)]
        NSLayoutConstraint.activate(full)
        controller.install(in: root, videoArea: video)
        let browser = BrowserLayout()
        browser.install(in: root, video: video, full: full)
        browser.chrome.selected = .library
        controller.sessionChanged(SessionSnapshot(status: .playing,
            source: MediaSource(kind: .local, location: "/media/movie.mp4"),
            video: VideoGeometry(width: 1920, height: 1080, displayAspect: 16 / 9)))
        controller.setLibraryVisible(true)
        browser.setCorner(true)

        func resize(_ w: CGFloat, _ h: CGFloat, line: UInt = #line) {
            let proposed = CGSize(width: w, height: h)
            XCTAssertEqual(controller.windowWillResize(to: proposed), proposed, line: line)
            width.constant = w
            height.constant = h
            host.layoutSubtreeIfNeeded()
            XCTAssertEqual(root.frame.width, w, accuracy: 1, line: line)
            XCTAssertEqual(root.frame.height, h, accuracy: 1, line: line)
            XCTAssertEqual(browser.tabs.frame.width, w, accuracy: 1, line: line)
            if !video.isHidden && browser.docked {
                let preview = min(w * 0.36, 320, h * 0.47 * 16 / 9)
                XCTAssertEqual(video.frame.width, preview, accuracy: 1, line: line)
                XCTAssertEqual(video.frame.height, preview * 9 / 16, accuracy: 1, line: line)
                XCTAssertEqual(video.frame.maxX, w - 16, accuracy: 1, line: line)
            }
        }
        resize(792, 842)
        resize(1280, 842)
        resize(1280, 300)
        resize(440, 520)
        browser.hideSuspendedVideo(true)
        browser.reserveMusicBar(BrowserMusic.height)
        resize(1180, 640)
        resize(840, 292)
        browser.reserveMusicBar(0)
        browser.hideSuspendedVideo(false)
        resize(1130, 600)
        browser.setCorner(false)
        resize(1260, 600)
        XCTAssertEqual(video.frame, root.bounds)
        XCTAssertFalse(window.isVisible)
    }
}
