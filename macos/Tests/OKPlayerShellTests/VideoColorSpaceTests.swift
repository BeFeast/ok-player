import AppKit
import XCTest
@testable import OKPlayerShell

/// Washed-out video: Core Animation reads an untagged float frame as linear light
/// and gamma-encodes libmpv's already encoded output a second time (128 grey on
/// screen as 188, measured against QuickTime on the same display).
final class VideoColorSpaceTests: XCTestCase {
    func testRestoringVisibilityCannotExposeTheLastClosedMovie() throws {
        _ = NSApplication.shared
        let video = VideoView(surface: try XCTUnwrap(GLSurface.make()))
        defer { video.shutdown() }
        video.frame = NSRect(x: 0, y: 0, width: 64, height: 36)
        video.videoLayer.attach { _, _ in true }
        video.hasVideo = true
        video.hasVideo = false
        video.videoLayer.isHidden = false
        video.hasVideo = false
        XCTAssertTrue(video.videoLayer.isHidden)
        video.hasVideo = true
        XCTAssertTrue(video.videoLayer.isHidden, "nothing of the new video is drawn yet")
        drain(video)
        XCTAssertFalse(video.videoLayer.isHidden)
    }

    /// Core Animation draws a layer that is hidden, so the frame of a closed film is wiped there.
    func testAHiddenLayerIsWiped() throws {
        _ = NSApplication.shared
        let video = VideoView(surface: try XCTUnwrap(GLSurface.make()))
        defer { video.shutdown() }
        video.frame = NSRect(x: 0, y: 0, width: 64, height: 36)
        video.hasVideo = true
        drain(video)
        XCTAssertTrue(video.videoLayer.isHidden)
        let before = video.videoLayer.surface.contextUse.drawnInto.count
        XCTAssertEqual(before, 0, "without a session there is nothing to draw")
        video.hasVideo = false
        drain(video)
        XCTAssertTrue(video.videoLayer.isHidden)
        XCTAssertEqual(video.videoLayer.surface.contextUse.drawnInto.count, 1)
    }

    /// A draw that was asked for by a film which is gone by now shows nothing.
    func testALateDrawDoesNotShowTheLayerAgain() throws {
        _ = NSApplication.shared
        let video = VideoView(surface: try XCTUnwrap(GLSurface.make()))
        defer { video.shutdown() }
        video.frame = NSRect(x: 0, y: 0, width: 64, height: 36)
        video.videoLayer.attach { _, _ in true }
        video.hasVideo = true
        video.hasVideo = false
        drain(video)
        XCTAssertTrue(video.videoLayer.isHidden)
        video.hasVideo = true
        drain(video)
        XCTAssertFalse(video.videoLayer.isHidden)
        video.redraw()
        video.hasVideo = true
        XCTAssertFalse(video.videoLayer.isHidden, "a redraw, a seek or full screen hides nothing")
    }

    /// A draw that fails puts nothing into the layer. The next one that does not shows it.
    func testTheLayerIsShownByTheFirstDrawThatSucceeds() throws {
        _ = NSApplication.shared
        let video = VideoView(surface: try XCTUnwrap(GLSurface.make()))
        defer { video.shutdown() }
        video.frame = NSRect(x: 0, y: 0, width: 64, height: 36)
        let draws = NSLock()
        var works = false
        video.videoLayer.attach { _, _ in draws.withLock { works } }
        video.hasVideo = true
        drain(video)
        XCTAssertTrue(video.videoLayer.isHidden)
        draws.withLock { works = true }
        video.videoLayer.scheduleDraw() // as a tick of the display link does
        drain(video)
        XCTAssertFalse(video.videoLayer.isHidden)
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
