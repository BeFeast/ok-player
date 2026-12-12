import AppKit
import ImageIO
import SwiftUI
import UniformTypeIdentifiers
import XCTest
@testable import OKPlayerShell

/// The poster of an online History entry is looked up where the session caches it.
final class HistoryUrlPosterTests: XCTestCase {
    private func entry(_ url: String) -> HistoryEntry {
        HistoryEntry(source: MediaSource(kind: .url, location: url), title: "Talk", location: url,
                     position: 0, duration: 0, progress: 0, state: .progress, stateLabel: "",
                     whenLabel: "", updatedAtUnix: 1, resumeFrom: nil)
    }

    private func writeJPEG(to file: URL, width: Int, height: Int) throws {
        let context = try XCTUnwrap(CGContext(data: nil, width: width, height: height, bitsPerComponent: 8,
                                              bytesPerRow: 0, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue))
        context.setFillColor(red: 0.8, green: 0.2, blue: 0.2, alpha: 1)
        context.fill(CGRect(x: 0, y: 0, width: width, height: height))
        let image = try XCTUnwrap(context.makeImage())
        try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        let writer = try XCTUnwrap(CGImageDestinationCreateWithURL(file as CFURL, UTType.jpeg.identifier as CFString, 1, nil))
        CGImageDestinationAddImage(writer, image, nil)
        XCTAssertTrue(CGImageDestinationFinalize(writer))
    }

    func testAUrlEntryShowsThePosterTheSessionCachedAndNothingOtherwise() async throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("okp-url-poster-\(UUID().uuidString)", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let url = "https://youtu.be/abc123"
        let posters = HistoryPosters(directory: nil, urlPosterRoot: root)
        let path = try XCTUnwrap(posters.urlPosterPath(url))
        XCTAssertTrue(path.hasPrefix("continue-watching-posters/url-"), path)
        XCTAssertTrue(path.hasSuffix(".jpg"), path)

        let missing = await posters.image(for: entry(url), privateSession: false)
        XCTAssertNil(missing)

        try writeJPEG(to: root.appendingPathComponent(path), width: 64, height: 36)
        let found = await posters.image(for: entry(url), privateSession: true)
        XCTAssertEqual(found?.width, 64)
        XCTAssertEqual(found?.height, 36)

        let other = await posters.image(for: entry("https://youtu.be/other"), privateSession: false)
        XCTAssertNil(other)
    }

    @MainActor
    func testPrivateToggleRetainsOnlyTheCurrentPosterWhileLookupIsPending() throws {
        _ = NSApplication.shared
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let queue = DispatchQueue(label: "history-poster-test")
        let posters = HistoryPosters(urlPosterRoot: root, queue: queue)
        let url = "https://youtu.be/abc123"
        let path = try XCTUnwrap(posters.urlPosterPath(url))
        try writeJPEG(to: root.appendingPathComponent(path), width: 64, height: 36)

        var episode = entry(url)
        episode.resumeFrom = 7
        var isPrivate = false
        let session = RecordingHistorySession()
        session.answer = { _ in .history(result: .welcomeShelf(privateSession: isPrivate, entries: [episode])) }
        let model = ContinueWatchingModel(session: session.link) { _, _ in }
        model.onPrivacyChanged = posters.setPrivate
        model.refresh()
        var bounds: [String: HistoryControl] = [:]
        let host = NSHostingView(rootView: WelcomeView(model: model, posters: posters) { bounds = $0 })
        host.sizingOptions = []
        host.frame = CGRect(x: 0, y: 0, width: 880, height: 640)
        let window = NSWindow(contentRect: host.frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        window.alphaValue = 0
        window.orderFront(nil)
        func settle(until ready: () -> Bool) -> Bool {
            let deadline = Date().addingTimeInterval(3)
            repeat {
                host.layoutSubtreeIfNeeded()
                window.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while !ready() && Date() < deadline
            return ready()
        }
        let poster = "poster:\(episode.id)"
        XCTAssertTrue(settle { bounds[poster] != nil })
        let status = try XCTUnwrap(bounds["recording-status"]?.frame)

        // Hold the second cache read until both transitions have rendered.
        // The result must be independent of how quickly the disk responds.
        queue.suspend()
        defer { queue.resume() }
        isPrivate = true
        episode.resumeFrom = nil
        model.refresh()
        XCTAssertTrue(settle { bounds["recording-status"].map { $0.frame != status } == true })
        XCTAssertNotNil(bounds[poster], "Entering Private Session must not blank an existing poster")

        episode.updatedAtUnix += 1
        model.refresh()
        XCTAssertTrue(settle { bounds[poster] == nil && bounds["featured-preview"] != nil },
                      "The previous revision must not show through a new request")
    }
}
