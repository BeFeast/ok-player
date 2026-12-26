import AppKit
import os
import XCTest
@testable import OKPlayerShell

/// A volume that does not answer keeps no picture of the others back (#1668).
final class SilentVolumePosterTests: XCTestCase {
    private var root: URL!
    private let release = DispatchSemaphore(value: 0)
    private var held = 0

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        for name in ["usb", "disk", "home"] {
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

    /// Whatever is asked of `usb` waits until the test is over.
    private func posters(urls: URL? = nil, silentFile: Bool = false, silentDecoder: Bool = false, patience: TimeInterval = 5,
                         waits: @escaping @Sendable () -> Void) -> HistoryPosters {
        let usb = root.appendingPathComponent("usb").path, disk = root.appendingPathComponent("disk").path
        let release = release
        let wait: @Sendable (String) -> Void = { path in
            guard path.hasPrefix(usb) else { return }
            waits()
            _ = release.wait(timeout: .now() + 20)
        }
        return HistoryPosters(directory: root.appendingPathComponent("history-posters-v1"), urlPosterRoot: urls, decoder: { path, _ in
            if silentDecoder { wait(path) }
            return Self.picture()
        }, fingerprint: { path in
            if silentFile { wait(path) }
            return HistoryPosters.fingerprint(path)
        }, volumes: {
            { path in [usb, disk].first { path.hasPrefix($0 + "/") } ?? "/" }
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
        await check(posters, silent: [try film("usb/a.mkv"), try film("usb/b.mkv")], film: try film("disk/c.mkv"),
                    waiting: waiting)
    }

    func testVideosThatCannotBeReadKeepOnlyTheirVolumeBack() async throws {
        let waiting = expectation(description: "every decoder of the volume is taken")
        waiting.expectedFulfillmentCount = 2
        waiting.assertForOverFulfill = false
        let posters = posters(silentDecoder: true, patience: 0.5) { waiting.fulfill() }
        let silent = try ["usb/a.mkv", "usb/b.mkv", "usb/c.mkv"].map(film)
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
        }, volumes: { { $0.hasPrefix(disk) ? disk : "/" } })
        let films = try (0..<4).flatMap { [try film("disk/\($0).mkv"), try film("home/\($0).mkv")] }
        await withTaskGroup(of: Int?.self) { group in
            for film in films {
                group.addTask { await posters.image(path: film, duration: 0, privateSession: false)?.width }
            }
            for await width in group { XCTAssertEqual(width, 16) }
        }
        XCTAssertEqual(most, 2)
    }

    /// Two decoders are at work, and three pictures wait for a place. `change` comes meanwhile.
    private func decoded(after change: (HistoryPosters, [String], [Task<Int?, Never>]) -> Void) async throws
        -> (films: [String], decoded: [String], widths: [Int?]) {
        let lock = NSLock(), release = DispatchSemaphore(value: 0)
        nonisolated(unsafe) var asked: [String] = []
        let busy = expectation(description: "both decoders are at work")
        busy.expectedFulfillmentCount = 2
        busy.assertForOverFulfill = false
        let disk = root.appendingPathComponent("disk").path
        let posters = HistoryPosters(decoder: { path, _ in
            lock.withLock { asked.append(path) }
            busy.fulfill()
            _ = release.wait(timeout: .now() + 20)
            return Self.picture()
        }, volumes: { { $0.hasPrefix(disk) ? disk : "/" } })
        func ask(_ films: [String]) -> [Task<Int?, Never>] {
            films.map { film in Task { await posters.image(path: film, duration: 0, privateSession: false)?.width } }
        }
        let first = ask([try film("home/a.mkv"), try film("home/b.mkv")])
        await fulfillment(of: [busy], timeout: 5)
        let films = try ["disk/c.mkv", "disk/d.mkv"].map(film)
        let later = ask(films)
        // They have found nothing saved and wait for a place now.
        try await Task.sleep(nanoseconds: 200_000_000)
        change(posters, films, later)
        for _ in 0..<40 { release.signal() }
        for task in first { _ = await task.value }
        var widths: [Int?] = []
        for task in later { widths.append(await task.value) }
        return (films, lock.withLock { asked.filter { $0.hasPrefix(disk) }.sorted() }, widths)
    }

    func testAVideoIsNotReadOnceNobodyWaitsForItsPicture() async throws {
        let shown = try await decoded { _, _, _ in }
        XCTAssertEqual(shown.decoded, shown.films)
        XCTAssertEqual(shown.widths, [16, 16])
        let inPrivate = try await decoded { posters, _, _ in posters.setPrivate(true) }
        XCTAssertEqual(inPrivate.decoded, [], "a private session has begun")
        let cleared = try await decoded { posters, _, _ in posters.clear() }
        XCTAssertEqual(cleared.decoded, [], "History was cleared")
        let scrolled = try await decoded { _, _, tasks in tasks[0].cancel() }
        XCTAssertEqual(scrolled.decoded, [scrolled.films[1]])
    }

    func testARemovedRowTakesOnlyItsOwnPictureAway() async throws {
        let result = try await decoded { posters, films, _ in posters.evict(path: films[0]) }
        XCTAssertEqual(result.decoded, [result.films[1]])
        XCTAssertEqual(result.widths, [nil, 16])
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
        let silent = try film("usb/a.mkv")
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

    /// A folder with thousands of videos leaves the library: what is mounted is read once.
    func testManyPicturesAreForgottenWithOneLookAtWhatIsMounted() {
        let looks = OSAllocatedUnfairLock(initialState: 0), forgotten = OSAllocatedUnfairLock(initialState: Set<String>())
        let done = expectation(description: "each of them")
        done.expectedFulfillmentCount = 500
        let posters = HistoryPosters(fingerprint: { path in
            forgotten.withLock { _ = $0.insert(path) }
            done.fulfill()
            return nil
        }, volumes: {
            looks.withLock { $0 += 1 }
            return { $0.hasPrefix("/Volumes/A/") ? "/Volumes/A" : "/" }
        })
        let paths = (0..<500).map { "/\($0 % 2 == 0 ? "Volumes/A" : "Users/me")/\($0).mkv" }
        posters.evict(paths: paths)
        wait(for: [done], timeout: 10)
        XCTAssertEqual(looks.withLock { $0 }, 1)
        XCTAssertEqual(forgotten.withLock { $0 }, Set(paths))
    }

    /// Find File: the old disk says nothing, and the new place may be on another one (#1674).
    func testThePanelOfFindFileDoesNotWaitForASilentDisk() {
        let old = URL(fileURLWithPath: "/Volumes/Old/Shows/Season/a.mkv"), silent = DispatchSemaphore(value: 0)
        var answers: [URL?] = []
        let opened = expectation(description: "the panel opens")
        opened.assertForOverFulfill = false // told by `answers`
        ClosestFolder.find(for: old, patience: 0.2, exists: { _ in silent.wait(); return true }) {
            XCTAssertTrue(Thread.isMainThread)
            answers.append($0)
            opened.fulfill()
        }
        wait(for: [opened], timeout: 10)
        XCTAssertEqual(answers, [nil])
        // It answers after all: the panel is open already.
        silent.signal()
        let late = expectation(description: "nothing more")
        late.isInverted = true
        wait(for: [late], timeout: 0.3)
        XCTAssertEqual(answers, [nil])

        let found = expectation(description: "the closest folder")
        ClosestFolder.find(for: old, patience: 10, exists: { $0 == "/Volumes/Old" }) {
            XCTAssertEqual($0?.path, "/Volumes/Old")
            found.fulfill()
        }
        wait(for: [found], timeout: 5)
    }

    /// A share in the viewer's own folder is no part of the internal disk (#1674).
    func testAVolumeIsOneOfItsOwnWhereverItIsMounted() {
        XCTAssertEqual(PosterDecodes.volume(of: "/dev/null"), "/dev", "mounted on every Mac")
        let mounts = ["/", "/System/Volumes/Data", "/Users/me/Films", "/System/Volumes/Data/Users/me/Shows", "/Volumes/USB"]
        for (path, root) in [("/Users/me/Movies/a.mkv", "/"), ("/Users/me/Films/a.mkv", "/Users/me/Films"),
                             ("/Users/me/Films and more/a.mkv", "/"), ("/Users/me/Shows/a.mkv", "/Users/me/Shows"),
                             ("/System/Volumes/Data/Users/me/Shows/a.mkv", "/System/Volumes/Data/Users/me/Shows"),
                             ("/System/Volumes/Data/Users/me/b.mkv", "/"),
                             ("/Volumes/USB/a.mkv", "/Volumes/USB"), ("/Volumes/usb/a.mkv", "/Volumes/usb"),
                             ("/Volumes/Away/a.mkv", "/Volumes/Away")] {
            XCTAssertEqual(PosterDecodes.volume(of: path, mounts: mounts), root, path)
        }
    }
}
