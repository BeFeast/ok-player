import AppKit
import XCTest
@testable import OKPlayerShell

final class ScreenshotTests: XCTestCase {
    static let fixtures: Set<String> = [
        "screenshots/command-save-clean.json",
        "screenshots/command-save-with-subtitles.json",
        "screenshots/command-copy-frame.json",
        "screenshots/command-consume-clipboard.json",
        "screenshots/command-set-settings.json",
        "screenshots/query-screenshot-settings.json",
        "screenshots/query-reply-screenshot-settings.json",
        "screenshots/reply-started.json",
        "screenshots/reply-done.json",
        "screenshots/reply-unavailable.json",
        "screenshots/events-screenshots.json",
    ]

    func testScreenshotProtocolDocumentsRoundTrip() throws {
        let commands: [String: Command] = [
            "screenshots/command-save-clean.json": .screenshot(action: .saveClean),
            "screenshots/command-save-with-subtitles.json": .screenshot(action: .saveWithSubtitles),
            "screenshots/command-copy-frame.json": .screenshot(action: .copyFrame),
            "screenshots/command-consume-clipboard.json": .screenshot(action: .consumeClipboard(requestId: 4_611_686_018_427_387_905)),
            "screenshots/command-set-settings.json": .screenshot(action: .setSettings(
                format: .jpeg,
                directory: "/Users/example/Pictures/Captures",
                resetDirectory: false
            )),
        ]
        for (name, command) in commands {
            let envelope = CommandEnvelope(command: command)
            XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, name), envelope, name)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(name), name)
        }

        let queryEnvelope = QueryEnvelope(query: .screenshotSettings)
        XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, "screenshots/query-screenshot-settings.json"), queryEnvelope)
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(queryEnvelope),
            try GoldenFixtures.object("screenshots/query-screenshot-settings.json")
        )

        let defaultSettings = ScreenshotSettingsView(
            format: .png,
            availableFormats: ScreenshotFormatOption.defaultOptions,
            configuredDirectory: nil,
            effectiveDirectory: "/Users/example/Pictures/OK Player",
            defaultDirectory: "/Users/example/Pictures/OK Player",
            canResetDirectory: false
        )
        let queryReply = try GoldenFixtures.decode(QueryReply.self, "screenshots/query-reply-screenshot-settings.json")
        XCTAssertEqual(queryReply.result, .screenshotSettings(settings: defaultSettings))
        XCTAssertEqual(
            try GoldenFixtures.encodedObject(queryReply),
            try GoldenFixtures.object("screenshots/query-reply-screenshot-settings.json")
        )

        let updatedSettings = ScreenshotSettingsView(
            format: .jpeg,
            availableFormats: ScreenshotFormatOption.defaultOptions,
            configuredDirectory: "/Users/example/Pictures/Captures",
            effectiveDirectory: "/Users/example/Pictures/Captures",
            defaultDirectory: "/Users/example/Pictures/OK Player",
            canResetDirectory: true
        )
        let replies: [String: DispatchResult] = [
            "screenshots/reply-started.json": .screenshot(result: .started(requestId: 4_611_686_018_427_387_905)),
            "screenshots/reply-done.json": .screenshot(result: .done(settings: updatedSettings)),
            "screenshots/reply-unavailable.json": .screenshot(result: .unavailable(message: "Open media first")),
        ]
        for (name, expected) in replies {
            let reply = try GoldenFixtures.decode(DispatchReply.self, name)
            XCTAssertEqual(reply.schemaVersion, SessionJSON.schemaVersion, name)
            XCTAssertEqual(reply.result, expected, name)
        }

        let batch = try GoldenFixtures.decode(EventBatch.self, "screenshots/events-screenshots.json")
        XCTAssertEqual(batch.events, [
            .screenshot(event: .captureDispatched(requestId: 4_611_686_018_427_387_905)),
            .screenshot(event: .saved(
                requestId: 4_611_686_018_427_387_905,
                path: "/Users/example/Pictures/OK Player/clip-00m04s-1700000000000.png",
                displayPath: "/Users/example/Pictures/OK Player/clip-00m04s-1700000000000.png",
                mode: .withSubtitles,
                format: .png
            )),
            .screenshot(event: .clipboardReady(
                requestId: 4_611_686_018_427_387_906,
                path: "/Users/example/Library/Caches/uk.oklabs.ok-player/screenshots/.ok-player-clipboard-frame-1.png"
            )),
            .screenshot(event: .canceled(requestId: 4_611_686_018_427_387_907, message: "Screenshot canceled")),
            .screenshot(event: .failed(
                requestId: 4_611_686_018_427_387_908,
                message: "Couldn't save screenshot to /readonly: permission denied"
            )),
            .screenshot(event: .settingsChanged),
        ])
    }

    func testScreenshotControllerClipboardAlwaysConsumesTempFileAndReportsFailures() throws {
        _ = NSApplication.shared
        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("okp-screenshot-ctrl-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let pngPath = tempDir.appendingPathComponent("frame.png")
        let rep = try XCTUnwrap(NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: 16,
            pixelsHigh: 12,
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .calibratedRGB,
            bytesPerRow: 0,
            bitsPerPixel: 0
        ))
        let pngBytes = try XCTUnwrap(rep.representation(using: .png, properties: [:]))
        try pngBytes.write(to: pngPath)

        let controller = ScreenshotController()
        var dispatched: [Command] = []
        var plainToasts: [String] = []
        var clipboardToasts: [(String, Bool)] = []
        var pasteboardResult = true
        controller.dispatch = { command in
            dispatched.append(command)
            return .applied
        }
        controller.writeImageToPasteboard = { data, image in
            XCTAssertEqual(data, pngBytes)
            XCTAssertGreaterThan(image.size.width, 0)
            return pasteboardResult
        }
        controller.showToast = { plainToasts.append($0) }
        controller.showClipboardToast = { text, image in clipboardToasts.append((text, image != nil)) }

        controller.handle(.clipboardReady(requestId: 42, path: pngPath.path))
        XCTAssertEqual(dispatched, [.screenshot(action: .consumeClipboard(requestId: 42))])
        XCTAssertEqual(clipboardToasts.count, 1)
        XCTAssertEqual(clipboardToasts[0].0, "Frame copied")
        XCTAssertTrue(clipboardToasts[0].1)
        XCTAssertTrue(plainToasts.isEmpty)

        // Pasteboard write failure still consumes the temp file and toasts explicitly.
        pasteboardResult = false
        controller.handle(.clipboardReady(requestId: 43, path: pngPath.path))
        XCTAssertEqual(dispatched.last, .screenshot(action: .consumeClipboard(requestId: 43)))
        XCTAssertEqual(plainToasts, ["Couldn’t copy the frame"])
    }

    func testScreenshotControllerOscButtonEnablementAndEvents() throws {
        _ = NSApplication.shared
        let controller = ScreenshotController()
        XCTAssertFalse(controller.button.isEnabled)

        var nudged = 0
        var settingsRefreshed = 0
        var savedCalls: [(String, String)] = []
        var toasts: [String] = []
        controller.onCaptureDispatched = { nudged += 1 }
        controller.onSettingsChanged = { settingsRefreshed += 1 }
        controller.showSavedToast = { path, displayPath, _ in savedCalls.append((path, displayPath)) }
        controller.showToast = { toasts.append($0) }
        controller.dispatch = { _ in .screenshot(result: .unavailable(message: "Open media first")) }

        controller.saveClean()
        XCTAssertEqual(toasts, ["Open media first"])

        var snapshot = SessionSnapshot()
        snapshot.status = .paused
        snapshot.source = MediaSource(kind: .local, location: "/tmp/clip.mkv")
        snapshot.video = VideoGeometry(width: 640, height: 360, displayAspect: 16.0 / 9.0)
        controller.sessionChanged(snapshot)
        XCTAssertTrue(controller.button.isEnabled)

        snapshot.video = nil
        controller.sessionChanged(snapshot)
        XCTAssertFalse(controller.button.isEnabled)

        controller.handle(.captureDispatched(requestId: 10))
        controller.handle(.saved(
            requestId: 10,
            path: "/Users/example/Pictures/OK Player/clip.png",
            displayPath: "~/Pictures/OK Player/clip.png",
            mode: .clean,
            format: .png
        ))
        controller.handle(.settingsChanged)
        controller.handle(.failed(requestId: 11, message: "Permission denied"))

        XCTAssertEqual(nudged, 1)
        XCTAssertEqual(settingsRefreshed, 1)
        XCTAssertEqual(savedCalls.count, 1)
        XCTAssertEqual(savedCalls[0].0, "/Users/example/Pictures/OK Player/clip.png")
        XCTAssertEqual(toasts.last, "Permission denied")
    }

    func testToastViewInteractiveRevealHitTestOnlyAcceptsActionButton() {
        _ = NSApplication.shared
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 640, height: 200))
        let toastView = ToastView(frame: NSRect(x: 40, y: 120, width: 560, height: 48))
        host.addSubview(toastView)

        var revealed: [String] = []
        toastView.onReveal = { revealed.append($0) }

        toastView.show("Volume 80%")
        host.layoutSubtreeIfNeeded()
        XCTAssertNil(toastView.hitTest(NSPoint(x: 320, y: 144)), "plain toasts must never take clicks")

        toastView.showContent(Toast.Content(
            text: "Saved to ~/Pictures/OK Player/shot.png",
            prefix: "Saved to",
            actionLabel: "~/Pictures/OK Player/shot.png",
            revealPath: "/Users/example/Pictures/OK Player/shot.png",
            thumbnail: nil
        ))
        host.layoutSubtreeIfNeeded()
        let buttonCenterInHost = toastView.actionButton.convert(
            NSPoint(x: toastView.actionButton.bounds.midX, y: toastView.actionButton.bounds.midY),
            to: host
        )
        XCTAssertTrue(toastView.hitTest(buttonCenterInHost) === toastView.actionButton)
        let outsideInHost = NSPoint(x: 45, y: 122)
        XCTAssertNil(toastView.hitTest(outsideInHost), "clicks outside the reveal link pass through")

        toastView.actionButton.performClick(nil)
        XCTAssertEqual(revealed, ["/Users/example/Pictures/OK Player/shot.png"])

        toastView.show("Plain notice")
        host.layoutSubtreeIfNeeded()
        XCTAssertNil(toastView.revealPath)
        XCTAssertNil(toastView.hitTest(buttonCenterInHost))

        let layer = StatusLayer()
        var observedVisible = false
        var observedText = ""
        layer.onToast = { text in
            observedVisible = !layer.toastView.isHidden
            observedText = layer.toastView.label.stringValue
            XCTAssertEqual(text, "Volume 95%")
        }
        layer.show(toast: "Volume 95%")
        XCTAssertTrue(observedVisible, "toastView must be visible before onToast notifies observers")
        XCTAssertEqual(observedText, "Volume 95%")
    }

    func testVideoSettingsPaneReflectsStateAndEmitsActions() {
        _ = NSApplication.shared
        let initial = ScreenshotSettingsView(
            format: .png,
            availableFormats: ScreenshotFormatOption.defaultOptions,
            configuredDirectory: nil,
            effectiveDirectory: "/Users/example/Pictures/OK Player",
            defaultDirectory: "/Users/example/Pictures/OK Player",
            canResetDirectory: false
        )
        let pane = VideoSettingsPane(view: initial)
        var formats: [ScreenshotFormat] = []
        var chooses = 0
        var resets = 0
        pane.onSelectFormat = { formats.append($0) }
        pane.onChooseDirectory = { chooses += 1 }
        pane.onResetDirectory = { resets += 1 }

        XCTAssertEqual(pane.formatControl.selectedSegment, 0)
        XCTAssertFalse(pane.resetDirectoryButton.isEnabled)
        XCTAssertEqual(pane.directoryValueLabel.stringValue, "/Users/example/Pictures/OK Player")

        pane.formatControl.selectedSegment = 1
        _ = NSApp.sendAction(pane.formatControl.action!, to: pane.formatControl.target, from: pane.formatControl)
        pane.chooseDirectoryButton.performClick(nil)

        let custom = ScreenshotSettingsView(
            format: .webp,
            availableFormats: ScreenshotFormatOption.defaultOptions,
            configuredDirectory: "/Users/example/Captures",
            effectiveDirectory: "/Users/example/Captures",
            defaultDirectory: "/Users/example/Pictures/OK Player",
            canResetDirectory: true
        )
        pane.show(custom, problem: "Folder is read-only")
        XCTAssertEqual(pane.formatControl.selectedSegment, 2)
        XCTAssertTrue(pane.resetDirectoryButton.isEnabled)
        XCTAssertFalse(pane.problemLabel.isHidden)
        pane.resetDirectoryButton.performClick(nil)

        XCTAssertEqual(formats, [.jpeg])
        XCTAssertEqual(chooses, 1)
        XCTAssertEqual(resets, 1)
    }
}
