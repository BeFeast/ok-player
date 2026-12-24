import AppKit
import XCTest
@testable import OKPlayerShell

final class SettingsProtocolTests: XCTestCase {
    static let fixtures: Set<String> = [
        "settings/command-theme.json", "settings/command-playback.json",
        "settings/query-settings.json", "settings/query-playback.json", "settings/query-search.json",
        "settings/reply-settings.json", "settings/reply-playback.json", "settings/reply-search.json",
    ]

    func testSettingsDocumentsRoundTrip() throws {
        let commandPath = "settings/command-theme.json"
        let command = CommandEnvelope(command: .setAppearanceTheme(theme: .light))
        XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, commandPath), command)
        XCTAssertEqual(try GoldenFixtures.encodedObject(command), try GoldenFixtures.object(commandPath))

        let playbackCommandPath = "settings/command-playback.json"
        let playbackCommand = CommandEnvelope(command: .setPlaybackSettings(
            resume: false, autoAdvance: false, repeat: .one, shuffle: true, gapless: nil, defaultVolume: 75.0))
        XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, playbackCommandPath), playbackCommand)
        XCTAssertEqual(try GoldenFixtures.encodedObject(playbackCommand), try GoldenFixtures.object(playbackCommandPath))

        for (file, query) in [("query-settings.json", Query.settings),
                              ("query-playback.json", .playbackSettings),
                              ("query-search.json", .settingsSearch(text: "history retention"))] {
            let path = "settings/\(file)"
            let envelope = QueryEnvelope(query: query)
            XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, path), envelope)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(path))
        }

        let settingsPath = "settings/reply-settings.json"
        let settings = try GoldenFixtures.decode(QueryReply.self, settingsPath)
        guard case .settings(let state) = settings.result else { return XCTFail("Missing Settings state") }
        XCTAssertEqual(state.theme, .auto)
        XCTAssertEqual(state.sections.filter(\.available).map(\.id),
                       [.appearance, .playback, .subtitles, .video, .audio, .shortcuts, .integration, .updates, .advanced])
        XCTAssertEqual(state.about.id, .about)
        XCTAssertEqual(try GoldenFixtures.encodedObject(settings), try GoldenFixtures.object(settingsPath))

        let playbackReplyPath = "settings/reply-playback.json"
        let playbackReply = try GoldenFixtures.decode(QueryReply.self, playbackReplyPath)
        guard case .playbackSettings(let playback) = playbackReply.result else {
            return XCTFail("Missing Playback Settings state")
        }
        XCTAssertEqual(playback, .default)
        XCTAssertEqual(try GoldenFixtures.encodedObject(playbackReply), try GoldenFixtures.object(playbackReplyPath))

        let searchPath = "settings/reply-search.json"
        let search = try GoldenFixtures.decode(QueryReply.self, searchPath)
        let integration = SettingsDestination(id: .integration, title: "Integration", available: true)
        XCTAssertEqual(search.result, .settingsSearch(hits: [
            SettingsSearchHit(label: "History retention", destination: integration),
        ]))
        XCTAssertEqual(try GoldenFixtures.encodedObject(search), try GoldenFixtures.object(searchPath))
    }

    func testANoticeAboutTheSettingsFileIsRead() throws {
        let state = try JSONDecoder().decode(SettingsState.self, from: Data(
            #"{"theme":"auto","sections":[],"about":{"id":"about","title":"About","available":true},"notice":"Damaged"}"#.utf8))
        XCTAssertEqual(state.notice, "Damaged")
    }

    func testEveryDestinationIsVisibleAtMinimumSizeWithoutScrollingTheSidebar() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "settings/reply-settings.json")
        guard case .settings(let state) = reply.result else { return XCTFail("Missing Settings state") }
        let window = SettingsWindow(state: state)
        defer { window.close() }
        let root = try XCTUnwrap(window.contentView)
        XCTAssertEqual(window.contentMinSize, NSSize(width: 620, height: 450))
        for size in [NSSize(width: 680, height: 480), window.contentMinSize] {
            window.setContentSize(size)
            root.layoutSubtreeIfNeeded()
            XCTAssertEqual(root.bounds.size, size)
            for button in window.railButtons + [window.aboutButton!] {
                XCTAssertGreaterThanOrEqual(button.bounds.height, 28, button.title)
                XCTAssertTrue(button.visibleRect.insetBy(dx: -1, dy: -1).contains(button.bounds), button.title)
            }
        }
        let advanced = try XCTUnwrap(window.railButtons.first { $0.page == .advanced })
        advanced.performClick(nil)
        XCTAssertEqual(window.selectedPage, .advanced)
        XCTAssertEqual(window.railButtons.filter { $0.state == .on }.map(\.page), [.advanced])
        window.aboutButton.performClick(nil)
        XCTAssertEqual(window.selectedPage, .about)
        XCTAssertFalse(window.railButtons.contains { $0.state == .on })
    }

    func testThemePreviewButtonsDispatchSelectionsAndRestoreTheConfirmedChoiceOnFailure() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "settings/reply-settings.json")
        guard case .settings(let state) = reply.result else { return XCTFail("Missing Settings state") }
        let window = SettingsWindow(state: state)
        defer { window.close() }
        var requested: [AppearanceSelection] = []
        window.onSelectTheme = { [weak window] selection in
            requested.append(selection)
            // Reject the first write and accept the retry.
            window?.showTheme(requested.count == 1 ? .auto : selection,
                              problem: requested.count == 1 ? "Read-only profile" : nil)
        }
        func buttons(in view: NSView) -> [NSButton] {
            if let button = view as? NSButton { return [button] }
            return view.subviews.flatMap { buttons(in: $0) }
        }

        let previews = buttons(in: window.themeControl)
        let light = try XCTUnwrap(previews.first { $0.title == "Light" })
        let dark = try XCTUnwrap(previews.first { $0.title == "Dark" })
        let auto = try XCTUnwrap(previews.first { $0.title == "Auto" })
        let root = try XCTUnwrap(window.contentView)
        for size in [root.bounds.size, window.contentMinSize] {
            window.setContentSize(size)
            root.layoutSubtreeIfNeeded()
            XCTAssertEqual(root.bounds.size, size)
            var edge: CGFloat = 0
            for button in [light, dark, auto] {
                let frame = button.convert(button.bounds, to: root)
                XCTAssertGreaterThan(frame.minX, edge)
                edge = frame.maxX
                XCTAssertTrue(root.bounds.contains(frame))
                let center = NSPoint(x: button.bounds.midX, y: button.bounds.midY)
                XCTAssertTrue(root.hitTest(button.convert(center, to: root.superview)) === button, button.title)
                XCTAssertNotNil(button.image)
                XCTAssertGreaterThan(button.visibleRect.height, 50)
                XCTAssertTrue(button.visibleRect.insetBy(dx: -1, dy: -1).contains(button.bounds))
            }
            // The previews must stay at the trailing edge, leaving room for the note.
            let trailingInset = root.bounds.maxX - auto.convert(auto.bounds, to: root).maxX
            XCTAssertLessThanOrEqual(trailingInset, 52)
        }
        window.showTheme(.dark, problem: nil)
        XCTAssertEqual([light.state, dark.state, auto.state], [.off, .on, .off])
        light.performClick(nil)
        XCTAssertEqual([light.state, dark.state, auto.state], [.off, .off, .on])
        light.performClick(nil)
        XCTAssertEqual([light.state, dark.state, auto.state], [.on, .off, .off])
        dark.performClick(nil)
        XCTAssertEqual([light.state, dark.state, auto.state], [.off, .on, .off])
        auto.performClick(nil)
        XCTAssertEqual([light.state, dark.state, auto.state], [.off, .off, .on])
        XCTAssertEqual(requested, [.light, .light, .dark, .auto])
    }

    func testUpdatesSearchResultOpensTheAvailableSettingsPage() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "settings/reply-settings.json")
        guard case .settings(let state) = reply.result else { return XCTFail("Missing Settings state") }
        let updates = try XCTUnwrap(state.sections.first { $0.id == .updates && $0.available })
        let window = SettingsWindow(state: state)
        window.updates = PlayerUpdates(defaults: nil)
        window.search = { text in
            text == "Open Download" ? [SettingsSearchHit(label: text, destination: updates)] : []
        }
        window.searchField.stringValue = "Open Download"
        window.controlTextDidChange(Notification(name: NSControl.textDidChangeNotification, object: window.searchField))
        let result = try XCTUnwrap(window.resultButtons.first)
        XCTAssertEqual(result.page, .updates)
        result.performClick(nil)
        XCTAssertEqual(window.selectedPage, .updates)
        XCTAssertTrue(window.searchField.stringValue.isEmpty)
    }

    func testPlaybackControlsKeepATrailingColumnWhenNotesWrap() throws {
        _ = NSApplication.shared
        let reply = try GoldenFixtures.decode(QueryReply.self, "settings/reply-settings.json")
        guard case .settings(let state) = reply.result else { return XCTFail("Missing Settings state") }
        let window = SettingsWindow(state: state)
        defer { window.close() }
        window.navigate(to: .playback)
        let root = try XCTUnwrap(window.contentView)
        let pane = try XCTUnwrap(window.playbackPane)
        for size in [root.bounds.size, window.contentMinSize] {
            window.setContentSize(size)
            root.layoutSubtreeIfNeeded()
            XCTAssertEqual(root.bounds.size, size)
            let switches = [pane.resumeSwitch, pane.autoAdvanceSwitch, pane.shuffleSwitch]
            for toggle in switches {
                let edge = toggle.convert(toggle.bounds, to: root).maxX
                XCTAssertEqual(edge, root.bounds.maxX - 39, accuracy: 5)
            }
        }
    }

    func testPlaybackSettingsPanePresentsStateAndEmitsScopedPatches() {
        _ = NSApplication.shared
        let pane = PlaybackSettingsPane(state: .default)
        var patches: [PlaybackSettingsPatch] = []
        pane.onUpdate = { patches.append($0) }

        XCTAssertEqual(pane.resumeSwitch.state, .on)
        XCTAssertEqual(pane.autoAdvanceSwitch.state, .on)
        XCTAssertEqual(pane.repeatControl.selectedSegment, 0)
        XCTAssertEqual(pane.shuffleSwitch.state, .off)
        XCTAssertEqual(pane.gaplessStateLabel.stringValue, "Deferred")
        XCTAssertFalse(pane.gaplessButton.isEnabled)
        XCTAssertTrue(pane.gaplessDetailLabel.stringValue.contains("end-of-file"))
        XCTAssertEqual(pane.volumeValueLabel.stringValue, "100%")

        pane.resumeSwitch.state = .off
        _ = NSApp.sendAction(pane.resumeSwitch.action!, to: pane.resumeSwitch.target, from: pane.resumeSwitch)
        pane.autoAdvanceSwitch.state = .off
        _ = NSApp.sendAction(pane.autoAdvanceSwitch.action!, to: pane.autoAdvanceSwitch.target, from: pane.autoAdvanceSwitch)
        pane.repeatControl.selectedSegment = 2
        _ = NSApp.sendAction(pane.repeatControl.action!, to: pane.repeatControl.target, from: pane.repeatControl)
        pane.shuffleSwitch.state = .on
        _ = NSApp.sendAction(pane.shuffleSwitch.action!, to: pane.shuffleSwitch.target, from: pane.shuffleSwitch)
        pane.volumeSlider.doubleValue = 75
        _ = NSApp.sendAction(pane.volumeSlider.action!, to: pane.volumeSlider.target, from: pane.volumeSlider)
        pane.gaplessButton.performClick(nil)

        XCTAssertEqual(patches, [
            PlaybackSettingsPatch(resume: false),
            PlaybackSettingsPatch(autoAdvance: false),
            PlaybackSettingsPatch(repeat: .all),
            PlaybackSettingsPatch(shuffle: true),
            PlaybackSettingsPatch(defaultVolume: 75),
        ])

        pane.show(.default, problem: "Could not save playback settings")
        XCTAssertFalse(pane.problemLabel.isHidden)
        XCTAssertEqual(pane.problemLabel.stringValue, "Could not save playback settings")
    }
}
