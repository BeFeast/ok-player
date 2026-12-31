import AppKit
import XCTest
@testable import OKPlayerShell

/// The track surfaces over real AppKit objects in a window that is never shown,
/// with the session stood in by closures and the keys and menu bar going through
/// `PlayerCommands`, wired as the app wires them: what a key press, a menu item
/// and the session's answers make them send and show.
final class TrackControlsTests: XCTestCase {
    private var controls: TrackControls!
    private var commands: PlayerCommands!
    private var dispatched: [Command] = []
    private var answer: DispatchResult = .accepted(requestId: 1)
    private var view: TracksView!

    override func setUpWithError() throws {
        try super.setUpWithError()
        _ = NSApplication.shared
        view = try TrackProtocolTests.fixtureView()
        controls = TrackControls()
        dispatched = []
        answer = .accepted(requestId: 1)
        controls.dispatch = { [unowned self] command in self.session(command) }
        controls.query = { [unowned self] in self.view }
        commands = PlayerCommands()
        controls.register(with: commands)
        // The fixture registry is resolved for a shell without the file panel.
        let rows = MenuFixtures.changing(try MenuFixtures.registry(), [TrackMenus.addSubtitle]) { $0.available = true }
        commands.connect(session: { [unowned self] command in self.session(command) }, registry: { _ in rows },
                         keys: try MenuFixtures.keys())
        commands.onRun = { [unowned self] invocation in self.controls.commandRan(invocation) }
    }

    /// The session: it hands the shell's `add-subtitle` back and answers the rest with `answer`.
    private func session(_ command: Command) -> DispatchResult {
        dispatched.append(command)
        if command == .invokeCommand(id: TrackMenus.addSubtitle) { return .perform }
        return answer
    }

    private var invoked: [String] {
        dispatched.compactMap { command -> String? in
            if case .invokeCommand(let id) = command { return id }
            return nil
        }
    }

