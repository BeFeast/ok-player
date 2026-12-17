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
        video.hasVideo = true
        video.hasVideo = false
        video.videoLayer.isHidden = false
        video.hasVideo = false
        XCTAssertTrue(video.videoLayer.isHidden)
        video.hasVideo = true
        XCTAssertFalse(video.videoLayer.isHidden)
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
