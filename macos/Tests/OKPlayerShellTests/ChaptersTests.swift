import AppKit
import XCTest
@testable import OKPlayerShell

final class ChaptersTests: XCTestCase {
    func testChaptersQueryReplyDecodesAndRoundTripsGoldenFixture() throws {
        let name = "chapters/query-reply-chapters.json"
        let reply = try GoldenFixtures.decode(QueryReply.self, name)
        guard case .chapters(let view) = reply.result else {
            return XCTFail("expected chapters query reply")
        }
        XCTAssertEqual(view.chapters.count, 2)
        XCTAssertEqual(view.currentIndex, 1)
        XCTAssertTrue(view.canPrevious)
        XCTAssertFalse(view.canNext)
        XCTAssertEqual(view.chaptersHeading, "CHAPTERS · 2")
        XCTAssertNil(view.emptyMessage)
        XCTAssertEqual(view.bookmarks.count, 1)
        XCTAssertEqual(view.bookmarks[0].title, "Key scene")
        XCTAssertEqual(view.bookmarks[0].timeLabel, "00:42")
        XCTAssertEqual(view.bookmarksHeading, "BOOKMARKS · 1")
        XCTAssertTrue(view.bookmarksSupported)
        XCTAssertTrue(view.canAddBookmark)
        XCTAssertFalse(view.privateSession)
        XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object(name))
    }

    func testChaptersPanePresentsChaptersEmptyStateAndBookmarkActions() {
        _ = NSApplication.shared
        let pane = ChaptersPane()
        var dispatched: [Command] = []
        pane.dispatch = { dispatched.append($0) }

        let populated = ChaptersView(
            chapters: [
                ChapterRow(index: 0, time: 0, title: "Cold Open", timeLabel: "00:00", isCurrent: false),
                ChapterRow(index: 1, time: 60, title: "Main Titles", timeLabel: "01:00", isCurrent: true),
            ],
            currentIndex: 1,
            canPrevious: true,
            canNext: false,
            chaptersHeading: "CHAPTERS · 2",
            emptyMessage: nil,
            bookmarks: [
                BookmarkRow(time: 42.5, customTitle: "Key scene", title: "Key scene", timeLabel: "00:42"),
            ],
            bookmarksHeading: "BOOKMARKS · 1",
            bookmarkTicks: [0.35],
            bookmarksSupported: true,
            canAddBookmark: true,
            privateSession: false,
            privacyNotice: nil
        )
        let source = MediaSource(kind: .local, location: "/Users/example/Movies/film.mkv")
        pane.show(populated, source: source, thumbnails: nil)

        XCTAssertFalse(pane.chaptersHeadingLabel.isHidden)
        XCTAssertTrue(pane.emptyBox.isHidden)
        XCTAssertEqual(pane.chapterRows.count, 2)
        XCTAssertEqual(pane.bookmarkRows.count, 1)
        XCTAssertTrue(pane.privacyBanner.isHidden)
        XCTAssertTrue(pane.errorBanner.isHidden)

        // Chapter click dispatches select.
        pane.chapterRows[0].activate()
        // Bookmark jump, rename, remove, and add dispatch expected chapter actions.
        pane.bookmarkRows[0].jump()
        pane.commitRename(at: 42.5, title: "Climax")
        pane.bookmarkRows[0].removeButton.performClick(nil)
        pane.addBookmarkButton.performClick(nil)

        XCTAssertEqual(dispatched, [
            .chapters(action: .select(index: 0)),
            .chapters(action: .jumpBookmark(time: 42.5)),
            .chapters(action: .renameBookmark(time: 42.5, title: "Climax")),
            .chapters(action: .removeBookmark(time: 42.5)),
            .chapters(action: .addBookmark(time: nil, title: nil)),
        ])

        // Chapterless private view shows honest empty state + privacy notice, no invented markers.
        let emptyPrivate = ChaptersView(
            chapters: [],
            currentIndex: nil,
            canPrevious: false,
            canNext: false,
            chaptersHeading: nil,
            emptyMessage: "No chapters in this media yet.",
            bookmarks: [],
            bookmarksHeading: "BOOKMARKS · 0",
            bookmarkTicks: [],
            bookmarksSupported: true,
            canAddBookmark: false,
            privateSession: true,
            privacyNotice: "Private session is on — new bookmarks won’t be saved."
        )
        pane.show(emptyPrivate, source: source, thumbnails: nil)
        XCTAssertTrue(pane.chapterRows.isEmpty)
        XCTAssertFalse(pane.emptyBox.isHidden)
        XCTAssertEqual(pane.emptyLabel.stringValue, "No chapters in this media yet.")
        XCTAssertFalse(pane.privacyBanner.isHidden)
        XCTAssertEqual(pane.privacyBanner.text, "Private session is on — new bookmarks won’t be saved.")

        // Explicit write failure banner toggles cleanly.
        pane.showBookmarkError("Couldn’t save bookmark: Permission denied")
        XCTAssertFalse(pane.errorBanner.isHidden)
        XCTAssertEqual(pane.errorBanner.text, "Couldn’t save bookmark: Permission denied")
        pane.showBookmarkError(nil)
        XCTAssertTrue(pane.errorBanner.isHidden)
    }

    func testSelectingAVisibleChapterKeepsTheListAndItsFramesInPlace() throws {
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 320, height: 360),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let pane = ChaptersPane()
        window.contentView = pane
        var view = ChaptersView(chapters: (0..<12).map {
            ChapterRow(index: $0, time: Double($0 * 60), title: "Section \($0)",
                       timeLabel: "\($0):00", isCurrent: $0 == 0)
        }, currentIndex: 0, canNext: true, chaptersHeading: "CHAPTERS · 12")
        pane.show(view, source: nil, thumbnails: nil)
        window.layoutIfNeeded()
        let target = pane.chapterRows[2]
        target.setThumbnail(NSImage(size: NSSize(width: 160, height: 90)))
        window.layoutIfNeeded()
        let initial = pane.scrollView.documentVisibleRect
        view.currentIndex = 2
        view.canPrevious = true
        view.chapters[0].isCurrent = false
        view.chapters[2].isCurrent = true
        pane.show(view, source: nil, thumbnails: nil)
        window.layoutIfNeeded()
        XCTAssertTrue(target === pane.chapterRows[2])
        XCTAssertTrue(target.row.isCurrent)
        XCTAssertFalse(pane.chapterRows[0].row.isCurrent)
        XCTAssertTrue(target.hasDecodedThumbnail)
        XCTAssertEqual(initial, pane.scrollView.documentVisibleRect)
        XCTAssertTrue(target.visibleRect.contains(target.bounds))
    }

    func testStreamChapterRowsUseTheMissingFrameSpaceAndWrapLongTitles() throws {
        _ = NSApplication.shared
        let frame = NSRect(x: 0, y: 0, width: 316, height: 460)
        let window = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let panel = UpNextPanel()
        window.contentView = panel
        var dispatched: [Command] = []
        panel.dispatch = { dispatched.append($0) }
        let longTitle = "How to record the guitar and edit the whole performance"
        let view = ChaptersView(chapters: [
            ChapterRow(index: 0, time: 0, title: "Opening", timeLabel: "00:00", isCurrent: true),
            ChapterRow(index: 1, time: 601, title: longTitle, timeLabel: "10:01", isCurrent: false),
        ], currentIndex: 0, chaptersHeading: "CHAPTERS · 2")
        panel.showChapters(view, source: MediaSource(kind: .url, location: "https://example.org/film"))
        window.layoutIfNeeded()
        let first = try XCTUnwrap(panel.chaptersPane.chapterRows.first)
        let second = try XCTUnwrap(panel.chaptersPane.chapterRows.last)
        XCTAssertLessThanOrEqual(second.titleLabel.frame.minX, 16, "No permanent empty thumbnail column")
        XCTAssertEqual(first.titleLabel.frame.minX, second.titleLabel.frame.minX, accuracy: 1)
        XCTAssertEqual(first.timeLabel.frame.maxX, second.timeLabel.frame.maxX, accuracy: 1)
        XCTAssertGreaterThan(second.titleLabel.frame.height, first.titleLabel.frame.height + 6)
        XCTAssertLessThan(second.titleLabel.frame.maxX, second.timeLabel.frame.minX)
        XCTAssertTrue(second.bounds.contains(second.titleLabel.frame))
        XCTAssertEqual(second.toolTip, longTitle)
        for label in [second.titleLabel, second.timeLabel] {
            let center = NSPoint(x: label.bounds.midX, y: label.bounds.midY)
            let point = label.convert(center, to: second.superview)
            XCTAssertTrue(second.hitTest(point) === second)
        }
        XCTAssertTrue(second.accessibilityPerformPress())
        XCTAssertEqual(dispatched, [.chapters(action: .select(index: 1))])
    }

    func testChapterThumbnailArrivalAndRemovalPreserveTheSeekTarget() throws {
        _ = NSApplication.shared
        let frame = NSRect(x: 0, y: 0, width: 288, height: 60)
        let window = NSWindow(contentRect: frame, styleMask: [.borderless], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let row = ChapterRowView(row: ChapterRow(index: 2, time: 120, title: "New scene",
                                                timeLabel: "02:00", isCurrent: false))
        window.contentView = row
        window.layoutIfNeeded()
        let initialWidth = row.titleLabel.frame.width
        let initialTime = row.timeLabel.frame
        let image = NSImage(size: NSSize(width: 160, height: 90))
        row.setThumbnail(image)
        window.layoutIfNeeded()
        XCTAssertTrue(row.decodedImage === image)
        let preview = try XCTUnwrap(row.subviews.compactMap { $0 as? ChapterThumbnail }.first)
        XCTAssertEqual(preview.bounds.size, CGSize(width: 80, height: 45))
        XCTAssertLessThan(preview.frame.maxX, row.titleLabel.frame.minX)
        XCTAssertEqual(row.timeLabel.frame.minX, row.titleLabel.frame.minX, accuracy: 1)
        XCTAssertLessThan(row.timeLabel.frame.maxY, row.titleLabel.frame.minY)
        XCTAssertTrue(row.bounds.contains(row.timeLabel.frame))
        XCTAssertTrue(row.hitTest(CGPoint(x: preview.frame.midX, y: preview.frame.midY)) === row)
        XCTAssertEqual(row.bounds.size, frame.size)
        row.setThumbnail(nil)
        window.layoutIfNeeded()
        XCTAssertFalse(row.hasDecodedThumbnail)
        XCTAssertEqual(row.titleLabel.frame.width, initialWidth, accuracy: 1)
        XCTAssertEqual(row.timeLabel.frame, initialTime)
    }

    func testUpNextControllerRoutesChapterStepsAndBookmarkFeedback() {
        _ = NSApplication.shared
        let controller = UpNextController()
        var dispatched: [Command] = []
        var notices: [String] = []
        var chaptersUpdates: [ChaptersView] = []
        var currentView = ChaptersView(
            chapters: [
                ChapterRow(index: 0, time: 0, title: "Cold Open", timeLabel: "00:00", isCurrent: true),
                ChapterRow(index: 1, time: 60, title: "Main Titles", timeLabel: "01:00", isCurrent: false),
            ],
            currentIndex: 0,
            canPrevious: false,
            canNext: true,
            chaptersHeading: "CHAPTERS · 2",
            emptyMessage: nil,
            bookmarks: [],
            bookmarksHeading: "BOOKMARKS · 0",
            bookmarkTicks: [],
            bookmarksSupported: true,
            canAddBookmark: true,
            privateSession: false,
            privacyNotice: nil
        )
        controller.dispatch = { command in
            dispatched.append(command)
            switch command {
            case .chapters(action: .addBookmark):
                return .chapters(result: .suppressed(message: "Private session — bookmark not saved"))
            default:
                return .accepted(requestId: 1)
            }
        }
        controller.query = { query in
            if case .chapters = query { return .chapters(view: currentView) }
            return nil
        }
        controller.onQueueError = { notices.append($0) }
        controller.onChaptersChange = { chaptersUpdates.append($0) }

        var snapshot = SessionSnapshot()
        snapshot.source = MediaSource(kind: .local, location: "/Users/example/Movies/film.mkv")
        controller.sessionChanged(playlist: PlaylistState(), snapshot: snapshot)

        XCTAssertEqual(chaptersUpdates.last, currentView)
        controller.stepChapter(.next)
        controller.stepChapter(.previous)
        controller.addBookmarkAtCurrentPosition()

        XCTAssertEqual(dispatched, [
            .chapters(action: .next),
            .chapters(action: .previous),
            .chapters(action: .addBookmark(time: nil, title: nil)),
        ])
        XCTAssertEqual(notices, ["Private session — bookmark not saved"])
        XCTAssertEqual(controller.panel.chaptersPane.errorBanner.text, "Private session — bookmark not saved")
        XCTAssertFalse(controller.panel.chaptersPane.errorBanner.isHidden)

        currentView.canNext = false
        controller.refreshChapters()
        XCTAssertEqual(chaptersUpdates.last?.canNext, false)
    }

    func testIntervalMarkersReplyDecodesAndRoundTripsGoldenFixture() throws {
        let name = "chapters/query-reply-chapters-markers.json"
        let reply = try GoldenFixtures.decode(QueryReply.self, name)
        guard case .chapters(let view) = reply.result else { return XCTFail("expected chapters query reply") }
        XCTAssertTrue(view.chapters.isEmpty)
        XCTAssertEqual(view.markers.map(\.time), [0, 30, 60, 90])
        XCTAssertEqual(view.markers.map(\.title), ["Marker 1", "Marker 2", "Marker 3", "Marker 4"])
        XCTAssertEqual(view.markersHeading, "INTERVAL MARKERS · 4")
        XCTAssertEqual(view.markersCaption, "Evenly spaced preview points for media without chapter metadata.")
        XCTAssertEqual(view.markerTicks, [0.25, 0.5, 0.75])
        XCTAssertNil(view.emptyMessage)
        XCTAssertEqual(view.detection, DetectionRow(heading: "SCENE DETECTION", title: "Detect chapters",
                                                    subtitle: "Scan for scene changes in the background",
                                                    canDetect: true))
        XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object(name))
    }

    /// The Linux empty state: no chapters, no markers, and Detect chapters resolved to its
    /// honest no-engine status.
    func testEmptyChaptersReplyDecodesAndRoundTripsGoldenFixture() throws {
        let name = "chapters/query-reply-chapters-empty.json"
        let reply = try GoldenFixtures.decode(QueryReply.self, name)
        guard case .chapters(let view) = reply.result else { return XCTFail("expected chapters query reply") }
        XCTAssertEqual(view.emptyMessage, "No chapters in this media yet.")
        XCTAssertEqual(view.detection?.title, "Scene detection isn't available yet")
        XCTAssertEqual(view.detection?.canDetect, false)
        XCTAssertNil(view.detection?.subtitle)
        XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object(name))
    }

    func testChaptersPaneShowsDetectChaptersAboveTheEmptyStateAndOnlyTheActionDispatches() throws {
        _ = NSApplication.shared
        let pane = ChaptersPane()
        var dispatched: [Command] = []
        pane.dispatch = { dispatched.append($0) }
        let source = MediaSource(kind: .local, location: "/Users/example/Movies/clip.mp4")
        let idle = ChaptersView(
            detection: DetectionRow(heading: "SCENE DETECTION", title: "Detect chapters",
                                    subtitle: "Scan for scene changes in the background", canDetect: true),
            emptyMessage: "No chapters in this media yet.",
            bookmarksHeading: "BOOKMARKS · 0", bookmarksSupported: true, canAddBookmark: true
        )
        pane.show(idle, source: source, thumbnails: nil)
        XCTAssertFalse(pane.detectionHeadingLabel.isHidden)
        XCTAssertEqual(pane.detectionHeadingLabel.stringValue, "SCENE DETECTION")
        XCTAssertFalse(pane.detectionRow.isHidden)
        XCTAssertEqual(pane.detectionRow.titleLabel.stringValue, "Detect chapters")
        XCTAssertEqual(pane.detectionRow.subtitleLabel.stringValue, "Scan for scene changes in the background")
        XCTAssertFalse(pane.emptyBox.isHidden)
        XCTAssertEqual(pane.emptyLabel.stringValue, "No chapters in this media yet.")
        pane.detectionRow.activate()
        XCTAssertEqual(dispatched, [.chapters(action: .detectChapters)])

        var unavailable = idle
        unavailable.detection = DetectionRow(heading: "SCENE DETECTION",
                                             title: "Scene detection isn't available yet",
                                             subtitle: nil, canDetect: false)
        pane.show(unavailable, source: source, thumbnails: nil)
        XCTAssertEqual(pane.detectionRow.titleLabel.stringValue, "Scene detection isn't available yet")
        XCTAssertTrue(pane.detectionRow.subtitleLabel.isHidden)
        pane.detectionRow.activate()
        XCTAssertEqual(dispatched.count, 1, "a status row is not an action")

        // Negative control: a chaptered view has no detection section at all.
        pane.show(ChaptersView(chapters: [ChapterRow(index: 0, time: 0, title: "Intro", timeLabel: "00:00",
                                                     isCurrent: true)],
                               chaptersHeading: "CHAPTERS · 1"),
                  source: source, thumbnails: nil)
        XCTAssertTrue(pane.detectionHeadingLabel.isHidden)
        XCTAssertTrue(pane.detectionRow.isHidden)
        XCTAssertTrue(pane.emptyBox.isHidden)
    }

    func testDetectChaptersFailureIsAToastNotABookmarkBanner() {
        _ = NSApplication.shared
        let controller = UpNextController()
        var notices: [String] = []
        var queries = 0
        controller.dispatch = { command in
            if case .chapters(action: .detectChapters) = command {
                return .chapters(result: .failed(message: "Scene detection isn't available yet"))
            }
            return .accepted(requestId: 1)
        }
        controller.query = { query in
            if case .chapters = query {
                queries += 1
                return .chapters(view: ChaptersView(emptyMessage: "No chapters in this media yet."))
            }
            return nil
        }
        controller.onQueueError = { notices.append($0) }
        controller.panel.chaptersPane.dispatch?(.chapters(action: .detectChapters))
        XCTAssertEqual(notices, ["Scene detection isn't available yet"])
        XCTAssertTrue(controller.panel.chaptersPane.errorBanner.isHidden)
        XCTAssertGreaterThan(queries, 0, "the pane refreshes to show the status")
    }

    func testChaptersPaneListsIntervalMarkersAndAClickSeeksToOne() throws {
        _ = NSApplication.shared
        let pane = ChaptersPane()
        var dispatched: [Command] = []
        pane.dispatch = { dispatched.append($0) }
        let reply = try GoldenFixtures.decode(QueryReply.self, "chapters/query-reply-chapters-markers.json")
        guard case .chapters(let view) = reply.result else { return XCTFail("expected chapters query reply") }
        pane.show(view, source: MediaSource(kind: .local, location: "/Users/example/Movies/long.mp4"), thumbnails: nil)

        XCTAssertFalse(pane.markersHeadingLabel.isHidden)
        XCTAssertEqual(pane.markersHeadingLabel.stringValue, "INTERVAL MARKERS · 4")
        XCTAssertFalse(pane.markersCaptionLabel.isHidden)
        XCTAssertTrue(pane.emptyBox.isHidden, "markers replace the empty state")
        XCTAssertTrue(pane.chapterRows.isEmpty, "markers are not chapters")
        XCTAssertEqual(pane.markerRows.map(\.titleLabel.stringValue), ["Marker 1", "Marker 2", "Marker 3", "Marker 4"])
        XCTAssertEqual(pane.markerRows[2].timeLabel.stringValue, "01:00")
        pane.markerRows[2].activate()
        XCTAssertEqual(dispatched, [.seek(seconds: 60, mode: .absolute, precision: .exact)])
    }

    /// Negative control: a view without markers shows the empty state and no marker rows.
    func testChaptersPaneWithoutMarkersKeepsTheEmptyState() {
        _ = NSApplication.shared
        let pane = ChaptersPane()
        pane.show(ChaptersView(emptyMessage: "No chapters in this media yet."),
                  source: nil, thumbnails: nil)
        XCTAssertTrue(pane.markersHeadingLabel.isHidden)
        XCTAssertTrue(pane.markersCaptionLabel.isHidden)
        XCTAssertTrue(pane.markerRows.isEmpty)
        XCTAssertFalse(pane.emptyBox.isHidden)
    }
}
