import AppKit
import XCTest
@testable import OKPlayerShell

/// The Up Next panel over real AppKit views, in a window that is never shown: what
/// Return, Delete and the row menu ask the session for, where the keys the list
/// does not handle go, and who gets a scroll over the panel.
final class UpNextPanelTests: XCTestCase {
    private var window: NSWindow!
    private var video: UpNextFocusTarget!
    private var panel: UpNextPanel!
    private var dispatched: [Command] = []

    override func setUp() {
        super.setUp()
        _ = NSApplication.shared
        let frame = NSRect(x: 0, y: 0, width: 960, height: 580)
        window = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        let root = NSView(frame: frame)
        window.contentView = root
        video = UpNextFocusTarget(frame: root.bounds)
        root.addSubview(video)
        panel = UpNextPanel()
        panel.frame = NSRect(x: 648, y: 90, width: 300, height: 440)
        root.addSubview(panel)
        panel.focusReturn = video
        dispatched = []
        panel.dispatch = { [unowned self] command in self.dispatched.append(command) }
        panel.show(upNextView(upNextPlaylist(["a.mkv", "b.mkv", "c.mkv"], current: 1), title: "B"))
        panel.select(.upNext)
        window.layoutIfNeeded()
    }

    override func tearDown() {
        window.close()
        super.tearDown()
    }

