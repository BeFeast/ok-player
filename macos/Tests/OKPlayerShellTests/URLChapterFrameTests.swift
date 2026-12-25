import AppKit
import XCTest
@testable import OKPlayerShell

final class URLChapterFrameTests: XCTestCase {
    private let page = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=0123456789a")
    private let chapters = ChaptersView(chapters: [
        ChapterRow(index: 0, time: 0, title: "Night", timeLabel: "00:00", isCurrent: true),
        ChapterRow(index: 1, time: 2, title: "Day", timeLabel: "00:02", isCurrent: false),
    ], currentIndex: 0, chaptersHeading: "CHAPTERS · 2")

    func testReplayCompletionFillsTheOpenPanelWithoutReopeningThePage() throws {
        _ = NSApplication.shared
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path,
            configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path,
            hwdec: "no", mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")]))
        defer { client.close() }
        XCTAssertEqual(client.query(.chapterFrames), .chapterFrames(replayPath: nil, frames: []))

        let replay = root.appendingPathComponent("talk.y4m")
        var bytes = Data("YUV4MPEG2 W64 H36 F10:1 Ip A1:1 C420jpeg\n".utf8)
        for frame in 0..<40 {
            bytes.append(Data("FRAME\n".utf8))
            // A black opening, then mid-grey in the first chapter and a
            // bright second scene. A zero-time sample misses the first scene.
            let luma: UInt8 = frame < 8 ? 16 : (frame < 20 ? 100 : 210)
            bytes.append(Data(repeating: luma, count: 64 * 36))
            bytes.append(Data(repeating: 128, count: 64 * 36 / 2))
        }
        try bytes.write(to: replay)
        let controller = UpNextController()
        controller.bookmarkThumbnails.setCacheDirectory(root)
        let panel = controller.panel
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 316, height: 450),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = panel
        var snapshot = SessionSnapshot(status: .playing, source: page, duration: 4)
        var path: String?
        var requests = 0
        var view = chapters
        controller.query = {
            switch $0 {
            case .chapters: return .chapters(view: view)
            case .chapterFrames:
                requests += 1
                return .chapterFrames(replayPath: path, frames: [])
            default: return nil
            }
        }
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot)
        XCTAssertEqual(requests, 0, "The hidden panel must not request page frames.")
        controller.registryCommandRan()
        panel.select(.chapters)
        window.layoutIfNeeded()
        let rows = panel.chaptersPane.chapterRows
        XCTAssertEqual(rows.count, 2)
        XCTAssertTrue(rows.allSatisfy { !$0.hasDecodedThumbnail })
        let before = rows.map { $0.frame }
        path = replay.path
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot, framesChanged: true)
        let deadline = Date().addingTimeInterval(14)
        while Date() < deadline && rows.contains(where: { !$0.hasDecodedThumbnail }) {
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        window.layoutIfNeeded()
        let first = try XCTUnwrap(rows.first?.decodedImage?.tiffRepresentation)
        let last = try XCTUnwrap(rows.last?.decodedImage?.tiffRepresentation)
        XCTAssertNotEqual(first, last, "Each chapter should show its own scene.")
        let opening = try XCTUnwrap(NSBitmapImageRep(data: first)?.colorAt(x: 4, y: 4)?.usingColorSpace(.sRGB))
        XCTAssertGreaterThan(opening.redComponent, 0.2, "The opening fade should be skipped.")
        XCTAssertLessThan(opening.redComponent, 0.65, "The sample must stay in the first scene.")
        XCTAssertEqual(rows.first?.row.time, 0)
        var selected: Int?
        panel.chaptersPane.dispatch = { command in
            if case .chapters(action: .select(let index)) = command { selected = index }
        }
        rows.first?.activate()
        XCTAssertEqual(selected, 0)
        XCTAssertEqual(rows.map { $0.frame }, before)
        XCTAssertTrue(rows.first === panel.chaptersPane.chapterRows.first)
        XCTAssertTrue(try FileManager.default.contentsOfDirectory(atPath: root.path)
            .filter { $0.hasPrefix("bookmark-") }.isEmpty, "Page frames are memory-only.")

        let activeRequests = requests
        XCTAssertNotNil(controller.bookmarkThumbnails.cachedImage(path: replay.path, time: 1))
        view.privateSession = true
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot, framesChanged: true)
        XCTAssertEqual(requests, activeRequests)
        XCTAssertTrue(panel.chaptersPane.chapterRows.allSatisfy { !$0.hasDecodedThumbnail })
        XCTAssertNil(controller.bookmarkThumbnails.cachedImage(path: replay.path, time: 1))
        snapshot.source = MediaSource(kind: .url, location: "https://youtu.be/9876543210b")
        path = nil
        view.privateSession = false
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot)
        XCTAssertTrue(panel.chaptersPane.chapterRows.allSatisfy { !$0.hasDecodedThumbnail })
    }

    func testFramesOfAQueueThatAPrivateSessionLeftStayOffTheDisk() throws {
        _ = NSApplication.shared
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        var bytes = Data("YUV4MPEG2 W64 H36 F10:1 Ip A1:1 C420jpeg\n".utf8)
        for _ in 0..<40 {
            bytes.append(Data("FRAME\n".utf8))
            bytes.append(Data(repeating: 100, count: 64 * 36))
            bytes.append(Data(repeating: 128, count: 64 * 36 / 2))
        }
        let files = ["private.y4m", "public.y4m"].map { root.appendingPathComponent($0) }
        for file in files { try bytes.write(to: file) }
        let cache = root.appendingPathComponent("frames")
        let controller = UpNextController()
        controller.bookmarkThumbnails.setCacheDirectory(cache)
        let panel = controller.panel
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 316, height: 450),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = panel
        controller.query = { [chapters] in
            if case .chapters = $0 { return .chapters(view: chapters) }
            return nil
        }
        /// The session is over; only the mark of the queue tells what was opened in it.
        func framesOnDisk(_ file: URL, guest: Bool?) throws -> Int {
            let source = MediaSource(kind: .local, location: file.path)
            controller.sessionChanged(playlist: PlaylistState(guest: guest),
                                      snapshot: SessionSnapshot(status: .playing, source: source, duration: 4))
            if !controller.isShown { controller.registryCommandRan() }
            panel.select(.chapters)
            window.layoutIfNeeded()
            let deadline = Date().addingTimeInterval(14)
            while Date() < deadline && panel.chaptersPane.chapterRows.contains(where: { !$0.hasDecodedThumbnail }) {
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            }
            XCTAssertEqual(panel.chaptersPane.chapterRows.count, 2)
            XCTAssertTrue(panel.chaptersPane.chapterRows.allSatisfy(\.hasDecodedThumbnail), "the frames show")
            return (try? FileManager.default.contentsOfDirectory(atPath: cache.path).count) ?? 0
        }
        XCTAssertEqual(try framesOnDisk(files[0], guest: true), 0)
        XCTAssertGreaterThan(try framesOnDisk(files[1], guest: nil), 0, "what is opened anew is kept as usual")
    }

    func testOpeningSampleStaysInsideShortChaptersAndSingleSceneClips() {
        var replay = ChapterPreviews(replayPath: "/movie.y4m")
        var view = chapters
        XCTAssertEqual(replay.sampleTime(for: 0, in: view), 1)
        XCTAssertEqual(replay.sampleTime(for: 2, in: view), 2)
        view.chapters[1].time = 30
        XCTAssertEqual(replay.sampleTime(for: 0, in: view), 1.5)
        view.chapters.removeLast()
        replay.duration = 0.5
        XCTAssertEqual(replay.sampleTime(for: 0, in: view), 0.25)
        XCTAssertEqual(ChapterPreviews().sampleTime(for: 0, in: chapters), 0)
    }

    func testStoryboardsFillOnlyTheMatchingRowsAndNeverPassAStreamToTheDecoder() throws {
        _ = NSApplication.shared
        let pane = ChaptersPane()
        let thumbnails = BookmarkThumbnails()
        pane.show(chapters, source: page, thumbnails: thumbnails)
        let first = try XCTUnwrap(pane.chapterRows.first)
        let last = try XCTUnwrap(pane.chapterRows.last)
        let image = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 16, pixelsHigh: 9,
                                                   bitsPerSample: 8, samplesPerPixel: 3, hasAlpha: false,
                                                   isPlanar: false, colorSpaceName: .deviceRGB,
                                                   bytesPerRow: 48, bitsPerPixel: 24))
        let pixels = try XCTUnwrap(image.bitmapData)
        pixels.initialize(repeating: 180, count: 48 * 9)
        let jpeg = try XCTUnwrap(image.representation(using: .jpeg, properties: [:]))
        let frame = ChapterFrame(time: 2.0001, jpeg: jpeg)
        let previews = ChapterPreviews(replayPath: "https://example.org/stream.mp4", frames: [frame])
        XCTAssertNil(previews.replayPath)
        pane.show(chapters, source: page, thumbnails: thumbnails, previews: previews)
        XCTAssertFalse(first.hasDecodedThumbnail)
        XCTAssertTrue(last.hasDecodedThumbnail)
        pane.show(chapters, source: page, thumbnails: thumbnails)
        XCTAssertFalse(last.hasDecodedThumbnail)
    }

    func testBookmarkThumbnailCacheKeySkipsOutOfRangeAndPreservesValidAndLargestSupported() throws {
        let thumbnails = BookmarkThumbnails()
        // The cache key fingerprints a real file, so the fixture must exist on disk.
        let sampleURL = FileManager.default.temporaryDirectory
            .appendingPathComponent("movie-chapter-timestamp-test-\(UUID().uuidString).mp4")
        try Data("okp".utf8).write(to: sampleURL)
        defer { try? FileManager.default.removeItem(at: sampleURL) }
        let samplePath = sampleURL.path

        // Negative control: normal valid timestamps preserve exact millisecond cache keys.
        XCTAssertEqual(BookmarkThumbnails.cacheMillis(for: 0.0), 0)
        XCTAssertEqual(BookmarkThumbnails.cacheMillis(for: -0.0), 0)
        XCTAssertEqual(BookmarkThumbnails.cacheMillis(for: 1.5), 1500)
        XCTAssertEqual(BookmarkThumbnails.cacheMillis(for: 438.5), 438_500)
        let validKey = try XCTUnwrap(thumbnails.cacheKey(path: samplePath, time: 1.5))
        XCTAssertTrue(validKey.hasSuffix("-1500"), "Expected -1500 suffix, got \(validKey)")

        // Largest finite Double seconds whose rounded milliseconds stay strictly below 2^63.
        let maxSupportedSeconds = 9_223_372_036_854_774.0
        XCTAssertEqual(BookmarkThumbnails.cacheMillis(for: maxSupportedSeconds), 9_223_372_036_854_773_760)
        let maxKey = try XCTUnwrap(thumbnails.cacheKey(path: samplePath, time: maxSupportedSeconds))
        XCTAssertTrue(maxKey.hasSuffix("-9223372036854773760"), "Expected max millis suffix, got \(maxKey)")

        // Out-of-range finite and non-finite timestamps return nil instead of trapping.
        let invalidTimes: [Double] = [
            Double(Int64.max) / 1000.0,
            Double(UInt64.max) / 1000.0,
            Double.greatestFiniteMagnitude,
            -1.0,
            .nan,
            .infinity,
            -.infinity,
        ]
        for invalidTime in invalidTimes {
            XCTAssertNil(BookmarkThumbnails.cacheMillis(for: invalidTime), "Expected nil for \(invalidTime)")
            XCTAssertNil(thumbnails.cacheKey(path: samplePath, time: invalidTime), "Expected nil key for \(invalidTime)")
            XCTAssertNil(thumbnails.cachedImage(path: samplePath, time: invalidTime), "Expected nil cache hit for \(invalidTime)")
        }

        // Requesting an out-of-range timestamp completes with nil without trapping.
        thumbnails.setActiveSource(samplePath, persist: false)
        let exp = expectation(description: "out-of-range request completes with nil")
        thumbnails.request(path: samplePath, time: Double.greatestFiniteMagnitude) { image in
            XCTAssertNil(image)
            exp.fulfill()
        }
        wait(for: [exp], timeout: 2.0)
    }
}
