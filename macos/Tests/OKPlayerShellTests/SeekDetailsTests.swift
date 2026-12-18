import AppKit
import XCTest
@testable import OKPlayerShell

@MainActor
final class SeekDetailsTests: XCTestCase {
    private func solidImage(_ color: NSColor, size: NSSize = NSSize(width: 144, height: 81)) -> NSImage {
        let image = NSImage(size: size)
        image.lockFocus()
        color.setFill()
        NSRect(origin: .zero, size: size).fill()
        image.unlockFocus()
        return image
    }

    func testGoldenSeekDetailsQueriesAndEventsRoundTrip() throws {
        let detailsReply = try GoldenFixtures.decode(QueryReply.self, "seek_details/query-reply-seek-details.json")
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(detailsReply),
            try GoldenFixtures.object("seek_details/query-reply-seek-details.json")
        )
        guard case .seekDetails(let view) = detailsReply.result else {
            return XCTFail("expected seekDetails query reply")
        }
        XCTAssertEqual(view.containerFps, 24.0)
        XCTAssertEqual(view.currentFrame, 120)
        XCTAssertEqual(view.currentReadout, "00:05 · Frame 120")
        XCTAssertEqual(view.abLoop.markers.map(\.label), ["A", "B"])
        XCTAssertTrue(view.abLoop.clipExportReady)

