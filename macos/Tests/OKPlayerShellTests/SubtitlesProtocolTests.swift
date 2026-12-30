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
        "subtitles/command-replay-dialogue.json",
        "subtitles/command-secondary-on-pause.json",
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
            ("subtitles/command-replay-dialogue.json", .subtitles(action: .replayDialogue)),
            ("subtitles/command-secondary-on-pause.json", .subtitles(action: .secondaryOnPause(enabled: true))),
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

    func testTheSubtitlesOfYouTubeStandUnderTheTracksAndSayWhatHappens() throws {
        let reply = """
        {"schema_version":1,"result":{"captions":{"captions":[
            {"language":"he","automatic":false,"label":"Hebrew · YouTube","state":"offered"},
            {"language":"ru","automatic":true,"label":"Russian · YouTube, automatic","state":"loading"},
            {"language":"pt-BR","automatic":false,"label":"Portuguese · YouTube","state":"failed","message":"YouTube refused."}]}}}
        """
        guard case .captions(let captions) = try SessionJSON.makeDecoder().decode(QueryReply.self, from: Data(reply.utf8)).result else {
            return XCTFail("no captions")
        }
        var view = SubtitleSettingsView.default
        view.hasMedia = true
        view.primaryTracks = [TrackChoice(id: nil, label: "Off", selected: true)]
        let items = TrackMenus.extendedSubtitleItems(view, captions: captions)
        XCTAssertEqual(items.prefix(5).map(\.title), ["Off", "Hebrew · YouTube", "Russian · YouTube, automatic", "Portuguese · YouTube", ""])
        XCTAssertEqual(items.prefix(4).map(\.checked), [true, false, false, false], "none is on before its text is there")
        XCTAssertEqual(items.prefix(4).map(\.enabled), [true, true, false, true])
        XCTAssertEqual(items.prefix(4).map(\.detail), [nil, nil, "Loading…", "YouTube refused. Click to try again."])

        let controls = TrackControls()
        var sent: [Command] = []
        controls.dispatch = { sent.append($0); return .accepted(requestId: 1) }
        controls.querySubtitles = { view }
        controls.queryCaptions = { captions }
        XCTAssertEqual(controls.menuItems(.subtitle)[3].title, "Portuguese · YouTube — YouTube refused. Click to try again.")
        controls.choose(.loadCaption(language: "pt-BR", automatic: false))
        XCTAssertEqual(sent, [.selectCaption(language: "pt-BR", automatic: false)])
        let written = try JSONSerialization.jsonObject(with: SessionJSON.makeEncoder().encode(sent[0]))
        XCTAssertEqual(written as? NSDictionary, ["select_caption": ["language": "pt-BR", "automatic": false]])
        let told = Data(#"{"schema_version":1,"events":[{"captions_changed":{}}]}"#.utf8)
        XCTAssertEqual(try SessionJSON.makeDecoder().decode(EventBatch.self, from: told).events, [.captionsChanged])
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
            message: "Search supports SRT, ASS and LRC subtitle files"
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

        XCTAssertEqual(items.first { $0.action == .openSubtitleServices }?.enabled, true)
        XCTAssertEqual(items.first { $0.action == .openTranscription }?.title, "Transcribe with Scribe…")
        XCTAssertEqual(items.first { $0.action == .openScenes }?.enabled, true)
        XCTAssertEqual(items.first { $0.action == .replayDialogue }?.enabled, true)
        XCTAssertEqual(items.first { $0.action == .secondaryOnPause(enabled: true) }?.checked, false)
        view.secondaryOnPause = true
        let pauseItems = TrackMenus.extendedSubtitleItems(view)
        XCTAssertEqual(pauseItems.first { $0.action == .secondaryOnPause(enabled: false) }?.checked, true)
    }

    func testDialogueControlsRouteActionsAndOfferReplayWithSubtitlesOff() {
        _ = NSApplication.shared
        let controls = TrackControls()
        var view = SubtitleSettingsView.default
        view.hasMedia = true
        controls.querySubtitles = { view }
        var commands: [Command] = []
        controls.dispatch = { command in
            commands.append(command)
            return .subtitles(result: .done(message: "Replay", settings: view))
        }
        var windows: [String] = []
        controls.openScenes = { windows.append("scenes") }
        controls.openSubtitleServices = { windows.append("services") }
        let item = controls.menuItems(.subtitle).first { $0.title == "What Did They Say?" }
        XCTAssertEqual(item?.keyEquivalent, "r")
        XCTAssertEqual(item?.keyEquivalentModifierMask, [.command, .option])
        XCTAssertEqual(item?.isEnabled, true)
        controls.choose(.replayDialogue)
        controls.choose(.secondaryOnPause(enabled: true))
        controls.choose(.openScenes)
        controls.choose(.openSubtitleServices)
        XCTAssertEqual(commands, [.subtitles(action: .replayDialogue), .subtitles(action: .secondaryOnPause(enabled: true))])
        XCTAssertEqual(windows, ["scenes", "services"])
        view.hasMedia = false
        XCTAssertEqual(controls.menuItems(.subtitle).first { $0.title == "What Did They Say?" }?.isEnabled, false)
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
        var serviceRequests = 0
        pane.onOpenSubtitleServices = { serviceRequests += 1 }
        XCTAssertTrue(pane.servicesButton.isEnabled)
        pane.servicesButton.performClick(nil)
        XCTAssertEqual(serviceRequests, 1)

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
