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
            emptyMessage: "No chapters. Add a bookmark to mark moments.",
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
        XCTAssertEqual(pane.emptyLabel.stringValue, "No chapters. Add a bookmark to mark moments.")
        XCTAssertFalse(pane.privacyBanner.isHidden)
        XCTAssertEqual(pane.privacyBanner.text, "Private session is on — new bookmarks won’t be saved.")

        // Explicit write failure banner toggles cleanly.
        pane.showBookmarkError("Couldn’t save bookmark: Permission denied")
        XCTAssertFalse(pane.errorBanner.isHidden)
        XCTAssertEqual(pane.errorBanner.text, "Couldn’t save bookmark: Permission denied")
        pane.showBookmarkError(nil)
        XCTAssertTrue(pane.errorBanner.isHidden)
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
        XCTAssertEqual(view.markerTicks, [30.0 / 95.0, 60.0 / 95.0, 90.0 / 95.0])
        XCTAssertNil(view.emptyMessage)
        XCTAssertEqual(try GoldenFixtures.encodedObject(reply), try GoldenFixtures.object(name))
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
        pane.show(ChaptersView(emptyMessage: "No chapters. Add a bookmark to mark moments."),
                  source: nil, thumbnails: nil)
        XCTAssertTrue(pane.markersHeadingLabel.isHidden)
        XCTAssertTrue(pane.markersCaptionLabel.isHidden)
        XCTAssertTrue(pane.markerRows.isEmpty)
        XCTAssertFalse(pane.emptyBox.isHidden)
    }
}
