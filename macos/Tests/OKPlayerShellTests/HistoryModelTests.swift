import AppKit
import SwiftUI
import XCTest
@testable import OKPlayerShell

/// A session for the history views: it answers each history query with what the
/// test sets and records every history query and action it is sent.
final class RecordingHistorySession {
    var answer: (HistoryQuery) -> QueryResult? = { _ in nil }
    var reply: (HistoryAction) -> DispatchResult = { _ in .history(result: .done) }
    private(set) var queries: [HistoryQuery] = []
    private(set) var actions: [HistoryAction] = []

    var link: HistorySessionLink {
        HistorySessionLink(
            query: { [unowned self] query in
                guard case .history(let history) = query else {
                    return .rejected(reason: .malformed, message: "not a history query: \(query)")
                }
                self.queries.append(history)
                return self.answer(history)
            },
            dispatch: { [unowned self] command in
                guard case .history(let action) = command else {
                    return .rejected(reason: .malformed, message: "not a history command: \(command)")
                }
                self.actions.append(action)
                return self.reply(action)
            },
            utcOffsetSeconds: { 7200 })
    }

    func count(_ kind: (HistoryQuery) -> Bool) -> Int {
        queries.filter(kind).count
    }
}

/// The history query answers in rust/crates/okp-session/fixtures/history.
enum HistoryFixtures {
    static func result(_ name: String) throws -> QueryResult {
        try GoldenFixtures.decode(QueryReply.self, name).result
    }

    static func shelfReply() throws -> QueryResult { try result("history/query-reply-welcome-shelf.json") }

    static func pageReply() throws -> QueryResult {
        let reply = try result("history/query-reply-page.json")
        guard case .history(.page(_, let failed, let copy, let summary, let end, let sections)) = reply else {
            throw Mismatch(description: "not a history page")
        }
        return .history(result: .page(privateSession: false, readFailed: failed, unreadableCopy: copy,
                                      summary: summary, endCap: end, sections: sections))
    }

    struct Mismatch: Error, CustomStringConvertible {
        let description: String
    }

    /// The shelf fixture's entry: a local file in progress.
    static func localEntry() throws -> HistoryEntry {
        guard case .history(.welcomeShelf(_, let entries)) = try shelfReply(), let entry = entries.first else {
            throw Mismatch(description: "the shelf fixture lists no entry")
        }
        return entry
    }

    /// The page fixture's sections: one finished stream, earlier.
    static func pageSections() throws -> [HistorySection] {
        guard case .history(.page(_, _, _, _, _, let sections)) = try pageReply() else {
            throw Mismatch(description: "the page fixture is not a page")
        }
        return sections
    }

    static func page(privateSession: Bool = false, sections: [HistorySection] = []) -> QueryResult {
        .history(result: .page(privateSession: privateSession, readFailed: false, unreadableCopy: nil,
                               summary: "Everything you’ve opened · kept forever",
                               endCap: "End of history · kept forever", sections: sections))
    }
}

/// The Continue watching shelf, the History page and the islands' refresh rules,
/// over a recording session fed with the golden history documents.
final class HistoryModelTests: XCTestCase {
    private struct Opened: Equatable {
        var source: MediaSource
        var resumeFrom: Double?
    }

    private var session: RecordingHistorySession!
    private var opened: [Opened] = []
    private var revealed: [URL] = []

    override func setUp() {
        session = RecordingHistorySession()
        opened = []
        revealed = []
    }

    private func shelfModel() -> ContinueWatchingModel {
        ContinueWatchingModel(session: session.link) { [unowned self] source, resumeFrom in
            self.opened.append(Opened(source: source, resumeFrom: resumeFrom))
        }
    }

    private func pageModel() -> HistoryPageModel {
        HistoryPageModel(session: session.link,
                         open: { [unowned self] source, resumeFrom in
                             self.opened.append(Opened(source: source, resumeFrom: resumeFrom))
                         },
                         reveal: { [unowned self] url in self.revealed.append(url) })
    }

    // MARK: Continue watching

    override func record(_ issue: XCTIssue) {
        super.record(issue)
        if name.contains("testWelcomeShelf") {
            print("::error::Shelf geometry, line \(issue.sourceCodeContext.location?.lineNumber ?? 0) — \(issue.compactDescription)")
        }
    }

    private var shelfActions: [String] = []

    @MainActor
    func testFirstRunKeepsNativeOpenButtonAccessibleThroughDragAndCancel() {
        _ = NSApplication.shared
        let firstRun = WelcomeFirstRun()
        firstRun.frame = CGRect(x: 0, y: 0, width: 440, height: 252)
        firstRun.layoutSubtreeIfNeeded()
        let button = firstRun.openButton
        var opens = 0
        button.onOpen = { opens += 1 }
        let original = firstRun.convert(button.bounds, from: button)
        XCTAssertTrue(firstRun.bounds.contains(original))
        let peers = button.superview?.subviews.compactMap { $0 as? NSButton } ?? []
        let url = peers.first { $0.accessibilityLabel() == "Open URL" }
        XCTAssertNotNil(url)
        if let url {
            let urlRect = firstRun.convert(url.bounds, from: url)
            XCTAssertTrue(firstRun.bounds.contains(urlRect))
            XCTAssertGreaterThan(urlRect.minX, original.maxX)
            XCTAssertEqual(urlRect.midY, original.midY, accuracy: 1)
            let library = firstRun.libraryButton
            let libraryRect = firstRun.convert(library.bounds, from: library)
            XCTAssertTrue(firstRun.bounds.contains(libraryRect))
            XCTAssertGreaterThan(libraryRect.minX, urlRect.maxX)
            XCTAssertTrue(library.canBecomeKeyView)
            var openedLibrary = false
            library.onOpen = { openedLibrary = true }
            library.performClick(nil)
            XCTAssertTrue(openedLibrary)
        }
        XCTAssertTrue(button.isBordered)
        XCTAssertNotNil(button.image)
        XCTAssertEqual(button.accessibilityLabel(), "Open File")
        XCTAssertTrue(button.canBecomeKeyView)
        button.dragActive = true
        firstRun.layoutSubtreeIfNeeded()
        XCTAssertEqual(original, firstRun.convert(button.bounds, from: button))
        button.dragActive = false
        XCTAssertEqual(opens, 0)
        button.performClick(nil)
        XCTAssertEqual(opens, 1)
    }

