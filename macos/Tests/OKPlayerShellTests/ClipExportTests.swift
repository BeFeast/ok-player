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
    func testMP4AudioChoiceSurvivesGIFAndIsCapturedBeforeChoosingDestination() throws {
        _ = NSApplication.shared
        let view = ClipExportView(
            sourceEligible: true, ffmpegAvailable: true,
            evaluatedStartSeconds: 2, evaluatedEndSeconds: 5, rangeReady: true
        )
        var dispatched: [ClipExportAction] = []
        let panel = ClipExportPanel(
            initialView: view,
            queryView: { _, _, format in
                var result = view
                result.format = format ?? .videoClip
                return result
            },
            dispatchAction: { action in
                dispatched.append(action)
                return .rejected(reason: "Choose another name")
            }
        )
        var save: ((URL?) -> Void)?
        panel.chooseDestination = { _, _, reply in save = reply }
        let folder = FileManager.default.temporaryDirectory
        let mp4 = folder.appendingPathComponent("clip.mp4")
        let gif = folder.appendingPathComponent("clip.gif")
        XCTAssertFalse(panel.audioRow.isHidden)
        XCTAssertTrue(panel.audioControl.isEnabled)
        XCTAssertEqual(panel.audioControl.selectedSegment, 0)
        panel.audioControl.selectedSegment = 1
        let changeAudio = try XCTUnwrap(panel.audioControl.action)
        XCTAssertTrue(NSApp.sendAction(changeAudio, to: panel.audioControl.target, from: panel.audioControl))
        panel.selectFormat(.animatedGif)
        XCTAssertTrue(panel.audioRow.isHidden)
        XCTAssertFalse(panel.audioControl.isEnabled)
        XCTAssertTrue(panel.beginExportFlow())
        save?(gif)
        XCTAssertEqual(dispatched.last, .start(startSeconds: 2, endSeconds: 5, format: .animatedGif,
                                              destination: gif.path))

        panel.selectFormat(.videoClip)
        XCTAssertEqual(panel.audioControl.selectedSegment, 1)
        XCTAssertTrue(panel.beginExportFlow())
        panel.audioControl.selectedSegment = 0
        XCTAssertTrue(NSApp.sendAction(changeAudio, to: panel.audioControl.target, from: panel.audioControl))
        save?(mp4)
        let muted = ClipExportAction.startWithAudio(startSeconds: 2, endSeconds: 5, format: .videoClip,
                                           destination: mp4.path, audio: .muted)
        XCTAssertEqual(dispatched.last, muted)
        let encoded = try GoldenFixtures.encodedObject(muted)
        XCTAssertEqual((encoded["start_with_audio"] as? NSDictionary)?["audio"] as? String, "muted")
    }

    @MainActor
    func testPlainExportsKeepOriginalGenerationWhenMediaChangesDuringSavePicker() throws {
        _ = NSApplication.shared
        for format in ClipExportFormat.allCases {
            var view = ClipExportView(sourceEligible: true, ffmpegAvailable: true, sourceDuration: 18,
                                      evaluatedStartSeconds: 2, evaluatedEndSeconds: 5, rangeReady: true,
                                      format: format, sourceGeneration: 17)
            var action: ClipExportAction?
            let panel = ClipExportPanel(initialView: view, queryView: { _, _, _ in view },
                                        dispatchAction: { submitted in
                action = submitted
                return .rejected(reason: "Media changed. Reopen Export Clip.")
            })
            var save: ((URL?) -> Void)?
            panel.chooseDestination = { _, _, reply in save = reply }
            XCTAssertTrue(panel.beginExportFlow())
            let finish = try XCTUnwrap(save)
            view.sourceGeneration = 18
            panel.refreshFromSession()
            finish(FileManager.default.temporaryDirectory.appendingPathComponent("first.\(format.fileExtension)"))
            let json = try GoldenFixtures.encodedObject(XCTUnwrap(action))
            let request = try XCTUnwrap(json["start_for_source"] as? NSDictionary)
            XCTAssertEqual(request["source_generation"] as? Int, 17)
            XCTAssertEqual(request["format"] as? String, format.rawValue)
            XCTAssertEqual(request["audio"] as? String, format == .videoClip ? "original" : "muted")
            XCTAssertEqual(panel.bannerText, "Media changed")
        }
    }

    @MainActor
    func testPanelPresentsIneligibleSourceReadyExportProgressCancelAndFailure() {
        _ = NSApplication.shared
        var current = ClipExportView(
            sourceEligible: false,
            sourceReason: "Live streams cannot be exported as clips: they have no fixed timeline to cut from.",
            ffmpegAvailable: true,
            sourceTitle: "stream.mp4",
            sourceDuration: 18.0,
            rangeReady: false,
            rangeReason: "Live streams cannot be exported as clips: they have no fixed timeline to cut from.",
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
                case .start(_, _, _, let destination), .startWithAudio(_, _, _, let destination, _),
                     .startForSource(_, _, _, _, let destination, _):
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
                case .render:
                    XCTFail("The default export must not opt in to SDR edits")
                    return .rejected(reason: "Unexpected edit")
                case .configure:
                    return .configured
                }
            }
        )

        // 1. Ineligible stream shows explicit explanation banner and disables Export.
        XCTAssertFalse(panel.exportButton.isEnabled)
        XCTAssertFalse(panel.audioControl.isEnabled)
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
        XCTAssertEqual(dispatched, [.startWithAudio(startSeconds: 2, endSeconds: 5, format: .videoClip,
                                          destination: tempDest.path, audio: .original)])
        XCTAssertFalse(panel.audioControl.isEnabled)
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
        XCTAssertTrue(panel.audioControl.isEnabled)
    }
}

