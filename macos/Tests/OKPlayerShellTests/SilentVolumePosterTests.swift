import AppKit
import XCTest
@testable import OKPlayerShell

/// A volume that does not answer keeps no picture of the others back (#1668).
final class SilentVolumePosterTests: XCTestCase {
    private var root: URL!
    private let release = DispatchSemaphore(value: 0)
    private var held = 0

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        for name in ["nas", "disk", "home"] {
            try FileManager.default.createDirectory(at: root.appendingPathComponent(name), withIntermediateDirectories: true)
        }
    }

    override func tearDown() {
        for _ in 0..<held { release.signal() }
        try? FileManager.default.removeItem(at: root)
    }

    private static func picture() -> CGImage {
        let context = CGContext(data: nil, width: 16, height: 9, bitsPerComponent: 8, bytesPerRow: 0,
                                space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
        return context!.makeImage()!
    }

    private func film(_ name: String) throws -> String {
        let file = root.appendingPathComponent(name)
        try Data(name.utf8).write(to: file)
        return file.path
    }

    /// Whatever is asked of `nas` waits until the test is over.
    private func posters(urls: URL? = nil, silentFile: Bool = false, silentDecoder: Bool = false, patience: TimeInterval = 5,
                         waits: @escaping @Sendable () -> Void) -> HistoryPosters {
        let nas = root.appendingPathComponent("nas").path, disk = root.appendingPathComponent("disk").path
        let release = release
        let wait: @Sendable (String) -> Void = { path in
            guard path.hasPrefix(nas) else { return }
            waits()
            _ = release.wait(timeout: .now() + 20)
        }
        return HistoryPosters(directory: root.appendingPathComponent("history-posters-v1"), urlPosterRoot: urls, decoder: { path, _ in
            if silentDecoder { wait(path) }
            return Self.picture()
        }, fingerprint: { path in
            if silentFile { wait(path) }
            return HistoryPosters.fingerprint(path)
        }, volume: { path in
            [nas, disk].first { path.hasPrefix($0 + "/") } ?? "/"
        }, patience: patience)
    }

    /// Each of `silent` is asked for first; `film` must still come.
    private func check(_ posters: HistoryPosters, silent: [String], film: String, waiting: XCTestExpectation) async {
        held = 40
        let stuck = silent.map { path in Task { await posters.image(path: path, duration: 0, privateSession: false) } }
        await fulfillment(of: [waiting], timeout: 5)
        let shown = expectation(description: "the picture of the other volume")
        Task {
            let image = await posters.image(path: film, duration: 0, privateSession: false)
            XCTAssertEqual(image?.width, 16)
            shown.fulfill()
        }
        await fulfillment(of: [shown], timeout: 5)
        for _ in 0..<held { release.signal() }
        for task in stuck {
            let image = await task.value
            XCTAssertEqual(image?.width, 16, "it comes when its volume answers")
        }
    }

    func testAFileThatCannotBeLookedAtKeepsOnlyItsVolumeBack() async throws {
        let waiting = expectation(description: "the silent volume is asked")
        waiting.assertForOverFulfill = false
        let posters = posters(silentFile: true) { waiting.fulfill() }
        await check(posters, silent: [try film("nas/a.mkv"), try film("nas/b.mkv")], film: try film("disk/c.mkv"),
                    waiting: waiting)
    }

    func testVideosThatCannotBeReadKeepOnlyTheirVolumeBack() async throws {
        let waiting = expectation(description: "every decoder of the volume is taken")
        waiting.expectedFulfillmentCount = 2
        waiting.assertForOverFulfill = false
        let posters = posters(silentDecoder: true, patience: 0.5) { waiting.fulfill() }
        let silent = try ["nas/a.mkv", "nas/b.mkv", "nas/c.mkv"].map(film)
        await check(posters, silent: silent, film: try film("disk/d.mkv"), waiting: waiting)
    }

    /// Two disks that answer do not run four decoders.
    func testOnlyTwoVideosAreReadAtATime() async throws {
        let lock = NSLock()
        nonisolated(unsafe) var now = 0, most = 0
        let disk = root.appendingPathComponent("disk").path
        let posters = HistoryPosters(decoder: { _, _ in
            lock.withLock { now += 1; most = max(most, now) }
            Thread.sleep(forTimeInterval: 0.05)
            lock.withLock { now -= 1 }
            return Self.picture()
        }, volume: { $0.hasPrefix(disk) ? disk : "/" })
        let films = try (0..<4).flatMap { [try film("disk/\($0).mkv"), try film("home/\($0).mkv")] }
        await withTaskGroup(of: Int?.self) { group in
            for film in films {
                group.addTask { await posters.image(path: film, duration: 0, privateSession: false)?.width }
            }
            for await width in group { XCTAssertEqual(width, 16) }
        }
        XCTAssertEqual(most, 2)
    }

    func testAPictureOfAnOnlineVideoDoesNotWaitForASilentVolume() async throws {
        let waiting = expectation(description: "the silent volume is asked")
        waiting.assertForOverFulfill = false
        let posters = posters(urls: root, silentFile: true) { waiting.fulfill() }
        let url = "https://example.com/film.mkv"
        let file = root.appendingPathComponent(try XCTUnwrap(posters.urlPosterPath(url)))
        try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        try XCTUnwrap(NSBitmapImageRep(cgImage: Self.picture()).representation(using: .png, properties: [:])).write(to: file)
        held = 40
        let silent = try film("nas/a.mkv")
        let stuck = Task { await posters.image(path: silent, duration: 0, privateSession: false) }
        await fulfillment(of: [waiting], timeout: 5)
        let shown = expectation(description: "the picture of the page")
        Task {
            let image = await posters.displayedURLImage(url, privateSession: false)
            XCTAssertEqual(image?.width, 16)
            shown.fulfill()
        }
        await fulfillment(of: [shown], timeout: 5)
        for _ in 0..<held { release.signal() }
        _ = await stuck.value
    }

    func testTheVolumeOfAFileIsToldByItsNames() {
        for (path, root) in [("/Users/me/a.mkv", "/"), ("/Volumes/Films/a.mkv", "/Volumes/Films"),
                             ("/Volumes/Films 2/a.mkv", "/Volumes/Films 2"), ("/Volumes/Films", "/Volumes/Films"),
                             ("/Volumes", "/Volumes"), ("/Users/Volumes/a.mkv", "/")] {
            XCTAssertEqual(PosterDecodes.volume(of: path), root, path)
        }
    }
}
