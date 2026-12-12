import AppKit
import UniformTypeIdentifiers
import XCTest
@testable import OKPlayerShell

final class ClipExportTests: XCTestCase {
    func testGoldenQueryReplyAndEventsRoundTrip() throws {
        let reply = try GoldenFixtures.decode(QueryReply.self, "clip_export/query-reply-clip-export.json")
        guard case .clipExport(let view) = reply.result else {
            return XCTFail("Expected clipExport query reply")
        }
        XCTAssertTrue(view.sourceEligible)
        XCTAssertNil(view.sourceReason)
        XCTAssertTrue(view.ffmpegAvailable)
        XCTAssertEqual(view.sourceTitle, "Demo Clip")
        XCTAssertEqual(view.sourceDuration, 18.0)
        XCTAssertEqual(view.abLoopStart, 2.0)
        XCTAssertEqual(view.abLoopEnd, 5.0)
        XCTAssertEqual(view.defaultStartLabel, "00:02")
        XCTAssertEqual(view.defaultEndLabel, "00:05")
        XCTAssertTrue(view.rangeReady)
        XCTAssertEqual(view.suggestedFilename, "Demo Clip 00-02 to 00-05.mp4")
        XCTAssertEqual(view.job.state, .completed)
        XCTAssertEqual(view.job.actualDurationSeconds, 3.04)
        XCTAssertEqual(view.job.outputBytes, 131_072)
        XCTAssertEqual(view.job.detailMessage, "Actual duration 3.04 s (requested 3.00 s)")
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(reply),
            try GoldenFixtures.object("clip_export/query-reply-clip-export.json")
        )