    @MainActor
    private func mountedShelf(width: CGFloat, height: CGFloat, count: Int,
                              studio: ColorScheme? = nil, azure: Bool = false,
                              title: String = "A live concert recording with a long title that wraps across lines",
                              inspect: (NSView) throws -> Void = { _ in }) throws -> ([HistoryEntry], [String: HistoryControl]) {
        _ = NSApplication.shared
        let sample = try HistoryFixtures.localEntry()
        let entries = (0..<count).map { index in
            var entry = sample
            entry.source.location = "Clip \(index).mkv"
            entry.title = index == 0 ? title : "Encore"
            entry.karaoke = index == 0
            return entry
        }
        session.answer = { _ in .history(result: .welcomeShelf(privateSession: false, entries: entries)) }
        let model = shelfModel()
        model.onOpenFile = { [unowned self] in self.shelfActions.append("file") }
        model.onOpenURL = { [unowned self] in self.shelfActions.append("url") }
        model.onShowHistory = { [unowned self] in self.shelfActions.append("history") }
        model.onShowSettings = { [unowned self] in self.shelfActions.append("settings") }
        model.refresh()
        var controls: [String: HistoryControl] = [:]
        let view = WelcomeView(model: model, posters: HistoryPosters(canDecode: false)) { controls = $0 }
        // Match the app's fixed-size host. Preferences can initially contain
        // only the footer while SwiftUI is measuring the scroll view.
        let suite = "HomeAppearance-" + UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(studio != nil, forKey: "OKPlayerRivieraScope")
        defaults.set(azure, forKey: "OKPlayerAzureLight")
        let host = NSHostingView(rootView: view.defaultAppStorage(defaults).environment(\.colorScheme, studio ?? .light))
        host.sizingOptions = []
        host.frame = CGRect(x: 0, y: 0, width: width, height: height)
        let window = NSWindow(contentRect: host.frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        window.alphaValue = 0
        if studio == nil { window.orderFront(nil) }
        let deadline = Date().addingTimeInterval(2)
        repeat {
            host.layoutSubtreeIfNeeded()
            window.displayIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        } while (controls["drop-target"] == nil || entries.contains { controls[$0.id] == nil }) && Date() < deadline
        try inspect(host)
        return (entries, controls)
    }

    private func checkOpeningActions(_ frames: [String: CGRect], width: CGFloat) throws {
        let file = try XCTUnwrap(frames["open-file-button"])
        let url = try XCTUnwrap(frames["open-url-button"])
        let footer = try XCTUnwrap(frames["footer"])
        let drop = try XCTUnwrap(frames["drop-target"])
        let history = try XCTUnwrap(frames["shelf-arrow"])
        let heading = try XCTUnwrap(frames["shelf-heading"])
        XCTAssertTrue(heading.contains(history))
        XCTAssertEqual(history.maxX, heading.maxX, accuracy: 0.5)
        XCTAssertNil(frames["footer-navigation"])
        let status = try XCTUnwrap(frames["recording-status"])
        let gear = try XCTUnwrap(frames["footer-settings"])
        XCTAssertTrue(footer.contains(status))
        XCTAssertLessThan(status.maxX, footer.midX)
        XCTAssertEqual(gear.size, CGSize(width: 28, height: 28))
        XCTAssertEqual(gear.maxX, footer.maxX - 24, accuracy: 0.5)
        XCTAssertEqual(file.minY, url.minY, accuracy: 0.5)
        XCTAssertEqual(file.height, url.height, accuracy: 0.5)
        XCTAssertLessThan(file.maxX, url.minX)
        for button in [file, url] {
            // The large native button bezel varies between macOS versions.
            XCTAssertGreaterThanOrEqual(button.height, 28)
            XCTAssertLessThanOrEqual(button.height, 40)
            XCTAssertTrue(CGRect(x: 0, y: 0, width: width, height: footer.minY).contains(button))
        }
        XCTAssertTrue(drop.contains(CGPoint(x: width / 2, y: footer.minY / 2)))
    }

    @MainActor
    func testRivieraAndScopeKeepTheNewestTitlePlayableAcrossTheEntireBackdrop() throws {
        for scheme in [ColorScheme.light, .dark] {
            let (cards, controls) = try mountedShelf(width: 1200, height: 800, count: 3, studio: scheme)
            let preview = try XCTUnwrap(controls["featured-preview"])
            let play = try XCTUnwrap(controls[cards[0].id]?.frame)
            let progress = try XCTUnwrap(controls["progress:" + cards[0].id]?.frame)
            let tile = try XCTUnwrap(controls["thumbnail:" + cards[1].id]?.frame)
            XCTAssertEqual(preview.frame.width, 1200, accuracy: 1)
            XCTAssertTrue(preview.frame.contains(play))
            XCTAssertTrue(preview.frame.contains(progress))
            XCTAssertGreaterThan(tile.minY, preview.frame.maxY)
            if scheme == .light {
                XCTAssertGreaterThan(progress.minY, play.maxY)
                XCTAssertEqual(tile.width, 170, accuracy: 1)
            } else {
                XCTAssertGreaterThan(progress.minX, play.maxX)
                XCTAssertEqual(tile.width, 208, accuracy: 1)
            }
            try XCTUnwrap(preview.activate)()
            XCTAssertEqual(opened.last?.source, cards.first?.source)
            try XCTUnwrap(controls["home-history"]?.activate)()
            XCTAssertEqual(shelfActions.last, "history")
        }
    }

    @MainActor
    func testWelcomeReturnSamplesTheCanvasOutsideTheFullWidthMoviePoster() throws {
        for scheme in [ColorScheme.light, .dark] {
            let (_, controls) = try mountedShelf(width: 1024, height: 599, count: 2, studio: scheme)
            let viewport = try XCTUnwrap(controls["drop-target"]?.frame)
            let poster = try XCTUnwrap(controls["featured-preview"]?.frame)
            let host = CGRect(x: 0, y: 0, width: 1024, height: 599)
            let samples = try XCTUnwrap(VerifyRun.welcomeCanvasSamples(controls: controls, host: host, imageHeight: 1354))
            XCTAssertEqual(samples.count, 10)
            for (x, y) in samples {
                let point = CGPoint(x: CGFloat(x) / 2, y: CGFloat(y) / 2 - 78)
                XCTAssertTrue(viewport.contains(point))
                XCTAssertGreaterThan(point.y, poster.maxY)
                XCTAssertLessThan(min(point.x - viewport.minX, viewport.maxX - point.x), 16)
            }
        }
    }

    /// The artwork runs behind the top row (card 31). A press on the row must
    /// not reach it, and below the row a drag moves the window.
    @MainActor
    func testHomeArtworkDragsTheWindowBelowTheTopRowAndKeepsItsTextClearOfIt() throws {
        func areas(_ view: NSView) -> [WindowDragArea.Surface] {
            (view as? WindowDragArea.Surface).map { [$0] } ?? view.subviews.flatMap(areas)
        }
        for scheme in [ColorScheme.light, .dark] {
            for width: CGFloat in [440, 700, 1000, 1197] {
                for title in ["Test clip long", "A live concert recording with a long title that wraps across lines"] {
                    var artwork = CGRect.zero
                    let (_, controls) = try mountedShelf(width: width, height: 673, count: 3, studio: scheme,
                                                         azure: true, title: title) { host in
                        let found = areas(host)
                        XCTAssertEqual(found.count, 1)
                        let area = try XCTUnwrap(found.first)
                        artwork = area.convert(area.bounds, to: host)
                        let opens = opened.count
                        area.click()
                        XCTAssertEqual(opened.count, opens + 1)
                    }
                    let place = "\(title), \(scheme), \(width)"
                    let poster = try XCTUnwrap(controls["featured-preview"]?.frame)
                    XCTAssertEqual(poster.minY, 0, accuracy: 1, place)
                    XCTAssertEqual(artwork.minY, BrowserToolbar.height, accuracy: 1, place)
                    XCTAssertEqual(artwork.maxY, poster.maxY, accuracy: 1, place)
                    let heading = try XCTUnwrap(controls["shelf-heading"]?.frame)
                    XCTAssertGreaterThanOrEqual(heading.minY, BrowserToolbar.height, place)
                }
            }
        }
    }

    @MainActor
    func testAzureTitleStaysInsideTheWashWithoutChangingScopeOrPlayback() throws {
        for width: CGFloat in [440, 1200] {
            let (cards, controls) = try mountedShelf(width: width, height: 800, count: 3, studio: .light, azure: true)
            let preview = try XCTUnwrap(controls["featured-preview"])
            let title = try XCTUnwrap(controls["title:" + cards[0].id]?.frame)
            XCTAssertTrue(preview.frame.contains(title))
            XCTAssertLessThanOrEqual(title.maxX, width * (width < 620 ? 0.76 : 0.35) + 1)
            try XCTUnwrap(preview.activate)()
            XCTAssertEqual(opened.last?.source, cards[0].source)
            try XCTUnwrap(controls[cards[1].id]?.activate)()
            XCTAssertEqual(opened.last?.source, cards[1].source)
        }
        let (dark, original) = try mountedShelf(width: 1200, height: 800, count: 3, studio: .dark)
        let (_, selected) = try mountedShelf(width: 1200, height: 800, count: 3, studio: .dark, azure: true)
        for id in ["title:" + dark[0].id, "progress:" + dark[0].id, "thumbnail:" + dark[1].id] {
            XCTAssertEqual(try XCTUnwrap(original[id]?.frame), try XCTUnwrap(selected[id]?.frame))
        }
    }

    @MainActor
    func testWelcomeShelfPlacesResumeAndProgressOnTheBackdropAboveEqualCards() throws {
        for size in [CGSize(width: 680, height: 500), CGSize(width: 960, height: 580),
                     CGSize(width: 1120, height: 780)] {
            let (cards, controls) = try mountedShelf(width: size.width, height: size.height, count: 3)
            let frames = controls.mapValues(\.frame)
            try checkOpeningActions(frames, width: size.width)
            let preview = try XCTUnwrap(frames["featured-preview"])
            let first = try XCTUnwrap(frames[cards[0].id])
            let title = try XCTUnwrap(frames["title:\(cards[0].id)"])
            let progress = try XCTUnwrap(frames["progress:\(cards[0].id)"])
            let heading = try XCTUnwrap(frames["shelf-heading"])
            let marker = try XCTUnwrap(frames["karaoke-badge:\(cards[0].id)"])
            XCTAssertGreaterThan(preview.width, size.width * 0.85)
            for element in [heading, title, first, marker, progress] {
                XCTAssertTrue(preview.insetBy(dx: -1, dy: -1).contains(element), "\(element) outside \(preview)")
            }
            XCTAssertGreaterThanOrEqual(title.minY, heading.maxY)
            XCTAssertGreaterThanOrEqual(marker.minY, title.maxY)
            XCTAssertLessThan(title.maxY, first.minY)
            XCTAssertGreaterThan(progress.minX, first.maxX)
            XCTAssertGreaterThan(progress.width, 70)
            let left = try XCTUnwrap(frames[cards[1].id])
            let right = try XCTUnwrap(frames[cards[2].id])
            XCTAssertEqual(left.size, right.size)
            XCTAssertEqual(left.minY, right.minY, accuracy: 1)
            XCTAssertGreaterThan(left.minY, preview.maxY)
            XCTAssertLessThan(left.maxX, right.minX)
            for entry in cards.dropFirst() {
                let row = try XCTUnwrap(frames[entry.id])
                let thumb = try XCTUnwrap(frames["thumbnail:\(entry.id)"])
                XCTAssertTrue(row.insetBy(dx: -1, dy: -1).contains(thumb))
                XCTAssertEqual(thumb.height, thumb.width * 9 / 16, accuracy: 1)
                XCTAssertLessThan(row.maxY, try XCTUnwrap(frames["open-file-button"]).minY)
            }
        }
    }

    @MainActor
    func testWelcomeShelfHasAVisiblePlayTargetBeforeHover() throws {
        let (cards, controls) = try mountedShelf(width: 960, height: 580, count: 3)
        let preview = try XCTUnwrap(controls["featured-preview"])
        let mark = try XCTUnwrap(controls["play:\(cards[0].id)"]?.frame)
        XCTAssertGreaterThanOrEqual(mark.width, 40)
        XCTAssertTrue(preview.frame.contains(mark))
        XCTAssertLessThan(mark.maxX, preview.frame.midX)
        XCTAssertGreaterThan(mark.minY, preview.frame.midY)
        try XCTUnwrap(preview.activate)()
        XCTAssertEqual(opened, [Opened(source: cards[0].source, resumeFrom: nil)])
    }

    @MainActor
    func testHistoryCoversReflowIntoRowsAtTheWindowFloor() throws {
        _ = NSApplication.shared
        var section = try XCTUnwrap(HistoryFixtures.pageSections().first)
        let first = try HistoryFixtures.localEntry()
        var second = first
        second.source.location = "Another clip.mp4"
        section.entries = [first, second]
        let reply = HistoryFixtures.page(sections: [section])
        session.answer = { _ in reply }
        let model = pageModel()
        model.refresh()
        var controls: [String: HistoryControl] = [:]
        model.prefersCovers = true
        let view = HistoryView(model: model, posters: HistoryPosters(canDecode: false)) { controls = $0 }
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        host.frame = CGRect(x: 0, y: 0, width: 860, height: 580)
        let window = NSWindow(contentRect: host.frame, styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        window.contentView = host
        window.alphaValue = 0
        window.orderFront(nil)
        func settle(cover: Bool) {
            let deadline = Date().addingTimeInterval(2)
            repeat {
                host.layoutSubtreeIfNeeded()
                window.displayIfNeeded()
                RunLoop.main.run(until: Date().addingTimeInterval(0.01))
            } while (controls[first.id] == nil || controls[second.id] == nil ||
                     (controls["resume:\(second.id)"] != nil) != cover) && Date() < deadline
        }
        settle(cover: true)
        let back = try XCTUnwrap(controls["back"]?.frame)
        let query = try XCTUnwrap(controls["search"]?.frame)
        let privacy = try XCTUnwrap(controls["private-toggle"]?.frame)
        XCTAssertEqual(query.midY, back.midY, accuracy: 1)
        XCTAssertEqual(query.midY, privacy.midY, accuracy: 1)
        XCTAssertLessThan(back.maxX, query.minX)
        XCTAssertLessThan(query.maxX, privacy.minX)
        XCTAssertGreaterThan(query.width, 180)
        let left = try XCTUnwrap(controls[first.id]?.frame)
        let right = try XCTUnwrap(controls[second.id]?.frame)
        XCTAssertEqual(left.minY, right.minY, accuracy: 1)
        XCTAssertLessThan(left.maxX, right.minX)
        let poster = try XCTUnwrap(controls["resume:\(second.id)"])
        XCTAssertEqual(poster.frame.height, poster.frame.width * 9 / 16, accuracy: 1)
        try XCTUnwrap(poster.activate)()
        XCTAssertEqual(opened, [Opened(source: second.source, resumeFrom: nil)])
        window.setContentSize(NSSize(width: 440, height: 252))
        settle(cover: false)
        let top = try XCTUnwrap(controls[first.id]?.frame)
        let bottom = try XCTUnwrap(controls[second.id]?.frame)
        XCTAssertLessThanOrEqual(top.maxY, bottom.minY)
        XCTAssertGreaterThan(top.width, left.width)
        XCTAssertNil(controls["resume:\(second.id)"])
        for id in ["back", "search", first.id, "actions:\(first.id)", "footer", "footer-navigation"] {
            let frame = try XCTUnwrap(controls[id]?.frame)
            XCTAssertTrue(host.bounds.contains(frame), "\(id) \(frame) outside \(host.bounds)")
        }
    }

    @MainActor
    func testWelcomeShelfPreviewAndResumeRowsOpenTheirOwnSources() throws {
        let (cards, controls) = try mountedShelf(width: 960, height: 580, count: 2)
        for id in ["featured-preview", cards[0].id, cards[1].id, "open-file-button", "open-url-button",
                   "shelf-arrow", "footer-settings"] {
            let activate = try XCTUnwrap(controls[id]?.activate, id)
            activate()
        }
        XCTAssertEqual(opened, [cards[0], cards[0], cards[1]].map { Opened(source: $0.source, resumeFrom: nil) })
        XCTAssertEqual(shelfActions, ["file", "url", "history", "settings"])
        let second = try XCTUnwrap(controls[cards[1].id]?.frame)
        let preview = try XCTUnwrap(controls["featured-preview"]?.frame)
        XCTAssertGreaterThan(second.minY, preview.maxY)
    }

    @MainActor
    func testWelcomeShelfKeepsResumeInsideTheBackdropForASingleTitle() throws {
        let (cards, controls) = try mountedShelf(width: 960, height: 580, count: 1)
        let preview = try XCTUnwrap(controls["featured-preview"]?.frame)
        let row = try XCTUnwrap(controls[cards[0].id]?.frame)
        XCTAssertEqual(preview.midX, 480, accuracy: 1)
        XCTAssertTrue(preview.contains(row))
        XCTAssertGreaterThan(preview.width, 840)
        XCTAssertFalse(controls.keys.contains { $0.hasPrefix("thumbnail:") })
    }

    @MainActor
    func testWelcomeShelfReservesRoomForTheDropHintInANarrowWindow() throws {
        let (_, controls) = try mountedShelf(width: 440, height: 500, count: 1)
        XCTAssertNotNil(controls["featured-preview"])
        try checkOpeningActions(controls.mapValues(\.frame), width: 440)
        let shelf = try XCTUnwrap(controls["shelf"]?.frame)
        let file = try XCTUnwrap(controls["open-file-button"]?.frame)
        XCTAssertLessThanOrEqual(shelf.maxY, file.minY)
    }

    @MainActor
    func testCompactCaptionLeavesTheEntireWatchedBarVisible() throws {
        for count in [2, 3] {
            let (cards, controls) = try mountedShelf(width: 440, height: 252, count: count)
            let lead = cards[0].id
            let caption = try XCTUnwrap(controls["caption:\(lead)"]?.frame)
            let bar = try XCTUnwrap(controls["progress:\(lead)"]?.frame)
            let cover = try XCTUnwrap(controls["thumbnail:\(lead)"]?.frame)
            XCTAssertGreaterThanOrEqual(bar.height, 3)
            XCTAssertTrue(cover.contains(bar))
            XCTAssertLessThanOrEqual(caption.maxY, bar.minY)
        }
    }

    @MainActor
    func testWelcomeShelfShowsAllThreeVideosAboveTheOpenActionsAtMinimumSize() throws {
        // Reserve the title bar as well as the footer in a 440 × 280 window.
        for width: CGFloat in [440, 760] {
            let (cards, controls) = try mountedShelf(width: width, height: 252, count: 3)
            let frames = controls.mapValues(\.frame)
            try checkOpeningActions(frames, width: width)
            let shelf = try XCTUnwrap(frames["shelf"])
            let file = try XCTUnwrap(frames["open-file-button"])
            let heading = try XCTUnwrap(frames["shelf-heading"])
            XCTAssertLessThan(shelf.maxY, file.minY)
            XCTAssertGreaterThan(shelf.minY, heading.maxY)
            XCTAssertGreaterThanOrEqual(shelf.minX, 0)
            XCTAssertLessThanOrEqual(shelf.maxX, width)
            let lead = try XCTUnwrap(frames[cards[0].id])
            let upper = try XCTUnwrap(frames[cards[1].id])
            let lower = try XCTUnwrap(frames[cards[2].id])
            XCTAssertGreaterThan(upper.minX, lead.maxX)
            XCTAssertGreaterThan(lower.minY, upper.maxY)
            XCTAssertEqual(upper.minY, lead.minY, accuracy: 1)
            XCTAssertEqual(lower.maxY, lead.maxY, accuracy: 1)
            XCTAssertEqual(lower.size, upper.size)
            XCTAssertGreaterThanOrEqual(upper.height, 36)
            XCTAssertNotNil(frames["karaoke-badge:\(cards[0].id)"])
            for entry in cards {
                let row = try XCTUnwrap(frames[entry.id])
                let image = try XCTUnwrap(frames["thumbnail:\(entry.id)"])
                let title = try XCTUnwrap(frames["title:\(entry.id)"])
                XCTAssertTrue(shelf.insetBy(dx: -1, dy: -1).contains(row))
                XCTAssertTrue(row.insetBy(dx: -1, dy: -1).contains(image))
                XCTAssertTrue(row.insetBy(dx: -1, dy: -1).contains(title))
                XCTAssertEqual(image.height, image.width * 9 / 16, accuracy: 1)
                try XCTUnwrap(controls[entry.id]?.activate)()
            }
            XCTAssertEqual(opened.map(\.source), cards.map(\.source))
            opened.removeAll()
        }
    }

    func testTheShelfListsTheSessionsWelcomeShelfAnswer() throws {
        let shelf = try HistoryFixtures.shelfReply()
        session.answer = { _ in shelf }
        let model = shelfModel()
        XCTAssertTrue(model.isFirstRun, "nothing is listed before the session answers")
        model.refresh()
        XCTAssertEqual(session.queries, [.continueWatching(limit: UInt32.max, utcOffsetSeconds: 7200)])
        XCTAssertEqual(model.entries.map(\.title), ["Severance S02E03"])
        XCTAssertEqual(model.entries.first?.stateLabel, "30m left")
        XCTAssertEqual(model.entries.first?.whenLabel, "Today 21:14")
        XCTAssertFalse(model.isFirstRun)
        XCTAssertFalse(model.privateSession)
        XCTAssertNil(model.problem)
    }

    func testAClickOnACardOpensItAndLeavesThePositionToTheSession() throws {
        let shelf = try HistoryFixtures.shelfReply()
        session.answer = { _ in shelf }
        let model = shelfModel()
        model.refresh()
        let card = try XCTUnwrap(model.entries.first)
        model.resume(card)
        XCTAssertEqual(opened, [Opened(source: MediaSource(kind: .local,
                                                           location: "/Users/example/Movies/Severance/Season 02/Severance S02E03.mkv"),
                                       resumeFrom: nil)])
        XCTAssertTrue(session.actions.isEmpty, "opening is not a history action")
    }

    func testOpenInKaraokeIsOfferedOnlyForACachedResult() throws {
        let shelf = try HistoryFixtures.result("history/query-reply-welcome-shelf-karaoke.json")
        session.answer = { _ in shelf }
        let model = shelfModel()
        var karaoke: [Opened] = []
        model.onOpenInKaraoke = { source, resumeFrom in karaoke.append(Opened(source: source, resumeFrom: resumeFrom)) }
        model.refresh()
        let card = try XCTUnwrap(model.entries.first)
        XCTAssertTrue(card.hasKaraoke)
        model.openInKaraoke(card)
        XCTAssertEqual(karaoke, [Opened(source: card.source, resumeFrom: nil)])
        XCTAssertTrue(opened.isEmpty, "Open in Karaoke is not a plain open")

        var stale = card
        stale.karaoke = nil
        model.openInKaraoke(stale)
        var missing = card
        missing.available = false
        XCTAssertFalse(missing.hasKaraoke, "a missing file has no badge")
        model.openInKaraoke(missing)
        XCTAssertEqual(karaoke.count, 1, "no cached result, no Open in Karaoke")
    }

    func testAnEmptyOrUnreadableShelfShowsTheFirstRunCard() {
        let model = shelfModel()
        session.answer = { _ in .history(result: .welcomeShelf(privateSession: true, entries: [])) }
        model.refresh()
        XCTAssertTrue(model.isFirstRun)
        XCTAssertTrue(model.privateSession)
        XCTAssertNil(model.problem)

        session.answer = { _ in .rejected(reason: .invalidArgument, message: "the session is closed") }
        model.refresh()
        XCTAssertTrue(model.isFirstRun)
        XCTAssertEqual(model.problem, "the session is closed")

        session.answer = { _ in nil }
        model.refresh()
        XCTAssertEqual(model.problem, "There is no playback session.")
    }

    // MARK: History page

    func testTheHistoryPageLoadsThenShowsTheSessionsDayGroups() throws {
        let page = try HistoryFixtures.pageReply()
        session.answer = { _ in page }
        let model = pageModel()
        XCTAssertEqual(model.content, .loading)
        XCTAssertTrue(session.queries.isEmpty)

        model.refresh()
        XCTAssertEqual(session.queries, [.timeline(search: "", utcOffsetSeconds: 7200, limit: 24)])
        let sections = try HistoryFixtures.pageSections()
        XCTAssertEqual(model.content, .sections(sections))
        XCTAssertEqual(sections.map(\.header), ["EARLIER"])
        XCTAssertEqual(model.summary, "Everything you’ve opened · kept forever")
        XCTAssertEqual(model.endCap, "End of history · kept forever")
        XCTAssertFalse(model.privateSession)
        XCTAssertNil(model.readFailure)
        XCTAssertNil(model.notice)
    }

    func testEverySearchChangeAsksTheSessionWithTheNewText() throws {
        let page = try HistoryFixtures.pageReply()
        session.answer = { _ in page }
        let model = pageModel()
        model.refresh()
        model.setSearch("sev")
        model.setSearch("severance")
        model.setSearch("severance")
        XCTAssertEqual(session.queries, [
            .timeline(search: "", utcOffsetSeconds: 7200, limit: 24),
            .timeline(search: "sev", utcOffsetSeconds: 7200, limit: 24),
            .timeline(search: "severance", utcOffsetSeconds: 7200, limit: 24),
        ], "the session filters; an unchanged search is not asked again")
        XCTAssertEqual(model.search, "severance")
    }

    func testNothingRememberedIsEmptyAndNothingFoundIsNoMatch() {
        session.answer = { _ in HistoryFixtures.page() }
        let model = pageModel()
        model.refresh()
        XCTAssertEqual(model.content, .empty)
        model.setSearch("  zebra ")
        XCTAssertEqual(model.content, .noMatch("zebra"))
        model.setSearch("   ")
        XCTAssertEqual(model.content, .empty)
    }

    func testAFailedPageShowsTheErrorAndRetryAsksAgain() throws {
        session.answer = { _ in .rejected(reason: .malformed, message: "unknown field `page`") }
        let model = pageModel()
        model.refresh()
        XCTAssertEqual(model.content, .failed("unknown field `page`"))

        let page = try HistoryFixtures.pageReply()
        session.answer = { _ in page }
        model.retry()
        XCTAssertEqual(session.queries.count, 2)
        XCTAssertEqual(model.content, .sections(try HistoryFixtures.pageSections()))
    }

    func testAnUnreadableHistoryFileIsReportedWithWhereItWasKept() {
        let kept = "/Users/me/Library/Application Support/uk.oklabs.ok-player/history.json.unreadable-1700000000"
        session.answer = { _ in
            .history(result: .page(privateSession: false, readFailed: true, unreadableCopy: kept,
                                   summary: "", endCap: "", sections: []))
        }
        let model = pageModel()
        model.refresh()
        XCTAssertEqual(model.content, .empty)
        let failure = model.readFailure
        XCTAssertTrue(failure?.hasSuffix("The old file was kept as \(kept).") == true, String(describing: failure))
    }

    func testRemoveSendsTheEntrysSourceAndListsTheSessionsAnswer() throws {
        // A session that forgets what it is asked to remove.
        var remembered = try HistoryFixtures.pageSections().flatMap(\.entries)
        session.answer = { _ in
            HistoryFixtures.page(sections: remembered.isEmpty
                                     ? [] : [HistorySection(bucket: .earlier, header: "EARLIER", entries: remembered)])
        }
        session.reply = { action in
            guard case .remove(let source) = action else { return .history(result: .unchanged) }
            remembered.removeAll { $0.source == source }
            return .history(result: .done)
        }
        let model = pageModel()
        model.refresh()
        let entry = try XCTUnwrap(remembered.first)
        model.remove(entry)
        XCTAssertEqual(session.actions, [.remove(source: MediaSource(kind: .url, location: "https://example.com/watch?v=abc123"))])
        XCTAssertEqual(session.queries.count, 2, "the page is asked for again after the removal")
        XCTAssertEqual(model.content, .empty)
        XCTAssertNil(model.notice)
    }

    /// A session that remembers `files` as local entries and finds them all missing.
    private func rememberMissing(_ names: [String]) throws
        -> (HistoryEntry, remembered: () -> [String], add: (String) -> Void) {
        var entry = try HistoryFixtures.localEntry()
        entry.available = false
        var remembered = names.map { "/Users/example/Downloads/\($0)" }
        session.answer = { query in
            switch query {
            case .missing: return .history(result: .missing(count: UInt64(remembered.count)))
            case .libraryMarks(let paths): return Self.marks(paths.filter(remembered.contains))
            case .timeline:
                let rows = remembered.map { path in
                    var row = entry
                    row.source.location = path
                    return row
                }
                return HistoryFixtures.page(sections: rows.isEmpty
                                                ? [] : [HistorySection(bucket: .earlier, header: "EARLIER", entries: rows)])
            default: return nil
            }
        }
        session.reply = { action in
            switch action {
            case .removeMissing(let sources): remembered.removeAll { path in sources.contains { $0.location == path } }
            case .relocate(let source, _): remembered.removeAll { $0 == source.location }
            default: return .history(result: .unchanged)
            }
            return .history(result: .done)
        }
        entry.source.location = remembered[0]
        return (entry, { remembered }, { remembered.append($0) })
    }

    private static func marks(_ paths: [String], isPrivate: Bool = false) -> QueryResult {
        .history(result: .libraryMarks(privateSession: isPrivate, marks: paths.map {
            LibraryMark(path: $0, duration: 60, progress: 0.5, state: .progress, stateLabel: "50%")
        }))
    }

    /// #1674: the reply is «done» as soon as one file went, whatever became of the others.
    func testTheRemovalSaysWhatStayed() throws {
        let files = ["one.mkv", "two.mkv", "three.mkv"].map { "/Users/example/Downloads/\($0)" }
        let asked = files.map { MediaSource(kind: .local, location: $0) }
        let cases: [(reply: HistoryActionResult, stay: [String]?, text: String, kept: String?, gone: [String]?)] = [
            (.done, [], "Missing files removed from history", nil, files),
            // Its drive went away, or it is back.
            (.done, [files[2]], "Removed 2 files from history", "1 file was kept: it may still exist", [files[0], files[1]]),
            (.done, [files[0], files[1]], "Removed 1 file from history", "2 files were kept: they may still exist", [files[2]]),
            (.done, nil, "Files that are gone were removed from history", nil, files),
            (.unchanged, files, "Nothing removed: the files are back", nil, nil),
            // Another window was faster.
            (.unchanged, [], "Nothing to remove: the files are no longer in history", nil, nil),
            (.unchanged, [files[1]], "Nothing removed from history", nil, nil),
            (.unchanged, nil, "Nothing removed from history", nil, nil),
        ]
        for (reply, stay, text, kept, gone) in cases {
            _ = try rememberMissing(["one.mkv", "two.mkv", "three.mkv"])
            let rows = session.answer
            session.answer = { query in
                guard case .libraryMarks(let paths) = query else { return rows(query) }
                XCTAssertEqual(paths, files)
                return Self.marks(stay ?? [], isPrivate: stay == nil)
            }
            session.reply = { action in
                XCTAssertEqual(action, .removeMissing(sources: asked))
                return .history(result: reply)
            }
            let model = pageModel()
            var toasts: [String] = []
            var evicted: [[String]] = []
            model.onToast = { toasts.append($0) }
            model.onPosterEvict = { evicted.append($0) }
            model.showMissing()
            model.requestRemoveMissing()
            XCTAssertEqual(toasts, [text])
            XCTAssertEqual(evicted, gone.map { [$0] } ?? [], text)
            XCTAssertNil(model.notice)
            XCTAssertEqual(model.kept, kept, "on the page, not only for a moment")
            // The next action has its own word.
            session.reply = { _ in .history(result: .done) }
            model.remove(try HistoryFixtures.localEntry())
            XCTAssertNil(model.kept)
        }
    }

    /// Removes two of three files. The third is no longer listed as missing, so the page turns to All by itself.
    private func removeAllButOne(_ model: HistoryPageModel) {
        let files = ["one.mkv", "two.mkv", "three.mkv"].map { "/Users/example/Downloads/\($0)" }
        let rows = session.answer
        var missing = files
        session.answer = { query in
            switch query {
            case .missing: return .history(result: .missing(count: UInt64(missing.count)))
            case .libraryMarks: return Self.marks([files[2]])
            default: return rows(query)
            }
        }
        session.reply = { _ in
            missing = []
            return .history(result: .done)
        }
        model.showMissing()
        model.requestRemoveMissing()
    }

    func testWhatWasKeptStaysUntilTheViewerChoosesAnotherList() throws {
        let choices: [(String, (HistoryPageModel) -> Void)] = [
            ("a category", { $0.setCategory(.movie) }), ("Missing", { $0.showMissing() }),
        ]
        for (name, choose) in choices {
            _ = try rememberMissing(["one.mkv", "two.mkv", "three.mkv"])
            let model = pageModel()
            removeAllButOne(model)
            XCTAssertFalse(model.showsMissing, "an empty filter has given way to All")
            XCTAssertEqual(model.kept, "1 file was kept: it may still exist")
            model.refresh()
            model.refreshMissing()
            XCTAssertNotNil(model.kept, "nobody has chosen anything")
            choose(model)
            XCTAssertNil(model.kept, name)
        }
    }

    func testWhatWasKeptIsNotSaidAgainWhenHistoryIsOpenedAgain() throws {
        _ = try rememberMissing(["one.mkv", "two.mkv", "three.mkv"])
        for elsewhere in [PlayerSection.home, .library] {
            let history = HistoryIntegration(session: session.link, open: { _, _ in }, openFile: {}, reveal: { _ in })
            history.page.confirmRemoveMissing = nil
            history.present(.history)
            removeAllButOne(history.page)
            XCTAssertNotNil(history.page.kept)
            history.present(.history)
            XCTAssertNotNil(history.page.kept, "it was open all the time")
            history.present(elsewhere)
            history.present(.history)
            XCTAssertNil(history.page.kept, "\(elsewhere)")
        }
    }

    func testTheRemovalOfOneFileSpeaksOfOne() {
        typealias Page = HistoryPageModel
        XCTAssertEqual(Page.removalText(of: 1, stayed: 0, changed: true), "Missing file removed from history")
        XCTAssertEqual(Page.removalText(of: 1, stayed: 1, changed: false), "Nothing removed: the file is back")
        XCTAssertEqual(Page.removalText(of: 1, stayed: 0, changed: false), "Nothing to remove: the file is no longer in history")
    }

    /// «é» in one character and in two: two files for the history, one text for Swift.
    func testTheRemovalCountsBothSpellingsOfAPath() throws {
        let names = ["Am\u{e9}lie.mkv", "Ame\u{301}lie.mkv", "three.mkv"]
        let files = names.map { "/Users/example/Downloads/\($0)" }
        XCTAssertEqual(files[0], files[1])
        for stay in [[files[0], files[1]], [files[0]]] {
            _ = try rememberMissing(names)
            let rows = session.answer
            session.answer = { query in
                guard case .libraryMarks = query else { return rows(query) }
                return Self.marks(stay)
            }
            session.reply = { _ in .history(result: .done) }
            let model = pageModel()
            var toasts: [String] = []
            var evicted: [String] = []
            model.onToast = { toasts.append($0) }
            model.onPosterEvict = { evicted = $0 }
            model.showMissing()
            model.requestRemoveMissing()
            XCTAssertEqual(toasts, [stay.count == 2 ? "Removed 1 file from history" : "Removed 2 files from history"])
            XCTAssertEqual(evicted.map { Array($0.utf8) }, files.dropFirst(stay.count).map { Array($0.utf8) })
        }
    }

    private var lastTimelineIsMissing: Bool? {
        for case .timeline(_, _, _, _, _, let missing) in session.queries.reversed() { return missing }
        return nil
    }

    func testTheMissingFilterListsOnlyMissingFilesAndRemovesThemAfterConfirmation() throws {
        let (_, remembered, forgetLater) = try rememberMissing(["one.mkv", "two.mkv"])
        let model = pageModel()
        var toasts: [String] = []
        var confirm: (() -> Void)?
        var counts: [Int] = []
        model.onToast = { toasts.append($0) }
        model.confirmRemoveMissing = { count, confirmed in
            counts.append(count)
            confirm = confirmed
        }
        model.refresh()
        model.refreshMissing()
        XCTAssertEqual(model.missingCount, 2)
        XCTAssertEqual(lastTimelineIsMissing, false)

        model.showMissing()
        XCTAssertTrue(model.showsMissing)
        XCTAssertEqual(lastTimelineIsMissing, true)
        model.setCategory(nil)
        XCTAssertFalse(model.showsMissing, "All leaves the filter although no category was set")
        XCTAssertEqual(lastTimelineIsMissing, false)

        model.showMissing()
        model.requestRemoveMissing()
        XCTAssertEqual(session.actions, [], "nothing is removed before the answer")
        XCTAssertEqual(remembered().count, 2)
        // Another file goes missing while the question is on screen: it was not asked about.
        let asked = remembered().map { MediaSource(kind: .local, location: $0) }
        forgetLater("/Users/example/Downloads/three.mkv")
        try XCTUnwrap(confirm)()
        XCTAssertEqual(session.actions, [.removeMissing(sources: asked)])
        XCTAssertEqual(remembered(), ["/Users/example/Downloads/three.mkv"])
        XCTAssertTrue(model.showsMissing)
        XCTAssertEqual(model.missingCount, 1)
        model.requestRemoveMissing()
        try XCTUnwrap(confirm)()
        XCTAssertEqual(counts, [2, 1])
        XCTAssertFalse(model.showsMissing, "an empty filter gives way to All")
        XCTAssertEqual(lastTimelineIsMissing, false)
        XCTAssertEqual(toasts, ["Missing files removed from history", "Missing file removed from history"])
    }

    func testFindPointsAMissingEntryAtTheChosenFileAndIsNotOfferedForAnOfflineOne() throws {
        let (entry, remembered, _) = try rememberMissing(["one.mkv", "two.mkv"])
        let model = pageModel()
        var asked = 0
        model.chooseFile = { _, chosen in
            asked += 1
            chosen(URL(fileURLWithPath: "/Users/example/Movies/one.mkv"))
        }
        var offline = entry
        offline.offline = true
        XCTAssertFalse(offline.isMissing)
        XCTAssertEqual(offline.unavailableLabel, "Offline")
        model.requestFind(offline)
        XCTAssertEqual(asked, 0)

        XCTAssertEqual(entry.unavailableLabel, "Missing")
        model.requestFind(entry)
        XCTAssertEqual(session.actions, [.relocate(
            source: entry.source, to: MediaSource(kind: .local, location: "/Users/example/Movies/one.mkv"))])
        XCTAssertEqual(remembered(), ["/Users/example/Downloads/two.mkv"])
        XCTAssertEqual(model.missingCount, 1)
        XCTAssertNil(model.notice)

        session.reply = { _ in .history(result: .failed(message: "the history could not be saved")) }
        model.requestFind(entry)
        XCTAssertEqual(model.notice?.contains("the history could not be saved"), true)
    }

    func testARemovalTheSessionCouldNotSaveSaysSoAndKeepsTheRow() throws {
        let page = try HistoryFixtures.pageReply()
        session.answer = { _ in page }
        session.reply = { _ in .history(result: .failed(message: "the history could not be saved: Permission denied")) }
        let model = pageModel()
        model.refresh()
        let entry = try XCTUnwrap(HistoryFixtures.pageSections().first?.entries.first)
        model.remove(entry)
        XCTAssertEqual(model.notice,
                       "“Example talk” was not removed from history: the history could not be saved: Permission denied")
        XCTAssertEqual(model.content, .sections(try HistoryFixtures.pageSections()))
    }

    func testThePrivateSwitchTellsTheSessionAndTheBannerFollowsItsAnswer() {
        // A session that keeps the private flag it is sent.
        var privateSession = false
        session.answer = { _ in HistoryFixtures.page(privateSession: privateSession) }
        session.reply = { action in
            guard case .setPrivate(let enabled) = action else { return .history(result: .done) }
            defer { privateSession = enabled }
            return .history(result: enabled == privateSession ? .unchanged : .done)
        }
        let model = pageModel()
        model.refresh()
        XCTAssertFalse(model.privateSession)

        model.setPrivate(true)
        XCTAssertEqual(session.actions, [.setPrivate(enabled: true)])
        XCTAssertTrue(model.privateSession, "the banner shows")

        model.setPrivate(false)
        XCTAssertEqual(session.actions, [.setPrivate(enabled: true), .setPrivate(enabled: false)])
        XCTAssertFalse(model.privateSession, "the banner goes")
        XCTAssertNil(model.notice)

        session.reply = { _ in .rejected(reason: .invalidArgument, message: "the session is closed") }
        model.setPrivate(true)
        XCTAssertEqual(model.notice, "The private session was not turned on: the session is closed")
        XCTAssertFalse(model.privateSession)
    }

    func testRowsResumePlayFromStartAndRevealOnlyLocalFiles() throws {
        let local = try HistoryFixtures.localEntry()
        let stream = try XCTUnwrap(HistoryFixtures.pageSections().first?.entries.first)
        let model = pageModel()
        model.open(local, .resume)
        model.open(local, .fromStart)
        XCTAssertEqual(opened, [Opened(source: local.source, resumeFrom: nil), Opened(source: local.source, resumeFrom: 0)])

        XCTAssertTrue(model.canReveal(local))
        XCTAssertFalse(model.canReveal(stream), "a stream has no place in Finder")
        model.reveal(stream)
        model.reveal(local)
        XCTAssertEqual(revealed, [URL(fileURLWithPath: "/Users/example/Movies/Severance/Season 02/Severance S02E03.mkv")])
        XCTAssertTrue(session.actions.isEmpty)
    }

    // MARK: Islands

    func testOnlyAnExhaustedSuccessfulEOFClosesForWelcome() {
        var snapshot = SessionSnapshot()
        snapshot.source = MediaSource(kind: .local, location: "/media/movie.mp4")
        snapshot.status = .ended
        snapshot.endReason = .eof
        XCTAssertTrue(HistoryIntegration.shouldCloseAtEOF(snapshot, scanning: false, errorShown: false))
        XCTAssertFalse(HistoryIntegration.shouldCloseAtEOF(snapshot, scanning: true, errorShown: false))
        XCTAssertFalse(HistoryIntegration.shouldCloseAtEOF(snapshot, scanning: false, errorShown: true))

        snapshot.status = .opening
        XCTAssertFalse(HistoryIntegration.shouldCloseAtEOF(snapshot, scanning: false, errorShown: false))
        snapshot.status = .ended
        snapshot.endReason = .error
        XCTAssertFalse(HistoryIntegration.shouldCloseAtEOF(snapshot, scanning: false, errorShown: false))
    }

    func testTheWelcomeViewIsDueOnlyWhileNothingIsLoadedReadOrFailed() {
        let idle = SessionSnapshot()
        var playing = SessionSnapshot()
        playing.status = .playing
        playing.source = MediaSource(kind: .local, location: "/Users/me/Movies/Film.mkv")
        var ended = playing
        ended.status = .ended
        XCTAssertTrue(HistoryIntegration.welcomeDue(idle, scanning: false, errorShown: false))
        XCTAssertFalse(HistoryIntegration.welcomeDue(playing, scanning: false, errorShown: false))
        XCTAssertFalse(HistoryIntegration.welcomeDue(ended, scanning: false, errorShown: false), "the ended source is still loaded")
        XCTAssertFalse(HistoryIntegration.welcomeDue(idle, scanning: true, errorShown: false), "a folder is being read")
        XCTAssertFalse(HistoryIntegration.welcomeDue(idle, scanning: false, errorShown: true), "the error stays up")
    }

    func testHistoryEventsRefreshOnlyWhatIsOnScreen() throws {
        let shelf = try HistoryFixtures.shelfReply()
        let page = try HistoryFixtures.pageReply()
        session.answer = { query in
            switch query {
            case .welcomeShelf, .continueWatching: return shelf
            case .page, .pageWindow, .timeline: return page
            case .libraryMarks: return .history(result: .libraryMarks(privateSession: false, marks: []))
            case .missing: return .history(result: .missing(count: 0))
            case .privacy:
                return .history(result: .privacy(privateSession: false, retention: .forever,
                                                 retentionOptions: HistoryRetention.defaultOptions,
                                                 cleared: false, entryCount: 1))
            }
        }
        let history = HistoryIntegration(session: session.link, open: { _, _ in }, openFile: {}, reveal: { _ in })
        let shelfQueries = { self.session.count { if case .continueWatching = $0 { return true } else { return false } } }
        let pageQueries = { self.session.count { if case .timeline = $0 { return true } else { return false } } }
        let changed = EventBatch(schemaVersion: 1, events: [.history(event: .changed)])
        let unrelated = EventBatch(schemaVersion: 1, events: [.snapshotChanged(changes: [.volume(value: 40)]),
                                                              .history(event: .resumed(position: 3))])

        XCTAssertTrue(history.welcomeView.isHidden)
        history.sessionChanged(changed)
        XCTAssertEqual(session.queries, [], "nothing is on screen")

        history.setWelcomeShown(true)
        XCTAssertFalse(history.welcomeView.isHidden)
        XCTAssertEqual(shelfQueries(), 1, "a shelf that comes into view is read")
        XCTAssertEqual(history.welcome.entries.count, 1)
        history.setWelcomeShown(true)
        history.sessionChanged(unrelated)
        XCTAssertEqual(shelfQueries(), 1)
        history.sessionChanged(changed)
        XCTAssertEqual(shelfQueries(), 2)

        history.setWelcomeShown(false)
        XCTAssertTrue(history.welcomeView.isHidden)
        XCTAssertTrue(history.shelfView.isHidden)
        history.welcomeView.isHidden = false
        history.shelfView.isHidden = false
        history.setWelcomeShown(false)
        XCTAssertTrue(history.welcomeView.isHidden && history.shelfView.isHidden)
        XCTAssertTrue(history.firstRun.isHidden && history.historyPane.isHidden)
        history.sessionChanged(changed)
        XCTAssertEqual(shelfQueries(), 2, "a hidden shelf is not read")

        history.historyShown()
        XCTAssertEqual(pageQueries(), 1)
        history.sessionChanged(EventBatch(schemaVersion: 1, events: [.history(event: .privateSession(enabled: true))]))
        XCTAssertEqual(pageQueries(), 2, "the private switch changes the page's banner")
        XCTAssertEqual(shelfQueries(), 2)
    }

    func testMoveToTrashIsLocalOnlyConfirmedAndPreservesStateOnFailure() throws {
        let local = try HistoryFixtures.localEntry()
        let stream = try XCTUnwrap(HistoryFixtures.pageSections().first?.entries.first)
        var trashed: [URL] = []
        var evicted: [String] = []
        var shouldFailTrash = false
        let model = HistoryPageModel(
            session: session.link,
            open: { _, _ in },
            reveal: { _ in },
            trashItem: { url in
                if shouldFailTrash {
                    throw NSError(domain: NSCocoaErrorDomain, code: NSFileNoSuchFileError,
                                  userInfo: [NSLocalizedDescriptionKey: "No such file"])
                }
                trashed.append(url)
                return URL(fileURLWithPath: "/Users/example/.Trash/\(url.lastPathComponent)")
            })
        model.onPosterEvict = { evicted += $0 }
        session.answer = { _ in HistoryFixtures.page(sections: [HistorySection(bucket: .today, header: "TODAY", entries: [local])]) }

        XCTAssertTrue(model.canMoveToTrash(local))
        XCTAssertFalse(model.canMoveToTrash(stream), "URLs never offer Move to Trash")
        model.requestMoveToTrash(stream)
        XCTAssertTrue(trashed.isEmpty)
        XCTAssertTrue(session.actions.isEmpty)

        // Cancel leaves both file and history untouched.
        var pendingConfirm: (() -> Void)?
        model.confirmTrash = { _, confirm in pendingConfirm = confirm }
        model.requestMoveToTrash(local)
        XCTAssertNotNil(pendingConfirm)
        XCTAssertTrue(trashed.isEmpty)
        XCTAssertTrue(session.actions.isEmpty)

        // Failure on Trash leaves history untouched and sets an inline notice.
        shouldFailTrash = true
        pendingConfirm?()
        XCTAssertTrue(trashed.isEmpty)
        XCTAssertTrue(session.actions.isEmpty, "failed Trash must not commit removal")
        XCTAssertTrue(model.notice?.contains("Could not move") == true)

        // Confirmed success moves to Trash, commits in session and evicts poster.
        shouldFailTrash = false
        model.requestMoveToTrash(local)
        pendingConfirm?()
        XCTAssertEqual(trashed, [URL(fileURLWithPath: local.source.location)])
        XCTAssertEqual(session.actions, [.commitTrashed(source: local.source)])
        XCTAssertEqual(evicted, [local.source.location])
        XCTAssertEqual(model.lastTrashedURL?.lastPathComponent, "Severance S02E03.mkv")
        XCTAssertNil(model.notice)
    }

    func testClearHistoryRequiresConfirmationMarksClearedAndRetainsMedia() {
        var clearedCallbacks = 0
        var clearedInSession = false
        session.answer = { query in
            switch query {
            case .privacy:
                return .history(result: .privacy(privateSession: false, retention: .days30,
                                                 retentionOptions: HistoryRetention.defaultOptions,
                                                 cleared: clearedInSession, entryCount: clearedInSession ? 0 : 2))
            default:
                return HistoryFixtures.page(sections: [])
            }
        }
        session.reply = { action in
            if case .clear = action { clearedInSession = true }
            return .history(result: .done)
        }
        let model = pageModel()
        model.onHistoryCleared = { clearedCallbacks += 1 }
        var pendingClear: (() -> Void)?
        model.confirmClear = { confirm in pendingClear = confirm }

        model.requestClearHistory()
        XCTAssertTrue(session.actions.isEmpty, "cancelling clear changes nothing")
        XCTAssertEqual(clearedCallbacks, 0)

        pendingClear?()
        XCTAssertEqual(session.actions, [.clear])
        XCTAssertTrue(model.cleared)
        XCTAssertEqual(clearedCallbacks, 1)
        XCTAssertNil(model.notice)

        model.setRetention(.days30)
        XCTAssertEqual(session.actions, [.clear, .setRetention(retention: .days30)])
        XCTAssertEqual(model.retention, .days30)
    }

    func testTheHistoryMenuItemIsCommandY() {
        let history = HistoryIntegration(session: session.link, open: { _, _ in }, openFile: {}, reveal: { _ in })
        let item = history.makeMenuItem()
        XCTAssertEqual(item.title, "History…")
        XCTAssertEqual(item.keyEquivalent, "y")
        XCTAssertEqual(item.keyEquivalentModifierMask, .command)
        XCTAssertTrue(item.target === history)
        XCTAssertEqual(item.action, #selector(HistoryIntegration.showHistoryFromMenu(_:)))
    }
}