        let previewReply = try GoldenFixtures.decode(QueryReply.self, "seek_details/query-reply-seek-preview.json")
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(previewReply),
            try GoldenFixtures.object("seek_details/query-reply-seek-preview.json")
        )
        guard case .seekPreview(let preview) = previewReply.result else {
            return XCTFail("expected seekPreview query reply")
        }
        XCTAssertEqual(preview.capability, .localThumbnail)
        XCTAssertEqual(preview.chapterTitle, "The Confrontation")
        XCTAssertEqual(preview.thumbnailKey, "g3:t15000")

        let batch = try GoldenFixtures.decode(EventBatch.self, "seek_details/events-seek-details.json")
        XCTAssertEqual(
            batch.events,
            [.seekDetailsChanged, .seekPreviewReady(key: "g3:t15000", sourceGeneration: 3)]
        )
    }

    func testSeekPreviewTooltipShowsLocalFrameDegradesForStreamAndRejectsStaleGeneration() {
        let tooltip = SeekPreviewTooltip()
        XCTAssertGreaterThanOrEqual(tooltip.bounds.width, 20, "The hidden preview must fit its horizontal insets")
        let localPreview = SeekPreviewView(
            visible: true,
            capability: .localThumbnail,
            sourceGeneration: 2,
            fraction: 0.75,
            time: 15.0,
            timeLabel: "00:15",
            chapterIndex: 2,
            chapterTitle: "The Confrontation",
            thumbnailTime: 15.0,
            thumbnailKey: "g2:t15000",
            thumbnailReady: false
        )
        tooltip.show(localPreview, image: nil)
        XCTAssertFalse(tooltip.isHidden)
        XCTAssertEqual(tooltip.timeLabel.stringValue, "00:15")
        XCTAssertEqual(tooltip.chapterLabel.stringValue, "The Confrontation")
        XCTAssertFalse(tooltip.hasDecodedThumbnail)

        // Matching generation + key paints the decoded frame.
        let green = solidImage(.systemGreen)
        tooltip.applyDecodedFrame(green, key: "g2:t15000", sourceGeneration: 2)
        XCTAssertTrue(tooltip.hasDecodedThumbnail)
        XCTAssertEqual(tooltip.displayedThumbnailKey, "g2:t15000")
        let expanded = tooltip.preferredSize()
        XCTAssertGreaterThanOrEqual(expanded.width, SeekPreviewTooltip.thumbSize.width + 20)
        XCTAssertGreaterThan(expanded.height, SeekPreviewTooltip.thumbSize.height + 16)
        tooltip.setFrameSize(expanded)
        tooltip.layoutSubtreeIfNeeded()
        let frame = tooltip.thumbnailView.convert(tooltip.thumbnailView.bounds, to: tooltip)
        XCTAssertTrue(tooltip.bounds.contains(frame))

        // Stale frame from generation 1 or wrong key is ignored.
        let staleRed = solidImage(.systemRed)
        tooltip.applyDecodedFrame(staleRed, key: "g1:t3000", sourceGeneration: 1)
        XCTAssertEqual(tooltip.displayedThumbnailKey, "g2:t15000")

        // Source switch resets tooltip cleanly and degrades stream hover to time-only.
        tooltip.resetForSourceChange(generation: 3)
        XCTAssertTrue(tooltip.isHidden)
        XCTAssertFalse(tooltip.hasDecodedThumbnail)

        let streamPreview = SeekPreviewView(
            visible: true,
            capability: .timeOnly,
            sourceGeneration: 3,
            fraction: 0.5,
            time: 9.0,
            timeLabel: "00:09",
            chapterIndex: nil,
            chapterTitle: nil,
            thumbnailTime: nil,
            thumbnailKey: nil,
            thumbnailReady: false
        )
        tooltip.show(streamPreview, image: nil)
        XCTAssertFalse(tooltip.isHidden)
        XCTAssertEqual(tooltip.timeLabel.stringValue, "00:09")
        XCTAssertTrue(tooltip.chapterLabel.isHidden)
        XCTAssertFalse(tooltip.hasDecodedThumbnail)
        XCTAssertLessThan(tooltip.preferredSize().height, expanded.height)

        // Late frame from generation 2 cannot appear on stream generation 3.
        tooltip.applyDecodedFrame(staleRed, key: "g2:t15000", sourceGeneration: 2)
        XCTAssertFalse(tooltip.hasDecodedThumbnail)
    }

    func testAbLoopBadgeAndScrubberFollowProjectedEndpointsAndClearOnClick() {
        _ = NSApplication.shared
        let badge = AbLoopBadgeView()
        var clearCalls = 0
        badge.onClear = { clearCalls += 1 }

        let active = AbLoopView(
            a: 2.0,
            b: 6.0,
            active: true,
            looping: true,
            aLabel: "00:02",
            bLabel: "00:06",
            indicator: "A–B 00:02–00:06",
            markers: [
                AbLoopMarker(time: 2.0, fraction: 0.1, kind: .start, label: "A"),
                AbLoopMarker(time: 6.0, fraction: 0.3, kind: .end, label: "B"),
            ],
            region: AbLoopRegion(startFraction: 0.1, endFraction: 0.3),
            clipExportReady: true
        )
        badge.update(active)
        XCTAssertFalse(badge.isHidden)
        XCTAssertEqual(badge.text, "A–B 00:02–00:06")

        let scrubber = ScrubberView()
        scrubber.frame = NSRect(x: 0, y: 0, width: 320, height: 18)
        scrubber.isEnabled = true
        scrubber.progress = 0.2
        scrubber.buffered = 0.5
        scrubber.abLoop = active
        XCTAssertEqual(scrubber.abLoop?.markers.count, 2)
        XCTAssertEqual(scrubber.abLoop?.region?.startFraction, 0.1)
        XCTAssertEqual(scrubber.abLoop?.region?.endFraction, 0.3)

        badge.button.performClick(nil)
        XCTAssertEqual(clearCalls, 1)

        badge.update(AbLoopView())
        XCTAssertTrue(badge.isHidden)
    }

    func testGoToTimePanelRejectsInvalidTimecodeAndSubmitsValidTimecode() {
        _ = NSApplication.shared
        var submitted: [String] = []
        let panel = GoToTimePanel(
            initialText: "0:05",
            hintText: "Duration 0:20",
            onSubmit: { text in
                submitted.append(text)
                if text == "bad" {
                    return .invalidTimecode(message: "Enter a valid timecode")
                }
                return .jumped(target: 9.0, readout: "00:09 · Frame 216")
            }
        )
        XCTAssertEqual(panel.timeField.stringValue, "0:05")
        XCTAssertEqual(panel.hintLabel.stringValue, "Duration 0:20")
        XCTAssertNil(panel.inlineErrorText)

        panel.timeField.stringValue = "bad"
        XCTAssertFalse(panel.submit())
        XCTAssertEqual(panel.inlineErrorText, "Enter a valid timecode")

        panel.timeField.stringValue = "0:09"
        XCTAssertTrue(panel.submit())
        XCTAssertNil(panel.inlineErrorText)
        XCTAssertEqual(submitted, ["bad", "0:09"])
    }
}
