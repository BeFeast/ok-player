import AppKit
import os
import XCTest
@testable import OKPlayerShell

/// Pictures of films on a network volume (#1676). `server` and `nas` play network volumes, `disk` a local one.
final class NetworkPosterTests: XCTestCase {
    private var root: URL!
    private var saved: URL { root.appendingPathComponent("history-posters-v1") }

    /// What the volumes and their films do, from the threads that make pictures.
    private final class Server: @unchecked Sendable {
        private let lock = NSLock()
        private var read: [String] = []
        private var answer = PosterSample.picture(NetworkPosterTests.picture())
        private var number: Int64 = 1
        private var now = 0, most = 0
        var takes: TimeInterval = 0
        var meanwhile: @Sendable (String) -> Void = { _ in }
        var asked: [String] { lock.withLock { read } }
        var together: Int { lock.withLock { most } }
        func answers(_ sample: PosterSample) { lock.withLock { answer = sample } }
        private var away: Set<String> = []
        func isMounted(_ volume: String) -> Bool { lock.withLock { !away.contains((volume as NSString).lastPathComponent) } }
        func eject(_ value: Bool, disk: Bool = false) { lock.withLock { away = value ? [disk ? "disk" : "server"] : [] } }
        /// Mounted in a folder of the viewer, so that nothing in the path tells of it while it is away.
        var inFolder = false
        func place(_ volume: String) -> String { inFolder && !isMounted(volume) ? "/" : volume }
        func mountAgain() { lock.withLock { number += 1 } }
        func mount(_ volume: String) -> Int64? {
            isMounted(volume) && (volume.hasSuffix("/server") || volume.hasSuffix("/nas")) ? lock.withLock { number } : nil
        }
        func sample(_ path: String) -> PosterSample {
            lock.withLock {
                read.append((path as NSString).lastPathComponent)
                now += 1
                most = max(most, now)
            }
            if takes > 0 { Thread.sleep(forTimeInterval: takes) }
            meanwhile(path)
            return lock.withLock { now -= 1; return answer }
        }
    }

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        for name in ["server", "nas", "disk"] {
            try FileManager.default.createDirectory(at: root.appendingPathComponent(name), withIntermediateDirectories: true)
        }
    }

    override func tearDown() { try? FileManager.default.removeItem(at: root) }

    private static func picture() -> CGImage {
        CGContext(data: nil, width: 16, height: 9, bitsPerComponent: 8, bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                  bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)!.makeImage()!
    }

    private func film(_ name: String) throws -> String {
        let file = root.appendingPathComponent(name)
        try Data(name.utf8).write(to: file)
        return file.path
    }

    private func posters(_ server: Server, folder: URL? = nil, isTurned: @escaping @Sendable (String) -> Bool? = { _ in false },
                         pauses: (TimeInterval, TimeInterval) = (60, 600), diskLimit: Int? = nil,
                         mounts: NotificationCenter = NotificationCenter()) -> HistoryPosters {
        let volumes = ["server", "nas", "disk"].map { root.appendingPathComponent($0).path }
        return HistoryPosters(directory: folder ?? saved, diskLimit: diskLimit, sampler: { path, _ in server.sample(path) }, isTurned: isTurned,
                              volumes: { { path in volumes.first { path.hasPrefix($0 + "/") }.map(server.place) ?? "/" } },
                              network: { server.mount($0) }, isMounted: { server.isMounted($0) }, pauses: pauses, mounts: mounts)
    }

    private func width(_ posters: HistoryPosters, _ film: String, retry: Bool = false) async -> Int? {
        await posters.image(path: film, duration: 60, privateSession: false, retry: retry)?.width
    }

    private func ask(_ posters: HistoryPosters, _ film: String, _ shown: XCTestExpectation) {
        Task {
            let width = await width(posters, film)
            XCTAssertEqual(width, 16)
            shown.fulfill()
        }
    }

    func testNetworkFilmsAreReadOneAtATimeOnEachVolume() async throws {
        let server = Server()
        server.takes = 0.05
        let posters = posters(server)
        let films = try (0..<4).map { try film("server/\($0).mkv") }
        await withTaskGroup(of: Int?.self) { group in
            for film in films { group.addTask { await self.width(posters, film) } }
            for await width in group { XCTAssertEqual(width, 16) }
        }
        XCTAssertEqual(server.together, 1)
        XCTAssertEqual(Set(server.asked).count, 4)
    }

    func testPicturesOfEveryNetworkVolumeWaitForAFilmFromOne() async throws {
        let server = Server()
        let posters = posters(server)
        let playing = try film("server/playing.mkv")
        XCTAssertTrue(posters.setFilm(playing))
        let same = expectation(description: "from the volume of the film"), other = expectation(description: "from another")
        ask(posters, try film("server/a.mkv"), same)
        ask(posters, try film("nas/b.mkv"), other)
        let local = await width(posters, try film("disk/c.mkv"))
        XCTAssertEqual(local, 16)
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(server.asked, ["c.mkv"], "only the picture from the local disk")
        XCTAssertFalse(posters.setFilm(nil))
        await fulfillment(of: [same, other], timeout: 5)
        XCTAssertEqual(Set(server.asked), ["a.mkv", "b.mkv", "c.mkv"])
    }

    func testAFilmFromALocalDiskKeepsNoPictureBack() async throws {
        let posters = posters(Server())
        XCTAssertFalse(posters.setFilm(try film("disk/playing.mkv")))
        let shown = expectation(description: "the picture")
        ask(posters, try film("server/a.mkv"), shown)
        await fulfillment(of: [shown], timeout: 5)
        _ = posters.setFilm(nil)
    }

    func testAPictureThatWaitsForAPlaceAlsoWaitsForTheFilm() async throws {
        let server = Server()
        server.takes = 0.4
        let posters = posters(server)
        let shown = expectation(description: "every picture")
        shown.expectedFulfillmentCount = 3
        ask(posters, try film("disk/a.mkv"), shown)
        ask(posters, try film("disk/b.mkv"), shown)
        for _ in 0..<200 where server.asked.count < 2 { try await Task.sleep(for: .milliseconds(5)) }
        ask(posters, try film("server/c.mkv"), shown)
        try await Task.sleep(for: .milliseconds(100))
        _ = posters.setFilm(try film("server/playing.mkv"))
        try await Task.sleep(for: .milliseconds(700))
        XCTAssertEqual(Set(server.asked), ["a.mkv", "b.mkv"])
        _ = posters.setFilm(nil)
        await fulfillment(of: [shown], timeout: 5)
    }

    func testAFilmWithoutAPictureIsNotReadAgainUntilItChanges() async throws {
        let server = Server()
        server.answers(.nothing)
        let film = try film("server/black.mkv")
        let first = await width(posters(server), film)
        XCTAssertNil(first)
        let launched = posters(server)
        for _ in 0..<2 {
            let again = await width(launched, film)
            XCTAssertNil(again)
        }
        XCTAssertNil(launched.nextTry(film))
        // The Library knows it from History, which has read it.
        let grid = await width(posters(server, folder: root.appendingPathComponent("local-posters-v1")), film)
        XCTAssertNil(grid)
        XCTAssertEqual(server.asked.count, 1)

        server.answers(.picture(Self.picture()))
        try Data("another film in its place".utf8).write(to: URL(fileURLWithPath: film))
        let changed = await width(launched, film)
        XCTAssertEqual(changed, 16)
    }

    func testRetryReadsAFilmThatHadNoPicture() async throws {
        let server = Server()
        server.answers(.nothing)
        let film = try film("server/black.mkv"), posters = posters(server)
        _ = await width(posters, film)
        server.answers(.picture(Self.picture()))
        let retried = await width(posters, film, retry: true)
        XCTAssertEqual(retried, 16)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: saved.path).map { ($0 as NSString).pathExtension },
                       ["png"], "nothing says any more that there is none")
    }

    func testAVolumeThatDidNotAnswerIsAskedAgainAfterAMinuteAndThenEveryTen() async throws {
        let server = Server()
        server.answers(.unanswered)
        let film = try film("server/late.mkv"), posters = posters(server)
        _ = await width(posters, film)
        XCTAssertEqual(try XCTUnwrap(posters.nextTry(film)).timeIntervalSinceNow, 60, accuracy: 5)
        _ = await width(posters, film)
        XCTAssertEqual(server.asked.count, 1, "not before its time")
        _ = await width(posters, film, retry: true)
        XCTAssertEqual(try XCTUnwrap(posters.nextTry(film)).timeIntervalSinceNow, 600, accuracy: 5)
        XCTAssertFalse(FileManager.default.fileExists(atPath: saved.path), "the next launch may ask")

        server.answers(.picture(Self.picture()))
        server.mountAgain()
        let mounted = await width(posters, film)
        XCTAssertEqual(mounted, 16, "a volume that was mounted again is asked at once")
        XCTAssertNil(posters.nextTry(film))
    }

    func testAFilmWhoseVolumeGoesWhileItIsReadIsNotTakenForOneWithoutAPicture() async throws {
        let server = Server()
        server.answers(.nothing)
        server.takes = 0.3
        let film = try film("server/gone.mkv"), posters = posters(server)
        let asked = Task { await width(posters, film) }
        for _ in 0..<200 where server.asked.isEmpty { try await Task.sleep(for: .milliseconds(5)) }
        try FileManager.default.removeItem(atPath: film)
        let image = await asked.value
        XCTAssertNil(image)
        XCTAssertFalse(FileManager.default.fileExists(atPath: saved.path))
        XCTAssertNotNil(posters.nextTry(film))
    }

    func testALocalFilmIsNotRemembered() async throws {
        let server = Server()
        server.answers(.nothing)
        let film = try film("disk/black.mkv")
        _ = await width(posters(server), film)
        _ = await width(posters(server), film)
        XCTAssertEqual(server.asked.count, 2)
        XCTAssertFalse(FileManager.default.fileExists(atPath: saved.path))
    }

    func testRemovingAnEntryAndClearingForgetThatThereWasNoPicture() async throws {
        let server = Server()
        server.answers(.nothing)
        let film = try film("server/black.mkv"), posters = posters(server)
        for forget in [{ posters.evict(path: film) }, { posters.clear() }] {
            _ = await width(posters, film)
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: saved.path).count, 1)
            forget()
            for _ in 0..<200 where try !FileManager.default.contentsOfDirectory(atPath: saved.path).isEmpty {
                try await Task.sleep(for: .milliseconds(5))
            }
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: saved.path), [])
        }
        _ = await width(posters, film)
        XCTAssertEqual(server.asked.count, 3)
    }

    func testAPrivateSessionLeavesNoMark() async throws {
        let server = Server()
        server.answers(.nothing)
        server.takes = 0.2
        let film = try film("server/black.mkv"), posters = posters(server)
        let asked = Task { await width(posters, film) }
        for _ in 0..<200 where server.asked.isEmpty { try await Task.sleep(for: .milliseconds(5)) }
        posters.setPrivate(true)
        _ = await asked.value
        XCTAssertFalse(FileManager.default.fileExists(atPath: saved.path))
        XCTAssertNil(posters.nextTry(film))
    }

    @MainActor
    func testATileOfTheLibraryAsksAgainByItself() async throws {
        let server = Server()
        server.answers(.unanswered)
        let film = try film("server/late.mkv"), posters = posters(server, pauses: (0.3, 0.3))
        let item = LocalCatalogItem(path: film, filename: "late.mkv", title: "Late", kind: .movie, year: nil, lookupTitle: nil)
        let catalog = LocalCatalog(send: { _, reply in reply(LocalCatalogReply(folders: [], items: [item])) }, posters: posters)
        catalog.setPrivate(false)
        catalog.refresh()
        catalog.showPreview(item)
        defer { catalog.hidePreview(item) }
        let tile = try XCTUnwrap(catalog.previews[film])
        for _ in 0..<400 where !tile.failed { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertTrue(tile.failed)
        server.answers(.picture(Self.picture()))
        for _ in 0..<400 where tile.image == nil { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(tile.image?.width, 16)
        XCTAssertEqual(server.asked.count, 2)

        XCTAssertFalse(catalog.waitsForFilm(item))
        catalog.picturesWait = true
        XCTAssertTrue(catalog.waitsForFilm(item), "no tile loads for as long as a film plays")
        let local = LocalCatalogItem(path: try self.film("disk/a.mkv"), filename: "a.mkv", title: "A", kind: .movie, year: nil,
                                     lookupTitle: nil)
        XCTAssertFalse(catalog.waitsForFilm(local))
    }

    func testACardOfHistoryAsksAgainByItself() async throws {
        let server = Server()
        server.answers(.unanswered)
        let film = try film("server/late.mkv"), posters = posters(server, pauses: (0.3, 0.3))
        let entry = entry(film)
        let shown = Task { await posters.displayedImage(for: entry, privateSession: false)?.width }
        for _ in 0..<400 where posters.nextTry(film) == nil { try await Task.sleep(for: .milliseconds(5)) }
        server.answers(.picture(Self.picture()))
        let width = await shown.value
        XCTAssertEqual(width, 16)
        XCTAssertEqual(server.asked.count, 2)
    }

    private func entry(_ path: String) -> HistoryEntry {
        HistoryEntry(source: MediaSource(kind: .local, location: path), title: "Film", location: "Films", position: 5,
                     duration: 60, progress: 0.1, state: .progress, stateLabel: "", whenLabel: "", updatedAtUnix: 1)
    }

    /// Asking a network file for its turn would read it once more.
    func testAnOldPictureOfANetworkFilmIsMadeAgainWithoutAskingForItsTurn() async throws {
        let server = Server(), turns = OSAllocatedUnfairLock(initialState: 0)
        let film = try film("server/old.mp4")
        try FileManager.default.createDirectory(at: saved, withIntermediateDirectories: true)
        let file = saved.appendingPathComponent(try XCTUnwrap(HistoryPosters.fingerprint(film)) + ".png")
        let old = try XCTUnwrap(CGContext(data: nil, width: 8, height: 9, bitsPerComponent: 8, bytesPerRow: 0,
                                          space: CGColorSpaceCreateDeviceRGB(),
                                          bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)?.makeImage())
        try XCTUnwrap(NSBitmapImageRep(cgImage: old).representation(using: .png, properties: [:])).write(to: file)
        let posters = posters(server, isTurned: { _ in turns.withLock { $0 += 1 }; return false })
        let first = await width(posters, film)
        XCTAssertEqual(first, 8, "the old one shows until then")
        for _ in 0..<400 where UprightPicture.isUnchecked(file, of: film) { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(NSBitmapImageRep(data: try Data(contentsOf: file))?.pixelsWide, 16)
        XCTAssertEqual(turns.withLock { $0 }, 0)
        XCTAssertEqual(server.asked, ["old.mp4"])
    }

    func testHistoryKeepsAGigabyteAndTheLibraryHalfOfThat() async throws {
        let library = root.appendingPathComponent("local-posters-v1")
        for folder in [saved, library] {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            for index in 0..<300 {
                let file = folder.appendingPathComponent(String(format: "%016x.png", index))
                try Data(count: 1000).write(to: file)
                try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSince1970: Double(1000 + index))],
                                                      ofItemAtPath: file.path)
            }
        }
        let server = Server(), film = try film("server/new.mkv")
        let missing = String(format: "%016x.png", 0)
        _ = await width(posters(server), film)
        XCTAssertTrue(FileManager.default.fileExists(atPath: saved.appendingPathComponent(missing).path))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: saved.path).count, 301)

        let ample = HistoryPosters(directory: library, sampler: { path, _ in server.sample(path) })
        _ = await width(ample, try self.film("disk/ample.mkv"))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: library.path).count, 301, "far from 500 MB")
        XCTAssertEqual(HistoryPosters.limits, ["history-posters-v1": 1_000_000_000, "local-posters-v1": 500_000_000])
        let small = HistoryPosters(directory: library, diskLimit: 100_000, sampler: { path, _ in server.sample(path) })
        _ = await width(small, try self.film("disk/small.mkv"))
        let left = try FileManager.default.contentsOfDirectory(atPath: library.path)
        XCTAssertFalse(left.contains(missing))
        XCTAssertTrue(left.contains(String(format: "%016x.png", 299)))
        XCTAssertTrue((90...101).contains(left.count), "\(left.count)")
    }

    // MARK: the next try

    /// Whether the next try comes, within five seconds.
    private func waits(_ posters: HistoryPosters, _ film: String) async -> Bool {
        let wait = Task { await posters.waitForNextTry(film) }
        let end = Task {
            try await Task.sleep(for: .seconds(5))
            wait.cancel()
        }
        defer { end.cancel() }
        return await wait.value
    }

    /// Every end of an attempt without a picture gives the next one a time to come.
    func testAnAttemptThatNeverReachesTheFilmIsPutOffToo() async throws {
        let server = Server(), film = try film("server/a.mkv")
        server.answers(.unanswered)
        let posters = posters(server, pauses: (0.1, 600))
        _ = await width(posters, film)
        try await Task.sleep(for: .milliseconds(150))
        XCTAssertLessThan(try XCTUnwrap(posters.nextTry(film)).timeIntervalSinceNow, 0)
        try FileManager.default.removeItem(atPath: film)
        _ = await width(posters, film)
        XCTAssertEqual(try XCTUnwrap(posters.nextTry(film)).timeIntervalSinceNow, 600, accuracy: 5)
        XCTAssertEqual(server.asked.count, 1)

        let never = root.appendingPathComponent("server/never.mkv").path
        _ = await width(self.posters(server), never)
        let fresh = self.posters(server)
        _ = await width(fresh, never)
        XCTAssertEqual(try XCTUnwrap(fresh.nextTry(never)).timeIntervalSinceNow, 60, accuracy: 5)
        let local = root.appendingPathComponent("disk/never.mkv").path
        _ = await width(fresh, local)
        XCTAssertNil(fresh.nextTry(local))
    }

    func testAFilmThatIsStillBeingCopiedIsPutOff() async throws {
        let server = Server(), film = try film("server/copy.mkv")
        server.meanwhile = { path in try? Data(count: 99).write(to: URL(fileURLWithPath: path)) }
        let posters = posters(server)
        let copied = await width(posters, film)
        XCTAssertNil(copied, "of a file that is another one by now")
        XCTAssertEqual(try XCTUnwrap(posters.nextTry(film)).timeIntervalSinceNow, 60, accuracy: 5)
    }

    func testAMarkOfTheLibraryEndsTheWaitOfHistory() async throws {
        let server = Server(), film = try film("server/black.mkv")
        server.answers(.unanswered)
        let history = posters(server, pauses: (0.1, 0.1))
        _ = await width(history, film)
        server.answers(.nothing)
        _ = await width(posters(server, folder: root.appendingPathComponent("local-posters-v1")), film)
        try await Task.sleep(for: .milliseconds(150))
        _ = await width(history, film)
        XCTAssertNil(history.nextTry(film))
        let came = await waits(history, film)
        XCTAssertFalse(came)
        XCTAssertEqual(server.asked.count, 2)
    }

    func testARetryWithoutAnAnswerTakesTheMarkBack() async throws {
        let server = Server(), film = try film("server/black.mkv"), posters = posters(server, pauses: (0.1, 0.1))
        server.answers(.nothing)
        _ = await width(posters, film)
        server.answers(.unanswered)
        _ = await width(posters, film, retry: true)
        server.answers(.picture(Self.picture()))
        let came = await waits(posters, film)
        XCTAssertTrue(came)
        let made = await width(posters, film)
        XCTAssertEqual(made, 16)
    }

    func testATimeThatHasPassedIsNotAskedForAtOnce() async throws {
        let server = Server(), film = try film("server/a.mkv"), posters = posters(server, pauses: (0.4, 600))
        server.answers(.unanswered)
        _ = await width(posters, film)
        try await Task.sleep(for: .milliseconds(500))
        let start = Date()
        let came = await waits(posters, film)
        XCTAssertTrue(came)
        XCTAssertGreaterThan(Date().timeIntervalSince(start), 0.35)
    }

    func testAnOpenCardAsksAsSoonAsItsVolumeIsMountedAgain() async throws {
        let server = Server(), film = try film("server/a.mkv"), center = NotificationCenter()
        server.answers(.unanswered)
        let posters = posters(server, mounts: center), entry = entry(film)
        let shown = expectation(description: "the picture")
        let card = Task {
            let width = await posters.displayedImage(for: entry, privateSession: false)?.width
            XCTAssertEqual(width, 16)
            shown.fulfill()
        }
        for _ in 0..<400 where posters.nextTry(film) == nil { try await Task.sleep(for: .milliseconds(5)) }
        try await Task.sleep(for: .milliseconds(100))
        center.post(name: NSWorkspace.didMountNotification, object: nil)
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(server.asked.count, 1, "another volume was mounted")
        server.answers(.picture(Self.picture()))
        server.mountAgain()
        center.post(name: NSWorkspace.didMountNotification, object: nil)
        await fulfillment(of: [shown], timeout: 5)
        card.cancel()
    }

    func testACardOpenedWithoutItsVolumeAsksWhenThatIsMounted() async throws {
        let server = Server(), film = try film("server/a.mkv"), center = NotificationCenter()
        let away = root.appendingPathComponent("server"), aside = root.appendingPathComponent("aside")
        try FileManager.default.moveItem(at: away, to: aside)
        server.eject(true)
        let posters = posters(server, mounts: center), entry = entry(film)
        let shown = expectation(description: "the picture")
        let card = Task {
            let width = await posters.displayedImage(for: entry, privateSession: false)?.width
            XCTAssertEqual(width, 16)
            shown.fulfill()
        }
        for _ in 0..<100 where posters.nextTry(film) == nil { try await Task.sleep(for: .milliseconds(5)) }
        try await Task.sleep(for: .milliseconds(100))
        try FileManager.default.moveItem(at: aside, to: away)
        server.eject(false)
        center.post(name: NSWorkspace.didMountNotification, object: nil)
        await fulfillment(of: [shown], timeout: 5)
        card.cancel()
        XCTAssertTrue(PosterDecodes.isMounted("/"))
        XCTAssertTrue(PosterDecodes.isMounted("/dev"))
        XCTAssertFalse(PosterDecodes.isMounted("/Volumes/\(UUID().uuidString)"))
    }

    /// The session answers with what a disk has said last, and looks again when it is asked.
    @MainActor
    func testHistoryOnScreenIsAskedAgainWhenAVolumeIsMounted() async throws {
        let session = RecordingHistorySession(), center = NotificationCenter()
        let history = HistoryIntegration(session: session.link, open: { _, _ in }, openFile: {}, posters: HistoryPosters(canDecode: false),
                                         mounts: center)
        func asked() async throws -> Int {
            let before = session.queries.count
            center.post(name: NSWorkspace.didMountNotification, object: nil)
            try await Task.sleep(for: .milliseconds(50))
            return session.queries.count - before
        }
        let hidden = try await asked()
        XCTAssertEqual(hidden, 0)
        history.setWelcomeShown(true)
        let home = try await asked()
        XCTAssertGreaterThan(home, 0)
    }

    func testACardOfAServerInAFolderOfTheViewerWaitsWhileThatIsAway() async throws {
        let server = Server(), film = try film("server/a.mkv"), posters = posters(server, pauses: (0.1, 600))
        server.inFolder = true
        server.answers(.unanswered)
        _ = await width(posters, film)
        try await Task.sleep(for: .milliseconds(150))
        let bytes = try Data(contentsOf: URL(fileURLWithPath: film))
        try FileManager.default.removeItem(atPath: film)
        server.eject(true)
        _ = await width(posters, film)
        XCTAssertEqual(try XCTUnwrap(posters.nextTry(film)).timeIntervalSinceNow, 600, accuracy: 5)

        // A file that is found on the disk of the Mac is an ordinary one.
        try bytes.write(to: URL(fileURLWithPath: film))
        server.answers(.nothing)
        _ = await width(posters, film)
        XCTAssertNil(posters.nextTry(film))
    }

    func testADriveThatIsBackWithoutTheFilmIsNotWaitedFor() async throws {
        let server = Server(), posters = posters(server)
        let film = root.appendingPathComponent("disk/gone.mkv").path
        server.eject(true, disk: true)
        _ = await width(posters, film)
        XCTAssertNotNil(posters.nextTry(film))
        server.eject(false, disk: true)
        _ = await width(posters, film)
        XCTAssertNil(posters.nextTry(film))
    }

    func testANewVersionOfAFilmWithoutAPictureIsPutOffToo() async throws {
        let server = Server(), film = try film("server/copy.mkv"), posters = posters(server)
        server.answers(.nothing)
        _ = await width(posters, film)
        XCTAssertNil(posters.nextTry(film))
        try Data(count: 50).write(to: URL(fileURLWithPath: film))
        server.meanwhile = { path in try? Data(count: 99).write(to: URL(fileURLWithPath: path)) }
        server.answers(.picture(Self.picture()))
        _ = await width(posters, film)
        XCTAssertEqual(try XCTUnwrap(posters.nextTry(film)).timeIntervalSinceNow, 60, accuracy: 5)
    }

    func testACardThatIsGoneWaitsNoMore() async throws {
        let server = Server(), film = try film("server/a.mkv"), posters = posters(server)
        server.answers(.unanswered)
        _ = await width(posters, film)
        let card = Task { await posters.waitForNextTry(film) }
        try await Task.sleep(for: .milliseconds(50))
        card.cancel()
        let ended = expectation(description: "the wait")
        Task {
            let waits = await card.value
            XCTAssertFalse(waits)
            ended.fulfill()
        }
        await fulfillment(of: [ended], timeout: 5)
    }

    // MARK: pictures of entries that go

    private func files(in folder: URL? = nil) -> [String] {
        (try? FileManager.default.contentsOfDirectory(atPath: (folder ?? saved).path).sorted()) ?? []
    }

    func testAnEntryTakesItsPictureAlongWhenItsFilmIsGoneOrItsVolumeAway() async throws {
        let server = Server(), stays = try film("disk/stays.mkv")
        let gone = try [film("server/film.mkv"), film("disk/film.mkv")], black = try film("server/black.mkv")
        let first = posters(server)
        for film in gone + [stays] { _ = await width(first, film) }
        server.answers(.nothing)
        _ = await width(first, black)
        XCTAssertEqual(files().count, 4)
        for film in gone + [black] { try FileManager.default.removeItem(atPath: film) }

        let launched = posters(server)
        launched.evict(paths: gone + [black])
        for _ in 0..<400 where files().count > 1 { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(files(), [try XCTUnwrap(HistoryPosters.fingerprint(stays)) + ".png"])
    }

    func testAPictureOfAnOlderReleaseLearnsItsFilmWhenItIsShown() async throws {
        let server = Server(), film = try film("disk/old.mkv")
        _ = await width(posters(server), film)
        let file = saved.appendingPathComponent(try XCTUnwrap(files().first))
        XCTAssertEqual(removexattr(file.path, "uk.oklabs.ok-player.video", 0), 0)
        let launched = posters(server)
        let shown = await width(launched, film)
        XCTAssertEqual(shown, 16)
        try FileManager.default.removeItem(atPath: film)
        launched.evict(path: film)
        for _ in 0..<400 where !files().isEmpty { try await Task.sleep(for: .milliseconds(5)) }
        XCTAssertEqual(files(), [])
    }

    func testAPictureThatWasMadeAgainStillKnowsItsFilm() async throws {
        let server = Server(), film = try film("disk/turned.mp4")
        _ = await width(posters(server), film)
        let file = saved.appendingPathComponent(try XCTUnwrap(files().first))
        for name in ["uk.oklabs.ok-player.video", "uk.oklabs.ok-player.upright"] {
            XCTAssertEqual(removexattr(file.path, name, 0), 0)
        }
        _ = await width(posters(server, isTurned: { _ in true }), film)
        for _ in 0..<400 where UprightPicture.isUnchecked(file, of: film) { try await Task.sleep(for: .milliseconds(5)) }
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(PosterFile.video(of: file), PosterFile.name(film))
    }

    func testThePicturesThatWereShownLastAreKept() async throws {
        let server = Server(), films = try (0..<3).map { try film("disk/\($0).mkv") }
        let first = posters(server)
        for (index, film) in films.enumerated() {
            _ = await width(first, film)
            let file = saved.appendingPathComponent(try XCTUnwrap(HistoryPosters.fingerprint(film)) + ".png")
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSince1970: Double(1000 + index))],
                                                  ofItemAtPath: file.path)
        }
        let size = try XCTUnwrap(FileManager.default.attributesOfItem(
            atPath: saved.appendingPathComponent(files()[0]).path)[.size] as? Int)
        let launched = posters(server, diskLimit: size * 2)
        _ = await width(launched, films[0]) // the oldest one, shown again
        _ = await width(launched, try film("disk/new.mkv"))
        let left = Set(files())
        XCTAssertEqual(left.count, 2)
        XCTAssertTrue(left.contains(try XCTUnwrap(HistoryPosters.fingerprint(films[0])) + ".png"))
    }

    func testRemovingMissingFilesTakesTheirPicturesAlong() throws {
        let session = RecordingHistorySession()
        var entry = entry("/Films/a.mkv"), answer = HistoryActionResult.done
        entry.available = false
        var second = entry
        second.source.location = "/Films/b.mkv"
        XCTAssertTrue(entry.isMissing)
        session.answer = { _ in HistoryFixtures.page(sections: [HistorySection(bucket: .earlier, header: "", entries: [entry, second])]) }
        session.reply = { _ in .history(result: answer) }
        let model = HistoryPageModel(session: session.link, open: { _, _ in }, reveal: { _ in })
        var gone: [[String]] = []
        model.onPosterEvict = { gone.append($0) }
        model.refresh()
        model.refreshMissing()
        model.showMissing()
        answer = .unchanged
        model.requestRemoveMissing()
        XCTAssertEqual(gone, [], "they are back")
        answer = .done
        model.requestRemoveMissing()
        XCTAssertEqual(gone, [["/Films/a.mkv", "/Films/b.mkv"]], "all at once: each time reads the whole folder")
    }

    func testMarkersOfAFilmOnANetworkVolumeAreNotLookedAt() throws {
        let film = try film("server/a.mkv")
        XCTAssertNotNil(BookmarkThumbnails(isOnNetwork: { _ in false }).cacheKey(path: film, time: 1))
        XCTAssertNil(BookmarkThumbnails(isOnNetwork: { _ in true }).cacheKey(path: film, time: 1))
    }

    func testTheMountTableTellsNetworkVolumes() throws {
        func mount(_ path: String, local: Bool, number: Int32) -> statfs {
            var mount = statfs()
            withUnsafeMutableBytes(of: &mount.f_mntonname) { $0.copyBytes(from: path.utf8) }
            mount.f_flags = local ? UInt32(MNT_LOCAL) : 0
            mount.f_fsid.val = (number, 7)
            return mount
        }
        let table = [mount("/", local: true, number: 1), mount("/Volumes/USB", local: true, number: 2),
                     mount("/Volumes/Films", local: false, number: 3), mount("/System/Volumes/Data/srv", local: false, number: 4)]
        XCTAssertNil(PosterDecodes.networkNumber("/", mounts: table))
        XCTAssertNil(PosterDecodes.networkNumber("/Volumes/USB", mounts: table))
        XCTAssertNil(PosterDecodes.networkNumber("/Volumes/Gone", mounts: table))
        let films = try XCTUnwrap(PosterDecodes.networkNumber("/Volumes/Films", mounts: table))
        XCTAssertNotEqual(films, try XCTUnwrap(PosterDecodes.networkNumber("/srv", mounts: table)))
        XCTAssertNotEqual(films, PosterDecodes.networkNumber("/Volumes/Films", mounts: [mount("/Volumes/Films", local: false,
                                                                                               number: 5)]))
        XCTAssertFalse(PosterDecodes.isOnNetwork(root.path))
    }

    // MARK: whose turn it is

    private func snapshot(_ status: Status, _ path: String?) -> SessionSnapshot {
        var snapshot = SessionSnapshot()
        snapshot.status = status
        snapshot.source = path.map { MediaSource(kind: .local, location: $0) }
        return snapshot
    }

    private func status(_ status: Status) -> Event { .snapshotChanged(changes: [.status(value: status)]) }

    func testAFilmComesFirstWhileItOpensAndPlaysButNotWhilePaused() {
        var turn = PosterTurn()
        for (status, first) in [(Status.opening, true), (.playing, true), (.paused, false), (.playing, true), (.ended, false),
                                (.idle, false)] {
            XCTAssertEqual(turn.film(after: [self.status(status)], snapshot(status, "/a")), first ? "/a" : nil, "\(status)")
        }
        var online = snapshot(.playing, nil)
        online.source = MediaSource(kind: .url, location: "https://example.org/a.mp4")
        XCTAssertNil(turn.film(after: [], online))
    }

    func testMusicFromTheNetworkKeepsNoPictureBack() {
        var turn = PosterTurn()
        XCTAssertNil(turn.film(after: [status(.playing)], snapshot(.playing, "/album/song.flac")))
        turn.choose(MediaSource(kind: .local, location: "/album/song.mp3"))
        XCTAssertNil(turn.film(after: [], snapshot(.idle, nil)))
    }

    func testAChosenFilmComesFirstUntilTheSessionAnswers() {
        let film = MediaSource(kind: .local, location: "/b"), idle = snapshot(.idle, nil), start = Date()
        var turn = PosterTurn()
        turn.choose(film, at: start)
        XCTAssertEqual(turn.film(after: [], idle, at: start), "/b", "before anything of it is there")
        XCTAssertEqual(turn.film(after: [status(.ended)], snapshot(.ended, "/a"), at: start), "/b", "the film before it ends")
        XCTAssertEqual(turn.film(after: [status(.opening)], snapshot(.opening, "/b"), at: start), "/b")
        XCTAssertNil(turn.film(after: [status(.paused)], snapshot(.paused, "/b"), at: start))

        turn.choose(film, at: start)
        XCTAssertNil(turn.film(after: [.error(kind: .nothingPlayable, message: "", requestId: nil)], idle, at: start))
        turn.choose(film, at: start)
        turn.choose(nil, at: start)
        XCTAssertNil(turn.film(after: [], idle, at: start), "refused")
        turn.choose(film, at: start)
        XCTAssertNil(turn.film(after: [], idle, at: start.addingTimeInterval(31)), "never answered")
        turn.choose(film, at: start)
        turn.choose(MediaSource(kind: .url, location: "https://example.org/a.mp4"), at: start)
        XCTAssertNil(turn.film(after: [], idle, at: start))
    }

    func testEveryCommandThatOpensNamesItsFilm() {
        let a = MediaSource(kind: .local, location: "/a"), b = MediaSource(kind: .local, location: "/b")
        for command in [Command.open(source: a), .playlist(action: .openTitle(source: a)), .history(action: .open(source: a)),
                        .karaoke(action: .open(source: a)), .playlist(action: .open(sources: [a, b])),
                        .playlist(action: .openSaved(sources: [b, a], index: 1))] {
            XCTAssertEqual(command.chosen, a, "\(command)")
        }
        XCTAssertNil(Command.playlist(action: .openSaved(sources: [], index: 0)).chosen)
        XCTAssertNil(Command.playlist(action: .queue(sources: [a], mode: .append)).chosen)
        XCTAssertNil(Command.togglePause.chosen)
    }

    /// The choice is told before the session begins to open, and taken back if it refuses.
    @MainActor
    func testTheSessionClientTellsTheChoice() throws {
        let client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos), dataDir: root.appendingPathComponent("data").path,
            configDir: root.appendingPathComponent("config").path, cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")], shellCommands: []))
        defer { client.close() }
        var told: [MediaSource?] = []
        client.onChoice = { told.append($0) }
        let film = MediaSource(kind: .local, location: root.appendingPathComponent("gone.mkv").path)
        for refused in [Command.playlist(action: .openSaved(sources: [film], index: 0, youtubeTitles: [nil, nil])),
                        .open(source: film, resumeFrom: .nan)] { // by the session, and before it is sent
            told = []
            let result = client.dispatch(refused)
            guard case .rejected = result else { return XCTFail("\(refused): \(result)") }
            XCTAssertEqual(told, [film, nil], "\(refused)")
        }
        _ = client.dispatch(.togglePause)
        XCTAssertEqual(told.count, 2)
    }
}
