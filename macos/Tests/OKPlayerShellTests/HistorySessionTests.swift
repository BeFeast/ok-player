import Foundation
import XCTest
@testable import OKPlayerShell

/// The history views over the real okp_session_* C ABI, on the smoke's seeded
/// history (`SmokeHistory`): what the shelf and the page list, a removal that the
/// history file forgets, and the private switch.
final class HistorySessionTests: XCTestCase {
    private var root: URL!
    private var data: URL!
    private var fixture: String!
    private var client: SessionClient!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("okp-history-\(UUID().uuidString)")
        data = root.appendingPathComponent("data")
        try FileManager.default.createDirectory(at: data, withIntermediateDirectories: true)
        // A local entry is listed only while its file exists.
        let media = root.appendingPathComponent("fixture.mp4")
        XCTAssertTrue(FileManager.default.createFile(atPath: media.path, contents: Data()))
        fixture = media.path
        try SmokeHistory.seed(directory: data, fixture: fixture, now: Date())
        client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: data.path,
            configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path,
            hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")]))
    }

    override func tearDownWithError() throws {
        client.close()
        client = nil
        try? FileManager.default.removeItem(at: root)
    }

    private var link: HistorySessionLink {
        HistorySessionLink(query: { [unowned self] query in self.client.query(query) },
                           dispatch: { [unowned self] command in self.client.dispatch(command) })
    }

    func testTheSmokeSeedIsTheShelfTheSessionAnswers() throws {
        let shelf = ContinueWatchingModel(session: link) { _, _ in }
        shelf.refresh()
        XCTAssertNil(shelf.problem)
        XCTAssertEqual(shelf.entries.map(\.source), [MediaSource(kind: .local, location: fixture),
                                                    MediaSource(kind: .url, location: SmokeHistory.seededStream)])
        XCTAssertTrue(shelf.recent)
        XCTAssertEqual(shelf.entries.first?.state, .finished)
        XCTAssertNil(shelf.entries.first?.resumeFrom)
        let stream = try XCTUnwrap(shelf.entries.last)
        XCTAssertEqual(stream.title, "Seeded talk")
        XCTAssertEqual(stream.state, .progress)
        XCTAssertEqual(stream.resumeFrom, 1325.5)
    }

    func testProfileCandidatesRankButNeverBecomeStoredPlaybackRoutes() throws {
        let id = String(repeating: "b", count: 64)
        let series = String(repeating: "c", count: 64)
        var candidate = HistoryCandidate(id: id, title: "Server episode", category: .series,
                                         position: 3120, duration: 7200, finished: false,
                                         updatedAtUnix: Int64(Date().timeIntervalSince1970),
                                         seriesId: series, device: "TV", previewFrom: 180)
        var connected = link
        connected.candidates = { [candidate] in [candidate] }
        var remoteOpens: [String] = []
        connected.playRemote = { id, _, preview in remoteOpens.append(id + (preview ? ":preview" : ":resume")) }
        let shelf = ContinueWatchingModel(session: connected) { _, _ in XCTFail("remote identity was opened as a URL") }
        shelf.refresh()
        let first = try XCTUnwrap(shelf.entries.first)
        XCTAssertEqual(first.remoteId, id)
        XCTAssertEqual(first.seriesId, series)
        XCTAssertEqual(first.resumeFrom, 3120)
        XCTAssertEqual(first.previewFrom, 180)
        shelf.resume(first)
        shelf.resume(first, preview: true)
        XCTAssertEqual(remoteOpens, [id + ":resume", id + ":preview"])
        shelf.hide(first)
        XCTAssertFalse(shelf.entries.contains { $0.remoteId == id })
        let page = HistoryPageModel(session: connected, open: { _, _ in }, reveal: { _ in })
        page.setSearch("TV")
        XCTAssertEqual(page.summary, "TV")
        guard case .sections(let sections) = page.content else { return XCTFail("missing remote history") }
        XCTAssertEqual(sections.flatMap(\.entries).map(\.title), ["Server episode"])
        page.setPrivate(true)
        shelf.refresh()
        XCTAssertEqual(page.content, .empty)
        XCTAssertTrue(shelf.entries.isEmpty)
        shelf.resume(first)
        XCTAssertEqual(remoteOpens.count, 2, "ignore stale remote buttons in a guest session")
        page.setPrivate(false)
        let disk = try String(contentsOf: data.appendingPathComponent("history.json"), encoding: .utf8)
        XCTAssertFalse(disk.contains(candidate.title))
        XCTAssertFalse(disk.contains("jellyfin:"))
        candidate.updatedAtUnix += 1
        guard case .history(.welcomeShelf(false, let refreshed))? = client.query(.history(
            query: .continueWatching(limit: 1, utcOffsetSeconds: 0, remote: [candidate]))) else {
            return XCTFail("missing Continue reply")
        }
        XCTAssertEqual(refreshed.first?.remoteId, id, "a later view restores a dismissed series")
    }

    func testVerifiedCopiesStayTogetherAcrossDaysAndPagesUntilTheLibraryDisconnects() throws {
        let id = String(repeating: "a", count: 64)
        let older = Int64(Date().timeIntervalSince1970) - 72 * 3600
        let candidate = HistoryCandidate(id: id, title: "Short film", category: .movie,
                                         position: 6, duration: 12, finished: false,
                                         updatedAtUnix: older, device: "TV", equivalentPaths: [fixture])
        var connected = link
        connected.candidates = { [candidate] }
        let page = HistoryPageModel(session: connected, open: { _, _ in }, reveal: { _ in }, pageSize: 1)
        page.refresh()
        guard case .sections(let sections) = page.content else { return XCTFail("missing verified views") }
        XCTAssertEqual(sections.count, 1)
        let entries = try XCTUnwrap(sections.first?.entries)
        XCTAssertEqual(entries.count, 2, "a page boundary must not split the disclosure")
        XCTAssertEqual(entries.first?.group, "copies:" + id)
        XCTAssertEqual(entries.last?.group, entries.first?.group)
        XCTAssertEqual(entries.first?.state, .finished)
        XCTAssertEqual(entries.last?.updatedAtUnix, older)
        XCTAssertEqual(entries.last?.device, "TV")
        XCTAssertEqual(entries.last?.resumeFrom, 6)
        XCTAssertTrue(page.hasMore)
        let disconnected = HistoryPageModel(session: link, open: { _, _ in }, reveal: { _ in })
        disconnected.refresh()
        guard case .sections(let local) = disconnected.content else { return XCTFail("missing local views") }
        XCTAssertTrue(local.flatMap(\.entries).allSatisfy { $0.group == nil && $0.remoteId == nil })
    }

    func testHidingAndRestoringAnOlderResumePreservesChronologyAndPosition() throws {
        let shelf = ContinueWatchingModel(session: link) { _, _ in }
        shelf.refresh()
        let stream = try XCTUnwrap(shelf.entries.last)
        shelf.hide(stream)
        XCTAssertTrue(shelf.recent)
        XCTAssertEqual(shelf.entries.map(\.source), [MediaSource(kind: .local, location: fixture)])
        let page = HistoryPageModel(session: link, open: { _, _ in }, reveal: { _ in })
        page.setSearch("seeded")
        guard case .sections(let sections) = page.content else { return XCTFail("missing hidden item") }
        let hidden = try XCTUnwrap(sections.first?.entries.first)
        XCTAssertEqual(hidden.resumeFrom, 1325.5)
        XCTAssertEqual(hidden.hiddenFromContinue, true)
        page.hide(hidden, fromHistory: false)
        shelf.refresh()
        XCTAssertEqual(shelf.entries.first?.source, MediaSource(kind: .local, location: fixture))
        XCTAssertEqual(shelf.entries.last?.source, stream.source)
        XCTAssertTrue(shelf.recent)
        XCTAssertEqual(shelf.entries.last?.resumeFrom, 1325.5)
        page.changeCategory(hidden, to: .movie)
        page.setCategory(.movie)
        guard case .sections(let movies) = page.content else { return XCTFail("category was not saved") }
        XCTAssertEqual(movies.first?.entries.first?.category, .movie)
        page.changeCategory(hidden, to: nil)
        XCTAssertEqual(page.content, .noMatch("seeded"))
    }

    func testMoreFiltersRespectManualTypeAndClearOnGuestEntry() throws {
        let page = HistoryPageModel(session: link, open: { _, _ in }, reveal: { _ in })
        page.refresh()
        guard case .sections(let sections) = page.content else { return XCTFail("missing fixture") }
        let local = try XCTUnwrap(sections.flatMap(\.entries).first { $0.source.kind == .local })
        page.changeCategory(local, to: .concert)
        page.showMoreFilters = true
        page.setCategory(.concert)
        page.setFilter(.source, to: "Local")
        guard case .sections(let concerts) = page.content else { return XCTFail("missing concert") }
        XCTAssertEqual(concerts.flatMap(\.entries).map(\.category), [.concert])
        XCTAssertEqual(page.summary, "Local")
        page.setFilter(.device, to: "TV")
        XCTAssertEqual(page.content, .noMatch("TV Local"))
        page.clearFilters()
        XCTAssertNil(page.category)
        XCTAssertTrue(page.filters.isEmpty)
        page.changeCategory(local, to: .clip)
        page.setSearch("клипы")
        guard case .sections(let clips) = page.content else { return XCTFail("missing clip") }
        XCTAssertEqual(clips.flatMap(\.entries).map(\.category), [.clip])
        page.setFilter(.date, to: "Yesterday")
        page.setPrivate(true)
        XCTAssertFalse(page.showMoreFilters)
        XCTAssertTrue(page.filters.isEmpty)
        XCTAssertTrue(page.search.isEmpty)
    }

    func testARemovalFromThePageIsWrittenToTheHistoryFile() throws {
        let page = HistoryPageModel(session: link, open: { _, _ in }, reveal: { _ in })
        page.refresh()
        guard case .sections(let sections) = page.content else { return XCTFail("no sections: \(page.content)") }
        XCTAssertFalse(sections.contains { $0.header.isEmpty })
        let entries = sections.flatMap(\.entries)
        XCTAssertEqual(entries.count, 2)
        let stream = try XCTUnwrap(entries.first { $0.source.kind == .url })

        page.remove(stream)
        XCTAssertNil(page.notice)
        guard case .sections(let after) = page.content else { return XCTFail("no sections: \(page.content)") }
        XCTAssertEqual(after.flatMap(\.entries).map(\.source), [MediaSource(kind: .local, location: fixture)])
        // The removal answers once its own write is done.
        let saved = try JSONSerialization.jsonObject(with: Data(contentsOf: data.appendingPathComponent("history.json")))
        let files = try XCTUnwrap((saved as? [String: Any])?["files"] as? [String: Any])
        XCTAssertEqual(Set(files.keys), [fixture])

        page.setSearch("seeded")
        XCTAssertEqual(page.content, .noMatch("seeded"))
        page.setSearch("fixture")
        guard case .sections(let found) = page.content else { return XCTFail("no match for the fixture: \(page.content)") }
        XCTAssertEqual(found.flatMap(\.entries).map(\.title), ["fixture"])
    }

    func testThePrivateSwitchReachesTheSessionAndHidesResumePositions() {
        let page = HistoryPageModel(session: link, open: { _, _ in }, reveal: { _ in })
        let shelf = ContinueWatchingModel(session: link) { _, _ in }
        page.refresh()
        XCTAssertFalse(page.privateSession)

        page.setPrivate(true)
        XCTAssertNil(page.notice)
        XCTAssertTrue(page.privateSession)
        shelf.refresh()
        XCTAssertTrue(shelf.privateSession)
        XCTAssertTrue(shelf.entries.isEmpty, "a guest cannot see past titles or progress")
        XCTAssertEqual(page.content, .empty)

        page.setPrivate(false)
        XCTAssertFalse(page.privateSession)
        shelf.refresh()
        XCTAssertEqual(shelf.entries.last?.resumeFrom, 1325.5)
    }

    func testRetentionPrunesPersistsAndClearKeepsMediaFiles() throws {
        // Seed an old entry (45 days ago) alongside the recent fixture.
        let now = Int64(Date().timeIntervalSince1970)
        let oldMedia = root.appendingPathComponent("old.mp4")
        XCTAssertTrue(FileManager.default.createFile(atPath: oldMedia.path, contents: Data()))
        let document: [String: Any] = [
            "version": 2,
            "files": [
                fixture!: ["position": 10.0, "duration": 60.0, "finished": false, "updated_at_unix": now - 60],
                oldMedia.path: ["position": 20.0, "duration": 60.0, "finished": false, "updated_at_unix": now - 45 * 86_400],
            ],
        ]
        let bytes = try JSONSerialization.data(withJSONObject: document, options: [.sortedKeys])
        try bytes.write(to: data.appendingPathComponent("history.json"), options: .atomic)

        client.close()
        client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: data.path,
            configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path,
            hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")]))

        let page = HistoryPageModel(session: link, open: { _, _ in }, reveal: { _ in })
        page.refresh()
        page.refreshPrivacy()
        XCTAssertEqual(page.retention, .forever)
        XCTAssertEqual(page.entryCount, 2)

        page.setRetention(.days30)
        XCTAssertNil(page.notice)
        XCTAssertEqual(page.retention, .days30)
        XCTAssertEqual(page.entryCount, 1)
        XCTAssertTrue(page.summary.contains("30 days"), page.summary)
        XCTAssertTrue(page.endCap.contains("30 days"), page.endCap)
        XCTAssertTrue(FileManager.default.fileExists(atPath: oldMedia.path), "pruning never deletes user media")

        // Relaunching a fresh session preserves 30-day retention and starts with private session off.
        page.setPrivate(true)
        XCTAssertTrue(page.privateSession)
        client.close()
        client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: data.path,
            configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path,
            hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")]))
        let relaunched = HistoryPageModel(session: link, open: { _, _ in }, reveal: { _ in })
        relaunched.refresh()
        relaunched.refreshPrivacy()
        XCTAssertFalse(relaunched.privateSession)
        XCTAssertEqual(relaunched.retention, .days30)
        XCTAssertEqual(relaunched.entryCount, 1)

        // Clear removes all rows and marks cleared, leaving media files intact.
        relaunched.clearHistory()
        XCTAssertNil(relaunched.notice)
        XCTAssertTrue(relaunched.cleared)
        XCTAssertEqual(relaunched.content, .empty)
        XCTAssertTrue(FileManager.default.fileExists(atPath: fixture), "clearing history must never delete media")
        XCTAssertTrue(FileManager.default.fileExists(atPath: oldMedia.path))
    }
}