    private func key(_ characters: String, keyCode: UInt16, _ modifiers: NSEvent.ModifierFlags = [],
                     repeating: Bool = false) -> NSEvent {
        NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers, timestamp: 0, windowNumber: 0,
                         context: nil, characters: characters, charactersIgnoringModifiers: characters,
                         isARepeat: repeating, keyCode: keyCode)!
    }

    func testTheSizeKeyRunsTheRegistryCommandAndShowsTheSessionsReadout() {
        XCTAssertTrue(commands.handle(key("]", keyCode: 30)))
        XCTAssertEqual(dispatched, [.invokeCommand(id: "subtitle-size-up")])
        XCTAssertEqual(controls.readout.text, "Subtitle size: 110%")
    }

    func testWithAToastTheReadoutsAreToasts() {
        var toasts: [String] = []
        controls.toast = { toasts.append($0) }
        XCTAssertTrue(commands.handle(key("]", keyCode: 30)))
        answer = .accepted(requestId: 7)
        controls.addSubtitle(URL(fileURLWithPath: "/Users/example/Movies/broken.srt"))
        XCTAssertTrue(controls.claimError(requestId: 7))
        XCTAssertEqual(toasts, ["Subtitle size: 110%", TrackControls.addFailed])
        XCTAssertEqual(controls.readout.text, "", "nothing shows in the track readout itself")
        XCTAssertEqual(controls.lastShown, TrackControls.addFailed)
    }

    func testShiftZStepsTheDelayBackAndReadsTheDelay() {
        XCTAssertTrue(commands.handle(key("Z", keyCode: 6, .shift)))
        XCTAssertEqual(dispatched, [.invokeCommand(id: "subtitle-delay-back")])
        XCTAssertEqual(controls.readout.text, "Subtitle delay: +250 ms")
    }

    func testAnotherCommandIsNotATrackRequest() {
        answer = .accepted(requestId: 5)
        XCTAssertTrue(commands.handle(key("x", keyCode: 7)), "X closes the media")
        XCTAssertEqual(invoked, ["close-media"])
        XCTAssertEqual(controls.readout.text, "")
        XCTAssertFalse(controls.claimError(requestId: 5), "its error stays the app's")
    }

    func testARefusedStepShowsNoReadout() {
        answer = .rejected(reason: .noActiveMedia, message: "the command needs loaded media")
        XCTAssertTrue(commands.handle(key("[", keyCode: 33)), "the key is still the size key")
        XCTAssertEqual(dispatched, [.invokeCommand(id: "subtitle-size-down")])
        XCTAssertEqual(controls.readout.text, "", "nothing changed, so nothing is announced")
    }

    func testAHeldSAsksForTheFilePanelOnceAndTheSessionDecidesWhetherItOpens() {
        XCTAssertTrue(commands.handle(key("s", keyCode: 1)))
        XCTAssertTrue(commands.handle(key("s", keyCode: 1, repeating: true)), "a repeat is swallowed")
        XCTAssertEqual(dispatched, [.invokeCommand(id: "add-subtitle")])
        XCTAssertEqual(commands.performedCounts, ["add-subtitle": 1], "the shell carries out the file panel")
        XCTAssertFalse(controls.carryOut("open-file"), "not a track surface's command")
    }

    func testAnAddedFileGoesToTheSessionAsItsPath() {
        controls.addSubtitle(URL(fileURLWithPath: "/Users/example/Movies/film.en.srt"))
        XCTAssertEqual(dispatched, [.addSubtitle(path: "/Users/example/Movies/film.en.srt")])
    }

    func testTheMenuBarHostsTheTrackSubmenusAndTheySwitchTracks() throws {
        XCTAssertEqual(commands.submenuCommands, ["audio-track", "subtitles"])
        XCTAssertTrue(commands.shellCommands.contains("add-subtitle"))
        let bar = MenuBar(commands: commands, openRecent: nil)
        bar.rebuild()
        let subtitles = try submenu(of: .subtitles, in: bar)
        XCTAssertEqual(subtitles.items.map(\.title), ["Off", "English SDH · PGS · Image · Default", "en · SRT · External", "",
                                                      "Add Subtitle File…"])
        XCTAssertEqual(subtitles.items.map(\.state), [.off, .off, .on, .off, .off])
        XCTAssertTrue(subtitles.items[3].isSeparatorItem)
        subtitles.performActionForItem(at: 0)
        subtitles.performActionForItem(at: 1)
        XCTAssertEqual(dispatched, [.selectTrack(kind: .subtitle, id: nil), .selectTrack(kind: .subtitle, id: 1)])
        XCTAssertTrue(bar.menus[.subtitles]?.items.contains(where: { $0.playerCommandID == "add-subtitle" }) ?? false,
                      "S has its registry item in the Subtitles menu")

        let audio = try submenu(of: .audio, in: bar)
        XCTAssertEqual(audio.items.map(\.title), ["English · 5.1 · EAC3", "Director's Commentary · ENG · 2.0 · AC3"])
        audio.performActionForItem(at: 1)
        XCTAssertEqual(dispatched.last, .selectTrack(kind: .audio, id: 2))

        view.adjustable = false
        bar.menuNeedsUpdate(subtitles)
        XCTAssertFalse(subtitles.items.filter { !$0.isSeparatorItem }.contains(where: \.isEnabled),
                       "nothing to choose without loaded media")
    }

    func testPrimaryTracksAppearDirectlyAtTheTopOfSubtitlesWithoutDuplicates() throws {
        let bar = MenuBar(commands: commands, openRecent: nil)
        bar.rebuild()
        let root = try XCTUnwrap(bar.menus[.subtitles])
        bar.menuNeedsUpdate(root)
        bar.menuNeedsUpdate(root)
        XCTAssertEqual(root.items.prefix(3).map(\.title), ["Off", "English SDH · PGS · Image · Default", "en · SRT · External"])
        XCTAssertEqual(root.items.filter { $0.title == "Off" }.count, 1)
        XCTAssertEqual(root.items[2].state, .on)
        root.performActionForItem(at: 1)
        XCTAssertEqual(dispatched.last, .selectTrack(kind: .subtitle, id: 1))
        let more = try submenu(of: .subtitles, in: bar)
        XCTAssertFalse(more.items.contains(where: { $0.title == "Off" }))
    }

    func testAMenuItemsStepShowsItsReadout() throws {
        let bar = MenuBar(commands: commands, openRecent: nil)
        bar.rebuild()
        let menu = try XCTUnwrap(bar.menus[.subtitles])
        let index = try XCTUnwrap(menu.items.firstIndex { $0.playerCommandID == "subtitle-size-up" })
        commands.perform(menu.items[index])
        XCTAssertEqual(invoked, ["subtitle-size-up"])
        XCTAssertEqual(controls.readout.text, "Subtitle size: 110%")
    }

    /// The submenu a provider fills in `menu`, filled as when it opens.
    private func submenu(of menu: MenuBarMenu, in bar: MenuBar) throws -> NSMenu {
        let item = try XCTUnwrap(bar.menus[menu]?.items.first { $0.submenu != nil }, "\(menu) has no track submenu")
        let submenu = try XCTUnwrap(item.submenu)
        bar.menuNeedsUpdate(submenu)
        return submenu
    }

    func testTheButtonsWorkOnlyWhileMediaIsLoaded() {
        controls.sessionChanged(SessionSnapshot(status: .playing))
        XCTAssertTrue(controls.audioButton.isEnabled && controls.subtitleButton.isEnabled)
        controls.sessionChanged(SessionSnapshot(status: .ended))
        XCTAssertFalse(controls.audioButton.isEnabled || controls.subtitleButton.isEnabled)
    }

    func testTheTrackButtonsSitBetweenSpeedAndFullscreen() {
        let osc = TransportOverlay(hideTimer: ManualHideTimer())
        let root = NSView()
        root.addSubview(osc)
        controls.install(in: osc, over: root)
        let trailing = osc.slots.suffix(5).map(\.view)
        let expected: [NSView] = [osc.speedButton, controls.subtitleButton, controls.audioButton,
                                  osc.fullscreenButton, osc.moreButton]
        XCTAssertEqual(trailing.map(ObjectIdentifier.init), expected.map(ObjectIdentifier.init))
        XCTAssertTrue(controls.readout.superview === root)
        XCTAssertNil(controls.readout.hitTest(NSPoint(x: 1, y: 1)), "the readout takes no clicks")
    }

    func testThePlayerWindowRunsEachTrackKeyOnceThroughTheShortcutTable() {
        let window = PlayerWindow(contentRect: NSRect(x: 0, y: 0, width: 200, height: 100),
                                  styleMask: PlayerWindow.style, backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        var windowCommands: [WindowCommand] = []
        window.onCommand = { command in windowCommands.append(command); return true }
        window.shortcutKeys = { [unowned self] event in self.commands.handle(event) }
        window.keyDown(with: key("s", keyCode: 1))
        window.keyDown(with: key("z", keyCode: 6))
        window.keyDown(with: key("Z", keyCode: 6, .shift))
        window.keyDown(with: key("[", keyCode: 33))
        window.keyDown(with: key("]", keyCode: 30))
        window.keyDown(with: key("я", keyCode: 6))
        XCTAssertEqual(invoked, ["add-subtitle", "subtitle-delay-forward", "subtitle-delay-back", "subtitle-size-down",
                                 "subtitle-size-up", "subtitle-delay-forward"], "each key ran its command once")
        XCTAssertEqual(windowCommands, [], "and none went on to the window's own keys")
        window.close()
    }

    // MARK: Errors and refusals

    func testAnErrorAgainstATrackRequestShowsInTheReadoutAndNoOtherErrorIsClaimed() {
        answer = .accepted(requestId: 7)
        controls.addSubtitle(URL(fileURLWithPath: "/Users/example/Movies/broken.srt"))
        XCTAssertFalse(controls.claimError(requestId: nil), "an error of no request stays the app's")
        XCTAssertFalse(controls.claimError(requestId: 8), "so does one of another request")
        XCTAssertEqual(controls.readout.text, "")
        XCTAssertTrue(controls.claimError(requestId: 7))
        XCTAssertEqual(controls.readout.text, TrackControls.addFailed)
        XCTAssertFalse(controls.claimError(requestId: 7), "a request is answered once")

        answer = .failed(requestId: 9, message: "track not found")
        controls.choose(.select(kind: .audio, id: 3))
        XCTAssertTrue(controls.claimError(requestId: 9), "the session reports a failed choice as an error event too")
        XCTAssertEqual(controls.readout.text, TrackControls.changeFailed)

        answer = .accepted(requestId: 11)
        XCTAssertTrue(commands.handle(key("]", keyCode: 30)))
        XCTAssertTrue(controls.claimError(requestId: 11), "a step from the shortcut table is a track request")
        XCTAssertEqual(controls.readout.text, TrackControls.changeFailed)
    }

    func testSOpensTheFilePanelOnlyWhileMediaIsLoaded() {
        let window = offscreenWindow()
        defer { window.close() }
        var panels = 0
        controls.window = window
        controls.presentFilePanel = { _, _ in panels += 1 }
        // The session answers `perform` for the shell's command whatever plays.
        view.adjustable = false
        XCTAssertTrue(commands.handle(key("s", keyCode: 1)))
        XCTAssertEqual(panels, 0, "nothing plays to add a file to")
        view.adjustable = true
        XCTAssertTrue(commands.handle(key("s", keyCode: 1)))
        XCTAssertEqual(panels, 1)
    }

    func testAFileTheSessionRefusesSaysSoInTheReadout() {
        let window = offscreenWindow()
        defer { window.close() }
        var chosen: ((URL) -> Void)?
        controls.window = window
        controls.presentFilePanel = { _, done in chosen = done }
        XCTAssertTrue(commands.handle(key("s", keyCode: 1)))
        // Playback ended while the panel was open.
        answer = .rejected(reason: .noActiveMedia, message: "the command needs loaded media")
        chosen?(URL(fileURLWithPath: "/Users/example/Movies/film.en.srt"))
        XCTAssertEqual(dispatched.last, .addSubtitle(path: "/Users/example/Movies/film.en.srt"))
        XCTAssertEqual(controls.readout.text, TrackControls.addFailed)
    }

    // MARK: Popover

    override func record(_ issue: XCTIssue) {
        super.record(issue)
        if name.contains("testShortPanel") || name.contains("testTrackKeys") {
            print("::error::\(name), line \(issue.sourceCodeContext.location?.lineNumber ?? 0) — \(issue.compactDescription)")
        }
    }

    func testThePanelKeepsItsTrackControlsWhenTheDelayChanges() {
        let panel = controls.panel
        panel.update(kind: .subtitle, tracks: view)
        let buttons = panel.choiceButtons
        let adjustments = panel.adjustmentButtons
        XCTAssertEqual(buttons.count, 4)
        XCTAssertEqual(adjustments.count, 6)
        XCTAssertTrue(((buttons as [NSButton]) + adjustments).allSatisfy(\.refusesFirstResponder))

        var later = view!
        later.subtitleDelay = SubtitleValue(value: 0.3, label: "+300 ms", reported: 0.3)
        panel.update(kind: .subtitle, tracks: later)
        XCTAssertEqual(panel.choiceButtons.map(ObjectIdentifier.init), buttons.map(ObjectIdentifier.init))
        XCTAssertEqual(panel.adjustmentButtons.map(ObjectIdentifier.init), adjustments.map(ObjectIdentifier.init))
        XCTAssertEqual(panel.adjustmentValues, ["+300 ms", "110%"])
    }

    func testShortPanelRevealsTheCheckedLastTrackAndFitsWholeRowsWithAScrollHint() throws {
        let window = offscreenWindow()
        defer { window.close() }
        window.setContentSize(NSSize(width: 440, height: 280))
        let root = try XCTUnwrap(window.contentView)
        let panel = controls.panel
        panel.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(panel)
        NSLayoutConstraint.activate([
            panel.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            panel.topAnchor.constraint(equalTo: root.topAnchor),
            panel.heightAnchor.constraint(equalToConstant: 180),
        ])
        view.subtitles = (1...20).map { TrackChoice(id: Int64($0), label: "Track \($0)", selected: $0 == 20) }
        panel.update(kind: .subtitle, tracks: view)
        panel.isHidden = false
        root.layoutSubtreeIfNeeded()

        let scroll = try XCTUnwrap(panel.subviews.compactMap { $0 as? NSScrollView }.first)
        let add = try XCTUnwrap(panel.choiceButtons.first { $0.trackAction == .addSubtitle })
        let pinned = add.convert(add.bounds, to: panel)
        XCTAssertTrue(panel.bounds.contains(pinned))
        XCTAssertFalse(pinned.intersects(scroll.frame))
        let target = panel.convert(NSPoint(x: pinned.midX, y: pinned.midY), to: panel.superview)
        XCTAssertTrue(panel.hitTest(target) === add)
        let visible = scroll.contentView.documentVisibleRect
        let selected = try XCTUnwrap(panel.choiceButtons.first { $0.state == .on })
        XCTAssertEqual(selected.title, "Track 20")
        XCTAssertTrue(visible.contains(selected.frame))
        for button in panel.choiceButtons where visible.intersects(button.frame) {
            XCTAssertTrue(visible.contains(button.frame), "Clipped \(button.title)")
        }
        let cue = try XCTUnwrap(panel.subviews.compactMap { $0 as? NSTextField }.first { !$0.isHidden })
        XCTAssertEqual(cue.frame.height, 16)
        XCTAssertFalse(cue.frame.intersects(scroll.frame))
        XCTAssertFalse(cue.stringValue.isEmpty)

        func finishScroll(at offset: CGFloat) {
            scroll.contentView.scroll(to: NSPoint(x: 0, y: offset))
            NotificationCenter.default.post(name: NSScrollView.didEndLiveScrollNotification, object: scroll)
            panel.layoutSubtreeIfNeeded()
        }
        finishScroll(at: 0)
        XCTAssertEqual(scroll.documentVisibleRect.minY, 0)
        XCTAssertEqual(add.convert(add.bounds, to: panel), pinned)
        XCTAssertTrue(panel.hitTest(target) === add)
        finishScroll(at: 12)
        XCTAssertGreaterThan(scroll.documentVisibleRect.minY, 12)
        let second = try XCTUnwrap(panel.choiceButtons.dropFirst().first)
        XCTAssertEqual(scroll.documentVisibleRect.minY, second.frame.minY)
    }

    func testTrackKeysSkipDisabledSecondaryRowsAndTabToAdjustments() throws {
        let rig = try PlayerRig(controls: controls, commands: commands)
        defer { rig.close() }
        // Capture the actual monitor installed on open. XCTest has no running
        // application event loop. Unconsumed events take the window's real route.
        var monitor: ((NSEvent) -> NSEvent?)?
        controls.monitorKeyDown = { handler in
            monitor = handler
            return nil
        }
        rig.window.inputRouter = PlayerInputRouter(commands: commands, context: CommandPopover(commands: commands))
        rig.window.onPlayerInput = nil
        func send(_ characters: String, keyCode: UInt16) throws {
            let handle = try XCTUnwrap(monitor)
            if let event = handle(try rig.key(characters, keyCode: keyCode)) { rig.window.sendEvent(event) }
        }
        var subtitles = SubtitleSettingsView.default
        subtitles.hasMedia = true
        subtitles.primaryTracks = [TrackChoice(id: 1, label: "English", selected: true)]
        subtitles.canOfferSecondary = true
        subtitles.secondaryTracks = [
            SecondaryTrackChoice(id: 1, label: "English", selected: false, isPrimary: true),
            SecondaryTrackChoice(id: 2, label: "Spanish", selected: false, isPrimary: false),
        ]
        controls.querySubtitles = { subtitles }
        controls.sessionChanged(SessionSnapshot(status: .paused))
        controls.subtitleButton.performClick(nil)
        XCTAssertTrue(controls.isPopoverShown)
        // The steps of Delay and Size come between the tracks and the second subtitle.
        for _ in 0..<6 {
            try send("\u{f701}", keyCode: 125)
            XCTAssertTrue(rig.window.firstResponder is TrackStepButton)
        }
        try send("\u{f701}", keyCode: 125)
        XCTAssertTrue(rig.window.firstResponder is TrackRowButton)
        XCTAssertTrue(dispatched.isEmpty)
        try send("\r", keyCode: 36)
        XCTAssertEqual(dispatched, [.subtitles(action: .selectSecondary(id: 2))])
        try send("\t", keyCode: 48)
        try send("\r", keyCode: 36)
        XCTAssertEqual(invoked, [TrackMenus.delayBack])
        try send("\u{1b}", keyCode: WindowKeys.escapeKeyCode)
        XCTAssertFalse(controls.isPopoverShown)
        XCTAssertTrue(rig.window.firstResponder === rig.video)
    }

    func testSpaceAndEscapeWhileTrackPanelIsOpen() throws {
        let rig = try PlayerRig(controls: controls, commands: commands)
        defer { rig.close() }
        controls.sessionChanged(SessionSnapshot(status: .paused))
        controls.subtitleButton.performClick(nil)
        XCTAssertTrue(controls.isPopoverShown)
        rig.window.sendEvent(try rig.key(" ", keyCode: 49))
        XCTAssertEqual(invoked, ["play-pause"])
        XCTAssertTrue(controls.isPopoverShown)
        rig.window.sendEvent(try rig.key("\u{1b}", keyCode: WindowKeys.escapeKeyCode))
        XCTAssertFalse(controls.isPopoverShown)
        rig.window.sendEvent(try rig.key(" ", keyCode: 49))
        XCTAssertEqual(invoked, ["play-pause", "play-pause"])
    }

    private func offscreenWindow() -> NSWindow {
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 200, height: 100), styleMask: [.titled],
                              backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        return window
    }


}

