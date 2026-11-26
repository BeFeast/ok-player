import AppKit
import XCTest
@testable import OKPlayerShell

final class SubtitlesProtocolTests: XCTestCase {
    func testHostedDualSubtitleVerificationRecognizesTheNegativeControl() throws {
        let arguments = [
            "--verify-scenario=subtitle-extended.json", "--verify-fixture=movie.mkv",
            "--verify-output=evidence", "--verify-profile=profile", "--verify-appearance=light",
        ]
        XCTAssertEqual(try XCTUnwrap(VerificationOptions(arguments: arguments)).control, "none")
        let control = try XCTUnwrap(VerificationOptions(arguments: arguments + ["--verify-negative-control"]))
        XCTAssertEqual(control.control, "subtitle_secondary_guard_and_clearance_disabled")
    }

    static let fixtures: Set<String> = [
        "subtitles/command-select-secondary.json",
        "subtitles/command-update-settings.json",
        "subtitles/command-step-cue.json",
        "subtitles/command-seek-to-cue.json",
        "subtitles/command-cycle-style.json",
        "subtitles/query-subtitle-settings.json",
        "subtitles/query-subtitle-search.json",
        "subtitles/query-reply-subtitle-settings.json",
        "subtitles/query-reply-subtitle-search.json",
        "subtitles/reply-unavailable.json",
        "subtitles/events-subtitles.json",
    ]

    func testSubtitlesGoldenFixturesRoundTrip() throws {
        let commands: [(String, Command)] = [
            ("subtitles/command-select-secondary.json", .subtitles(action: .selectSecondary(id: 2))),
            ("subtitles/command-update-settings.json", .subtitles(action: .updateSettings(
                scale: 1.4, position: 90, style: "Classic", defaultLanguage: "ru,rus",
                clearDefaultLanguage: false, autoLoadExternal: false
            ))),
            ("subtitles/command-step-cue.json", .subtitles(action: .stepCue(direction: .next))),
            ("subtitles/command-seek-to-cue.json", .subtitles(action: .seekToCue(
                startSeconds: 4.5, context: SubtitleCueContext(sourceGeneration: 2, trackId: 1)
            ))),
            ("subtitles/command-cycle-style.json", .subtitles(action: .cycleStyle)),
        ]
        for (path, command) in commands {
            let envelope = CommandEnvelope(command: command)
            XCTAssertEqual(try GoldenFixtures.decode(CommandEnvelope.self, path), envelope, path)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(path), path)
        }

        let queries: [(String, Query)] = [
            ("subtitles/query-subtitle-settings.json", .subtitleSettings),
            ("subtitles/query-subtitle-search.json", .subtitleSearch(query: "bravo", limit: 8)),
        ]
        for (path, query) in queries {
            let envelope = QueryEnvelope(query: query)
            XCTAssertEqual(try GoldenFixtures.decode(QueryEnvelope.self, path), envelope, path)
            XCTAssertEqual(try GoldenFixtures.encodedObject(envelope), try GoldenFixtures.object(path), path)
        }

        let settingsReply = try GoldenFixtures.decode(QueryReply.self, "subtitles/query-reply-subtitle-settings.json")
        guard case .subtitleSettings(let settings) = settingsReply.result else {
            return XCTFail("Missing subtitle_settings reply")
        }
        XCTAssertTrue(settings.canOfferSecondary)
        XCTAssertTrue(settings.search.available)
        XCTAssertEqual(settings.secondaryLabel, "rus · SRT")
        XCTAssertEqual(settings.delay.label, "+250 ms")
        XCTAssertEqual(try GoldenFixtures.encodedObject(settingsReply),
                       try GoldenFixtures.object("subtitles/query-reply-subtitle-settings.json"))

        let searchReply = try GoldenFixtures.decode(QueryReply.self, "subtitles/query-reply-subtitle-search.json")
        guard case .subtitleSearch(let search) = searchReply.result else {
            return XCTFail("Missing subtitle_search reply")
        }
        XCTAssertTrue(search.available)
        XCTAssertEqual(search.matches.count, 1)
        XCTAssertEqual(search.matches[0].text, "Bravo target cue")
        XCTAssertEqual(try GoldenFixtures.encodedObject(searchReply),
                       try GoldenFixtures.object("subtitles/query-reply-subtitle-search.json"))

        let unavailable = try GoldenFixtures.decode(DispatchReply.self, "subtitles/reply-unavailable.json")
        XCTAssertEqual(unavailable.result, .subtitles(result: .unavailable(
            message: "Scribe subtitle generation is coming later. No network request will be made."
        )))