extension ClipExportTests {
    @MainActor
    func testEditedExportSnapshotsGradeCropAndAudioAndIsolatesGIF() throws {
        _ = NSApplication.shared
        var view = ClipExportView(sourceEligible: true, ffmpegAvailable: true, sourceDuration: 12,
                                  evaluatedStartSeconds: 2.041667, evaluatedEndSeconds: 5,
                                  rangeReady: true, sourceGeneration: 11)
        var actions: [ClipExportAction] = []
        let panel = ClipExportPanel(initialView: view, queryView: { _, _, _ in view }, dispatchAction: { action in
            actions.append(action)
            return .rejected(reason: "Test capture")
        })
        var save: ((URL?) -> Void)?
        panel.chooseDestination = { _, _, reply in save = reply }
        let editor = panel.editor
        let change = try XCTUnwrap(editor.lookControl.action)
        XCTAssertNil(editor.edits)
        XCTAssertFalse(editor.compare.isEnabled)
        editor.lookControl.selectItem(withTitle: "Custom LUT")
        XCTAssertTrue(NSApp.sendAction(change, to: editor, from: editor.lookControl))
        XCTAssertFalse(panel.exportButton.isEnabled)
        XCTAssertFalse(panel.beginExportFlow())
        XCTAssertNil(save)

        editor.lookControl.selectItem(withTitle: "Warm")
        editor.crop.state = .on
        editor.position.integerValue = 75
        XCTAssertTrue(NSApp.sendAction(change, to: editor, from: editor.lookControl))
        panel.audioControl.selectedSegment = 1
        XCTAssertTrue(editor.compare.isEnabled)
        XCTAssertTrue(panel.beginExportFlow())
        editor.position.integerValue = 0
        panel.audioControl.selectedSegment = 0
        editor.lookControl.selectItem(withTitle: "Cool")
        let destination = FileManager.default.temporaryDirectory.appendingPathComponent("edited.mp4")
        save?(destination)
        let expected = ClipExportAction.render(
            sourceGeneration: 11, startSeconds: 2.041667, endSeconds: 5,
            edits: ClipEdits(look: .warm, portraitPosition: 75),
            output: .file(destination: destination.path, audio: .muted)
        )
        XCTAssertEqual(actions.last, expected)
        let json = try GoldenFixtures.encodedObject(expected)
        let render = try XCTUnwrap(json["render"] as? NSDictionary)
        XCTAssertEqual(render["source_generation"] as? Int, 11)
        let edits = try XCTUnwrap(render["edits"] as? NSDictionary)
        XCTAssertEqual(edits["portrait_position"] as? Int, 75)
        XCTAssertEqual(edits["look"] as? String, "warm")
        let output = try XCTUnwrap(render["output"] as? NSDictionary)
        XCTAssertEqual((output["file"] as? NSDictionary)?["audio"] as? String, "muted")

        panel.selectFormat(.animatedGif)
        XCTAssertTrue(editor.stack.isHidden)
        XCTAssertTrue(panel.beginExportFlow())
        let gif = destination.deletingPathExtension().appendingPathExtension("gif")
        save?(gif)
        XCTAssertEqual(actions.last, .startForSource(sourceGeneration: 11, startSeconds: 2.041667, endSeconds: 5,
                                                    format: .animatedGif, destination: gif.path, audio: .muted))
        panel.selectFormat(.videoClip)
        XCTAssertEqual(editor.edits?.look, .cool)
        view.sourceGeneration = 12
        panel.refreshFromSession()
        XCTAssertFalse(panel.beginExportFlow())
        XCTAssertEqual(panel.bannerText, "Media changed")
    }