/// A real player window with a video view holding keyboard focus, the track
/// buttons in the transport controls and the keys going through `commands`'s
/// shortcut table, wired as the app wires them.
private final class PlayerRig {
    let window: PlayerWindow
    let video: VideoView
    let osc = TransportOverlay(hideTimer: ManualHideTimer())

    init(controls: TrackControls, commands: PlayerCommands) throws {
        _ = NSApplication.shared
        window = PlayerWindow(contentRect: NSRect(x: 0, y: 0, width: 960, height: 580), styleMask: PlayerWindow.style,
                              backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        video = VideoView(surface: try XCTUnwrap(GLSurface.make(), "no OpenGL pixel format for the video view"))
        let root = NSView()
        window.contentView = root
        root.addSubview(video)
        osc.frame = root.bounds
        root.addSubview(osc)
        osc.focusReturn = video
        controls.install(in: osc, over: root)
        controls.window = window
        window.onPlayerInput = { [weak controls] in controls?.handleWindowInput($0) ?? false }
        window.shortcutKeys = { [weak commands] event in commands?.handle(event) ?? false }
        XCTAssertTrue(window.makeFirstResponder(video))
    }

    func key(_ characters: String, keyCode: UInt16) throws -> NSEvent {
        try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                                       windowNumber: window.windowNumber, context: nil, characters: characters,
                                       charactersIgnoringModifiers: characters, isARepeat: false, keyCode: keyCode))
    }

    func close() {
        video.shutdown()
        window.close()
    }
}

