import Foundation
import XCTest
@testable import OKPlayerShell

final class ReopenVerificationTests: XCTestCase {
    func testPrivateReopenResumesOnlyTheExpectedPausedMovieAndNeedsANewFrame() {
        let source = MediaSource(kind: .local, location: "bookmarks-clip.mkv")
        var check = BookmarkReopenCheck(fixture: source, afterPrivacyChange: true, baseline: 10)
        var snapshot = SessionSnapshot(status: .paused, source: MediaSource(kind: .local, location: "other.mkv"))
        XCTAssertEqual(check.step(snapshot, swaps: 11, chapters: 2), .waiting)
        snapshot.source = source
        XCTAssertEqual(check.step(snapshot, swaps: 12, chapters: 2), .resume)
        XCTAssertEqual(check.step(snapshot, swaps: 12, chapters: 2), .waiting)
        snapshot.status = .playing
        XCTAssertEqual(check.step(snapshot, swaps: 12, chapters: 2), .waiting)
        XCTAssertEqual(check.step(snapshot, swaps: 13, chapters: 1), .waiting)
        XCTAssertEqual(check.step(snapshot, swaps: 13, chapters: 2), .ready)
    }

    func testFirstRelaunchStillRequiresAutoplay() {
        let source = MediaSource(kind: .local, location: "bookmarks-clip.mkv")
        var check = BookmarkReopenCheck(fixture: source, afterPrivacyChange: false, baseline: 0)
        var snapshot = SessionSnapshot(status: .paused, source: source)
        XCTAssertEqual(check.step(snapshot, swaps: 1, chapters: 2), .waiting)
        snapshot.status = .playing
        XCTAssertEqual(check.step(snapshot, swaps: 1, chapters: 2), .ready)
    }

    func testHistoryFilterFindsTheShortFixtureThroughTheRealSession() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let data = root.appendingPathComponent("data")
        try FileManager.default.createDirectory(at: data, withIntermediateDirectories: true)
        let movie = root.appendingPathComponent("movie.mov")
        try Data().write(to: movie)
        let source = MediaSource(kind: .local, location: movie.path)
        let filter = UnifiedHistoryFilter(fixture: source)
        for finished in [false, true] {
            let mark: [String: Any] = ["position": finished ? 0 : 120, "duration": 734, "finished": finished,
                                       "updated_at_unix": Int64(Date().timeIntervalSince1970)]
            let document: [String: Any] = ["version": 2, "files": [movie.path: mark]]
            try JSONSerialization.data(withJSONObject: document).write(to: data.appendingPathComponent("history.json"))
            let client = try SessionClient(config: SessionConfig(
                app: AppIdentity(name: "OK Player", platform: .macos),
                dataDir: data.path, configDir: root.appendingPathComponent("config").path,
                cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
                mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")]))
            defer { client.close() }
            let link = HistorySessionLink(query: { client.query($0) }, dispatch: { client.dispatch($0) })
            var opened: [MediaSource] = []
            let page = HistoryPageModel(session: link, open: { source, _ in opened.append(source) }, reveal: { _ in })
            page.setSearch("movie")
            XCTAssertEqual(page.content, .noMatch("movie"))
            if finished {
                page.setSearch(filter.query)
                XCTAssertEqual(filter.row(in: page)?.state, .finished)
            } else {
                try filter.resume(in: page)
                XCTAssertEqual(opened, [source])
                XCTAssertEqual(filter.row(in: page)?.state, .progress)
            }
            page.setPrivate(true)
            XCTAssertThrowsError(try filter.resume(in: page))
            XCTAssertEqual(opened, finished ? [] : [source])
        }
    }
}