        let events = try GoldenFixtures.decode(EventBatch.self, "clip_export/events-clip-export.json")
        XCTAssertEqual(events.events, [.clipExportChanged])
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(events),
            try GoldenFixtures.object("clip_export/events-clip-export.json")
        )
    }

    @MainActor
    func testClipRulerFollowsValidatedTimeRangeAndClearsOnEditAndSourceChange() throws {
        _ = NSApplication.shared
        var view = ClipExportView(sourceEligible: true, sourceDuration: 18, evaluatedStartSeconds: 2,
                                  evaluatedEndSeconds: 5, rangeReady: true)
        let panel = ClipExportPanel(initialView: view, queryView: { _, _, _ in view },
                                    dispatchAction: { _ in .dismissed })
        let root = try XCTUnwrap(panel.window.contentView)
        root.layoutSubtreeIfNeeded()
        func ruler(in item: NSView) -> NSView? {
            if item.accessibilityLabel() == "Selected clip range" { return item }
            return item.subviews.lazy.compactMap { ruler(in: $0) }.first
        }
        let indicator = try XCTUnwrap(ruler(in: root))
        XCTAssertGreaterThan(indicator.bounds.width, 320)
        XCTAssertEqual(indicator.accessibilityValue() as? String, "2.00 to 5.00 of 18.00 seconds")
        view.rangeReady = false
        panel.refreshFromSession()
        XCTAssertNil(indicator.accessibilityValue())
        XCTAssertFalse(indicator.isHidden)
        view.rangeReady = true
        view.evaluatedEndSeconds = 12
        panel.refreshFromSession()
        XCTAssertEqual(indicator.accessibilityValue() as? String, "2.00 to 12.00 of 18.00 seconds")
        view.sourceEligible = false
        panel.refreshFromSession()
        XCTAssertTrue(indicator.isHidden)
    }

    @MainActor
    func testSavePanelUsesSuggestedFilenameAndFormatContentType() {
        _ = NSApplication.shared
        let mp4 = ClipExportPanel.makeSavePanel(
            suggestedFilename: "Demo Clip 00-02 to 00-05.mp4",
            format: .videoClip
        )
        XCTAssertEqual(mp4.nameFieldStringValue, "Demo Clip 00-02 to 00-05.mp4")
        XCTAssertEqual(mp4.allowedContentTypes, [.mpeg4Movie])
        XCTAssertTrue(mp4.canCreateDirectories)

        let gif = ClipExportPanel.makeSavePanel(
            suggestedFilename: "Demo Clip 00-02 to 00-05.gif",
            format: .animatedGif
        )
        XCTAssertEqual(gif.nameFieldStringValue, "Demo Clip 00-02 to 00-05.gif")
        XCTAssertEqual(gif.allowedContentTypes, [.gif])
    }

    @MainActor
    func testPanelPresentsIneligibleSourceReadyExportProgressCancelAndFailure() {
        _ = NSApplication.shared
        var current = ClipExportView(
            sourceEligible: false,
            sourceReason: "Network streams cannot be exported as clips. Open a local file instead.",
            ffmpegAvailable: true,
            sourceTitle: "stream.mp4",
            sourceDuration: 18.0,
            rangeReady: false,
            rangeReason: "Network streams cannot be exported as clips. Open a local file instead.",
            suggestedFilename: "stream.mp4",
            format: .videoClip,
            job: ClipExportJobView()
        )
        var dispatched: [ClipExportAction] = []
        let panel = ClipExportPanel(
            initialView: current,
            queryView: { _, _, _ in current },
            dispatchAction: { action in
                dispatched.append(action)
                switch action {
                case .start(_, _, _, let destination):
                    current.rangeReady = false
                    current.job = ClipExportJobView(
                        state: .running,
                        jobId: 1,
                        format: .videoClip,
                        destination: destination,
                        requestedStartSeconds: 2.0,
                        requestedEndSeconds: 5.0,
                        requestedDurationSeconds: 3.0,
                        progressFraction: 0.4,
                        progressPercent: 40,
                        statusLabel: "Exporting clip… 40%",
                        canCancel: true
                    )
                    return .started(jobId: 1, destination: destination, requestedDurationSeconds: 3.0)
                case .cancel:
                    current.job.state = .cancelling
                    current.job.statusLabel = "Canceling export…"
                    current.job.canCancel = false
                    return .cancelling(jobId: 1)
                case .dismiss:
                    current.job = ClipExportJobView()
                    return .dismissed
                case .configure:
                    return .configured
                }
            }
        )

        // 1. Ineligible stream shows explicit explanation banner and disables Export.
        XCTAssertFalse(panel.exportButton.isEnabled)
        XCTAssertEqual(panel.bannerText, "Clip export unavailable")
        XCTAssertTrue(panel.bannerDetailText?.contains("Network streams") == true)
        XCTAssertFalse(panel.beginExportFlow())
        XCTAssertTrue(dispatched.isEmpty)

        // 2. Eligible local source enables Export and runs picker -> Start -> Running -> Cancel.
        current = ClipExportView(
            sourceEligible: true,
            sourceReason: nil,
            ffmpegAvailable: true,
            sourceTitle: "Demo Clip",
            sourceDuration: 18.0,
            abLoopStart: 2.0,
            abLoopEnd: 5.0,
            defaultStart: 2.0,
            defaultEnd: 5.0,
            defaultStartLabel: "00:02",
            defaultEndLabel: "00:05",
            evaluatedStartSeconds: 2.0,
            evaluatedEndSeconds: 5.0,
            rangeReady: true,
            rangeReason: "Ready to export (3.0 s)",
            requestedDurationSeconds: 3.0,
            requestedDurationLabel: "3.0 s",
            suggestedFilename: "Demo Clip 00-02 to 00-05.mp4",
            format: .videoClip,
            job: ClipExportJobView()
        )
        panel.refreshFromSession()
        XCTAssertTrue(panel.exportButton.isEnabled)
        XCTAssertNil(panel.bannerText)

        let tempDest = FileManager.default.temporaryDirectory.appendingPathComponent("demo-export.mp4")
        panel.chooseDestination = { suggested, format, reply in
            XCTAssertEqual(suggested, "Demo Clip 00-02 to 00-05.mp4")
            XCTAssertEqual(format, .videoClip)
            reply(tempDest)
        }
        XCTAssertTrue(panel.beginExportFlow())
        XCTAssertEqual(dispatched.count, 1)
        XCTAssertFalse(panel.progressContainer.isHidden)
        XCTAssertFalse(panel.cancelExportButton.isHidden)
        XCTAssertTrue(panel.cancelExportButton.isEnabled)

        _ = panel.cancelExport()
        XCTAssertEqual(dispatched.last, .cancel)
        XCTAssertEqual(panel.progressLabel.stringValue, "Canceling export…")

        // 3. Failure state shows explicit error banner.
        current.job = ClipExportJobView(
            state: .failed,
            jobId: 1,
            statusLabel: "Clip export failed",
            detailMessage: "Simulated encoder failure",
            canCancel: false
        )
        current.rangeReady = true
        panel.refreshFromSession()
        XCTAssertTrue(panel.progressContainer.isHidden)
        XCTAssertEqual(panel.bannerText, "Clip export failed")
        XCTAssertEqual(panel.bannerDetailText, "Simulated encoder failure")
        XCTAssertTrue(panel.exportButton.isEnabled)
    }
}
