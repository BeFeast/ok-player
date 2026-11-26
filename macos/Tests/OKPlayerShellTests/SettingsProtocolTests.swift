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