/// The app's handling of a session batch, over the real okp_session_* C ABI.
final class TrackErrorRoutingTests: XCTestCase {
    func testAnUnreadableSubtitleFileLeavesThePlayerRunning() throws {
        _ = NSApplication.shared
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("okp-track-errors-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: root) }
        let client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path,
            configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path,
            hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")],
            shellCommands: TrackControls.shellCommands))
        defer { client.close() }
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 400, height: 300), styleMask: [.titled],
                              backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        defer { window.close() }
        let app = PlayerApp()
        app.window = window
        app.system = SystemIntegration(session: { _ in .noOp }, open: { _ in },
                                       nowPlayingCenter: RecordingNowPlayingCenter(),
                                       remoteSource: FakeRemoteCommandSource(), power: FakePowerAssertions(),
                                       recentList: FakeRecentDocumentList(), artwork: nil, clock: { 0 })
        app.client = client
        // The session accepted the file; libmpv then fails to read it.
        app.tracks.dispatch = { _ in .accepted(requestId: 41) }
        app.tracks.addSubtitle(URL(fileURLWithPath: "/Users/example/Movies/broken.srt"))
        app.tracks.audioButton.isEnabled = true

        app.sessionChanged(EventBatch(schemaVersion: SessionJSON.schemaVersion, events: [
            .error(kind: .commandFailed, message: "Error parsing option", requestId: 41),
        ]))
        XCTAssertFalse(app.errorShown, "no Could not play video alert over a video that plays on")
        XCTAssertEqual(app.tracks.readout.text, TrackControls.addFailed)
        XCTAssertFalse(app.tracks.audioButton.isEnabled, "the same batch still reached the track controls (idle session)")

        app.tracks.audioButton.isEnabled = true
        app.sessionChanged(EventBatch(schemaVersion: SessionJSON.schemaVersion, events: [.snapshotChanged(changes: [])]))
        XCTAssertFalse(app.tracks.audioButton.isEnabled, "later batches are still followed")
    }
}

