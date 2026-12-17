import AppKit
import XCTest
@testable import OKPlayerShell

final class JellyfinChapterFrameTests: XCTestCase {
    private let movie = MediaSource(kind: .url, location: "okpjellyfin://one/Jellyfin.mkv")

    func testDirectPlayNeverUsesThePageStoryboardOrReplay() {
        _ = NSApplication.shared
        let controller = UpNextController()
        var pageQueries = 0
        let view = ChaptersView(chapters: [
            ChapterRow(index: 0, time: 0, title: "Intro", timeLabel: "00:00", isCurrent: true),
        ], currentIndex: 0)
        controller.query = {
            switch $0 {
            case .chapters: return .chapters(view: view)
            case .chapterFrames:
                pageQueries += 1
                return .chapterFrames(replayPath: nil, frames: [])
            default: return nil
            }
        }
        var snapshot = SessionSnapshot(status: .playing, source: movie)
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot)
        controller.registryCommandRan()
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot, framesChanged: true)
        XCTAssertEqual(pageQueries, 0)
        snapshot.source = MediaSource(kind: .url, location: "https://www.youtube.com/watch?v=0123456789a")
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot)
        XCTAssertEqual(pageQueries, 1)
    }

    @MainActor
    func testCurrentThenVisibleChaptersAndScrolledRowsKeepTheirSeekTimes() async throws {
        _ = NSApplication.shared
        let controller = UpNextController()
        let window = host(controller)
        defer { window.close() }
        let pane = controller.panel.chaptersPane
        let view = ChaptersView(chapters: (0..<30).map {
            ChapterRow(index: $0, time: Double($0 * 10), title: "Scene \($0)",
                       timeLabel: "\($0 * 10)s", isCurrent: $0 == 1)
        }, currentIndex: 1, chaptersHeading: "CHAPTERS · 30")
        controller.query = {
            if case .chapters = $0 { return .chapters(view: view) }
            return nil
        }
        var starts: [Double] = []
        var firstReply: (@MainActor (NSImage?) -> Void)?
        let frame = NSImage(size: NSSize(width: 80, height: 45))
        pane.requestJellyfinFrame = { [movie] location, start, end, reply in
            XCTAssertEqual(location, movie.location)
            XCTAssertEqual(end, start == 290 ? 295 : start + 10)
            starts.append(start)
            if starts.count == 1 {
                firstReply = reply
            } else {
                reply(start == 0 ? nil : frame)
            }
        }
        let snapshot = SessionSnapshot(status: .paused, source: movie, duration: 295)
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot)
        window.layoutIfNeeded()
        await nextTurn()
        XCTAssertTrue(starts.isEmpty)
        controller.registryCommandRan()
        window.layoutIfNeeded()
        let clip = pane.scrollView.contentView
        let visible = pane.chapterRows.filter { clip.bounds.intersects(clip.convert($0.bounds, from: $0)) }
        XCTAssertLessThanOrEqual(clip.bounds.height, 410)
        XCTAssertLessThanOrEqual(visible.count, 8)
        XCTAssertGreaterThan(visible.count, 1)
        XCTAssertLessThan(visible.count, view.chapters.count)
        await nextTurn()
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot, framesChanged: true)
        await nextTurn()
        XCTAssertEqual(starts, [10], "At most one read at a time, current chapter first")
        try XCTUnwrap(firstReply)(frame)
        for _ in 0...visible.count { await nextTurn() }
        XCTAssertEqual(starts.sorted(), visible.map { $0.row.time }, "Do not retry a missing frame on every update")
        XCTAssertFalse(pane.chapterRows[0].hasDecodedThumbnail)
        XCTAssertTrue(pane.chapterRows[1].decodedImage === frame)
        let last = try XCTUnwrap(pane.chapterRows.last)
        XCTAssertFalse(last.hasDecodedThumbnail)
        last.scrollToVisible(last.bounds)
        window.layoutIfNeeded()
        for _ in 0...visible.count { await nextTurn() }
        XCTAssertTrue(last.hasDecodedThumbnail)
        XCTAssertLessThan(starts.count, view.chapters.count)
        var actions: [Command] = []
        pane.dispatch = { actions.append($0) }
        last.activate()
        XCTAssertEqual(actions, [.chapters(action: .select(index: 29))])
    }

    @MainActor
    func testLateMarkerFramesCannotSurviveHiddenTabPrivateSessionOrSourceChange() async throws {
        _ = NSApplication.shared
        let controller = UpNextController()
        let window = host(controller)
        defer { window.close() }
        let pane = controller.panel.chaptersPane
        var view = ChaptersView(markers: [
            IntervalMarkerRow(index: 0, time: 0, title: "Marker 1", timeLabel: "00:00"),
            IntervalMarkerRow(index: 1, time: 30, title: "Marker 2", timeLabel: "00:30"),
        ], markersHeading: "INTERVAL MARKERS · 2")
        controller.query = {
            if case .chapters = $0 { return .chapters(view: view) }
            return nil
        }
        var snapshot = SessionSnapshot(status: .opening, source: movie)
        var reads: [String] = []
        var replies: [@MainActor (NSImage?) -> Void] = []
        pane.requestJellyfinFrame = { location, start, end, reply in
            reads.append(location)
            XCTAssertEqual(end, start == 0 ? 30 : 0)
            replies.append(reply)
        }
        let frame = NSImage(size: NSSize(width: 80, height: 45))
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot)
        controller.registryCommandRan()
        window.layoutIfNeeded()
        await nextTurn()
        XCTAssertTrue(reads.isEmpty)
        snapshot.status = .playing
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot)
        await nextTurn()
        let hiddenReply = try XCTUnwrap(replies.last)
        controller.panel.select(.upNext)
        hiddenReply(frame)
        await nextTurn()
        XCTAssertEqual(reads.count, 1)
        XCTAssertFalse(pane.markerRows[0].hasDecodedThumbnail)

        controller.panel.select(.chapters)
        window.layoutIfNeeded()
        await nextTurn()
        XCTAssertEqual(reads.count, 2)
        try XCTUnwrap(replies.last)(frame)
        await nextTurn()
        XCTAssertTrue(pane.markerRows[0].hasDecodedThumbnail)
        XCTAssertEqual(reads.count, 3)
        let privateReply = try XCTUnwrap(replies.last)
        view.privateSession = true
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot)
        privateReply(frame)
        await nextTurn()
        XCTAssertTrue(pane.markerRows.allSatisfy { !$0.hasDecodedThumbnail })
        XCTAssertEqual(reads.count, 3)

        view.privateSession = false
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot)
        window.layoutIfNeeded()
        await nextTurn()
        let oldReply = try XCTUnwrap(replies.last)
        let other = MediaSource(kind: .url, location: "okpjellyfin://two/Jellyfin.mkv")
        snapshot.source = other
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot)
        window.layoutIfNeeded()
        oldReply(frame)
        await nextTurn()
        XCTAssertEqual(reads, [movie.location, movie.location, movie.location, movie.location, other.location])
        XCTAssertFalse(pane.markerRows[0].hasDecodedThumbnail)
        try XCTUnwrap(replies.last)(frame)
        XCTAssertTrue(pane.markerRows[0].decodedImage === frame)
        controller.hide()
        await nextTurn()
        XCTAssertEqual(reads.count, 5)
    }

    @MainActor
    private func host(_ controller: UpNextController) -> NSWindow {
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 352, height: 410),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 352, height: 410))
        window.contentView = root
        let panel = controller.panel
        panel.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(panel)
        NSLayoutConstraint.activate([
            panel.topAnchor.constraint(equalTo: root.topAnchor),
            panel.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            panel.widthAnchor.constraint(equalToConstant: 352),
            panel.heightAnchor.constraint(equalToConstant: 410),
        ])
        return window
    }

    /// Drain the main-queue layout pass that chooses the next row.
    @MainActor
    private func nextTurn() async {
        await withCheckedContinuation { continuation in
            DispatchQueue.main.async { continuation.resume() }
        }
    }
}
