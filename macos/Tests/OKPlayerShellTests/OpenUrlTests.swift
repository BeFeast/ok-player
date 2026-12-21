import AppKit
import XCTest
@testable import OKPlayerShell

@MainActor
final class OpenUrlTests: XCTestCase {
    private final class SheetLayoutProbe: NSView {
        var onMeasure: () -> Void = {}
        override var fittingSize: NSSize {
            onMeasure()
            return frame.size
        }
    }

    func testCorrectedCandidateStartsBeforeLayoutAndValidOpenSkipsResizing() throws {
        let url = "https://www.youtube.com/watch?v=SampleVid01"
        var events: [String] = []
        let panel = OpenURLPanel(
            state: OpenUrlStateView(ytDlpAvailable: true, ytDlpHint: "", placeholder: ""),
            planURL: { $0 == url ? .playResolved(url: url) : .invalid(message: "Invalid URL") },
            onCandidateChanged: { events.append($0 == url ? "candidate" : "cancel") },
            onOpen: { events.append("open " + $0) }
        )
        XCTAssertFalse(panel.submit())
        XCTAssertNotNil(panel.inlineErrorText)
        let content = try XCTUnwrap(panel.window.contentView)
        let probe = SheetLayoutProbe(frame: content.bounds)
        panel.window.contentView = probe
        probe.addSubview(content)
        panel.urlField.stringValue = url
        probe.onMeasure = { events.append("measure") }

        panel.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: panel.urlField))
        XCTAssertEqual(events.first, "candidate")
        XCTAssertTrue(events.contains("measure"))
        XCTAssertNil(panel.inlineErrorText)

        events.removeAll()
        XCTAssertTrue(panel.submit())
        XCTAssertEqual(events, ["open " + url])
    }

    func testPastedCandidateIsCancelledWithoutOpeningOrInspectingClipboardOnLaunch() {
        let url = "https://www.youtube.com/watch?v=SampleVid02"
        var candidates: [String?] = []
        var reads = 0
        let panel = OpenURLPanel(
            state: OpenUrlStateView(ytDlpAvailable: true, ytDlpHint: "", placeholder: ""),
            pasteboardText: { reads += 1; return url },
            planURL: { _ in XCTFail("Cancel should not plan an open"); return .invalid(message: "") },
            onCandidateChanged: { candidates.append($0) },
            onOpen: { _ in XCTFail("Cancel should not open media") }
        )
        XCTAssertEqual(reads, 0)
        XCTAssertTrue(candidates.isEmpty)
        panel.pasteFromClipboard()
        panel.cancel()
        XCTAssertEqual(reads, 1)
        XCTAssertEqual(candidates, [url, nil])
    }

    func testOpenURLPanelValidSubmissionOpensCanonicalURL() {
        var opened: [String] = []
        let state = OpenUrlStateView(
            ytDlpAvailable: true,
            ytDlpHint: "Web page links (YouTube, X and others) open via yt-dlp.",
            placeholder: "https://example.com/video.mkv"
        )
        let panel = OpenURLPanel(
            state: state,
            planURL: { text in .playDirect(url: text.trimmingCharacters(in: .whitespaces)) },
            onOpen: { opened.append($0) }
        )
        panel.urlField.stringValue = "  https://example.com/clip.mp4  "
        XCTAssertTrue(panel.submit())
        XCTAssertEqual(opened, ["https://example.com/clip.mp4"])
        XCTAssertNil(panel.inlineErrorText)
    }

    func testOpenURLPanelInvalidAndMissingToolingShowInlineErrorWithoutOpening() {
        var opened: [String] = []
        let state = OpenUrlStateView(
            ytDlpAvailable: false,
            ytDlpHint: "Web page links (YouTube, X and others) need yt-dlp, which isn't installed.",
            placeholder: "https://example.com/video.mkv"
        )
        let panel = OpenURLPanel(
            state: state,
            planURL: { text in
                if text.contains("youtube.com") {
                    return .toolingMissing(
                        url: text,
                        message: "YouTube and X links need yt-dlp — install it to open them."
                    )
                }
                return .invalid(message: "Enter a valid stream URL")
            },
            onOpen: { opened.append($0) }
        )

        panel.urlField.stringValue = "not a url"
        XCTAssertFalse(panel.submit())
        XCTAssertEqual(panel.inlineErrorText, "Enter a valid stream URL")
        XCTAssertTrue(opened.isEmpty)

        panel.urlField.stringValue = "https://www.youtube.com/watch?v=abc123"
        XCTAssertFalse(panel.submit())
        XCTAssertEqual(panel.inlineErrorText, "YouTube and X links need yt-dlp — install it to open them.")
        XCTAssertTrue(opened.isEmpty)

        // Editing clears the inline error.
        panel.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: panel.urlField))
        XCTAssertNil(panel.inlineErrorText)
    }

    func testOpenURLPanelPasteFillsFieldAndClearsError() throws {
        let state = OpenUrlStateView(
            ytDlpAvailable: true,
            ytDlpHint: "Web page links (YouTube, X and others) open via yt-dlp.",
            placeholder: "https://example.com/video.mkv"
        )
        let panel = OpenURLPanel(
            state: state,
            pasteboardText: { "  https://example.com/pasted.mp4\n" },
            planURL: { _ in .invalid(message: "Enter a valid stream URL") },
            onOpen: { _ in }
        )
        XCTAssertFalse(panel.submit())
        XCTAssertNotNil(panel.inlineErrorText)

        let root = try XCTUnwrap(panel.window.contentView)
        root.layoutSubtreeIfNeeded()
        let field = panel.urlField.convert(panel.urlField.bounds, to: root)
        let paste = panel.pasteButton.convert(panel.pasteButton.bounds, to: root)
        XCTAssertEqual(field.midY, paste.midY, accuracy: 1)
        XCTAssertGreaterThan(field.width, 210)
        XCTAssertLessThan(field.maxX, paste.minX)
        XCTAssertTrue(root.bounds.contains(paste))
        panel.pasteButton.performClick(nil)
        XCTAssertEqual(panel.urlField.stringValue, "https://example.com/pasted.mp4")
        XCTAssertNil(panel.inlineErrorText)
    }

    func testFileDropViewHandlesWebURLDropsWithoutAffectingFileDrops() {
        let drop = FileDropView(content: NSView())
        var droppedLinks: [String] = []
        drop.acceptsURLText = { $0.hasPrefix("https://") }
        drop.performURLText = {
            droppedLinks.append($0)
            return true
        }

        XCTAssertEqual(drop.enterURLText("not-a-url"), [])
        XCTAssertTrue(drop.highlight.isHidden)

        XCTAssertEqual(drop.enterURLText("https://example.com/stream.mp4"), .copy)
        XCTAssertFalse(drop.highlight.isHidden)
        XCTAssertTrue(drop.dropURLText("https://example.com/stream.mp4"))
        XCTAssertTrue(drop.highlight.isHidden)
        XCTAssertEqual(droppedLinks, ["https://example.com/stream.mp4"])
    }

    func testDropPayloadExtractsWebURLWhenNoLocalFilesPresent() {
        let pasteboard = NSPasteboard.withUniqueName()
        defer { pasteboard.releaseGlobally() }

        pasteboard.clearContents()
        pasteboard.setString("https://example.com/dragged.mp4", forType: .string)
        XCTAssertEqual(DropPayload.urls(from: pasteboard), [])
        XCTAssertEqual(DropPayload.webURLText(from: pasteboard), "https://example.com/dragged.mp4")

        // When a local file URL is present, file drop wins and webURLText is nil.
        pasteboard.clearContents()
        let fileURL = FileManager.default.temporaryDirectory.appendingPathComponent("local-clip.mp4")
        pasteboard.writeObjects([fileURL as NSURL])
        XCTAssertEqual(DropPayload.urls(from: pasteboard).map(\.path), [fileURL.path])
        XCTAssertNil(DropPayload.webURLText(from: pasteboard))
    }

    func testSessionClientOpenUrlQueriesAndConfigureUrlResolver() throws {
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("okp-open-url-test-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let config = SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: tempDir.appendingPathComponent("data").path,
            configDir: tempDir.appendingPathComponent("config").path,
            cacheDir: tempDir.appendingPathComponent("cache").path,
            shellCommands: ["open-url"]
        )
        let client = try SessionClient(config: config)

        XCTAssertEqual(
            client.dispatch(.configureUrlResolver(mode: .missing)),
            .applied
        )
        guard case .openUrlState(let missingState)? = client.query(.openUrlState) else {
            return XCTFail("expected open_url_state")
        }
        XCTAssertFalse(missingState.ytDlpAvailable)
        XCTAssertTrue(missingState.ytDlpHint.contains("yt-dlp"))

        guard case .openUrlPlan(let missingPlan)? = client.query(.planOpenUrl(text: "https://www.youtube.com/watch?v=test123")) else {
            return XCTFail("expected open_url_plan")
        }
        guard case .toolingMissing(let url, let message) = missingPlan else {
            return XCTFail("expected toolingMissing, got \(missingPlan)")
        }
        XCTAssertEqual(url, "https://www.youtube.com/watch?v=test123")
        XCTAssertTrue(message.contains("yt-dlp"))

        guard case .openUrlPlan(let directPlan)? = client.query(.planOpenUrl(text: "https://example.com/clip.mp4")) else {
            return XCTFail("expected open_url_plan")
        }
        XCTAssertEqual(directPlan, .playDirect(url: "https://example.com/clip.mp4"))

        guard case .openUrlPlan(let invalidPlan)? = client.query(.planOpenUrl(text: "just some words")) else {
            return XCTFail("expected open_url_plan")
        }
        XCTAssertEqual(invalidPlan, .invalid(message: "Enter a valid stream URL"))
    }
}