/// The new documents over the real okp_session_* C ABI and libmpv, without media.
final class TrackSessionTests: XCTestCase {
    private var root: URL!
    private var client: SessionClient!

    override func setUpWithError() throws {
        root = FileManager.default.temporaryDirectory.appendingPathComponent("okp-tracks-\(UUID().uuidString)")
        client = try SessionClient(config: SessionConfig(
            app: AppIdentity(name: "OK Player", platform: .macos),
            dataDir: root.appendingPathComponent("data").path,
            configDir: root.appendingPathComponent("config").path,
            cacheDir: root.appendingPathComponent("cache").path,
            hwdec: "no",
            mpvOptions: [MpvOption(name: "ao", value: "null"), MpvOption(name: "vo", value: "null")],
            shellCommands: TrackControls.shellCommands))
    }

    override func tearDownWithError() throws {
        client.close()
        client = nil
        try? FileManager.default.removeItem(at: root)
    }

    func testTheSessionAnswersTheTracksQueryAndGatesTheNewCommands() throws {
        guard case .tracks(let view)? = client.query(.tracks) else {
            return XCTFail("the tracks query was not answered with the menus")
        }
        XCTAssertEqual(view.audio, [])
        XCTAssertEqual(view.subtitles, [TrackChoice(id: nil, label: "Off", selected: true)])
        XCTAssertEqual(view.subtitleDelay.label, "0 ms")
        XCTAssertEqual(view.subtitleScale.label, "100%")
        XCTAssertFalse(view.adjustable)

        guard case .rejected(.noActiveMedia, _) = client.dispatch(.nudgeSubtitleScale(delta: 0.1)) else {
            return XCTFail("a size step without media must be refused")
        }
        guard case .rejected(.invalidArgument, _) = client.dispatch(.addSubtitle(path: root.appendingPathComponent("film.mkv").path)) else {
            return XCTFail("a file that is not a subtitle must be refused")
        }
        guard case .rejected(.noActiveMedia, _) = client.dispatch(.addSubtitle(path: root.appendingPathComponent("film.srt").path)) else {
            return XCTFail("a subtitle without media must be refused")
        }
        guard case .perform = client.dispatch(.invokeCommand(id: "add-subtitle")) else {
            return XCTFail("the file panel is this shell's to open")
        }
        guard case .rejected(.noActiveMedia, _) = client.dispatch(.invokeCommand(id: "subtitle-size-up")) else {
            return XCTFail("the session runs the size keys and refuses them without media")
        }
    }
}

