import AppKit
import ImageIO
import MediaPlayer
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
        let hidden = await posters.image(for: entry(url), privateSession: true)
        XCTAssertNil(hidden)
        let found = await posters.image(for: entry(url), privateSession: false)
        XCTAssertEqual(found?.width, 64)
        XCTAssertEqual(found?.height, 36)

        let other = await posters.image(for: entry("https://youtu.be/other"), privateSession: false)
        XCTAssertNil(other)

        // The session stores a better frame, then the entry leaves History.
        let file = root.appendingPathComponent(path)
        try writeJPEG(to: file, width: 128, height: 72)
        try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSinceNow: 60)],
                                              ofItemAtPath: file.path)
        let replaced = await posters.image(for: entry(url), privateSession: false)
        XCTAssertEqual(replaced?.width, 128)
        try FileManager.default.removeItem(at: file)
        let removed = await posters.image(for: entry(url), privateSession: false)
        XCTAssertNil(removed)
    }

    func testOfflineLookupRecoversLegacyYouTubePosterAndSharesItAcrossLinks() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? files.removeItem(at: root) }
        let posters = HistoryPosters(urlPosterRoot: root)
        let watch = "https://www.youtube.com/watch?v=SampleVid01"
        let shorts = "https://www.youtube.com/shorts/SampleVid01"
        let canonical = root.appendingPathComponent(try XCTUnwrap(posters.urlPosterPath(watch)))
        // v2 exact-URL hash for https://youtu.be/SampleVid01, from before aliases were shared.
        let old = canonical.deletingLastPathComponent()
            .appendingPathComponent("url-e97b7dc759570dfe27a523a92dbcbafa3b9346353cf31d8ca5219d9848b46ee9.jpg")
        let unrelated = root.appendingPathComponent("other.jpg")
        try writeJPEG(to: unrelated, width: 128, height: 72)
        try files.createDirectory(at: canonical.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data("broken".utf8).write(to: canonical)
        try files.createSymbolicLink(at: old, withDestinationURL: unrelated)
        let rejected = await posters.urlImage(watch)
        XCTAssertNil(rejected)
        try files.removeItem(at: old)
        try writeJPEG(to: old, width: 640, height: 360)
        let recovered = await posters.urlImage(watch)
        XCTAssertEqual(recovered?.width, 640)
        XCTAssertEqual(try Data(contentsOf: canonical), Data("broken".utf8))
        try files.removeItem(at: old)
        let shared = await posters.urlImage(shorts)
        XCTAssertEqual(shared?.width, 640)
        let different = await posters.urlImage("https://youtu.be/SampleVid02")
        XCTAssertNil(different)
        posters.setPrivate(true)
        let hidden = await posters.urlImage(watch)
        XCTAssertNil(hidden)
        posters.setPrivate(false)
        let cleared = await posters.urlImage(shorts)
        XCTAssertNil(cleared)
    }

    @MainActor
    func testNowPlayingObservesALateLegacyPosterInTheActiveProfile() async throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? files.removeItem(at: root) }
        let reader = DispatchQueue(label: "now-playing-late-poster-test")
        let active = root.appendingPathComponent("active")
        let posters = HistoryPosters(urlPosterRoot: active, queue: reader)
        let url = "https://www.youtube.com/watch?v=fixture0001"
        let alias = "https://youtu.be/fixture0001"
        let current = try XCTUnwrap(posters.urlPosterPath(url))
        let legacy = try XCTUnwrap(posters.urlPosterPath(url, index: 1))
        XCTAssertNotEqual(current, legacy)
        try writeJPEG(to: root.appendingPathComponent("other").appendingPathComponent(current), width: 80, height: 45)
        let target = active.appendingPathComponent(legacy)
        try files.createDirectory(at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
        let staging = root.appendingPathComponent("thumbnail.jpg")
        try writeJPEG(to: staging, width: 128, height: 72)
        let center = RecordingNowPlayingCenter()
        let system = SystemIntegration(session: { _ in .noOp }, open: { _ in }, nowPlayingCenter: center,
                                       remoteSource: FakeRemoteCommandSource(), power: FakePowerAssertions(),
                                       recentList: FakeRecentDocumentList(), artwork: nil, clock: { 0 })
        let video = Snapshots.media(.paused, path: url, kind: .url, duration: nil)
        let started = expectation(description: "requested once")
        let received = expectation(description: "poster arrived without another session update")
        var result: CGImage?
        system.artworkLoader = { request in
            started.fulfill()
            return await request.load(posters: posters, music: nil)
        }
        system.onArtwork = { source, picture in
            guard source == video.source else { return }
            result = picture
            received.fulfill()
        }
        defer { system.shutdown() }
        system.update(video)
        await fulfillment(of: [started], timeout: 2)
        reader.sync {}
        try await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertNil(center.last?.info?[MPMediaItemPropertyArtwork])
        try files.moveItem(at: staging, to: target)
        await fulfillment(of: [received], timeout: 3)
        let image = try XCTUnwrap(result)
        XCTAssertEqual(image.width, 128)
        let art = try XCTUnwrap(center.last?.info?[MPMediaItemPropertyArtwork] as? MPMediaItemArtwork)
        XCTAssertEqual(art.bounds.size, CGSize(width: 128, height: 72))
        try files.removeItem(at: target)
        let fromHistory = await posters.image(for: entry(alias), privateSession: false)
        XCTAssertTrue(fromHistory === image, "one decoded image shared by the active profile")
        XCTAssertFalse(files.fileExists(atPath: active.appendingPathComponent(current).path))
    }

    @MainActor
    func testLateURLPosterAppearsOnMountedHomeWithoutAnotherHistoryQuery() throws {
        _ = NSApplication.shared
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        defer { try? files.removeItem(at: root) }
        let reader = DispatchQueue(label: "history-late-poster-test")
        let posters = HistoryPosters(urlPosterRoot: root, queue: reader)
        let latest = entry("https://youtu.be/SampleVid01")
        let ready = entry("https://youtu.be/SampleVid02")
        let readyPath = try XCTUnwrap(posters.urlPosterPath(ready.source.location))
        let latePath = try XCTUnwrap(posters.urlPosterPath(latest.source.location))
        try writeJPEG(to: root.appendingPathComponent(readyPath), width: 64, height: 36)
        let session = RecordingHistorySession()
        session.answer = { _ in .history(result: .welcomeShelf(privateSession: false, entries: [latest, ready])) }
        let model = ContinueWatchingModel(session: session.link) { _, _ in XCTFail("Unexpected playback") }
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
        func settle(_ condition: () -> Bool) -> Bool {
            let deadline = Date().addingTimeInterval(3)
            repeat {
                host.layoutSubtreeIfNeeded()
                window.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while !condition() && Date() < deadline
            return condition()
        }

        XCTAssertTrue(settle { bounds["featured-preview"] != nil && bounds["poster:" + ready.id] != nil })
        reader.sync {}
        RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        XCTAssertNil(bounds["poster:" + latest.id])
        // The session publishes a complete JPEG by renaming a staged file.
        let staged = root.appendingPathComponent("incoming.jpg")
        try writeJPEG(to: staged, width: 128, height: 72)
        try files.moveItem(at: staged, to: root.appendingPathComponent(latePath))
        XCTAssertTrue(settle { bounds["poster:" + latest.id] != nil })
        XCTAssertEqual(session.queries.count, 1)
        XCTAssertTrue(session.actions.isEmpty)
    }

    @MainActor
    func testPrivateToggleHidesEvenAnAlreadyLoadedPosterWhileLookupIsPending() throws {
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
        XCTAssertNotNil(bounds["recording-status"])

        // Hold the second cache read until both transitions have rendered.
        // The result must be independent of how quickly the disk responds.
        queue.suspend()
        defer { queue.resume() }
        isPrivate = true
        episode.resumeFrom = nil
        model.refresh()
        XCTAssertTrue(settle { bounds[poster] == nil && bounds["featured-preview"] == nil })
        XCTAssertTrue(model.entries.isEmpty)

        isPrivate = false
        episode.updatedAtUnix += 1
        model.refresh()
        XCTAssertTrue(settle { bounds[poster] == nil && bounds["featured-preview"] != nil },
                      "The previous revision must not show through a new request")
    }
}