    private func press(_ keyCode: UInt16, _ characters: String, onRow row: Int) throws {
        panel.tableView.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        let event = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                                                   windowNumber: window.windowNumber, context: nil,
                                                   characters: characters, charactersIgnoringModifiers: characters,
                                                   isARepeat: false, keyCode: keyCode))
        panel.tableView.keyDown(with: event)
    }

    func testReturnPlaysTheSelectedRowAndDeleteRemovesIt() throws {
        XCTAssertEqual(panel.tableView.numberOfRows, 3)
        try press(UpNextKey.returnKeyCode, "\r", onRow: 2)
        try press(UpNextKey.deleteKeyCode, "\u{7f}", onRow: 0)
        XCTAssertEqual(dispatched, [.playlist(action: .jump(index: 2)), .playlist(action: .remove(index: 0))])
    }

    func testTheCurrentRowIsNeitherPlayedAgainNorRemoved() throws {
        try press(UpNextKey.returnKeyCode, "\r", onRow: 1)
        try press(UpNextKey.forwardDeleteKeyCode, "\u{F728}", onRow: 1)
        XCTAssertEqual(dispatched, [])
        let items = panel.menuItems(forRow: 1)
        XCTAssertEqual(items.map(\.title),
                       ["Play", "Play Next", "Move Up", "Move Down", "Remove from Up Next", "Clear Queue"])
        XCTAssertEqual(items.map(\.isEnabled), [false, false, false, false, false, true],
                       "Clear Queue keeps the current item, so the current row offers it too")
    }

    private func unavailableRow(title: String = "Jellyfin item unavailable",
                                reason: String = "Jellyfin item unavailable") throws -> UpNextRow {
        let json = """
        {
          "index": 1, "state": "current", "can_play_next": false,
          "source": {"kind": "url", "location": "okpjellyfin://missing/edition"},
          "title": "\(title)", "unavailable_reason": "\(reason)"
        }
        """
        return try SessionJSON.makeDecoder().decode(UpNextRow.self, from: Data(json.utf8))
    }

    func testUnavailableCurrentRowRetriesItsExactIndexFromButtonMenuAndEnter() throws {
        var queue = panel.list
        queue.rows[1] = try unavailableRow()
        panel.show(queue)
        window.layoutIfNeeded()
        let reason = "Jellyfin item unavailable"
        let cell = try XCTUnwrap(panel.tableView.view(atColumn: 0, row: 1, makeIfNecessary: true) as? UpNextCellView)
        XCTAssertEqual(cell.textField?.stringValue, reason)
        XCTAssertEqual(cell.toolTip, reason)
        XCTAssertNotEqual(panel.nowPlayingState.stringValue, "Now playing")
        try press(UpNextKey.enterKeyCode, "\u{3}", onRow: 1)
        try press(UpNextKey.deleteKeyCode, "\u{7f}", onRow: 1)
        let jump = Command.playlist(action: .jump(index: 1))
        XCTAssertEqual(dispatched, [jump])
        let menu = try XCTUnwrap(panel.makeMenu(forRow: 1).items.first)
        XCTAssertEqual(menu.title, "Retry")
        XCTAssertTrue(menu.isEnabled)
        _ = NSApp.sendAction(try XCTUnwrap(menu.action), to: menu.target, from: menu)
        let retry = try XCTUnwrap(cell.subviews.compactMap { $0 as? NSButton }.first { $0.title == "Retry" })
        cell.layoutSubtreeIfNeeded()
        XCTAssertFalse(retry.isHidden)
        XCTAssertTrue(retry.isEnabled)
        XCTAssertGreaterThan(retry.frame.width, 0)
        XCTAssertLessThanOrEqual(retry.frame.maxX, cell.actions.frame.minX)
        XCTAssertLessThanOrEqual(try XCTUnwrap(cell.textField).frame.maxX, retry.frame.minX)
        let retryAction = try XCTUnwrap(retry.action)
        retry.performClick(nil)
        XCTAssertEqual(dispatched, [jump, jump, jump])

        // The menu and cell can outlive a successful retry at the same index.
        let ready = upNextView(upNextPlaylist(["a.mkv", "replacement.mkv", "c.mkv"], current: 1))
        panel.show(ready)
        window.layoutIfNeeded()
        _ = NSApp.sendAction(try XCTUnwrap(menu.action), to: menu.target, from: menu)
        _ = NSApp.sendAction(retryAction, to: cell, from: retry)
        try press(UpNextKey.returnKeyCode, "\r", onRow: 1)
        XCTAssertEqual(dispatched, [jump, jump, jump])
        XCTAssertEqual(panel.nowPlayingState.stringValue, "Now playing")
        XCTAssertEqual(panel.menuItems(forRow: 1).first?.title, "Play")
        cell.show(ready.rows[1])
        XCTAssertEqual(cell.textField?.stringValue, "replacement.mkv")
        XCTAssertFalse(cell.subviews.compactMap { $0 as? NSButton }.contains { $0.title == "Retry" && !$0.isHidden })
    }

    func testARowThatFailedToOpenKeepsItsTitleAndSaysWhyUnderIt() throws {
        var queue = panel.list
        queue.rows[1] = try unavailableRow(title: "A Night at Sea")
        queue.rows[2] = try unavailableRow()
        queue.rows[2].index = 2
        panel.show(queue)
        window.layoutIfNeeded()
        func cell(_ row: Int) throws -> UpNextCellView {
            let cell = try XCTUnwrap(panel.tableView.view(atColumn: 0, row: row, makeIfNecessary: true) as? UpNextCellView)
            cell.layoutSubtreeIfNeeded()
            return cell
        }
        let named = try cell(1), title = try XCTUnwrap(named.textField)
        XCTAssertEqual(title.stringValue, "A Night at Sea")
        XCTAssertEqual(named.reason.stringValue, "Jellyfin item unavailable")
        XCTAssertFalse(named.reason.isHidden)
        XCTAssertFalse(named.reason.frame.intersects(title.frame))
        XCTAssertTrue(named.bounds.contains(named.reason.frame), "\(named.reason.frame) in \(named.bounds)")
        XCTAssertEqual(named.accessibilityLabel(), "2, A Night at Sea, Jellyfin item unavailable")
        XCTAssertNotNil(named.subviews.compactMap { $0 as? NSButton }.first { $0.title == "Retry" })
        // One whose title is hidden says only why.
        let hidden = try cell(2)
        XCTAssertEqual(hidden.textField?.stringValue, "Jellyfin item unavailable")
        XCTAssertTrue(hidden.reason.isHidden)
        for cell in [named, hidden] {
            let retry = try XCTUnwrap(cell.subviews.compactMap { $0 as? NSButton }.first { $0.title == "Retry" })
            XCTAssertEqual(retry.alignmentRect(forFrame: retry.frame).width, retry.intrinsicContentSize.width, accuracy: 1)
            XCTAssertGreaterThan(try XCTUnwrap(cell.textField).frame.width, 100)
        }
        // The cell is used again for another row.
        named.show(upNextView(upNextPlaylist(["a.mkv", "b.mkv"], current: 0)).rows[1])
        XCTAssertTrue(named.reason.isHidden)
    }

    func testALongTitleLeavesRoomForTheReasonInACompactRow() throws {
        let row = try unavailableRow(title: "A Night at Sea and the Long Way Home Through the Harbour of the Northern Islands",
                                     reason: "Jellyfin server unavailable")
        for height in [40.0, 48.0] {
            let cell = UpNextCellView()
            cell.frame = NSRect(x: 0, y: 0, width: 300, height: height)
            cell.show(row)
            cell.layoutSubtreeIfNeeded()
            XCTAssertFalse(cell.reason.isHidden)
            XCTAssertTrue(cell.bounds.contains(cell.reason.frame), "\(cell.reason.frame) in \(height)")
            XCTAssertEqual(cell.reason.stringValue, "Jellyfin server unavailable")
            XCTAssertGreaterThanOrEqual(cell.reason.frame.width, cell.reason.intrinsicContentSize.width.rounded(.down),
                                        "the reason is cut short")
            XCTAssertTrue(cell.bounds.contains(try XCTUnwrap(cell.textField).frame))
        }
    }

    func testRetrySurvivesCompactLayoutAndRejectsCommandsFromAnEarlierQueue() throws {
        var queue = UpNextList()
        var item = try unavailableRow()
        item.index = 0
        queue.currentIndex = 0
        queue.rows = [item]
        queue.heading = "QUEUE · 1"
        panel.setFrameSize(NSSize(width: 299, height: 148))
        panel.show(queue)
        window.layoutIfNeeded()
        XCTAssertEqual(panel.tableView.numberOfRows, 1)
        let cell = try XCTUnwrap(panel.tableView.view(atColumn: 0, row: 0, makeIfNecessary: true) as? UpNextCellView)
        let retry = try XCTUnwrap(cell.subviews.compactMap { $0 as? NSButton }.first { $0.title == "Retry" })
        let oldMenu = try XCTUnwrap(panel.menuItems(forRow: 0).first)
        let oldAction = try XCTUnwrap(retry.action)
        retry.performClick(nil)
        XCTAssertEqual(dispatched, [.playlist(action: .jump(index: 0))])

        panel.show(UpNextList())
        panel.show(queue)
        window.layoutIfNeeded()
        _ = NSApp.sendAction(try XCTUnwrap(oldMenu.action), to: oldMenu.target, from: oldMenu)
        _ = NSApp.sendAction(oldAction, to: cell, from: retry)
        XCTAssertEqual(dispatched, [.playlist(action: .jump(index: 0))])
    }

    func testSkippedJellyfinRowCanRetryWithoutReplacingThePlayingLocalTitle() throws {
        var queue = upNextView(upNextPlaylist(["a.mkv", "missing", "c.mkv"], current: 2))
        queue.rows[1] = try unavailableRow()
        queue.rows[1].state = .behind
        panel.show(queue)
        window.layoutIfNeeded()
        XCTAssertEqual(panel.nowPlayingTitle.stringValue, "c.mkv")
        XCTAssertEqual(panel.nowPlayingState.stringValue, "Now playing")
        let cell = try XCTUnwrap(panel.tableView.view(atColumn: 0, row: 1, makeIfNecessary: true) as? UpNextCellView)
        cell.actions.performClick(nil)
        let menu = try XCTUnwrap(panel.rowMenu)
        let retry = try XCTUnwrap(menu.subviews.compactMap { $0 as? NSButton }.first { $0.title == "Retry" })
        retry.performClick(nil)
        XCTAssertNil(panel.rowMenu)
        XCTAssertEqual(dispatched, [.playlist(action: .jump(index: 1))])
    }

    func testTheRowMenuPlaysAndRemovesItsRow() {
        let items = panel.menuItems(forRow: 2)
        XCTAssertEqual(items.map(\.isEnabled), [true, false, true, false, true, true])
        for item in [items[0], items[4]] { _ = NSApp.sendAction(item.action!, to: item.target, from: item) }
        XCTAssertEqual(dispatched, [.playlist(action: .jump(index: 2)), .playlist(action: .remove(index: 2))])
        XCTAssertEqual(panel.menuItems(forRow: 3), [], "no menu below the last row")
    }

    func testSaveToLibrarySharesTheHeaderAndCannotRunInPrivateOrChapters() throws {
        var saves = 0
        panel.onSaveToLibrary = { saves += 1 }
        let button = panel.saveToLibraryButton
        XCTAssertTrue(button.isHidden)
        panel.librarySavingAllowed = true
        window.layoutIfNeeded()
        XCTAssertFalse(button.isHidden)
        XCTAssertTrue(button.isEnabled)
        let tabsEnd = panel.upNextButton.convert(panel.upNextButton.bounds, to: panel).maxX
        XCTAssertGreaterThanOrEqual(button.frame.minX, tabsEnd)
        XCTAssertLessThanOrEqual(button.frame.maxX, panel.closeButton.frame.minX)
        let save = try XCTUnwrap(button.action)
        XCTAssertTrue(NSApp.sendAction(save, to: button.target, from: button))
        XCTAssertEqual(saves, 1)
        panel.select(.chapters)
        XCTAssertTrue(button.isHidden)
        _ = NSApp.sendAction(save, to: button.target, from: button)
        panel.select(.upNext)
        panel.librarySavingAllowed = false
        _ = NSApp.sendAction(save, to: button.target, from: button)
        XCTAssertEqual(saves, 1)
        XCTAssertTrue(dispatched.isEmpty)
    }

    func testPanelFollowsAppearanceAndKeepsTheTabAndRowActionsReachable() throws {
        func titleBrightness(in appearance: NSAppearance.Name) throws -> CGFloat {
            window.appearance = try XCTUnwrap(NSAppearance(named: appearance))
            window.layoutIfNeeded()
            let title = panel.nowPlayingTitle
            let foreground = try XCTUnwrap(title.textColor)
            var rgb: NSColor?
            title.effectiveAppearance.performAsCurrentDrawingAppearance {
                rgb = foreground.usingColorSpace(.sRGB)
            }
            return try XCTUnwrap(rgb).brightnessComponent
        }

        let light = try titleBrightness(in: .aqua)
        let dark = try titleBrightness(in: .darkAqua)
        XCTAssertGreaterThan(dark, light + 0.3)
        let tabsEnd = panel.upNextButton.convert(panel.upNextButton.bounds, to: panel).maxX
        let closeStart = panel.closeButton.convert(panel.closeButton.bounds, to: panel).minX
        XCTAssertLessThanOrEqual(closeStart - tabsEnd, 16, "Segments share available width with the close button")
        panel.chaptersButton.performClick(nil)
        XCTAssertEqual(panel.selectedTab, .chapters)
        panel.upNextButton.performClick(nil)
        XCTAssertEqual(panel.selectedTab, .upNext)
        window.layoutIfNeeded()
        let cell = try XCTUnwrap(panel.tableView.view(atColumn: 0, row: 0, makeIfNecessary: true) as? UpNextCellView)
        cell.actions.performClick(nil)
        let menu = try XCTUnwrap(panel.rowMenu)
        XCTAssertTrue(panel.bounds.contains(menu.frame))
        let play = try XCTUnwrap(menu.subviews.compactMap { $0 as? NSButton }.first { $0.title == "Play" })
        play.performClick(nil)
        XCTAssertNil(panel.rowMenu)
        XCTAssertEqual(dispatched, [.playlist(action: .jump(index: 0))])
    }

    func testQueueDiscardsArtworkWhenTheCurrentItemChanges() throws {
        let context = try XCTUnwrap(CGContext(data: nil, width: 160, height: 90, bitsPerComponent: 8,
                                               bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                                               bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
        let image = try XCTUnwrap(context.makeImage())
        let current = try XCTUnwrap(panel.list.nowPlaying?.source)
        panel.showArtwork(image, for: current)
        window.layoutIfNeeded()
        XCTAssertEqual(panel.nowPlayingIcon.frame.width, 80)
        XCTAssertLessThan(panel.nowPlayingIcon.frame.maxX, panel.nowPlayingTitle.frame.minX)
        panel.show(upNextView(upNextPlaylist(["a.mkv", "b.mkv", "c.mkv"], current: 2)))
        panel.showArtwork(image, for: current)
        window.layoutIfNeeded()
        XCTAssertLessThan(panel.nowPlayingIcon.frame.width, 46)
        XCTAssertNotNil(panel.nowPlayingIcon.image)
    }

    func testShortPanelKeepsTheQueueAndAddFilesAboveTheFooter() throws {
        panel.setFrameSize(NSSize(width: 299, height: 148))
        window.layoutIfNeeded()
        let clip = try XCTUnwrap(panel.tableView.enclosingScrollView)
        XCTAssertGreaterThanOrEqual(clip.contentSize.height, panel.tableView.rowHeight)
        XCTAssertTrue(panel.nowPlayingCard.isHidden)
        panel.show(upNextView(upNextPlaylist(["only.mkv"], current: 0)))
        window.layoutIfNeeded()
        let add = panel.addFilesButton.convert(panel.addFilesButton.bounds, to: panel)
        let footerControl = panel.saveM3uButton.convert(panel.saveM3uButton.bounds, to: panel)
        XCTAssertTrue(panel.bounds.contains(add))
        XCTAssertGreaterThan(add.minY, footerControl.maxY)
        var added = false
        panel.onAddFiles = { added = true }
        panel.addFilesButton.performClick(nil)
        XCTAssertTrue(added)
        panel.setFrameSize(NSSize(width: 316, height: 460))
        window.layoutIfNeeded()
        XCTAssertFalse(panel.nowPlayingCard.isHidden)
    }

    /// A list names the playing item by its own row; the card is for a file without a list.
    func testThePlayingItemIsNamedOnce() throws {
        XCTAssertTrue(panel.nowPlayingCard.isHidden)
        let cell = try XCTUnwrap(panel.tableView.view(atColumn: 0, row: 1, makeIfNecessary: true) as? UpNextCellView)
        XCTAssertEqual(cell.accessibilityLabel(), "Now playing, B")
        let tabs = panel.upNextButton.convert(panel.upNextButton.bounds, to: panel)
        let heading = panel.headingLabel.convert(panel.headingLabel.bounds, to: panel)
        XCTAssertFalse(panel.headingLabel.isHidden)
        XCTAssertLessThan(heading.maxY, tabs.minY)
        XCTAssertLessThan(tabs.minY - heading.maxY, 20, "the hidden card leaves no gap")

        panel.show(upNextView(upNextPlaylist(["only.mkv"], current: 0), title: "Only"))
        window.layoutIfNeeded()
        XCTAssertFalse(panel.nowPlayingCard.isHidden)
        XCTAssertEqual(panel.nowPlayingTitle.stringValue, "Only")
        XCTAssertEqual(panel.tableView.numberOfRows, 0)
        XCTAssertTrue(panel.headingLabel.isHidden)
        XCTAssertFalse(panel.addFilesButton.isHidden)
    }

    /// Whether the list shows the whole row.
    private func listShows(_ row: Int) throws -> Bool {
        let seen = try XCTUnwrap(panel.tableView.enclosingScrollView).documentVisibleRect
        let rect = panel.tableView.rect(ofRow: row)
        return rect.minY >= seen.minY - 1 && rect.maxY <= seen.maxY + 1
    }

    func testTheListOpensAtThePlayingItemAndFollowsIt() throws {
        let names = (0..<60).map { "\($0).mkv" }
        panel.select(.chapters)
        panel.show(upNextView(upNextPlaylist(names, current: 40)))
        panel.select(.upNext)
        XCTAssertTrue(try listShows(40))
        panel.show(upNextView(upNextPlaylist(names, current: 5)))
        XCTAssertTrue(try listShows(5), "the next item started")

        // Another change leaves the list where the viewer scrolled it.
        panel.tableView.scrollRowToVisible(59)
        XCTAssertFalse(try listShows(5))
        var changed = panel.list
        changed.repeat = .all
        panel.show(changed)
        XCTAssertTrue(try listShows(59))
    }

    /// The viewer edits the queue far from the playing item: every edit leaves the
    /// rows they work on in sight.
    func testRemovingRowsLeavesTheListWhereTheViewerIs() throws {
        var names = (0..<60).map { "\($0).mkv" }
        panel.show(upNextView(upNextPlaylist(names, current: 40)))
        XCTAssertTrue(try listShows(40))
        panel.tableView.scrollRowToVisible(0)
        for current in [39, 38] {
            names.remove(at: 2)
            panel.show(upNextView(upNextPlaylist(names, current: current)))
            XCTAssertTrue(try listShows(0))
            XCTAssertFalse(try listShows(current))
        }

        // The playing row stays in sight for a viewer who has not scrolled away.
        panel.tableView.scrollRowToVisible(38)
        panel.show(upNextView(upNextPlaylist((100..<120).map { "\($0).mkv" } + names, current: 58)))
        XCTAssertTrue(try listShows(58))
    }

    /// The same file twice: the second copy is another item although its source is not.
    func testTheListFollowsAFileThatIsQueuedAgain() throws {
        let names = Array(repeating: "same.mkv", count: 60)
        panel.show(upNextView(upNextPlaylist(names, current: 0)))
        XCTAssertTrue(try listShows(0))
        panel.tableView.scrollRowToVisible(20)
        XCTAssertFalse(try listShows(0))
        panel.show(upNextView(upNextPlaylist(names, current: 50)))
        XCTAssertTrue(try listShows(50))
    }

    func testAQueueChangeCancelsTheDragAndClearsItsInsertionLine() {
        var invalidations = 0
        panel.onDragInvalidated = { invalidations += 1 }
        panel.drag = (2, panel.list)
        XCTAssertTrue(panel.previewReorder(before: 0))
        XCTAssertFalse(panel.insertionLine.isHidden)

        panel.show(upNextView(upNextPlaylist(["a.mkv", "b.mkv", "d.mkv"], current: 1)))

        XCTAssertEqual(invalidations, 1)
        XCTAssertTrue(panel.insertionLine.isHidden)
        XCTAssertFalse(panel.completeReorder(before: 0))
        XCTAssertEqual(dispatched, [])
    }

    func testKeysTheListDoesNotHandleGoToTheVideo() throws {
        try press(49, " ", onRow: 0)
        try press(3, "f", onRow: 0)
        XCTAssertEqual(video.keys, [49, 3], "Space and F reach the video while the list has focus")
        XCTAssertEqual(dispatched, [])
    }

    func testAScrollOverThePanelIsLeftToTheList() throws {
        let decoded = try GoldenFixtures.decode(QueryReply.self, "transport/query-reply-transport.json")
        guard case .transport(let transport) = decoded.result else { return XCTFail("not a transport reply") }
        let controls = TransportOverlay(hideTimer: ManualHideTimer())
        controls.frame = video.frame
        window.contentView?.addSubview(controls, positioned: .below, relativeTo: panel)
        defer { controls.removeFromSuperview() }
        controls.focusReturn = video
        controls.query = { _ in transport }
        controls.dispatch = { [unowned self] command in self.dispatched.append(command) }
        controls.sessionChanged(SessionSnapshot(status: .playing))
        window.layoutIfNeeded()

        let primaryScreen = try XCTUnwrap(NSScreen.screens.first)
        func scroll(at point: NSPoint) throws -> Bool {
            let screenPoint = window.convertPoint(toScreen: point)
            let wheel = try XCTUnwrap(CGEvent(scrollWheelEvent2Source: nil, units: .line,
                                               wheelCount: 1, wheel1: 1, wheel2: 0, wheel3: 0))
            wheel.location = CGPoint(x: screenPoint.x, y: primaryScreen.frame.maxY - screenPoint.y)
            return controls.handleWindowInput(try XCTUnwrap(NSEvent(cgEvent: wheel)))
        }

        let panelPoint = panel.convert(NSPoint(x: panel.bounds.midX, y: panel.bounds.midY), to: nil)
        XCTAssertFalse(try scroll(at: panelPoint))
        XCTAssertEqual(dispatched, [])
        XCTAssertTrue(try scroll(at: NSPoint(x: 200, y: 300)), "over the video it changes the volume")
        XCTAssertEqual(dispatched, [.nudgeVolume(delta: 1)])
        panel.isHidden = true
        XCTAssertTrue(try scroll(at: panelPoint),
                      "a hidden panel leaves the scroll to the volume")
        XCTAssertEqual(dispatched, [.nudgeVolume(delta: 1), .nudgeVolume(delta: 1)])
    }

    func testFooterModeButtonsAndSaveM3uDispatchExpectedPlaylistActions() {
        var saveRequests = 0
        panel.onSavePlaylist = { saveRequests += 1 }
        XCTAssertTrue(panel.saveM3uButton.isEnabled)
        XCTAssertEqual(panel.repeatButton.accessibilityLabel(), "Repeat: Off")
        XCTAssertEqual(panel.shuffleButton.accessibilityLabel(), "Shuffle: Off")
        XCTAssertEqual(panel.autoAdvanceButton.accessibilityLabel(), "Auto-advance: On")

        panel.repeatButton.performClick(nil)
        panel.shuffleButton.performClick(nil)
        panel.autoAdvanceButton.performClick(nil)
        panel.saveM3uButton.performClick(nil)

        XCTAssertEqual(dispatched, [
            .playlist(action: .setRepeat(mode: .one)),
            .playlist(action: .setShuffle(enabled: true, seed: nil)),
            .playlist(action: .setAutoAdvance(enabled: false)),
        ])
        XCTAssertEqual(saveRequests, 1)

        var updated = panel.list
        updated.repeat = .one
        updated.shuffle = true
        updated.autoAdvance = false
        panel.show(updated)
        XCTAssertEqual(panel.repeatButton.accessibilityLabel(), "Repeat: One")
        XCTAssertEqual(panel.shuffleButton.accessibilityLabel(), "Shuffle: On")
        XCTAssertEqual(panel.autoAdvanceButton.accessibilityLabel(), "Auto-advance: Off")

        dispatched.removeAll()
        panel.repeatButton.performClick(nil)
        XCTAssertEqual(dispatched, [.playlist(action: .setRepeat(mode: .all))])

        panel.show(UpNextList())
        XCTAssertFalse(panel.saveM3uButton.isEnabled)
    }

    func testInstalledPanelWithFooterDoesNotRaiseWindowFloorAbove280Points() {
        let floorWindow = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 705, height: 397),
            styleMask: [.titled, .resizable, .fullSizeContentView],
            backing: .buffered, defer: true
        )
        floorWindow.isReleasedWhenClosed = false
        floorWindow.minSize = NSSize(width: 440, height: 280)
        let root = NSView(frame: NSRect(x: 0, y: 0, width: 705, height: 397))
        floorWindow.contentView = root
        let osc = TransportOverlay(hideTimer: ManualHideTimer())
        osc.translatesAutoresizingMaskIntoConstraints = false
        let strip = NSView()
        strip.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(osc)
        root.addSubview(strip)
        NSLayoutConstraint.activate([
            osc.topAnchor.constraint(equalTo: root.topAnchor),
            osc.bottomAnchor.constraint(equalTo: root.bottomAnchor),
            osc.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            osc.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            strip.topAnchor.constraint(equalTo: root.topAnchor),
            strip.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            strip.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            strip.heightAnchor.constraint(equalToConstant: 32),
        ])
        let controller = UpNextController()
        controller.install(in: root, below: strip, above: osc.panel)
        controller.panel.show(upNextView(upNextPlaylist(["a.mkv", "b.mkv"], current: 0), title: "A"))
        controller.panel.select(.upNext)
        floorWindow.alphaValue = 0
        floorWindow.orderFront(nil)

        for target in [NSSize(width: 546, height: 307), NSSize(width: 440, height: 280)] {
            floorWindow.setFrame(NSRect(origin: .zero, size: target), display: true)
            root.layoutSubtreeIfNeeded()
            RunLoop.main.run(until: Date().addingTimeInterval(0.02))
            XCTAssertEqual(floorWindow.frame.size.width, target.width, accuracy: 1)
            XCTAssertEqual(floorWindow.frame.size.height, target.height, accuracy: 1)
            XCTAssertEqual(controller.panel.frame.width, min(352, target.width * 0.68), accuracy: 1)
        }
        floorWindow.setFrame(NSRect(origin: .zero, size: NSSize(width: 960, height: 580)), display: true)
        root.layoutSubtreeIfNeeded()
        XCTAssertEqual(controller.panel.nowPlayingCard.frame.height, 66, accuracy: 1)
        floorWindow.close()
    }

    func testClearQueueAsksTheSessionToKeepOnlyTheCurrentItem() throws {
        let clear = try XCTUnwrap(panel.menuItems(forRow: 0).first { $0.title == "Clear Queue" })
        XCTAssertTrue(clear.isEnabled)
        _ = NSApp.sendAction(clear.action!, to: clear.target, from: clear)
        XCTAssertEqual(dispatched, [.playlist(action: .clearQueue)])
    }

    /// Negative control: with one item there is nothing to clear.
    func testClearQueueIsOfferedButDisabledForASingleItem() throws {
        panel.show(upNextView(upNextPlaylist(["a.mkv"], current: 0), title: "A"))
        let clear = try XCTUnwrap(panel.menuItems(forRow: 0).first { $0.title == "Clear Queue" })
        XCTAssertFalse(clear.isEnabled)
        XCTAssertNil(clear.representedObject)
        _ = NSApp.sendAction(clear.action!, to: clear.target, from: clear)
        XCTAssertEqual(dispatched, [])
    }
}