extension TrackControlsTests {
    private func settings(tracks: Int, searchable: Bool = true) -> SubtitleSettingsView {
        var view = SubtitleSettingsView.default
        view.hasMedia = true
        view.primaryTracks = [TrackChoice(id: nil, label: "Off", selected: false)] + (1...tracks).map { TrackChoice(id: Int64($0), label: "Track \($0) · SRT", selected: $0 == 1) }
        view.canOfferSecondary = tracks > 1
        view.search = .init(available: searchable, reason: "", message: "Search is not there")
        return view
    }

    func testLateSubtitlesArePutRightNextToTheTracksWithoutScrolling() throws {
        let window = offscreenWindow()
        defer { window.close() }
        window.setContentSize(NSSize(width: 640, height: 540))
        let root = try XCTUnwrap(window.contentView)
        let panel = controls.panel
        panel.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(panel)
        NSLayoutConstraint.activate([panel.leadingAnchor.constraint(equalTo: root.leadingAnchor),
                                     panel.topAnchor.constraint(equalTo: root.topAnchor)])
        let languages = (0..<50).map { caption("l\($0)") }
        for (tracks, captions) in [(1, []), (5, []), (1, languages)] {
            panel.update(kind: .subtitle, tracks: view, subtitles: settings(tracks: tracks), captions: captions)
            panel.isHidden = false
            root.layoutSubtreeIfNeeded()
            func top(_ view: NSView) -> CGFloat { -view.convert(view.bounds, to: root).maxY }
            func row(_ action: TrackMenuAction) throws -> TrackRowButton {
                try XCTUnwrap(panel.choiceButtons.first { $0.trackAction == action })
            }
            let steps = panel.adjustmentButtons
            let order = try [row(.select(kind: .subtitle, id: Int64(tracks))), steps[0], steps[3], row(.matchLine), row(.openSubtitleServices)]
            XCTAssertEqual(order.map(top), order.map(top).sorted(), "\(tracks) tracks")
            let list = try XCTUnwrap(steps[0].enclosingScrollView)
            for step in steps {
                XCTAssertTrue(list.documentVisibleRect.contains(step.convert(step.bounds, to: list.documentView)), "\(tracks) tracks")
            }
        }
    }