    @MainActor
    func testComparisonUsesTheSelectedFrameAndClearsWhenTheSelectionChanges() throws {
        _ = NSApplication.shared
        let steps = ClipFrameSteps(fps: 24, nextStart: "00:02.041667", previousEnd: "00:04.958333")
        var view = ClipExportView(sourceEligible: true, ffmpegAvailable: true, sourceDuration: 12,
                                  defaultStartLabel: "00:02", defaultEndLabel: "00:05",
                                  evaluatedStartSeconds: 2, evaluatedEndSeconds: 5, rangeReady: true,
                                  sourceGeneration: 9, frameSteps: steps)
        var actions: [ClipExportAction] = []
        let panel = ClipExportPanel(initialView: view, queryView: { start, end, _ in
            if start == steps.nextStart { view.evaluatedStartSeconds = 2.041667 }
            if end == steps.previousEnd { view.evaluatedEndSeconds = 4.958333 }
            return view
        }, dispatchAction: { action in
            actions.append(action)
            view.job = ClipExportJobView(state: .running, jobId: 7, canCancel: true)
            return .previewStarted(jobId: 7)
        })
        panel.stepBoundary(start: true, forward: true)
        XCTAssertEqual(panel.startField.stringValue, "00:02.041667")
        XCTAssertEqual(panel.endField.stringValue, "00:05")
        panel.editor.lookControl.selectItem(withTitle: "Neutral")
        panel.refreshFromSession()
        let compare = panel.editor.compare
        XCTAssertTrue(NSApp.sendAction(try XCTUnwrap(compare.action), to: compare.target, from: compare))
        XCTAssertEqual(actions, [.render(sourceGeneration: 9, startSeconds: 2.041667, endSeconds: 5,
                                        edits: ClipEdits(look: .neutral), output: .preview)])
        XCTAssertFalse(compare.isEnabled)
        XCTAssertFalse(panel.startField.isEnabled)
        XCTAssertEqual(panel.cancelExportButton.title, "Cancel Preview")

        let imageURL = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".tiff")
        let icon = try XCTUnwrap(NSImage(systemSymbolName: "scissors", accessibilityDescription: nil))
        try XCTUnwrap(icon.tiffRepresentation).write(to: imageURL)
        defer { try? FileManager.default.removeItem(at: imageURL) }
        view.previewPath = imageURL.path
        view.job.state = .completed
        panel.refreshFromSession()
        XCTAssertNotNil(panel.editor.image.image)
        XCTAssertTrue(panel.revealButton.isHidden)
        XCTAssertNil(panel.bannerText)
        panel.stepBoundary(start: false, forward: false)
        XCTAssertEqual(panel.endField.stringValue, "00:04.958333")
        XCTAssertEqual(panel.startField.stringValue, "00:02.041667")
        XCTAssertNil(panel.editor.image.image)
        view.frameSteps = nil
        panel.refreshFromSession()
        XCTAssertTrue(panel.startStep.isHidden)
        XCTAssertTrue(panel.endStep.isHidden)
    }
}
