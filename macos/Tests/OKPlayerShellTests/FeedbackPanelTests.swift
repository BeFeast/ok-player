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
                                draft: .init(token: "draft", report: report, message: "Saved for retry."),
                                sendLabel: "Send as New Report")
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
        XCTAssertEqual(panel.sendButton.title, "Send as New Report")
        XCTAssertEqual(consent.state, .off)
    }
}