    func testTheKeysVisitTheRowsFromTopToBottom() throws {
        let window = offscreenWindow()
        defer { window.close() }
        let root = try XCTUnwrap(window.contentView)
        root.addSubview(controls.panel)
        controls.panel.update(kind: .subtitle, tracks: view, subtitles: settings(tracks: 1))
        var visited: [TrackMenuAction] = []
        for _ in 0..<10 {
            XCTAssertTrue(controls.panel.handleKey(KeyPress(key: "Down", modifiers: ShortcutModifiers(), isRepeat: false)))
            visited.append(try XCTUnwrap(window.firstResponder as? TrackPanelButton).trackAction)
        }
        XCTAssertEqual(visited, [.invoke(id: TrackMenus.delayBack), .resetDelay, .invoke(id: TrackMenus.delayForward),
                                 .invoke(id: TrackMenus.sizeDown), .resetSize, .invoke(id: TrackMenus.sizeUp),
                                 .matchLine, .openSubtitleServices, .openTranscription, .replayDialogue])
    }

    /// The session with a YouTube video, whose subtitles are in `offers`.
    private func offerCaptions(_ offers: @escaping () -> [CaptionOffer]) {
        controls.querySubtitles = { self.settings(tracks: 1) }
        controls.queryCaptions = offers
        controls.dispatch = { [unowned self] command in
            _ = self.session(command)
            if case .selectCaption = command { return .applied }
            return .accepted(requestId: 1)
        }
    }

    private func caption(_ language: String, automatic: Bool = false, _ state: CaptionOffer.State = .offered,
                         message: String? = nil) -> CaptionOffer {
        CaptionOffer(language: language, automatic: automatic, label: automatic ? "\(language) · YouTube, automatic" : "\(language) · YouTube",
                     state: state, message: message)
    }

    func testAChosenSubtitleOfYouTubeLoadsWhileTheVideoGoesOn() throws {
        var offers = [caption("he"), caption("ru", automatic: true)]
        offerCaptions { offers }
        let menu = controls.menuItems(.subtitle)
        let row = try XCTUnwrap(menu.first { $0.title == "ru · YouTube, automatic" })
        XCTAssertLessThan(try XCTUnwrap(menu.firstIndex { $0.title == "he · YouTube" }), try XCTUnwrap(menu.firstIndex(of: row)))
        XCTAssertTrue(row.isEnabled)
        offers[1].state = .loading
        XCTAssertTrue(NSApplication.shared.sendAction(try XCTUnwrap(row.action), to: row.target, from: row))
        XCTAssertEqual(dispatched, [.selectCaption(language: "ru", automatic: true)])
        XCTAssertEqual(controls.readout.text, "Loading subtitles: ru · YouTube, automatic")
        let waiting = try XCTUnwrap(controls.menuItems(.subtitle).first { $0.title.hasPrefix("ru ") })
        XCTAssertEqual(waiting.title, "ru · YouTube, automatic · loading…")
        XCTAssertFalse(waiting.isEnabled)
        // It is a track now.
        offers.removeLast()
        controls.captionsChanged()
        XCTAssertEqual(controls.failuresShown, 0)
        XCTAssertFalse(controls.menuItems(.subtitle).contains { $0.title.hasPrefix("ru ") })
    }

    func testOnlyTheFailureOfTheAwaitedSubtitleIsTold() {
        var offers = [caption("he", .failed, message: "An old one"), caption("ru", automatic: true)]
        offerCaptions { offers }
        controls.captionsChanged()
        XCTAssertEqual(controls.failuresShown, 0, "nobody waits for it")

        offers[1].state = .loading
        controls.choose(.selectCaption(language: "ru", automatic: true))
        controls.captionsChanged()
        XCTAssertEqual(controls.failuresShown, 0, "it still loads")
        offers[1] = caption("ru", automatic: true, .failed, message: "YouTube has no text")
        controls.captionsChanged()
        XCTAssertEqual(controls.lastShown, "YouTube has no text")
        controls.captionsChanged()
        XCTAssertEqual(controls.failuresShown, 1, "once")
        XCTAssertEqual(dispatched, [.selectCaption(language: "ru", automatic: true)], "the video and its tracks are left alone")

        // A later choice, or another video, has the word.
        for after in [[caption("he"), caption("ru", automatic: true)], [caption("en")], []] {
            offers = [caption("he"), caption("ru", automatic: true, .loading)]
            controls.choose(.selectCaption(language: "ru", automatic: true))
            offers = after
            controls.captionsChanged()
            offers = [caption("ru", automatic: true, .failed, message: "Late")]
            controls.captionsChanged()
            XCTAssertEqual(controls.failuresShown, 1)
        }
    }