        let events = try GoldenFixtures.decode(EventBatch.self, "subtitles/events-subtitles.json")
        XCTAssertEqual(events.events, [.subtitlesChanged])
        let store = SessionStore()
        store.apply(events)
        XCTAssertNil(store.lastError)
    }

    func testExtendedSubtitleMenuIsolatesPrimaryFromSecondaryAndGatesUnsupportedActions() {
        var view = SubtitleSettingsView.default
        view.hasMedia = true
        view.primaryTracks = [
            TrackChoice(id: nil, label: "Off", selected: false),
            TrackChoice(id: 1, label: "en · SRT · External", selected: true),
            TrackChoice(id: 2, label: "rus · SRT", selected: false),
        ]
        view.canOfferSecondary = true
        view.secondaryTracks = [
            SecondaryTrackChoice(id: nil, label: "Off", selected: false, isPrimary: false),
            SecondaryTrackChoice(id: 1, label: "en · SRT · External", selected: false, isPrimary: true),
            SecondaryTrackChoice(id: 2, label: "rus · SRT", selected: true, isPrimary: false),
        ]
        view.canStepCue = true
        view.presetApplies = false
        view.presetStatus = "Presets don’t override ASS/SSA styling"
        view.search = SubtitleSearchCapabilityView(
            available: false,
            reason: "unsupported_format",
            message: "Search is only supported for external SRT and LRC subtitles"
        )

        let items = TrackMenus.extendedSubtitleItems(view)
        let secondaryPrimary = items.first { $0.action == .selectSecondary(id: 1) }
        XCTAssertEqual(secondaryPrimary?.enabled, false, "primary track must never be selectable as secondary")
        XCTAssertEqual(secondaryPrimary?.checked, false)
        XCTAssertEqual(secondaryPrimary?.detail, "Primary")

        let secondaryTrack = items.first { $0.action == .selectSecondary(id: 2) }
        XCTAssertEqual(secondaryTrack?.enabled, true)
        XCTAssertEqual(secondaryTrack?.checked, true)

        let searchItem = items.first { $0.action == .openSearch }
        XCTAssertEqual(searchItem?.enabled, false)
        XCTAssertEqual(searchItem?.detail, view.search.message)

        let styleItem = items.first { $0.action == .cycleStyle }
        XCTAssertEqual(styleItem?.enabled, false)
        XCTAssertEqual(styleItem?.detail, view.presetStatus)

        let scribeItem = items.first { $0.action == .attemptScribe }
        XCTAssertEqual(scribeItem?.enabled, false)
        XCTAssertTrue(scribeItem?.detail?.contains("SOON") == true)

        let onlineItem = items.first { $0.action == .attemptOnlineSearch }
        XCTAssertEqual(onlineItem?.enabled, false)
        XCTAssertTrue(onlineItem?.detail?.contains("SOON") == true)
    }

    func testSubtitlesSettingsPaneEmitsScopedPatchesAndEnforcesSecondaryExclusion() {
        _ = NSApplication.shared
        var view = SubtitleSettingsView.default
        view.hasMedia = true
        view.primaryTracks = [
            TrackChoice(id: nil, label: "Off", selected: false),
            TrackChoice(id: 1, label: "English", selected: true),
            TrackChoice(id: 2, label: "Russian", selected: false),
        ]
        view.canOfferSecondary = true
        view.secondaryTracks = [
            SecondaryTrackChoice(id: nil, label: "Off", selected: true, isPrimary: false),
            SecondaryTrackChoice(id: 1, label: "English", selected: false, isPrimary: true),
            SecondaryTrackChoice(id: 2, label: "Russian", selected: false, isPrimary: false),
        ]

        let pane = SubtitlesSettingsPane(view: view)
        var patches: [SubtitleSettingsPatch] = []
        var secondarySelections: [Int64?] = []
        pane.onUpdate = { patches.append($0) }
        pane.onSelectSecondary = { secondarySelections.append($0) }

        XCTAssertEqual(pane.secondaryPopUp.item(at: 1)?.isEnabled, false, "primary row in secondary popup must be disabled")
        XCTAssertEqual(pane.secondaryPopUp.item(at: 2)?.isEnabled, true)
        XCTAssertFalse(pane.scribeButton.isEnabled)
        XCTAssertFalse(pane.onlineButton.isEnabled)

        pane.sizeControl.selectedSegment = 2
        _ = NSApp.sendAction(pane.sizeControl.action!, to: pane.sizeControl.target, from: pane.sizeControl)
        pane.positionControl.selectedSegment = 1
        _ = NSApp.sendAction(pane.positionControl.action!, to: pane.positionControl.target, from: pane.positionControl)
        pane.styleControl.selectedSegment = 2
        _ = NSApp.sendAction(pane.styleControl.action!, to: pane.styleControl.target, from: pane.styleControl)
        pane.autoLoadSwitch.state = .off
        _ = NSApp.sendAction(pane.autoLoadSwitch.action!, to: pane.autoLoadSwitch.target, from: pane.autoLoadSwitch)
        pane.secondaryPopUp.selectItem(at: 2)
        _ = NSApp.sendAction(pane.secondaryPopUp.action!, to: pane.secondaryPopUp.target, from: pane.secondaryPopUp)

        XCTAssertEqual(patches, [
            SubtitleSettingsPatch(scale: 1.4),
            SubtitleSettingsPatch(position: 90),
            SubtitleSettingsPatch(style: "Classic"),
            SubtitleSettingsPatch(autoLoadExternal: false),
        ])
        XCTAssertEqual(secondarySelections, [2])
    }

    @MainActor
    func testSubtitleSearchPanelQueriesAndSelectsMatch() {
        _ = NSApplication.shared
        let panel = SubtitleSearchPanel()
        var queried: [String] = []
        var selected: [SubtitleCueMatchView] = []
        let expected = SubtitleCueMatchView(cueIndex: 1,
                                            context: SubtitleCueContext(sourceGeneration: 2, trackId: 1),
                                            startSeconds: 7.0, timestampLabel: "0:07", text: "Beacon flashes")
        panel.performSearch = { query in
            queried.append(query)
            return SubtitleSearchView(available: true, status: "1 matching cue", matches: query.isEmpty ? [] : [expected])
        }
        panel.onSelectMatch = { selected.append($0) }

        panel.showInitial()
        panel.queryField.stringValue = "beacon"
        panel.runSearch()
        XCTAssertEqual(queried, ["", "beacon"])
        XCTAssertEqual(panel.matches, [expected])
        XCTAssertEqual(panel.resultButtons.count, 1)
        panel.resultButtons[0].performClick(nil)
        XCTAssertEqual(selected, [expected])
    }
}
