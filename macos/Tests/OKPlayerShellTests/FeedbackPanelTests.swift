import AppKit
import XCTest
@testable import OKPlayerShell

final class FeedbackPanelTests: XCTestCase {
    @MainActor
    private func emptyPanel(for app: PlayerApp) -> FeedbackPanel {
        _ = NSApplication.shared
        app.window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 320, height: 200), styleMask: [.titled],
                              backing: .buffered, defer: false)
        return FeedbackPanel(app: app, client: .init(directory: ""),
                             form: .init(privacy: "The screenshot is public.", reporterName: "", draft: nil))
    }

    @MainActor
    private func bitmap(width: Int, height: Int) throws -> NSBitmapImageRep {
        let image = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: width, pixelsHigh: height,
                                                   bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
                                                   isPlanar: false, colorSpaceName: .deviceRGB,
                                                   bytesPerRow: 0, bitsPerPixel: 0))
        let bytes = try XCTUnwrap(image.bitmapData)
        memset(bytes, 255, image.bytesPerRow * image.pixelsHigh)
        return image
    }

    @MainActor
    func testPastingImageWithoutTextAttachesBoundedPNGAndLeavesPlainTextPasteAlone() throws {
        let app = PlayerApp()
        let panel = emptyPanel(for: app)
        defer { app.window.orderOut(nil) }
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let image = try bitmap(width: 2400, height: 1600)
        let tiff = try XCTUnwrap(image.representation(using: .tiff, properties: [:]))
        board.clearContents()
        XCTAssertTrue(board.setData(tiff, forType: .tiff))
        XCTAssertTrue(panel.descriptionView.readSelection(from: board))
        XCTAssertEqual(panel.descriptionView.string, "")
        let attached = try XCTUnwrap(panel.screenshot)
        XCTAssertTrue(attached.starts(with: [137, 80, 78, 71, 13, 10, 26, 10]))
        XCTAssertLessThanOrEqual(attached.count, 8 * 1024 * 1024)
        let decoded = try XCTUnwrap(NSBitmapImageRep(data: attached))
        XCTAssertLessThanOrEqual(decoded.pixelsWide * decoded.pixelsHigh, 1_510_000)
        XCTAssertEqual(Double(decoded.pixelsWide) / Double(decoded.pixelsHigh), 1.5, accuracy: 0.01)
        XCTAssertEqual(panel.captureButton.title, "Retake")

        board.clearContents()
        XCTAssertTrue(board.setString("Steps to reproduce", forType: .string))
        XCTAssertTrue(panel.descriptionView.readSelection(from: board))
        XCTAssertEqual(panel.descriptionView.string, "Steps to reproduce")
        XCTAssertEqual(panel.screenshot, attached)
    }

    @MainActor
    func testPastePrefersTheScreenshotToAnAlternateTextRepresentation() throws {
        let app = PlayerApp()
        let panel = emptyPanel(for: app)
        defer { app.window.orderOut(nil) }
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let item = NSPasteboardItem()
        let image = try bitmap(width: 24, height: 12)
        XCTAssertTrue(item.setString("Alternate caption", forType: .string))
        XCTAssertTrue(item.setData(try XCTUnwrap(image.representation(using: .png, properties: [:])), forType: .png))
        XCTAssertTrue(board.writeObjects([item]))
        panel.descriptionView.string = "Already typed"
        XCTAssertTrue(panel.descriptionView.readSelection(from: board))
        XCTAssertEqual(panel.descriptionView.string, "Already typed")
        XCTAssertEqual(try XCTUnwrap(NSBitmapImageRep(data: try XCTUnwrap(panel.screenshot))).pixelsWide, 24)
    }

    @MainActor
    func testImageFilePasteDoesNotInsertPathOrClearPreviousAttachmentOnFailure() throws {
        let app = PlayerApp()
        let panel = emptyPanel(for: app)
        defer { app.window.orderOut(nil) }
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("image with spaces-\(UUID()).png")
        defer { try? FileManager.default.removeItem(at: file) }
        let image = try bitmap(width: 12, height: 8)
        try XCTUnwrap(image.representation(using: .png, properties: [:])).write(to: file)
        panel.descriptionView.string = "Existing text"
        board.clearContents()
        XCTAssertTrue(board.writeObjects([file as NSURL]))
        XCTAssertTrue(panel.descriptionView.readSelection(from: board))
        let previous = try XCTUnwrap(panel.screenshot)
        XCTAssertEqual(try XCTUnwrap(NSBitmapImageRep(data: previous)).pixelsWide, 12)
        board.clearContents()
        XCTAssertTrue(board.setData(Data([0, 1, 2]), forType: .png))
        XCTAssertTrue(panel.descriptionView.readSelection(from: board))
        XCTAssertEqual(panel.screenshot, previous)
        XCTAssertEqual(panel.descriptionView.string, "Existing text")
        panel.descriptionView.isEditable = false
        XCTAssertFalse(panel.descriptionView.readSelection(from: board, type: .png))
    }

    @MainActor
    func testCaptureCanUsePlayerContentWithoutRendererOrWindowController() throws {
        let app = PlayerApp()
        let panel = emptyPanel(for: app)
        defer { app.window.orderOut(nil) }
        let root = try XCTUnwrap(app.window.contentView)
        root.addSubview(NSTextField(labelWithString: "Player controls"))
        panel.captureButton.performClick(nil)
        let image = try XCTUnwrap(NSBitmapImageRep(data: try XCTUnwrap(panel.screenshot)))
        XCTAssertEqual(image.pixelsWide, 640)
        XCTAssertEqual(image.pixelsHigh, 400)
    }

    @MainActor
    func testFailedRetakeRoutesPasteFromNameToDescriptionAndReplacesOnlyThePreview() throws {
        let app = PlayerApp()
        let panel = emptyPanel(for: app)
        let player = try XCTUnwrap(app.window)
        defer { app.window = player; player.orderOut(nil) }
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        let root = try XCTUnwrap(panel.window.contentView)
        func find(_ label: String, in view: NSView) -> NSView? {
            if view.accessibilityLabel() == label { return view }
            for child in view.subviews {
                if let match = find(label, in: child) { return match }
            }
            return nil
        }

        panel.descriptionView.string = "Playback stopped"
        panel.captureButton.performClick(nil)
        let first = try XCTUnwrap(panel.screenshot)
        root.layoutSubtreeIfNeeded()
        let preview = try XCTUnwrap(find("Attached screenshot", in: root) as? NSImageView)
        let name = try XCTUnwrap(find("Name or GitHub (optional)", in: root) as? NSTextField)
        name.stringValue = "Viewer"
        XCTAssertTrue(panel.window.makeFirstResponder(name))
        XCTAssertFalse(panel.window.firstResponder === panel.descriptionView)

        app.window = nil
        panel.captureButton.performClick(nil)
        XCTAssertEqual(panel.screenshot, first)
        XCTAssertTrue(panel.window.firstResponder === panel.descriptionView)
        let editor = try XCTUnwrap(panel.window.firstResponder as? FeedbackDescriptionView)
        let replacement = try bitmap(width: 32, height: 16)
        let png = try XCTUnwrap(replacement.representation(using: .png, properties: [:]))
        board.clearContents()
        XCTAssertTrue(board.setData(png, forType: .png))
        XCTAssertTrue(editor.readSelection(from: board))
        let attached = try XCTUnwrap(panel.screenshot)
        XCTAssertNotEqual(attached, first)
        XCTAssertEqual(try XCTUnwrap(NSBitmapImageRep(data: attached)).pixelsWide, 32)
        XCTAssertEqual(preview.image?.representations.first?.pixelsWide, 32)
        XCTAssertEqual(preview.image?.representations.first?.pixelsHigh, 16)
        XCTAssertFalse(preview.isHiddenOrHasHiddenAncestor)
        XCTAssertEqual(editor.string, "Playback stopped")
        XCTAssertEqual(name.stringValue, "Viewer")
        let remove = try XCTUnwrap(find("Remove Screenshot", in: root) as? NSButton)
        remove.performClick(nil)
        XCTAssertNil(preview.image)
        XCTAssertNil(panel.screenshot)
        XCTAssertEqual(editor.string, "Playback stopped")
    }

    @MainActor
    func testRemovingSavedAttachmentKeepsDraftTextAndDiagnosticsOptOut() throws {
        _ = NSApplication.shared
        let app = PlayerApp()
        app.window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 400), styleMask: [.titled],
                              backing: .buffered, defer: true)
        let bitmap = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 2, pixelsHigh: 2,
                                                    bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true,
                                                    isPlanar: false, colorSpaceName: .deviceRGB,
                                                    bytesPerRow: 0, bitsPerPixel: 0))
        let png = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
        let report = FeedbackReport(text: "Saved message", kind: .feature, reporterName: "",
                                    meta: .init(version: "1", build: "1", source: "example", os: "macOS",
                                                osVersion: "14", arch: "arm64", channel: "preview"),
                                    diagnostics: nil, screenshot: png)
        let form = FeedbackForm(privacy: "The screenshot is public.", reporterName: "",
                                draft: .init(token: "draft", report: report, message: "Saved for retry."))
        let panel = FeedbackPanel(app: app, client: .init(directory: ""), form: form)
        let root = try XCTUnwrap(panel.window.contentView)
        root.layoutSubtreeIfNeeded()
        func buttons(in view: NSView) -> [NSButton] {
            if let button = view as? NSButton { return [button] }
            return view.subviews.flatMap { buttons(in: $0) }
        }
        let controls = buttons(in: root)
        let remove = try XCTUnwrap(controls.first { $0.title == "Remove Screenshot" })
        let consent = try XCTUnwrap(controls.first { $0.title == "Include private diagnostics" })
        XCTAssertEqual(panel.captureButton.title, "Retake")
        XCTAssertEqual(panel.screenshot, png)
        XCTAssertFalse(remove.visibleRect.isEmpty)
        remove.performClick(nil)
        XCTAssertNil(panel.screenshot)
        XCTAssertEqual(panel.captureButton.title, "Capture Player Window")
        XCTAssertEqual(panel.descriptionView.string, report.text)
        XCTAssertEqual(panel.sendButton.title, "Retry")
        XCTAssertEqual(consent.state, .off)
    }

    private final class MockFeedbackService: FeedbackService, @unchecked Sendable {
        let lock = NSLock()
        var submittedIssue: FeedbackIssue?
        var formFailure: FeedbackClient.Failure?
        var videoFailure: FeedbackClient.Failure?
        private(set) var submittedToken: String?
        func selectVideo(_ url: URL) throws -> FeedbackVideo {
            if let videoFailure { throw videoFailure }
            return FeedbackVideo(kind: "mov", size: 128, digest: Array(repeating: 1, count: 32), source: url.path)
        }
        func detachVideo(_ token: String) throws -> String {
            if let videoFailure { throw videoFailure }
            return token + "-updated"
        }
        private var latest: FeedbackReport?
        var lastReport: FeedbackReport? {
            lock.lock()
            defer { lock.unlock() }
            return latest
        }
        private var submissions = 0
        var submissionCount: Int {
            lock.lock()
            defer { lock.unlock() }
            return submissions
        }
        var refreshCalls: [UInt64] = []
        var answerCalls: [(FeedbackProgress, Bool)] = []
        var forgetCalls: [UInt64] = []
        var sawMainThreadOnNetwork = false
        var refreshHandler: ((UInt64) throws -> FeedbackProgress)?
        var answerHandler: ((FeedbackProgress, Bool) throws -> FeedbackProgress)?

        func form() throws -> FeedbackForm {
            if let formFailure { throw formFailure }
            return FeedbackForm(privacy: "The screenshot is public.", reporterName: "", draft: nil)
        }

        func discard(_ token: String) throws {}

        func submit(_ report: FeedbackReport, token: String?) throws -> FeedbackIssue {
            lock.lock()
            defer { lock.unlock() }
            submissions += 1
            latest = report
            submittedToken = token
            guard let submittedIssue else { throw FeedbackClient.Failure(message: "Unexpected submit.") }
            return submittedIssue
        }

        func refresh(issue: UInt64) throws -> FeedbackProgress {
            if Thread.isMainThread {
                lock.lock(); sawMainThreadOnNetwork = true; lock.unlock()
            }
            lock.lock(); refreshCalls.append(issue); let handler = refreshHandler; lock.unlock()
            guard let handler else { throw FeedbackClient.Failure(message: "No refresh handler.") }
            return try handler(issue)
        }

        func answer(_ shown: FeedbackProgress, fixed: Bool) throws -> FeedbackProgress {
            if Thread.isMainThread {
                lock.lock(); sawMainThreadOnNetwork = true; lock.unlock()
            }
            lock.lock(); answerCalls.append((shown, fixed)); let handler = answerHandler; lock.unlock()
            guard let handler else { throw FeedbackClient.Failure(message: "No answer handler.") }
            return try handler(shown, fixed)
        }

        private var seen: [FeedbackProgress] = []
        var displayed: [FeedbackProgress] {
            lock.lock()
            defer { lock.unlock() }
            return seen
        }

        func releasesSeen(_ shown: [FeedbackProgress]) throws {
            lock.lock()
            defer { lock.unlock() }
            seen.append(contentsOf: shown)
        }

        func forget(issue: UInt64) throws {
            lock.lock(); forgetCalls.append(issue); lock.unlock()
        }
    }

    @MainActor
    func testGalleryRestoresPreviewsAndSendsOnlyTheRemainingFramesInOrder() throws {
        let app = PlayerApp()
        let initial = emptyPanel(for: app)
        defer { app.window.orderOut(nil) }
        let board = NSPasteboard.withUniqueName()
        defer { board.releaseGlobally() }
        for width in [12, 24, 36, 48, 60] {
            let image = try bitmap(width: width, height: 8)
            board.clearContents()
            XCTAssertTrue(board.setData(try XCTUnwrap(image.representation(using: .png, properties: [:])), forType: .png))
            XCTAssertTrue(initial.descriptionView.readSelection(from: board))
        }
        let frames = initial.screenshots
        XCTAssertEqual(try frames.map { try XCTUnwrap(NSBitmapImageRep(data: $0)).pixelsWide }, [12, 24, 36, 48])
        guard frames.count == 4 else { return }
        XCTAssertTrue(initial.addCapture.isHidden)
        let report = FeedbackReport(text: "Gallery", kind: .bug, reporterName: "",
                                    meta: .init(version: "1", build: "1", source: "example", os: "macOS",
                                                osVersion: "14", arch: "arm64", channel: "preview"),
                                    diagnostics: nil, screenshot: frames[0], extraScreenshots: Array(frames.dropFirst()))
        let form = FeedbackForm(privacy: "All screenshots are public.", reporterName: "",
                                draft: .init(token: "draft", report: report, message: "Retry"))
        let service = MockFeedbackService()
        let url = try XCTUnwrap(URL(string: "https://example.org/issues/17"))
        service.submittedIssue = FeedbackIssue(issueNumber: 17, issueUrl: url)
        let panel = FeedbackPanel(app: app, service: service, form: form)
        defer { panel.window.orderOut(nil) }
        XCTAssertEqual(panel.screenshot, frames[0])
        panel.nextScreenshot.performClick(nil)
        XCTAssertEqual(panel.screenshot, frames[1])
        func removal(_ view: NSView) -> NSButton? {
            if let button = view as? NSButton, button.title == "Remove Screenshot" { return button }
            for child in view.subviews {
                if let button = removal(child) { return button }
            }
            return nil
        }
        let root = try XCTUnwrap(panel.window.contentView)
        try XCTUnwrap(removal(root)).performClick(nil)
        XCTAssertEqual(panel.screenshot, frames[2])
        XCTAssertFalse(panel.addCapture.isHidden)
        panel.sendButton.performClick(nil)
        let deadline = Date().addingTimeInterval(5)
        while panel.issue == nil && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        XCTAssertEqual(panel.issue?.issueUrl, url)
        let sent = try XCTUnwrap(service.lastReport)
        XCTAssertEqual(sent.meta.channel, report.meta.channel)
        XCTAssertEqual(sent.meta.build, report.meta.build)
        XCTAssertEqual(sent.meta.source, report.meta.source)
        XCTAssertEqual(sent.screenshot, frames[0])
        XCTAssertEqual(sent.extraScreenshots, [frames[2], frames[3]])
        XCTAssertNil(sent.diagnostics)
    }

    func testUnsavedVideoRemovalDoesNotAccessStoredDraft() {
        let service = MockFeedbackService()
        service.videoFailure = FeedbackClient.Failure(message: "Stale draft")
        guard case .removed(nil) = FeedbackVideoChange.perform(service: service, url: nil, token: nil) else {
            return XCTFail("An unsaved selection should be removable without a draft")
        }
        guard case .failed("Stale draft") = FeedbackVideoChange.perform(service: service, url: nil, token: "old") else {
            return XCTFail("A saved draft must acknowledge removal")
        }
    }

    @MainActor
    func testPrivateVideoRemovalRotatesDraftTokenAndPreservesTextAndDiagnosticsOptOut() throws {
        let app = PlayerApp()
        _ = NSApplication.shared
        app.window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 400), styleMask: [.titled],
                              backing: .buffered, defer: false)
        defer { app.window.orderOut(nil) }
        let video = FeedbackVideo(kind: "mov", size: 128, digest: Array(repeating: 1, count: 32))
        let report = FeedbackReport(text: "Existing", kind: .bug, reporterName: "",
                                    meta: .init(version: "1", build: "1", source: "test", os: "macOS",
                                                osVersion: "14", arch: "arm64", channel: "preview"),
                                    diagnostics: nil, screenshot: nil, video: video)
        let form = FeedbackForm(privacy: "Video is private.", reporterName: "",
                                draft: .init(token: "draft", report: report, message: "Retry"))
        let service = MockFeedbackService()
        let url = try XCTUnwrap(URL(string: "https://example.org/issues/17"))
        service.submittedIssue = FeedbackIssue(issueNumber: 17, issueUrl: url)
        let panel = FeedbackPanel(app: app, service: service, form: form)
        defer { panel.window.orderOut(nil) }
        func waitForControls() {
            let deadline = Date().addingTimeInterval(5)
            while !panel.sendButton.isEnabled && Date() < deadline {
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            }
            XCTAssertTrue(panel.sendButton.isEnabled)
        }
        XCTAssertTrue(panel.videoButton.title.contains("MOV"))
        service.videoFailure = FeedbackClient.Failure(message: "Stale draft")
        panel.videoButton.performClick(nil)
        waitForControls()
        XCTAssertNotNil(panel.video)
        service.videoFailure = nil
        panel.videoButton.performClick(nil)
        waitForControls()
        XCTAssertNil(panel.video)
        panel.changeVideo(URL(fileURLWithPath: "private-title.mov"))
        waitForControls()
        XCTAssertEqual(panel.video?.kind, "mov")
        XCTAssertFalse(panel.videoButton.title.contains("private-title"))
        panel.videoButton.performClick(nil)
        waitForControls()
        panel.sendButton.performClick(nil)
        waitForControls()
        XCTAssertEqual(service.submittedToken, "draft-updated-updated")
        XCTAssertNil(service.lastReport?.video)
        XCTAssertNil(service.lastReport?.diagnostics)
        XCTAssertEqual(service.lastReport?.text, "Existing")
    }

    @MainActor
    func testSentIssueKeepsItsLinkAndHistoryWhenLocalReloadFails() throws {
        _ = NSApplication.shared
        let app = PlayerApp()
        app.window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 400), styleMask: [.titled],
                              backing: .buffered, defer: false)
        defer { app.window.orderOut(nil) }
        let saved = FeedbackProgress(issueNumber: 17, state: .available, revision: 2, version: "1.2.3")
        let form = FeedbackForm(history: [saved], privacy: "Public description", reporterName: "", draft: nil)
        let service = MockFeedbackService()
        let url = try XCTUnwrap(URL(string: "https://example.org/issues/17"))
        service.submittedIssue = FeedbackIssue(issueNumber: 17, issueUrl: url, historyWarning: "Earlier receipt kept.")
        service.formFailure = FeedbackClient.Failure(message: "Private read error")
        let panel = FeedbackPanel(app: app, service: service, form: form)
        defer { panel.window.orderOut(nil) }
        panel.descriptionView.string = "Playback stopped"
        panel.sendButton.performClick(nil)
        let deadline = Date().addingTimeInterval(5)
        while panel.issue == nil && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        XCTAssertEqual(service.submissionCount, 1)
        XCTAssertEqual(panel.issue?.issueUrl, url)
        XCTAssertEqual(panel.sendButton.title, "Open Issue")
        XCTAssertTrue(panel.sendButton.isEnabled)
        XCTAssertEqual(panel.history, [saved])
        func sentMessage(_ view: NSView) -> String? {
            if let field = view as? NSTextField, field.stringValue.contains("Feedback sent.") {
                return field.stringValue
            }
            for child in view.subviews {
                if let match = sentMessage(child) { return match }
            }
            return nil
        }
        let root = try XCTUnwrap(panel.window.contentView)
        let message = try XCTUnwrap(sentMessage(root))
        XCTAssertTrue(message.contains("Earlier receipt kept."))
        XCTAssertTrue(message.contains("Could not refresh My Feedback"))
        XCTAssertFalse(message.contains("Private read error"))
    }

    @MainActor
    func testMyFeedbackRefreshAnswerRevisionConflictForgetAndCloseWithoutNetwork() throws {
        _ = NSApplication.shared
        let app = PlayerApp()
        app.window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 400), styleMask: [.titled],
                              backing: .buffered, defer: false)
        defer { app.window.orderOut(nil) }

        let initial = FeedbackProgress(issueNumber: 17, state: .received, revision: 0, version: nil)
        let available = FeedbackProgress(issueNumber: 17, state: .available, revision: 2, version: "1.2.3")
        let returned = FeedbackProgress(issueNumber: 17, state: .returned, revision: 3, version: "1.2.3")
        let stale = FeedbackProgress(issueNumber: 17, state: .inProgress, revision: 1, version: nil)

        let service = MockFeedbackService()
        let form = FeedbackForm(history: [initial], privacy: "The screenshot is public.", reporterName: "", draft: nil)
        let panel = FeedbackPanel(app: app, service: service, form: form)
        let root = try XCTUnwrap(panel.window.contentView)

        func findButton(_ accessibilityLabel: String) -> NSButton? {
            func walk(_ view: NSView) -> NSButton? {
                if let button = view as? NSButton, button.accessibilityLabel() == accessibilityLabel {
                    return button
                }
                for child in view.subviews {
                    if let match = walk(child) { return match }
                }
                return nil
            }
            return walk(root)
        }

        func spinUntil(timeout: TimeInterval = 5, _ predicate: () -> Bool) {
            let deadline = Date().addingTimeInterval(timeout)
            while !predicate() && Date() < deadline {
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            }
            XCTAssertTrue(predicate(), "Timed out waiting for FeedbackPanel update")
        }

        // Opening the panel never touches the network.
        XCTAssertTrue(service.refreshCalls.isEmpty)
        XCTAssertTrue(service.answerCalls.isEmpty)
        XCTAssertEqual(panel.history, [initial])
        XCTAssertNil(findButton("Yes, fixed #17"))

        // 1) Refresh runs off main thread -> transitions to Available in 1.2.3.
        service.refreshHandler = { _ in available }
        try XCTUnwrap(findButton("Refresh #17")).performClick(nil)
        spinUntil { panel.history == [available] && service.displayed == [available] }
        XCTAssertFalse(service.sawMainThreadOnNetwork)
        XCTAssertNotNil(findButton("Yes, fixed #17"))
        XCTAssertNotNil(findButton("Still broken #17"))

        // 2) Revision regression / conflict leaves Available row intact.
        service.answerHandler = { _, _ in stale }
        try XCTUnwrap(findButton("Yes, fixed #17")).performClick(nil)
        spinUntil { findButton("Yes, fixed #17")?.isEnabled == true }
        XCTAssertEqual(panel.history, [available])

        // 3) Answer Still broken binds to the displayed revision and transitions to Returned.
        service.answerHandler = { shown, fixed in
            XCTAssertEqual(shown, available)
            XCTAssertFalse(fixed)
            return returned
        }
        try XCTUnwrap(findButton("Still broken #17")).performClick(nil)
        spinUntil { panel.history == [returned] }
        XCTAssertEqual(service.displayed, [available])
        XCTAssertNil(findButton("Yes, fixed #17"))

        // 4) Remove while a Refresh is in flight forgets locally and discards the late reply.
        let entered = DispatchSemaphore(value: 0)
        let release = DispatchSemaphore(value: 0)
        service.refreshHandler = { _ in
            entered.signal()
            _ = release.wait(timeout: .now() + 5)
            return FeedbackProgress(issueNumber: 17, state: .verified, revision: 4, version: "1.2.3")
        }
        try XCTUnwrap(findButton("Refresh #17")).performClick(nil)
        XCTAssertEqual(entered.wait(timeout: .now() + 5), .success)
        try XCTUnwrap(findButton("Remove #17")).performClick(nil)
        XCTAssertTrue(panel.history.isEmpty)
        XCTAssertEqual(service.forgetCalls, [17])
        release.signal()
        RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        XCTAssertTrue(panel.history.isEmpty)

        // 5) Closing the panel triggers zero additional network calls.
        let refreshBeforeClose = service.refreshCalls.count
        let answerBeforeClose = service.answerCalls.count
        panel.window.close()
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        XCTAssertEqual(service.refreshCalls.count, refreshBeforeClose)
        XCTAssertEqual(service.answerCalls.count, answerBeforeClose)
        XCTAssertFalse(service.sawMainThreadOnNetwork)
    }
}
