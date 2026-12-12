import AppKit
import XCTest
@testable import OKPlayerShell

final class FeedbackPanelTests: XCTestCase {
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
}
