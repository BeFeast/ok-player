import AppKit
import AVFoundation
import COKPCore
import XCTest
@testable import OKPlayerShell

/// Pictures that older releases saved of turned videos (#1639).
final class UprightPictureTests: XCTestCase {
    /// What the fakes were asked, from the threads that make pictures.
    private final class Asked: @unchecked Sendable {
        private let lock = NSLock()
        private var counts = (headers: 0, decodes: 0)
        var headers: Int { lock.withLock { counts.headers } }
        var decodes: Int { lock.withLock { counts.decodes } }
        func header() { lock.withLock { counts.headers += 1 } }
        func decode() { lock.withLock { counts.decodes += 1 } }
    }

    private final class Running: @unchecked Sendable { weak var posters: HistoryPosters? }

    private var root: URL!
    private var history: URL { root.appendingPathComponent("history-posters-v1") }
    private var library: URL { root.appendingPathComponent("local-posters-v1") }
    private var clip: URL { root.appendingPathComponent("clip.mp4") }

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("okp-upright-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        try Data("Not a real video".utf8).write(to: clip)
    }

    override func tearDown() { try? FileManager.default.removeItem(at: root) }

    private static func picture(width: Int) -> CGImage {
        CGContext(data: nil, width: width, height: 9, bitsPerComponent: 8, bytesPerRow: 0,
                  space: CGColorSpaceCreateDeviceRGB(),
                  bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!.makeImage()!
    }

    /// A picture 16 wide, as a release before the mark saved it.
    private func saveOld(in folder: URL, name: String) throws -> URL {
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let file = folder.appendingPathComponent(name + ".png")
        let png = NSBitmapImageRep(cgImage: Self.picture(width: 16)).representation(using: .png, properties: [:])
        try XCTUnwrap(png).write(to: file)
        return file
    }

    private func key(of video: URL) throws -> String {
        var key = [CChar](repeating: 0, count: 17)
        XCTAssertTrue(video.path.withCString { okp_history_poster_key($0, &key, 17) })
        return String(cString: key)
    }

    private func width(of file: URL) -> Int? {
        (try? Data(contentsOf: file)).flatMap { NSBitmapImageRep(data: $0) }?.pixelsWide
    }

    private func shownWidth(_ posters: HistoryPosters) async -> Int? {
        await posters.cachedPreview(path: clip.path, mounted: nil)?.image?.width
    }

    private func wait(_ what: String, _ done: () -> Bool) async throws {
        for _ in 0..<400 where !done() { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertTrue(done(), what)
    }

    func testAnOldPictureOfATurnedVideoIsMadeAgainOnBothSurfaces() async throws {
        let name = try key(of: clip)
        let old = try saveOld(in: library, name: name)
        let linked = history.appendingPathComponent(name + ".png")
        let asked = Asked()
        let decoder: @Sendable (String, Double) -> CGImage? = { _, _ in asked.decode(); return Self.picture(width: 32) }
        let turned: @Sendable (String) -> Bool? = { _ in asked.header(); return true }
        let shelf = HistoryPosters(directory: history, decoder: decoder, isTurned: turned)
        let grid = HistoryPosters(directory: library, decoder: decoder, sharing: shelf, isTurned: turned)
        let first = await shownWidth(grid)
        XCTAssertEqual(first, 16, "the old one shows at once")
        let second = await shownWidth(shelf)
        XCTAssertNotNil(second)
        try await wait("both files are new") { self.width(of: old) == 32 && self.width(of: linked) == 32 }
        for posters in [grid, shelf, HistoryPosters(directory: history, decoder: decoder, isTurned: turned)] {
            let now = await shownWidth(posters)
            XCTAssertEqual(now, 32)
        }
        try await Task.sleep(nanoseconds: 100_000_000)
        XCTAssertEqual(asked.headers, 1)
        XCTAssertEqual(asked.decodes, 1)
    }

    func testAnUprightPictureIsLookedIntoOnceAndNotTouched() async throws {
        let file = try saveOld(in: history, name: try key(of: clip))
        let bytes = try Data(contentsOf: file)
        let date = Date(timeIntervalSince1970: 1_700_000_000)
        try FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: file.path)
        let asked = Asked()
        for launch in 1...2 {
            let posters = HistoryPosters(directory: history, decoder: { _, _ in asked.decode(); return nil },
                                         isTurned: { _ in asked.header(); return false })
            let shown = await shownWidth(posters)
            XCTAssertEqual(shown, 16)
            try await wait("the header is read") { asked.headers == 1 }
            try await Task.sleep(nanoseconds: 100_000_000)
            XCTAssertEqual(asked.headers, 1, "launch \(launch)")
        }
        XCTAssertEqual(asked.decodes, 0)
        XCTAssertEqual(try Data(contentsOf: file), bytes)
        let kept = try FileManager.default.attributesOfItem(atPath: file.path)[.modificationDate] as? Date
        XCTAssertEqual(kept, date, "the oldest pictures still go first")
    }

    func testAnOldPictureStaysWhenANewOneFailsOrAPrivateSessionBegins() async throws {
        let file = try saveOld(in: history, name: try key(of: clip))
        let bytes = try Data(contentsOf: file)
        let failed = Asked()
        let posters = HistoryPosters(directory: history, decoder: { _, _ in failed.decode(); return nil },
                                     isTurned: { _ in true })
        _ = await shownWidth(posters)
        try await wait("a new one was tried") { failed.decodes == 1 }
        let still = await shownWidth(posters)
        XCTAssertEqual(still, 16)

        // Private while the header is read, or while the new one is made, or only for a moment of that.
        for (duringDecode, isOver) in [(false, false), (true, false), (true, true)] {
            let asked = Asked()
            let running = Running()
            let interrupted = HistoryPosters(directory: history, decoder: { _, _ in
                asked.decode()
                running.posters?.setPrivate(true)
                if isOver { running.posters?.setPrivate(false) }
                return Self.picture(width: 32)
            }, isTurned: { _ in
                asked.header()
                if !duringDecode { running.posters?.setPrivate(true) }
                return true
            })
            running.posters = interrupted
            interrupted.setPrivate(true)
            let hidden = await shownWidth(interrupted)
            XCTAssertNil(hidden)
            XCTAssertEqual(asked.headers, 0)
            interrupted.setPrivate(false)
            _ = await shownWidth(interrupted)
            try await wait("the check began") { (duringDecode ? asked.decodes : asked.headers) == 1 }
            try await Task.sleep(nanoseconds: 100_000_000)
            XCTAssertEqual(asked.decodes, duringDecode ? 1 : 0)
            XCTAssertEqual(try Data(contentsOf: file), bytes)
            XCTAssertTrue(UprightPicture.isUnchecked(file, of: clip.path), "left for a later start")
        }
    }

    /// Two seconds, stored white on the left and black on the right.
    private func writeVideo(_ name: String, turned: Bool) async throws -> URL {
        let file = root.appendingPathComponent(name)
        let (width, height) = (320, 180)
        let writer = try AVAssetWriter(outputURL: file, fileType: .mov)
        let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: width, AVVideoHeightKey: height])
        if turned { input.transform = CGAffineTransform(rotationAngle: .pi / 2) }
        let frames = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: nil)
        writer.add(input)
        XCTAssertTrue(writer.startWriting())
        writer.startSession(atSourceTime: .zero)
        var made: CVPixelBuffer?
        CVPixelBufferCreate(nil, width, height, kCVPixelFormatType_32BGRA, nil, &made)
        let buffer = try XCTUnwrap(made)
        CVPixelBufferLockBaseAddress(buffer, [])
        let stride = CVPixelBufferGetBytesPerRow(buffer)
        let pixels = try XCTUnwrap(CVPixelBufferGetBaseAddress(buffer))
        for y in 0..<height {
            memset(pixels + y * stride, 255, width * 2)
            memset(pixels + y * stride + width * 2, 0, width * 2)
        }
        CVPixelBufferUnlockBaseAddress(buffer, [])
        for frame in 0..<20 {
            while !input.isReadyForMoreMediaData { try await Task.sleep(nanoseconds: 5_000_000) }
            XCTAssertTrue(frames.append(buffer, withPresentationTime: CMTime(value: CMTimeValue(frame), timescale: 10)))
        }
        input.markAsFinished()
        await writer.finishWriting()
        XCTAssertEqual(writer.status, .completed)
        return file
    }

    @MainActor
    func testTheTurnIsReadFromTheVideoAndAnOldMarkerThumbnailIsMadeAgain() async throws {
        let turned = try await writeVideo("turned.mov", turned: true)
        let plain = try await writeVideo("plain.mov", turned: false)
        XCTAssertEqual(UprightPicture.isTurned(turned.path), true)
        XCTAssertEqual(UprightPicture.isTurned(plain.path), false)
        XCTAssertNil(UprightPicture.isTurned(clip.path))

        let cache = root.appendingPathComponent("bookmark-thumbs")
        for (video, renewed) in [(turned, true), (plain, false)] {
            let thumbnails = BookmarkThumbnails(directory: cache)
            let name = try XCTUnwrap(thumbnails.cacheKey(path: video.path, time: 1))
            let file = try saveOld(in: cache, name: "bookmark-" + name)
            thumbnails.setActiveSource(video.path)
            let answered = expectation(description: "a thumbnail")
            thumbnails.request(path: video.path, time: 1) { image in
                XCTAssertNotNil(image)
                answered.fulfill()
            }
            await fulfillment(of: [answered], timeout: 15)
            XCTAssertEqual(width(of: file), renewed ? 160 : 16)
            XCTAssertFalse(UprightPicture.isUnchecked(file, of: video.path))
            guard renewed else { continue }
            let picture = try XCTUnwrap(NSBitmapImageRep(data: Data(contentsOf: file)))
            XCTAssertGreaterThan(try XCTUnwrap(picture.colorAt(x: 80, y: 10)).brightnessComponent, 0.8)
            XCTAssertLessThan(try XCTUnwrap(picture.colorAt(x: 80, y: 80)).brightnessComponent, 0.2)
        }
    }
}
