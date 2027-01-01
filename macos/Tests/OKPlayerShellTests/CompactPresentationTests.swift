import AppKit
import XCTest
@testable import OKPlayerShell

final class CompactPresentationTests: XCTestCase {
    @MainActor
    func testMusicLeavesRoomForTransportAndReflowsWhenArtworkOrTheQueueAppears() throws {
        _ = NSApplication.shared
        let view = MusicView()
        view.isHidden = false
        view.show(title: "An album track with a long title", detail: "Artist · Album", hasVideo: false)
        for size in [MusicView.minimumSize, MusicView.defaultSize] {
            view.frame = CGRect(origin: .zero, size: size)
            view.artwork.show(nil)
            view.layoutSubtreeIfNeeded()
            let placeholder = view.artwork.frame
            XCTAssertLessThanOrEqual(placeholder.width, size.width / 2)
            XCTAssertEqual(placeholder.midX, view.bounds.midX)
            XCTAssertEqual(view.title.alignment, .center)
            XCTAssertLessThan(placeholder.maxY, view.title.frame.minY)
            XCTAssertTrue(view.switchToVideo.isHidden)

            let image = try XCTUnwrap(CGContext(data: nil, width: 16, height: 16, bitsPerComponent: 8,
                                                 bytesPerRow: 64, space: CGColorSpaceCreateDeviceRGB(),
                                                 bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)?.makeImage())
            view.artwork.show(image)
            view.layoutSubtreeIfNeeded()
            XCTAssertGreaterThan(view.artwork.frame.width, placeholder.width)
            XCTAssertEqual(view.artwork.frame.width, view.artwork.frame.height)
            XCTAssertLessThan(view.artwork.frame.maxY, view.title.frame.minY)
            let controls = try XCTUnwrap(view.play.superview)
            XCTAssertTrue(view.bounds.contains(controls.frame))
            XCTAssertGreaterThan(controls.frame.minY, view.detail.frame.maxY)
            XCTAssertEqual(view.seek.frame.width, controls.bounds.width)
            let buttons = [view.queue, view.karaoke, view.previous, view.play, view.next, view.lyrics, view.more]
            for (left, right) in zip(buttons, buttons.dropFirst()) {
                XCTAssertLessThanOrEqual(left.frame.maxX, right.frame.minX)
            }

            view.queueShown = true
            view.layoutSubtreeIfNeeded()
            XCTAssertLessThan(view.artwork.frame.maxX, view.title.frame.minX)
            XCTAssertEqual(view.title.alignment, .left)
            XCTAssertGreaterThan(view.queueHost.frame.minY, controls.frame.maxY)
            XCTAssertTrue(view.bounds.contains(view.queueHost.frame))
            view.queueShown = false
        }
    }

    @MainActor
    func testMiniPlayerKeepsTheVideoClearBetweenAlignedControlsAtMinimumSize() throws {
        _ = NSApplication.shared
        let controls = MiniPlayerControls()
        controls.frame = CGRect(x: 0, y: 0, width: 284, height: 160)
        controls.hasSubtitles = true
        controls.present(true, animated: false)
        controls.layoutSubtreeIfNeeded()
        let rail = try XCTUnwrap(controls.seek.superview)
        let caption = try XCTUnwrap(controls.expand.superview)
        XCTAssertEqual(controls.visiblePlates.count, 2)
        XCTAssertTrue(controls.play.superview === rail)
        XCTAssertEqual(rail.frame.minX, caption.frame.minX)
        XCTAssertEqual(rail.frame.maxX, caption.frame.maxX)
        XCTAssertGreaterThanOrEqual(caption.frame.minY - rail.frame.maxY, 64)
        XCTAssertLessThan(controls.subtitleClearance, caption.frame.minY)
        XCTAssertFalse(controls.play.frame.intersects(controls.seek.frame))
        controls.hasSubtitles = false
        controls.layoutSubtreeIfNeeded()
        XCTAssertEqual(controls.visiblePlates.count, 3)
        XCTAssertFalse(controls.play.superview === rail)
        controls.present(false, animated: false)
        XCTAssertEqual(controls.subtitleClearance, 0)
        XCTAssertTrue(controls.visiblePlates.isEmpty)
    }

    @MainActor
    func testTheSeekSlidersOfTheSmallPlayersTellVoiceOverTheTime() throws {
        _ = NSApplication.shared
        let decoded = try GoldenFixtures.decode(QueryReply.self, "transport/query-reply-transport.json")
        guard case .transport(let view) = decoded.result else { return XCTFail("not a transport reply") }
        let mini = MiniPlayerControls()
        mini.update(view, title: "Film", playing: true)
        XCTAssertEqual(mini.seek.accessibilityValueDescription(), "16:40 of 01:06:40")
        let music = MusicView()
        music.showTransport(view, playing: true, canNext: false, canPrevious: true)
        XCTAssertFalse(music.next.isEnabled)
        XCTAssertTrue(music.previous.isEnabled)
        XCTAssertEqual(music.seek.accessibilityValueDescription(), "16:40 of 01:06:40")
    }
}