    func testASubtitleOfAVideoThatIsGoneIsNotAskedFor() {
        offerCaptions { [] }
        controls.choose(.selectCaption(language: "ru", automatic: true))
        XCTAssertTrue(dispatched.isEmpty)
        XCTAssertEqual(controls.lastShown, TrackControls.changeFailed)
    }

    func testFiftyLanguagesScrollAndTheAutomaticOneIsReachedByTheKeys() throws {
        let window = offscreenWindow()
        defer { window.close() }
        window.setContentSize(NSSize(width: 640, height: 540))
        let root = try XCTUnwrap(window.contentView), panel = controls.panel
        panel.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(panel)
        NSLayoutConstraint.activate([panel.leadingAnchor.constraint(equalTo: root.leadingAnchor),
                                     panel.topAnchor.constraint(equalTo: root.topAnchor)])
        let captions = (0..<49).map { caption("l\($0)") } + [caption("en", automatic: true)]
        func inSight(_ row: NSView) throws -> Bool {
            root.layoutSubtreeIfNeeded()
            let list = try XCTUnwrap(row.enclosingScrollView)
            return list.documentVisibleRect.contains(row.convert(row.bounds, to: list.documentView))
        }
        panel.update(kind: .subtitle, tracks: view, subtitles: settings(tracks: 1), captions: captions)
        panel.isHidden = false
        let automatic = try XCTUnwrap(panel.choiceButtons.first { $0.trackAction == .selectCaption(language: "en", automatic: true) })
        XCTAssertFalse(try inSight(automatic))
        XCTAssertLessThanOrEqual(panel.frame.height, 460)
        // Up from the top goes to the end of the list.
        for _ in 0..<20 where window.firstResponder !== automatic {
            XCTAssertTrue(panel.handleKey(KeyPress(key: "Up", modifiers: ShortcutModifiers(), isRepeat: false)))
        }
        XCTAssertTrue(window.firstResponder === automatic)
        XCTAssertTrue(try inSight(automatic))

        // Once chosen it is a track, and in sight when the panel opens.
        var chosen = settings(tracks: 3)
        chosen.primaryTracks = chosen.primaryTracks.map { TrackChoice(id: $0.id, label: $0.label, selected: $0.id == 3) }
        panel.isHidden = true
        panel.update(kind: .subtitle, tracks: view, subtitles: chosen, captions: Array(captions.dropLast()))
        panel.isHidden = false
        XCTAssertTrue(try inSight(try XCTUnwrap(panel.choiceButtons.first { $0.state == .on })))
    }

    func testThePanelFollowsTheSubtitlesOfYouTube() throws {
        let rig = try PlayerRig(controls: controls, commands: commands)
        defer { rig.close() }
        var offers: [CaptionOffer] = []
        offerCaptions { offers }
        controls.sessionChanged(SessionSnapshot(status: .paused))
        controls.subtitleButton.performClick(nil)
        func rows() -> [TrackRowButton] {
            controls.panel.choiceButtons.filter { if case .selectCaption = $0.trackAction { return true }; return false }
        }
        XCTAssertTrue(rows().isEmpty)
        offers = [caption("he"), caption("ru", automatic: true, .failed, message: "No answer")]
        controls.captionsChanged()
        XCTAssertEqual(rows().map(\.title), ["he · YouTube", "ru · YouTube, automatic · did not load, try again"])
        XCTAssertEqual(rows().map(\.toolTip), ["he · YouTube", "No answer"])
        offers[0].state = .loading
        try XCTUnwrap(rows().first).performClick(nil)
        XCTAssertEqual(dispatched, [.selectCaption(language: "he", automatic: false)])
        XCTAssertFalse(controls.isPopoverShown, "as after the choice of a track")
        controls.subtitleButton.performClick(nil)
        XCTAssertEqual(rows().map(\.isEnabled), [false, true])
        controls.audioButton.performClick(nil)
        XCTAssertTrue(rows().isEmpty, "they are no sounds")
    }

    func testMatchingALineIsOfferedWhereItsLinesCanBeRead() {
        for searchable in [true, false] {
            let items = TrackMenus.extendedSubtitleItems(settings(tracks: 1, searchable: searchable))
            XCTAssertEqual(items.first { $0.action == .matchLine }?.enabled, searchable)
        }
        controls.querySubtitles = { self.settings(tracks: 1, searchable: false) }
        controls.choose(.matchLine)
        XCTAssertEqual(controls.readout.text, "Search is not there", "it goes where the search goes")
    }
}
