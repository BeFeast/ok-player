import AppKit
import XCTest
@testable import OKPlayerShell

/// Washed-out video: Core Animation reads an untagged float frame as linear light
/// and gamma-encodes libmpv's already encoded output a second time (128 grey on
/// screen as 188, measured against QuickTime on the same display).
final class VideoColorSpaceTests: XCTestCase {
    func testRestoringVisibilityCannotExposeTheLastClosedMovie() throws {
        let video = try view { true }
        defer { video.shutdown() }
        video.hasVideo = true
        video.hasVideo = false
        video.videoLayer.isHidden = false
        video.videoLayer.opacity = 1
        video.hasVideo = false
        XCTAssertFalse(video.isSeen, "at once, before anything is wiped")
        drain(video)
        XCTAssertTrue(video.videoLayer.isHidden)
        video.hasVideo = true
        XCTAssertFalse(video.isSeen, "nothing of the new video is drawn yet")
        drain(video)
        XCTAssertTrue(video.isSeen)
    }

    /// The frame of a closed film is wiped before the layer is hidden.
    func testTheLayerOfAClosedFilmIsWiped() throws {
        let video = try view(nil)
        defer { video.shutdown() }
        video.hasVideo = true
        drain(video)
        XCTAssertFalse(video.isSeen)
        XCTAssertEqual(video.videoLayer.surface.contextUse.drawnInto.count, 0, "without a session nothing draws")
        video.hasVideo = false
        XCTAssertFalse(video.videoLayer.isHidden, "Core Animation need not draw a hidden layer")
        drain(video)
        XCTAssertEqual(video.videoLayer.surface.contextUse.drawnInto.count, 1)
        XCTAssertTrue(video.videoLayer.isHidden)
    }

    /// A draw that was asked for by a film which is gone by now shows nothing.
    func testALateDrawDoesNotShowTheLayerAgain() throws {
        let video = try view { true }
        defer { video.shutdown() }
        video.hasVideo = true
        video.hasVideo = false
        drain(video)
        XCTAssertFalse(video.isSeen)
        video.hasVideo = true
        drain(video)
        XCTAssertTrue(video.isSeen)
        video.redraw()
        video.hasVideo = true
        XCTAssertTrue(video.isSeen, "a redraw, a seek or full screen hides nothing")
    }

    /// A draw that fails puts nothing into the layer. The next one that does not shows it.
    func testTheLayerIsShownByTheFirstDrawThatSucceeds() throws {
        let lock = NSLock()
        var works = false
        let video = try view { lock.withLock { works } }
        defer { video.shutdown() }
        video.hasVideo = true
        drain(video)
        XCTAssertFalse(video.isSeen)
        lock.withLock { works = true }
        video.videoLayer.scheduleDraw() // as a tick of the display link does
        drain(video)
        XCTAssertTrue(video.isSeen)
    }

    /// Compact Music hides the view, and the film has begun before it is there again.
    func testAFilmThatCannotBeDrawnYetIsAskedForUntilItCan() throws {
        let lock = NSLock()
        var works = false
        let video = try view { lock.withLock { works } }
        defer { video.shutdown() }
        video.hasVideo = true
        drain(video)
        // As the ticks of the display link do, which may run here as well.
        func draw() {
            _ = video.videoLayer.pacer.with { $0.tick() }
            video.videoLayer.scheduleDraw()
            drain(video)
        }
        func isAsked() -> Bool { video.videoLayer.pacer.with { $0.frameDue || $0.drawInFlight } }
        // Ten, for no window shows this view: after 16 draws that nobody takes, AppKit calls `draw` no more. In
        // the app the picture came back from every hidden or covered window that was tried, also after 30 s.
        for _ in 0..<10 {
            draw()
            XCTAssertFalse(video.isSeen)
            XCTAssertTrue(isAsked())
        }
        lock.withLock { works = true }
        draw()
        XCTAssertTrue(video.isSeen)
        XCTAssertFalse(isAsked(), "it is there, and nothing is asked for any more")
    }

    private var windows: [NSWindow] = []

    override func tearDown() {
        windows.forEach { $0.close() }
        windows = []
        super.tearDown()
    }

    private func view(_ draws: (() -> Bool)?) throws -> VideoView {
        _ = NSApplication.shared
        let video = VideoView(surface: try XCTUnwrap(GLSurface.make()))
        // Core Animation draws into a layer that is in a window, also when that has never been on the screen.
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 64, height: 36), styleMask: .borderless,
                              backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = video
        CATransaction.flush()
        windows.append(window)
        if let draws { video.videoLayer.attach { _, _ in draws() } }
        return video
    }

    /// Wait for what the render queue has to do and for what it hands to the main queue.
    private func drain(_ video: VideoView) {
        video.videoLayer.renderQueue.sync {}
        let done = expectation(description: "main queue")
        DispatchQueue.main.async { done.fulfill() }
        wait(for: [done], timeout: 5)
    }

    func testTheVideoLayerTagsItsFramesAsSRGBWhateverItsPixelFormat() throws {
        _ = NSApplication.shared
        let surface = try XCTUnwrap(GLSurface.make(), "no OpenGL pixel format for the video view")
        let video = VideoView(surface: surface)
        defer { video.shutdown() }

        let space = try XCTUnwrap(video.videoLayer.colorspace,
                                  "an untagged \(surface.floatColor ? "float" : "8-bit") frame is not color-matched")
        XCTAssertEqual(space.name, CGColorSpace.sRGB)
        XCTAssertFalse(space.isLinearForTest, "libmpv's frames are gamma-encoded")
    }
}

private extension CGColorSpace {
    /// Encoding a mid grey and reading it back in linear sRGB tells a gamma-encoded
    /// space (about 0.21) from a linear one (0.5).
    var isLinearForTest: Bool {
        guard let linear = CGColorSpace(name: CGColorSpace.linearSRGB),
              let grey = CGColor(colorSpace: self, components: [0.5, 0.5, 0.5, 1]),
              let converted = grey.converted(to: linear, intent: .defaultIntent, options: nil),
              let red = converted.components?.first else { return false }
        return abs(red - 0.5) < 0.05
    }
}
