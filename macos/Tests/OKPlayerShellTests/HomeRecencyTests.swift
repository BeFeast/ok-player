import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

/// Exercise the same history queries as the Mac app against the real session.
/// The profiles, YouTube entries and remote candidate are synthetic.
final class HomeRecencyTests: XCTestCase {
    @MainActor
    func testFinishedYouTubeVideoLeadsHomeAndHistoryAheadOfOlderJellyfinMovie() throws {
        try checkFeed(state: .finished, position: 0, resume: nil)
    }

    @MainActor
    func testUnfinishedYouTubeVideoLeadsHomeAndHistoryAheadOfOlderJellyfinMovie() throws {
        try checkFeed(state: .progress, position: 125, resume: 125)
    }

    @MainActor
    func testShortYouTubeViewLeadsHomeWithPlayAfterLibraryRefresh() throws {
        try checkFeed(state: .barely, position: 4, resume: nil)
    }

    @MainActor
    func testKnownYouTubeTitlesAppearOnHomeAndInHistoryBeforeReplay() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let now = Int64(Date().timeIntervalSince1970)
        func row(_ title: String, minutesAgo: Int64, position: Double = 0) -> [String: Any] {
            ["title": title, "duration": 600.0, "position": position, "finished": position == 0,
             "updated_at_unix": now - minutesAgo * 60]
        }
        // The two newest plays have only a placeholder. One title survives
        // in an older viewing, the other only in a saved copy of the queue.
        let latest = "https://www.youtube.com/watch?v=SampleVid15"
        let next = "https://youtu.be/SampleVid14?t=8"
        let playlists = SavedPlaylistStore(configDirectory: root.appendingPathComponent("config"))
        try await playlists.saveSnapshot(label: "Music", entries: [
            SavedPlaylistEntry(label: "Studio tour", source: .youtube(url: "https://www.youtube.com/watch?v=SampleVid14"))
        ])
        let client = try seededClient(in: root, files: [
            latest: row("Untitled media", minutesAgo: 1),
            next: row("Untitled media", minutesAgo: 2, position: 125),
            "https://youtu.be/SampleVid15": row("Evening rehearsal", minutesAgo: 60, position: 77),
            "https://www.youtube.com/watch?v=SampleVid13": row("Sound check", minutesAgo: 90),
        ])
        defer { client.close() }
        let link = HistorySessionLink(query: { client.query($0) }, dispatch: { client.dispatch($0) })
        var opened: [MediaSource] = []
        _ = NSApplication.shared
        let surfaces = HistoryIntegration(session: link, open: { source, _ in opened.append(source) },
                                          openFile: {}, posters: HistoryPosters(canDecode: false))
        let home = surfaces.welcome
        let history = surfaces.page
        surfaces.present(.home)
        XCTAssertEqual(home.entries.first?.title, "Evening rehearsal")
        XCTAssertEqual(home.entries.first?.state, .finished)
        // The saved queue is read asynchronously. If the first query raced
        // that read, an already visible Home must refresh without reopening.
        if home.entries.dropFirst().first?.title != "Studio tour" {
            let updated = expectation(description: "Saved title reached Home")
            client.onBatch = { batch in
                surfaces.sessionChanged(batch)
                if home.entries.dropFirst().first?.title == "Studio tour" {
                    client.onBatch = nil
                    updated.fulfill()
                }
            }
            defer { client.onBatch = nil }
            await fulfillment(of: [updated], timeout: 4)
        }
        XCTAssertEqual(home.entries.dropFirst().first?.title, "Studio tour")
        XCTAssertEqual(home.entries.dropFirst().first?.resumeFrom, 125)
        XCTAssertTrue(home.canExpand)
        home.showAll = true
        home.refresh()
        XCTAssertTrue(home.showAll)
        XCTAssertEqual(home.entries.map(\.title),
                       ["Evening rehearsal", "Studio tour", "Evening rehearsal", "Sound check"])
        surfaces.showHistory()
        guard case .sections(let sections) = history.content else { return XCTFail("Missing history") }
        XCTAssertEqual(sections.flatMap(\.entries).map(\.title), home.entries.map(\.title))
        history.setSearch("rehearsal")
        guard case .sections(let matches) = history.content else { return XCTFail("Missing title match") }
        XCTAssertEqual(matches.flatMap(\.entries).first?.source.location, latest)
        XCTAssertTrue(opened.isEmpty)
        surfaces.hideHistory()
        home.resume(try XCTUnwrap(home.entries.first))
        XCTAssertEqual(opened, [MediaSource(kind: .url, location: latest)])
    }

    @MainActor
    private func checkFeed(state: HistoryState, position: Double, resume: Double?) throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let now = Int64(Date().timeIntervalSince1970)
        let urls = (1...15).map { String(format: "https://www.youtube.com/watch?v=SampleVid%02d", $0) }
        var files: [String: Any] = [:]
        for (index, url) in urls.enumerated() {
            files[url] = [
                "title": "YouTube video \(index + 1)", "duration": 600.0,
                "position": index == 14 ? position : 0.0, "finished": index != 14 || state == .finished,
                "updated_at_unix": now - Int64(15 - index) * 600,
            ] as [String: Any]
        }
        let movie = HistoryCandidate(id: String(repeating: "a", count: 64), title: "Older movie",
                                     category: .movie, position: 960, duration: 7200, finished: false,
                                     updatedAtUnix: now - 2 * 86400)
        let expected = Array(urls.reversed()) + ["jellyfin:" + movie.id]
        _ = NSApplication.shared
        for relaunch in [false, true] {
            let client = try relaunch ? openClient(in: root) : seededClient(in: root, files: files)
            defer { client.close() }
            var candidates = relaunch ? [movie] : []
            let link = HistorySessionLink(query: { client.query($0) }, dispatch: { client.dispatch($0) },
                                          candidates: { candidates }, playRemote: { _, _, _ in
                XCTFail("The latest video must not open the older movie")
            })
            var opened: [MediaSource] = []
            let surfaces = HistoryIntegration(session: link, open: { source, _ in opened.append(source) },
                                              openFile: {}, posters: HistoryPosters(canDecode: false))
            let home = surfaces.welcome
            surfaces.present(.home)
            XCTAssertEqual(home.entries.map(\.source.location), relaunch ? expected : Array(urls.reversed()))
            // History receives the refreshed library before Home is shown again.
            candidates = [movie]
            surfaces.showHistory()
            guard case .sections(let sections) = surfaces.page.content else { return XCTFail("Missing history") }
            XCTAssertEqual(sections.flatMap(\.entries).map(\.source.location), expected)
            surfaces.hideHistory()
            XCTAssertEqual(home.entries.map(\.source.location), expected)
            let latest = try XCTUnwrap(home.entries.first)
            XCTAssertEqual(latest.title, "YouTube video 15")
            XCTAssertEqual(latest.category, .youtube)
            XCTAssertEqual(latest.state, state)
            XCTAssertEqual(latest.resumeFrom, resume)
            XCTAssertEqual(home.recent, resume == nil)
            XCTAssertEqual(home.entries.last?.resumeFrom, 960)
            try captureAndPlay(home, latest: latest, compact: relaunch)
            XCTAssertEqual(opened, [MediaSource(kind: .url, location: urls[14])])
        }
    }

    @MainActor
    private func seededClient(in root: URL, files: [String: Any]) throws -> SessionClient {
        let data = root.appendingPathComponent("data")
        try FileManager.default.createDirectory(at: data, withIntermediateDirectories: true)
        let document: [String: Any] = ["version": 2, "files": files]
        try JSONSerialization.data(withJSONObject: document)
            .write(to: data.appendingPathComponent("history.json"), options: .atomic)
        return try openClient(in: root)
    }

    @MainActor
    private func openClient(in root: URL) throws -> SessionClient {
        let data = root.appendingPathComponent("data")
        return try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: data.path, configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path, hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")]))
    }

    @MainActor
    private func captureAndPlay(_ home: ContinueWatchingModel, latest: HistoryEntry, compact: Bool) throws {
        _ = NSApplication.shared
        let frame = NSRect(x: 0, y: 0, width: compact ? 540 : 1280, height: compact ? 310 : 720)
        let window = NSWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.appearance = NSAppearance(named: .darkAqua)
        let root = PaletteSurface(fill: .canvas)
        root.frame = frame
        window.contentView = root
        var controls: [String: HistoryControl] = [:]
        let pane = FirstClickHostingView(rootView: WelcomeView(model: home, posters: HistoryPosters(canDecode: false)) {
            controls = $0
        })
        pane.sizingOptions = []
        pane.frame = root.bounds
        root.addSubview(pane)
        let label = latest.resumeFrom == nil ? "Play" : "Resume"
        let actionID = "action:\(label):\(latest.id)"
        let until = Date().addingTimeInterval(3)
        repeat {
            root.layoutSubtreeIfNeeded()
            root.displayIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.015))
        } while controls[actionID] == nil && Date() < until
        XCTAssertFalse(window.isVisible)
        XCTAssertNotNil(controls["title:" + latest.id])
        let previewID = compact ? "thumbnail:" + latest.id : "featured-preview"
        XCTAssertEqual(controls[previewID]?.frame.isEmpty, false)
        XCTAssertEqual(controls[actionID]?.frame.isEmpty, false)
        XCTAssertEqual(controls["featured-preview"] == nil, compact)
        if let directory = ProcessInfo.processInfo.environment["OKP_HOME_RECENCY_EVIDENCE"] {
            let image = try XCTUnwrap(root.bitmapImageRepForCachingDisplay(in: root.bounds))
            root.effectiveAppearance.performAsCurrentDrawingAppearance { root.cacheDisplay(in: root.bounds, to: image) }
            let destination = URL(fileURLWithPath: directory, isDirectory: true)
            try FileManager.default.createDirectory(at: destination, withIntermediateDirectories: true)
            let suffix = compact ? "-compact" : ""
            let action = latest.state == .barely ? "short" : label.lowercased()
            let name = "home-\(action)\(suffix).png"
            let data = try XCTUnwrap(image.representation(using: .png, properties: [:]))
            try data.write(to: destination.appendingPathComponent(name), options: .atomic)
        }
        let activate = try XCTUnwrap(controls[latest.id]?.activate)
        activate()
    }
}
