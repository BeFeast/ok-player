import AppKit
import XCTest
@testable import OKPlayerShell

final class SaveVideoTests: XCTestCase {
    static let fixtures: Set<String> = [
        "save_video/command-prepare.json",
        "save_video/command-confirm-destination.json",
        "save_video/command-dismiss-picker.json",
        "save_video/command-cancel.json",
        "save_video/query-save-video.json",
        "save_video/query-reply-save-video.json",
        "save_video/reply-prepared.json",
        "save_video/reply-started.json",
        "save_video/reply-choose-again.json",
        "save_video/reply-done.json",
        "save_video/reply-unavailable.json",
        "save_video/events-save-video.json",
    ]

    func testSaveVideoProtocolDocumentsRoundTrip() throws {
        let commands: [String: Command] = [
            "save_video/command-prepare.json": .saveVideo(action: .prepare(
                sourceUrl: "https://www.youtube.com/watch?v=oksave1",
                title: "Public Sample"
            )),
            "save_video/command-confirm-destination.json": .saveVideo(action: .confirmDestination(
                jobId: 1,
                path: "/Users/example/Movies/Public Sample.mkv"
            )),
            "save_video/command-dismiss-picker.json": .saveVideo(action: .dismissPicker(
                jobId: 1,
                error: nil
            )),
            "save_video/command-cancel.json": .saveVideo(action: .cancel(jobId: 1)),
        ]
        for (name, command) in commands {
            let envelope = CommandEnvelope(command: command)
            XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, name), envelope, name)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(name), name)
        }

        let queryEnvelope = QueryEnvelope(query: .saveVideo)
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, "save_video/query-save-video.json"), queryEnvelope)
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(queryEnvelope),
            try GoldenFixtures.object("save_video/query-save-video.json")
        )

        let expectedView = SaveVideoView(
            phase: .downloading,
            jobId: 1,
            originalUrl: "https://www.youtube.com/watch?v=oksave1",
            title: "Public Sample",
            suggestedFilename: "Public Sample.mkv",
            requiredExtension: "mkv",
            targetPath: "/Users/example/Movies/Public Sample.mkv",
            stageLabel: "Downloading video… 45%",
            progressFraction: 0.45,
            percent: 45,
            downloadedBytes: 45_000,
            totalBytes: 100_000,
            canCancel: true,
            fromCache: false,
            currentSavedPath: nil
        )
        let queryReply = try GoldenFixtures.decode(QueryReply.self, "save_video/query-reply-save-video.json")
        XCTAssertEqual(queryReply.result, .saveVideo(state: expectedView))
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(queryReply),
            try GoldenFixtures.object("save_video/query-reply-save-video.json")
        )

        let replies: [String: DispatchResult] = [
            "save_video/reply-prepared.json": .saveVideo(result: .prepared(
                jobId: 1,
                originalUrl: "https://www.youtube.com/watch?v=oksave1",
                title: "Public Sample",
                suggestedFilename: "Public Sample.mkv",
                requiredExtension: "mkv",
                fromCache: false
            )),
            "save_video/reply-started.json": .saveVideo(result: .started(jobId: 1)),
            "save_video/reply-choose-again.json": .saveVideo(result: .chooseAgain(
                jobId: 1,
                message: "Choose a .mkv name for this video",
                suggestedFilename: "Public Sample.mkv",
                requiredExtension: "mkv"
            )),
            "save_video/reply-done.json": .saveVideo(result: .done),
            "save_video/reply-unavailable.json": .saveVideo(result: .unavailable(
                message: "Save video is only available for online videos"
            )),
        ]
        for (name, expected) in replies {
            let reply = try GoldenFixtures.decode(DispatchReply.self, name)
            XCTAssertEqual(reply.schemaVersion, SessionJSON.schemaVersion, name)
            XCTAssertEqual(reply.result, expected, name)
        }

        let batch = try GoldenFixtures.decode(EventBatch.self, "save_video/events-save-video.json")
        XCTAssertEqual(batch.events, [
            .saveVideo(event: .progress(
                jobId: 1,
                phase: .downloading,
                title: "Public Sample",
                targetPath: "/Users/example/Movies/Public Sample.mkv",
                stageLabel: "Downloading video… 45%",
                progressFraction: 0.45,
                percent: 45,
                downloadedBytes: 45_000,
                totalBytes: 100_000,
                canCancel: true
            )),
            .saveVideo(event: .chooseAgain(
                jobId: 1,
                message: "A file appeared there; choose another name",
                suggestedFilename: "Public Sample.mkv",
                requiredExtension: "mkv"
            )),
            .saveVideo(event: .saved(
                jobId: 1,
                originalUrl: "https://www.youtube.com/watch?v=oksave1",
                path: "/Users/example/Movies/Public Sample.mkv",
                displayPath: "/Users/example/Movies/Public Sample.mkv",
                extension: "mkv",
                bytes: 100_000,
                recordedMapping: true,
                notice: "Video saved to Public Sample.mkv"
            )),
            .saveVideo(event: .canceled(jobId: 2, message: "Save canceled")),
            .saveVideo(event: .dismissed(jobId: 3)),
            .saveVideo(event: .failed(jobId: 4, message: "yt-dlp download failed with exit status: 1")),
        ])
    }

    func testControllerDrivesPickerRetryProgressCancelAndSavedToast() {
        _ = NSApplication.shared
        let controller = SaveVideoController()
        var dispatched: [Command] = []
        var toasts: [String] = []
        var savedToasts: [(path: String, displayPath: String)] = []
        var pickerCalls: [(suggested: String, ext: String)] = []
        var pickerOutcomes: [SavePanelOutcome] = [
            .selected(URL(fileURLWithPath: "/Users/example/Movies/wrong.mp4")),
            .selected(URL(fileURLWithPath: "/Users/example/Movies/Public Sample.mkv")),
        ]

        controller.showToast = { toasts.append($0) }
        controller.showSavedToast = { path, displayPath in
            savedToasts.append((path, displayPath))
        }
        controller.presentSavePanel = { suggested, ext, _, completion in
            pickerCalls.append((suggested, ext))
            let outcome = pickerOutcomes.removeFirst()
            completion(outcome)
        }
        controller.dispatch = { command in
            dispatched.append(command)
            switch command {
            case .saveVideo(action: .prepare):
                return .saveVideo(result: .prepared(
                    jobId: 7,
                    originalUrl: "https://www.youtube.com/watch?v=oksave1",
                    title: "Public Sample",
                    suggestedFilename: "Public Sample.mkv",
                    requiredExtension: "mkv",
                    fromCache: false
                ))
            case .saveVideo(action: .confirmDestination(let jobId, let path)):
                if path.hasSuffix(".mp4") {
                    return .saveVideo(result: .chooseAgain(
                        jobId: jobId,
                        message: "Choose a .mkv name for this video",
                        suggestedFilename: "Public Sample.mkv",
                        requiredExtension: "mkv"
                    ))
                }
                return .saveVideo(result: .started(jobId: jobId))
            default:
                return .saveVideo(result: .done)
            }
        }

        controller.saveCurrentVideo()

        // Prepared result must not have been exposed as completed before Saved event.
        XCTAssertNil(controller.lastSavedPath)
        XCTAssertTrue(savedToasts.isEmpty)
        XCTAssertEqual(pickerCalls.count, 2)
        XCTAssertEqual(pickerCalls.first?.suggested, "Public Sample.mkv")
        XCTAssertEqual(pickerCalls.first?.ext, "mkv")
        XCTAssertEqual(toasts, ["Choose a .mkv name for this video"])
        XCTAssertEqual(dispatched, [
            .saveVideo(action: .prepare(sourceUrl: nil, title: nil)),
            .saveVideo(action: .confirmDestination(jobId: 7, path: "/Users/example/Movies/wrong.mp4")),
            .saveVideo(action: .confirmDestination(jobId: 7, path: "/Users/example/Movies/Public Sample.mkv")),
        ])

        // Progress opens panel and updates determinate indicator + cancel action.
        controller.handle(.progress(
            jobId: 7,
            phase: .downloading,
            title: "Public Sample",
            targetPath: "/Users/example/Movies/Public Sample.mkv",
            stageLabel: "Downloading video… 45%",
            progressFraction: 0.45,
            percent: 45,
            downloadedBytes: 45_000,
            totalBytes: 100_000,
            canCancel: true
        ))
        XCTAssertNotNil(controller.progressPanel)
        XCTAssertEqual(controller.progressPanel?.stageLabel.stringValue, "Downloading video… 45%")
        XCTAssertEqual(controller.progressPanel?.destinationLabel.stringValue, "Public Sample.mkv")
        XCTAssertEqual(controller.progressPanel?.titleLabel.isHidden, true)
        XCTAssertEqual(controller.progressPanel?.progressBar.isIndeterminate, false)
        XCTAssertEqual(controller.progressPanel?.progressBar.doubleValue ?? -1, 45.0, accuracy: 0.001)
        XCTAssertEqual(controller.progressPanel?.cancelButton.isEnabled, true)

        // Clicking Cancel dispatches Cancel with active job id.
        controller.progressPanel?.cancelButton.performClick(nil)
        XCTAssertEqual(dispatched.last, .saveVideo(action: .cancel(jobId: 7)))

        // Saved closes panel and emits interactive saved toast with real extension/path.
        controller.handle(.saved(
            jobId: 7,
            originalUrl: "https://www.youtube.com/watch?v=oksave1",
            path: "/Users/example/Movies/Public Sample.mkv",
            displayPath: "~/Movies/Public Sample.mkv",
            extension: "mkv",
            bytes: 100_000,
            recordedMapping: true,
            notice: "Video saved to Public Sample.mkv"
        ))
        XCTAssertEqual(controller.progressPanel?.window.isVisible, false)
        XCTAssertEqual(controller.lastSavedPath, "/Users/example/Movies/Public Sample.mkv")
        XCTAssertEqual(controller.lastSavedExtension, "mkv")
        XCTAssertEqual(savedToasts.count, 1)
        XCTAssertEqual(savedToasts.first?.path, "/Users/example/Movies/Public Sample.mkv")
        XCTAssertEqual(savedToasts.first?.displayPath, "~/Movies/Public Sample.mkv")
        controller.shutdown()
    }

    func testPickerCancelDispatchesDismissWithoutToast() {
        _ = NSApplication.shared
        let controller = SaveVideoController()
        var dispatched: [Command] = []
        var toasts: [String] = []
        controller.showToast = { toasts.append($0) }
        controller.presentSavePanel = { _, _, _, completion in
            completion(.cancelled)
        }
        controller.dispatch = { command in
            dispatched.append(command)
            if case .saveVideo(action: .prepare) = command {
                return .saveVideo(result: .prepared(
                    jobId: 3,
                    originalUrl: "https://example.test/clip.mp4",
                    title: "Clip",
                    suggestedFilename: "Clip.mp4",
                    requiredExtension: "mp4",
                    fromCache: false
                ))
            }
            return .saveVideo(result: .done)
        }

        controller.saveVideo(url: "https://example.test/clip.mp4", title: "Clip")
        XCTAssertEqual(dispatched, [
            .saveVideo(action: .prepare(sourceUrl: "https://example.test/clip.mp4", title: "Clip")),
            .saveVideo(action: .dismissPicker(jobId: 3, error: nil)),
        ])
        XCTAssertTrue(toasts.isEmpty)
        XCTAssertNil(controller.activeJobId)
    }

    func testSavedVideoToastShowsInteractiveRevealPath() {
        _ = NSApplication.shared
        let layer = StatusLayer(timer: ManualHideTimer())
        var revealed: [String] = []
        layer.onRevealSavedScreenshot = { revealed.append($0) }
        layer.showSavedVideoToast(path: "/Users/example/Movies/Sample.mkv", displayPath: "~/Movies/Sample.mkv")

        XCTAssertFalse(layer.toastView.isHidden)
        XCTAssertEqual(layer.toastView.label.stringValue, "Video saved to")
        XCTAssertEqual(layer.toastView.revealPath, "/Users/example/Movies/Sample.mkv")
        XCTAssertNil(layer.toastView.thumbnailView.image)
        XCTAssertFalse(layer.toastView.actionButton.isHidden)

        layer.toastView.actionButton.performClick(nil)
        XCTAssertEqual(revealed, ["/Users/example/Movies/Sample.mkv"])
    }
}
